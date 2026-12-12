"""Inventory stock directory and cross-warehouse transfers against the real replica-set ledger."""

from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from threading import Barrier
from uuid import uuid4

import identity_fixture as identity
from inventory_stock_threshold import inventory_http
from inventory_warehouses import (
    BASE, JOURNAL, PLACE, READ, RESERVE, REVERSE, STOCK, TRANSFER, WRITE,
    request as signed_request,
)

DIRECTORY = "inventory.warehouse-stock.directory.read"
STOCK_PATH = "/stock"
# Fresh scopes keep the directory independent of the other Inventory proofs sharing this database.
SCOPE = {}


def request(port, path, status, **kwargs):
    kwargs.setdefault("tenant", SCOPE["tenant"])
    kwargs.setdefault("organization", SCOPE["organization"])
    return signed_request(port, path, status, **kwargs)


def make_warehouse(port, code, locations, **scope):
    _, warehouse = request(port, BASE, 201, method="POST", body={"code": code, "name": code.title()}, **scope)
    root = BASE + "/" + warehouse["id"]
    revision, ids = 1, {}
    for location in locations:
        _, created = request(port, root + "/locations", 201, method="POST", **scope, body={
            "expected_revision": revision, "code": location, "name": location.title()})
        revision, ids[location] = created["warehouse_revision"], created["id"]
    return {"id": warehouse["id"], "root": root, "revision": revision, "location": ids}


def seed(mongo, db, warehouse, location, sku, revision, count, organization=None):
    key = {"tenantId": SCOPE["tenant"], "organizationId": organization or SCOPE["organization"],
           "warehouseId": warehouse["id"],
           "locationId": warehouse["location"][location],
           "item": {"catalogSku": sku, "productRevision": revision, "unit": "EA"}}
    mongo(db + f"""dbi.balances.insertOne({{_id:{json.dumps(key)}, schemaVersion:NumberInt(1),
                     onHand:NumberInt({count}), available:NumberInt({count})}})""")


def directory(port, query="", status=200, **scope):
    return request(port, STOCK_PATH + ("?" + query if query else ""), status, **scope)[1]


def collect(port, query):
    rows, path = [], query + "&limit=3"
    while True:
        page = directory(port, path)
        rows += page["rows"]
        if not page["next_after"]:
            return rows
        path = query + "&limit=3&after=" + page["next_after"]


def physical(rows):
    return sum(int(row["physical"]) for row in rows)


def transfer_body(source, destination, quantity, sku="BOLT-8", revision="A", **extra):
    return {"movement_id": str(uuid4()), "source_location_id": source,
            "destination_location_id": destination, "sku": sku, "revision": revision,
            "quantity": str(quantity), "business_reference": "REBALANCE", **extra}


def prove_stock_directory(inventory, env, mongo, db):
    with TemporaryDirectory() as directory_path:
        identity.DIRECTORY = Path(directory_path) / "identity"
        identity.KEY = identity.DIRECTORY / "issuer-test.key"
        identity.AUDIENCE = "erp4us-inventory-directory-test"
        identity.initialize()
        policy_path = identity.DIRECTORY / "identity-policy.json"
        policy = json.loads(policy_path.read_text())
        SCOPE.update(tenant=str(uuid4()), organization=str(uuid4()),
                     other_organization=str(uuid4()), other_tenant=str(uuid4()))
        scopes = [(SCOPE["tenant"], SCOPE["organization"]),
                  (SCOPE["tenant"], SCOPE["other_organization"]),
                  (SCOPE["other_tenant"], SCOPE["organization"])]
        for subject, permissions in [
            ("synthetic-writer", [READ, WRITE, STOCK, PLACE, TRANSFER, REVERSE, JOURNAL, RESERVE, DIRECTORY]),
            ("synthetic-reader", [READ, STOCK, DIRECTORY, JOURNAL]),
            ("synthetic-planning-reader", [READ, WRITE, STOCK]),
        ]:
            policy["principals"][subject]["grants"] = [
                {"tenant_id": tenant, "organization_id": org, "permissions": permissions}
                for tenant, org in scopes
            ]
        policy_path.write_text(json.dumps(policy))
        env = env | {
            "ERP4US_IDENTITY_POLICY": str(policy_path),
            "ERP4US_ISSUER_JWKS": str(identity.DIRECTORY / "issuer-jwks.json"),
            "INVENTORY_TENANT_ID": SCOPE["tenant"],
            "INVENTORY_ORGANIZATION_ID": SCOPE["organization"],
            "INVENTORY_WAREHOUSE_ID": str(uuid4()),
        }
        subprocess.run([inventory, "provision-warehouse"], env=env, check=True, timeout=35)
        other = {"organization": SCOPE["other_organization"]}
        with inventory_http(inventory, env) as port:
            state = exercise_transfers(port, mongo, db, other)
            exercise_directory(port, state, other)
        with inventory_http(inventory, env) as port:
            verify_restart(port, mongo, db, state)
    print("Stock directory, cross-warehouse transfers, concurrency, isolation and restart passed")


def exercise_transfers(port, mongo, db, other):
    north = make_warehouse(port, "NORTH", ["AISLE-1", "AISLE-2"])
    south = make_warehouse(port, "SOUTH", ["DOCK"])
    foreign = make_warehouse(port, "FOREIGN", ["BIN"], **other)
    a1, a2 = north["location"]["AISLE-1"], north["location"]["AISLE-2"]
    b1 = south["location"]["DOCK"]
    seed(mongo, db, north, "AISLE-1", "BOLT-8", "A", 100)
    seed(mongo, db, north, "AISLE-2", "NUT-8", None, 5)
    seed(mongo, db, foreign, "BIN", "BOLT-8", "A", 9, organization=SCOPE["other_organization"])
    quantities = lambda warehouse, location: request(
        port, warehouse["root"] + "/stock?sku=BOLT-8&revision=A&location_id=" + location, 200)[1]["total"]

    # 100 at A, 30 moved to B: 70 + 30 = 100, nothing else changes.
    move = transfer_body(a1, b1, 30, expected_revision=north["revision"],
                         destination_warehouse_id=south["id"],
                         destination_expected_revision=south["revision"])
    request(port, north["root"] + "/stock-transfers", 403, method="POST", body=move, subject="synthetic-reader")
    request(port, north["root"] + "/stock-transfers", 401, method="POST", body=move, subject=None)
    assert request(port, north["root"] + "/stock-transfers", 201, method="POST", body=move)[1] == {
        "movement_id": move["movement_id"]}
    assert quantities(north, a1) == {"physical": "70", "reserved": "0", "available": "70"}
    assert quantities(south, b1) == {"physical": "30", "reserved": "0", "available": "30"}
    assert physical(collect(port, "sku=BOLT-8&revision=A")) == 100

    # Replay is idempotent; the same id with another intent, stale revisions or other scopes are rejected.
    assert request(port, north["root"] + "/stock-transfers", 200, method="POST", body=move)[1] == {
        "movement_id": move["movement_id"]}
    for changed in (dict(move, quantity="31"), dict(move, destination_location_id=a2),
                    dict(move, destination_expected_revision=south["revision"] + 1)):
        request(port, north["root"] + "/stock-transfers", 409, method="POST", body=changed)
    fresh = dict(move, movement_id=str(uuid4()), quantity="1")
    request(port, north["root"] + "/stock-transfers", 409, method="POST",
            body=dict(fresh, expected_revision=north["revision"] + 1))
    request(port, north["root"] + "/stock-transfers", 409, method="POST",
            body=dict(fresh, destination_expected_revision=south["revision"] + 1))
    request(port, north["root"] + "/stock-transfers", 404, method="POST",
            body=dict(fresh, destination_warehouse_id=foreign["id"], destination_location_id=foreign["location"]["BIN"],
                      destination_expected_revision=foreign["revision"]))
    request(port, north["root"] + "/stock-transfers", 404, method="POST", **other,
            body=dict(fresh, destination_warehouse_id=south["id"]))
    request(port, north["root"] + "/stock-transfers", 404, method="POST",
            body=dict(fresh, destination_location_id=a2))
    request(port, north["root"] + "/stock-transfers", 404, method="POST",
            body=dict(fresh, destination_warehouse_id=str(uuid4())))
    for invalid in (dict(fresh, destination_expected_revision=None),
                    dict(fresh, destination_warehouse_id=None),
                    dict(fresh, destination_warehouse_id=north["id"]),
                    dict(fresh, quantity="0"), dict(fresh, quantity="1.5")):
        request(port, north["root"] + "/stock-transfers", 400, method="POST", body=invalid)
    request(port, north["root"] + "/stock-transfers", 409, method="POST",
            body=dict(fresh, quantity="71", movement_id=str(uuid4())))
    assert quantities(north, a1)["physical"] == "70"
    assert foreign_untouched(port, foreign, other)

    # Journals show both sides; a transfer between warehouses is corrected by a transfer back.
    issued = request(port, north["root"] + "/stock-movements", 200)[1]["rows"]
    assert [(row["kind"], row["warehouse_delta"], row["destination"]["warehouse_id"])
            for row in issued] == [("location-transfer", "-30", south["id"])]
    received = request(port, south["root"] + "/stock-movements", 200)[1]["rows"]
    assert [(row["kind"], row["warehouse_delta"], row["source"]["warehouse_id"], row["references"]["movement_id"])
            for row in received] == [("location-transfer-receipt", "30", north["id"], move["movement_id"])]
    request(port, north["root"] + "/stock-transfers/" + move["movement_id"] + "/reversals", 409, method="POST",
            body={"movement_id": str(uuid4()), "expected_revision": north["revision"], "reason": "Wrong site"})
    request(port, south["root"] + "/stock-transfers/" + move["movement_id"] + "/reversals", 404, method="POST",
            body={"movement_id": str(uuid4()), "expected_revision": south["revision"], "reason": "Wrong site"})

    # Reserved stock cannot move; free stock can.
    hold = {"reservation_id": str(uuid4()), "location_id": a1, "expected_revision": north["revision"],
            "sku": "BOLT-8", "revision": "A", "quantity": "60", "business_reference": "ORDER-1"}
    request(port, north["root"] + "/stock-reservations", 201, method="POST", body=hold)
    assert quantities(north, a1) == {"physical": "70", "reserved": "60", "available": "10"}
    request(port, north["root"] + "/stock-transfers", 409, method="POST",
            body=dict(move, movement_id=str(uuid4()), quantity="11"))
    request(port, north["root"] + "/stock-transfers", 201, method="POST",
            body=dict(move, movement_id=str(uuid4()), quantity="10"))
    assert quantities(north, a1) == {"physical": "60", "reserved": "60", "available": "0"}
    assert quantities(south, b1)["physical"] == "40"

    # Two transfers compete for the same free stock: exactly one wins.
    seed(mongo, db, north, "AISLE-2", "RACE-1", None, 100)
    gate = Barrier(2)

    def race(_):
        body = transfer_body(a2, b1, 60, sku="RACE-1", revision=None, expected_revision=north["revision"],
                             destination_warehouse_id=south["id"],
                             destination_expected_revision=south["revision"])
        gate.wait()
        return request(port, north["root"] + "/stock-transfers", (201, 409), method="POST", body=body)[0]

    with ThreadPoolExecutor(max_workers=2) as pool:
        assert sorted(pool.map(race, range(2))) == [201, 409]
    race_rows = collect(port, "sku=RACE-1")
    assert sorted((row["warehouse_code"], row["physical"]) for row in race_rows) == [("NORTH", "40"), ("SOUTH", "60")]

    # Opposite directions at once take both warehouse fences in one order and conserve stock.
    jobs = 12
    gate = Barrier(jobs)
    seed(mongo, db, south, "DOCK", "SWAP-1", None, 50)
    seed(mongo, db, north, "AISLE-1", "SWAP-1", None, 50)

    def swap(index):
        outbound = index % 2 == 0
        source, destination = (north, south) if outbound else (south, north)
        body = transfer_body(source["location"]["AISLE-1" if outbound else "DOCK"],
                             destination["location"]["DOCK" if outbound else "AISLE-1"], 3,
                             sku="SWAP-1", revision=None, expected_revision=source["revision"],
                             destination_warehouse_id=destination["id"],
                             destination_expected_revision=destination["revision"])
        gate.wait()
        return request(port, source["root"] + "/stock-transfers", 201, method="POST", body=body)[0]

    with ThreadPoolExecutor(max_workers=jobs) as pool:
        assert list(pool.map(swap, range(jobs))) == [201] * jobs
    swapped = collect(port, "sku=SWAP-1")
    assert physical(swapped) == 100 and {row["physical"] for row in swapped} == {"50"}
    mongo(db + f"""
        const rows = dbi.stock_movements.find({{"_id.kind": "location-transfer-receipt"}}).toArray();
        const issues = dbi.stock_movements.find({{"_id.kind": "location-transfer",
            "intent.destinationWarehouseRevision": {{$exists: true}}}}).toArray();
        if (rows.length !== issues.length || rows.length !== 15)
            throw Error("every cross-warehouse transfer needs one issue and one receipt row");
        const total = dbi.balances.aggregate([{{$match: {{"_id.item.catalogSku": "BOLT-8"}}}},
            {{$group: {{_id: null, n: {{$sum: "$onHand"}}}}}}]).toArray();
        if (total.length !== 1 || total[0].n !== 109) throw Error("stock was created or lost");
    """)
    # Same-warehouse transfers keep working next to the new ones and can empty a bin.
    local = transfer_body(a2, a1, 5, sku="NUT-8", revision=None, expected_revision=north["revision"])
    request(port, north["root"] + "/stock-transfers", 201, method="POST", body=local)
    request(port, north["root"] + "/stock-transfers", 200, method="POST", body=local)
    pool = {"tenantId": SCOPE["tenant"], "organizationId": SCOPE["organization"], "warehouseId": north["id"]}
    for sku, counts in (("POOL-1", "available:NumberInt(7), onHand:NumberInt(10)"),
                        ("LEGACY-1", "available:NumberInt(5)")):
        key = dict(pool, catalogSku=sku, productRevision=None, unit="EA")
        mongo(db + f"""dbi.balances.insertOne({{_id:{json.dumps(key)}, schemaVersion:NumberInt(1), {counts}}})""")
    return {"north": north, "south": south, "foreign": foreign}


def foreign_untouched(port, foreign, other):
    rows = directory(port, "sku=BOLT-8", **other)["rows"]
    return [(row["warehouse_code"], row["physical"]) for row in rows] == [("FOREIGN", "9")]


def exercise_directory(port, state, other):
    north, south = state["north"], state["south"]
    a1, a2 = north["location"]["AISLE-1"], north["location"]["AISLE-2"]
    request(port, STOCK_PATH, 401, subject=None)
    request(port, STOCK_PATH, 403, subject="synthetic-planning-reader")
    everything = collect(port, "include_empty=true")
    keys = [(r["sku"], r["revision"] or "", r["warehouse_id"], r["location_id"] or "") for r in everything]
    assert len(keys) == len(set(keys)) and keys == sorted(keys)
    assert "FOREIGN" not in {row["warehouse_code"] for row in everything}
    assert directory(port, "", **other)["rows"][0]["warehouse_code"] == "FOREIGN"
    assert directory(port, "", tenant=SCOPE["other_tenant"]) == {"rows": [], "next_after": None}

    bolt = [row for row in everything if row["sku"] == "BOLT-8"]
    assert {(row["warehouse_code"], row["location_code"], row["physical"], row["reserved"], row["available"])
            for row in bolt} == {("NORTH", "AISLE-1", "60", "60", "0"), ("SOUTH", "DOCK", "40", "0", "40")}
    row = next(row for row in bolt if row["warehouse_code"] == "NORTH")
    assert row["warehouse_id"] == north["id"] and row["location_id"] == a1 and row["unit"] == "EA"
    assert row["location_path"] == ["AISLE-1"] and row["warehouse_name"] == "North" and row["location_name"] == "Aisle-1"

    # Combined filters.
    assert collect(port, f"warehouse_id={south['id']}&sku_prefix=BOLT") == [
        r for r in everything if r["warehouse_code"] == "SOUTH" and r["sku"] == "BOLT-8"]
    assert [r["sku"] for r in collect(port, f"location_id={a2}")] == sorted(
        r["sku"] for r in everything if r["location_id"] == a2 and int(r["physical"]) > 0)
    assert {r["sku"] for r in collect(port, "sku_prefix=SWAP")} == {"SWAP-1"}
    assert [r["revision"] for r in collect(port, "sku=BOLT-8&revision=A")] == ["A", "A"]
    assert collect(port, "sku=BOLT-8&revision=B") == []
    pool = collect(port, "placement=pool")
    assert [(r["sku"], r["location_id"], r["physical"], r["reserved"], r["available"]) for r in pool] == [
        ("LEGACY-1", None, None, None, "5"), ("POOL-1", None, "10", "3", "7")]
    assert all(r["location_code"] is None and r["location_path"] is None for r in pool)
    assert all(r["location_id"] for r in collect(port, "placement=located"))
    # The article indexes cover pool rows as well as bins.
    assert [r["sku"] for r in collect(port, "sku=POOL-1")] == ["POOL-1"]
    assert [r["sku"] for r in collect(port, "sku_prefix=LEG")] == ["LEGACY-1"]
    # Sorting is total and pages never repeat or skip a row.
    for order in ("asc", "desc"):
        for sort in ("article", "physical", "available"):
            rows = collect(port, f"sort={sort}&order={order}")
            assert rows == directory(port, f"sort={sort}&order={order}&limit=50")["rows"]
            if sort != "article":
                values = [-1 if r[sort] is None else int(r[sort]) for r in rows]
                assert values == sorted(values, reverse=order == "desc")
    assert collect(port, "sort=physical&order=desc")[0]["physical"] == "60"

    # Emptied bins stay hidden by default but remain visible on request.
    emptied = [r for r in everything if r["physical"] == "0"]
    assert [(r["sku"], r["location_code"]) for r in emptied] == [("NUT-8", "AISLE-2")]
    assert not [r for r in collect(port, "") if r["physical"] == "0"]

    for bad in ("sku=A&sku_prefix=B", "revision=A", "sku=bad", "sku_prefix=bad", "limit=0", "limit=51",
                "after=zz", "location_id=" + a1 + "&placement=pool", "warehouse_id=nope", "unknown=1",
                "sort=name", "order=up"):
        directory(port, bad, 400)
    page = directory(port, "limit=1")
    directory(port, "sort=physical&after=" + page["next_after"], 400)
    directory(port, "order=desc&after=" + page["next_after"], 400)


def verify_restart(port, mongo, db, state):
    north, south = state["north"], state["south"]
    rows = collect(port, "sku=BOLT-8&revision=A")
    assert {(r["warehouse_code"], r["physical"]) for r in rows} == {("NORTH", "60"), ("SOUTH", "40")}
    journal = request(port, north["root"] + "/stock-movements", 200)[1]["rows"]
    first = journal[-1]
    body = transfer_body(north["location"]["AISLE-1"], south["location"]["DOCK"], 30,
                         expected_revision=north["revision"], destination_warehouse_id=south["id"],
                         destination_expected_revision=south["revision"])
    body["movement_id"] = first["references"]["movement_id"]
    request(port, north["root"] + "/stock-transfers", 200, method="POST", body=body)
    assert collect(port, "sku=BOLT-8&revision=A") == rows

"""Use the Inventory HTTP API, signed identities and the real replica-set ledger."""

from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from uuid import uuid4

import identity_fixture as identity
from inventory_stock_threshold import inventory_http

BASE = "/warehouses"
READ = "inventory.warehouse.read"
WRITE = "inventory.warehouse.write"
STOCK = "inventory.warehouse-stock.read"
PLACE = "inventory.warehouse-stock.place"


def request(port, path, status, *, method="GET", body=None, subject="synthetic-writer",
            tenant=identity.TENANT, organization=identity.ORGANIZATION):
    headers = {"X-Erp4us-Tenant": tenant, "X-Erp4us-Organization": organization}
    if subject:
        headers["Authorization"] = "Bearer " + identity.token(subject=subject)
    if body is not None:
        headers["Content-Type"] = "application/json"
    conn = HTTPConnection("127.0.0.1", port, timeout=15)
    try:
        conn.request(method, "/v1/inventory" + path, json.dumps(body) if body is not None else None, headers)
        reply = conn.getresponse()
        data = reply.read()
        assert reply.status in (status if isinstance(status, tuple) else (status,)), (
            method, path, reply.status, status, data,
        )
        assert reply.getheader("Cache-Control") == "no-store"
        return reply.status, json.loads(data) if reply.status in (200, 201) else None
    finally:
        conn.close()


def prove_warehouse_layout(inventory, env, mongo, db):
    # Pre-feature warehouse balances. One has a physical count and holds,
    # the other only availability. No setup allocates stock to any location.
    warehouse = str(uuid4())
    base = dict(tenantId=identity.TENANT, organizationId=identity.ORGANIZATION,
                warehouseId=warehouse)
    key = dict(base, catalogSku="BOOK-1", productRevision="A", unit="EA")
    unknown = dict(base, catalogSku="BOOK-2", productRevision=None, unit="EA")
    mongo(db + f"""
        dbi.balances.insertMany([
            {{_id:{json.dumps(key)}, available:NumberInt(6), onHand:NumberInt(10),
              expected:NumberInt(2), schemaVersion:NumberInt(1)}},
            {{_id:{json.dumps(unknown)}, available:NumberInt(5), schemaVersion:NumberInt(1)}}
        ]);
    """)
    with TemporaryDirectory() as directory:
        identity.DIRECTORY = Path(directory) / "identity"
        identity.KEY = identity.DIRECTORY / "issuer-test.key"
        identity.AUDIENCE = "erp4us-inventory-warehouses-test"
        identity.initialize()
        policy_path = identity.DIRECTORY / "identity-policy.json"
        policy = json.loads(policy_path.read_text())
        grants = [(identity.TENANT, identity.ORGANIZATION),
                  (identity.TENANT, identity.OTHER_ORGANIZATION),
                  (identity.OTHER_TENANT, identity.ORGANIZATION)]
        for subject, permissions in [
            ("synthetic-writer", [READ, WRITE, STOCK, PLACE, "inventory.stock-threshold.read"]),
            ("synthetic-reader", [READ, STOCK]),
            ("synthetic-planning-reader", [READ, WRITE]),
        ]:
            policy["principals"][subject]["grants"] = [
                {"tenant_id": tenant, "organization_id": org, "permissions": permissions}
                for tenant, org in grants
            ]
        policy["principals"]["synthetic-other-picker"] = {
            "actor_id": str(uuid4()),
            "grants": [{"tenant_id": identity.TENANT, "organization_id": identity.ORGANIZATION,
                        "permissions": [PLACE]}],
        }
        policy_path.write_text(json.dumps(policy))
        env = env | {
            "ERP4US_IDENTITY_POLICY": str(policy_path),
            "ERP4US_ISSUER_JWKS": str(identity.DIRECTORY / "issuer-jwks.json"),
            "INVENTORY_TENANT_ID": identity.TENANT,
            "INVENTORY_ORGANIZATION_ID": identity.ORGANIZATION,
            "INVENTORY_WAREHOUSE_ID": warehouse,
        }
        with inventory_http(inventory, env) as port:
            request(port, BASE, 503, method="POST", body={"code": "EARLY", "name": "Too early"})
        for _ in range(2):
            subprocess.run([inventory, "provision-warehouse"], env=env, check=True, timeout=35)
        with inventory_http(inventory, env) as port:
            root, location, revision = exercise_layout(port, warehouse, inventory, env)
            movement = exercise_stock(port, root, location, revision)

        with inventory_http(inventory, env) as port:
            assert request(port, root, 200)[1]["revision"] == revision
            assert request(port, root + "/stock?sku=BOOK-1&revision=A", 200)[1]["buckets"][1]["available"] == "6"
            assert request(port, root + "/stock-placements", 200, method="POST", body=movement)[1] == {
                "movement_id": movement["movement_id"]
            }
            returned = dict(movement, movement_id=str(uuid4()), direction="return_to_pool", quantity="6")
            request(port, root + "/stock-placements", 201, method="POST", body=returned)
            edit = {"name": "Bin", "expected_revision": revision, "active": False,
                    "parent_id": request(port, root + "/locations/" + location, 200)[1]["parent_id"]}
            request(port, root + "/locations/" + location, 200, method="PUT", body=edit)
            request(port, root + "/stock-placements", 200, method="POST", body=movement)
            request(port, root + "/stock-placements", 409, method="POST",
                    body=dict(movement, movement_id=str(uuid4()), expected_revision=revision + 1))
            zero = request(port, root + "/stock?sku=BOOK-1&revision=A&location_id=" + location, 200)[1]
            assert zero["total"] == {"physical": "0", "reserved": "0", "available": "0"}
    mongo(db + f"""
        const balance = dbi.balances.findOne({{_id:{json.dumps(key)}}});
        if (balance.available !== 6 || balance.onHand !== 10 || balance.expected !== 2)
            throw Error("putaway/return changed the warehouse pool");
        const events = dbi.stock_movements.find({{"_id.warehouseId":"{warehouse}",
            "_id.kind":"location-placement"}}).toArray();
        if (events.length !== 3 || events.some(e => e.intent.actor !== "{identity.ACTOR}"))
            throw Error("wrong immutable movement count or actor");
        const movement = events.find(e => e._id.movementId === "{movement['movement_id']}");
        if (movement.intent.source.locationId || movement.intent.destination.locationId !== "{location}"
            || movement.intent.quantity !== 2) throw Error("placement lost the authoritative destination");
    """)
    print("Warehouse and location scope, revisions, stock placement, replay, and restart passed")


def exercise_layout(port, warehouse, inventory, env):
    root = BASE + "/" + warehouse
    locations = root + "/locations"
    stock = root + "/stock?sku=BOOK-1&revision=A"
    other = {"organization": identity.OTHER_ORGANIZATION}
    request(port, BASE, 401, subject=None)
    assert request(port, BASE, 200, **other)[1] == {"rows": [], "next_after": None}
    request(port, stock, 404, **other)
    request(port, stock, 404, tenant=identity.OTHER_TENANT)
    request(port, stock, 403, subject="synthetic-planning-reader")
    before = request(port, stock, 200)[1]
    assert before["buckets"] == [{"location_id": None, "physical": "10", "reserved": "4", "available": "6"}]
    adoption = {"code": "MAIN", "name": "Main", "adopt_warehouse_id": warehouse}
    request(port, BASE, 403, method="POST", body=adoption, subject="synthetic-reader")
    request(port, BASE, 404, method="POST", body=adoption, **other)
    _, adopted = request(port, BASE, 201, method="POST", body=adoption)
    assert adopted["id"] == warehouse and adopted["linked_existing"]
    assert request(port, stock, 200)[1] == before
    request(port, BASE, 409, method="POST", body=adoption)
    request(port, root, 404, **other)
    _, other_layout = request(port, BASE, 201, method="POST", body={"code": "MAIN", "name": "Other"}, **other)
    other_root = BASE + "/" + other_layout["id"]
    other_location = request(port, other_root + "/locations", 200, **other)[1]["rows"][0]["id"]
    _, empty = request(port, BASE, 201, method="POST", body={"code": "MAIN-2", "name": "Empty"})
    assert empty["id"] != warehouse and not empty["linked_existing"]
    page = request(port, BASE + "?prefix=MAIN&limit=1", 200)[1]
    assert [row["code"] for row in page["rows"]] == ["MAIN"] and page["next_after"] == "MAIN"
    page = request(port, BASE + "?prefix=MAIN&limit=1&after=MAIN", 200)[1]
    assert [row["code"] for row in page["rows"]] == ["MAIN-2"] and page["next_after"] is None

    general = request(port, locations, 200)[1]["rows"][0]
    assert general["code"] == "GENERAL" and general["active"]
    request(port, locations + "/" + other_location, 404)
    rack = {"expected_revision": 1, "code": "RACK", "name": "Rack", "parent_id": general["id"]}
    request(port, locations, 400, method="POST", body=dict(rack, parent_id=other_location))
    rack = request(port, locations, 201, method="POST", body=rack)[1]
    assert rack["warehouse_revision"] == 2
    bin_ = request(port, locations, 201, method="POST", body={
        "expected_revision": 2, "code": "BIN", "name": "Bin", "parent_id": rack["id"]
    })[1]
    location = bin_["id"]
    assert request(port, locations + "?prefix=B", 200)[1]["rows"] == [
        {name: value for name, value in bin_.items() if name != "warehouse_revision"}
    ]
    edit = {"expected_revision": 3, "name": "Rack", "active": True, "parent_id": location}
    request(port, locations + "/" + rack["id"], 400, method="PUT", body=edit)
    request(port, locations + "/" + rack["id"], 409, method="PUT",
            body=dict(edit, active=False, parent_id=general["id"]))
    request(port, root, 409, method="PUT", body={"expected_revision": 3, "name": "Main", "active": False})

    def rename(name):
        return request(port, root, (200, 409), method="PUT",
                       body={"expected_revision": 3, "name": name, "active": True})[0]

    with ThreadPoolExecutor(max_workers=2) as pool:
        assert sorted(pool.map(rename, ["Central", "Main warehouse"])) == [200, 409]
    assert request(port, root, 200)[1]["revision"] == 4
    empty_root = BASE + "/" + empty["id"]
    default_id = request(port, empty_root + "/locations", 200)[1]["rows"][0]["id"]
    request(port, empty_root + "/locations/" + default_id, 200, method="PUT",
            body={"expected_revision": 1, "name": "General", "active": False})
    disabled = request(port, empty_root, 200, method="PUT",
                       body={"expected_revision": 2, "name": "Empty", "active": False})[1]
    assert not disabled["active"]
    request(port, empty_root + "/locations", 409, method="POST",
            body={"expected_revision": 3, "code": "NEW", "name": "New"})
    command = {"contract": "confirmed-stock-line.v1", "orderId": str(uuid4()),
               "lineId": str(uuid4()), "warehouseId": empty["id"], "articleId": str(uuid4()),
               "unit": "EA", "quantity": 1}
    denied = subprocess.run([inventory], env=env, input=json.dumps(command), text=True, capture_output=True, timeout=15)
    assert denied.returncode != 0 and not denied.stdout
    request(port, empty_root, 200, method="PUT", body={"expected_revision": 3, "name": "Empty", "active": True})
    allowed = subprocess.run([inventory], env=env, input=json.dumps(command), text=True,
                             capture_output=True, check=True, timeout=15)
    assert json.loads(allowed.stdout) == {"reserved": 0, "outstanding": 1}
    return root, location, 4


def exercise_stock(port, root, location, revision):
    query = root + "/stock?sku=BOOK-1&revision=A"
    placements = root + "/stock-placements"
    assert request(port, query + "&location_id=" + location, 200)[1]["total"] is None
    legacy = request(port, root + "/stock?sku=BOOK-2", 200)[1]
    assert legacy["total"] == {"physical": None, "reserved": None, "available": "5"}
    assert request(port, root + "/stock?sku=BOOK-1", 200)[1]["total"] is None
    command = {"movement_id": str(uuid4()), "location_id": location, "expected_revision": revision,
               "sku": "BOOK-1", "revision": "A", "direction": "put_away", "quantity": "4"}
    request(port, placements, 403, method="POST", body=command, subject="synthetic-reader")
    request(port, placements, 404, method="POST", body=command, organization=identity.OTHER_ORGANIZATION)
    request(port, placements, 409, method="POST", body=dict(command, expected_revision=revision - 1))
    request(port, placements, 409, method="POST", body=dict(command, sku="BOOK-2", revision=None))
    request(port, placements, 400, method="POST", body=dict(command, quantity="-4"))

    def post(body):
        return request(port, placements, (201, 409), method="POST", body=body)[0]

    with ThreadPoolExecutor(max_workers=2) as pool:
        assert sorted(pool.map(post, [command, dict(command, movement_id=str(uuid4()))])) == [201, 409]
    second = dict(command, movement_id=str(uuid4()), quantity="2")
    with ThreadPoolExecutor(max_workers=2) as pool:
        assert sorted(pool.map(lambda _: request(port, placements, (200, 201), method="POST", body=second)[0],
                               range(2))) == [200, 201]
    request(port, placements, 409, method="POST", body=second, subject="synthetic-other-picker")
    request(port, placements, 409, method="POST", body=dict(second, quantity="1"))
    request(port, placements, 409, method="POST", body=dict(second, movement_id=str(uuid4()), quantity="1"))
    # The pool update must roll back if the location cannot supply the return.
    request(port, placements, 409, method="POST", body=dict(
        second, movement_id=str(uuid4()), direction="return_to_pool", quantity="7",
    ))
    after = request(port, query, 200)[1]
    example = json.loads(Path("contracts/examples/inventory/warehouse-stock-v1.json").read_text())
    example["warehouse_id"] = root.rsplit("/", 1)[1]
    example["buckets"][1]["location_id"] = location
    assert after == example
    actual = request(port, query + "&location_id=" + location, 200, subject="synthetic-reader")[1]
    assert actual["buckets"] == after["buckets"][1:] and actual["total"]["physical"] == "6"
    threshold = request(port, root + "/stock-threshold?unit=EA&threshold=10", 200)[1]
    assert next(row for row in threshold["rows"] if row["sku"] == "BOOK-1")["available"] == "0"
    request(port, root + "/locations/" + location, 409, method="PUT",
            body={"expected_revision": revision, "name": "Bin", "active": False})
    return second

"""Use live Sales, Inventory, MongoDB and JetStream in the joined CI stack."""
import base64
from concurrent.futures import ThreadPoolExecutor
import json
import os
from threading import Barrier
from uuid import uuid4

from delivery import broker_probe, eventually
from identity_fixture import ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token
from sales_confirmation import STREAM, SUBJECT, js_query
from sales_drafts import post
from sales_inventory import (
    COMPOSE, INVENTORY, WAREHOUSE, broker_request, by_event, confirmed, lookup, manage,
    replay_confirmation,
)
from smoke import env, mongo_eval, request, wait_until_ready

SKU = "NM-1000"
WAREHOUSES = "/warehouses"
WRITER = "synthetic-admission-operator"


def inventory(path, expected, *, method="GET", body=None, subject=WRITER, **kwargs):
    status, _, result = request(
        "/v1/inventory" + path, json.dumps(body).encode() if body is not None else None,
        bearer=token(subject=subject) if subject else None, origin=INVENTORY, method=method,
        timeout=20, **kwargs,
    )
    assert status in (expected if isinstance(expected, tuple) else (expected,)), (
        method, path, status, expected,
    )
    return status, result


def path(order):
    return f"/order-admissions/{order['id']}/{order['line']['id']}"


def seed_warehouse(code, bins):
    _, warehouse = inventory(WAREHOUSES, 201, method="POST", body={"code": code, "name": code})
    root = WAREHOUSES + "/" + warehouse["id"]
    _, locations = inventory(root + "/locations", 200)
    general = locations["rows"][0]["id"]
    revision = warehouse["revision"]
    # Fixture opening stock only. All placement and commitment effects below
    # are performed by the public Inventory API.
    pool = {"tenantId": TENANT, "organizationId": ORGANIZATION, "warehouseId": warehouse["id"],
            "catalogSku": SKU, "productRevision": "A", "unit": "EA"}
    total = sum(quantity for _, quantity in bins) + 2
    mongo_eval(COMPOSE, (
        "db.getSiblingDB('inventory').balances.insertOne("
        f"{{_id:{json.dumps(pool)}, available:NumberInt({total}), onHand:NumberInt({total}),"
        "expected:NumberInt(0), schemaVersion:NumberInt(1)}); print('true');"
    ))
    placed = {}
    for bin_code, quantity in bins:
        _, location = inventory(root + "/locations", 201, method="POST", body={
            "parent_id": general, "expected_revision": revision, "code": bin_code, "name": bin_code,
        })
        revision = location["warehouse_revision"]
        placed[bin_code] = location["id"]
        inventory(root + "/stock-placements", 201, method="POST", body={
            "movement_id": str(uuid4()), "location_id": location["id"], "expected_revision": revision,
            "sku": SKU, "revision": "A", "direction": "put_away", "quantity": str(quantity),
        })
    return placed, {"warehouse_id": warehouse["id"], "expected_warehouse_revision": revision,
                    "expected_order_revision": 2}


def observe(command, location=None):
    query = f"/stock?sku={SKU}&revision=A"
    if location:
        query += "&location_id=" + location
    return inventory(WAREHOUSES + "/" + command["warehouse_id"] + query, 200)[1]


def check_outcome(order, command, outcome, expected):
    assert (outcome["order_id"], outcome["line_id"], outcome["confirmation_event_id"]) == (
        order["id"], order["line"]["id"], order["confirmation_event_id"],
    )
    assert (outcome["warehouse_id"], outcome["warehouse_revision"], outcome["order_revision"]) == (
        command["warehouse_id"], command["expected_warehouse_revision"], 2,
    )
    assert (outcome["sku"], outcome["product_revision"], outcome["unit"]) == (SKU, "A", "EA")
    allocated = sum(quantity for _, quantity in expected)
    assert (outcome["requested"], outcome["allocated"], outcome["shortage"]) == (
        "10", str(allocated), str(10 - allocated),
    )
    assert outcome["commitments"] == [
        {"location_id": location, "quantity": str(quantity)} for location, quantity in expected
    ]


def check_altered_replay(order, sequence):
    retained = js_query("MSG.GET", {"seq": sequence})["message"]
    event = json.loads(base64.b64decode(retained["data"]))
    assert event["messageId"] == order["confirmation_event_id"]
    event["payload"]["pieces"] = "9"
    payload = json.dumps(event, separators=(",", ":"), ensure_ascii=True)
    original = base64.b64decode(retained["hdrs"]).decode()
    headers = original.strip("\r\n").split("\r\n")
    headers = [field for field in headers if not field.lower().startswith("nats-msg-id:")]
    dedup_key = f"replay-{sequence}-{event['messageId']}"
    wire = "\r\n".join([*headers, f"Nats-Msg-Id: {dedup_key}", "", ""])
    inbox = f"_INBOX.located-admission-test.{uuid4().hex}"
    lines = broker_probe(COMPOSE, "provisioner", env["DEV_NATS_ADMIN_PASSWORD"], [
        f"SUB {inbox} 1", f"HPUB {SUBJECT} {inbox} {len(wire)} {len(wire) + len(payload)}",
        wire + payload,
    ]).splitlines()
    index = next(i for i, line in enumerate(lines) if line.startswith(f"MSG {inbox} "))
    altered_sequence = json.loads(lines[index + 1])["seq"]
    assert altered_sequence > sequence
    selector = {"_id": f"{STREAM}:{altered_sequence}", "reason": "conflicting-confirmation"}
    eventually(lambda: mongo_eval(COMPOSE, (
        "print(db.getSiblingDB('inventory').sales_quarantine.countDocuments("
        f"{json.dumps(selector)}))"
    )), "changed confirmation rejected")


def main():
    if os.getenv("COMPOSE_PROJECT_NAME") in (None, "", "erp4us", "erp4us-preview"):
        raise RuntimeError("Run against a fresh, explicitly named test stack")
    wait_until_ready(INVENTORY)
    manage("run", "--rm", "-T", "--no-deps", "inventory-seed", "provision-warehouse")
    main_bins, main_command = seed_warehouse("ADMISSION-EAST", [("B", 5), ("A", 4)])
    west_bins, west_command = seed_warehouse("ADMISSION-WEST", [("C", 7)])
    root = WAREHOUSES + "/" + main_command["warehouse_id"]
    hold = str(uuid4())
    inventory(root + "/stock-reservations", 201, method="POST", body={
        "reservation_id": hold, "location_id": main_bins["B"], "sku": SKU, "revision": "A",
        "expected_revision": main_command["expected_warehouse_revision"], "quantity": "2",
        "business_reference": "Independent synthetic hold",
    })
    assert observe(main_command)["total"] == {"physical": "11", "available": "9", "reserved": "2"}
    status, _, partners = request("/v1/partners?role=customer&after=BZ")
    assert status == 200
    customer = next(row["id"] for row in partners["items"] if row["code"] == "CUS-ATLAS")
    legacy = confirmed(customer, SKU)
    eventually(lambda: lookup(legacy)[0] == 200, "legacy confirmation reservation")
    legacy_before = lookup(legacy)[2]
    assert legacy_before["warehouse_id"] == WAREHOUSE
    inventory(path(legacy), 409, method="PUT", body=main_command)
    manage("stop", "inventory-worker")
    try:
        status, _, draft = post({"id": str(uuid4()), "customer_id": customer,
                                 "sku": SKU, "product_revision": "A", "pieces": "10"})
        assert status == 201
        inventory(path(draft), 409, method="PUT", body=main_command)
        first, second, west = [confirmed(customer, SKU) for _ in range(3)]
        target = path(first)
        inventory(target, 401, method="PUT", body=main_command, subject=None)
        inventory(target, 403, method="PUT", body=main_command, subject="synthetic-writer")
        inventory(target, 403, method="PUT", body=main_command, subject="synthetic-admission-no-sales")
        for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, ORGANIZATION)):
            inventory(target, 404, method="PUT", body=main_command, scope=scope)
        inventory(target, 409, method="PUT", body=dict(main_command, expected_order_revision=1))
        inventory(target, 409, method="PUT", body=dict(main_command, expected_warehouse_revision=1))
        inventory(target, 404, method="PUT", body=dict(main_command, warehouse_id=str(uuid4())))
        inventory(target.rsplit("/", 1)[0] + "/" + str(uuid4()), 404, method="PUT", body=main_command)

        barrier = Barrier(3, timeout=15)
        def place(order, command):
            barrier.wait()
            return inventory(path(order), (200, 201), method="PUT", body=command)

        with ThreadPoolExecutor(max_workers=3) as pool:
            results = [pool.submit(place, order, main_command) for order in (first, first, second)]
            same_line, duplicate, competing = [result.result() for result in results]
        assert sorted((same_line[0], duplicate[0])) == [200, 201]
        assert same_line[1] == duplicate[1] and competing[0] == 201
        main_outcomes = ((first, same_line[1]), (second, competing[1]))
        assert sorted(result["allocated"] for _, result in main_outcomes) == ["0", "7"]
        for order, outcome in main_outcomes:
            expected = [(main_bins["A"], 4), (main_bins["B"], 3)] if outcome["allocated"] == "7" else []
            check_outcome(order, main_command, outcome, expected)
        _, west_outcome = inventory(path(west), 201, method="PUT", body=west_command)
        check_outcome(west, west_command, west_outcome, [(west_bins["C"], 7)])
        inventory(target, 409, method="PUT", body=west_command)
        inventory(target, 403, method="PUT", body=main_command, subject="synthetic-admission-no-sales")
        for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, ORGANIZATION)):
            inventory(target, 404, scope=scope)
        assert lookup(first)[0] == 404  # No legacy projection or handoff for a located line.
    finally:
        manage("start", "inventory-worker")

    manage("restart", "inventory")
    wait_until_ready(INVENTORY)
    for order, outcome in (*main_outcomes, (west, west_outcome)):
        eventually(lambda: by_event(order, "sales_inbox") == 1, "original confirmation consumed")
        assert inventory(path(order), 200)[1] == outcome
    replayed = replay_confirmation(west)
    eventually(lambda: broker_request(f"$JS.API.CONSUMER.INFO.{STREAM}.inventory-sales-v1", {})
               ["ack_floor"]["stream_seq"] >= replayed, "located confirmation replay consumed")
    assert by_event(west, "sales_inbox") == 1
    check_altered_replay(west, replayed)
    assert inventory(path(west), 200, method="PUT", body=west_command)[1] == west_outcome
    assert lookup(legacy)[2] == legacy_before
    assert observe(main_command)["total"] == {"physical": "11", "available": "2", "reserved": "9"}
    assert observe(west_command)["total"] == {"physical": "9", "available": "2", "reserved": "7"}
    inventory(root + f"/stock-reservations/{hold}/settlement", 201, method="PUT",
              body={"action": "release", "reason": "Independent hold released"})
    assert observe(main_command, main_bins["B"])["total"] == {
        "physical": "5", "available": "2", "reserved": "3",
    }
    print("Scoped located admissions, independent commitments, concurrent retries and durable replay passed")


if __name__ == "__main__":
    main()

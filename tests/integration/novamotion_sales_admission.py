"""Exercise the Automation order and material plan on disposable owners."""

import base64
from copy import deepcopy
import json
import os
from pathlib import Path
import subprocess
from time import sleep
from uuid import UUID, uuid4, uuid5

from automation_receipt_broker import (
    COMMAND_STREAM, COMPLETION_SUBJECT, DISPATCH_COMMAND, DISPATCH_DURABLE, DISPATCH_RESULT,
    DISPATCH_RESULT_DURABLE, DURABLE as RECEIPT_DURABLE, PRODUCTION_DURABLE, SUBJECT as RECEIPT_SUBJECT,
)
from delivery import broker_probe, eventually
from diagnostics import ORIGIN as DIAGNOSTICS
from identity_fixture import (EXTERNAL_ORGANIZATION, ORGANIZATION, OTHER_TENANT, SCOPED_DEMO_SUBJECT,
                              TENANT, company_buyer, company_catalog, scoped_demo_principal, token)
from novamotion_companies import fixture_id
from novamotion_scenario import fixture_id as v1_fixture_id
from novamotion_supplier_quotes import DRAFTS, mapping_path, sample
from procurement_handoff import PROCUREMENT, STREAM as PLAN_STREAM, SUBJECT as PLAN_SUBJECT, acked as plan_acked, publish_fixture
from procurement_issuance import command_for
from sales_confirmation import STREAM, SUBJECT, js_query
from sales_inventory import COMPOSE, INVENTORY, WAREHOUSE, broker_request, manage
from smoke import base as MASTER_DATA
from smoke import mongo_eval, request, wait_until_ready


MANUFACTURING = f"http://127.0.0.1:{os.getenv('ERP4US_MANUFACTURING_PORT', '8090')}"
SALES = f"http://127.0.0.1:{os.getenv('ERP4US_SALES_PORT', '8092')}"
PRODUCTS = "/v1/manufacturing/products"
BOMS = "/v1/manufacturing/bom-revisions"
ORDERS = "/v1/sales/orders"
SKU = "NM2-AUT-00002"
REVISION = "A"
PRICE = "1290.00"
AUTOMATION_WAREHOUSE = "a295097f-937a-4fcb-99c8-6bf86ca3ad98"
COMPONENT = "NM2-AUT-00001"
AUTOMATION_COMPOSE = ["docker", "compose"]
AUTOMATION_POLICY = Path(__file__).with_name("fixtures") / "disposable-automation-budget-policy-v1.json"
RECEIPT_RELAY = "inventory-receipt-relay"
RECEIPT_WORKER = "procurement-receipt-worker"
COMPLETION_RELAY = "manufacturing-completion-relay"
PRODUCTION_WORKER = "inventory-production-worker"
PRODUCTION_OVERLAY = "tests/integration/compose.automation-production.yaml"
DISPATCH_OVERLAY = "tests/integration/compose.automation-dispatch.yaml"


def eur(amount):
    return {"amount": amount, "currency": "EUR"}


def call(origin, path, *, subject, scope, expected=200, body=None):
    data = body if body is None or isinstance(body, bytes) else json.dumps(body).encode()
    # Compose restarts and replay can span the lifetime of a fixture token.
    status, _, record = request(path, data, bearer=token(subject=subject), scope=scope, origin=origin)
    assert status == expected, (path, scope, expected, status)
    return record


def seed(organization, *, rejection=None):
    result = subprocess.run(
        ["docker", "compose", "run", "--rm", "-T", "--no-deps",
         "-e", f"ERP4US_SEED_ORGANIZATION={organization}", "manufacturing-seed",
         "seed-preview-automation-product"],
        capture_output=True, text=True, timeout=40,
    )
    output = result.stdout + result.stderr
    if rejection is None:
        assert result.returncode == 0, output
    else:
        assert result.returncode != 0 and rejection in output, output


def inventory_seed(*overrides, rejection=None):
    flags = [arg for value in overrides for arg in ("-e", value)]
    result = subprocess.run(
        ["docker", "compose", "run", "--rm", "-T", "--no-deps", *flags, "inventory-seed"],
        capture_output=True, text=True, timeout=40,
    )
    if rejection is None:
        assert result.returncode == 0, "Inventory proof seed failed"
    else:
        assert result.returncode != 0 and rejection in result.stderr, rejection


def stock(scope, warehouse=AUTOMATION_WAREHOUSE):
    selector = json.dumps({
        "_id.tenantId": scope[0], "_id.organizationId": scope[1], "_id.warehouseId": warehouse,
    })
    movement_selector = json.dumps({
        "_id.stock.tenantId": scope[0], "_id.stock.organizationId": scope[1],
        "_id.stock.warehouseId": warehouse,
    })
    return mongo_eval(COMPOSE, (
        "const inv = db.getSiblingDB('inventory');"
        f"const balances = inv.balances.find({selector}).sort({{'_id.catalogSku': 1}}).toArray();"
        f"print(JSON.stringify({{balances, movements: inv.stock_movements.countDocuments({movement_selector})}}));"
    ))


def quantities(snapshot):
    return [(row["_id"]["catalogSku"], row["_id"]["productRevision"], row["_id"]["unit"],
             row["onHand"], row["available"], row["expected"]) for row in snapshot["balances"]]


def delivery(order):
    message = js_query("MSG.GET", {"last_by_subj": SUBJECT}).get("message")
    if message:
        event = json.loads(base64.b64decode(message["data"]))
        if event["messageId"] == order["confirmation_event_id"]:
            return message
    return None


def acknowledged(seq):
    info = broker_request(f"$JS.API.CONSUMER.INFO.{STREAM}.inventory-sales-v1", {})
    return info["ack_floor"]["stream_seq"] >= seq


def replay_confirmation(order, scope):
    # Model a lost Sales outbox acknowledgement update, past the broker
    # deduplication window. The owner relay republishes the original event.
    selector = json.dumps({
        "tenant_id": scope[0], "organization_id": scope[1], "draft.id": order["id"],
        "confirmation.message_id": order["confirmation_event_id"], "confirmation.pending": False,
    })
    manage("stop", "sales-relay")
    try:
        assert mongo_eval(COMPOSE, ("print(db.getSiblingDB('sales').orders.updateOne("
                                  f"{selector}, {{$set: {{'confirmation.pending': true}},"
                                  "$unset: {'confirmation.published_at': ''}}).modifiedCount)")) == 1
        sleep(2.1)
    finally:
        manage("start", "sales-relay")


def automation_compose(*args):
    subprocess.run([*AUTOMATION_COMPOSE, *args], check=True, timeout=45)


def production_enabled():
    return PRODUCTION_OVERLAY in os.getenv("COMPOSE_FILE", "").split(":")


def dispatch_enabled():
    return DISPATCH_OVERLAY in os.getenv("COMPOSE_FILE", "").split(":")


def production_actor(role, scope):
    return {"subject": f"synthetic-automation-run-{role}", "scope": scope}


def production_paths(plan):
    order, line = plan["order_id"], plan["line_id"]
    reservation = f"/v1/inventory/reservations/{order}/{line}"
    readiness = f"{reservation}/material-plan/execution-readiness/{SKU}/{REVISION}"
    run = f"/v1/manufacturing/orders/{order}/lines/{line}/production-runs/{SKU}/{REVISION}"
    return reservation, readiness, run + "/release", run + "/completion"


def assert_readiness(plan, releaser, held):
    _, readiness, _, _ = production_paths(plan)
    view = call(INVENTORY, readiness, **releaser)
    assert view == {
        "order_id": plan["order_id"], "line_id": plan["line_id"], "plan_id": plan["id"],
        "sku": SKU, "revision": REVISION, "output_pieces": "3", "unit": "EA",
        "observed_at": view["observed_at"], "state": "ready" if held == 6 else "blocked",
        "inputs": [{"sku": COMPONENT, "revision": None, "required_pieces": "6",
                    "held_pieces": str(held), "missing_pieces": str(6 - held)}],
    }


def verify_production(plan, scope, timber, buyer, received):
    reservation, readiness, release, completion = production_paths(plan)
    releaser = production_actor("releaser", scope)
    completer = production_actor("completer", scope)
    assert_readiness(plan, releaser, 6)
    release_command = {"command_id": str(uuid4()), "expected_plan_id": plan["id"]}
    inputs = [{"sku": COMPONENT, "revision": None, "pieces": "6"}]
    for foreign in (timber, (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        call(INVENTORY, readiness, **{**releaser, "scope": foreign}, expected=403)
        call(MANUFACTURING, release, **{**releaser, "scope": foreign}, body=release_command, expected=403)
    call(INVENTORY, readiness, **buyer, expected=403)
    call(MANUFACTURING, release, **completer, body=release_command, expected=403)
    for field in ("order_id", "line_id"):
        call(MANUFACTURING, release.replace(plan[field], str(uuid4())), **releaser,
             body=release_command, expected=404)
    stale = {**release_command, "expected_plan_id": str(uuid4())}
    assert call(MANUFACTURING, release, **releaser, body=stale, expected=409) == {"code": "plan_changed"}

    wrong_warehouse = subprocess.run(
        [*AUTOMATION_COMPOSE, "run", "--rm", "-T", "--no-deps", "-e", f"INVENTORY_WAREHOUSE_ID={WAREHOUSE}",
         "inventory-production-init"], capture_output=True, text=True, timeout=40,
    )
    assert wrong_warehouse.returncode != 0 and "Automation proof warehouse mismatch" in wrong_warehouse.stderr
    automation_compose("run", "--rm", "-T", "--no-deps", "inventory-production-init")
    for user, secret, subject in (
        ("inventory_production", "AUTOMATION_PRODUCTION_PASSWORD", COMPLETION_SUBJECT),
        ("manufacturing_completion_relay", "AUTOMATION_COMPLETION_PASSWORD", COMPLETION_SUBJECT[:-1] + "2"),
    ):
        denied = broker_probe(COMPOSE, user, os.environ[secret], [f"PUB {subject} 2", "{}"])
        assert "Permissions Violation" in denied and subject in denied

    instructions = call(MANUFACTURING, release, **releaser, body=release_command, expected=201)
    assert instructions == {
        "state": "released", "run_id": instructions["run_id"], "released_at": instructions["released_at"],
        "order_id": plan["order_id"], "line_id": plan["line_id"], "plan_id": plan["id"],
        "sku": SKU, "revision": REVISION, "output_pieces": "3", "unit": "EA", "inputs": inputs,
    }
    actuals = {"command_id": str(uuid4()), "run_id": instructions["run_id"], "unit": "EA",
               "output_pieces": "3", "inputs": inputs}
    call(MANUFACTURING, completion, **releaser, body=actuals, expected=403)
    for foreign in (timber, (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        call(MANUFACTURING, completion, **{**completer, "scope": foreign}, body=actuals, expected=403)
    call(MANUFACTURING, completion, **completer, body={**actuals, "output_pieces": "2"}, expected=409)
    call(MANUFACTURING, completion, **completer, expected=404)
    saved = call(MANUFACTURING, completion, **completer, body=actuals, expected=202)
    assert saved["state"] == "completion_recorded" and saved["run_id"] == instructions["run_id"]
    assert saved["plan_id"] == plan["id"] and saved["inputs"] == inputs and saved["output_pieces"] == "3"
    assert stock(scope) == received, "Manufacturing cannot post Inventory stock"

    def recover():
        assert call(MANUFACTURING, release, **releaser, body=release_command) == instructions
        assert call(MANUFACTURING, completion, **completer, body=actuals) == saved
        assert call(MANUFACTURING, completion, **completer) == saved

    automation_compose("restart", "manufacturing", "inventory")
    wait_until_ready(MANUFACTURING)
    wait_until_ready(INVENTORY)
    recover()
    automation_compose("up", "--no-build", "-d", "--no-deps", COMPLETION_RELAY, PRODUCTION_WORKER)

    def delivered(after=0):
        message = js_query("MSG.GET", {"last_by_subj": COMPLETION_SUBJECT}).get("message")
        if not message or message["seq"] <= after:
            return None
        event = json.loads(base64.b64decode(message["data"]))
        assert (event["tenantId"], event["organizationId"]) == scope
        actor = str(uuid5(UUID(scope[1]), "synthetic-automation-run-completer"))
        assert event["actor"] == {"id": actor, "kind": "user"}
        assert event["payload"]["completionId"] == saved["completion_id"]
        info = broker_request(f"$JS.API.CONSUMER.INFO.{STREAM}.{PRODUCTION_DURABLE}", {})
        return message if info["ack_floor"]["stream_seq"] >= message["seq"] else None

    posted = eventually(delivered, "Automation production delivery acknowledged")
    expected_stock = stock(scope)
    assert expected_stock["movements"] == received["movements"] + 2
    assert quantities(expected_stock) == [(COMPONENT, None, "EA", 0, 0, 0), (SKU, REVISION, "EA", 3, 0, 0)]
    output = call(INVENTORY, reservation, **buyer)
    assert (output["reserved"], output["outstanding"], output["warehouse_id"]) == ("3", "0", AUTOMATION_WAREHOUSE)
    call(INVENTORY, readiness, **releaser, expected=409)
    posting_key = {"tenantId": scope[0], "organizationId": scope[1], "planId": plan["id"],
                   "sku": SKU, "revision": REVISION}
    posting = mongo_eval(COMPOSE, "const inv = db.getSiblingDB('inventory');"
                         f"print(JSON.stringify(inv.production_stock_postings.findOne({{_id: {json.dumps(posting_key)}}})));")
    assert posting["runId"] == saved["run_id"] and posting["completionId"] == saved["completion_id"]
    assert posting["warehouseId"] == AUTOMATION_WAREHOUSE and posting["salesHold"] == {"pieces": 3}
    movement_filter = json.dumps({"postingId": posting["postingId"], "_id.kind": "production-posting"})
    moves = mongo_eval(COMPOSE, "print(JSON.stringify(db.getSiblingDB('inventory').stock_movements"
                       f".find({movement_filter}).sort({{quantity: 1}}).toArray()))")
    assert [(row["_id"]["stock"]["catalogSku"], row["_id"]["stock"]["warehouseId"], row["quantity"])
            for row in moves] == [(COMPONENT, AUTOMATION_WAREHOUSE, -6), (SKU, AUTOMATION_WAREHOUSE, 3)]

    completion_selector = json.dumps({"_id.tenantId": scope[0], "_id.organizationId": scope[1],
                                      "_id.orderId": plan["order_id"], "_id.lineId": plan["line_id"],
                                      "outbox.pending": False,
                                      "outbox.messageId": json.loads(base64.b64decode(posted["data"]))["messageId"]})
    completions = "db.getSiblingDB('manufacturing').production_run_completions"
    eventually(lambda: mongo_eval(COMPOSE, f"print({completions}.countDocuments({completion_selector}))") == 1,
               "Manufacturing completion publication marker")
    automation_compose("stop", COMPLETION_RELAY, PRODUCTION_WORKER)
    # Model loss of the relay's acknowledgment marker; re-deliver the same
    # owner fact beyond the broker deduplication window.
    assert mongo_eval(COMPOSE, f"print({completions}.updateOne("
                      f"{completion_selector}, {{$set: {{'outbox.pending': true}},"
                      "$unset: {'outbox.publishedAt': ''}}).modifiedCount)") == 1
    sleep(2.1)
    automation_compose("start", COMPLETION_RELAY, PRODUCTION_WORKER)
    replay = eventually(lambda: delivered(posted["seq"]), "Automation production replay acknowledged")
    assert replay["data"] == posted["data"]
    assert stock(scope) == expected_stock and call(INVENTORY, reservation, **buyer) == output
    recover()
    return posting


def dispatch_delivery(stream, subject, durable, after=0):
    message = broker_request(f"$JS.API.STREAM.MSG.GET.{stream}", {"last_by_subj": subject}).get("message")
    if not message or message["seq"] <= after:
        return None
    info = broker_request(f"$JS.API.CONSUMER.INFO.{stream}.{durable}", {})
    return message if info["ack_floor"]["stream_seq"] >= message["seq"] else None


def verify_dispatch(plan, production, scope, timber, legacy, buyer):
    order, line = plan["order_id"], plan["line_id"]
    detail = f"{ORDERS}/{order}"
    path = f"{detail}/lines/{line}/dispatch"
    dispatcher = {"subject": "synthetic-automation-dispatcher", "scope": scope}
    confirmer = {"subject": "synthetic-automation-confirmer", "scope": scope}
    saved_order = call(SALES, detail, **dispatcher)
    assert saved_order["line"]["shipment_terms"] == "ship-complete"
    reservation, _, _, _ = production_paths(plan)
    held = call(INVENTORY, reservation, **buyer)
    before = stock(scope)
    assert held["reserved"] == "3" and held["warehouse_id"] == AUTOMATION_WAREHOUSE
    command = {"command_id": str(uuid4()), "expected_revision": saved_order["revision"], "pieces": "3"}
    call(SALES, path, **dispatcher, expected=404)
    call(SALES, path, **confirmer, body=command, expected=403)
    call(SALES, path, **legacy, expected=403)
    for foreign in (timber, (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        actor = {**dispatcher, "scope": foreign}
        call(SALES, path, **actor, expected=403)
        call(SALES, path, **actor, body=command, expected=403)
    call(SALES, f"{detail}/lines/{uuid4()}/dispatch", **dispatcher, body=command, expected=404)
    for change, code in (({"pieces": "2"}, "ship_complete_required"),
                         ({"expected_revision": 1}, "order_changed")):
        assert call(SALES, path, **dispatcher, body={**command, **change}, expected=409) == {"code": code}
    call(SALES, path, **dispatcher, expected=404)

    for service in ("inventory-execution-init", "sales-execution-init"):
        automation_compose("run", "--rm", "-T", "--no-deps", service)
    for user, secret, forbidden in (
        ("sales_dispatch_relay", "AUTOMATION_DISPATCH_PUBLISH_PASSWORD", DISPATCH_RESULT),
        ("inventory_dispatch_relay", "AUTOMATION_DISPATCH_RESULT_PUBLISH_PASSWORD", DISPATCH_COMMAND),
    ):
        denied = broker_probe(COMPOSE, user, os.environ[secret], [f"PUB {forbidden} 2", "{}"])
        assert "Permissions Violation" in denied and forbidden in denied

    pending = call(SALES, path, **dispatcher, body=command, expected=202)
    assert pending == {
        "state": "pending", "dispatch_id": pending["dispatch_id"], "order_id": order, "line_id": line,
        "order_revision": saved_order["revision"], "terms": "ship-complete", "sku": SKU,
        "product_revision": REVISION, "unit": "EA", "pieces": "3", "requested_at": pending["requested_at"],
    }
    automation_compose("restart", "sales")
    wait_until_ready(SALES)
    assert call(SALES, path, **dispatcher, body=command) == pending
    assert call(SALES, path, **confirmer) == pending
    assert stock(scope) == before and call(INVENTORY, reservation, **buyer) == held

    command_roles = ("sales-dispatch-relay", "inventory-dispatch-worker")
    result_roles = ("inventory-dispatch-result-relay", "sales-dispatch-result-worker")
    automation_compose("up", "--no-build", "-d", "--no-deps", *command_roles)
    request_message = eventually(lambda: dispatch_delivery(COMMAND_STREAM, DISPATCH_COMMAND, DISPATCH_DURABLE),
                                 "Automation dispatch command acknowledged")
    request_event = json.loads(base64.b64decode(request_message["data"]))
    actor_id = str(uuid5(UUID(scope[1]), dispatcher["subject"]))
    assert (request_event["tenantId"], request_event["organizationId"]) == scope
    assert request_event["actor"] == {"id": actor_id, "kind": "user"}
    assert request_event["payload"] == {
        "dispatchId": pending["dispatch_id"], "orderId": order, "lineId": line,
        "confirmationEventId": saved_order["confirmation_event_id"], "sku": SKU,
        "productRevision": REVISION, "unit": "EA", "pieces": "3",
    }
    after = stock(scope)
    assert after["movements"] == before["movements"] + 1
    assert quantities(after) == [(COMPONENT, None, "EA", 0, 0, 0), (SKU, REVISION, "EA", 0, 0, 0)]
    assert call(INVENTORY, reservation, **buyer) == {**held, "reserved": "0"}
    assert call(SALES, path, **dispatcher) == pending

    automation_compose("up", "--no-build", "-d", "--no-deps", *result_roles)
    result_message = eventually(lambda: dispatch_delivery(STREAM, DISPATCH_RESULT, DISPATCH_RESULT_DURABLE),
                                "Automation dispatch posting acknowledged by Sales")
    result_event = json.loads(base64.b64decode(result_message["data"]))
    posting_id = result_event["payload"]["postingId"]
    assert (result_event["tenantId"], result_event["organizationId"]) == scope
    assert result_event["causationId"] == request_event["messageId"]
    assert result_event["payload"] == {**request_event["payload"], "postingId": posting_id}
    shipped = {**pending, "state": "shipped", "posting_id": posting_id, "posted_at": result_event["timestamp"]}
    assert call(SALES, path, **confirmer) == shipped

    inv = "db.getSiblingDB('inventory')"
    sales = "db.getSiblingDB('sales').dispatches"
    line_key = json.dumps(production["reservationKey"])
    row = mongo_eval(COMPOSE, f"print(JSON.stringify({inv}.reservations.findOne({{_id: {line_key}}})))")
    assert (row["materialPlanId"], row["productionGuard"], row["dispatchPostingId"]) == (
        plan["id"], production["postingId"], posting_id)
    moves = mongo_eval(COMPOSE, f"print(JSON.stringify({inv}.stock_movements"
                       f".find({{postingId: {json.dumps(posting_id)}, '_id.kind': 'dispatch-posting'}}).toArray()))")
    assert len(moves) == 1
    assert moves[0]["_id"]["stock"] == row["stock"]
    assert (moves[0]["_id"]["dispatchId"], moves[0]["quantity"], moves[0]["actor"]) == (
        pending["dispatch_id"], -3, actor_id)

    # Lose both relay markers, then re-deliver identical committed bytes beyond
    # JetStream's deduplication window. All four roles reopen their owner stores.
    markers = [(records, json.dumps({**selector, "outbox.pending": False})) for records, selector in (
        (sales, {"_id": pending["dispatch_id"], "tenant_id": scope[0], "organization_id": scope[1]}),
        (f"{inv}.dispatch_stock_postings", {"_id": production["reservationKey"], "postingId": posting_id}),
    )]
    for records, selector in markers:
        eventually(lambda: mongo_eval(COMPOSE, f"print({records}.countDocuments({selector}))") == 1,
                   f"{records} publication marker")
    automation_compose("stop", *command_roles, *result_roles)
    for records, selector in markers:
        assert mongo_eval(COMPOSE, f"print({records}.updateOne({selector},"
                          " {$set: {'outbox.pending': true}}).modifiedCount)") == 1
    sleep(2.1)
    automation_compose("start", *command_roles, *result_roles)
    for stream, subject, durable, original in (
        (COMMAND_STREAM, DISPATCH_COMMAND, DISPATCH_DURABLE, request_message),
        (STREAM, DISPATCH_RESULT, DISPATCH_RESULT_DURABLE, result_message),
    ):
        replay = eventually(lambda: dispatch_delivery(stream, subject, durable, original["seq"]),
                            f"replayed {durable} delivery acknowledged")
        assert replay["data"] == original["data"]
    assert call(SALES, path, **dispatcher, body=command) == shipped
    assert call(SALES, path, **dispatcher, body={**command, "command_id": str(uuid4())}, expected=409) == {
        "code": "dispatch_conflict"}
    assert call(SALES, detail, **dispatcher) == saved_order
    assert stock(scope) == after and call(INVENTORY, reservation, **buyer) == {**held, "reserved": "0"}
    automation_compose("stop", *command_roles, *result_roles)


def verify_receiving(proposal, purchase_path, order, line, scope, timber, legacy, issuer):
    receiver = {"subject": "synthetic-automation-receiver", "scope": scope}
    order_id, line_id = order["purchase_order_id"], line["purchase_line_id"]
    plan_id = proposal["plan_id"]
    sales_path = f"/v1/inventory/reservations/{proposal['order_id']}/{proposal['line_id']}/material-plan"
    receiving_path = f"{sales_path}/purchase-orders/{order_id}/lines/{line_id}/receipts"
    intent_path = receiving_path + "/intent"
    status_path = f"{purchase_path}/{order_id}/lines/{line_id}/receipt-status"
    first_request = {"pieces": "1", "acknowledged_receipt_id": None}
    base = stock(scope)

    def status():
        return call(PROCUREMENT, status_path, **issuer)

    def check_directory(view):
        page = call(PROCUREMENT, f"/v1/procurement/purchase-orders?purchase_order_id={order_id}", **issuer)
        assert page["next_cursor"] is None and len(page["items"]) == 1
        entry = page["items"][0]
        assert entry["plan_id"] == plan_id and entry["state"] == "issued"
        assert entry["purchase_order_number"].startswith("PO-")
        assert entry["receipt_evidence"] == [{
            field: view[field] for field in ("purchase_line_id", "state", "received_pieces",
                                             "through_receipt_sequence", "projected_at")
        }]

    common = {"purchase_order_id": order_id, "purchase_line_id": line_id,
              "unit": "EA", "ordered_pieces": "4"}
    unknown = {**common, "state": "unknown", "received_pieces": None, "open_pieces": None,
               "through_receipt_sequence": None, "projected_at": None}
    assert status() == unknown
    check_directory(unknown)
    for foreign in (timber, (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        call(INVENTORY, intent_path, **{**receiver, "scope": foreign}, body=first_request, expected=403)
        call(PROCUREMENT, status_path, **{**issuer, "scope": foreign}, expected=403)
    call(INVENTORY, intent_path, **issuer, body=first_request, expected=403)
    call(PROCUREMENT, status_path, **receiver, expected=403)
    call(PROCUREMENT, status_path, **legacy, expected=403)
    for field in (line_id, order_id, proposal["line_id"]):
        wrong = receiving_path.replace(field, str(uuid4()))
        call(INVENTORY, wrong + "/intent", **receiver, body=first_request, expected=404)
    call(PROCUREMENT, status_path.replace(line_id, str(uuid4())), **issuer, expected=404)
    assert stock(scope) == base

    invalid = subprocess.run(
        [*AUTOMATION_COMPOSE, "run", "--rm", "-T", "--no-deps",
         "-e", f"PROCUREMENT_ORGANIZATION_ID={timber[1]}", "procurement-receipt-init"],
        capture_output=True, text=True, timeout=40,
    )
    assert invalid.returncode != 0 and "require an explicit, exact scope" in invalid.stderr
    automation_compose("run", "--rm", "-T", "--no-deps", "procurement-receipt-init")
    # The receipt consumer principal can pull/ack its durable but cannot publish a receipt.
    denied = broker_probe(COMPOSE, "procurement_automation_receipts",
                          os.environ["AUTOMATION_RECEIPT_PULL_PASSWORD"],
                          [f"PUB {RECEIPT_SUBJECT} 2", "{}"])
    assert "Permissions Violation" in denied and RECEIPT_SUBJECT in denied

    def post_lot(pieces, acknowledged, sequence, total, remaining):
        prepare = {"pieces": pieces, "acknowledged_receipt_id": acknowledged}
        intent = call(INVENTORY, intent_path, **receiver, body=prepare, expected=201)
        assert intent == {"state": "prepared", "receipt_id": intent["receipt_id"], "pieces": pieces}
        assert call(INVENTORY, intent_path, **receiver, body=prepare) == intent
        command = {"receipt_id": intent["receipt_id"], "pieces": pieces}
        call(INVENTORY, receiving_path.replace(line_id, str(uuid4())), **receiver, body=command, expected=409)
        receipt = call(INVENTORY, receiving_path, **receiver, body=command, expected=201)
        assert receipt["pieces"] == pieces and receipt["receipt_id"] == command["receipt_id"]
        allocation = receipt["allocation_after"]
        assert allocation == {
            "plan_id": plan_id, "purchase_order_id": order_id, "purchase_line_id": line_id,
            "sku": COMPONENT, "revision": None, "unit": "EA", "through_receipt_sequence": sequence,
            "receipt_allocated_pieces": str(total), "line_open_pieces": str(remaining),
            "plan_held_pieces": str(total + 2), "plan_remaining_shortage_pieces": str(remaining),
        }
        assert call(INVENTORY, receiving_path, **receiver) == allocation
        snapshot = stock(scope)
        assert snapshot["movements"] == base["movements"] + sequence
        assert quantities(snapshot) == [(COMPONENT, None, "EA", total + 2, 0, 0),
                                       (SKU, REVISION, "EA", 0, 0, 0)]
        return command, receipt

    def published(command, sequence):
        message = js_query("MSG.GET", {"last_by_subj": RECEIPT_SUBJECT}).get("message")
        if not message:
            return None
        event = json.loads(base64.b64decode(message["data"]))
        if event["payload"]["receiptId"] != command["receipt_id"]:
            return None
        assert (event["sourceService"], event["tenantId"], event["organizationId"]) == (
            "erp4us.inventory", *scope,
        )
        assert event["payload"] == {
            "receiptId": command["receipt_id"], "planId": plan_id, "purchaseOrderId": order_id,
            "purchaseLineId": line_id, "sku": COMPONENT, "revision": None, "unit": "EA",
            "pieces": command["pieces"], "receiptSequence": sequence,
        }
        return message

    def receipt_acked(message):
        info = broker_request(f"$JS.API.CONSUMER.INFO.{STREAM}.{RECEIPT_DURABLE}", {})
        return info["ack_floor"]["stream_seq"] >= message["seq"]

    def observation(total, remaining, sequence):
        view = status()
        if view["through_receipt_sequence"] != sequence:
            return None
        assert view == {**common, "state": "observed", "received_pieces": str(total),
                        "open_pieces": str(remaining), "through_receipt_sequence": sequence,
                        "projected_at": view["projected_at"]}
        assert view["projected_at"]
        return view

    # Post the first lot with no relay or consumer. Restart Inventory before
    # publication to establish that both stock and the pending fact are durable.
    first, first_receipt = post_lot("1", None, 1, 1, 3)
    if production_enabled():
        plan = {"id": plan_id, "order_id": proposal["order_id"], "line_id": proposal["line_id"]}
        releaser = production_actor("releaser", scope)
        assert_readiness(plan, releaser, 3)
        _, _, release, _ = production_paths(plan)
        blocked = call(MANUFACTURING, release, **releaser, expected=409,
                       body={"command_id": str(uuid4()), "expected_plan_id": plan_id})
        assert blocked == {"code": "inputs_blocked"}
    assert status() == unknown and published(first, 1) is None
    automation_compose("restart", "inventory")
    wait_until_ready(INVENTORY)
    assert call(INVENTORY, receiving_path, **receiver, body=first) == first_receipt
    automation_compose("up", "--no-build", "-d", "--no-deps", RECEIPT_RELAY, RECEIPT_WORKER)
    one = eventually(lambda: published(first, 1), "first committed Automation receipt publication")
    eventually(lambda: receipt_acked(one), "first receipt durable acknowledgement")
    partial = observation(1, 3, 1)
    assert partial
    check_directory(partial)

    automation_compose("stop", RECEIPT_WORKER)
    call(INVENTORY, intent_path, **receiver, body={"pieces": "4", "acknowledged_receipt_id": first["receipt_id"]},
         expected=409)
    second, second_receipt = post_lot("3", first["receipt_id"], 2, 4, 0)
    two = eventually(lambda: published(second, 2), "second committed Automation receipt publication")
    assert status() == partial, "the owner observation must not anticipate an undelivered lot"
    automation_compose("start", RECEIPT_WORKER)
    eventually(lambda: receipt_acked(two), "second receipt durable acknowledgement")
    complete = observation(4, 0, 2)
    assert complete
    check_directory(complete)

    selector = json.dumps({
        "_id.tenantId": scope[0], "_id.organizationId": scope[1], "_id.receiptId": second["receipt_id"],
        "state": "confirmed", "outbox.pending": False,
    })
    eventually(lambda: mongo_eval(COMPOSE, "print(db.getSiblingDB('inventory').purchase_receipts"
                                  f".countDocuments({selector}))"), "Inventory publication marker")
    automation_compose("stop", RECEIPT_RELAY, RECEIPT_WORKER)
    # Simulate lost publication acknowledgement after the broker's deduplication
    # window. Only Inventory's own outbox marker is rewound.
    assert mongo_eval(COMPOSE, "print(db.getSiblingDB('inventory').purchase_receipts.updateOne("
                      f"{selector}, {{$set: {{'outbox.pending': true}},"
                      "$unset: {'outbox.publishedAt': ''}}).modifiedCount)") == 1
    sleep(2.1)
    automation_compose("restart", "inventory", "procurement")
    wait_until_ready(INVENTORY)
    wait_until_ready(PROCUREMENT)
    assert status() == complete
    call(INVENTORY, receiving_path, **receiver, body=first, expected=409)
    assert call(INVENTORY, receiving_path, **receiver, body=second) == second_receipt
    automation_compose("start", RECEIPT_RELAY, RECEIPT_WORKER)

    def replayed():
        message = published(second, 2)
        return message if message and message["seq"] > two["seq"] else None

    replay = eventually(replayed, "original committed receipt bytes republished")
    assert replay["data"] == two["data"]
    eventually(lambda: receipt_acked(replay), "replayed receipt acknowledged")
    assert status() == complete
    assert stock(scope)["movements"] == base["movements"] + 2
    movements = mongo_eval(COMPOSE, "print(JSON.stringify(db.getSiblingDB('inventory').stock_movements"
                           f".find({json.dumps({'planId': plan_id, '_id.kind': 'purchase-receipt'})})"
                           ".sort({quantity: 1}).toArray()))")
    assert [(row["_id"]["receiptId"], row["_id"]["stock"]["warehouseId"], row["quantity"])
            for row in movements] == [(first["receipt_id"], AUTOMATION_WAREHOUSE, 1),
                                      (second["receipt_id"], AUTOMATION_WAREHOUSE, 3)]
    automation_compose("stop", RECEIPT_RELAY, RECEIPT_WORKER)
    if production_enabled():
        buyer = {"subject": "synthetic-automation-allocator", "scope": scope}
        checkpoint = call(INVENTORY, receiving_path + "/checkpoint", **receiver)
        production = verify_production(plan, scope, timber, buyer, stock(scope))
        assert call(INVENTORY, receiving_path, **receiver, expected=409) == {"code": "plan_ineligible"}
        assert call(INVENTORY, receiving_path, **receiver, body=second) == second_receipt
        after = call(INVENTORY, receiving_path + "/checkpoint", **receiver)
        assert after.pop("observed_at") and checkpoint.pop("observed_at") and after == checkpoint
        assert status() == complete
        if dispatch_enabled():
            verify_dispatch(plan, production, scope, timber, legacy, buyer)
            if os.getenv("ERP4US_TEST_SCOPED_DEMO") == "1":
                verify_scoped_demo(plan, scope, timber, receiving_path, purchase_path, status_path)


def verify_scoped_demo(plan, scope, timber, receiving_path, purchase_path, status_path):
    # Claims and browser headers must not become owner permissions.
    bearer = token(subject=SCOPED_DEMO_SUBJECT, roles=["admin"], realm_access={"roles": ["admin"]})
    forged_headers = {"X-Erp4us-Role": "admin", "X-Erp4us-Permissions": "platform.service.restart"}

    def owner(origin, path, *, status=200, selectors=scope, body=None, credential=bearer):
        data = None if body is None else json.dumps(body).encode()
        actual, headers, result = request(path, data, bearer=credential, scope=selectors,
                                          origin=origin, extra_headers=forged_headers)
        assert actual == status, (path, selectors, status, actual)
        return headers, result

    session = owner(MASTER_DATA, "/v1/session", selectors=None)[1]
    profile = scoped_demo_principal()
    assert {key: session[key] for key in profile} == profile
    article = owner(MASTER_DATA, f"/v1/articles:find-by-sku?sku={COMPONENT}")[1]
    assert article["sku"] == COMPONENT
    reservation, _, release, completion = production_paths(plan)
    saved_plan = owner(INVENTORY, reservation + "/material-plan")[1]
    assert {key: saved_plan[key] for key in plan} == plan
    assert owner(MANUFACTURING, completion)[1]["state"] == "completion_recorded"
    proposal = f"/v1/procurement/proposals/by-plan/{plan['id']}"
    assert owner(PROCUREMENT, proposal)[1]["plan_id"] == plan["id"]
    purchase = owner(PROCUREMENT, purchase_path)[1]
    assert purchase["state"] == "issued"
    status = owner(PROCUREMENT, status_path)[1]
    assert (status["received_pieces"], status["open_pieces"]) == ("4", "0")
    owner(INVENTORY, receiving_path + "/checkpoint", status=403)
    dispatch = f"{ORDERS}/{plan['order_id']}/lines/{plan['line_id']}/dispatch"
    shipped = owner(SALES, dispatch)[1]
    assert (shipped["state"], shipped["pieces"]) == ("shipped", "3")

    saved_order = owner(SALES, f"{ORDERS}/{plan['order_id']}")[1]
    draft = {"id": str(uuid4()), "customer_id": saved_order["customer"]["id"],
             "sku": SKU, "product_revision": REVISION, "quantity": {"value": "1", "unit": "EA"}}
    saved = owner(SALES, ORDERS, status=201, body=draft)[1]
    assert (saved["id"], saved["status"], saved["total"]) == (draft["id"], "draft", eur(PRICE))
    assert owner(SALES, ORDERS, body=draft)[1] == saved
    detail = f"{ORDERS}/{draft['id']}"
    owner(SALES, detail + "/confirmation", status=403,
          body={"command_id": str(uuid4()), "expected_revision": 1})
    assert owner(SALES, detail)[1] == saved
    for selectors in (timber, (OTHER_TENANT, scope[1])):
        for origin, path in ((MASTER_DATA, "/v1/articles"), (SALES, detail),
                             (INVENTORY, reservation), (MANUFACTURING, completion),
                             (PROCUREMENT, proposal)):
            owner(origin, path, status=403, selectors=selectors)
        owner(SALES, ORDERS, status=403, selectors=selectors, body=draft)

    inventory_before = stock(scope)
    for origin, path in ((SALES, dispatch), (MANUFACTURING, release), (MANUFACTURING, completion),
                         (INVENTORY, receiving_path), (PROCUREMENT, purchase_path)):
        owner(origin, path, status=403, body={})
    for stage in ("department", "budget"):
        owner(PROCUREMENT, proposal + "/approval", status=403,
              body={**command_for(purchase), "stage_key": stage})
    owner(PROCUREMENT, purchase_path + "/receipt-source", status=403)
    assert stock(scope) == inventory_before and owner(SALES, dispatch)[1] == shipped

    health = "/v1/admin/application-health"
    headers, report = owner(DIAGNOSTICS, health, selectors=None)
    assert headers["Cache-Control"] == "no-store"
    assert set(report) == {"observed_at_unix_ms", "application_checks", "jetstream", "article_relay_heartbeat"}
    assert {item["service"] for item in report["application_checks"]} == {"master-data", "manufacturing", "jetstream"}
    headers, runtime = owner(DIAGNOSTICS, "/v1/admin/runtime", selectors=None)
    assert headers["Cache-Control"] == "no-store"
    assert runtime == {"state": "unavailable", "observed_at_unix_ms": None,
                       "expires_at_unix_ms": None, "services": None}
    owner(DIAGNOSTICS, "/v1/admin/diagnostic-logs", status=403, selectors=None)
    target = {"deployment_id": str(uuid4()), "service_id": "manufacturing"}
    owner(DIAGNOSTICS, "/v1/admin/service-restarts:preview", status=403, selectors=None, body=target)
    owner(DIAGNOSTICS, "/v1/admin/service-restarts:execute", status=403, selectors=None,
          body={"target": target, "preview_id": str(uuid4()), "confirm_restart": True})

    owner(DIAGNOSTICS, health, status=403, selectors=None,
          credential=token(subject="synthetic-automation-seller", roles=["admin"]))
    owner(SALES, detail, status=403, credential=token(subject="synthetic-platform"))
    owner(SALES, detail, status=403, credential=token(subject="synthetic-automation-receiver"))
    print("Scoped Demo: live business reads, non-binding draft replay, diagnostics and owner denials passed")


def review_shortage_terms(automation, scope, timber, proposal_path, proposal, legacy, reader):
    buyer = {"subject": company_buyer(automation), "scope": scope}
    assert call(PROCUREMENT, proposal_path, **buyer) == proposal
    path, binding, terms = sample(automation, 1)
    assert call(MASTER_DATA, mapping_path(binding), **buyer) == {"articleId": terms["article_id"]}
    article_path = f"/v1/articles/{terms['article_id']}"
    article = call(MASTER_DATA, article_path, **buyer)
    assert (article["tenant_id"], article["organization_id"]) == scope
    assert article["sku"] == COMPONENT
    supplier = call(MASTER_DATA, f"/v1/partners/{terms['supplier_id']}", **buyer)
    assert (supplier["tenant_id"], supplier["organization_id"]) == scope
    assert supplier["code"] == "NM2-AUT-SUPPLIER" and supplier["roles"] == ["supplier"]
    quote = call(PROCUREMENT, path, **buyer)
    assert quote["status"] == "draft"
    saved = quote["calculation"]["terms"]
    assert (saved["article_id"], saved["supplier_id"], saved["quote_reference"]) == (
        article["id"], supplier["id"], "NM2-AUT-Q-00001",
    )
    assert quote["calculation"]["stock_quantity"] == {"value": "12", "unit": "EA"}
    # Explicit test buyer input for this shortage; no supplier communication
    # and no commercial values copied or prorated from the 12 EA draft.
    fixture_terms = {
        "article_id": article["id"], "supplier_id": supplier["id"],
        "quote_reference": "SYNTHETIC-AUTOMATION-SHORTAGE-4EA",
        "quantity": {"value": "4", "unit": "EA"},
        "unit_price": {"amount": "237.25", "currency": "EUR", "per": {"value": "1", "unit": "EA"}},
    }

    def save_quote(quote_terms):
        target = f"{DRAFTS}/{uuid4()}/configured-units"
        review = call(PROCUREMENT, target + "/preview", **buyer, body=quote_terms)
        call(PROCUREMENT, target, **buyer, expected=404)
        command = {"terms": quote_terms, "review_token": review["review_token"]}
        saved = call(PROCUREMENT, target, **buyer, body=command, expected=201)
        assert saved["status"] == "draft" and saved["calculation"] == review["calculation"]
        return target, command, saved

    quote_path, quote_command, fixture_quote = save_quote(fixture_terms)
    calculation = fixture_quote["calculation"]
    assert calculation["terms"] == fixture_terms
    assert calculation["stock_quantity"] == {"value": "4", "unit": "EA"}
    assert calculation["rounded_net"] == {"amount": "949.00", "currency": "EUR"}
    assert fixture_quote["draft_id"] != quote["draft_id"]
    _, other_binding, _ = sample(automation, 2)
    _, _, other_supplier_quote = save_quote({
        **fixture_terms, "supplier_id": other_binding["supplierId"],
        "quote_reference": "SYNTHETIC-AUTOMATION-WRONG-SUPPLIER-PROBE",
    })

    terms_path = proposal_path + "/terms"
    line = proposal["lines"][0]
    key = {field: line[field] for field in ("sku", "revision")}
    terms_command = {"command_id": str(uuid4()), "expected_revision": 0, "lines": [
        {**key, "supplier_id": supplier["id"], "unit_price": fixture_terms["unit_price"]["amount"]},
    ]}
    terms_revision = call(PROCUREMENT, terms_path, **buyer, body=terms_command, expected=201)
    assert terms_revision == {
        "proposal_id": proposal["proposal_id"], "plan_id": proposal["plan_id"], "revision": 1,
        "status": "draft", "currency": "EUR", "total": "949.00",
        "lines": [{**line, "supplier": calculation["supplier"], "unit_price": "237.25", "line_total": "949.00"}],
    }

    selection_path = terms_path + "/configured-quote"
    select = {**key, "command_id": str(uuid4()), "expected_revision": 1, "quote_draft_id": fixture_quote["draft_id"]}
    call(PROCUREMENT, selection_path, **reader, body=select, expected=403)
    for foreign in (timber, (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        call(PROCUREMENT, selection_path, **{**buyer, "scope": foreign}, body=select, expected=403)
    call(PROCUREMENT, selection_path, **legacy, body=select, expected=404)
    call(PROCUREMENT, quote_path, **legacy, expected=404)
    for ineligible in (quote, other_supplier_quote):
        call(PROCUREMENT, selection_path, **buyer, body={**select, "quote_draft_id": ineligible["draft_id"]},
             expected=409)
    assert call(PROCUREMENT, terms_path, **buyer) == terms_revision
    selection = call(PROCUREMENT, selection_path, **buyer, body=select, expected=201)
    assert selection == {
        **key, "plan_id": proposal["plan_id"], "terms_revision": 2, "quote_draft_id": fixture_quote["draft_id"],
        "calculation": calculation, "compatible_with_issuance": True,
    }

    # Advance only the Article evidence revision through its owner. New
    # selection fails on stale evidence; committed history remains readable.
    roles_path = article_path + "/unit-roles"
    roles = call(MASTER_DATA, roles_path, **buyer)
    assert "purchase_pack_rule" not in roles
    assert roles["purchase"] == roles["sales"] == {**roles["stock"], "stock_per_unit": "1"}
    updated = call(MASTER_DATA, roles_path, subject="synthetic-automation-unit-role-steward",
                   scope=scope, body={"expected_revision": roles["revision"], "stock": roles["stock"]}, expected=201)
    assert updated == {**roles, "revision": roles["revision"] + 1}
    for expected_revision in (1, 2):
        call(PROCUREMENT, selection_path, **buyer,
             body={**select, "command_id": str(uuid4()), "expected_revision": expected_revision}, expected=409)

    # Review the same buyer inputs with current owner evidence. Reselect using
    # the current terms revision; the original quote and selection stay frozen.
    current_path, current_command, current_quote = save_quote(fixture_terms)
    assert current_quote["draft_id"] != fixture_quote["draft_id"]
    assert current_quote["calculation"] == {
        **calculation, "unit_roles": {**calculation["unit_roles"], "revision": updated["revision"]},
    }
    assert calculation["unit_roles"]["revision"] == roles["revision"]
    reselect = {**select, "command_id": str(uuid4()), "expected_revision": 2,
                "quote_draft_id": current_quote["draft_id"]}
    selected = call(PROCUREMENT, selection_path, **buyer, body=reselect, expected=201)
    assert selected == {**selection, "terms_revision": 3, "quote_draft_id": current_quote["draft_id"],
                        "calculation": current_quote["calculation"]}

    def verify_committed_terms():
        assert call(PROCUREMENT, proposal_path, **buyer) == proposal
        assert call(PROCUREMENT, quote_path, **buyer, body=quote_command) == fixture_quote
        assert call(PROCUREMENT, current_path, **buyer, body=current_command) == current_quote
        assert call(PROCUREMENT, terms_path, **buyer, body=terms_command) == terms_revision
        assert call(PROCUREMENT, selection_path, **buyer, body=select) == selection
        assert call(PROCUREMENT, selection_path, **buyer, body=reselect) == selected
        assert call(PROCUREMENT, terms_path, **buyer) == {**terms_revision, "revision": 3}
        assert call(PROCUREMENT, selection_path + "?terms_revision=1", **buyer) == []
        assert call(PROCUREMENT, selection_path + "?terms_revision=2", **buyer) == [selection]
        assert call(PROCUREMENT, selection_path + "?terms_revision=3", **buyer) == [selected]
        call(PROCUREMENT, selection_path + "?terms_revision=4", **buyer, expected=404)
        assert call(PROCUREMENT, path, **buyer) == quote

    verify_committed_terms()
    return current_quote, verify_committed_terms


def approve_and_issue_shortage(proposal_path, proposal, quote, automation, scope, timber, legacy, v1_path):
    def principal(role):
        return {"subject": f"synthetic-automation-{role}", "scope": scope}

    buyer = {"subject": company_buyer(automation), "scope": scope}
    department = principal("department-approver")
    budget = principal("budget-approver")
    issuer = principal("purchase-issuer")
    receiver = principal("receipt-source-reader")
    approval_path = proposal_path + "/approval"
    purchase_path = proposal_path + "/purchase-orders"
    source_path = purchase_path + "/receipt-source"
    policy = json.loads(AUTOMATION_POLICY.read_text())
    assert (policy["tenant_id"], policy["organization_id"]) == scope
    terms = call(PROCUREMENT, proposal_path + "/terms", **buyer)
    assert (terms["revision"], terms["total"]) == (3, "949.00")
    pending = {
        "proposal_id": proposal["proposal_id"], "plan_id": proposal["plan_id"], "terms_revision": terms["revision"],
        "policy_id": policy["policy_id"], "policy_revision": policy["revision"], "currency": "EUR",
        "total": "949.00", "state": "pending",
        "stages": [{"key": stage, "state": "pending"} for stage in ("department", "budget")],
    }
    issue = command_for(pending)
    first = {**command_for(pending), "stage_key": "department"}
    second = {**command_for(pending), "stage_key": "budget"}

    call(PROCUREMENT, approval_path, **buyer, expected=503)
    call(PROCUREMENT, approval_path, **department, body=first, expected=503)
    call(PROCUREMENT, purchase_path, **issuer, expected=404)
    call(PROCUREMENT, source_path, **receiver, expected=404)
    legacy_approval_path = v1_path + "/approval"
    legacy_purchase_path = v1_path + "/purchase-orders"
    legacy_approval = call(PROCUREMENT, legacy_approval_path, **legacy)
    legacy_purchase = call(PROCUREMENT, legacy_purchase_path, **legacy)
    assert legacy_approval["state"] == "approved" and legacy_purchase["state"] == "issued"

    # The loader accepts one scoped file. Replace only the API container on
    # this disposable stack; the worker, broker, grants and data are retained.
    reload = [*AUTOMATION_COMPOSE, "up", "--no-build", "-d", "--no-deps", "--force-recreate", "procurement"]
    subprocess.run(reload, check=True, timeout=45,
                   env={**os.environ, "ERP4US_PROCUREMENT_BUDGET_POLICY_FILE": str(AUTOMATION_POLICY.resolve())})
    wait_until_ready(PROCUREMENT)
    call(PROCUREMENT, legacy_approval_path, **legacy, expected=503)
    assert call(PROCUREMENT, legacy_purchase_path, **legacy) == legacy_purchase
    assert call(PROCUREMENT, approval_path, **buyer) == pending
    call(PROCUREMENT, purchase_path, **issuer, body=issue, expected=409)

    for foreign in (timber, (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        call(PROCUREMENT, approval_path, **{**department, "scope": foreign}, body=first, expected=403)
        call(PROCUREMENT, purchase_path, **{**issuer, "scope": foreign}, body=issue, expected=403)
    call(PROCUREMENT, approval_path, **buyer, body=first, expected=403)
    call(PROCUREMENT, approval_path, **budget, body=first, expected=403)
    call(PROCUREMENT, approval_path, **budget, body=second, expected=409)
    for stale in ({"terms_revision": 2}, {"policy_revision": policy["revision"] + 1}):
        call(PROCUREMENT, approval_path, **department, body={**first, **stale}, expected=409)
    assert call(PROCUREMENT, approval_path, **buyer) == pending
    first_result = call(PROCUREMENT, approval_path, **department, body=first, expected=201)
    expected_stages = [{"key": "department", "state": "approved"}, {"key": "budget", "state": "pending"}]
    assert first_result == {**pending, "stages": expected_stages}
    call(PROCUREMENT, purchase_path, **issuer, body=issue, expected=409)
    approved = call(PROCUREMENT, approval_path, **budget, body=second, expected=201)
    assert approved == {**pending, "state": "approved",
                        "stages": [{**stage, "state": "approved"} for stage in pending["stages"]]}
    call(PROCUREMENT, purchase_path, **buyer, body=issue, expected=403)
    call(PROCUREMENT, purchase_path, **budget, body=issue, expected=403)
    for stale in ({"terms_revision": 2}, {"policy_revision": policy["revision"] + 1}):
        call(PROCUREMENT, purchase_path, **issuer, body={**issue, **stale}, expected=409)
    call(PROCUREMENT, purchase_path, **issuer, expected=404)

    batch = call(PROCUREMENT, purchase_path, **issuer, body=issue, expected=201)
    assert all(batch[key] == proposal[key] for key in ("proposal_id", "order_id", "line_id", "plan_id"))
    assert all(batch[key] == approved[key] for key in ("terms_revision", "policy_id", "policy_revision", "total", "currency"))
    assert batch["state"] == "issued"
    order, = batch["purchase_orders"]
    line, = order["lines"]
    assert order["supplier"] == terms["lines"][0]["supplier"] == quote["calculation"]["supplier"]
    assert order["total"] == batch["total"]
    assert {key: value for key, value in line.items() if key != "purchase_line_id"} == {
        **proposal["lines"][0], "unit_price": "237.25", "line_total": "949.00",
    }
    ids = {batch["batch_id"], order["purchase_order_id"], line["purchase_line_id"]}
    assert len(ids) == 3 and all(UUID(value).int for value in ids)

    expected_source = {
        "plan_id": proposal["plan_id"],
        "lines": [{
            "purchase_order_id": order["purchase_order_id"],
            "purchase_line_id": line["purchase_line_id"],
            "sku": COMPONENT, "revision": None, "unit": "EA", "ordered_pieces": "4",
        }],
    }
    assert call(PROCUREMENT, source_path, **receiver) == expected_source
    call(PROCUREMENT, purchase_path, **receiver, expected=403)
    for role in (buyer, department, budget, issuer):
        call(PROCUREMENT, source_path, **role, expected=403)
    for foreign in (timber, (OTHER_TENANT, EXTERNAL_ORGANIZATION)):
        call(PROCUREMENT, source_path, **{**receiver, "scope": foreign}, expected=403)
    call(PROCUREMENT, legacy_purchase_path + "/receipt-source", **receiver, expected=404)
    legacy_receiver = {**legacy, "subject": "synthetic-planned-quote-receiver"}
    call(PROCUREMENT, source_path, **legacy_receiver, expected=404)

    # These issued-line reads do not attest receipt or outstanding quantity.
    expected_supply = call(PROCUREMENT, purchase_path + f"/expected-supply?sku={COMPONENT}", **issuer)
    assert (expected_supply["plan_id"], expected_supply["batch_id"]) == (batch["plan_id"], batch["batch_id"])
    supply_line, = expected_supply["lines"]
    assert {key: supply_line[key] for key in expected_source["lines"][0]} == expected_source["lines"][0]
    assert expected_supply["balance_status"] == "unavailable" and expected_supply["outstanding_pieces"] is None
    confirmation_path = f"{purchase_path}/{order['purchase_order_id']}/lines"
    call(PROCUREMENT, f"{confirmation_path}/{line['purchase_line_id']}/supplier-confirmation", **issuer)
    call(PROCUREMENT, f"{confirmation_path}/{uuid4()}/supplier-confirmation", **issuer, expected=404)

    subprocess.run([*AUTOMATION_COMPOSE, "restart", "procurement"], check=True, timeout=45)
    wait_until_ready(PROCUREMENT)
    assert call(PROCUREMENT, approval_path, **buyer) == approved
    assert call(PROCUREMENT, approval_path, **department, body=first) == first_result
    assert call(PROCUREMENT, approval_path, **budget, body=second) == approved
    assert call(PROCUREMENT, purchase_path, **issuer, body=issue) == batch
    assert call(PROCUREMENT, source_path, **receiver) == expected_source
    call(PROCUREMENT, purchase_path, **issuer, body={**issue, "command_id": str(uuid4())}, expected=409)
    assert call(PROCUREMENT, purchase_path, **issuer) == batch
    call(PROCUREMENT, purchase_path, **legacy, expected=404)
    call(PROCUREMENT, legacy_purchase_path, **issuer, expected=404)

    # Procurement's own persistence evidence: one batch bound to this plan,
    # with the full quote and both actual decisions frozen at issuance.
    selector = json.dumps({"_id.planId": proposal["plan_id"]})
    records = mongo_eval(COMPOSE, "const batches = db.getSiblingDB('procurement').issued_purchase_batches;"
                         f"print(JSON.stringify(batches.find({selector}).limit(2).toArray()));")
    record, = records
    assert record["_id"] == {"tenantId": scope[0], "organizationId": scope[1], "planId": proposal["plan_id"]}
    stored_order, = record["batch"]["orders"]
    stored_line, = stored_order["lines"]
    assert stored_order["order_id"] == order["purchase_order_id"]
    assert stored_line["line_id"] == line["purchase_line_id"] and stored_line["configured_quote"] == quote
    assert record["batch"]["origin"]["intent"] == issue
    assert record["approvedTerms"]["terms"]["lines"][0]["configured_quote"] == quote
    assert [decision["intent"] for decision in record["approvalDecisions"]] == [first, second]
    assert [decision["actorId"] for decision in record["approvalDecisions"]] == [
        str(uuid5(UUID(scope[1]), f"synthetic-automation-{stage}-approver")) for stage in ("department", "budget")
    ]

    subprocess.run(reload, check=True, timeout=45)
    wait_until_ready(PROCUREMENT)
    assert call(PROCUREMENT, legacy_approval_path, **legacy) == legacy_approval
    assert call(PROCUREMENT, legacy_purchase_path, **legacy) == legacy_purchase
    assert call(PROCUREMENT, purchase_path, **issuer) == batch
    assert call(PROCUREMENT, source_path, **receiver) == expected_source
    call(PROCUREMENT, approval_path, **buyer, expected=503)
    verify_receiving(proposal, purchase_path, order, line, scope, timber, legacy, issuer)
    assert call(PROCUREMENT, purchase_path, **issuer) == batch
    assert call(PROCUREMENT, legacy_purchase_path, **legacy) == legacy_purchase


def execute_handoff(plan, path, automation, scope, timber, legacy, planner, v1_plan):
    subject = "synthetic-automation-handoff-check"
    sender = {"subject": subject, "scope": scope}
    reader = {"subject": "synthetic-automation-proposal-reader", "scope": scope}
    v1_proposal_path = f"/v1/procurement/proposals/by-plan/{v1_plan['id']}"
    v1_proposal = call(PROCUREMENT, v1_proposal_path, **legacy)
    last_legacy = js_query("MSG.GET", {"last_by_subj": PLAN_SUBJECT})["message"]
    eventually(lambda: plan_acked(last_legacy["seq"]), "legacy Procurement acknowledgement")
    manage("stop", "inventory-plan-relay")
    subprocess.run([*AUTOMATION_COMPOSE, "stop", "procurement-worker"], check=True, timeout=45)

    for service, override, reason in (
        ("inventory-plan-relay", "ERP4US_INVENTORY_AUTOMATION_PROOF=0", "explicit Automation proof opt-in"),
        ("procurement-worker", "ERP4US_PROCUREMENT_AUTOMATION_PROOF=0", "Automation proof scope mismatch"),
        ("procurement-worker", f"PROCUREMENT_ORGANIZATION_ID={timber[1]}", "Automation proof scope mismatch"),
    ):
        result = subprocess.run(
            [*AUTOMATION_COMPOSE, "run", "--rm", "-T", "--no-deps", "-e", override, service],
            capture_output=True, text=True, timeout=40,
        )
        assert result.returncode != 0 and reason in result.stderr, (service, reason)

    proposal_path = f"/v1/procurement/proposals/by-plan/{plan['id']}"
    call(PROCUREMENT, proposal_path, **reader, expected=404)
    call(INVENTORY, path, **planner, body=b"", expected=403)
    call(INVENTORY, path, **{**sender, "scope": timber}, body=b"", expected=403)
    call(INVENTORY, path, **{**sender, "scope": (OTHER_TENANT, EXTERNAL_ORGANIZATION)}, body=b"", expected=403)
    call(INVENTORY, path, **sender, body=b'{"buyRows":[]}', expected=400)
    call(INVENTORY, path, **planner, expected=404)
    pending = call(INVENTORY, path, **sender, body=b"", expected=201)
    assert pending["plan_id"] == plan["id"] and pending["state"] == "pending"
    assert call(INVENTORY, path, **sender, body=b"") == pending
    assert call(INVENTORY, path, **planner) == pending

    subprocess.run([*AUTOMATION_COMPOSE, "run", "--rm", "-T", "--no-deps", "procurement-consumer-init"],
                   check=True, timeout=45)
    subprocess.run([*AUTOMATION_COMPOSE, "up", "--no-build", "-d", "--no-deps", "inventory-plan-relay",
                    "procurement-worker"], check=True, timeout=45)
    published = {**pending, "state": "published"}
    eventually(lambda: call(INVENTORY, path, **planner) == published, "Automation handoff publication")
    message = js_query("MSG.GET", {"last_by_subj": PLAN_SUBJECT})["message"]
    event = json.loads(base64.b64decode(message["data"]))
    expected_rows = [{"sku": COMPONENT, "revision": None, "unit": "EA", "pieces": "4"}]
    assert event["messageId"] == pending["event_id"] and event["sourceService"] == "erp4us.inventory"
    assert (event["tenantId"], event["organizationId"]) == scope
    assert event["actor"] == {"id": str(uuid5(UUID(scope[1]), subject)), "kind": "user"}
    assert event["causationId"] == event["correlationId"] == plan["source_event_id"]
    assert event["payload"] == {
        "planId": plan["id"], "orderId": plan["order_id"], "lineId": plan["line_id"],
        "bom": {"sku": SKU, "revision": REVISION}, "buyRows": expected_rows,
    }
    eventually(lambda: plan_acked(message["seq"]), "Automation Procurement acknowledgement")
    proposal = call(PROCUREMENT, proposal_path, **reader)
    assert UUID(proposal["proposal_id"]).int != 0
    assert proposal == {"proposal_id": proposal["proposal_id"], "plan_id": plan["id"],
                        "order_id": plan["order_id"], "line_id": plan["line_id"],
                        "status": "draft", "bom": event["payload"]["bom"], "lines": expected_rows}
    call(PROCUREMENT, proposal_path, **{**reader, "scope": timber}, expected=403)
    call(PROCUREMENT, proposal_path, **{**reader, "scope": (OTHER_TENANT, EXTERNAL_ORGANIZATION)}, expected=403)
    call(PROCUREMENT, proposal_path, **legacy, expected=404)
    call(PROCUREMENT, v1_proposal_path, **reader, expected=404)
    for suffix in ("/terms", "/approval", "/purchase-orders"):
        call(PROCUREMENT, proposal_path + suffix, **reader, expected=404)
    quote, verify_terms = review_shortage_terms(automation, scope, timber, proposal_path, proposal, legacy, reader)

    # Lose the relay's local publication marker and restart the real worker
    # against the same durable. Re-deliver the committed Inventory bytes.
    subprocess.run([*AUTOMATION_COMPOSE, "stop", "inventory-plan-relay", "procurement-worker"],
                   check=True, timeout=45)
    key = dict(tenantId=scope[0], organizationId=scope[1], orderId=plan["order_id"], lineId=plan["line_id"])
    selector = json.dumps({"_id": key, "handoff.event_id": pending["event_id"], "handoff.pending": False})
    assert mongo_eval(COMPOSE, "print(db.getSiblingDB('inventory').material_plans.updateOne("
                      f"{selector}, {{$set: {{'handoff.pending': true}},"
                      "$unset: {'handoff.published_at': ''}}).modifiedCount)") == 1
    sleep(2.1)
    subprocess.run([*AUTOMATION_COMPOSE, "start", "inventory-plan-relay", "procurement-worker"],
                   check=True, timeout=45)
    eventually(lambda: call(INVENTORY, path, **planner) == published, "Automation handoff replay publication")
    replay = js_query("MSG.GET", {"last_by_subj": PLAN_SUBJECT})["message"]
    assert replay["seq"] > message["seq"] and replay["data"] == message["data"]
    eventually(lambda: plan_acked(replay["seq"]), "Automation Procurement replay acknowledgement")

    foreign = {**event, "messageId": str(uuid4()), "organizationId": timber[1]}
    invalid_actor = {**event, "messageId": str(uuid4()), "actor": {**event["actor"], "id": str(UUID(int=0))}}
    conflicting = deepcopy(event)
    conflicting["messageId"] = str(uuid4())
    conflicting["payload"]["lineId"] = str(uuid4())
    for rejected, reason in ((foreign, "invalid-or-forbidden-envelope"),
                             (invalid_actor, "invalid-or-forbidden-envelope"),
                             (conflicting, "conflicting-plan")):
        sequence = publish_fixture(rejected)
        quarantine = json.dumps({"_id": f"{PLAN_STREAM}:{sequence}", "reason": reason})
        eventually(lambda: mongo_eval(COMPOSE, "print(db.getSiblingDB('procurement')."
                   f"material_plan_quarantine.countDocuments({quarantine}))"), reason)

    draft_key = json.dumps({"tenantId": scope[0], "organizationId": scope[1], "planId": plan["id"]})
    proof = mongo_eval(COMPOSE, "const proc = db.getSiblingDB('procurement');"
                       f"const draft = proc.material_plan_drafts.findOne({{_id: {draft_key}}});"
                       f"const scope = {{'_id.tenantId': '{scope[0]}', '_id.organizationId': '{scope[1]}'}};"
                       "print(JSON.stringify({warehouse: draft.warehouseId, source: draft.sourceEventId,"
                       "drafts: proc.material_plan_drafts.countDocuments(scope),"
                       f"linked: proc.material_plan_drafts.countDocuments({{'_id.planId': '{plan['id']}'}}),"
                       "inbox: proc.material_plan_inbox.countDocuments(scope)}))")
    assert proof == {
        "warehouse": AUTOMATION_WAREHOUSE, "source": pending["event_id"], "drafts": 1, "linked": 1, "inbox": 1,
    }
    approve_and_issue_shortage(proposal_path, proposal, quote, automation, scope, timber, legacy, v1_proposal_path)
    verify_terms()
    print("Automation: distinct simulated approvers and issuer recorded one 4 EA purchase under the disposable v1 policy")
    assert call(PROCUREMENT, v1_proposal_path, **legacy) == v1_proposal
    assert call(INVENTORY, path, **sender, body=b"") == published
    subprocess.run([*AUTOMATION_COMPOSE, "stop", "inventory-plan-relay", "procurement-worker"],
                   check=True, timeout=45)
    return sender


def execute_inventory(draft, automation, scope, timber, legacy, v1_order):
    buyer = {"subject": "synthetic-automation-allocator", "scope": scope}
    confirmer = {"subject": "synthetic-automation-confirmer", "scope": scope}
    path = f"/v1/inventory/reservations/{draft['id']}/{draft['line']['id']}"
    plan_path = path + "/material-plan"
    v1_path = f"/v1/inventory/reservations/{v1_order['id']}/{v1_order['line']['id']}/material-plan"
    v1_plan = call(INVENTORY, v1_path, **legacy)
    assert v1_plan["warehouse_id"] == WAREHOUSE
    legacy_stock = stock(legacy["scope"], WAREHOUSE)
    assert stock(scope) == {"balances": [], "movements": 0}
    inventory_seed("ERP4US_INVENTORY_AUTOMATION_PROOF=0", rejection="explicit Automation proof opt-in")
    for field in ("TENANT", "ORGANIZATION", "WAREHOUSE"):
        inventory_seed(f"INVENTORY_{field}_ID={uuid4()}", rejection="Automation proof warehouse mismatch")
    assert stock(scope) == {"balances": [], "movements": 0}
    inventory_seed()
    initial = stock(scope)
    assert initial["movements"] == 1
    assert quantities(initial) == [(COMPONENT, None, "EA", 2, 2, 0), (SKU, REVISION, "EA", 0, 0, 0)]

    # The tenant subject and durable are shared by design. Only the scoped
    # worker may pull on this disposable broker during the Automation phase.
    manage("stop", "inventory-worker")
    subprocess.run(["docker", "compose", "run", "--rm", "-T", "--no-deps", "inventory-consumer-init"],
                   check=True, timeout=45)
    subprocess.run(["docker", "compose", "up", "--no-build", "-d", "--no-deps", "inventory", "inventory-worker"],
                   check=True, timeout=45)
    wait_until_ready(INVENTORY)
    call(INVENTORY, path, **buyer, expected=404)
    call(INVENTORY, plan_path, **buyer, body=b"", expected=404)
    assert stock(scope) == initial

    detail = f"{ORDERS}/{draft['id']}"
    command = {"command_id": str(uuid4()), "expected_revision": draft["revision"]}
    confirmed = call(SALES, detail + "/confirmation", **confirmer, body=command)
    assert confirmed["status"] == "confirmed" and confirmed["revision"] == 2
    assert confirmed["line"] == draft["line"] and confirmed["total"] == draft["total"]
    assert call(SALES, detail, **confirmer) == confirmed
    event_id = confirmed["confirmation_event_id"]
    message = eventually(lambda: delivery(confirmed), "Automation Sales relay publication")
    eventually(lambda: acknowledged(message["seq"]), "Automation reservation acknowledgement")

    reservation = call(INVENTORY, path, **buyer)
    assert reservation == {
        "order_id": draft["id"], "line_id": draft["line"]["id"], "warehouse_id": AUTOMATION_WAREHOUSE,
        "sku": SKU, "product_revision": REVISION, "unit": "EA", "requested": "3", "reserved": "0",
        "outstanding": "3", "ordered": "3", "shipped": "0", "source_event_id": event_id,
    }
    plan = call(INVENTORY, plan_path, **buyer, body=b"", expected=201)
    assert tuple(plan[field] for field in ("order_id", "line_id", "warehouse_id", "source_event_id")) == (
        draft["id"], draft["line"]["id"], AUTOMATION_WAREHOUSE, event_id,
    )
    assert plan["production"] == [
        {"sku": SKU, "revision": REVISION, "requested": "3", "reserved": "0", "uncovered": "3"},
    ]
    assert plan["materials"] == [
        {"sku": COMPONENT, "revision": None, "requested": "6", "reserved": "2", "uncovered": "4"},
    ]
    committed = stock(scope)
    assert committed["movements"] == 1
    assert quantities(committed) == [(COMPONENT, None, "EA", 2, 0, 0), (SKU, REVISION, "EA", 0, 0, 0)]

    for endpoint in (path, plan_path):
        call(INVENTORY, endpoint, **{**buyer, "scope": timber}, expected=403)
        call(INVENTORY, endpoint, **{**legacy, "scope": (OTHER_TENANT, EXTERNAL_ORGANIZATION)}, expected=403)
    call(INVENTORY, v1_path, **legacy, expected=403)
    call(INVENTORY, plan_path, **legacy, body=b"", expected=403)
    call(INVENTORY, f"/v1/inventory/warehouses/{WAREHOUSE}/stock-threshold?unit=EA&threshold=10",
         **buyer, expected=403)

    assert call(SALES, detail + "/confirmation", **confirmer, body=command) == confirmed
    replay_confirmation(confirmed, scope)

    def redelivery():
        replay = delivery(confirmed)
        return replay if replay and replay["seq"] > message["seq"] else None

    replay = eventually(redelivery, "second delivery of the original Automation confirmation")
    assert replay["data"] == message["data"]
    eventually(lambda: acknowledged(replay["seq"]), "Automation replay acknowledgement")
    replay_confirmation(v1_order, legacy["scope"])
    foreign = eventually(lambda: delivery(v1_order), "legacy confirmation on the tenant subject")
    quarantine_id = f"{STREAM}:{foreign['seq']}"
    denied = json.dumps({"_id": quarantine_id, "reason": "invalid-or-forbidden-envelope"})
    eventually(lambda: mongo_eval(COMPOSE, f"print(db.getSiblingDB('inventory').sales_quarantine."
                                           f"countDocuments({denied}))"), "wrong-company quarantine")
    inventory_seed()
    manage("restart", "inventory")
    wait_until_ready(INVENTORY)
    assert call(INVENTORY, plan_path, **buyer) == plan
    assert call(INVENTORY, plan_path, **buyer, body=b"") == plan
    assert call(INVENTORY, path, **buyer) == reservation
    assert stock(scope) == committed
    inbox_id = json.dumps({"tenantId": scope[0], "organizationId": scope[1], "messageId": event_id})
    assert mongo_eval(COMPOSE, f"print(db.getSiblingDB('inventory').sales_inbox.countDocuments("
                              f"{{_id: {inbox_id}}}))") == 1
    handoff_path = plan_path + "/procurement-handoff"
    sender = execute_handoff(plan, handoff_path, automation, scope, timber, legacy, buyer, v1_plan)
    if not production_enabled():
        received = stock(scope)
        assert received["movements"] == committed["movements"] + 2
        assert quantities(received) == [(COMPONENT, None, "EA", 6, 0, 0), (SKU, REVISION, "EA", 0, 0, 0)]
        assert call(INVENTORY, path, **buyer) == reservation
    assert call(INVENTORY, plan_path, **buyer) == plan
    manage("stop", "inventory-worker")
    manage("up", "--no-build", "-d", "--no-deps", "inventory")
    wait_until_ready(INVENTORY)
    assert call(INVENTORY, v1_path, **legacy) == v1_plan
    assert stock(legacy["scope"], WAREHOUSE) == legacy_stock
    call(INVENTORY, handoff_path, **sender, body=b"", expected=403)


def main():
    if not __debug__ or os.getenv("COMPOSE_PROJECT_NAME") in (None, "", "erp4us", "erp4us-preview"):
        raise SystemExit("Use the disposable Compose test stack with assertions enabled")
    overlays = set(os.getenv("COMPOSE_FILE", "").split(":"))
    if not {"tests/integration/compose.novamotion-v2.yaml", "tests/integration/compose.automation-receipts.yaml"} <= overlays:
        raise SystemExit("This proof requires the disposable NovaMotion and Automation receipt Compose overlays")
    if os.getenv("ERP4US_TEST_SCOPED_DEMO") == "1" and not dispatch_enabled():
        raise SystemExit("The scoped Demo proof requires the disposable dispatch overlay")

    companies = {company["prefix"]: company for company in company_catalog()["companies"]}
    automation = companies["NM2-AUT"]
    scope = (TENANT, automation["organization"])
    timber = (TENANT, companies["NM2-TIM"]["organization"])
    planner = {"subject": "synthetic-automation-planner", "scope": scope}
    seller = {"subject": "synthetic-automation-seller", "scope": scope}
    legacy = {"subject": "synthetic-writer", "scope": (TENANT, ORGANIZATION)}
    if production_enabled():
        automation_compose("up", "--no-build", "-d", "--no-deps", "manufacturing")
    if dispatch_enabled():
        assert production_enabled(), "The Automation dispatch proof requires production"
        automation_compose("up", "--no-build", "-d", "--no-deps", "sales")
    for origin in (MASTER_DATA, MANUFACTURING, SALES):
        wait_until_ready(origin)

    v1_products = call(MANUFACTURING, PRODUCTS, **legacy)
    assert [(item["sku"], item["revision"], item["price_eur"]) for item in v1_products] == [
        ("NM-1000", "A", "2490.00"), ("NM-2000", "A", "890.00"),
    ]
    v1_detail = f"{ORDERS}/{v1_fixture_id('order')}"
    v1_order = call(SALES, v1_detail, **legacy)
    # Stored before exact values; Sales reads it in the current shape.
    assert v1_order["status"] == "confirmed" and v1_order["total"] == eur("24900.00")
    assert v1_order["line"]["quantity"] == {"value": "10", "unit": "EA"}

    seed(timber[1], rejection="requires NovaMotion Automation scope")
    seed(scope[1], rejection="Author the Automation BOM revision")
    command = {"sku": SKU, "revision": REVISION, "components": [
        {"sku": COMPONENT, "revision": None, "pieces": 2},
    ]}
    bom = call(MANUFACTURING, BOMS, **planner, body=command, expected=201)
    bom_detail = f"{BOMS}/{SKU}/{REVISION}"
    assert call(MANUFACTURING, PRODUCTS, **seller) == []
    assert call(MANUFACTURING, bom_detail, **planner) == bom
    demand = {"sku": SKU, "revision": REVISION, "pieces": "3"}
    preview = "/v1/manufacturing/requirements:preview"
    plan = call(MANUFACTURING, preview, **planner, body=demand)
    assert [(row["sku"], row["pieces"]) for row in plan["materials"]] == [(COMPONENT, "6")]

    customer_id = fixture_id(automation, 4, 2)
    customer = call(MASTER_DATA, f"/v1/partners/{customer_id}", **seller)
    assert customer["code"] == "NM2-AUT-CUSTOMER-002"
    draft = {"id": str(uuid4()), "customer_id": customer_id,
             "sku": SKU, "product_revision": REVISION, "quantity": {"value": "3", "unit": "EA"}}
    if dispatch_enabled():
        draft["shipment_terms"] = "ship-complete"
    detail = f"{ORDERS}/{draft['id']}"
    call(SALES, ORDERS, **seller, body=draft, expected=422)
    call(SALES, detail, **seller, expected=404)

    seed(scope[1])
    priced = [{"sku": SKU, "revision": REVISION, "name": bom["name"], "price_eur": PRICE}]
    assert call(MANUFACTURING, PRODUCTS, **seller) == priced
    saved = call(SALES, ORDERS, **seller, body=draft, expected=201)
    assert saved["id"] == draft["id"] and saved["status"] == "draft" and saved["revision"] == 1
    assert saved["customer"]["id"] == customer_id and saved["customer"]["profile"] == customer["profile"]
    assert (saved["currency"], saved["total"]) == ("EUR", eur("3870.00"))
    line = saved["line"]
    assert (line["sku"], line["product_revision"], line["name"]) == (SKU, REVISION, bom["name"])
    assert line["quantity"] == {"value": "3", "unit": "EA"} and line["net"] == eur("3870.00")
    assert line["unit_price"] == {"amount": "1290", "currency": "EUR", "per": {"value": "1", "unit": "EA"}}

    seed(scope[1])
    assert call(MANUFACTURING, PRODUCTS, **seller) == priced
    assert call(MANUFACTURING, bom_detail, **planner) == bom
    assert call(MANUFACTURING, preview, **planner, body=demand) == plan
    assert call(SALES, ORDERS, **seller, body=draft) == saved
    if dispatch_enabled():
        call(SALES, ORDERS, **seller, body={**draft, "quantity": {"value": "4", "unit": "EA"}}, expected=422)
        # A valid draft without shipment terms still conflicts with the saved command.
        conflict = draft.copy()
        del conflict["shipment_terms"]
    else:
        conflict = {**draft, "quantity": {"value": "4", "unit": "EA"}}
    call(SALES, ORDERS, **seller, body=conflict, expected=409)
    call(SALES, f"{detail}/confirmation", **seller, expected=403,
         body={"command_id": str(uuid4()), "expected_revision": 1})
    assert call(SALES, detail, **seller) == saved

    for missing_pin in ({"sku": "NM2-AUT-00001"}, {"product_revision": "B"}):
        missing = {**draft, **missing_pin, "id": str(uuid4())}
        call(SALES, ORDERS, **seller, body=missing, expected=422)
        call(SALES, f"{ORDERS}/{missing['id']}", **seller, expected=404)
    neighbor = {**seller, "scope": timber}
    call(MANUFACTURING, PRODUCTS, **neighbor, expected=403)
    call(SALES, ORDERS, **neighbor, body=draft, expected=403)
    call(SALES, detail, **neighbor, expected=403)
    assert call(MANUFACTURING, PRODUCTS, **legacy) == v1_products
    assert call(SALES, v1_detail, **legacy) == v1_order
    execute_inventory(saved, automation, scope, timber, legacy, v1_order)
    print("Automation posted 1 + 3 EA and Procurement observed 4 received / 0 open after v1 replay")
    if production_enabled():
        assert call(SALES, v1_detail, **legacy) == v1_order
        assert call(SALES, detail, **seller)["status"] == "confirmed"
        print("Automation consumed 6 held EA and reserved 3 produced EA for the original Sales line")
    if dispatch_enabled():
        print("Automation posted one 3 EA dispatch, cleared the finished hold, and reconciled Sales after replay")


if __name__ == "__main__":
    main()

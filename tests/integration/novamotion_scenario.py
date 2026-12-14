"""Seed and verify NovaMotion v1 against the isolated HTTP integration fixture."""

from datetime import date
from decimal import Decimal
import json
import os
from pathlib import Path
from uuid import UUID, uuid5


if __name__ == "__main__":
    if not __debug__ or os.getenv("COMPOSE_PROJECT_NAME") in (None, "", "erp4us", "erp4us-preview"):
        raise SystemExit("Use the disposable Compose test stack with assertions enabled")

from delivery import eventually
from identity_fixture import EXTERNAL_ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token
from novamotion_classification import seed as seed_classification
from procurement_handoff import PROCUREMENT
from sales_inventory import INVENTORY, ORDERS, SALES, committed_reservation
from smoke import base as MASTER_DATA
from smoke import request, wait_until_ready


FIXTURE = Path(__file__).parent / "fixtures" / "novamotion" / "v1"
SCENARIO = json.loads((FIXTURE / "scenario.json").read_text())
LINES = SCENARIO["purchase_lines"]
RISK = SCENARIO["delivery_risk"]
FOREIGN_SCOPES = ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, EXTERNAL_ORGANIZATION))


def fixture_id(name):
    return str(uuid5(UUID(SCENARIO["id_namespace"]), name))


def call(path, *, origin=MASTER_DATA, body=None, subject="synthetic-writer", statuses=(200,), **kwargs):
    if isinstance(body, dict):
        body = json.dumps(body).encode()
    status, _, result = request(path, body, origin=origin, bearer=token(subject=subject), **kwargs)
    assert status in statuses, f"{path}: expected HTTP {statuses}, received {status}"
    return result


def partner(role, code):
    page = call(f"/v1/partners?role={role}&limit=50")
    return next(row for row in page["items"] if row["code"] == code)


def seed_supplier_catalog(supplier):
    steward = "synthetic-catalog-steward"
    articles = call("/v1/articles?sku_prefix=NM-&limit=50")
    ids = {row["sku"]: row["id"] for row in articles["items"]}
    bindings = [
        {"supplierId": supplier["id"], "value": row["supplier_item"], "articleId": ids[sku]}
        for sku, row in LINES.items()
    ]
    endpoint = "/v1/supplier-catalog"
    call(endpoint + ":import", subject=steward, body={"bindings": bindings}, statuses=(204,))
    for binding in bindings:
        assert call(f"{endpoint}?supplierId={supplier['id']}&value={binding['value']}",
                    subject=steward) == {"articleId": binding["articleId"]}

    csv = (FIXTURE / "vectordrive-price-preview.csv").read_text()
    body = {"supplierId": supplier["id"], "csv": csv}
    path = endpoint + ":preview-prices"
    call(path, body=body, subject="synthetic-reader", statuses=(403,))
    result = call(path, body=body, subject=steward)
    matched, missing = result["rows"]
    assert matched["sourceLine"] == 2 and matched["source"] == csv.splitlines()[1]
    assert matched["proposed"]["price"] == "32.50"
    assert matched["outcome"] == {
        "status": "currentPriceUnknown", "articleId": ids[RISK["sku"]],
        "mappingSource": "master-data.supplier-catalog",
    }
    assert missing["outcome"] == {"status": "mappingNotFound"}
    for scope in FOREIGN_SCOPES:
        call(endpoint + ":import", subject=steward, scope=scope, body={"bindings": bindings}, statuses=(404,))
        foreign = call(path, body=body, subject=steward, scope=scope)
        assert [row["outcome"] for row in foreign["rows"]] == [{"status": "mappingNotFound"}] * 2


def seed_order(customer):
    product = SCENARIO["product"]
    draft = {"id": fixture_id("order"), "customer_id": customer["id"], **product}
    call(ORDERS, origin=SALES, body=draft, statuses=(200, 201))
    path = f"{ORDERS}/{draft['id']}"
    command = {"command_id": fixture_id("confirm-order"), "expected_revision": 1}
    confirmed = call(path + "/confirmation", origin=SALES, body=command)
    assert call(path, origin=SALES) == confirmed
    assert confirmed["status"] == "confirmed" and confirmed["customer"]["id"] == customer["id"]
    line = confirmed["line"]
    assert {key: line[key] for key in product} == product
    assert line["unit_price"] == {"amount": "2490", "currency": "EUR", "per": {"value": "1", "unit": "EA"}}
    assert line["net"] == confirmed["total"] == {"amount": "24900.00", "currency": "EUR"}
    assert confirmed["currency"] == "EUR"
    call(path, origin=SALES, scope=FOREIGN_SCOPES[0], statuses=(403,))
    call(path, origin=SALES, scope=FOREIGN_SCOPES[1], statuses=(404,))
    return confirmed


def seed_material_plan(order):
    reservation = eventually(lambda: committed_reservation(order), "Sales-linked reservation")
    assert (reservation["reserved"], reservation["outstanding"]) == ("0", "10")
    path = f"/v1/inventory/reservations/{order['id']}/{order['line']['id']}/material-plan"
    plan = call(path, origin=INVENTORY, body=b"", statuses=(200, 201))
    assert (plan["order_id"], plan["line_id"], plan["source_event_id"]) == (
        order["id"], order["line"]["id"], order["confirmation_event_id"],
    )
    assert (plan["sku"], plan["product_revision"], plan["pieces"], plan["unit"]) == ("NM-1000", "A", "10", "EA")
    shortages = call(f"{path}/{plan['id']}/shortages", origin=INVENTORY)
    assert shortages["basis"] == "frozen_net_plan" and shortages["plan_id"] == plan["id"]
    assert shortages["current_allocation"] == shortages["expected_open_purchase_supply"] == "not_evaluated"
    rows = {row["sku"]: row for row in shortages["shortages"]}
    assert {sku: row["uncovered"] for sku, row in rows.items()} == {
        sku: row["shortage"] for sku, row in LINES.items()
    }, "Use fresh NovaMotion opening stock; seed replay does not replenish stock"
    plate = rows[RISK["sku"]]
    assert (plate["requested"], plate["reserved"], plate["uncovered"]) == ("20", "8", "12")
    assert plate["parent_paths"] == [[
        {"sku": "NM-1000", "revision": "A"}, {"sku": "NM-1100", "revision": "A"},
    ]]
    for scope, status in zip(FOREIGN_SCOPES, (403, 404), strict=True):
        call(path, origin=INVENTORY, scope=scope, statuses=(status,))
    handoff = call(path + "/procurement-handoff", origin=INVENTORY, body=b"", statuses=(200, 201))
    assert handoff["plan_id"] == plan["id"]
    return plan, path, shortages


def seed_purchase(plan, supplier):
    base = f"/v1/procurement/proposals/by-plan/{plan['id']}"

    def read_proposal():
        status, _, proposal = request(base, origin=PROCUREMENT)
        assert status in (200, 404), f"Unexpected proposal lookup status: {status}"
        return proposal if status == 200 else None

    proposal = eventually(read_proposal, "Procurement proposal from the Inventory handoff")
    assert [proposal[key] for key in ("plan_id", "order_id", "line_id")] == [
        plan[key] for key in ("id", "order_id", "line_id")
    ]
    assert {line["sku"]: line["pieces"] for line in proposal["lines"]} == {
        sku: row["shortage"] for sku, row in LINES.items()
    }

    lines = []
    for row in proposal["lines"]:
        sku = row["sku"]
        line = {"sku": sku, "revision": row["revision"], "supplier_id": supplier["id"],
                "unit_price": LINES[sku]["unit_price"]}
        if sku == RISK["sku"]:
            line["requested_delivery_date"] = RISK["requested_date"]
        lines.append(line)
    terms = call(base + "/terms", origin=PROCUREMENT, statuses=(200, 201),
                 body={"command_id": fixture_id("purchase-terms"), "expected_revision": 0, "lines": lines})
    assert (terms["revision"], terms["total"], terms["currency"]) == (1, "1882.40", "EUR")
    approval_path = base + "/approval"
    approval = call(approval_path, origin=PROCUREMENT)
    reviewed = {key: approval[key] for key in ("terms_revision", "policy_id", "policy_revision")}
    assert reviewed["terms_revision"] == terms["revision"]
    for stage in ("department", "budget"):
        call(approval_path, origin=PROCUREMENT, subject=f"synthetic-{stage}-approver", statuses=(200, 201),
             body={**reviewed, "stage_key": stage, "command_id": fixture_id(f"approve-{stage}")})
    assert call(approval_path, origin=PROCUREMENT)["state"] == "approved"
    path = base + "/purchase-orders"
    batch = call(path, origin=PROCUREMENT, subject="synthetic-purchase-issuer", statuses=(200, 201),
                 body={**reviewed, "command_id": fixture_id("issue-purchase")})
    assert call(path, origin=PROCUREMENT) == batch
    assert (batch["state"], batch["total"], batch["proposal_id"]) == ("issued", terms["total"], proposal["proposal_id"])
    purchase, = batch["purchase_orders"]
    assert purchase["supplier"]["id"] == supplier["id"]
    assert {row["sku"]: (row["pieces"], row["unit"], row["unit_price"]) for row in purchase["lines"]} == {
        sku: (row["shortage"], "EA", row["unit_price"]) for sku, row in LINES.items()
    }
    for scope in FOREIGN_SCOPES:
        call(path, origin=PROCUREMENT, subject="synthetic-purchase-issuer", scope=scope, statuses=(404,))
    return path, batch, purchase


def seed_delivery_evidence(path, batch, purchase):
    buyer = "synthetic-confirmation-buyer"
    plate = next(line for line in purchase["lines"] if line["sku"] == RISK["sku"])
    po_id, line_id = purchase["purchase_order_id"], plate["purchase_line_id"]
    supplier = purchase["supplier"]
    source = (f"Supplier: {supplier['code']}\nPurchase order: {po_id}\nLine: {line_id}\n"
              f"Quantity: {plate['pieces']} EA\nDelivery date: {RISK['confirmed_date']}")
    v2_path = path.replace("/v1/", "/v2/", 1)
    line_path = f"{path}/{po_id}/lines/{line_id}/supplier-confirmation"
    preview = call(v2_path + "/confirmation-preview", origin=PROCUREMENT, subject=buyer, body={"text": source})
    assert preview["review"]["resolution"]["line"]["purchase_line_id"] == line_id
    assert preview["review"]["resolution"]["quantity_differs"] is False
    requested = preview["current_confirmation"]["requested_delivery"]
    assert (requested["date"], requested["terms_revision"]) == (RISK["requested_date"], batch["terms_revision"])
    body = {
        "command_id": fixture_id("supplier-confirmation"), "expected_revision": 0,
        "supplier_id": supplier["id"], "supplier_code": supplier["code"],
        "confirmed_pieces": plate["pieces"], "confirmed_delivery_date": RISK["confirmed_date"],
        "source_excerpt": source,
    }
    recorded = call(line_path, origin=PROCUREMENT, subject=buyer, body=body, statuses=(200, 201))
    current = call(line_path.replace("/v1/", "/v2/", 1), origin=PROCUREMENT, subject=buyer)
    assert current["requested_delivery"] == requested
    assert current["revision"] == recorded["revision"] == 1
    confirmed_date = current["confirmed_delivery_date"]
    assert confirmed_date == RISK["confirmed_date"]
    assert (date.fromisoformat(confirmed_date) - date.fromisoformat(requested["date"])).days == 5

    supply = call(f"{path}/expected-supply?sku={RISK['sku']}", origin=PROCUREMENT)
    assert supply["batch_id"] == batch["batch_id"] and supply["plan_id"] == batch["plan_id"]
    assert supply["balance_status"] == "unavailable" and supply["outstanding_pieces"] is None
    line, = supply["lines"]
    assert (line["purchase_order_id"], line["purchase_line_id"], line["sku"], line["ordered_pieces"]) == (
        po_id, line_id, RISK["sku"], plate["pieces"],
    )
    assert line["delivery"] == {
        "status": "confirmed", "confirmed_delivery_date": confirmed_date,
        "confirmation_revision": recorded["revision"], "recorded_at": recorded["recorded_at"],
    }
    return line_id


def main():
    wait_until_ready(MASTER_DATA)
    wait_until_ready(SALES)
    wait_until_ready(INVENTORY)
    wait_until_ready(PROCUREMENT)
    page = call(f"{ORDERS}?limit=2", origin=SALES)
    assert [row["id"] for row in page["items"]] in ([], [fixture_id("order")]), (
        "Use an empty Sales fixture or replay the existing NovaMotion v1 order"
    )
    customer = partner("customer", SCENARIO["customer"])
    supplier = partner("supplier", SCENARIO["supplier"])
    classification = seed_classification(request)
    seed_supplier_catalog(supplier)
    order = seed_order(customer)
    plan, plan_path, shortages = seed_material_plan(order)
    path, batch, purchase = seed_purchase(plan, supplier)
    plate_line_id = seed_delivery_evidence(path, batch, purchase)
    if os.getenv("ERP4US_TEST_COST_FORECAST") == "1":
        from cost_forecast_owner import verify_issued_line

        plate = next(row for row in purchase["lines"] if row["purchase_line_id"] == plate_line_id)
        evidence = verify_issued_line(batch, purchase, plate)
        assert (evidence.pin.sku, evidence.ordered_pieces, evidence.gross_cents) == ("NM-ENDPLATE", 12, 36120)
    assert call(path, origin=PROCUREMENT) == batch
    assert call(f"{plan_path}/{plan['id']}/shortages", origin=INVENTORY) == shortages
    assert call(f"{ORDERS}/{order['id']}", origin=SALES) == order
    assert call(f"{ORDERS}?limit=2", origin=SALES) == {"items": [order], "next_after": None}
    assert Decimal(batch["total"]) == sum(Decimal(row["line_total"]) for row in purchase["lines"])
    print(json.dumps({
        "scenario_version": SCENARIO["version"], "order_id": order["id"], "line_id": order["line"]["id"],
        "plan_id": plan["id"], "batch_id": batch["batch_id"], "purchase_order_id": purchase["purchase_order_id"],
        "end_plate_purchase_line_id": plate_line_id,
        "classification": classification,
    }))


if __name__ == "__main__":
    main()

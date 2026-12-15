"""Goal 1 end to end: a small machine builder that buys every part and keeps one small warehouse
walks quotation → order → purchase → goods receipt → shipment through the public APIs of the
running Master Data, Sales, Procurement and Inventory owners, each step as the person whose job
it is.

The partners and articles come from the synthetic machine-builder data set (tools/seed): the
customer buys a seeded machine and spare parts at their Master Data sales prices. No article has a
Manufacturing product revision; Inventory keeps their stock without one."""
from datetime import date, datetime, timedelta, timezone
from decimal import ROUND_HALF_EVEN, Decimal
import json
import os
from pathlib import Path
import subprocess
import sys
from urllib.parse import urlencode
from uuid import uuid4

from delivery import eventually
from identity_fixture import ORGANIZATION, TENANT, token
from order_purchasing import INVENTORY, PROCUREMENT, call
from sales_drafts import ORDERS, ORIGIN as SALES
from shipment import delivery_note
from smoke import base, is_problem, request, wait_until_ready

SEED = Path(__file__).resolve().parents[2] / "tools/seed/seed_master_data.py"
sys.path.insert(0, str(SEED.parent))
import seed_master_data  # noqa: E402

MASTER_DATA = base
STEWARD, SELLER, BUYER = "synthetic-mb-steward", "synthetic-mb-sales", "synthetic-order-buyer"
RECEIVER, SHIPPER = "synthetic-goods-receiver", "synthetic-shipper"
MACHINE, SPARE = "MCH-1001", "SPR-2001"


def each(value):
    return {"value": str(value), "unit": "EA"}


def eur(amount):
    return {"amount": amount, "currency": "EUR"}


def cents(value):
    return f"{Decimal(value).quantize(Decimal('0.01'), rounding=ROUND_HALF_EVEN)}"


def command(**fields):
    return {"command_id": str(uuid4()), **fields}


def master(path, body=None, subject=STEWARD):
    return call(path, body, origin=MASTER_DATA, subject=subject)


def sales(path, body=None, subject=SELLER):
    return call(path, body, origin=SALES, subject=subject)


def inventory(path, body=None, subject=RECEIVER):
    return call(path, body, origin=INVENTORY, subject=subject)


def load_data_set():
    """Seed the machine-builder profile (idempotent); return its partners and articles by code."""
    result = subprocess.run(
        [sys.executable, str(SEED), "--base-url", MASTER_DATA, "--tenant", TENANT,
         "--organization", ORGANIZATION, "--profile", "machine-builder", "--json"],
        env={**os.environ, "ERP4US_SEED_TOKEN": token(subject="synthetic-seed-machine-builder")},
        capture_output=True, text=True, timeout=600, check=False)
    assert result.returncode == 0, result.stderr
    data = seed_master_data.generate("machine-builder")
    summary = json.loads(result.stdout)
    assert summary["machine"] and summary["spare_part"] and summary["suppliers"], summary
    return ({partner["code"]: partner for partner in data["partners"]},
            {article["sku"]: article for article in data["articles"]})


def partner(code):
    after = None
    while True:
        query = {"limit": 50, **({"after": after} if after else {})}
        status, _, page = master(f"/v1/partners?{urlencode(query)}")
        assert status == 200, (status, page)
        for row in page["items"]:
            if row["code"] == code:
                return row
        after = page["next_after"]
        assert after, f"{code} not found"


def pick(partners, role, category=None):
    return next(code for code, row in sorted(partners.items())
                if role in row["roles"] and row["profile"]["currency"] == "EUR"
                and (category is None or row["category"] == category))


def set_commercial(sku, **facts):
    status, _, article = master(f"/v1/articles:find-by-sku?sku={sku}")
    assert status == 200, (sku, status, article)
    status, _, article = master(f"/v1/articles/{article['id']}/set-commercial",
                                {"expected_revision": article["revision"], **facts})
    assert status == 200, (status, article)


def parts(order_id):
    status, _, body = call(f"/v1/procurement/sales-orders/{order_id}/availability")
    assert status == 200, (status, body)
    return {part["sku"]: part for part in body["parts"]}


def shippable(order_id):
    status, _, body = inventory(f"/v1/inventory/sales-orders/{order_id}/shipments", subject=SHIPPER)
    assert status == 200, (status, body)
    return body, {line["line_id"]: line for line in body["lines"]}


def ship(order_id, lines, subject=SHIPPER, shipment_id=None):
    body = {"command_id": shipment_id or str(uuid4()),
            "lines": [{"line_id": line, "quantity": each(qty)} for line, qty in lines]}
    return inventory(f"/v1/inventory/sales-orders/{order_id}/shipments", body, subject=subject)


def warehouse(sku, order_id):
    status, _, article = inventory(f"/v1/inventory/article-stock?sku={sku}", subject=SHIPPER)
    assert status == 200, (status, article)
    [row] = [row for row in article["warehouses"]
             if any(waiting["sales_order_id"] == order_id for waiting in row["orders"])]
    return row


def booked_out(sku, before, shipped):
    status, _, article = inventory(f"/v1/inventory/article-stock?sku={sku}", subject=SHIPPER)
    assert status == 200, (status, article)
    [after] = [row for row in article["warehouses"] if row["warehouse_id"] == before["warehouse_id"]]
    assert int(after["reserved"]["value"]) == int(before["reserved"]["value"]) - shipped, (sku, before, after)
    if before["in_stock"] is not None:
        assert after["in_stock"] == each(int(before["in_stock"]["value"]) - shipped), (sku, before, after)
    return after


def purchase_order(purchase_order_id, state):
    status, _, body = call(f"/v1/procurement/order-purchase-orders/{purchase_order_id}")
    assert status == 200, (status, body)
    return body if body["state"] == state else None


def in_inventory(purchase_order_id):
    status, _, body = inventory(f"/v1/inventory/purchase-orders/{purchase_order_id}/receipts")
    assert status in (200, 404), (status, body)
    return body if status == 200 else None


def sales_order(order_id, wanted, shipments):
    status, _, order = sales(f"{ORDERS}/{order_id}")
    assert status == 200, (status, order)
    fulfillment = order.get("fulfillment")
    if fulfillment and fulfillment["status"] == wanted and len(fulfillment["shipments"]) == shipments:
        return order
    return None


def main():
    if os.getenv("COMPOSE_PROJECT_NAME") in (None, "", "erp4us", "erp4us-preview"):
        raise RuntimeError("Run the machine builder scenario against a fresh, explicitly named test stack")
    for origin in (MASTER_DATA, SALES, PROCUREMENT, INVENTORY):
        wait_until_ready(origin)

    # 1. Master data: the machine-builder data set, a customer and the two suppliers it buys from.
    # The machine and the spare part keep their seeded prices; the buyer orders them from these two.
    partners, articles = load_data_set()
    customer = partner(pick(partners, "customer"))
    frames = partner(pick(partners, "supplier", "structural"))
    drives = partner(pick(partners, "supplier", "drive"))
    machine, spare = articles[MACHINE], articles[SPARE]
    for article, supplier, days in ((machine, frames, 21), (spare, drives, 7)):
        assert article["sales_price"]["per"] == each(1), article
        set_commercial(article["sku"], kind=article["kind"], sales_price=article["sales_price"],
                       purchase_price=article["purchase_price"],
                       preferred_supplier={"partner_id": supplier["id"], "lead_time_days": days})

    # 2. Quotation with a machine and spare parts at their Master Data sales prices; the customer
    # accepts, it becomes an order.
    quote_id = str(uuid4())
    offer = {"customer_id": customer["id"], "lines": [
        {"sku": MACHINE, "quantity": each(2)},
        {"sku": SPARE, "quantity": each(8), "discount_percent": "10"},
    ]}
    status, _, quote = sales("/v1/sales/quotations", {"id": quote_id, "offer": offer})
    assert status == 201, (status, quote)
    nets = [cents(2 * Decimal(machine["sales_price"]["amount"])),
            cents(8 * Decimal(spare["sales_price"]["amount"]) * Decimal("0.9"))]
    lines = quote["offer"]["lines"]
    assert [line["net"] for line in lines] == [eur(net) for net in nets], lines
    assert [(line["name"], Decimal(line["unit_price"]["amount"])) for line in lines] == [
        (article["name"], Decimal(article["sales_price"]["amount"])) for article in (machine, spare)], lines
    assert not any("product_revision" in line for line in lines), lines
    total = cents(sum(Decimal(net) for net in nets))
    assert quote["offer"]["total"] == eur(total) and quote["offer"]["customer"]["code"] == customer["code"]
    path = f"/v1/sales/quotations/{quote_id}"
    valid_until = (datetime.now(timezone.utc) + timedelta(days=14)).isoformat()
    status, _, issued = sales(path + "/issue", {"expected_revision": 1, "valid_until": valid_until})
    assert status == 200 and issued["quotation_number"].startswith("SQ-"), issued
    assert sales(path + "/accept", {"expected_revision": 2}, subject=BUYER)[0] == 403
    status, _, accepted = sales(path + "/accept", {"expected_revision": 2})
    assert status == 200 and accepted["status"] == "accepted", accepted
    due = (date.today() + timedelta(days=2)).isoformat()
    status, _, order = sales(path + "/conversion", command(expected_revision=3, order_id=str(uuid4()),
                                                           delivery_date=due))
    assert status == 201 and order["source_quotation"]["id"] == quote_id, (status, order)
    status, headers, order = sales(f"{ORDERS}/{order['id']}/confirmation", command(expected_revision=1))
    assert status == 200 and order["status"] == "confirmed", order
    order_number = headers["Sales-Order-Number"]
    assert order_number.startswith("SO-")
    machine_line, spare_line = (line["id"] for line in order["lines"])

    # 3. What is missing: no machine in stock, a few spare parts at most.
    def reserved():
        status, _, body = call(f"/v1/procurement/sales-orders/{order['id']}/availability")
        found = {part["sku"]: part for part in body["parts"]} if status == 200 else {}
        return found if {MACHINE, SPARE} <= set(found) else None
    missing = eventually(reserved, "order reserved in Inventory")
    assert missing[MACHINE]["reserved"] == each(0) and missing[MACHINE]["missing"] == each(2), missing
    spare_missing = int(missing[SPARE]["missing"]["value"])
    assert 0 < spare_missing <= 8 and int(missing[SPARE]["reserved"]["value"]) == 8 - spare_missing, missing

    # 4. One purchase order per preferred supplier, created and issued by the buyer.
    drafts = f"/v1/procurement/sales-orders/{order['id']}/purchase-orders"
    assert call(drafts, command(), subject=SELLER)[0] == 403
    status, _, created = call(drafts, command())
    assert status == 201 and created["unresolved"] == [], created
    by_supplier = {draft["supplier"]["id"]: draft for draft in created["purchase_orders"]}
    assert set(by_supplier) == {frames["id"], drives["id"]}, created
    machine_po, spare_po = by_supplier[frames["id"]], by_supplier[drives["id"]]
    assert [(line["sku"], line["quantity"]) for line in machine_po["lines"]] == [(MACHINE, each(2))]
    assert [(line["sku"], line["quantity"]) for line in spare_po["lines"]] == [(SPARE, each(spare_missing))]
    assert machine_po["total"] == eur(cents(2 * Decimal(machine["purchase_price"]["amount"]))), machine_po
    for draft in (machine_po, spare_po):
        status, _, po = call(f"/v1/procurement/order-purchase-orders/{draft['purchase_order_id']}/issue",
                             command(expected_revision=1))
        assert status == 200 and po["state"] == "issued" and po["purchase_order_number"].startswith("PO-"), po
    ordered = parts(order["id"])
    assert ordered[MACHINE]["ordered"] == each(2) and ordered[SPARE]["missing"] == each(0), ordered

    # 5. Goods receipt: one machine first, then all spare parts; both go to this order.
    def receive(draft, quantity):
        eventually(lambda: in_inventory(draft["purchase_order_id"]), "issued purchase order in Inventory")
        [line] = draft["lines"]
        status, _, receipt = inventory(f"/v1/inventory/purchase-orders/{draft['purchase_order_id']}/receipts",
                                       command(lines=[{"line_id": line["line_id"], "quantity": each(quantity)}]))
        assert status == 201, (status, receipt)
        assert [(row["sales_order_id"], row["quantity"]) for row in receipt["allocations"]] == [
            (order["id"], each(quantity))], receipt
        return receipt

    assert ship(order["id"], [(machine_line, 1)], subject=RECEIVER)[0] == 403
    receive(machine_po, 1)
    eventually(lambda: purchase_order(machine_po["purchase_order_id"], "partly_received"), "partial receipt")
    receive(spare_po, spare_missing)
    eventually(lambda: purchase_order(spare_po["purchase_order_id"], "received"), "spare parts received")
    _, lines = shippable(order["id"])
    assert (lines[machine_line]["ready"], lines[machine_line]["outstanding"]) == (each(1), each(1)), lines
    assert (lines[spare_line]["ready"], lines[spare_line]["outstanding"]) == (each(8), each(0)), lines

    # 6. Partial shipment of what is there, with a delivery note.
    machines, spares = warehouse(MACHINE, order["id"]), warehouse(SPARE, order["id"])
    status, headers, problem = ship(order["id"], [(machine_line, 2)])
    assert status == 422 and is_problem(problem, 422), problem
    first_id = str(uuid4())
    status, _, first = ship(order["id"], [(machine_line, 1), (spare_line, 8)], shipment_id=first_id)
    assert status == 201 and first["delivery_note_number"].startswith("DN-"), (status, first)
    machines, spares = booked_out(MACHINE, machines, 1), booked_out(SPARE, spares, 8)
    partly = eventually(lambda: sales_order(order["id"], "partly_shipped", 1), "partial shipment in Sales")
    assert {line["line_id"]: line["open"] for line in partly["fulfillment"]["lines"]} == {
        machine_line: each(1), spare_line: each(0)}
    status, headers, pdf = delivery_note(order["id"], first_id)
    assert status == 200 and headers["Content-Type"] == "application/pdf" and pdf.startswith(b"%PDF-"), status
    assert f'({first["delivery_note_number"]})'.encode() in pdf
    assert b"(Partial delivery: the open quantities follow in a later delivery.)" in pdf

    # The last machine arrives and ships; the order is complete.
    receive(machine_po, 1)
    machines = warehouse(MACHINE, order["id"])
    second_id = str(uuid4())
    status, _, second = ship(order["id"], [(machine_line, 1)], shipment_id=second_id)
    assert status == 201, (status, second)
    booked_out(MACHINE, machines, 1)

    # 7. Final states: order shipped, purchase orders received, nothing left to ship or buy.
    shipped = eventually(lambda: sales_order(order["id"], "shipped", 2), "complete shipment in Sales")
    assert all(line["open"] == each(0) for line in shipped["fulfillment"]["lines"]), shipped
    status, _, pdf = delivery_note(order["id"], second_id)
    assert status == 200 and b"(This delivery completes your order.)" in pdf
    for draft in (machine_po, spare_po):
        done = eventually(lambda: purchase_order(draft["purchase_order_id"], "received"), "purchase order received")
        assert not done["overdue"], done
    body, lines = shippable(order["id"])
    assert [row["shipment_id"] for row in body["shipments"]] == [first_id, second_id]
    assert all(line["shipped"] == line["ordered"] and line["outstanding"] == each(0) for line in lines.values())
    assert ship(order["id"], [(machine_line, 1)])[0] == 422
    print(f"Machine builder scenario passed: {issued['quotation_number']} → {order_number}"
          f" → {len(created['purchase_orders'])} purchase orders → 3 receipts → 2 delivery notes")


if __name__ == "__main__":
    main()

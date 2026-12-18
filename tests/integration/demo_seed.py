"""The demo company: the machine-builder seed with its months of history, loaded through the public
APIs of Master Data, Sales, Inventory and Procurement into an empty tenant, then loaded again."""
import json
import os
import subprocess
import sys
import time

from identity_fixture import DEMO_SEED_SUBJECT, DEMO_TENANT, ORGANIZATION, token
from machine_builder import SEED
from order_purchasing import INVENTORY, PROCUREMENT
from sales_drafts import ORIGIN as SALES
from smoke import base as MASTER_DATA, request, wait_until_ready

SCOPE = (DEMO_TENANT, ORGANIZATION)


def run_seed():
    bearer = token(subject=DEMO_SEED_SUBJECT, exp=int(time.time()) + 3600)
    result = subprocess.run(
        [sys.executable, str(SEED), "--base-url", MASTER_DATA, "--inventory-url", INVENTORY,
         "--sales-url", SALES, "--procurement-url", PROCUREMENT, "--tenant", DEMO_TENANT,
         "--organization", ORGANIZATION, "--profile", "machine-builder", "--into-empty-company", "--json"],
        env={**os.environ, "ERP4US_SEED_TOKEN": bearer}, capture_output=True, text=True, timeout=1800,
        check=False)
    assert result.returncode == 0, result.stderr[-3000:]
    return json.loads(result.stdout)


def read(origin, path):
    status, _, body = request(path, bearer=token(subject=DEMO_SEED_SUBJECT), scope=SCOPE, origin=origin)
    assert status == 200, (path, status, body)
    return body


def main():
    for origin in (MASTER_DATA, SALES, PROCUREMENT, INVENTORY):
        wait_until_ready(origin)
    summary = run_seed()
    history = summary["history"]
    for key, least in (("sales_orders", 7), ("quotations", 12), ("purchase_orders", 18), ("goods_receipts", 11),
                       ("shipments", 5), ("delivered_units", 3), ("invoices", 3), ("payments", 2),
                       ("service_entries", 3), ("bins", 6), ("versions_released", 2),
                       ("price_history_articles", 6)):
        assert history.get(key, 0) >= least, (key, history)
    attention = read(PROCUREMENT, "/v1/procurement/order-purchase-orders/attention-today")
    assert attention["overdue"] >= 2 and attention["unconfirmed"] >= 2, attention
    checked = read(PROCUREMENT, "/v1/procurement/supplier-invoices?limit=10")["items"]
    assert sorted(item["status"] for item in checked) == ["exception", "matched"], (history, checked)
    deviation = next(item for item in checked if item["status"] == "exception")["check"]["deviations"]
    assert [d["code"] for d in deviation] == ["price"], deviation
    assert read(PROCUREMENT, "/v1/procurement/reorder-proposal")["purchase_orders"], "reorder proposal empty"
    statuses = sorted(item["status"] for item in read(SALES, "/v1/sales/invoices?limit=50")["items"])
    assert statuses == ["open", "paid", "partly_paid"], statuses
    receivable = read(SALES, "/v1/sales/invoices/open-items")
    assert sorted(item["status"] for item in receivable["items"]) == ["open", "partly_paid"], receivable
    assert read(PROCUREMENT, "/v1/procurement/supplier-invoices/open-items")["items"] == [], "nothing approved"
    orders = history["orders"]
    states = {key: (read(SALES, f"/v1/sales/orders/{order}").get("fulfillment") or {}).get("status")
              for key, order in orders.items()}
    assert states["partly-shipped"] == "partly_shipped" and states["shipped"] == "shipped", states
    again = run_seed()
    assert again["state"] == "already_loaded" and "history" not in again, again
    print(f"Demo company loaded in {summary['seconds']} s (history {history['seconds']} s): "
          f"{history['sales_orders']} orders, {history['purchase_orders']} purchase orders, "
          f"{history['invoices']} invoices; a second run changed nothing")


if __name__ == "__main__":
    main()

"""Reconcile both live owners on a fresh synthetic Compose stack."""

from datetime import datetime
import os

from novamotion_scenario import (
    FOREIGN_SCOPES, SCENARIO, call, fixture_id, partner, seed_material_plan, seed_order,
    seed_purchase,
)
from procurement_handoff import PROCUREMENT
from sales_inventory import INVENTORY, SALES
from smoke import base as MASTER_DATA
from smoke import wait_until_ready


READER = "synthetic-receipt-timing-reader"
RECEIVER = "synthetic-receipt-timing-receiver"
FRIDAY = "2026-03-20T15:00:00Z"
MONDAY = "2026-03-23T09:00:00Z"


def exercise():
    for owner in (MASTER_DATA, SALES, INVENTORY, PROCUREMENT):
        wait_until_ready(owner)
    order = seed_order(partner("customer", SCENARIO["customer"]))
    plan, plan_path, _ = seed_material_plan(order)
    purchase_path, batch, purchase = seed_purchase(plan, partner("supplier", SCENARIO["supplier"]))
    po = purchase["purchase_order_id"]
    lines = {row["sku"]: row for row in purchase["lines"]}

    def paths(sku):
        suffix = f"/{po}/lines/{lines[sku]['purchase_line_id']}"
        return purchase_path.replace("/v1/", "/v2/", 1) + suffix, plan_path + "/purchase-orders" + suffix + "/receipts"

    line_path, receipts = paths("NM-SENSOR")
    line_id = lines["NM-SENSOR"]["purchase_line_id"]
    supplier = purchase["supplier"]
    for revision, date in enumerate((FRIDAY[:10], MONDAY[:10])):
        excerpt = (f"Supplier: {supplier['code']}\nPurchase order: {po}\nLine: {line_id}\n"
                   f"Quantity: 10 EA\nDelivery date: {date}")
        call(line_path.replace("/v2/", "/v1/", 1) + "/supplier-confirmation",
             origin=PROCUREMENT, subject="synthetic-confirmation-buyer", statuses=(201,),
             body={"command_id": fixture_id(f"sensor-commitment-{revision}"),
                   "expected_revision": revision, "supplier_id": supplier["id"],
                   "supplier_code": supplier["code"], "confirmed_pieces": "10",
                   "confirmed_delivery_date": date, "source_excerpt": excerpt})

    reliability = line_path + "/delivery-reliability"
    joined = reliability + "/receipt-timing"
    v21 = call(reliability, origin=PROCUREMENT, subject=READER)
    assert v21["original_confirmation"]["confirmed_delivery_date"] == FRIDAY[:10]
    assert v21["latest_confirmation"]["confirmed_delivery_date"] == MONDAY[:10]
    assert v21["line"]["ordered_pieces"] == "10" and v21["batch_id"] == batch["batch_id"]
    assert v21["status"] == "unknown" and v21["assessment_version"] == 1
    for subject in ("synthetic-writer", "synthetic-receipt-timing-no-source"):
        assert call(joined, origin=PROCUREMENT, subject=subject) == {
            "commitment_evidence": v21, "receipt_timing": None,
        }
        call(receipts + "/timing", origin=INVENTORY, subject=subject, statuses=(403,))
    call(joined, origin=PROCUREMENT, subject=RECEIVER, statuses=(403,))
    call(joined + "?as_of=" + FRIDAY, origin=PROCUREMENT, subject=READER, statuses=(400,))
    call(joined.replace(line_id, fixture_id("other-line")), origin=PROCUREMENT,
         subject=READER, statuses=(404,))
    for scope in FOREIGN_SCOPES:
        call(joined, origin=PROCUREMENT, subject=READER, scope=scope, statuses=(403,))
        call(receipts + "/timing", origin=INVENTORY, subject=READER, scope=scope, statuses=(403,))

    def snapshot(endpoint=joined, owner_receipts=receipts):
        answer = call(endpoint, origin=PROCUREMENT, subject=READER)
        assert set(answer) == {"commitment_evidence", "receipt_timing"}
        assert answer["commitment_evidence"]["status"] == "unknown"
        timing = answer["receipt_timing"]
        owner = call(owner_receipts + "/timing", origin=INVENTORY, subject=READER)
        # A separate owner read has its own observation time.
        owner["checkpoint"]["observed_at"] = timing["checkpoint"]["observed_at"]
        assert timing == owner
        checkpoint = timing["checkpoint"]
        assert (checkpoint["plan_id"], checkpoint["order_id"], checkpoint["line_id"]) == (
            plan["id"], plan["order_id"], plan["line_id"],
        )
        return answer, timing

    _, empty = snapshot()
    assert empty["effective_time_completeness"] == "no_receipts"
    assert empty["receipts"] == [] and empty["checkpoint"]["accepted_pieces"] == "0"

    def prepare(path, amount, previous=None):
        return call(path + "/intent", origin=INVENTORY, subject=RECEIVER, statuses=(201,),
                    body={"pieces": amount, "acknowledged_receipt_id": previous})["receipt_id"]

    def confirm(path, intent, statuses=(201,)):
        return call(path, origin=INVENTORY, subject=RECEIVER, body=intent, statuses=statuses)

    # Enter the Monday lot first; physical order and ERP posting sequence differ.
    first = prepare(receipts, "4")
    _, before_post = snapshot()
    assert before_post["checkpoint"]["through_receipt_sequence"] == 0
    monday_post = confirm(receipts, {"receipt_id": first, "pieces": "4", "effective_accepted_at": MONDAY})
    last = prepare(receipts, "6", first)
    friday = {"receipt_id": last, "pieces": "6", "effective_accepted_at": FRIDAY}
    friday_post = confirm(receipts, friday)
    assert confirm(receipts, friday, (200,)) == friday_post
    confirm(receipts, {**friday, "effective_accepted_at": MONDAY}, (409,))

    answer, timing = snapshot()
    assert answer["commitment_evidence"] == v21 == call(reliability, origin=PROCUREMENT, subject=READER)
    assert timing["checkpoint"]["accepted_pieces"] == "10"
    assert timing["checkpoint"]["through_receipt_sequence"] == 2
    assert timing["effective_time_completeness"] == "complete"
    for sequence, amount, effective_time, posting in (
        (1, "4", MONDAY, monday_post), (2, "6", FRIDAY, friday_post),
    ):
        lot = timing["receipts"][sequence - 1]
        assert lot == {"sequence": sequence, "pieces": amount, "receipt_id": posting["receipt_id"],
                       "effective_accepted_at": effective_time, "effective_time_source": "receiver_attested",
                       "posted_at": posting["posted_at"]}
        assert datetime.fromisoformat(lot["posted_at"]) > datetime.fromisoformat(MONDAY)
        assert datetime.fromisoformat(timing["checkpoint"]["observed_at"]) >= datetime.fromisoformat(lot["posted_at"])

    legacy_line, legacy_receipts = paths("NM-SPINDLE")
    legacy_id = prepare(legacy_receipts, "1")
    legacy = {"receipt_id": legacy_id, "pieces": "1"}
    posting = confirm(legacy_receipts, legacy)
    assert confirm(legacy_receipts, legacy, (200,)) == posting
    _, legacy_timing = snapshot(legacy_line + "/delivery-reliability/receipt-timing", legacy_receipts)
    assert legacy_timing["effective_time_completeness"] == "incomplete"
    assert legacy_timing["receipts"] == [{
        "receipt_id": legacy_id, "sequence": 1, "pieces": "1", "posted_at": posting["posted_at"],
        "effective_accepted_at": None, "effective_time_source": "unknown",
    }]
    assert snapshot()[1]["receipts"] == timing["receipts"]
    print("Both owners reconciled Friday/Monday and legacy posting evidence; historical status remains unknown")


if __name__ == "__main__":
    if not __debug__ or os.getenv("COMPOSE_PROJECT_NAME") in (None, "", "erp4us", "erp4us-preview"):
        raise SystemExit("Use the disposable Compose test stack with assertions enabled")
    exercise()

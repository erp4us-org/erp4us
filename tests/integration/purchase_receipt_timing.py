"""Reconcile both live owners on a fresh synthetic Compose stack."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
import json
import os
from urllib.parse import urlencode
from zoneinfo import ZoneInfo

from identity_fixture import ORGANIZATION, TENANT
from novamotion_scenario import (
    FOREIGN_SCOPES, SCENARIO, call, fixture_id, partner, seed_material_plan, seed_order,
    seed_purchase,
)
from procurement_handoff import PROCUREMENT, manage
from sales_inventory import INVENTORY, SALES
from smoke import base as MASTER_DATA
from smoke import request, wait_until_ready


READER = "synthetic-receipt-timing-reader"
RECEIVER = "synthetic-receipt-timing-receiver"
LOCATION_ADMIN = "synthetic-receipt-location-admin"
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

    def record_promise(sku, revision, date):
        line = lines[sku]
        path, _ = paths(sku)
        amount = line["pieces"]
        excerpt = (f"Supplier: {supplier['code']}\nPurchase order: {po}\nLine: {line['purchase_line_id']}\n"
                   f"Quantity: {amount} EA\nDelivery date: {date}")
        call(path.replace("/v2/", "/v1/", 1) + "/supplier-confirmation",
             origin=PROCUREMENT, subject="synthetic-confirmation-buyer", statuses=(201,),
             body={"command_id": fixture_id(f"{sku}-commitment-{revision}"),
                   "expected_revision": revision, "supplier_id": supplier["id"],
                   "supplier_code": supplier["code"], "confirmed_pieces": amount,
                   "confirmed_delivery_date": date, "source_excerpt": excerpt})

    for revision, date in enumerate((FRIDAY[:10], MONDAY[:10])):
        record_promise("NM-SENSOR", revision, date)

    reliability = line_path + "/delivery-reliability"
    joined = reliability + "/receipt-timing"
    explanation_path = reliability + "/explanation"
    zone = "?business_zone=Europe/Berlin"

    def explain(path=explanation_path, subject=READER):
        body = call(path + zone, origin=PROCUREMENT, subject=subject)
        assert (body["tenant_id"], body["organization_id"]) == (TENANT, ORGANIZATION)
        assessment = body["assessment"]
        assert assessment["definition"] == "observed-purchase-line-delivery/1-proposal"
        assert assessment["business_zone"] == "Europe/Berlin"
        return body

    v21 = call(reliability, origin=PROCUREMENT, subject=READER)
    assert v21["original_confirmation"]["confirmed_delivery_date"] == FRIDAY[:10]
    assert v21["latest_confirmation"]["confirmed_delivery_date"] == MONDAY[:10]
    assert v21["line"]["ordered_pieces"] == "10" and v21["batch_id"] == batch["batch_id"]
    assert v21["status"] == "unknown" and v21["assessment_version"] == 1
    for subject in ("synthetic-writer", "synthetic-receipt-timing-no-source"):
        no_source = call(joined, origin=PROCUREMENT, subject=subject)
        assert no_source == {"commitment_evidence": v21, "receipt_timing": None}
        denied_source = explain(subject=subject)
        assert denied_source["evidence"] == no_source
        assert denied_source["assessment"]["timing_evidence"] == "receipt_source_unavailable"
        for field in ("posted_fulfillment_ratio", "on_time_observed_ratio", "late_observed_ea"):
            assert denied_source["assessment"][field] is None
        call(receipts + "/timing", origin=INVENTORY, subject=subject, statuses=(403,))
    call(joined, origin=PROCUREMENT, subject=RECEIVER, statuses=(403,))
    call(joined + "?as_of=" + FRIDAY, origin=PROCUREMENT, subject=READER, statuses=(400,))
    call(joined.replace(line_id, fixture_id("other-line")), origin=PROCUREMENT,
         subject=READER, statuses=(404,))
    call(explanation_path + zone, origin=PROCUREMENT, subject=RECEIVER, statuses=(403,))
    for query in ("", "?business_zone=%2B01:00", "?business_zone=Etc/Unknown",
                  zone + "&business_zone=UTC", zone + "&as_of=" + FRIDAY):
        call(explanation_path + query, origin=PROCUREMENT, subject=READER, statuses=(400,))
    call(explanation_path.replace(line_id, fixture_id("other-line")) + zone,
         origin=PROCUREMENT, subject=READER, statuses=(404,))
    for scope in FOREIGN_SCOPES:
        call(joined, origin=PROCUREMENT, subject=READER, scope=scope, statuses=(403,))
        assert call(explanation_path + zone, origin=PROCUREMENT, subject=READER,
                    scope=scope, statuses=(403,))["status"] == 403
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
    empty_assessment = explain()["assessment"]
    assert empty_assessment["posting_fulfillment"] == "no_postings"
    assert empty_assessment["posted_fulfillment_ratio"] == {"numerator_ea": 0, "denominator_ea": 10}
    assert empty_assessment["on_time_observed_ratio"] is None

    def prepare(path, amount, previous=None, **options):
        body = {"pieces": amount, "acknowledged_receipt_id": previous, **options}
        intent = call(path + "/intent", origin=INVENTORY, subject=RECEIVER, statuses=(201,), body=body)
        assert intent.get("destination") == options.get("destination")
        return intent["receipt_id"]

    def confirm(path, intent, statuses=(201,)):
        return call(path, origin=INVENTORY, subject=RECEIVER, body=intent, statuses=statuses)

    # Adopt the saved plan's warehouse through the existing owner command.
    manage("exec", "-T", "inventory", "/usr/local/bin/inventory", "provision-warehouse")
    warehouse = plan["warehouse_id"]
    location_root = f"/v1/inventory/warehouses/{warehouse}"
    call("/v1/inventory/warehouses", origin=INVENTORY, subject=LOCATION_ADMIN, statuses=(201,),
         body={"adopt_warehouse_id": warehouse, "code": "RECEIVING", "name": "Receiving"})

    def make_bin(code, revision):
        location = call(location_root + "/locations", origin=INVENTORY, subject=LOCATION_ADMIN,
                        statuses=(201,), body={"expected_revision": revision, "code": code, "name": code})
        return {"warehouse_id": warehouse, "location_id": location["id"]}

    bin_a, bin_b = make_bin("BIN-A", 1), make_bin("BIN-B", 2)
    item = {"sku": "NM-SENSOR", "revision": lines["NM-SENSOR"]["revision"]}
    stock_path = location_root + "/stock?" + urlencode({k: v for k, v in item.items() if v is not None})

    def stock(destination=None):
        suffix = "" if destination is None else "&location_id=" + destination["location_id"]
        return call(stock_path + suffix, origin=INVENTORY, subject=RECEIVER)

    pool_before = stock()["buckets"]
    first_command = {"pieces": "4", "acknowledged_receipt_id": None, "destination": bin_a}
    call(receipts + "/intent", origin=INVENTORY, subject=READER, statuses=(403,), body=first_command)
    for scope in FOREIGN_SCOPES:
        call(receipts + "/intent", origin=INVENTORY, subject=RECEIVER, scope=scope,
             statuses=(403,), body=first_command)
    # Enter the Monday lot first; physical order and ERP posting sequence differ.
    first = prepare(receipts, "4", destination=bin_a)
    _, before_post = snapshot()
    assert before_post["checkpoint"]["through_receipt_sequence"] == 0
    assert stock(bin_a)["total"] is None
    monday = {"receipt_id": first, "pieces": "4", "effective_accepted_at": MONDAY}
    confirm(receipts, monday, (409,))
    monday_post = confirm(receipts, {**monday, "destination": bin_a})
    partial_explanation = explain()["assessment"]
    assert partial_explanation["posting_fulfillment"] == "partial"
    assert partial_explanation["posted_fulfillment_ratio"] == {"numerator_ea": 4, "denominator_ea": 10}
    last = prepare(receipts, "6", first, destination=bin_b)
    friday = {"receipt_id": last, "pieces": "6", "effective_accepted_at": FRIDAY, "destination": bin_b}
    with ThreadPoolExecutor(max_workers=2) as workers:
        duplicate = list(workers.map(lambda _: confirm(receipts, friday, (200, 201)), range(2)))
    friday_post = duplicate[0]
    assert duplicate == [friday_post, friday_post]
    explained_before_retry = explain()
    assert confirm(receipts, friday, (200,)) == friday_post
    confirm(receipts, {**friday, "effective_accepted_at": MONDAY}, (409,))
    confirm(receipts, {**friday, "destination": bin_a}, (409,))
    excess = {"pieces": "1", "acknowledged_receipt_id": last}
    for selection in ({}, {"destination": bin_b}):
        assert call(receipts + "/intent", origin=INVENTORY, subject=RECEIVER, statuses=(409,),
                    body={**excess, **selection}) == {"code": "over_receipt"}

    def verify_stock_and_journal():
        ids = {first, last}
        journal = call(location_root + "/stock-movements?limit=50", origin=INVENTORY, subject=RECEIVER)
        movements = [row for row in journal["rows"] if row["references"].get("receipt_id") in ids]
        assert len(movements) == 2
        assert [bucket for bucket in stock()["buckets"] if bucket["location_id"] is None] == pool_before
        for destination, receipt, amount in ((bin_a, monday_post, "4"), (bin_b, friday_post, "6")):
            row = next(row for row in movements if row["references"]["receipt_id"] == receipt["receipt_id"])
            quantities = {"physical": amount, "reserved": amount, "available": "0"}
            assert receipt["destination"] == destination
            allocation = receipt["allocation_after"]
            assert (allocation["purchase_order_id"], allocation["purchase_line_id"]) == (po, line_id)
            assert receipt["bin_stock"] == {"before": None, "after": {**quantities, "stock_revision": 1}}
            bin_state = stock(destination)
            assert bin_state["total"] == quantities
            assert bin_state["count_snapshot"]["stock_revision"] == 1
            assert row["kind"] == "purchase-receipt" and row["warehouse_delta"] == amount
            assert row["source"] is None and row["destination"] == {"location_id": destination["location_id"]}
            assert row["item"] == item
            assert row["references"] == {"receipt_id": receipt["receipt_id"], "plan_id": plan["id"]}

    verify_stock_and_journal()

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

    explained = explain()
    explanation = explained["assessment"]
    observed_timing = explained["evidence"]["receipt_timing"]
    observed_at = datetime.fromisoformat(observed_timing["checkpoint"]["observed_at"])
    assert observed_at >= datetime.fromisoformat(timing["checkpoint"]["observed_at"])
    # Separate owner reads have independent observation times; posting evidence is stable.
    for other in (answer, explained_before_retry["evidence"]):
        other["receipt_timing"]["checkpoint"]["observed_at"] = observed_timing["checkpoint"]["observed_at"]
        assert other == explained["evidence"]
    for key in ("posted_fulfillment_ratio", "on_time_observed_ratio", "late_observed_ea"):
        assert explained_before_retry["assessment"][key] == explanation[key]
    assert explanation["business_observation_date"] == observed_at.astimezone(
        ZoneInfo("Europe/Berlin")
    ).date().isoformat()
    assert explanation["exclusive_deadline_utc"] == "2026-03-20T23:00:00Z"
    assert explanation["posted_fulfillment_ratio"] == {"numerator_ea": 10, "denominator_ea": 10}
    assert explanation["on_time_observed_ratio"] == {"numerator_ea": 6, "denominator_ea": 10}
    assert explanation["late_observed_ea"] == 4 and explanation["promise_window"] == "deadline_passed"
    assert explanation["timing_evidence"] == "complete"
    assert {"closure", "overdue_open", "historical_otif"}.isdisjoint(explanation)

    legacy_line, legacy_receipts = paths("NM-SPINDLE")
    record_promise("NM-SPINDLE", 0, "2099-03-20")
    legacy_id = prepare(legacy_receipts, "1")
    legacy = {"receipt_id": legacy_id, "pieces": "1"}
    posting = confirm(legacy_receipts, legacy)
    assert {"destination", "bin_stock"}.isdisjoint(posting)
    assert confirm(legacy_receipts, legacy, (200,)) == posting
    _, legacy_timing = snapshot(
        legacy_line + "/delivery-reliability/receipt-timing", legacy_receipts,
    )
    assert legacy_timing["effective_time_completeness"] == "incomplete"
    assert legacy_timing["receipts"] == [{
        "receipt_id": legacy_id, "sequence": 1, "pieces": "1", "posted_at": posting["posted_at"],
        "effective_accepted_at": None, "effective_time_source": "unknown",
    }]
    legacy_explanation = explain(legacy_line + "/delivery-reliability/explanation")["assessment"]
    assert legacy_explanation["posted_fulfillment_ratio"]["numerator_ea"] == 1
    assert legacy_explanation["posting_fulfillment"] == "partial"
    assert legacy_explanation["promise_window"] == "not_yet_due"
    assert legacy_explanation["timing_evidence"] == "incomplete"
    assert legacy_explanation["on_time_observed_ratio"] is None
    assert legacy_explanation["late_observed_ea"] is None
    assert snapshot()[1]["receipts"] == timing["receipts"]

    manage("stop", "inventory")
    try:
        unavailable = explain()
        assert unavailable["evidence"] == {"commitment_evidence": v21, "receipt_timing": None}
        assert unavailable["assessment"]["timing_evidence"] == "receipt_source_unavailable"
        assert unavailable["assessment"]["posted_fulfillment_ratio"] is None
    finally:
        manage("start", "inventory")
    wait_until_ready(INVENTORY)
    assert confirm(receipts, friday, (200,)) == friday_post
    verify_stock_and_journal()
    manage("restart", "procurement")
    wait_until_ready(PROCUREMENT)
    recovered, recovered_timing = snapshot()
    assert recovered["commitment_evidence"] == v21
    assert recovered_timing["receipts"] == timing["receipts"]
    assert recovered_timing["checkpoint"]["accepted_pieces"] == "10"
    print(json.dumps(explanation, indent=2, sort_keys=True))
    print("Both owners reconciled scoped receipt evidence, including after outage and restart")


def check_explanation_disabled():
    wait_until_ready(PROCUREMENT)
    sample = fixture_id("disabled-explanation")
    path = (f"/v2/procurement/proposals/by-plan/{sample}/purchase-orders/{sample}/lines/"
            f"{sample}/delivery-reliability")
    assert request(path + "/explanation", bearer=None, origin=PROCUREMENT)[0] == 404
    assert request(path + "/receipt-timing", bearer=None, origin=PROCUREMENT)[0] == 401


if __name__ == "__main__":
    if not __debug__ or os.getenv("COMPOSE_PROJECT_NAME") in (None, "", "erp4us", "erp4us-preview"):
        raise SystemExit("Use the disposable Compose test stack with assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--expect-explanation-disabled", action="store_true")
    if parser.parse_args().expect_explanation_disabled:
        check_explanation_disabled()
    else:
        exercise()

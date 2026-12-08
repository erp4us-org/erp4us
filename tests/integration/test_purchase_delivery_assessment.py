"""Synthetic v2.2 counterexamples that do not require a live owner."""

from copy import deepcopy
from unittest import TestCase
from uuid import UUID

from purchase_delivery_assessment import assess


TENANT, ORG, PLAN, PO, LINE, BATCH, ORDER, SALES_LINE, BUYER, ORIGINAL, LATEST = (
    str(UUID(int=index)) for index in range(1, 12)
)
OBSERVED = "2026-03-24T11:00:00Z"
DEADLINE = "2026-03-20T23:00:00Z"  # Saturday midnight in Berlin, still Friday in UTC.


def lot(sequence, quantity, effective):
    return {
        "receipt_id": str(UUID(int=100 + sequence)), "sequence": sequence, "pieces": str(quantity),
        "posted_at": "2026-03-24T10:00:00Z", "effective_accepted_at": effective,
        "effective_time_source": "receiver_attested" if effective else "unknown",
    }


def snapshot(*lots, ordered=10, observed=OBSERVED):
    line = {"purchase_order_id": PO, "purchase_line_id": LINE, "sku": "NM-SENSOR", "revision": "A", "unit": "EA"}
    checkpoint = {
        **line, "tenant_id": TENANT, "organization_id": ORG, "plan_id": PLAN, "order_id": ORDER,
        "line_id": SALES_LINE, "observed_at": observed, "completeness": "complete",
        "accepted_pieces": str(sum(int(lot["pieces"]) for lot in lots)), "through_receipt_sequence": len(lots),
    }
    original = {"revision": 1, "confirmed_delivery_date": "2026-03-20",
                "recorded_at": "2026-03-18T10:00:00Z", "command_id": ORIGINAL, "actor_id": BUYER}
    latest = {**original, "revision": 2, "confirmed_delivery_date": "2026-03-23",
              "recorded_at": "2026-03-19T10:00:00Z", "command_id": LATEST}
    completeness = "no_receipts"
    if lots:
        completeness = "complete" if all(lot["effective_accepted_at"] for lot in lots) else "incomplete"
    return {
        "commitment_evidence": {
            "plan_id": PLAN, "batch_id": BATCH,
            "line": {**line, "ordered_pieces": str(ordered), "supplier": {
                "id": str(UUID(int=12)), "code": "SYNTHETIC", "name": "Synthetic supplier",
            }},
            "requested_delivery": None, "original_confirmation": original, "latest_confirmation": latest,
            "assessment_version": 1, "status": "unknown",
            "unavailable_sources": ["accepted_receipt_timeline_at_cutoff", "business_date_cutoff"],
        },
        "receipt_timing": {
            "checkpoint": checkpoint, "source": "inventory_confirmed_purchase_receipts",
            "corrections": "unsupported", "record_completeness": "complete",
            "effective_time_completeness": completeness, "receipts": list(lots),
        },
    }


class PurchaseDeliveryAssessment(TestCase):
    def explain(self, body, *, status=200, cutoff=OBSERVED, zone="Europe/Berlin"):
        return assess(status, body, scope=(TENANT, ORG), line_key=(PLAN, PO, LINE),
                      business_zone=zone, observation_cutoff=cutoff)

    def test_amended_promise_and_exclusive_local_deadline(self):
        body = snapshot(lot(1, 4, DEADLINE), lot(2, 6, "2026-03-20T22:59:59.999Z"))
        result = self.explain(body)
        self.assertEqual(self.explain(deepcopy(body)), result)
        self.assertEqual(result["observed_at"], OBSERVED)
        self.assertEqual(result["business_observation_date"], "2026-03-24")
        self.assertEqual(result["exclusive_deadline_utc"], "2026-03-20T23:00:00+00:00")
        self.assertEqual(result["commitments"]["original"]["command_id"], ORIGINAL)
        self.assertEqual(result["commitments"]["latest"]["command_id"], LATEST)
        self.assertEqual(result["posted_fulfillment_ratio"], {"numerator_ea": 10, "denominator_ea": 10})
        self.assertEqual(result["on_time_observed_ratio"], {"numerator_ea": 6, "denominator_ea": 10})
        self.assertEqual(result["late_observed_ea"], 4)
        self.assertEqual(result["historical_otif"], "unsupported")

    def test_partial_postings_are_separate_from_due_window_and_open_state(self):
        before = "2026-03-20T22:50:00Z"
        friday = lot(1, 6, "2026-03-20T20:00:00Z")
        friday["posted_at"] = before
        not_due = self.explain(snapshot(friday, observed=before), cutoff=before)
        past_due = self.explain(snapshot(friday, observed=DEADLINE), cutoff=DEADLINE)
        self.assertEqual(not_due["promise_window"], "not_yet_due")
        self.assertEqual(past_due["promise_window"], "deadline_passed")
        for result in (not_due, past_due):
            self.assertEqual(result["posting_fulfillment"], "partial")
            self.assertEqual(result["overdue_open"], "unknown")
            self.assertEqual(result["late_observed_ea"], 0)

    def test_historical_cutoff_cannot_be_rebuilt_from_present_postings(self):
        body = snapshot(lot(1, 10, "2026-03-20T20:00:00Z"))
        result = self.explain(body, cutoff=DEADLINE)
        self.assertEqual(result["timing_evidence"], "incompatible_snapshot_or_cutoff")
        self.assertIsNone(result["observed_at"])
        self.assertIsNone(result["posted_fulfillment_ratio"])
        self.assertIsNone(result["on_time_observed_ratio"])

    def test_missing_physical_time_and_empty_snapshot_are_not_delivery_facts(self):
        for body, reason, accepted in (
            (snapshot(lot(1, 6, "2026-03-20T20:00:00Z"), lot(2, 4, None)), "incomplete", 10),
            (snapshot(), "no_receipts", 0),
        ):
            with self.subTest(reason=reason):
                result = self.explain(body)
                self.assertEqual(result["timing_evidence"], reason)
                self.assertEqual(result["posted_fulfillment_ratio"]["numerator_ea"], accepted)
                self.assertIsNone(result["on_time_observed_ratio"])
                self.assertIsNone(result["late_observed_ea"])

    def test_denial_and_joined_null_do_not_expose_receipts_or_infer_zero(self):
        body = snapshot()
        denied = self.explain(body, status=403)
        self.assertEqual(denied["timing_evidence"], "denied")
        self.assertIsNone(denied["commitments"])
        body["receipt_timing"] = None
        unavailable = self.explain(body, cutoff=None)
        self.assertEqual(unavailable["timing_evidence"], "receipt_source_unavailable")
        self.assertIsNotNone(unavailable["commitments"])
        for result in (denied, unavailable):
            self.assertIsNone(result["posted_fulfillment_ratio"])
            self.assertIsNone(result["receipt_evidence"])

    def test_snapshot_bound_duplicates_and_wrong_scope(self):
        at_bound = snapshot(*(lot(i, 1, DEADLINE) for i in range(1, 51)), ordered=51)
        self.assertEqual(self.explain(at_bound)["late_observed_ea"], 50)
        over_bound = snapshot(*(lot(i, 1, DEADLINE) for i in range(1, 52)), ordered=51)
        owner_limit = deepcopy(at_bound)
        owner_limit["receipt_timing"].update(record_completeness="limit_exceeded", receipts=[])
        duplicate = snapshot(lot(1, 5, DEADLINE), lot(2, 5, DEADLINE))
        duplicate["receipt_timing"]["receipts"][1]["receipt_id"] = duplicate["receipt_timing"]["receipts"][0]["receipt_id"]
        foreign = deepcopy(at_bound)
        foreign["receipt_timing"]["checkpoint"]["organization_id"] = str(UUID(int=99))
        for label, body in (("51 lots", over_bound), ("owner limit", owner_limit),
                            ("duplicate lot", duplicate), ("wrong organization", foreign)):
            with self.subTest(label=label):
                result = self.explain(body)
                self.assertEqual(result["timing_evidence"], "incompatible_snapshot_or_cutoff")
                self.assertIsNone(result["posted_fulfillment_ratio"])
                self.assertIsNone(result["receipt_evidence"])

    def test_unknown_closure_and_untrusted_cancellation_do_not_imply_zero_open(self):
        body = snapshot(lot(1, 6, DEADLINE))
        result = self.explain(body)
        self.assertEqual(result["posting_fulfillment"], "partial")
        self.assertEqual(result["closure"], "unknown")
        self.assertEqual(result["overdue_open"], "unknown")
        # A synthetic cancellation outside the joined contract cannot establish operational closure.
        result = self.explain({**body, "closure": {"state": "cancelled"}})
        self.assertEqual(result["timing_evidence"], "invalid_commitment_evidence")
        self.assertEqual(result["overdue_open"], "unknown")
        self.assertIsNone(result["posted_fulfillment_ratio"])

    def test_missing_promise_or_business_boundary_does_not_change_posting_facts(self):
        body = snapshot(lot(1, 4, DEADLINE))
        result = self.explain(body, zone="missing/receiving-zone")
        self.assertEqual(result["timing_evidence"], "business_boundary_unavailable")
        self.assertEqual(result["posting_fulfillment"], "partial")
        evidence = body["commitment_evidence"]
        # Apia skipped 2011-12-30; the midnight ending the 29th cannot be resolved.
        evidence["original_confirmation"]["confirmed_delivery_date"] = "2011-12-29"
        result = self.explain(body, zone="Pacific/Apia")
        self.assertEqual(result["timing_evidence"], "business_boundary_unavailable")
        self.assertIsNone(result["exclusive_deadline_utc"])
        evidence.update(original_confirmation=None, latest_confirmation=None,
                        requested_delivery={"date": "2026-03-20", "actor_id": BUYER, "terms_revision": 1})
        result = self.explain(body)
        self.assertEqual(result["timing_evidence"], "original_promise_unrecorded")
        self.assertIsNone(result["on_time_observed_ratio"])

from copy import deepcopy
from dataclasses import replace
from datetime import datetime, timedelta, timezone
import json
import subprocess
import unittest
from unittest.mock import patch
from uuid import UUID

from forecast import Currency, Cutoff
from owner_assembly import IssuedLineStatus, PurchasePin, _assemble_batch, assemble_issued_line


class IssuedLineAssemblyTest(unittest.TestCase):
    def setUp(self):
        self.pin = PurchasePin(
            *(UUID(int=number) for number in range(1, 10)),
            terms_revision=2, policy_id=UUID(int=10), policy_revision=3,
            sku="NM-ENDPLATE", item_revision="A",
        )
        self.issued = datetime(2026, 3, 20, 9, 46, 40, tzinfo=timezone.utc)
        self.cutoff = Cutoff(self.issued, self.issued + timedelta(seconds=1))
        pin = self.pin
        self.batch = {
            "plan_id": str(pin.plan_id), "proposal_id": str(pin.proposal_id),
            "order_id": str(pin.sales_order_id), "line_id": str(pin.sales_line_id),
            "batch_id": str(pin.batch_id), "terms_revision": pin.terms_revision,
            "policy_id": str(pin.policy_id), "policy_revision": pin.policy_revision,
            "state": "issued", "currency": "EUR", "issued_at": self.issued.isoformat(),
            "purchase_orders": [{
                "purchase_order_id": str(pin.purchase_order_id),
                "lines": [{
                    "purchase_line_id": str(pin.purchase_line_id), "sku": pin.sku,
                    "revision": pin.item_revision, "unit": "EA", "pieces": "12",
                    "unit_price": "30.10", "line_total": "361.20",
                }],
            }],
        }

    def assemble(self):
        return _assemble_batch(json.dumps(self.batch).encode(), self.pin, Currency.EUR, self.cutoff)

    def assert_unknown(self, result, status):
        self.assertEqual(result.issued_line_status, status)
        self.assertIsNone(result.issued_line)
        self.assertIn("estimate_at_completion", result.unresolved)

    def test_replay_preserves_only_exact_issued_evidence(self):
        first = self.assemble()
        self.assertEqual(first.issued_line_status, IssuedLineStatus.AVAILABLE)
        self.assertEqual(first.issued_line.gross_cents, 36120)
        self.assertIn("open_commitments", first.unresolved)
        self.assertIn("approved_baseline", first.unresolved)
        self.assertEqual(self.assemble(), first)

    def test_duplicate_line_or_json_field_is_ambiguous(self):
        lines = self.batch["purchase_orders"][0]["lines"]
        lines.append(deepcopy(lines[0]))
        self.assert_unknown(self.assemble(), IssuedLineStatus.INVALID_EVIDENCE)
        result = _assemble_batch(b'{"currency":"USD","currency":"EUR"}',
                                 self.pin, Currency.EUR, self.cutoff)
        self.assert_unknown(result, IssuedLineStatus.INVALID_EVIDENCE)

    def test_missing_exact_line_does_not_fall_back_to_matching_sku(self):
        self.batch["purchase_orders"][0]["lines"][0]["purchase_line_id"] = str(UUID(int=20))
        self.assert_unknown(self.assemble(), IssuedLineStatus.MISSING)

    def test_item_revision_is_exact_and_money_must_match_issued_terms(self):
        line = self.batch["purchase_orders"][0]["lines"][0]
        line["revision"] = "B"
        self.assert_unknown(self.assemble(), IssuedLineStatus.STALE_PIN)
        line["revision"] = self.pin.item_revision
        for invalid in ("361.200", "361.19", 361.20, "-361.20"):
            with self.subTest(amount=invalid):
                line["line_total"] = invalid
                self.assert_unknown(self.assemble(), IssuedLineStatus.INVALID_EVIDENCE)

    def test_outage_and_timeout_have_no_evidence_or_retry(self):
        for failure in (OSError(), subprocess.TimeoutExpired("curl", 9)):
            with self.subTest(failure=type(failure)), patch(
                "owner_assembly._read_batch", side_effect=failure,
            ) as read:
                result = assemble_issued_line(8094, self.pin, "fixture", Currency.EUR, self.issued)
                self.assert_unknown(result, IssuedLineStatus.UNAVAILABLE)
                read.assert_called_once_with(8094, self.pin, "fixture")

    def test_invalid_cutoff_and_scope_selector_never_make_a_request(self):
        with patch("owner_assembly._read_batch") as read:
            with self.assertRaises(ValueError):
                replace(self.pin, tenant_id=UUID(int=0))
            for as_of in (self.issued.replace(tzinfo=None), datetime.max.replace(tzinfo=timezone.utc)):
                with self.assertRaises(ValueError):
                    assemble_issued_line(8094, self.pin, "fixture", Currency.EUR, as_of)
            read.assert_not_called()

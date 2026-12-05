from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from jsonschema import Draft202012Validator, ValidationError

from check_draft import InvalidDraft, PROPOSALS, SCHEMA, load_json, propose_blueprint, validate_draft


EXAMPLES = PROPOSALS / "examples/solution-discovery"


class DiscoveryDraftTests(unittest.TestCase):
    def setUp(self):
        self.buyer = load_json(EXAMPLES / "purchaser-v1.json")
        self.service = load_json(EXAMPLES / "service-only-v1.json")

    def test_schema_is_valid(self):
        Draft202012Validator.check_schema(SCHEMA)

    def test_purchaser_retains_threshold_conflict_and_missing_tax_basis(self):
        result = validate_draft(self.buyer)
        answers = {answer["question"]: answer for answer in self.buyer["answers"]}
        self.assertEqual(answers["purchase-threshold"]["value"], "5000.00")
        self.assertEqual(answers["threshold-currency"]["status"], "contradictory")
        self.assertEqual(answers["threshold-tax-basis"]["status"], "unresolved")
        self.assertNotIn("value", answers["threshold-currency"])
        self.assertNotIn("value", answers["threshold-tax-basis"])
        self.assertEqual(result["reviewState"], "needs-clarification")
        self.assertEqual(result["blueprint"], [
            {"need": "article-lookup", "answerRef": "article-lookup",
             "outcome": "mapped", "capabilityId": "master-data.article"},
            {"need": "purchase-approval", "answerRef": "purchase-threshold", "outcome": "gap"},
        ])

    def test_service_only_excludes_physical_capabilities_and_shows_service_sales_gap(self):
        result = validate_draft(self.service)
        self.assertEqual(result["reviewState"], "ready-for-review")
        self.assertEqual({row["need"]: row["outcome"] for row in result["blueprint"]}, {
            "manufacturing": "excluded", "procurement": "excluded",
            "service-sales": "gap", "warehouse": "excluded",
        })

    def test_validation_is_read_only_and_projection_is_independent_of_row_order(self):
        original = deepcopy(self.buyer)
        first = validate_draft(self.buyer)
        self.assertEqual(self.buyer, original)
        for field in ("evidence", "answers", "blueprint"):
            self.buyer[field].reverse()
        self.assertEqual(validate_draft(self.buyer), first)

    def test_unknown_capability_is_a_gap(self):
        self.assertEqual(propose_blueprint({"article-lookup": "needed"}, set()), [
            {"need": "article-lookup", "answerRef": "article-lookup", "outcome": "gap"},
        ])

    def test_unsupported_and_malformed_versions_fail(self):
        for version in ("2.0-draft", "1.0", "1.0-draft\n", 1, None, {"major": 1}):
            with self.subTest(version=version), self.assertRaises(ValidationError):
                validate_draft({**self.buyer, "schemaVersion": version})
        del self.buyer["schemaVersion"]
        with self.assertRaises(ValidationError):
            validate_draft(self.buyer)

    def test_duplicate_json_members_fail_before_validation(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / "duplicate.json"
            path.write_text('{"schemaVersion": "2.0-draft", "schemaVersion": "1.0-draft"}', encoding="utf-8")
            with self.assertRaisesRegex(InvalidDraft, "duplicate JSON object member"):
                load_json(path)

    def test_unsupported_evidence_reference_shapes_fail(self):
        for reference in ("https://example.invalid/evidence", "../e-amount", "e-article\n", 42):
            with self.subTest(reference=reference), self.assertRaises(ValidationError):
                self.buyer["answers"][0]["evidenceRefs"] = [reference]
                validate_draft(self.buyer)

    def test_dangling_and_wrong_question_references_fail(self):
        for reference in ("e-not-recorded", "e-amount"):
            with self.subTest(reference=reference), self.assertRaisesRegex(InvalidDraft, "all and only"):
                self.buyer["answers"][0]["evidenceRefs"] = [reference]
                validate_draft(self.buyer)

    def test_duplicate_evidence_ids_fail(self):
        self.buyer["evidence"][1]["id"] = self.buyer["evidence"][0]["id"]
        with self.assertRaisesRegex(InvalidDraft, "duplicate evidence ID"):
            validate_draft(self.buyer)

    def test_contradiction_cannot_be_confirmed_or_hidden_by_omitting_evidence(self):
        answer = self.buyer["answers"][2]
        answer.update(status="confirmed", value="EUR")
        with self.assertRaisesRegex(InvalidDraft, "must remain contradictory"):
            validate_draft(self.buyer)
        answer["evidenceRefs"].pop()
        with self.assertRaisesRegex(InvalidDraft, "all and only"):
            validate_draft(self.buyer)

    def test_confirmation_must_match_evidence(self):
        self.buyer["answers"][1]["value"] = "4999.99"
        with self.assertRaisesRegex(InvalidDraft, "does not match the evidence"):
            validate_draft(self.buyer)

    def test_agreeing_observations_do_not_auto_confirm_an_answer(self):
        answer = self.buyer["answers"][2]
        self.buyer["evidence"][3]["value"] = "EUR"
        with self.assertRaisesRegex(InvalidDraft, "must remain contradictory"):
            validate_draft(self.buyer)
        answer["status"] = "unresolved"
        self.assertEqual(validate_draft(self.buyer)["reviewState"], "needs-clarification")

    def test_blueprint_cannot_omit_a_gap_or_claim_a_mapping_for_it(self):
        gap = self.buyer["blueprint"].pop()
        with self.assertRaisesRegex(InvalidDraft, "blueprint must match"):
            validate_draft(self.buyer)
        self.buyer["blueprint"].append({**gap, "outcome": "mapped", "capabilityId": "master-data.article"})
        with self.assertRaisesRegex(InvalidDraft, "blueprint must match"):
            validate_draft(self.buyer)

    def test_service_only_cannot_substitute_a_warehouse_mapping(self):
        self.service["blueprint"][-1].update(outcome="mapped", capabilityId="master-data.article")
        with self.assertRaisesRegex(InvalidDraft, "blueprint must match"):
            validate_draft(self.service)

    def test_open_questions_block_review_readiness(self):
        self.buyer["reviewState"] = "ready-for-review"
        with self.assertRaisesRegex(InvalidDraft, "review state"):
            validate_draft(self.buyer)

    def test_confirmed_service_scope_requires_evidence(self):
        self.service["answers"][0]["evidenceRefs"] = []
        with self.assertRaises(ValidationError):
            validate_draft(self.service)

    def test_threshold_requires_a_positive_exact_decimal_string(self):
        for value in (5000, "0.00", "5000", "5000.001", "-5000.00"):
            with self.subTest(value=value), self.assertRaises(ValidationError):
                self.buyer["evidence"][1]["value"] = value
                validate_draft(self.buyer)

    def test_draft_cannot_encode_execution_or_activation(self):
        for field, value in (
            ("reviewState", "approved"), ("reviewState", "active"), ("activate", True),
            ("configuration", {"enabled": True}), ("commands", [{"operationId": "registerArticle"}]),
            ("kind", "production"),
        ):
            with self.subTest(field=field, value=value), self.assertRaises(ValidationError):
                validate_draft({**self.buyer, field: value})
        self.buyer["blueprint"][0]["operationId"] = "registerArticle"
        with self.assertRaises(ValidationError):
            validate_draft(self.buyer)
        del self.buyer["blueprint"][0]["operationId"]
        self.buyer["evidence"][0]["value"] = {"script": "synthetic-placeholder"}
        with self.assertRaises(ValidationError):
            validate_draft(self.buyer)

import unittest
from dataclasses import replace
from datetime import UTC, datetime

from forecast import (
    Actual,
    Commitment,
    Currency,
    Cutoff,
    ForecastError,
    Scope,
    SourceRevision,
    SyntheticJobFacts,
    SyntheticSnapshot,
    forecast,
)


APPROVAL = datetime(2026, 11, 1, tzinfo=UTC)
FIRST = datetime(2026, 11, 15, tzinfo=UTC)
SECOND = datetime(2026, 11, 20, tzinfo=UTC)
LATER = datetime(2026, 11, 21, tzinfo=UTC)
BUILD = Scope("synthetic-novamotion", "factory", "build-01")
SERVICE = Scope("synthetic-consultancy", "delivery", "project-01")


def snapshot(source, through, value, *, scope=BUILD):
    return SyntheticSnapshot(
        SourceRevision(f"synthetic:{source}", 1), scope, Currency.EUR, through, through, value
    )


def revise(previous, through, value, *, recorded_at=None):
    return replace(
        previous,
        ref=replace(previous.ref, revision=previous.ref.revision + 1),
        through=through,
        recorded_at=recorded_at or through,
        value=value,
    )


class JobCompletionForecastTest(unittest.TestCase):
    def setUp(self):
        baseline = snapshot("job/approved-baseline", APPROVAL, 10_000_000)
        plan = snapshot("job/comparable-plan", FIRST, 4_500_000)
        actuals = snapshot("recognized/costs", FIRST, (Actual("prior-work", 5_000_000),))
        commitments = snapshot("purchasing/commitments", FIRST, (Commitment("po-line", 3_500_000),))
        other = snapshot("job/remaining-estimate", FIRST, 2_500_000)
        self.initial = SyntheticJobFacts((baseline,), (plan,), (actuals,), (commitments,), (other,))
        self.progress = replace(
            self.initial,
            comparable_plan=(plan, revise(plan, SECOND, 5_500_000)),
            actuals=(
                actuals,
                revise(actuals, SECOND, (*actuals.value, Actual("received-work", 1_000_000, "po-line"))),
            ),
            commitments=(commitments, revise(commitments, SECOND, commitments.value)),
            other_estimate=(other, revise(other, SECOND, other.value)),
        )

    def test_build_variances_are_against_baseline_and_comparable_plan_respectively(self):
        result = forecast(BUILD, Cutoff(FIRST, FIRST), self.initial)
        self.assertEqual(result.currency, Currency.EUR)
        self.assertEqual(result.evidence, self.initial)
        self.assertEqual(result.baseline_cents, 10_000_000)
        self.assertEqual(result.comparable_plan_cents, 4_500_000)
        self.assertEqual(result.actual_cents, 5_000_000)
        self.assertEqual(result.open_committed_cents, 3_500_000)
        self.assertEqual(result.other_estimate_cents, 2_500_000)
        self.assertEqual(result.remaining_cents, 6_000_000)
        self.assertEqual(result.eac_cents, 11_000_000)
        self.assertEqual(result.completion_variance_cents, 1_000_000)
        self.assertEqual(result.actual_variance_cents, 500_000)

    def test_recognizing_committed_work_keeps_completion_estimate_constant(self):
        initial = forecast(BUILD, Cutoff(FIRST, FIRST), self.initial)
        progressed = forecast(BUILD, Cutoff(SECOND, SECOND), self.progress)
        self.assertEqual(progressed.actual_cents - initial.actual_cents, 1_000_000)
        self.assertEqual(initial.open_committed_cents - progressed.open_committed_cents, 1_000_000)
        self.assertEqual(progressed.eac_cents, initial.eac_cents)
        self.assertEqual(progressed.evidence.baseline, initial.evidence.baseline)
        self.assertEqual(progressed.evidence.actuals[0], initial.evidence.actuals[0])

    def test_alternate_other_estimate_keeps_baseline_actuals_and_commitments(self):
        base = forecast(BUILD, Cutoff(SECOND, LATER), self.progress)
        other = self.progress.other_estimate
        alternative = replace(
            self.progress,
            other_estimate=(*other, revise(other[-1], SECOND, 1_700_000, recorded_at=LATER)),
        )
        result = forecast(BUILD, Cutoff(SECOND, LATER), alternative)
        self.assertEqual(result.eac_cents, 10_200_000)
        self.assertEqual(result.completion_variance_cents, 200_000)
        self.assertEqual(result.evidence.baseline, base.evidence.baseline)
        self.assertEqual(result.evidence.actuals, base.evidence.actuals)
        self.assertEqual(result.evidence.commitments, base.evidence.commitments)
        self.assertEqual(result.evidence.other_estimate[:-1], base.evidence.other_estimate)
        self.assertEqual(result.evidence.other_estimate[-1].ref.revision, 3)

    def test_late_actual_correction_preserves_reproducible_earlier_views(self):
        actuals = self.progress.actuals
        prior_work, received_work = actuals[-1].value
        corrected = revise(
            actuals[-1], SECOND, (replace(prior_work, cents=4_999_999), received_work),
            recorded_at=LATER,
        )
        # Deliberately pass the history out of order.
        facts = replace(self.progress, actuals=(corrected, *reversed(actuals)))
        self.assertEqual(
            forecast(BUILD, Cutoff(FIRST, LATER), facts).evidence,
            self.initial,
        )
        old_cutoff = Cutoff(SECOND, SECOND)
        self.assertEqual(
            forecast(BUILD, old_cutoff, facts),
            forecast(BUILD, old_cutoff, self.progress),
        )
        result = forecast(BUILD, Cutoff(SECOND, LATER), facts)
        self.assertEqual(result.eac_cents, 10_999_999)
        self.assertEqual(result.evidence.actuals, (*actuals, corrected))

    def test_service_project_with_no_inventory_uses_explicit_empty_commitments(self):
        facts = SyntheticJobFacts(
            (snapshot("project/approved-baseline", APPROVAL, 1_000_000, scope=SERVICE),),
            (snapshot("project/comparable-plan", FIRST, 300_000, scope=SERVICE),),
            (snapshot("time-and-expenses/actuals", FIRST, (Actual("effort", 325_001),), scope=SERVICE),),
            (snapshot("project/external-commitments", FIRST, (), scope=SERVICE),),
            (snapshot("project/remaining-effort", FIRST, 700_002, scope=SERVICE),),
        )
        result = forecast(SERVICE, Cutoff(FIRST, FIRST), facts)
        self.assertEqual(result.open_committed_cents, 0)
        self.assertEqual(result.remaining_cents, 700_002)
        self.assertEqual(result.eac_cents, 1_025_003)
        self.assertEqual(result.actual_variance_cents, 25_001)

    def test_missing_stale_or_gapped_evidence_cannot_produce_a_total(self):
        for field in ("baseline", "comparable_plan", "actuals", "commitments", "other_estimate"):
            with self.subTest(field=field):
                with self.assertRaisesRegex(ForecastError, "missing evidence"):
                    forecast(BUILD, Cutoff(FIRST, FIRST), replace(self.initial, **{field: ()}))
        with self.assertRaisesRegex(ForecastError, "missing evidence at as-of cutoff"):
            forecast(BUILD, Cutoff(SECOND, SECOND), self.initial)
        with self.assertRaisesRegex(ForecastError, "missing revision history"):
            gap = replace(self.progress, actuals=self.progress.actuals[1:])
            forecast(BUILD, Cutoff(SECOND, SECOND), gap)

    def test_exact_cents_reject_fractional_or_negative_amounts(self):
        other = self.initial.other_estimate[0]
        for value in (0.25, -1):
            with self.subTest(value=value), self.assertRaisesRegex(ForecastError, "integer cents"):
                invalid = replace(self.initial, other_estimate=(replace(other, value=value),))
                forecast(BUILD, Cutoff(FIRST, FIRST), invalid)

    def test_incompatible_currency_and_each_scope_mismatch_are_rejected(self):
        other = self.initial.other_estimate[0]
        with self.assertRaisesRegex(ForecastError, "incompatible currency"):
            forecast(BUILD, Cutoff(FIRST, FIRST), replace(
                self.initial, other_estimate=(replace(other, currency=Currency.USD),),
            ))
        for field in ("tenant", "organization", "job"):
            wrong_scope = replace(BUILD, **{field: "different"})
            with self.subTest(field=field), self.assertRaisesRegex(ForecastError, "mismatched scope"):
                forecast(BUILD, Cutoff(FIRST, FIRST), replace(
                    self.initial, other_estimate=(replace(other, scope=wrong_scope),),
                ))

    def test_duplicate_and_conflicting_revisions_are_rejected(self):
        other = self.initial.other_estimate[0]
        for issue, second in (
            ("duplicate", other),
            ("conflicting", replace(other, value=other.value + 1)),
        ):
            with self.subTest(issue=issue):
                with self.assertRaisesRegex(ForecastError, f"{issue} source revision"):
                    ambiguous = replace(self.initial, other_estimate=(other, second))
                    forecast(BUILD, Cutoff(FIRST, FIRST), ambiguous)

    def test_approval_and_recognized_cost_links_must_be_consistent(self):
        baseline = self.initial.baseline[0]
        with self.assertRaisesRegex(ForecastError, "approved revision is immutable"):
            forecast(BUILD, Cutoff(FIRST, FIRST), replace(
                self.initial, baseline=(baseline, revise(baseline, FIRST, 9_000_000)),
            ))
        actuals = self.initial.actuals[0]
        for error, line in (
            ("missing commitment", Actual("new-line", 100, "unknown")),
            ("exceed gross commitment", Actual("new-line", 3_500_001, "po-line")),
            ("duplicate actual line", actuals.value[0]),
        ):
            with self.subTest(error=error), self.assertRaisesRegex(ForecastError, error):
                forecast(BUILD, Cutoff(FIRST, FIRST), replace(
                    self.initial, actuals=(replace(actuals, value=(*actuals.value, line)),),
                ))


if __name__ == "__main__":
    unittest.main()

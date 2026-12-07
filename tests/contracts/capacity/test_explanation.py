import unittest
from dataclasses import replace
from datetime import UTC, datetime, timedelta

from explanation import (
    Assessment, Assignment, Calendar, CommittedLoad, Demand, Finding, Interval, Qualification,
    Requirement, Resource, Revision, Role, Scope, Slot, State, SyntheticSnapshot, explain,
)


def at(hour: int, minute: int = 0) -> datetime:
    return datetime(2030, 1, 15, hour, minute, tzinfo=UTC)


SHIFT = Interval(at(8), at(16))
AS_OF = at(9)
SCOPE = Scope("synthetic-tenant", "synthetic-organization")
BENCH_A = Resource(Role.BENCH, "bench-A")
BENCH_B = Resource(Role.BENCH, "bench-B")
TECH = Resource(Role.PERSON, "technician-T1")
SKILL = "acceptance-test"
COMMITTED = Assignment(Interval(at(10), at(12)), "build-X")
REQUESTED = Slot(Interval(at(11), at(13)), TECH.name, BENCH_A.name)
ALTERNATIVE = Slot(Interval(at(13), at(15)), TECH.name, BENCH_B.name)
BUILD = Demand(SCOPE, Revision("operation-Y", 2), "build-Y", SKILL, REQUESTED)


def snapshot(resource: Resource, value: Calendar | CommittedLoad | Qualification) -> SyntheticSnapshot:
    source = Revision(f"{resource.name}/{value.kind}", 3)
    return SyntheticSnapshot(SCOPE, resource, source, at(8, 30), SHIFT, value)


CALENDAR_A = snapshot(BENCH_A, Calendar((SHIFT,)))
CALENDAR_B = snapshot(BENCH_B, Calendar((SHIFT,), (Interval(at(10), at(13)),)))
CALENDAR_TECH = snapshot(TECH, Calendar((SHIFT,)))
LOAD_A = snapshot(BENCH_A, CommittedLoad((COMMITTED,)))
LOAD_B = snapshot(BENCH_B, CommittedLoad(()))
LOAD_TECH = snapshot(TECH, CommittedLoad((COMMITTED,)))
QUALIFICATION = snapshot(TECH, Qualification(SKILL, Interval(at(8), at(15))))
FACTS = (CALENDAR_A, CALENDAR_B, CALENDAR_TECH, LOAD_A, LOAD_B, LOAD_TECH, QUALIFICATION)


def substituted(original: SyntheticSnapshot, replacement: SyntheticSnapshot) -> tuple[SyntheticSnapshot, ...]:
    return tuple(replacement if fact == original else fact for fact in FACTS)


def finding(result: Assessment, resource: Resource, requirement: Requirement) -> Finding:
    return next(row for row in result.findings if (row.resource, row.requirement) == (resource, requirement))


class CapacityExplanationTests(unittest.TestCase):
    def test_two_requirements_are_blocked_by_the_same_build_and_alternative_is_verified(self):
        answer = explain(SCOPE, BUILD, AS_OF, FACTS, ALTERNATIVE)
        self.assertEqual(answer.requested.state, State.BLOCKED)
        blockers = [row for row in answer.requested.findings if row.state == State.BLOCKED]
        self.assertEqual({row.resource for row in blockers}, {BENCH_A, TECH})
        for blocker in blockers:
            with self.subTest(resource=blocker.resource):
                self.assertEqual(blocker.requirement, Requirement.EXCLUSIVE_CAPACITY)
                self.assertEqual(blocker.reason, "committed assignment")
                self.assertEqual(blocker.assignments, (COMMITTED,))
                expected_load = LOAD_A if blocker.resource == BENCH_A else LOAD_TECH
                self.assertEqual(blocker.source, expected_load.source)
        self.assertEqual(answer.demand.source, BUILD.source)
        self.assertIsNotNone(answer.suggested)
        self.assertEqual(answer.suggested.slot, ALTERNATIVE)
        self.assertEqual(answer.suggested.state, State.VERIFIED)
        self.assertEqual(len(answer.suggested.findings), 5)

    def test_other_bench_has_downtime_and_cannot_be_substituted_at_requested_time(self):
        during_downtime = replace(REQUESTED, bench=BENCH_B.name)
        answer = explain(SCOPE, BUILD, AS_OF, FACTS, during_downtime)
        self.assertIsNone(answer.suggested)
        assessment = explain(SCOPE, replace(BUILD, requested=during_downtime), AS_OF, FACTS).requested
        bench = finding(assessment, BENCH_B, Requirement.CALENDAR)
        self.assertEqual((bench.state, bench.reason), (State.BLOCKED, "downtime"))
        self.assertEqual(bench.source, CALENDAR_B.source)

    def test_adjacent_assignment_exact_end_of_qualification_and_adjacent_shifts(self):
        adjacent = replace(BUILD, requested=replace(REQUESTED, interval=Interval(at(12), at(15))))
        split_shift = replace(CALENDAR_A, value=Calendar((Interval(at(13), at(16)), Interval(at(8), at(13)))))
        answer = explain(SCOPE, adjacent, AS_OF, substituted(CALENDAR_A, split_shift))
        self.assertEqual(answer.requested.state, State.VERIFIED)

    def test_alternative_needs_the_same_full_duration_and_resource_roles(self):
        for invalid in (
            replace(ALTERNATIVE, bench=None),
            replace(ALTERNATIVE, interval=Interval(at(13), at(14))),
        ):
            with self.subTest(candidate=invalid):
                with self.assertRaisesRegex(ValueError, "preserve the requirements and duration"):
                    explain(SCOPE, BUILD, AS_OF, FACTS, invalid)

    def test_alternative_rejected_if_either_resource_lacks_a_continuous_free_calendar(self):
        for calendar in (CALENDAR_B, CALENDAR_TECH):
            with self.subTest(resource=calendar.resource):
                windows = (Interval(at(13), at(14)), Interval(at(14, 1), at(16)))
                interrupted = replace(calendar, value=Calendar(windows))
                answer = explain(SCOPE, BUILD, AS_OF, substituted(calendar, interrupted), ALTERNATIVE)
                self.assertIsNone(answer.suggested)
                candidate = replace(BUILD, requested=ALTERNATIVE)
                result = explain(SCOPE, candidate, AS_OF, substituted(calendar, interrupted)).requested
                row = finding(result, calendar.resource, Requirement.CALENDAR)
                self.assertEqual((row.state, row.reason), (State.BLOCKED, "outside working calendar"))

    def test_missing_stale_future_or_truncated_evidence_is_unknown_and_never_suggested(self):
        candidate = replace(BUILD, requested=ALTERNATIVE)
        for original, replacement, reason in (
            (CALENDAR_B, None, "missing evidence"),
            (LOAD_B, replace(LOAD_B, coverage=Interval(at(8), at(14, 59))), "incomplete interval coverage"),
            (CALENDAR_TECH, replace(CALENDAR_TECH, observed_at=at(9, 1)), "stale or future evidence"),
            (QUALIFICATION, replace(QUALIFICATION, observed_at=at(7, 59)), "stale or future evidence"),
            (
                QUALIFICATION, replace(QUALIFICATION, value=Qualification("different-skill", SHIFT)),
                "missing evidence",
            ),
        ):
            with self.subTest(source=original.source, reason=reason):
                facts = tuple(fact for fact in FACTS if fact != original)
                if replacement is not None:
                    facts += (replacement,)
                answer = explain(SCOPE, candidate, AS_OF, facts)
                row = finding(answer.requested, original.resource, original.value.kind)
                self.assertEqual(answer.requested.state, State.UNKNOWN)
                self.assertEqual((row.state, row.reason), (State.UNKNOWN, reason))
                self.assertIsNone(explain(SCOPE, BUILD, AS_OF, facts, ALTERNATIVE).suggested)

    def test_expired_or_partially_valid_qualification_blocks(self):
        for end, reason in (
            (at(13), "qualification expired"),
            (at(14, 59), "qualification not valid throughout"),
        ):
            with self.subTest(expiration=end):
                expired = replace(QUALIFICATION, value=Qualification(SKILL, Interval(at(8), end)))
                facts = substituted(QUALIFICATION, expired)
                result = explain(SCOPE, replace(BUILD, requested=ALTERNATIVE), AS_OF, facts).requested
                row = finding(result, TECH, Requirement.QUALIFICATION)
                self.assertEqual((row.state, row.reason), (State.BLOCKED, reason))
                self.assertIsNone(explain(SCOPE, BUILD, AS_OF, facts, ALTERNATIVE).suggested)

    def test_partial_conflict_on_either_resource_prevents_alternative(self):
        for load, prior in ((LOAD_B, ()), (LOAD_TECH, (COMMITTED,))):
            with self.subTest(resource=load.resource):
                late_job = Assignment(Interval(at(14, 59), at(16)), "build-Z")
                busy = replace(load, value=CommittedLoad(prior + (late_job,)))
                facts = substituted(load, busy)
                self.assertIsNone(explain(SCOPE, BUILD, AS_OF, facts, ALTERNATIVE).suggested)
                result = explain(SCOPE, replace(BUILD, requested=ALTERNATIVE), AS_OF, facts).requested
                row = finding(result, load.resource, Requirement.EXCLUSIVE_CAPACITY)
                self.assertEqual((row.state, row.assignments), (State.BLOCKED, (late_job,)))

    def test_exact_snapshot_and_assignment_replay_is_idempotent(self):
        expected = explain(SCOPE, BUILD, AS_OF, FACTS, ALTERNATIVE)
        repeated_load = replace(LOAD_A, value=CommittedLoad((COMMITTED, COMMITTED)))
        repeated_facts = substituted(LOAD_A, repeated_load) + (repeated_load, QUALIFICATION)
        self.assertEqual(explain(SCOPE, BUILD, AS_OF, repeated_facts[::-1], ALTERNATIVE), expected)

    def test_conflicting_snapshots_do_not_choose_a_winner_or_leak_load(self):
        for contradiction in (
            replace(LOAD_B, value=CommittedLoad((Assignment(ALTERNATIVE.interval, "build-Z"),))),
            replace(LOAD_B, source=replace(LOAD_B.source, number=4)),
        ):
            with self.subTest(source=contradiction.source):
                facts = FACTS + (contradiction,)
                assessment = explain(SCOPE, replace(BUILD, requested=ALTERNATIVE), AS_OF, facts).requested
                load = finding(assessment, BENCH_B, Requirement.EXCLUSIVE_CAPACITY)
                self.assertEqual((load.state, load.reason), (State.UNKNOWN, "conflicting snapshots"))
                self.assertEqual(load.assignments, ())
                self.assertIsNone(explain(SCOPE, BUILD, AS_OF, facts, ALTERNATIVE).suggested)

    def test_conflicting_assignment_rows_leave_exclusive_capacity_unknown(self):
        for other in (Assignment(Interval(at(12), at(13)), COMMITTED.job), replace(COMMITTED, job="build-Z")):
            with self.subTest(other=other):
                conflict = replace(LOAD_A, value=CommittedLoad((COMMITTED, other)))
                result = explain(SCOPE, BUILD, AS_OF, substituted(LOAD_A, conflict), ALTERNATIVE).requested
                row = finding(result, BENCH_A, Requirement.EXCLUSIVE_CAPACITY)
                self.assertEqual((row.state, row.reason), (State.UNKNOWN, "conflicting assignments"))
                self.assertEqual(row.assignments, ())
                # The technician's independent blocker still holds.
                self.assertEqual(result.state, State.BLOCKED)

    def test_foreign_request_or_mixed_scope_is_denied_without_assignment_details(self):
        for foreign in (replace(SCOPE, tenant="other-tenant"), replace(SCOPE, organization="other-org")):
            private_load = CommittedLoad((replace(COMMITTED, job="private-job"),))
            private = replace(LOAD_B, scope=foreign, value=private_load)
            for scope, demand, facts in (
                (None, BUILD, FACTS),
                (SCOPE, replace(BUILD, scope=foreign), FACTS),
                (SCOPE, BUILD, FACTS + (private,)),  # Check even unused foreign evidence.
            ):
                with self.subTest(scope=scope, foreign=foreign):
                    with self.assertRaises(PermissionError) as denied:
                        explain(scope, demand, AS_OF, facts)
                    self.assertEqual(denied.exception.args, ("capacity evidence denied",))

    def test_service_project_only_needs_qualified_person_time(self):
        skill = "consulting"
        request = Slot(Interval(at(10), at(12)), TECH.name)
        candidate = Slot(Interval(at(12), at(14)), TECH.name)
        project = Demand(SCOPE, Revision("service-visit", 1), "project-Y", skill, request)
        facts = (
            CALENDAR_TECH,
            replace(LOAD_TECH, value=CommittedLoad((replace(COMMITTED, job="project-X"),))),
            snapshot(TECH, Qualification(skill, SHIFT)),
        )
        answer = explain(SCOPE, project, AS_OF, facts, candidate)
        self.assertEqual(answer.requested.state, State.BLOCKED)
        self.assertEqual(answer.suggested.slot, candidate)
        self.assertEqual(answer.suggested.state, State.VERIFIED)
        self.assertEqual({row.resource for row in answer.suggested.findings}, {TECH})


if __name__ == "__main__":
    unittest.main()

"""V1 synthetic capacity proof. All inputs are in-memory fixture facts."""

from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from enum import StrEnum
from typing import ClassVar


@dataclass(frozen=True)
class Scope:
    tenant: str
    organization: str


@dataclass(frozen=True)
class Revision:
    source: str
    number: int

    def __post_init__(self):
        if not self.source or self.number < 1:
            raise ValueError("Expected a source and positive revision")


def require_utc(instant: datetime) -> None:
    if instant.tzinfo != UTC:
        raise ValueError("Expected a UTC instant")


@dataclass(frozen=True, order=True)
class Interval:
    start: datetime
    end: datetime

    def __post_init__(self):
        require_utc(self.start)
        require_utc(self.end)
        if self.start >= self.end:
            raise ValueError("Expected a nonempty half-open interval")

    def overlaps(self, other: "Interval") -> bool:
        return self.start < other.end and other.start < self.end

    def covers(self, other: "Interval") -> bool:
        return self.start <= other.start and other.end <= self.end

    @property
    def duration(self) -> timedelta:
        return self.end - self.start


class Role(StrEnum):
    BENCH = "bench"
    PERSON = "person"


@dataclass(frozen=True)
class Resource:
    role: Role
    name: str


@dataclass(frozen=True)
class Slot:
    interval: Interval
    person: str
    bench: str | None = None


@dataclass(frozen=True)
class Demand:
    scope: Scope
    source: Revision
    job: str
    skill: str
    requested: Slot


class Requirement(StrEnum):
    CALENDAR = "calendar"
    EXCLUSIVE_CAPACITY = "exclusive capacity"
    QUALIFICATION = "qualification"


@dataclass(frozen=True)
class Calendar:
    kind: ClassVar[Requirement] = Requirement.CALENDAR
    open_windows: tuple[Interval, ...]
    downtime: tuple[Interval, ...] = ()


@dataclass(frozen=True, order=True)
class Assignment:
    interval: Interval
    job: str


@dataclass(frozen=True)
class CommittedLoad:
    kind: ClassVar[Requirement] = Requirement.EXCLUSIVE_CAPACITY
    assignments: tuple[Assignment, ...]


@dataclass(frozen=True)
class Qualification:
    kind: ClassVar[Requirement] = Requirement.QUALIFICATION
    skill: str
    validity: Interval | None


@dataclass(frozen=True)
class SyntheticSnapshot:
    scope: Scope
    resource: Resource
    source: Revision
    observed_at: datetime
    coverage: Interval
    value: Calendar | CommittedLoad | Qualification

    def __post_init__(self):
        require_utc(self.observed_at)


class State(StrEnum):
    VERIFIED = "verified"
    BLOCKED = "blocked"
    UNKNOWN = "unknown"


@dataclass(frozen=True)
class Finding:
    resource: Resource
    requirement: Requirement
    state: State
    reason: str
    source: Revision | None = None
    assignments: tuple[Assignment, ...] = ()


@dataclass(frozen=True)
class Assessment:
    slot: Slot
    findings: tuple[Finding, ...]

    @property
    def state(self) -> State:
        states = {finding.state for finding in self.findings}
        if State.BLOCKED in states:
            return State.BLOCKED
        if State.UNKNOWN in states:
            return State.UNKNOWN
        return State.VERIFIED


@dataclass(frozen=True)
class Explanation:
    demand: Demand
    as_of: datetime
    requested: Assessment
    suggested: Assessment | None


MAX_EVIDENCE_AGE = timedelta(hours=1)


def continuously_open(windows: tuple[Interval, ...], interval: Interval) -> bool:
    covered_until = interval.start
    for window in sorted(windows):
        if window.start > covered_until:
            break
        covered_until = max(covered_until, window.end)
        if covered_until >= interval.end:
            return True
    return False


def check(
    facts: tuple[SyntheticSnapshot, ...],
    resource: Resource,
    requirement: Requirement,
    interval: Interval,
    skill: str,
    as_of: datetime,
) -> Finding:
    snapshots = {
        fact
        for fact in facts
        if fact.resource == resource
        and fact.value.kind == requirement
        and (not isinstance(fact.value, Qualification) or fact.value.skill == skill)
    }
    if len(snapshots) != 1:
        reason = "missing evidence" if not snapshots else "conflicting snapshots"
        return Finding(resource, requirement, State.UNKNOWN, reason)
    (snapshot,) = snapshots
    source = snapshot.source
    if not timedelta(0) <= as_of - snapshot.observed_at <= MAX_EVIDENCE_AGE:
        return Finding(resource, requirement, State.UNKNOWN, "stale or future evidence", source)
    if not snapshot.coverage.covers(interval):
        return Finding(resource, requirement, State.UNKNOWN, "incomplete interval coverage", source)

    match snapshot.value:
        case Calendar(open_windows, downtime):
            if any(window.overlaps(interval) for window in downtime):
                return Finding(resource, requirement, State.BLOCKED, "downtime", source)
            if not continuously_open(open_windows, interval):
                return Finding(resource, requirement, State.BLOCKED, "outside working calendar", source)
        case CommittedLoad(assignments):
            # V1 represents one committed interval per competing job and resource.
            rows = sorted(set(assignments))
            if len({row.job for row in rows}) != len(rows) or any(
                left.interval.overlaps(right.interval) for left, right in zip(rows, rows[1:])
            ):
                return Finding(resource, requirement, State.UNKNOWN, "conflicting assignments", source)
            overlapping = tuple(row for row in rows if row.interval.overlaps(interval))
            if overlapping:
                return Finding(
                    resource, requirement, State.BLOCKED, "committed assignment", source, overlapping,
                )
        case Qualification(_, validity):
            if validity is not None and validity.end <= interval.start:
                return Finding(resource, requirement, State.BLOCKED, "qualification expired", source)
            if validity is None or not validity.covers(interval):
                return Finding(
                    resource, requirement, State.BLOCKED, "qualification not valid throughout", source,
                )
    return Finding(resource, requirement, State.VERIFIED, "verified for entire interval", source)


def assess(
    facts: tuple[SyntheticSnapshot, ...], slot: Slot, skill: str, as_of: datetime,
) -> Assessment:
    required = [(Resource(Role.PERSON, slot.person), tuple(Requirement))]
    if slot.bench is not None:
        required.append((
            Resource(Role.BENCH, slot.bench), (Requirement.CALENDAR, Requirement.EXCLUSIVE_CAPACITY),
        ))
    findings = tuple(
        check(facts, resource, requirement, slot.interval, skill, as_of)
        for resource, requirements in required
        for requirement in requirements
    )
    return Assessment(slot, findings)


def explain(
    authorized_scope: Scope | None,
    demand: Demand,
    as_of: datetime,
    facts: tuple[SyntheticSnapshot, ...],
    candidate: Slot | None = None,
) -> Explanation:
    # Scope is supplied by the test harness, independently of demand and evidence.
    if authorized_scope != demand.scope or any(fact.scope != authorized_scope for fact in facts):
        raise PermissionError("capacity evidence denied")
    require_utc(as_of)
    requested = assess(facts, demand.requested, demand.skill, as_of)
    suggested = None
    if candidate is not None and requested.state != State.VERIFIED:
        original = demand.requested
        if (
            (original.bench is None) != (candidate.bench is None)
            or original.interval.duration != candidate.interval.duration
        ):
            raise ValueError("Candidate must preserve the requirements and duration")
        alternative = assess(facts, candidate, demand.skill, as_of)
        if alternative.state == State.VERIFIED:
            suggested = alternative
    return Explanation(demand, as_of, requested, suggested)

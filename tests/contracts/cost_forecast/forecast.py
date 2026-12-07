"""Synthetic job completion forecast v1. In-memory values only."""

from dataclasses import dataclass
from datetime import datetime
from enum import StrEnum
from typing import Generic, TypeVar


class ForecastError(ValueError):
    """Evidence cannot support a complete forecast."""


class Currency(StrEnum):
    EUR = "EUR"
    USD = "USD"


@dataclass(frozen=True)
class Scope:
    tenant: str
    organization: str
    job: str


@dataclass(frozen=True)
class Cutoff:
    as_of: datetime
    known_at: datetime


@dataclass(frozen=True)
class SourceRevision:
    source: str
    revision: int


@dataclass(frozen=True)
class Actual:
    line: str
    cents: int
    commitment: str | None = None


@dataclass(frozen=True)
class Commitment:
    line: str
    gross_cents: int


T = TypeVar("T")


@dataclass(frozen=True)
class SyntheticSnapshot(Generic[T]):
    ref: SourceRevision
    scope: Scope
    currency: Currency
    through: datetime
    recorded_at: datetime
    value: T


@dataclass(frozen=True)
class SyntheticJobFacts:
    baseline: tuple[SyntheticSnapshot[int], ...]
    comparable_plan: tuple[SyntheticSnapshot[int], ...]
    actuals: tuple[SyntheticSnapshot[tuple[Actual, ...]], ...]
    commitments: tuple[SyntheticSnapshot[tuple[Commitment, ...]], ...]
    other_estimate: tuple[SyntheticSnapshot[int], ...]


@dataclass(frozen=True)
class Forecast:
    scope: Scope
    cutoff: Cutoff
    currency: Currency
    evidence: SyntheticJobFacts
    baseline_cents: int
    comparable_plan_cents: int
    actual_cents: int
    open_committed_cents: int
    other_estimate_cents: int

    @property
    def remaining_cents(self) -> int:
        return self.open_committed_cents + self.other_estimate_cents

    @property
    def eac_cents(self) -> int:
        return self.actual_cents + self.remaining_cents

    @property
    def completion_variance_cents(self) -> int:
        return self.eac_cents - self.baseline_cents

    @property
    def actual_variance_cents(self) -> int:
        return self.actual_cents - self.comparable_plan_cents


def _visible_history(
    history: tuple[SyntheticSnapshot[T], ...],
    scope: Scope,
    cutoff: Cutoff,
    slot: str,
) -> tuple[SyntheticSnapshot[T], ...]:
    # Keep what was known at the requested instant. A later correction can
    # cover an earlier business cutoff without rewriting that earlier view.
    by_ref: dict[SourceRevision, SyntheticSnapshot[T]] = {}
    for snapshot in history:
        if snapshot.scope != scope:
            raise ForecastError(f"{slot}: mismatched scope")
        if snapshot.recorded_at > cutoff.known_at:
            continue
        if snapshot.through > snapshot.recorded_at:
            raise ForecastError(f"{slot}: evidence recorded before its coverage cutoff")
        prefix, separator, record = snapshot.ref.source.partition(":")
        if prefix != "synthetic" or not separator or not record.strip():
            raise ForecastError(f"{slot}: missing synthetic source")
        if (previous := by_ref.get(snapshot.ref)) is not None:
            issue = "duplicate" if previous == snapshot else "conflicting"
            raise ForecastError(f"{slot}: {issue} source revision")
        by_ref[snapshot.ref] = snapshot

    if not by_ref:
        raise ForecastError(f"{slot}: missing evidence")
    ordered = tuple(sorted(by_ref.values(), key=lambda item: item.ref.revision))
    for revision, snapshot in enumerate(ordered, start=1):
        if snapshot.ref.source != ordered[0].ref.source:
            raise ForecastError(f"{slot}: conflicting sources")
        if snapshot.ref.revision != revision:
            raise ForecastError(f"{slot}: missing revision history")
    for previous, current in zip(ordered, ordered[1:]):
        if current.recorded_at <= previous.recorded_at or current.through < previous.through:
            raise ForecastError(f"{slot}: inconsistent revision chronology")

    covered = tuple(snapshot for snapshot in ordered if snapshot.through <= cutoff.as_of)
    if not covered or (slot != "baseline" and covered[-1].through != cutoff.as_of):
        raise ForecastError(f"{slot}: missing evidence at as-of cutoff")
    if slot == "baseline" and len(ordered) != 1:
        raise ForecastError("baseline: approved revision is immutable")
    return covered


def _cents(value: int) -> int:
    if type(value) is not int or value < 0:
        raise ForecastError("expected nonnegative integer cents")
    return value


def _costs(actuals: tuple[Actual, ...], commitments: tuple[Commitment, ...]) -> tuple[int, int]:
    open_commitments: dict[str, int] = {}
    for commitment in commitments:
        if not commitment.line or commitment.line in open_commitments:
            raise ForecastError("missing or duplicate commitment line")
        open_commitments[commitment.line] = _cents(commitment.gross_cents)

    actual_lines: set[str] = set()
    actual_total = 0
    for actual in actuals:
        if not actual.line or actual.line in actual_lines:
            raise ForecastError("missing or duplicate actual line")
        actual_lines.add(actual.line)
        amount = _cents(actual.cents)
        actual_total += amount
        if actual.commitment is None:
            continue
        if actual.commitment not in open_commitments:
            raise ForecastError("missing commitment for recognized actual")
        open_commitments[actual.commitment] -= amount
        if open_commitments[actual.commitment] < 0:
            raise ForecastError("recognized actuals exceed gross commitment")
    return actual_total, sum(open_commitments.values())


def forecast(scope: Scope, cutoff: Cutoff, facts: SyntheticJobFacts) -> Forecast:
    if cutoff.known_at < cutoff.as_of:
        raise ForecastError("knowledge cutoff precedes as-of cutoff")
    evidence = SyntheticJobFacts(
        baseline=_visible_history(facts.baseline, scope, cutoff, "baseline"),
        comparable_plan=_visible_history(facts.comparable_plan, scope, cutoff, "comparable plan"),
        actuals=_visible_history(facts.actuals, scope, cutoff, "actuals"),
        commitments=_visible_history(facts.commitments, scope, cutoff, "commitments"),
        other_estimate=_visible_history(facts.other_estimate, scope, cutoff, "other estimate"),
    )
    currency = evidence.baseline[0].currency
    if not isinstance(currency, Currency):
        raise ForecastError("unsupported currency")
    sources: set[str] = set()
    for history in (
        evidence.baseline, evidence.comparable_plan, evidence.actuals,
        evidence.commitments, evidence.other_estimate,
    ):
        source = history[0].ref.source
        if source in sources:
            raise ForecastError("source reused across evidence roles")
        sources.add(source)
        if any(snapshot.currency != currency for snapshot in history):
            raise ForecastError("incompatible currency")

    actual, open_committed = _costs(evidence.actuals[-1].value, evidence.commitments[-1].value)
    return Forecast(
        scope=scope,
        cutoff=cutoff,
        currency=currency,
        evidence=evidence,
        baseline_cents=_cents(evidence.baseline[0].value),
        comparable_plan_cents=_cents(evidence.comparable_plan[-1].value),
        actual_cents=actual,
        open_committed_cents=open_committed,
        other_estimate_cents=_cents(evidence.other_estimate[-1].value),
    )

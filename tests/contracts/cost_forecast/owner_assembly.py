"""Opt-in local proof: one Procurement-issued line, no job cost totals."""

from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from enum import StrEnum
import json
import re
import subprocess
from uuid import UUID

from forecast import Currency, Cutoff


_BODY_LIMIT = 128 * 1024
_UNRESOLVED = (
    "approved_baseline", "comparable_plan", "recognized_actuals",
    "open_commitments", "rates_and_quotes", "uncommitted_remaining_estimate",
    "remaining_cost", "estimate_at_completion", "completion_variance", "actual_variance",
)


class IssuedLineStatus(StrEnum):
    AVAILABLE = "available"
    DENIED = "denied"
    MISSING = "missing"
    STALE_PIN = "stale_pin"
    OUTSIDE_CUTOFF = "outside_cutoff"
    INCOMPATIBLE_CURRENCY = "incompatible_currency"
    UNAVAILABLE = "unavailable"
    INVALID_EVIDENCE = "invalid_evidence"


@dataclass(frozen=True)
class PurchasePin:
    tenant_id: UUID
    organization_id: UUID
    plan_id: UUID
    proposal_id: UUID
    sales_order_id: UUID
    sales_line_id: UUID
    batch_id: UUID
    purchase_order_id: UUID
    purchase_line_id: UUID
    terms_revision: int
    policy_id: UUID
    policy_revision: int
    sku: str
    item_revision: str | None

    def __post_init__(self):
        ids = (
            self.tenant_id, self.organization_id, self.plan_id, self.proposal_id,
            self.sales_order_id, self.sales_line_id, self.batch_id, self.purchase_order_id,
            self.purchase_line_id, self.policy_id,
        )
        if not all(isinstance(value, UUID) and value.int for value in ids):
            raise ValueError("expected exact non-nil ID pins")
        if not all(type(value) is int and 1 <= value <= 2147483647
                   for value in (self.terms_revision, self.policy_revision)):
            raise ValueError("expected positive Procurement revisions")
        if not re.fullmatch(r"[A-Z0-9-]{1,64}", self.sku) or (
            self.item_revision is not None
            and not re.fullmatch(r"[A-Za-z0-9._-]{1,32}", self.item_revision)
        ):
            raise ValueError("expected an exact item pin")


@dataclass(frozen=True)
class IssuedLineEvidence:
    pin: PurchasePin
    currency: Currency
    issued_at: datetime
    ordered_pieces: int  # Whole EA.
    gross_cents: int    # The owner's persisted line total, before any cost recognition.


@dataclass(frozen=True)
class Assembly:
    cutoff: Cutoff
    issued_line_status: IssuedLineStatus
    issued_line: IssuedLineEvidence | None = None
    unresolved: tuple[str, ...] = _UNRESOLVED


def _read_batch(port: int, pin: PurchasePin, bearer: str | None) -> tuple[bytes, bytes]:
    # Forward only to the fixture's loopback owner. No proxy, redirects, curl
    # config, fallback credentials, caching or retries. Keep bearer out of argv.
    headers = [
        "Accept: application/json",
        f"X-Erp4us-Tenant: {pin.tenant_id}",
        f"X-Erp4us-Organization: {pin.organization_id}",
    ]
    if bearer is not None:
        headers.append(f"Authorization: Bearer {bearer}")
    reply = subprocess.run(
        ["curl", "--disable", "--noproxy", "*", "--proto", "=http", "--silent",
         "--max-time", "8", "--max-filesize", str(_BODY_LIMIT), "--header", "@-",
         "--write-out", "\n%{http_code}",
         f"http://127.0.0.1:{port}/v1/procurement/proposals/by-plan/{pin.plan_id}/purchase-orders"],
        input="\n".join(headers).encode("ascii") + b"\n", stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL, check=True, timeout=9,
    )
    body, _, status = reply.stdout.rpartition(b"\n")
    return status, body


def _unique_json_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("ambiguous owner JSON")
    return fields


def _exact_child(rows, key, expected):
    if not isinstance(rows, list) or not 1 <= len(rows) <= 32:
        raise ValueError("invalid issued collection")
    matches = [row for row in rows if row[key] == str(expected)]
    if len(matches) > 1:
        raise ValueError("ambiguous issued ID")
    return matches[0] if matches else None


def _assemble_batch(body: bytes, pin: PurchasePin, currency: Currency, cutoff: Cutoff) -> Assembly:
    status = IssuedLineStatus
    if len(body) > _BODY_LIMIT:
        return Assembly(cutoff, status.INVALID_EVIDENCE)
    try:
        batch = json.loads(body.decode("utf-8"), object_pairs_hook=_unique_json_fields)
        if (batch["state"] != "issued"
                or any(type(batch[key]) is not int or not 1 <= batch[key] <= 2147483647
                       for key in ("terms_revision", "policy_revision"))):
            return Assembly(cutoff, status.INVALID_EVIDENCE)
        expected = {
            "plan_id": str(pin.plan_id), "proposal_id": str(pin.proposal_id),
            "order_id": str(pin.sales_order_id), "line_id": str(pin.sales_line_id),
            "batch_id": str(pin.batch_id), "terms_revision": pin.terms_revision,
            "policy_id": str(pin.policy_id), "policy_revision": pin.policy_revision,
        }
        if any(batch[key] != value for key, value in expected.items()):
            return Assembly(cutoff, status.STALE_PIN)
        if batch["currency"] != Currency.EUR or currency is not Currency.EUR:
            return Assembly(cutoff, status.INCOMPATIBLE_CURRENCY)

        issued = batch["issued_at"]
        if not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}"
                            r"(?:\.[0-9]{1,6})?(?:Z|\+00:00)", issued):
            return Assembly(cutoff, status.INVALID_EVIDENCE)
        issued_at = datetime.fromisoformat(issued)
        if issued_at > cutoff.as_of:
            return Assembly(cutoff, status.OUTSIDE_CUTOFF)

        order = _exact_child(batch["purchase_orders"], "purchase_order_id", pin.purchase_order_id)
        if order is None:
            return Assembly(cutoff, status.MISSING)
        line = _exact_child(order["lines"], "purchase_line_id", pin.purchase_line_id)
        if line is None:
            return Assembly(cutoff, status.MISSING)
        if (line["sku"], line["revision"]) != (pin.sku, pin.item_revision):
            return Assembly(cutoff, status.STALE_PIN)

        pieces, price, amount = (line[key] for key in ("pieces", "unit_price", "line_total"))
        if (line["unit"] != "EA" or not re.fullmatch(r"(?:[1-9][0-9]{0,5}|1000000)", pieces)
                or not re.fullmatch(r"(?:0|[1-9][0-9]{0,6})\.[0-9]{2}", price)
                or not re.fullmatch(r"(?:0|[1-9][0-9]{0,14})\.[0-9]{2}", amount)):
            return Assembly(cutoff, status.INVALID_EVIDENCE)
        gross_cents = int(amount.replace(".", ""))
        if gross_cents != int(pieces) * int(price.replace(".", "")):
            return Assembly(cutoff, status.INVALID_EVIDENCE)
        return Assembly(cutoff, status.AVAILABLE, IssuedLineEvidence(
            pin, currency, issued_at, int(pieces), gross_cents,
        ))
    except (KeyError, TypeError, ValueError, RecursionError):
        return Assembly(cutoff, status.INVALID_EVIDENCE)


def assemble_issued_line(
    port: int, pin: PurchasePin, bearer: str | None, currency: Currency, as_of: datetime,
) -> Assembly:
    """Reauthorize the exact scoped GET every time; return no batch or raw errors."""
    started = datetime.now(timezone.utc)
    if as_of.utcoffset() != timedelta(0) or as_of > started:
        raise ValueError("as_of must be a non-future UTC instant")
    if type(port) is not int or not 1 <= port <= 65535:
        raise ValueError("expected a local owner port")
    if bearer is not None and not re.fullmatch(r"[A-Za-z0-9._-]{1,8192}", bearer):
        return Assembly(Cutoff(as_of, started), IssuedLineStatus.DENIED)
    try:
        status, body = _read_batch(port, pin, bearer)
    except (OSError, subprocess.SubprocessError):
        return Assembly(Cutoff(as_of, datetime.now(timezone.utc)), IssuedLineStatus.UNAVAILABLE)

    # The owner timestamps before commit and does not attest historical
    # visibility. known_at is this authorized observation, never backdated.
    cutoff = Cutoff(as_of, datetime.now(timezone.utc))
    if status == b"200":
        return _assemble_batch(body, pin, currency, cutoff)
    return Assembly(cutoff, {
        b"401": IssuedLineStatus.DENIED,
        b"403": IssuedLineStatus.DENIED,
        b"404": IssuedLineStatus.MISSING,
    }.get(status, IssuedLineStatus.UNAVAILABLE))

"""Repo-local explanation of an authorized Procurement v2.2 response."""

from datetime import date, datetime, time, timedelta, timezone
import re
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError


OPERATION = "getPurchaseLineDeliveryReliabilityReceiptTimingV2"
DEFINITION = "observed-purchase-line-delivery/1-proposal"
MAX_LOTS = 50


def utc(value):
    # The joined owner accepts UTC RFC 3339 with at most millisecond precision.
    if not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,3})?(?:Z|\+00:00)", value):
        raise ValueError("Invalid owner timestamp")
    return datetime.fromisoformat(value)


def exclusive_deadline(promised_date, zone):
    """Proposed local end of day, without a working-day or receiving-hours rule."""
    day = date.fromisoformat(promised_date)
    if day.isoformat() != promised_date:
        raise ValueError("Expected a business calendar date")
    following_midnight = datetime.combine(day + timedelta(days=1), time.min)
    candidates = set()
    for fold in (0, 1):
        instant = following_midnight.replace(tzinfo=zone, fold=fold).astimezone(timezone.utc)
        if instant.astimezone(zone).replace(tzinfo=None) == following_midnight:
            candidates.add(instant)
    if len(candidates) != 1:
        raise ValueError("Ambiguous or nonexistent business boundary")
    return candidates.pop()


def pieces(value):
    if not re.fullmatch(r"0|[1-9][0-9]{0,5}|1000000", value):
        raise ValueError("Expected exact whole EA")
    return int(value)


def commitment(value):
    if value is None:
        return None
    return {key: value[key] for key in ("confirmed_delivery_date", "revision", "command_id", "recorded_at")}


def ratio(numerator, denominator):
    return {"numerator_ea": numerator, "denominator_ea": denominator}


def reconcile(timing, expected, ordered, observation_cutoff):
    head = timing["checkpoint"]
    if any(head[key] != value for key, value in expected.items()):
        raise ValueError("Receipt checkpoint does not match the authorized line")
    observed = utc(head["observed_at"])
    if observed != utc(observation_cutoff):
        raise ValueError("Observation cutoff is not the owner snapshot observation")
    receipts = timing["receipts"]
    if (timing["record_completeness"] != "complete" or head["completeness"] != "complete"
            or timing["source"] != "inventory_confirmed_purchase_receipts"
            or timing["corrections"] != "unsupported"
            or len(receipts) > MAX_LOTS or len(receipts) != head["through_receipt_sequence"]):
        raise ValueError("Unsupported or incomplete posting snapshot")

    lots = []
    seen = set()
    total = 0
    for sequence, lot in enumerate(receipts, start=1):
        identity = lot["receipt_id"]
        quantity = pieces(lot["pieces"])
        posted = utc(lot["posted_at"])
        if identity in seen or lot["sequence"] != sequence or not quantity or posted > observed:
            raise ValueError("Duplicate or incompatible posting")
        seen.add(identity)
        total += quantity
        effective = lot["effective_accepted_at"]
        source = lot["effective_time_source"]
        if effective is None and source == "unknown":
            accepted_at = None
        elif source == "receiver_attested" and effective is not None and utc(effective) <= posted:
            accepted_at = utc(effective)
        else:
            raise ValueError("Incompatible physical acceptance evidence")
        lots.append((quantity, accepted_at))

    completeness = "no_receipts"
    if lots:
        completeness = "incomplete" if any(instant is None for _, instant in lots) else "complete"
    if (total != pieces(head["accepted_pieces"]) or total > ordered
            or completeness != timing["effective_time_completeness"]):
        raise ValueError("Posting snapshot did not reconcile")
    return observed, total, lots, completeness


def assess(status, body, *, scope, line_key, business_zone, observation_cutoff):
    """Explain one response to the exact scoped GET; no I/O or clock reads here."""
    result = {
        "definition": DEFINITION,
        "source": OPERATION,
        "scope": dict(zip(("tenant_id", "organization_id"), scope, strict=True)),
        "line": dict(zip(("plan_id", "purchase_order_id", "purchase_line_id"), line_key, strict=True)),
        "commitments": None,
        "business_zone": business_zone,
        "exclusive_deadline_utc": None,
        "observed_at": None,
        "business_observation_date": None,
        "promise_window": "unknown",
        "posting_fulfillment": "unknown",
        "posted_fulfillment_ratio": None,
        "on_time_observed_ratio": None,
        "late_observed_ea": None,
        "timing_evidence": "unknown",
        "receipt_evidence": None,
        # Lifecycle and historic effective-time completeness are absent from v2.2.
        "closure": "unknown",
        "overdue_open": "unknown",
        "historical_otif": "unsupported",
    }
    if status != 200:
        result["timing_evidence"] = "denied" if status in (401, 403) else "owner_response_unavailable"
        return result
    try:
        if set(body) != {"commitment_evidence", "receipt_timing"}:
            raise ValueError("Expected the joined v2.2 envelope")
        evidence = body["commitment_evidence"]
        line = evidence["line"]
        expected_line = {key: line[key] for key in ("purchase_order_id", "purchase_line_id")}
        expected_line["plan_id"] = evidence["plan_id"]
        ordered = pieces(line["ordered_pieces"])
        if (expected_line != result["line"] or line["unit"] != "EA" or not ordered
                or evidence["assessment_version"] != 1 or evidence["status"] != "unknown"):
            raise ValueError("Expected the exact issued line and v2.2 evidence")
        original = commitment(evidence["original_confirmation"])
        latest = commitment(evidence["latest_confirmation"])
        if (original is None) != (latest is None) or (
            original is not None and (
                original["revision"] != 1 or latest["revision"] < 1
                or (latest["revision"] == 1 and latest != original)
            )
        ):
            raise ValueError("Incompatible promise revisions")
        result["line"].update(batch_id=evidence["batch_id"], ordered_ea=ordered, unit=line["unit"],
                              sku=line["sku"], revision=line["revision"])
        result["commitments"] = {"basis": "original_recorded_supplier_confirmation",
                                 "original": original, "latest": latest}
    except (KeyError, TypeError, ValueError):
        result["timing_evidence"] = "invalid_commitment_evidence"
        return result

    timing = body["receipt_timing"]
    if timing is None:
        # The joined route deliberately does not distinguish denial, outage and limit.
        result["timing_evidence"] = "receipt_source_unavailable"
        return result
    if observation_cutoff is None:
        result["timing_evidence"] = "observation_cutoff_required"
        return result
    expected = {**expected_line, **result["scope"], **{key: line[key] for key in ("sku", "revision", "unit")}}
    try:
        observed, accepted, lots, completeness = reconcile(timing, expected, ordered, observation_cutoff)
    except (KeyError, TypeError, ValueError):
        result["timing_evidence"] = "incompatible_snapshot_or_cutoff"
        return result
    result["observed_at"] = timing["checkpoint"]["observed_at"]
    result["receipt_evidence"] = timing
    result["posted_fulfillment_ratio"] = ratio(accepted, ordered)
    result["posting_fulfillment"] = "full" if accepted == ordered else "partial" if accepted else "no_postings"

    if original is None:
        result["timing_evidence"] = "original_promise_unrecorded"
        return result
    try:
        zone = ZoneInfo(business_zone)
        deadline = exclusive_deadline(original["confirmed_delivery_date"], zone)
    except (TypeError, ValueError, ZoneInfoNotFoundError, OverflowError):
        result["timing_evidence"] = "business_boundary_unavailable"
        return result
    result["exclusive_deadline_utc"] = deadline.isoformat()
    result["business_observation_date"] = observed.astimezone(zone).date().isoformat()
    result["promise_window"] = "not_yet_due" if observed < deadline else "deadline_passed"
    result["timing_evidence"] = completeness
    if completeness == "complete":
        on_time = sum(quantity for quantity, instant in lots if instant < deadline)
        result["on_time_observed_ratio"] = ratio(on_time, ordered)
        result["late_observed_ea"] = accepted - on_time
    return result

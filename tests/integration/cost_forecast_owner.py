"""Verify the read-only assembly on an already issued synthetic purchase."""

from dataclasses import replace
from datetime import datetime, timedelta, timezone
from urllib.parse import urlsplit
from uuid import UUID, uuid4

from identity_fixture import EXTERNAL_ORGANIZATION, ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token
from owner_assembly import Currency, IssuedLineEvidence, IssuedLineStatus, PurchasePin, assemble_issued_line
from procurement_handoff import PROCUREMENT


def verify_issued_line(batch, order, line):
    pin = PurchasePin(
        tenant_id=UUID(TENANT), organization_id=UUID(ORGANIZATION),
        plan_id=UUID(batch["plan_id"]), proposal_id=UUID(batch["proposal_id"]),
        sales_order_id=UUID(batch["order_id"]), sales_line_id=UUID(batch["line_id"]),
        batch_id=UUID(batch["batch_id"]), terms_revision=batch["terms_revision"],
        policy_id=UUID(batch["policy_id"]), policy_revision=batch["policy_revision"],
        purchase_order_id=UUID(order["purchase_order_id"]), purchase_line_id=UUID(line["purchase_line_id"]),
        sku=line["sku"], item_revision=line["revision"],
    )
    port = urlsplit(PROCUREMENT).port
    original_actor = token()
    issued_at = datetime.fromisoformat(batch["issued_at"])
    as_of = datetime.now(timezone.utc)

    def read(target=pin, bearer=original_actor, currency=Currency.EUR, business_cutoff=as_of):
        return assemble_issued_line(port, target, bearer, currency, business_cutoff)

    def expect_unknown(status, **kwargs):
        result = read(**kwargs)
        assert result.issued_line_status == status, result.issued_line_status
        assert result.issued_line is None
        assert result.unresolved == first.unresolved

    first = read()
    assert first.issued_line_status == IssuedLineStatus.AVAILABLE, first.issued_line_status
    assert first.cutoff.as_of == as_of <= first.cutoff.known_at
    assert first.issued_line == IssuedLineEvidence(
        pin, Currency.EUR, issued_at, int(line["pieces"]), int(line["line_total"].replace(".", "")),
    )
    assert {"approved_baseline", "recognized_actuals", "open_commitments", "rates_and_quotes",
            "uncommitted_remaining_estimate", "estimate_at_completion"} <= set(first.unresolved)

    # Successful reads cannot authorize subsequent calls, even with identical pins.
    expect_unknown(IssuedLineStatus.DENIED, bearer=None)
    expect_unknown(IssuedLineStatus.DENIED, bearer=token(subject="synthetic-procurement-observer"))
    expect_unknown(IssuedLineStatus.DENIED, bearer=token(exp=1))
    for foreign_pin in (
        replace(pin, organization_id=UUID(OTHER_ORGANIZATION)),
        replace(pin, tenant_id=UUID(OTHER_TENANT), organization_id=UUID(EXTERNAL_ORGANIZATION)),
    ):
        expect_unknown(IssuedLineStatus.DENIED, target=foreign_pin)
        # This actor has the grant in the selected scope, but the batch does not.
        expect_unknown(IssuedLineStatus.MISSING, target=foreign_pin,
                       bearer=token(subject="synthetic-purchase-issuer"))
    expect_unknown(IssuedLineStatus.MISSING, target=replace(pin, plan_id=uuid4()))
    expect_unknown(IssuedLineStatus.MISSING, target=replace(pin, purchase_line_id=uuid4()))
    expect_unknown(IssuedLineStatus.STALE_PIN, target=replace(pin, terms_revision=pin.terms_revision + 1))
    expect_unknown(IssuedLineStatus.STALE_PIN, target=replace(pin, sales_line_id=uuid4()))
    expect_unknown(IssuedLineStatus.INCOMPATIBLE_CURRENCY, currency=Currency.USD)
    expect_unknown(IssuedLineStatus.OUTSIDE_CUTOFF, business_cutoff=issued_at - timedelta(microseconds=1))

    # Replay re-reads the owner, preserving source facts but advancing knowledge.
    replay = read()
    assert replay.issued_line_status == first.issued_line_status
    assert replay.issued_line == first.issued_line
    assert replay.unresolved == first.unresolved
    assert replay.cutoff.as_of == first.cutoff.as_of
    assert replay.cutoff.known_at >= first.cutoff.known_at
    assert read(business_cutoff=issued_at).issued_line == first.issued_line
    return first.issued_line

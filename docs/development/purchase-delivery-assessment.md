# Purchase delivery: explain one issued line

This opt-in Procurement read for [#343](https://github.com/erp4us-org/erp4us/issues/343)
uses the acceptance vectors from [#341](https://github.com/erp4us-org/erp4us/issues/341)
to answer an authorized buyer's question: “Of the 10 EA we ordered, how many are
posted as accepted, and how many of those were accepted by the original
promised date?” The synthetic answer is **10/10 EA posted as accepted,
6/10 EA accepted on time under the proposed date boundary, and 4 EA accepted
late**. Inventory posted the Monday lot first; physical acceptance instants
explain the split even though both ERP postings happened later.

## What the proof measures

- **Promise basis:** use revision 1, the first recorded whole-line supplier
  confirmation. Show the latest revision separately, with dates, command
  IDs and recording times. The amended Monday promise does not change the
  Friday result. Ordered EA come from immutable issuance. A requested
  date or a missing original confirmation cannot supply the baseline.
- **Proposed business boundary:** take the caller's explicit IANA zone
  (`Europe/Berlin` in this fixture). Evaluate the promised local business
  date through the start of the following local day, exclusively. A lot
  exactly at the boundary is late. The read rejects missing or unrecognized
  zones; ambiguous or nonexistent local midnights leave timing unknown.
  The build includes lockfile-pinned IANA data; the host and browser zones
  have no effect. This is the simple local
  end-of-day alternative in the
  [cutoff RFC](../rfc/procurement-delivery-cutoff.md); it does not select an
  approved receiving calendar or establish receiving hours.
- **Observation cutoff:** accept only the supplied Inventory checkpoint's
  `observed_at` and show it alongside the local observation date and resolved
  UTC promise boundary. It identifies this posting snapshot. Filtering a
  present snapshot back to Friday cannot reconstruct what either owner knew
  then. A late-recorded Friday lot contributes to today's observed split,
  even though it would have been absent from a prior posting read.
- **Separate quantities and states:** posted fulfillment divides reconciled
  accepted EA by issued EA, and distinguishes no postings, partial, full
  and unknown. Observed on-time quantity uses the same denominator and the
  receiver-attested EA before the boundary as numerator. The other attested
  EA are shown as late. Missing physical timestamps or empty postings
  leave the timing quantities unknown; even a known posted zero cannot prove
  that nothing was physically accepted. A date comparison distinguishes
  not yet due under the proposal from deadline passed. Overdue-open and
  closure remain unknown even if the deadline passed and posting fulfillment
  is partial. A cancellation or closure asserted outside v2.2 cannot make
  the remaining quantity zero or exclude a line from a metric.

The [v2.3 response](../../contracts/openapi/procurement-v2.yaml) includes
verified tenant and organization, the exact line and batch, original/latest
commitments, and Inventory checkpoint and lot references. The route uses the
same owner reads and grants as v2.2. A purchase read denial yields no
evidence. When the scoped join returns Inventory
evidence to `null`, the explanation cannot tell a missing grant from an
unavailable, inconsistent or over-limit source. Duplicate lot identities
or an unreconciled snapshot are refused; an exact posting retry in the live
fixture leaves the accepted amount unchanged.

There is no historical OTIF result, authoritative open balance, supplier
aggregate or automatic action. A service-only purchase without a matching
physical receipt source cannot use this timing proof. Historical reporting
still requires the lifecycle and comparable owner watermarks described in
the RFC and in [#257](https://github.com/erp4us-org/erp4us/issues/257).

## Run the proof

Set `ERP4US_PROCUREMENT_DELIVERY_EXPLANATION_PROOF=1` on the isolated
Procurement API. Inventory must run its existing opt-in receiving proof; the
v2.2 Procurement route flag is independent. With the verified tenant and
organization headers and existing scoped purchase and receipt grants, use:

```text
GET /v2/procurement/proposals/by-plan/{plan_id}/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/delivery-reliability/explanation?business_zone=Europe/Berlin
```

The observation cutoff is returned at
`evidence.receipt_timing.checkpoint.observed_at`; no `as_of` parameter is
accepted. Disable the flag to hide the route. No migration, backfill, grant,
manifest, or frozen alpha pin change is required.

Run the deterministic counterexamples without services:

```sh
cargo test --locked -p procurement receipt_timing
```

The existing [`compose-oidc` CI rehearsal](../../.github/workflows/ci.yml)
then runs `python3 tests/integration/purchase_receipt_timing.py` on a fresh
synthetic stack. It seeds the commitments and receipts, verifies the live
owner joins and authorization, and prints the read-only line explanation.
The offline cases cover cutoff boundaries, missing promises, unknown
physical acceptance, duplicate rows and the over-limit guard; the independent
[SDK rehearsal](https://github.com/erp4us-org/erp4us-sdk/pull/92) covers the
real owner 50/51 posting boundary.

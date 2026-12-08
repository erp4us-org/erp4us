# Purchase delivery: explain one issued line

This repo-local proof for [#341](https://github.com/erp4us-org/erp4us/issues/341)
answers an authorized buyer's question: “Of the 10 EA we ordered, how many are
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
  exactly at the boundary is late. Missing, invalid, ambiguous or
  nonexistent boundaries leave timing unknown. This is the simple local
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

The output includes the exact scoped line and batch, original/latest
commitments, and Inventory checkpoint and lot references. The only live
input to the explanation is
[`getPurchaseLineDeliveryReliabilityReceiptTimingV2`](../../contracts/openapi/procurement-v2.yaml)
from the existing opt-in rehearsal. It uses the owner's existing grants;
the calculation itself only explains the supplied response. A purchase
read denial yields no evidence. When the joined route redacts Inventory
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

Run the deterministic counterexamples without services:

```sh
python3 -m unittest discover -s tests/integration -p test_purchase_delivery_assessment.py -v
```

The existing [`compose-oidc` CI rehearsal](../../.github/workflows/ci.yml)
then runs `python3 tests/integration/purchase_receipt_timing.py` on a fresh
synthetic stack. It seeds the commitments and receipts, verifies the live
owner joins and authorization, and prints the read-only line explanation.
The offline cases cover cutoff boundaries, hypothetical cancellation,
duplicate rows and the 50/51-lot input bound; the independent
[SDK rehearsal](https://github.com/erp4us-org/erp4us-sdk/pull/92) covers the
real owner 50/51 posting boundary. The owner contracts, feature switches and
deployment pins are unchanged.

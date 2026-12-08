# Proposed purchase delivery cutoff and historical completeness

Status: **proposal for review**, not an adopted metric or implemented policy.
Scope: one exact issued purchase line, following [#337](https://github.com/erp4us-org/erp4us/issues/337)
and the business questions in [#124](https://github.com/erp4us-org/erp4us/issues/124)
and [#257](https://github.com/erp4us-org/erp4us/issues/257).

## Candidate policy: `purchase-line-delivery-cutoff/1`

An authorized buyer needs to explain a result using the same baseline, calendar
and historical facts as the reported measure. Freeze the original recorded
supplier commitment revision (quantity, date and source) and the approved
receiving-site calendar ID and revision when the baseline is established.
Keep amendments explicit and versioned; any amended-baseline view must be
separately labeled and must not overwrite the original view. A requested date,
recording timestamp or inferred warehouse is not a supplier commitment.

The calendar revision would bind the receiving site's IANA zone, timezone-rule
version and scheduled receiving windows, including dated exceptions. The
exclusive deadline would be the end of the last receiving window on the
promised local date, resolved once to a stored UTC instant together with the
calendar revision and local boundary. A non-working date, missing receiving
site, or an ambiguous or nonexistent local boundary would stay unknown until
explicitly resolved and attributed; no silent working-day shift. An acceptance
exactly at the exclusive boundary belongs to the later interval.

Alternatives for review: local end-of-day (simpler, but ignores actual
receiving hours), a precisely agreed delivery instant per line (stronger
contract evidence, but may be unavailable from date-only confirmations),
or a working-day roll rule (predictable only when agreed in advance and
retained with the calendar). UTC midnight and the buyer's browser zone
cannot be assumed. The proposed physical-receiving policy does not apply to
a one-off service purchase without receiving-site evidence.

## Historical completeness and reproducibility

Require compatible, authorized owner evidence for the entire exact line:

- Inventory must attest a closed effective-time prefix through the business
  cutoff, backed by durable receipt identities, versions and attestations,
  including late-recorded lots, corrections and reversals. Keep effective
  time and recording time separate. A watermark must attest coverage, not
  just the time at which a query ran or its last posting sequence.
- Procurement must attest lifecycle and ordered-quantity history through the
  same cutoff: issuance, effective amendments, authoritative open quantity,
  cancellations and closures, with revisions and compensations as applicable.
  Synthetic closure evidence or absence of a local record is insufficient.
- Persist an explicit reporting knowledge horizon and owner watermarks alongside
  the versioned definition, policy/calendar and cutoff, scope, commitment and
  lifecycle revisions, and exact receipt references. Publish corrected results
  as new evidence revisions without rewriting what was knowable at the previous
  reporting horizon. Missing timestamps, incomplete restores, contradictions,
  or owners unable to attest comparable horizons keep the result unknown.

One alternative is a provisional report labeled as known at a recording-time
horizon, subject to restatement; it is not a final effective-time metric. An
explicit signed close by the receiving and purchasing owners is another
alternative when they can attest completeness at a business cutoff. Waiting a
fixed number of days without evidence of completeness does not close history.

With these prerequisites, a future line-level report could show accepted EA
before the cutoff separately from quantity fulfillment by the report horizon.
For 10 EA promised Friday, 6 Friday and 4 Monday would give 6 EA before the
Friday cutoff (assuming those times fall in the relevant intervals), and the
line would not be in full on time even after all 10 EA have been posted. Due,
overdue-open and cancellation require their own lifecycle evidence; denominator
and cancellation rules for supplier aggregates still need review.

The v2.2 joined read supplies only an observed committed posting snapshot and
per-lot times where verified. It cannot certify either owner's historical
prefix, choose a business deadline, or calculate a live OTIF result.

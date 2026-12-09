# ADR 0009: Canonical business values and owner adoption

**Status:** accepted for WP1 ([#354]) by the [maintainer on 2026-12-08][approval].
This records the decision; schema publication and owner adoption follow their
own reviewed changes.

**Amendment:** [#367] records the [maintainer's 2026-12-08 direction][amendment-input].
The [amendment below](#amendment--versioned-rounding-and-invoice-tax-evidence)
supersedes the original default for new calculations and refines unit,
business-date and tax evidence. The original decision and its examples are
retained for historical interpretation.

## Context

A buyer, receiver or seller needs to tell what was agreed, what was measured,
and what was posted, and get the same answer after a retry or rule change.
[#345] §8 already calls for exact decimal quantities with explicit units in
the next affected majors. The decisions below apply to [#42]
and [#56] ([UOM-001/002]); they build on [SDK #99], the [merged SDK PR #100]
and its [pinned decision brief].

### Current compatibility boundary

Rechecked on Backend `7e7a9087fa5e802eca00b56fb8901b32452b312d`
and [SDK `fd3dc47`][sdk-tree]. SDK main has the shared NATS envelope and an
Article event compatibility fixture; [SDK #108] supplies non-normative value
fixtures. The Backend still [pins SDK code][lock] at `c50adda337a677e90b5cada1507b8fad12b88895`.

- [Sales v1][sales] and its [confirmation event][confirmed] use whole `EA`;
  Sales draft pieces are strings from 1 to 1000 and prices/totals are
  two-place EUR strings. [Inventory v1][inventory] and its [receipt event][receipt]
  use whole `EA` for stock and receipts. [Manufacturing v1][manufacturing]
  also uses whole `EA` for execution and the newer read-only BOM preview.
- [Procurement v1][procurement] and [v2][procurement-v2] linked purchasing
  use whole `EA` and two-place EUR terms. The v1 manual draft accepts up to
  three fractional places and buyer-entered codes such as `H`; this is draft
  evidence without an Inventory binding.
- [Master Data v1][master-data] registers scoped unit codes without Article
  conversion bindings; [supplier-price preview][supplier-price] captures
  currency tokens as source evidence. The [date/zone example][date-example]
  is illustrative; delivery dates and UTC receipt/posting instants have
  distinct meanings.

## Decision

- **Quantity** `{value, unit}` uses a plain base-10 string and an explicit
  configurable unit code resolved in the owner's verified scope. Allow at
  most 18 integer and 6 fractional digits, with stricter contextual limits
  by unit and operation (e.g. `EA` 0, `KG` up to 3). Use canonical quantities
  (e.g. `0.125`, `1`, `0`), dropping insignificant zeros and disallowing
  negative zero; preserve raw measurement precision separately. Reject JSON
  numbers, exponents, locale separators, excess scale and overflow. Orders,
  receipts and price bases require positive quantities; zero can express an
  empty balance, and signed deltas are allowed only by a contract that
  defines them. A uniform scale alone cannot distinguish discrete counts
  from measurements.
- **Unit roles and evidence.** For stocked Articles, Master Data owns the
  revisioned stock unit, allowed purchase/sales units and contextual fixed
  ratios; default both trade units to the stock unit unless configured.
  Sales and Procurement freeze the agreed quantity/unit and applicable fixed
  ratio (direction, operands, rule ID and revision) at confirmation/issue.
  Inventory owns the accepted stock quantity and freezes the conversion
  evidence with the posting. A measured receipt retains ordered or nominal
  quantity as a separate fact, actual source and accepted stock quantities,
  observation source/time and applicable method or rule revision. It does
  not silently change the agreed purchase quantity or price basis. A single
  Article unit would work for all-`EA` lines but lose pack or measurement
  evidence. Require exact representation at the stock scale initially;
  missing, incompatible or nonrepresentable conversions block posting.
  Before enabling quantization, document the residual rule and how the
  applied rule and residual are recorded.
- **Money and UnitPrice.** `Money {amount, currency}` is an exact decimal
  string at the supported ISO 4217 currency's minor-unit scale. Use one
  currency per document; the initial operational set for adoption is EUR,
  USD, CHF, GBP and CNY (all 2 places). Use `123` JPY (0 places) and `1.234`
  KWD (3) as conformance examples. Reject mixed currencies; FX and accounting
  are out of scope. `UnitPrice {amount, currency, per: Quantity}` has an
  independent scale of up to 6 fractional digits. The basis can be any
  representable positive quantity in a compatible unit (e.g. `100 EA` or
  `0.5 KG`). The same 18 integer digit ceiling applies to monetary amounts
  and prices, with checked calculations and tighter owner limits where
  needed. An implicit per-one basis or minor-unit-only prices would lose
  valid supplier terms.
- **Rounding.** Convert into the price unit using the frozen terms, then
  compute `quantity × price amount / basis value` exactly (use a ratio if
  division does not terminate). Round once per priced net line at currency
  scale using a configurable, versioned owner policy; default to half-even
  for both charges and credits. Sum those posted amounts with no second
  rounding. Freeze the operands, applied policy and version, and result.
  Document-level rounding would retain more aggregate precision, but would
  need an explicit rule for allocating the difference to lines.
- **BusinessDate** `{date, timeZone}` is an ISO calendar date plus the
  posting organization's applicable IANA business zone. The owner derives
  the default from the posting instant in that zone and freezes the pair
  alongside separate UTC `recordedAt`. A physical acceptance instant and
  requested delivery date remain separate where captured. Permit backdating
  only under an explicit owner policy, with authorization and a known open
  period. Deny when permission or period status is unknown. Legacy unknowns
  remain unknown. An instant plus today's zone would let a settings change
  move an old posting to another day.
- **Tax extension.** In future priced documents, retain the calculated line
  net amount and allow an opaque extension-owned tax category reference and
  optional tax rate and amount. A supplied rate or category alone does not
  establish a determined tax amount.
  Document net, tax and gross totals must distinguish undetermined tax/gross
  (explicit null where offered) from determined zero. Freeze determined
  results with their inputs when issued. Deferring all tax inputs would
  leave less evidence on immutable documents; this extension implies no tax
  engine, jurisdictional rules, invoicing or accounting.

### Review cases (synthetic)

- **Manufacturing:** a BOM calls for `0.125 KG` per `EA`; a run of `8 EA`
  needs exactly `1 KG`. `0.5 EA` for a discrete part fails.
- **Trade:** `2 CASE` at the issued `12 EA / CASE` posts `24 EA`. Changing
  the pack to 10 only affects future terms. No other Article inherits that
  ratio. EUR `0.0045 / EA` equals EUR `0.45 / 100 EA`: two lines of `3 EA`
  post EUR `0.02` with line rounding versus `0.03` on the exact document
  sum. At a midpoint, `±0.025` rounds to `±0.02` EUR with half-even.
- **Timber:** `820.5 KG` at receiving may yield `1.375 M3` accepted on one
  lot and `1.260 M3` on another. Keep the lot's measurement and moisture
  evidence; neither a global mass-to-volume factor nor a fresh lookup on
  replay establishes what was accepted. In food trade, two nominal `10 KG`
  cases might weigh `19.8 KG` net for stock; preserve both the ordered cases
  and the accepted weight.
- **Services:** bill `2.5 H` at EUR `120.00 / H` for EUR `300.00` net.
  Services need no stock unit or warehouse. With unresolved tax, gross
  remains undetermined.
  A New York posting at `2026-03-01T00:30:00Z` is February 28 there, even
  after a later zone change to Berlin.

### Open owner-adoption details

| Decide before enabling the affected operation | Reviewer |
| --- | --- |
| Article/operation-specific scales and minimum provenance by measurement method | Purchasing, receiving, manufacturing |
| Which non-default rounding modes, if any, the owner exposes | Purchasing, sales, finance |
| Which configuration supplies the posting zone and open periods; which roles can backdate and which tax evidence is required at issue | Operations, finance |

## Ownership and rollout

The SDK owns small versioned, language-neutral JSON Schema definitions for
Quantity, Money, UnitPrice and BusinessDate, with conformance fixtures.
Owner OpenAPI and
NATS bundles resolve reviewed references locally from an immutable SDK
revision. Each service owns its payloads, contextual constraints, policy,
document history and migrations,
including the conversion snapshots and neutral tax fields.
There are no shared business entities or shared business runtime
([ADR 0001](0001-independent-services.md), [ADR 0003](0003-semantic-contracts.md)).

The classic accessible UI and optional, provider-neutral model tools use the
same deterministic owner commands and evidence ([#345]). The owner validates
values and scope from verified credentials, rechecks permissions, and
requires explicit approval where applicable. A suggestion or descriptor
cannot authorize a write. Invalid precision, missing evidence or a foreign
scope must leave no partial posting.

Treat replacing a scalar, requiring a new input, or changing the meaning of
an existing total as breaking. Keep current majors, Alpha.2 and [#152]
unchanged. Use a separate additive operation where possible; an incompatible
replacement needs a separately reviewed major. Owners and consumers agree
on supported versions and migrate readers before new writers. Expose a
legacy projection only where unit, precision and meaning all fit the old
contract: a known `24 EA` can remain whole pieces, but a fractional kg
receipt has no legacy `EA` representation. A new NATS payload major does
not change the transport protocol major ([wire specification][wire]).
Retain historical fixtures and original event payloads; replay uses stored
evidence and preserves idempotency. Before cutover, prove supported
reader/writer combinations, scoped denial, exact conversion and rounding,
replay after rule changes, and rollback to compatible paths without losing
new evidence.

Start with reviewed canonical schemas and fixtures in the SDK, using
[SDK #108] as input. The first proposed owner-backed flow is for a buyer
to use the function-first Workspace entry from [UI #122] to compare and save
one non-binding Procurement draft with an Article's fixed pack rule read
from Master Data. Show the quoted terms and conversion evidence alongside
the owner-calculated amount; a missing rule leaves the converted result
unknown and blocks saving it. Prove an authorized retry retains the saved
result after the rule changes. The UI prototype is synthetic; it does not
define the owner contract or write path. Ship each adoption in its owning
repository without changing the existing draft or issuance contracts.

- **WP2** ([#24]): Inventory movement and reconciliation design needs the
  posted stock quantity and conversion evidence.
- **WP3** ([#27], [#51]): quotation and multi-line Sales design needs line
  quantities, agreed price bases and posted amounts.
- **WP4** ([#345], [ORG-004], [ADR 0007](0007-business-foundation-policies.md)):
  document numbering and posting-date adoption use the BusinessDate value;
  series, gap and reset rules belong to WP4.

These are dependencies for the remaining [#16] acceptance, not delivery
claims or prerequisites for the current alpha.

## Amendment — versioned rounding and invoice tax evidence

### Exact values and new calculations

- Keep up to six fractional digits for internal quantities and unit prices.
  Keep intermediate arithmetic exact, including nonterminating ratios.
  Use one transaction currency per document, default EUR, and retain EUR,
  USD, CHF, GBP and CNY support. Accounting-currency reporting and FX are
  outside this slice.
- Validate configurable unit increments in the owner's scope (for example
  `EA` = `1`, `KG`/`M`/`M3` = `0.001`, `H` = `0.01`). Start with
  Article-specific, revisioned fixed ratios; purchase and sales units
  default to the stock unit. Require an exact representable result in the
  applicable stock increment. Catch weight is later and opt-in per
  Article: distinguish count and valuation units, nominal weight and
  tolerances, and measured receipt weight used for billing. Timber keeps
  lot-specific measurement evidence; there is no global mass-to-volume
  factor. A service line does not require a stock unit or warehouse.
- For new calculations on an adopting contract, default to exact decimal
  **half-up (ties away from zero)**. Round the exact simple line net once to
  the transaction currency's minor-unit scale, then sum the posted nets
  without further rounding. Half-even remains an explicit versioned policy.
  Freeze the operands, exact result, applied policy ID, revision, mode and
  scale, and posted amount. A default change never rewrites saved values;
  reads and authorized retries return the saved snapshot. If reconstruction
  is needed, use the frozen evidence and its original policy.
- Derive the default `BusinessDate` in the posting site's configured IANA
  zone, or the posting organization's zone when no site applies. Freeze
  the date and zone with the separate UTC recording instant. Backdating
  requires an explicit grant and a known open period; deny if either is
  unknown. Keep finalized records immutable. Correct through a linked
  reversal or correction, retaining the original and the audit trail.

### Owner policy and compatibility rollout

[Backend #364] publishes `supplier-quote-net-line` revision `1`, mode
`half-even`, scale `2`, as constants in [Procurement v1][procurement].
[Backend #366] proves the scoped synthetic OIDC path on that contract, and
the [UI #130] decoder accepts only that tuple. Use the same owner policy
ID and existing evidence fields with a distinct immutable revision `2`
for `half-up` on the adopting path. The revision is a calculation-policy
version, independent of the Article pack rule revision, HTTP major, and
NATS payload and transport versions. No new shared SDK type or schema
major is needed for these values.

1. Keep the existing v1 preview, save, and read operations on revision `1`.
   Sending revision `2` there, or changing the result while retaining the
   old tuple, would break the published contract. Updating the UI decoder
   alone cannot make that change compatible with other v1 consumers.
2. Prefer additive, explicitly selected quote operations alongside the
   current ones. The new response contract supports the known revision/mode
   pairs for historical readback and new calculations; reject unknown or
   mismatched pairs rather than guessing. New saves bind the reviewed
   terms, pack evidence and rounding revision under the same verified
   actor and scope. If the reviewed calculation changes before a first
   save, return a conflict and require fresh preview and confirmation.
   An authorized identical retry on the original operation with the same
   draft ID and command returns the original snapshot. Keep revision `2`
   records out of legacy responses, even when both modes give the same
   number. If adoption must replace the existing operations, the alternative
   is a separately reviewed Procurement HTTP major with versioned
   preview/save/read and parallel v1 support during migration. Do not
   broaden v1's constants or silently change its default.
3. Coordinate additive conformance examples with [SDK #113], preserving
   its historical fixtures. Ship owner and UI readers for both revisions
   before enabling any revision `2` writer. In the subsequent reviewed
   owner PR, use existing CI to prove v1 isolation, both supported
   revision/mode pairs, rejected mismatches, stale review, scoped denials
   and immutable replay across cutover. Roll back by stopping new
   revision `2` writes and directing new work to the legacy path; retain
   compatible read/retry access and the stored evidence for revision `2`.
   UI and optional model tools use the same authorized owner evidence and
   explicit save, with no independent policy selection by clients.

### Invoice tax and export evidence

An applicable invoice records the EN 16931 / UNCL5305 VAT category and
applicable rate, with exemption reason or other evidence when required by
the category and target profile. Start with the extensible category subset
`S`, `Z`, `E`, `AE`, `K`, `G`, `O`. Quote and order tax evidence is optional;
unknown tax and gross remain distinct from a determined zero. A category
or rate alone does not determine tax.

Group the invoice taxable bases by **category and rate**. The category
taxable base (BT-116) includes applicable line net amounts and document
charges and allowances assigned to that group. Apply the rate to that
base and round the category VAT amount (BT-117) according to the applicable
invoice profile and recorded policy. Sum category VAT amounts for the
document VAT total. Freeze the category/rate, base, applicable reason,
profile version, rounding evidence and results at issuance. For example,
Peppol [BR-CO-17][peppol-category-vat] requires two decimals for BT-117.

At export, map `UnitPrice.per` to the item price base quantity (BT-149).
Price precision of currency decimals plus two and quantity precision of
four decimals are export defaults only where the target profile permits.
Validate the target profile, preserve exact values where representable and
reject lossy export. For Peppol line calculations account for separately
rounded line charges and allowances under the [profile rules][peppol].
This defines invoice evidence, not a tax engine, jurisdictional rules or a
blanket compliance claim.

### Review cases (synthetic)

| Case | Expected evidence |
| --- | --- |
| EUR ties at two places | Half-up: `+1.005 → +1.01`, `−1.005 → −1.01`, `+0.025 → +0.03`, `−0.025 → −0.03`. Half-even: `±1.005 → ±1.00` and `±0.025 → ±0.02`. |
| Saved draft after policy and pack rule changes | A revision `1` draft saved at exact EUR `1.005` still reads and replays as EUR `1.00`, even if a fresh calculation with the same exact net on the adopting path gives EUR `1.01`. A saved `2 CASE × 12 EA/CASE` at EUR `0.45 / 100 EA` retains `24 EA`, exact EUR `0.108` and posted EUR `0.11` after the ratio changes to 10. |
| Standard-rate invoice | Two EUR `0.03` net lines in category `S` at `19%` give a taxable base of EUR `0.06`. The exact VAT is EUR `0.0114`, rounded to EUR `0.01` for the category, rather than EUR `0.02` from adding separately rounded line VAT. |

This amendment precedes implementation. Adopt it in a subsequent reviewed
owner PR using existing CI, with no new gate. It does not complete WP1 or
change Alpha.2 or the administrative lifecycle.

## Amendment proposal — exact planned purchasing and fixed receipts

The [maintainer direction in #381](https://github.com/erp4us-org/erp4us/issues/381#issuecomment-7541432319)
is one immutable contract path per admitted plan, additive readers before
writers and **no v1 projection of exact-path records**. Keep the
v1-compatible #380 flow for eligible legacy plans. [#345 §8][#345]
authorizes exact `Quantity` in the next majors.

**Decision requested:** approve the owner design for implementation planning:
Inventory budgets immutable supply allocations against each net shortage;
Procurement binds each buy allocation to one draft and issued line, with
document-scoped approval of exact terms and manually selected volume tiers.
Start with fixed-unit buy allocations without cancellation/reassignment.
This amendment does not activate a runtime major.

The [draft owner contracts and migration](../../contracts/proposals/exact-planned-purchasing.md)
map the current call sites and specify exact plan and receipt facts (NATS
payload v2), Procurement planned purchase/receipt-source HTTP v3, and
Inventory fixed receipt HTTP v2. These are review fixtures.

A buyer needs to cover a net shortage without buying it twice. Keep one
demand identity for 100 EA split into 30 EA internal make, 30 EA from a
Chinese supplier and 40 EA from a US supplier. Allocations have independent
identities and budgets; an allocated amount can still be unfulfilled.
One supplier and transaction currency apply per purchase document, so one
plan can lead to multiple drafts and orders. Preserve multiple offers
and quantity tiers per supplier/article; MOQ, order increment, tier
threshold and price basis are distinct. Freeze the selected offer/tier
revision, validity, approved terms, amount, rounding and fixed conversion.

A separate receiver posts against the issued line and its allocation.
Inventory receives in the frozen purchase unit (or the same stock unit for an inherited rule) and
posts the exact result in the explicit stock unit, without looking up today's
conversion. A missing, changed or nonrepresentable input blocks the new
action. A service-only or fully covered plan needs no buy handoff. A
measured timber lot or catch-weight article requires separate evidence of
observed and accepted quantity; a nominal factor cannot substitute for it.

Use the existing permission and transaction boundaries. Approval does not
issue, issuance does not send an order, and neither posts stock. Retain one
order per scoped draft, one claim per scoped buy allocation and one posting
per scoped receipt across versions and retries. Legacy plans retain their
existing issuance guard. The first fixed-unit path needs exact quantity
conservation at demand, allocation, receipt and movement boundaries. Internal
make execution, FX comparison and automated sourcing remain separate. General
ledger migration/reconciliation ([#24]), authoritative open balances
([#257](https://github.com/erp4us-org/erp4us/issues/257)), valuation, measured
receipts, posting-date and tax expansion remain separate.

[#16]: https://github.com/erp4us-org/erp4us/issues/16
[#24]: https://github.com/erp4us-org/erp4us/issues/24
[#27]: https://github.com/erp4us-org/erp4us/issues/27
[#42]: https://github.com/erp4us-org/erp4us/issues/42
[#51]: https://github.com/erp4us-org/erp4us/issues/51
[#56]: https://github.com/erp4us-org/erp4us/issues/56
[#152]: https://github.com/erp4us-org/erp4us/issues/152
[#345]: https://github.com/erp4us-org/erp4us/issues/345
[#354]: https://github.com/erp4us-org/erp4us/issues/354
[#367]: https://github.com/erp4us-org/erp4us/issues/367
[approval]: https://github.com/erp4us-org/erp4us/issues/354#issuecomment-7520124079
[amendment-input]: https://github.com/erp4us-org/erp4us/issues/345#issuecomment-7528050248
[Backend #364]: https://github.com/erp4us-org/erp4us/pull/364
[Backend #366]: https://github.com/erp4us-org/erp4us/pull/366
[SDK #99]: https://github.com/erp4us-org/erp4us-sdk/issues/99
[merged SDK PR #100]: https://github.com/erp4us-org/erp4us-sdk/pull/100
[SDK #108]: https://github.com/erp4us-org/erp4us-sdk/pull/108
[SDK #113]: https://github.com/erp4us-org/erp4us-sdk/issues/113
[UI #122]: https://github.com/erp4us-org/erp4us-ui/pull/122
[UI #130]: https://github.com/erp4us-org/erp4us-ui/pull/130
[peppol]: https://docs.peppol.eu/poacc/billing/3.0/bis/
[peppol-category-vat]: https://docs.peppol.eu/poacc/billing/3.0/2026-Q4/rules/ubl-tc434/BR-CO-17/
[pinned decision brief]: https://github.com/erp4us-org/erp4us-sdk/blob/51f914f8c81d83e7eac7f96a1993a9105c1e1d11/docs/compatibility/value-vocabulary-decision-brief.md
[sdk-tree]: https://github.com/erp4us-org/erp4us-sdk/tree/fd3dc47e7d700d1bc1678a51a3f618415b0e5521/contracts/schemas
[UOM-001/002]: ../requirements/catalog/UOM.yaml
[ORG-004]: ../requirements/catalog/ORG.yaml
[lock]: ../../Cargo.lock
[sales]: ../../contracts/openapi/sales-v1.yaml
[confirmed]: ../../contracts/schemas/nats-sales-order-confirmed-v1.json
[inventory]: ../../contracts/openapi/inventory-v1.yaml
[receipt]: ../../contracts/schemas/nats-inventory-purchase-receipt-posted-v1.json
[manufacturing]: ../../contracts/openapi/manufacturing-v1.yaml
[procurement]: ../../contracts/openapi/procurement-v1.yaml
[procurement-v2]: ../../contracts/openapi/procurement-v2.yaml
[master-data]: ../../contracts/openapi/master-data-v1.yaml
[supplier-price]: ../../contracts/schemas/supplier-price-preview-v1.json
[date-example]: ../../contracts/examples/business-date-v1.json
[wire]: ../specifications/nats-messaging.md

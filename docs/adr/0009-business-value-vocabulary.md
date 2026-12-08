# ADR 0009: Canonical business values and owner adoption

**Status:** accepted for WP1 ([#354]) by the [maintainer on 2026-12-08][approval].
This records the decision; schema publication and owner adoption follow their
own reviewed changes.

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

[#16]: https://github.com/erp4us-org/erp4us/issues/16
[#24]: https://github.com/erp4us-org/erp4us/issues/24
[#27]: https://github.com/erp4us-org/erp4us/issues/27
[#42]: https://github.com/erp4us-org/erp4us/issues/42
[#51]: https://github.com/erp4us-org/erp4us/issues/51
[#56]: https://github.com/erp4us-org/erp4us/issues/56
[#152]: https://github.com/erp4us-org/erp4us/issues/152
[#345]: https://github.com/erp4us-org/erp4us/issues/345
[#354]: https://github.com/erp4us-org/erp4us/issues/354
[approval]: https://github.com/erp4us-org/erp4us/issues/354#issuecomment-7520124079
[SDK #99]: https://github.com/erp4us-org/erp4us-sdk/issues/99
[merged SDK PR #100]: https://github.com/erp4us-org/erp4us-sdk/pull/100
[SDK #108]: https://github.com/erp4us-org/erp4us-sdk/pull/108
[UI #122]: https://github.com/erp4us-org/erp4us-ui/pull/122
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

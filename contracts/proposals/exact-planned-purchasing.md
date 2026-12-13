# Exact planned purchasing and fixed receipts — owner contract draft

Review only: [ADR 0009 decision](../../docs/adr/0009-business-value-vocabulary.md#amendment-proposal--exact-planned-purchasing-and-fixed-receipts) / [#381](https://github.com/erp4us-org/erp4us/issues/381). The [Inventory v2](inventory-exact-planned-draft-v2.json) and [Procurement v3](procurement-exact-planned-draft-v3.json) JSON Schema definitions specify proposed bodies. No registered operations, published subjects or grants. `/v3/procurement` leaves the existing `/v2/procurement` terms and delivery readers intact.

## Demand → sourcing allocations → approved purchase document

- **Inventory** owns the saved plan. In `netted`, a stable `demandId` identifies one net shortage in the pinned stock unit *after* reservations; `netShortageStock` does not change as supply is allocated or received. Carry the Article ID, unit-roles revision and stock increment. Require 1–32 leaf rows sorted uniquely by `(sku, revision)` (explicit null sorts first) with distinct demand IDs. Keep the Sales order/line and BOM pin. A fully covered or service-only plan has no shortage handoff; an entirely make-sourced shortage needs no Procurement document. `GrossPlan::checked` currently consumes the whole-EA Manufacturing/BOM result and Sales root. Fractional **leaf** demand needs reviewed exact BOM/gross-plan input or a bounded owner-authored fixture for the first proof. Today’s Article cannot reinterpret an EA BOM component as KG. A new Sales root major is unnecessary for a whole-EA finished product with exact leaves.
- **Inventory** gives every admitted sourcing allocation its own ID tied to the demand, with an explicit make/buy kind and exact stock quantity. In one protected demand update, enforce `sum(admitted allocations) ≤ net shortage` in the same unit and increment. The **uncovered remainder** is shortage minus admitted allocations; **fulfilled** counts only committed supply receipts or production postings against those allocations. Issuing or receiving does not free the allocation for a second order. For 100 EA, 30 make + 30 buy from a Chinese supplier leaves 40 uncovered; adding 40 buy from a US supplier leaves zero uncovered while all 100 may still be unfulfilled. Supplier country stays in partner evidence and implies neither currency nor source priority. The bounded first runtime slice would admit explicit buy allocations and issue one fixed-unit, single-supplier document per action. Internal make admission/posting and sourcing optimization/FX comparison are subsequent slices; they use the same demand budget. Defer allocation cancellation/reassignment: once admitted, the allocation remains charged while a document is absent, pending or issued. Never infer that a timeout permits a replacement allocation.
- **Procurement** saves an independent draft for a chosen set of buy allocations from a verified plan. Each allocation can back only one draft and one issued line; a draft can coexist with other drafts for the same plan and demand. Creation claims the scoped allocation IDs atomically with the draft via shared uniqueness; a changed command or second document cannot claim them again. A terms edit keeps the allocation set, creates a new revision and invalidates approvals. The explicit `selectionCommand` binds each allocation to saved quote, offer revision and selected tier revision. Load Inventory’s authorized immutable allocations and the owner’s saved quotes. Check plan/demand and buy kind, supplier, Article, SKU/revision and current role/rule pin; converted ordered stock must equal the **allocation**, not the whole shortage. Each document has one supplier and one transaction currency across its lines, regardless of other documents in the plan. Canonicalize selections by allocation ID; reject duplicates, stale bindings, mixed currency/supplier within a document or mismatched/off-increment quantities. Requested-delivery edits are outside this slice.

### Offer eligibility and evidence

Procurement can retain multiple offers per scoped supplier/article, each with a stable offer ID and immutable revisions. An offer revision has a purchase-unit minimum order quantity (MOQ) and order increment, separate from the Article pack/conversion. A tier has its own ID, revision, threshold quantity, unit price/currency with a separate price basis, and UTC validity `[valid_from, valid_until)`. In the first volume-only design, tiers within an offer revision use one threshold unit (purchase or stock), distinct thresholds and one currency. The buyer selects an offer and tier for the actual ordered line; Procurement verifies the greatest currently valid threshold that that line meets. This does not select among offers. Validate the ordered quantity against MOQ and both order and Article increments independently. A higher threshold is not a requirement to add quantity; the draft cannot round up a shortage. At 100 and 999 EA, the EUR 10/EA tier from 100 applies; at 1,000 EA the EUR 8/EA tier from 1,000 applies to all 1,000. EUR 0.45 **per 100 EA** is a price basis, even for an order of 24 EA; it does not set a 100 EA threshold. Separate lines/documents do not pool quantities for eligibility. Graduated pricing and terms based on pooled volume need an explicit later rule.

Any future order above the shortage to meet MOQ or reach a volume tier needs a separate authorized replenishment allocation and destination for the excess. It must not increase demand coverage above the net shortage. This is outside the first fixed-unit slice.

The price is frozen from the selected tier; no caller supplies a price or total. The referenced saved exact quote binds that offer/tier revision, ordered quantity and conversion evidence. Existing configured quote rows without those bindings remain readable through legacy discovery; they cannot stand in for exact offer evidence. Offer authoring and discovery for the exact path need separate owner bindings under [#23](https://github.com/erp4us-org/erp4us/issues/23); a bounded first proof can use owner-authored terms. For a new issue, recheck current offer/tier availability and validity with the owner clock and reject stale/expired terms for explicit reselection and reapproval. Serialize the recheck with offer revision activation in Procurement; do not silently substitute a new tier or price. Historical reads and authorized retries of an already committed issue return frozen evidence even after the supplier's price changes.

- **Exact commercial evidence:** `from` is a quantity in the purchase unit, `to` in the stock unit. Fixed packs use `1 purchase-unit → stock-per-pack`; inherited units have the same unit/increment and `1 → 1`, with no pack-rule ID. Require exact multiples of frozen increments and representable nonnegative values within SDK limits. The price basis `per` is in the purchase or stock unit. In that unit compute `ordered × price / per` as a reduced rational with positive denominator (bounded by the schema; overflow rejects). Round once to two currency places with ADR 0009 revision 2 half-up; sum the rounded `Money` lines with checked arithmetic. Freeze both the rational and posted line net. `2 CASE → 24 EA at EUR 0.45/100 EA` gives EUR `0.108 → 0.11`; `0.125 KG at EUR 4/0.005 KG` gives EUR `100.00`. A separate document for `2 EA at USD 1.2525/EA` shows a half-up tie: USD `2.505 → 2.51`.
- **Approval and issuance:** use one trusted staged policy for the verified organization and document currency, with zero first threshold, ascending same-currency thresholds and unique stage keys. Compare posted document net to those exact thresholds; no FX, EUR fallback, client-supplied policy or amount. No applicable policy means approval is unavailable. Record only the next required stage for the exact draft/terms/policy revisions with existing separation of duties. Under the draft transaction guard, issue only if current terms, policy, approvals, net and allocation claims still agree and the draft has no issued order. Persist one `issuedOrder` per draft, with distinct purchase order and line IDs, approved revision, supplier/currency, frozen tier, price, validity and conversion. Issuance is local only; there is no purchase-issued event.

## Receipt → Inventory movement

Inventory obtains scoped `receiptSource` from Procurement's configured peer using the verified receiver identity. Procurement checks the document's stored issuance/approval evidence and denies its terms editors, recorded approvers and issuer. The source supplies only the plan, demand, allocation, order and line IDs, item pin, ordered purchase and stock quantities and fixed conversion. Inventory matches the scoped buy allocation, demand and Article evidence and independently resolves the eligible stock destination. Bind one issued line to the allocation on commit; enforce both its per-line receipt limit and the allocation's exact stock limit under the same transaction. Another order or line cannot consume the same allocation. Missing evidence, changed destination stock unit, nonrepresentable conversion, over-receipt or off-increment quantities leave state unchanged. A source outage blocks a new action requiring that source; authorized replay of an already committed action needs no current source.

The receiver explicitly prepares or reopens one durable lot per scoped actor and line. `accepted_purchase` is the accepted count/quantity in the **frozen** purchase unit, not measured weight or a client-supplied stock delta. Convert exactly and persist `accepted_stock` and the conversion on the intent. A later lot needs acknowledgment of the preceding receipt ID; confirmation names the exact prepared receipt and quantity. Validate configuration compatibility and remaining capacity again on confirmation, but never substitute a current pack ratio. One of the two CASE posts `12 EA`, even after the rule changes to 10; `0.05 KG` of the KG line posts `0.05 KG`. A non-integral result relative to the stock increment is rejected; no residual, over-receipt, substitution, tolerance-close or correction path.

Inventory atomically commits the receipt, exactly matching movement, waiting-row allocation, physical stock update, per-line sequence and outbox. Stock delta and allocation have the same explicit unit and exact value; all received stock goes to the linked waiting row, so free stock does not increase. Procurement may observe contiguous committed receipts scoped to the issued line/unit, never derive a posting or claim an authoritative open balance from delivery (#257). Gaps or unresolved conflicts on a verified line mean unknown until reconciled. A measured/catch-weight design needs distinct ordered/nominal, observed and accepted quantities, measurement provenance and possibly separate valuation units; the fixed basis cannot provide those facts.

## Proposed bindings

HTTP uses existing bearer and canonical tenant/organization selectors matched against verified credentials. Reads and writes are `no-store`. The exact plan must be saved by Inventory from authorized owner evidence before handoff. Its creation/read APIs beyond this buy path require separate review.

| Prefix and operation | Draft body / result | Authority |
|---|---|---|
| `/v2/inventory/reservations/{order_id}/{line_id}/material-plan` plus `/procurement-handoff`: `POST` empty body, `GET` status | Existing handoff view (`plan_id`, `event_id`, `state`) for the exact path only | `inventory.material-plan.send` / plan read |
| Same Inventory prefix plus `/demands/{demand_id}/buy-allocations`: `POST`; `/allocations/{allocation_id}` off the plan prefix: `GET` | `allocateBuy` → `allocation`; `GET` → `allocation` | Proposed `inventory.material-plan.allocate-buy`; scoped plan read and authorized owner delegation for peer GET |
| `/v3/procurement/plans/{plan_id}/purchase-drafts`: `POST` creates; with `/{draft_id}/terms`: `POST` revises, `GET` latest or `?terms_revision=N` | `selectionCommand` → `terms`; `GET` → `terms` | Existing proposal terms/quote draft and partner/Article grants for selection; proposal read for terms |
| Draft prefix through `/{draft_id}` plus `/approval`: `GET` then explicit `POST` | `approval`; `approveCommand` → `approval` | Proposal read, plus exact `procurement.approval.<stage_key>` on POST; editor cannot approve, distinct approvers if policy requires |
| Same draft prefix plus `/issue`: `POST`; `/v3/procurement/purchase-orders/{purchase_order_id}`: `GET` | `issueCommand` → `issuedOrder`; `GET` → `issuedOrder` | `procurement.purchase-order.read`, plus `procurement.purchase-order.issue` for POST |
| Same purchase order prefix plus `/receipt-source`: `GET` | `receiptSource`, max 16 KiB | `procurement.purchase-order.receipt-source.read` and historical actor exclusions |
| Same Inventory prefix plus `/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipts/intent`: `POST` prepare, `GET` reopen; `/receipts`: `POST` confirm | `prepareReceipt` → `receiptLot`; `GET` → `receiptLot`; `confirmReceipt` → `receiptLot` | `inventory.purchase-receipt.post`, including actor-bound reopen |

`expected_revision` is `0` only on draft creation. Draft and issued-line reads return the canonical allocation-ID order. Reject a result that cannot fit the peer body limit before committing issuance; a receipt source never truncates its lines. Use `201` for creations, `200` for edits, reads and identical command replays (return the original result, not today's state); `400` malformed request, `401` missing/invalid identity, `403` denied, `404` missing or not visible in the selected major, `409` stale revision, wrong next stage, exhausted allocation budget, conflicting command/lot or already issued, `422` invalid exact evidence or unsupported increment, `503` unavailable evidence/dependency or uncertain outcome. Resolve uncertain writes with the same authorized command or a scoped read. Changed intent under an existing key is a conflict.

Both proposed subjects use a separately provisioned `ERP4US_BUSINESS_EVENTS_V2` stream with exact tenant subject grants. Inventory publishes, Procurement consumes; bounds are exactly `[1.0.0, 1.0.0]` protocol and `[2.0.0, 2.0.0]` schema for both, using the [SDK wire headers](../../docs/specifications/nats-messaging.md#envelope-and-headers) and immutable envelopes, max 7 KiB per body. Validate the trusted publisher, subject, matching metadata, supported versions and independently authorized organization before business handling.

| Subject | Payload binding and causality |
|---|---|
| `v1.business.<tenant-uuid>.inventory.event.material-plan.netted.v2` | `netted`. Propagate the original Sales correlation; causation is the Sales confirmation ID. Handoff persists one pending event on the saved plan; consumption registers demand evidence, without allocating or creating executable documents. |
| `v1.business.<tenant-uuid>.inventory.event.purchase-receipt.posted.v2` | `receiptPosted`. HTTP confirmation starts a new root (correlation equals message ID, no causation; receipt ID is distinct). Use the same scoped issued-line sequence across formats. |

Publish only committed outbox entries; mark published on JetStream ACK, and on replay preserve subject, original IDs and body. Stage out-of-order receipts durably, apply only the contiguous prefix, and ACK after the inbox and local effect or staging commit. Deduplicate scoped message IDs **and** business keys (plan, receipt, issued line/sequence); contradictory reuse must not advance state. Retry transient errors with bounded backoff; permanently invalid evidence goes to durable quarantine with safe reference metadata before terminal delivery handling. This is at-least-once delivery.

## Call sites and sequence of adoption

| Boundary | Current code to migrate |
|---|---|
| Upstream owner inputs | Manufacturing [`main.rs`](../../services/manufacturing/src/main.rs) serves `POST /v1/manufacturing/requirements:preview`; Master Data owns [Article unit-role/pin lookups](../../docs/development/article-unit-roles.md) used by Procurement configured quotes. A new exact plan consumes reviewed owner evidence, never another owner's storage. |
| Inventory plan / handoff | [`material_plan.rs`](../../services/inventory/src/material_plan.rs) (`create`, gross query/validation), [`netting.rs`](../../services/inventory/src/netting.rs) (`GrossPlan::checked`, `allocate_with_paths`), [`material_plan/handoff.rs`](../../services/inventory/src/material_plan/handoff.rs) (`send`, `relay`). Plan shortages and execution readiness read the same legacy plan. |
| Procurement draft / terms | [`consumer.rs`](../../services/procurement/src/consumer.rs), [`material_plan.rs`](../../services/procurement/src/material_plan.rs) (`PlanNetted`, `BuyRow`), [`drafts.rs`](../../services/procurement/src/drafts.rs) (`Draft::new`); [`terms/configured_quote.rs`](../../services/procurement/src/terms/configured_quote.rs) is the #380 selection boundary over scoped Article/partner evidence. |
| Procurement approval / issue / receipt source | [`query.rs`](../../services/procurement/src/query.rs) (`latest_approval`, `record_approval`, `issue_purchase_batch`, `get_receipt_source`), [`budget_policy.rs`](../../services/procurement/src/budget_policy.rs) (`Policy::requirements`), [`purchase_store.rs`](../../services/procurement/src/purchase_store.rs) (`Store::apply`), [`purchase_batch.rs`](../../services/procurement/src/purchase_batch.rs) (`IssuedBatch`, `receipt_source_for`). |
| Inventory receive / post | [`receipt/http.rs`](../../services/inventory/src/receipt/http.rs) and [`receipt/application.rs`](../../services/inventory/src/receipt/application.rs) (`Receiving::prepare/confirm`); [`receipt/source/owner.rs`](../../services/inventory/src/receipt/source/owner.rs) (`Receiver::fetch`) requests the v1 source today, [`receipt/source.rs`](../../services/inventory/src/receipt/source.rs) decodes it; [`receipt/mongo.rs`](../../services/inventory/src/receipt/mongo.rs) (`check_lot`, `apply_confirm`) and [`records.rs`](../../services/inventory/src/receipt/mongo/records.rs) (`stock_key`, `movement`) own storage. [`fact.rs`](../../services/inventory/src/receipt/mongo/fact.rs) and Procurement's [`receipt_wire.rs`](../../services/procurement/src/receipt_wire.rs)/[`receipt_projection`](../../services/procurement/src/receipt_projection.rs) encode/decode and observe receipt facts. |
| Other readers | #384 [`configured_quote_http.rs`](../../services/procurement/src/query/configured_quote_http.rs) / [`supplier_quotes/store.rs`](../../services/procurement/src/supplier_quotes/store.rs) (`find_configured`) discover saved quotes for the legacy planned SKU/revision. #386 [`workspace/owner.rs`](../../services/registry/src/workspace/owner.rs) (`saved_quotes`) forwards the scoped read. Procurement's [`line_lifecycle_http.rs`](../../services/procurement/src/query/line_lifecycle_http.rs), [`expected_supply_http.rs`](../../services/procurement/src/query/expected_supply_http.rs), Inventory stock/execution readers and Workspace purchase/receipt views need reviewed exact readers. Authoritative Workspace lives in `erp4us-ui`; joined rehearsal in `erp4us-platform`. |

Start implementation with reader compatibility. Then build the bounded owner writes in business order: Inventory plan admission, buy allocation and handoff; Procurement draft terms, approval and issuance; Inventory receipt and stock posting. Exercise them together in the owner rehearsal before allowing new exact-path admissions outside that rehearsal.

1. **Read first.** Preserve stored v1 shapes and decode unmarked historical records explicitly as legacy. Add exact readers, including owner peer and receipt observer, scoped policy, Workspace and exact stock-path readers, with writers disabled. A legacy reader of an exact plan sees no supported representation; in the scoped HTTP major use `404`, never an empty/zero balance, and never retry automatically against v1 after denial, timeout or shape mismatch. Workspace chooses the version from authorized plan evidence, and explains an unsupported step. Old consumers keep their exact v1 subscriptions and grants.
2. **Select once.** Under the existing Inventory scoped Sales-line plan key, persist the major when first saved, before allocating or handing off. Concurrent attempts converge on one plan/path or conflict. Keep pending and issued legacy work on v1, including #380's compatibility check; never fork a legacy plan for the same demand. Publish only the selected major. Procurement uses one scoped plan admission key across versions: a second major conflicts even with fresh message/command IDs. Legacy admits its single proposal as before; exact admission is a plan record independent of its documents. Uniqueness is scoped by tenant and organization: one claim per allocation, one order per draft, one receipt ID and one sequence per issued line. Command IDs within their operation bind original actor, target and normalized intent; no command or business uniqueness key includes the major.
3. **Enable only for a complete exact path.** Upgrade the waiting row, purchase-line receipt guard/accumulator, physical balance, allocation and ledger movement together, scoped to the same canonical stock key and frozen unit. Existing EA records can be read losslessly as whole `EA` where the original shape proves that meaning. For a stock key touched by both paths, use one authoritative balance/ledger and compatible writers with shared transaction guards, or block the exact writer until they are compatible. No version-specific shadow balance, fake EA delta, dual posting, backfill from today's unit, or mixing incompatible units at one stock key. Preserve original ledger rows and provenance. V1 issuance and receipt readers must not expose **any** exact-path document even if the arithmetic happens to fit v1: a CASE price per 100 EA, fractional KG or USD cannot preserve legacy meaning. General movement APIs, reservation reconciliation and valuation remain follow-ups under ADR 0009 and #24.
4. **Rollback by stopping new exact plans.** Continue authorized exact reads, pinned receipts, recovery and replay of admitted work with compatible binaries. Do not downgrade any writer that can mutate those keys; keep the original outbox/inbox and durable receipt intents. Restore v1-only admission for *new eligible* plans after readiness checks; retire any reader/grant only after draining and a reviewed retention plan. Subsequent owner tests must race both entry points, lose responses, restart with pending intents/outbox, retry after a rule/terms/policy change, and verify one purchase and one ledger movement per receipt with denial across tenants, organizations and grants.

The [synthetic cases](examples/exact-planned-purchasing.json) run in the existing contract check against the vendored envelope and value definitions verified byte-for-byte from the Cargo SDK Git pin. They check versioned shapes, cross-field arithmetic, partial KG and mixed-source allocation budgets, independent orders and incompatible receipt bindings, 100/999/1000 volume tiers, and frozen revisions. Joined live owner authorization, issuance races, Inventory transactions, broker replay and browser adoption require later implementation and rehearsal.

### Reader compatibility slice (#400)

Inventory selects the stored `planningPath` under its existing tenant/organization/Sales-line key. New legacy plans store `legacy-v1` with storage `schemaVersion: 1`; unmarked historical plans read as legacy. The controlled exact fixture uses `exact-v2`, storage `schemaVersion: 2` and a typed `exactPlan` with the draft `netted.payload` shortage evidence. Storage versions are distinct from HTTP and NATS versions. No migration or backfill is required for legacy data. The v1 readers and handoff do not use exact evidence. The internal Inventory read selects the requested path after the existing owner permission check; the registered GET still requests legacy only. Absent or other-major records are not visible in the selected major; malformed records and unknown versions are unavailable. A missing row is not a recorded zero.

Procurement's scoped replica-set reader proof uses isolated order fixtures keyed by tenant, organization and purchase order, so several orders can retain independent supplier/allocation identities for one demand. It decodes the draft v3 order and produces the bounded v3 non-commercial receipt source using the existing read and receipt-source permissions and fixture historical actor exclusions. The exact receipt fact decoder checks the draft v2 envelope with the pinned SDK and binds quantity and units to that exact issued line and its allocation. These Procurement readers run in owner tests; they are not registered HTTP operations, subscriptions or a persisted observer. Production legacy issuance and receipt readers keep their existing projections. Exact decimals are explicit unit/currency strings following the pinned SDK schemas; the pin supplies schemas rather than Rust business-value types, so the owner reuses its existing typed quote values and decimal arithmetic. There is no SDK dependency change.

Before each owner write slice:

- **Inventory admission/allocation/handoff:** review exact gross inputs and the full composition of a saved plan, including fully covered and service-only cases; complete allocation, handoff and stock/readiness readers and path selection under the shared Sales-line guard. There is no v2 handoff or outbox reader in this slice.
- **Procurement selection/approval/issue:** adopt owner-backed allocation, quote/offer and currency-policy readers, and bind exact document and receipt-source reads to authoritative historical terms, approvals and issuer. The fixture store and its actor list are proof inputs, not an issuance storage or audit contract. Add the scoped exact peer binding and joined Workspace selection before exposing any new operation.
- **Inventory receipt/stock:** adopt the exact peer client, actor-bound receipt lot/reopen and stock/ledger readers under the canonical stock key. Add durable receipt observation and gap/conflict handling before deriving delivery status; individual decoded facts do not establish an authoritative open balance (#257). Preserve original legacy outbox replay and never retry exact requests against v1 after denial or unavailability.

### Inventory stock compatibility prerequisite (#409)

New legacy reservations, releases and netting reject an existing balance with an unsupported storage version even if it has an integer `available` field. Unmarked historical fixture balances and version 1 whole-EA balances keep their existing interpretation. Previously saved reservation and plan results reopen without reinterpreting today's balance. Legacy receipt replay and its ledger/outbox format are unchanged. This prerequisite does not introduce an exact storage schema, migrate any balances, or write exact receipt intents or movements. The existing frozen allocation arithmetic also supports conversion of an individual accepted quantity with both frozen increments; it does not determine the line's remaining receivable quantity.

### Canonical Inventory stock admission (#411)

Inventory's catalog identity is tenant, organization, warehouse, SKU and explicit revision (including null). The existing, ordered BSON balance `_id` adds the historical `unit: "EA"` discriminator and remains the storage address; removing that discriminator yields the guard `_id`. The trusted local article-UUID fixture retains its distinct historical identity. A representation or storage version never creates another balance address for the same catalog identity.

The Inventory-owned `stock_admissions` collection uses MongoDB's unique `_id` index. Legacy transactions write the guard even when a balance is absent and they only save a zero-allocation reservation or plan row. Seed, release of stock, receipt, production and dispatch use the same guard for new stock effects; committed replays return their stored evidence. A failed transaction cannot establish or change admission, and admissions have no expiry. An unmarked existing balance retains its original legacy interpretation; the guard writes neither a balance nor an opening movement. The stock guard supplements the existing sales-line plan, receipt and movement uniqueness keys.

The exact contender is compiled only in the replica-set test; it admits a representation on fresh synthetic stock keys without posting quantities. Before any exact receipt write, add a compatible exact balance/ledger reader and a verified way to establish eligible destinations for older data: an absent guard or balance is not proof of no pre-guard reservation, netted plan or waiting receipts. Either prove a fresh key has no historical commitments or reconcile the existing balance and its commitments and ledger under the same guard. Never infer physical opening stock from rows without `onHand`. Rollback of this legacy-only slice can leave the additive guard records in place; once exact has been admitted outside tests, use only compatible writer binaries and restore admission records with the associated Inventory data.

An exact confirmation needs an actor-bound, replayable lot and a scoped purchase-line accumulator bound to the exact waiting allocation and verified Procurement source. Under the stock guard it must atomically advance the lot, sequence and remaining purchase/stock limits, update the waiting allocation and physical balance by the same frozen delta, preserve free stock, and insert one immutable movement. These exact records and writes remain disabled until that coupled transaction and its scope, actor, line and replay proofs exist.

### Isolated exact receipt rehearsal (#413)

The Inventory test build exercises the coupled write against the shared guard and the canonical balance and movement addresses. The first post checks historical balance, reservation, receipt and movement references without relying on the legacy unit discriminator. It also conservatively refuses a warehouse with a legacy netted plan or any scoped plan without a known legacy warehouse pin. A refused confirmation aborts the guard and posts no opening quantity. This proves eligibility for known Inventory record shapes in the disposable fixture; it does not reconcile history or qualify those lookups for a runtime request path.

The test provisions one waiting allocation per scoped purchase line from a checked synthetic Inventory plan and the frozen Procurement source fixture. An actor-bound prepared receipt stores the exact purchase and stock quantities and requires acknowledgment of the preceding receipt. Confirmation commits the accumulated purchase and held quantities, sequence, physical balance, immutable movement and replay response in one Inventory transaction. The exact stock reader requires the scoped versioned shape and pinned increment. Legacy balances and committed legacy replays retain their original format.

The fixture does not establish a live exact owner handoff, Article compatibility lookup, verified Procurement peer authorization or outbox/consumer recovery. The waiting allocation is provisioned by the rehearsal, not by runtime Inventory planning. Runtime adoption needs those bound inputs and the exact stock/readiness and reconciliation paths before activation. No migration or external route, grant or event is introduced.

### Isolated exact allocation handoff (#415)

The rehearsal uses the proposed `netted` v2 body and SDK headers as written above. An exact saved plan with an admitted buy allocation can install one pending fact, preserving the original Sales correlation. The event registers only shortage evidence. Inventory separately serializes the saved buy allocation and its frozen supplier, item, Article, unit roles and conversion evidence for the selected plan and allocation IDs. This is a private rehearsal representation for the proposed owner lookup, with no registered peer contract. Procurement binds it to the registered demand and uses it to check the saved quote before claiming the allocation. Its existing single-allocation draft proof still uses synthetic quotes and approval evidence.

The joined owner test transfers the two serialized representations between processes with separate owner stores. Procurement commits the exact plan admission and inbox receipt together under the same scoped keys used for legacy admission. Retransmission keeps the original event ID and contents; another event ID for that plan, changed evidence under an existing message or allocation ID, and a second draft's claim are conflicts. The exact records are created only in disposable owner databases; there is no runtime migration. Live broker publisher identity and organization policy, relay ACK handling and quarantine, and the authorized allocation peer binding require reviewed activation.

### Exact broker binding (#417)

The Inventory plan relay and Procurement consumer use an exact tenant filter on
`ERP4US_BUSINESS_EVENTS_V2`. JetStream does not convey authenticated publisher
identity in a delivery. The trusted binding is therefore the exclusive grant to
the Inventory relay to publish to that subject, including via any imports and
operator replay mechanism. The configured tenant and organization are the
consumer's independent admission scope. An envelope claiming Inventory is
insufficient on a subject with multiple writers.

The explicit worker commands are `inventory relay-exact-plans` and
`procurement consume-exact-plans`. Test provisioning binds
`inventory_exact_plan_relay` to the exact subject and
`procurement_exact_inventory` to `procurement-material-plans-v2` on that
stream, with dedicated reply inboxes. Procurement expects an explicit-ACK
pull durable with one in-flight delivery and a 30-second ACK wait. The relay
reads committed `exactHandoff` records, publishes the original envelope and
only clears pending after JetStream ACK; broker failure leaves the row
pending with capped backoff. Procurement admits only demand evidence and
commits the admission and inbox together before ACK. It uses the legacy
worker's bounded retry and metadata-only quarantine policy, with quarantine
references identified by stream and sequence. A persistently invalid saved
outbox row remains pending for operator investigation.

Follow up in [Platform](https://github.com/erp4us-org/erp4us-platform/issues)
before runtime adoption: review the exclusive publish, pull/ACK and replay
grants, provision the exact durable, and exercise the pinned workers in the
joined environment. Track that dependency in
[#417](https://github.com/erp4us-org/erp4us/issues/417), separately from the
[supported v1 reference flow](https://github.com/erp4us-org/erp4us-platform/issues/144).
There is no deployment provisioning in this slice. To stop the workers,
retain both owner stores and the durable so pending and admitted work can
resume with the same IDs.

The allocation peer prerequisite is a dedicated Procurement identity binding
and scoped delegation of the caller's Inventory plan-read authority on the
proposed allocation GET. The Inventory owner must verify both before reading
the saved exact plan and match the requested allocation to that plan. A legacy,
absent or non-buy allocation is `404`; denied delegation is `403`; unavailable
evidence is `503`. The bounded response is immutable and `no-store`.
Procurement must validate the exact response and bind it to its admitted
scoped demand before claiming an allocation. No fallback to a legacy read is
permitted.

### Authorized buy allocation reader rehearsal (#419)

The test-only Inventory GET on the proposed route reads the saved plan by
verified tenant, organization and Sales order/line. It returns one buy
allocation with its plan, demand, supplier, item and frozen conversion evidence
in the existing `schema_version: 1` rehearsal wrapper. The JSON body is at most
7 KiB and responses are `no-store`. The read uses a bounded majority lookup and
has no allocation or stock side effects. An identical authorized read can be
retried; it does not regenerate or change evidence. The Procurement loopback
client validates the scope, selected plan/allocation, exact quantities and
conversion, then checks the Sales line and frozen demand pins against its
already admitted event before persisting evidence for the internal claim.

The rehearsal verifies two independently signed bearer credentials for the
same scope with the pinned SDK: the caller's Inventory plan-read grant and a
test-only peer grant restricted to the configured Procurement actor. The
fixture header is private to the disposable test. The pinned
[SDK identity verifier](https://github.com/erp4us-org/erp4us-sdk/blob/b726c8774d8e596ab289e45ea41fd1f0a001bdbb/crates/erp4us-identity/src/lib.rs)
supports scoped single-bearer authorization. Runtime adoption depends on a
reviewed service principal and delegated-caller binding under
[#39](https://github.com/erp4us-org/erp4us/issues/39): how Inventory verifies
Procurement's identity and intended audience/operation together with the
original actor and tenant/organization, over an authenticated owner channel.
Platform provisioning and a joined verification of that binding belong with the
[reference integration](https://github.com/erp4us-org/erp4us-platform/issues/144).
There is no production HTTP registration, published peer grant, SDK pin change,
or new exact user-facing write.

### Procurement commercial binding rehearsal (#423)

The test-build Procurement owner binds one explicitly selected offer and tier
revision to an existing scoped configured-unit quote in
`configured_supplier_quote_drafts`. The optional attachment is write-once and
must agree with the quote's price, currency, basis and computed net. The
disposable fixture supplies the reviewed offer metadata; the saved owner quote
supplies the calculation. Configured quotes without an attachment retain their
existing reads and cannot back an exact claim.

A version 2 claim freezes the admitted allocation, exact quote and selected
revisions, terms editor and applicable policy together. The existing
Procurement approval review validates and records each explicit stage under the
same scoped plan transaction guard. Decisions are kept with the exact draft,
since a plan can have multiple independent exact drafts. A new issuance requires
the entire ordered approval sequence and rechecks the current scoped allocation
and quote against that snapshot, including the offer validity window. The
issuer must differ from the editor and all recorded approvers. Authorized
retries of a committed issuance return its saved order even after expiry.

The bounded proof supports one allocation and the first immutable terms
revision. It does not author or activate a supplier's offer catalog, establish
which tier is highest across a live offer revision, or allow reselection and
reapproval after commercial terms change. These need owner offer lifecycle and
terms-revision operations before runtime exact issuance. No migration of
disposable synthetic commercial records or legacy purchasing data is needed.
Public exact activation and delegated Inventory reads remain separate.

### Joined exact receipt rehearsal (#425)

The test-build Procurement GET at the proposed v3 path projects the bounded
`receiptSource` from the majority-read, scoped issued order. Before returning
it, Procurement checks the immutable commercial snapshot, complete recorded
decisions and frozen policy against that order, and excludes its editor,
approvers and issuer from receiving. The source carries no prices, approval
details or actor IDs. The order can still be read after the quote expires or
is removed; the current quote and policy do not authorize a historical read.

The existing isolated broker and owner suite runs the exact handoff, claim and
issuance before Inventory reads the source over loopback HTTP. Only owner
coordinates and issued IDs are exchanged by the test driver. Separate test
policies verify the same signed receiver token under each owner's own grant
and scoped database access. Inventory matches the returned purchase line to
its saved plan, buy allocation and frozen conversion before starting the
receipt transaction. Initial posting can exclude only the checked exact plan
from the historical stock scan, only for a destination with zero opening
coverage in that plan. Other historical commitments still block opening an
exact balance.

The joined proof covers split fixed-pack and fractional mass receipts, a new
Inventory client, duplicate confirmation and ledger replay, denials, and
legacy plan coexistence.

### Durable posted receipt and observation rehearsal (#427)

The exact Inventory confirmation transaction saves the `receiptPosted` v2
envelope and pending marker with the lot, stock and ledger. Confirmation replay
returns the original result. A scoped relay reads only committed pending exact
receipts; it retries the original bytes and message ID and clears the marker
only after JetStream confirms publication. Existing exact fixture receipts
without an outbox are not reconstructed from stock or emitted on replay.

The separate Procurement test durable validates the envelope and loads the
scoped immutable issued order. `acceptedStock` is evidence of posted stock;
it does not attest a separate measured purchase quantity or restate the
conversion pin. In this fixed-ratio slice it must be divisible by both the
frozen stock increment and the converted purchase increment. For example,
`1 EA` on a `1 CASE → 12 EA` line is not a receivable lot, even though it
matches the stock increment. The sequence and cumulative observed stock must
fit the frozen ordered stock, allowing at least one valid lot for each missing
sequence. There is no catch-weight or correction observation in this slice.

Procurement durably admits each unique scoped message, receipt and issued
line/sequence together with its observation summary. A known gap hides the
aggregate until the positive sequences form a contiguous prefix. A
contradiction on a verified line leaves its observation unknown; unrelated
or invalid input cannot change it. The fixture retains only safe broker
references for rejected deliveries and ACKs accepted facts after the majority
commit. The observation does not authorize stock posting, payment or a
workflow transition and is not an authoritative open balance.

These are disposable owner stores and scoped fixture broker roles. Runtime
peer authentication and same-receiver delegation, exact receiving and event
activation, reconciliation of unresolved lines, and joined product acceptance
remain open. There is no runtime route, published grant, wire schema change
or migration.

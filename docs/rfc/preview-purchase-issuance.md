# Issue and receive local NovaMotion purchase orders

**Design for the confirmed [#23 preview direction](https://github.com/erp4us-org/erp4us/issues/23#issuecomment-7237683084).** This is a synthetic, local purchase record and physical receipt workflow; there is no supplier transmission, email, payment, or budget-balance reservation. The [budget approval design](preview-budget-approvals.md) precedes issuance. See the [HTTP contract](../../contracts/openapi/procurement-v1.yaml) for the implemented issuance boundary; the receipt section below is still a proposal.

## Procurement owns issuance

The separate `POST /v1/procurement/proposals/by-plan/{plan_id}/purchase-orders` requires both `procurement.purchase-order.issue` and `procurement.purchase-order.read`. A scoped `GET` needs only the read grant and works independently of the configured policy. The verified issuing actor may not be the preparer of the reviewed terms. The command names a nonzero `command_id` and the exact approved terms and policy identifiers and revisions; it cannot supply prices, quantities, recipients, actors, or authority. Recompute the current approval state from valid persisted decisions against the entire EUR draft, before grouping by supplier. The command must reject absent, incompatible or stale policy, missing stage, stale terms, or wrong scope. A prior approval or browser control is not authority to issue.

Persist one immutable **issuance batch per scoped plan**. Its child purchase order for each verified supplier holds the original supplier snapshot, positive immutable `EA` lines, exact quantity, exact price and amount, assigned order/line IDs, draft version, actor and creation time. Child totals must sum exactly to the approved draft total. Grouping does not change the budget result; splitting a draft across suppliers is not a way to satisfy a lower threshold. The batch and its idempotency receipt are one local Procurement transaction. Use the existing scoped write guard shared with terms edits and approvals: reread the exact latest revision and complete decisions after acquiring it, and reject edits once the batch exists. An original authorized retry returns the original IDs, while a second action or changed intent cannot issue the plan again. Corrections/cancellations are separate later work, not destructive changes to an issued record.

Illustrative preview: the saved five-line NovaMotion purchase draft totals `1882.40` EUR. If all five terms use the same supplier, an explicit authorized issue creates one purchase order with five lines, not five orders. If two suppliers were approved on the draft, it creates two child orders but still uses the same approved total. A fully covered reservation has no shortage proposal and never enters this path.

## Inventory owns receipt and allocation (proposed)

Procurement implements the scoped receipt-source route below without provisioning a receiver grant. The other [Procurement](../../contracts/openapi/procurement-v1.yaml) and [Inventory](../../contracts/openapi/inventory-v1.yaml) receipt operations and the [messaging contract](../specifications/nats-messaging.md#proposed-inventory-purchase-receipt-posted-v1) are not deployed. Existing issuance, material-plan reads and handoff are unchanged. This is the local [PUR-001](../requirements/catalog/PUR.yaml) / [INV-001](../requirements/catalog/INV.yaml) waiting-plan case, not general receiving.

Inventory's proof adapter stores the current intent for the verified actor and selected Sales and purchase lines separately from the immutable result of each confirmed lot. Before confirmation it stores only the intent, not a reservation, stock movement, or outbox fact. Confirmation writes the result and the physical effects in the same majority transaction. Reopening or replaying the current intent uses the local record; a later lot must acknowledge the confirmed receipt explicitly and leaves that receipt unchanged. The HTTP router is excluded from the default Inventory build. A dedicated `preview-receiving-proof` build with explicit `ERP4US_INVENTORY_RECEIVING_PROOF=1` can mount it for an isolated synthetic test against the fixed Compose Procurement peer. No ordinary Compose or preview launch enables this flag. This is not production exposure or permission to distribute the proof binary.

### Discover and verify the issued source

`GET /v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/receipt-source` selects the single issued batch by verified tenant, organization and plan ID. It returns only the plan ID and 1–32 immutable tuples unique by purchase order ID and purchase line ID, each with SKU, revision (including explicit null), `EA` and exact ordered pieces. From an authorized plan view the receiver can use this GET to choose a tuple without asking the buyer for IDs or getting the commercial purchase-order read grant. There is no wider search, cost, supplier, approver, internal audit or receipt status data. Neither a draft nor a foreign batch is visible through this read.

Both discovery and Inventory's new-command verification use the receiver's verified identity, exact scope and purpose-limited `procurement.purchase-order.receipt-source.read` grant. For the [confirmed synthetic preview](https://github.com/erp4us-org/erp4us/issues/23#issuecomment-7241220182), compare the receiver's stable actor ID against the saved terms preparer, all persisted approvers for the issued batch, and its issuer; the receiver must be different from each. Procurement enforces this against its private issuance audit; Inventory never receives those identities. Inventory calls the configured Procurement owner with a bearer credential valid for Procurement that verifies the same actor and selected scope. It must not substitute a broad service credential, trust actor headers, weaken audience checking, or use a browser-provided copy of the source. Activation requires proving that same-actor credential binding in the local identity setup.

The disposable identity fixture can generate a separate synthetic `purchase-receiver` only when the budget, issuance and receiving options are all explicit. The default preview and existing realms are unchanged. The receiver gets only the scoped navigation, receipt-source and Inventory receipt grants, not commercial purchase-order or approval access. Account generation does not expose the Inventory routes or prove that a real provider issues the correct credential.

Inventory's test-only request adapter uses the original verified bearer and only canonical tenant and organization selectors on the fixed receipt-source path. Tests independently check both grants and reject an audience mismatch, blocked scope, redirects and an oversized owner response. A one-process loopback HTTP fixture verifies the credential on the wire and checks that a disconnected peer returns unavailable. The Compose preview mounts the same read-only subject-to-actor policy into both owners; this is not evidence of identity equivalence between separate policy configurations. The HTTP fixture does not run the Procurement service or a real OIDC provider.

### Post and read allocation

The [proposed Inventory contract](../../contracts/openapi/inventory-v1.yaml) puts intent preparation and reopening at `/v1/inventory/reservations/{order_id}/{line_id}/material-plan/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipts/intent`. A receiver prepares exact `pieces` with `acknowledged_receipt_id: null` for the first lot. Inventory assigns the receipt ID. `GET` reopens that actor's current intent for the exact selected line after sign-in, with no browser-held ID required. To prepare a distinct later lot, the receiver acknowledges the exact confirmed receipt ID; the old slot is replaced only if preparation succeeds. No other actor's current intent is visible by guessing its ID.

Explicit confirmation posts `{ "receipt_id": "<uuid>", "pieces": "6" }` to the parent `/receipts` path. A new confirmation must match the actor's current prepared intent. Inventory verifies `inventory.purchase-receipt.post`, looks up the plan by exact scoped **Sales** order and line, and independently matches exactly one owner tuple by **both** purchase IDs. Missing plans/batches and unmatched or foreign tuples are indistinguishable from absence (`404` within the authorized scope). Denied grants or receiver separation fail with `403`; a malformed, inconsistent or unavailable owner response or unverifiable stock mapping fails closed with `503`. Inventory verifies the component stock mapping in the warehouse pinned by the plan. Quantities are exact canonical whole `EA` strings, positive `1`–`1000000` per receipt; zero is only a possible remaining quantity.

In one local transaction, recheck the command ID, purchase line's remaining balance and the linked plan row's eligibility against concurrent writes. The stored plan ID, SKU, revision and `EA` must match the issued source and its original positive buy row; the row must still be waiting, must have room for the **entire** allocation, and must not have closed, been released or entered an incompatible transition. Enforce one purchase line binding per buy row in this preview. For a new receipt against a verified line, reject a quantity above the order balance as `over_receipt` even if the row has also closed. Otherwise reject an ineligible plan, row or binding as `plan_ineligible`. A stock movement increases physical on-hand and the whole receipt is held for that row, not made available to another demand. Commit the immutable receipt and intent, movement, allocation/hold, updated line balance and sequence, and receipt fact/outbox atomically. A `409` never posts a partial effect. No shared DB, remote write or distributed transaction.

The first successful post returns `201`. After checking current Inventory authorization, an identical retry of the original actor's current intent returns `200` with the unchanged receipt and allocation **as of its original commit**, before looking up plan eligibility or contacting Procurement. This does not perform a new source read or depend on its availability or grant. Deduplicate by `(tenant, organization, receipt_id)` and compare the bound Sales order/line, purchase order/line and quantity; different or no-longer-current intent is `409`. Recheck inside the transaction to cover concurrent retries. If the commit outcome is uncertain (`503`), reopen the same current intent or retry the same command and ID; do not resubmit a physical lot with a new ID.

`GET` on the same Inventory path uses separate `inventory.purchase-receipt.read` for a single current local allocation snapshot after the first committed receipt binds the line. It needs no Procurement credential or commercial grant; before binding it returns `404`, not a guessed balance. Report receipt allocation, line open, plan-row hold and remaining shortage independently. These come from Inventory's receipt/allocation state and current holds, not rewrites of the original `GET …/material-plan` `reserved`/`uncovered` values or the original `material-plan.netted` fact. All proposed receipt HTTP operations return `Cache-Control: no-store` on success and omit private approval data.

The [receiving controls](../../ui/src/purchase-receipt.html) use Inventory's durable intent, not a browser-generated receipt ID. The [browser fixtures](../../ui/tests/purchase-receipt.spec.ts) verify recovery by line after reload and sign-in, a distinct next lot, and denial on scope or credential changes. An absent or earlier intent while a write is uncertain does not confirm the outcome, nor does a newer allocation. Browser fixtures do not provision receiver rights or prove stock posting.

**Confirmed recovery direction for this preview:** save a durable Inventory-owned receipt intent before confirmation and allow the same authorized actor in the same scope to reopen it after a browser failure. Creating or reopening the intent cannot hold or move stock or emit a receipt. The original line, quantity and receipt identity survive; a retry returns the original result or continues the same unresolved intent. A genuinely distinct lot is a new explicit action, not an automatic fallback. This choice replaces the browser-only recovery reference, which cannot help after device or storage loss. Neither a cumulative balance nor an absent record proves the outcome for an individual lot. No operator override, data retention rule or production grant is approved.

### Select a bin for a posted lot (#577)

In the non-Automation opt-in v1 proof, the receiver can choose an active stock
location from the scoped warehouse layout. Use the existing warehouse read
grant to discover the locations. The optional JSON `destination` contains
`warehouse_id` (the plan's pinned warehouse) and `location_id` (the bin).
Send it at preparation and echo it on confirmation; reopening returns the
bound choice. Omitting it on both calls preserves the existing unlocated
command and response. For example, on an issued line for 10 EA, prepare and
confirm 4 EA in bin A, then explicitly acknowledge that receipt and prepare
and confirm 6 EA in bin B. Issuance, preparation and retries do not post
additional stock. A different warehouse or unknown bin is absent in this
operation; an inactive bin cannot accept a new confirmation.

The warehouse fence serializes confirmation with layout edits, transfers and
stock counts. The same receipt transaction increments physical and held
stock in the selected bin, leaves free stock unchanged and advances the bin's
stock revision. The response retains that transaction's `bin_stock.before`
and `bin_stock.after` evidence; `before: null` means there was no recorded
balance for the exact item. The warehouse journal records a single positive
purchase receipt with its destination, receipt ID and plan ID. The receipt
response links those facts to the exact purchase order and line. Unlocated
and bin lots both consume the same line limit.
The existing receipt outbox and Procurement checkpoint keep their v1 shape.

This slice uses the legacy issued whole-EA waiting-plan line, including an
exact SKU and revision match. General purchasing, cross-warehouse receiving,
pack/fractional units, ownership/valuation changes and Automation are outside
the proof. The legacy production path can consume only its unlocated holds;
the receiving and journal views can show the full linked receipt allocation.
A release or consumption workflow for the bin-held quantities requires a
location-aware owner command.

No backfill is needed. Old receipts and line accumulators default to the
unlocated representation. Once a located intent exists, keep a compatible
Inventory binary for its confirmation and readback. Stop admitting new
located intents when rolling back the proof; retain the receipt, allocation,
layout, balance, journal and outbox records from the same backup point.
Do not reconstruct or relocate committed receipts during rollback.

### Procurement observes committed receipts

Procurement uses its existing scoped `procurement.purchase-order.read` visibility for the separate `GET /v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/receipt-status`. A local projection matches receipts to that exact immutable issued line and computes `open = ordered − sum(committed pieces)` over its verified contiguous per-line receipt sequence. It does not feed back into Inventory's command checks. `observed` means the quantities are as of `through_receipt_sequence` at `projected_at` (Procurement projection time), not a current balance or a claim of catch-up. A silent in-flight tail may make nonzero open too high, even when the broker consumer looks caught up. No verified fact yet, a known gap, or unresolved integrity/reconciliation trouble returns `unknown` with null balances, sequence and time. Unavailable local view storage is `503`; an unreadable view is not zero. A receipt source read never depends on the projection.

An authorized operator can reconcile a gap by comparing against Inventory's committed receipt/outbox records and replaying the unchanged owner envelopes. Rebuild from retained verified facts or a verified backup, preserving scoped deduplication and applied sequence. The bounded stream is not an archive; if a needed fact has expired, only a verified backup or owner-authorized recovery preserving the original identity can fill it. Otherwise keep the affected status unknown after a known gap. No new recovery API, ordinary receiver replay privilege, blind resend with new IDs, or ledger rewrites. Any later corrections must use separate authorized compensating movements/facts.

### Acceptance and activation

**End plates:** the original plan requests 20, reserves 8 and records 12 uncovered; issuance orders 12 and changes no stock. Before any receipt Procurement's projection is unknown (the ordered quantity is still 12). Post 6: Inventory's held quantity is 14, the receipt allocation is 6 and both line open and plan shortage are 6. After the fact is observed Procurement shows received 6/open 6; replay returns the same receipt with no additional effects. Post another 6 under a new ID: held 20, receipt allocation 12, line open and shortage 0, and Procurement eventually shows 12 received/open 0. The original snapshot still says reserved 8/uncovered 12, and the original shortage fact still has a buy row of 12. A thirteenth plate, an unissued line and a row that is no longer waiting are counterexamples, not stock movements.

Runtime proof still needs two competing receipts, changed retry intent, missing grants, receiver separation, cross-tenant and cross-organization denies, same-actor OIDC forwarding, source and broker outages, lost response with re-login and intent recovery, and out-of-order delivery without duplicate movement or allocation. Any operator gap-repair privilege needs separate review; it is not part of the ordinary receiver's durable retry. No new service, deployed grants, supplier transmission, receipt corrections or production acceptance are implied by these contracts.

The [hosted owner probe](https://github.com/erp4us-org/erp4us/actions/runs/46168424565/job/141051134478) passed with a separate, unpublished Inventory proof image and a dedicated synthetic realm. It signs in through Keycloak, exercises both owner APIs with the browser's credential, discards a committed confirmation response, signs in again and reopens the lot by line. It checks `8 → 14 → 20` held, `12 → 6 → 0` open, denial of a thirteenth plate, and the unchanged original material plan. The [browser-controls walkthrough](../../ui/tests/receipt-browser-walkthrough.ts) is the next acceptance check: it receives all five issued lines through the UI, including the recovery and denial cases for the two end-plate lots. It needs a different fresh warehouse from the owner probe. Neither proves the live Procurement broker projection.

The Rust CI job runs the Inventory persistence and application proofs with `python3 tests/integration/inventory_receipt.py`. The runner uses the pinned MongoDB image, starts one authenticated loopback fixture at a time, grants access only to its generated database, and stops the fixture afterward. It needs no Keycloak server or browser. For manual Inventory and Procurement proofs against an already running **dedicated disposable MongoDB replica set**, use a URI without a default database so each proof creates its own randomly named database. Never use a browser preview or an existing deployment:

```sh
export INVENTORY_RECEIPT_TEST_MONGO_URI='<dedicated replica-set URI>'
export PROCUREMENT_RECEIPT_TEST_MONGO_URI="$INVENTORY_RECEIPT_TEST_MONGO_URI"
cargo test --locked -p inventory mongo_competing_lots_and_rollback_keep_all_effects_atomic -- --ignored
cargo test --locked -p inventory mongo_recovers_the_same_lot_until_deliberately_advancing_the_current_intent -- --ignored
cargo test --locked -p inventory mongo_application_replays_before_contacting_the_owner -- --ignored
cargo test --locked -p procurement mongo_persists_gaps_replay_conflicts_and_bounded_continuation -- --ignored
```

Inventory checks concurrent admission and all-or-none rollback. Its recovery test reconnects a fresh MongoDB client, checks that concurrent preparation creates one intent and no physical effects, and confirms or replays that exact lot. It checks isolation from another actor and scope, and requires explicit acknowledgment before the second lot can be confirmed. The application proof connects the Inventory store and HTTP client: an owner outage blocks a new confirmation but does not block reopening or an exact authorized replay, and an absent local plan triggers no owner call. It uses a signed-token fixture, not the real Procurement deployment. Procurement checks gap and replay behavior after reopening the store, rejecting a conflicting lot without advancing the last verified prefix, and bounded continuation. None of these tests proves a deployed broker consumer, real provider grants, or browser recovery.

The hosted Rust job also runs `python3 tests/integration/receipt_transport.py`. It passes the actual Inventory-committed receipt envelopes to Procurement using `erp4us-messaging`, a disposable loopback JetStream instance, and a separate authenticated MongoDB fixture for each owner. It uses the existing image pins and removes only its own containers. For a manual run of the Rust tests, use a dedicated replica set and an **empty, disposable JetStream instance** with no credentials or external exposure; set the dynamic loopback ports explicitly. Never point it at the ERP stack or a shared broker:

```sh
export RECEIPT_TRANSPORT_TEST_MONGO_PORT='<loopback port>'
export RECEIPT_TRANSPORT_TEST_NATS_PORT='<loopback port>'
cargo test --locked -p inventory receipt_transport_publish_committed_inventory_outbox -- --ignored &&
  cargo test --locked -p procurement receipt_transport_observe_inventory_facts_and_exact_replay -- --ignored
```

The producer fixture first checks that failure to get a broker acknowledgment leaves the fact pending. It then delivers the two unchanged committed lots in reverse receipt order and only marks each fact published after acknowledgment. The consumer fixture reopens its store during the gap, applies the contiguous prefix, and checks that an exact-body broker replay creates no second effect. It deletes only the marked test stream on success. Stop the disposable stack afterward. This does not prove deployed broker principals, automatic relay lifecycle, cross-service OIDC, or operator authority.

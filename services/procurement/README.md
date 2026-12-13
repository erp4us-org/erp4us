# Procurement: manual drafts and material-plan proposals

For [SC-05 / PUR-001](../../docs/requirements/catalog/PUR.yaml), Procurement uses Inventory's material plan to draft a recommendation for missing buy components. For example, if Inventory needs ten motors and can reserve six, the draft recommends buying four. A plan with no positive buy shortages produces no draft. An authorized editor may explicitly select a supplier and save exact EUR terms for those four motors; the proposal stays a draft. Saving terms cannot approve purchases, contact suppliers, commit spend, issue orders or receive stock.

## Runtime

`compose.procurement.yaml` extends the local database and delivery overlays. The one-shot initializer creates the `procurement_app` MongoDB user scoped to the `procurement` database. The API binds to loopback on `ERP4US_PROCUREMENT_PORT` (8094 by default). The runtime roles are:

- `serve`: [read a draft, manage its non-binding terms, and record optional budget approval stages](../../contracts/openapi/procurement-v1.yaml). The identity policy must grant `procurement.proposal.read` for reads; terms writes require both `procurement.proposal.terms.write` and `master-data.partner.read` in the verified scope.
- `provision-consumer`: the operator command gets or creates only `procurement-material-plans-v1` on the existing `ERP4US_BUSINESS_EVENTS_V1` stream and refuses a mismatching configuration. It is run separately from the worker.
- `consume`: uses the restricted `procurement_inventory` broker login to attach to that exact tenant-filtered pull durable, with reply inbox `_INBOX.procurement-inventory`. It does not carry operator credentials or manage the stream.

Procurement uses the pinned SDK for required environment values, bounded MongoDB
client initialization and JSON tracing for named roles. The trusted no-argument
stdin fixture still emits only its JSON result on stdout and waits for driver
cleanup. The HTTP API retains its operation deadlines and semaphore: a timed-out
MongoDB operation keeps its slot until the driver finishes.

Production-code owner reads use the SDK's scoped HTTP transport: suppliers,
exact Article SKU/name and purchase-rule/unit-role evidence go to
`master-data:8080`; opt-in receipt timing goes to `inventory:8093`. These are
deployment-selected internal DNS destinations, never request inputs. Each GET
forwards the original bearer and verified tenant and organization, without
redirects or transport retries. It reads a body only on `200` and requires
`application/json` and `no-store`. The three-second exchange cap is separate
from the supplier batch deadline and the earlier receipt deadline that leaves
time to return Procurement's own commitment evidence.

The supplier projection reuses the SDK partner path and role values. The full
SDK Partner and Article DTOs do not enforce Procurement's canonical UUID
decoding; Procurement keeps its narrow projections, including the bounded
exact-name `matches`/`hasMore` result. The SDK has no equivalent Article
purchase-pack/unit-roles or Inventory receipt-timing DTO at this pin. Receipt
timing remains subject to Procurement's scope, issued-line, quantity and
posting/acceptance provenance checks. The separate loopback-only exact-plan
allocation proof still uses its configured test port and two independently
authorized headers; the SDK peer only supports one bearer and fixed scope
headers. Durable plan and receipt consumers already use the messaging SDK.

The worker verifies the exact tenant subject, organization, producer, actor identity, correlation and causation, and the protocol and schema versions before writing a draft. These checks complement the broker's producer subject grants; the source header alone is not authentication. The worker saves draft and inbox receipt in one majority-acknowledged local transaction before acknowledging the delivery. `procurement.material_plan_drafts` uses a unique tenant/organization/plan key; `procurement.material_plan_inbox` uses a unique tenant/organization/message key. Identical broker replay and identical snapshots under new message IDs keep the original proposal ID and quantities, even if buy rows arrive in a different order. Rows are sorted by SKU, then revision (null first).

Invalid or out-of-scope events and conflicting snapshots go to `procurement.material_plan_quarantine`. Transient transaction failures get four delayed retries; after the final attempt only quarantine persistence is retried. The quarantine stores broker stream/sequence, reason, delivery count and creation metadata, not the message body. The worker waits for MongoDB to resolve the current effect before reading another delivery or deciding whether to quarantine it. It uses bounded best-effort progress notifications, not an exclusive distributed lock. The worker terminates delivery only after a majority read confirms the quarantine reference. Retain the data and durable while rolling back by stopping the API and worker; no legacy documents require migration.

## Preview a manual purchase

`POST /v1/procurement/manual-draft-preview` takes explicit `origin: "manual"`, client-generated draft and command IDs, and one input. It accepts the bounded English and German purchase phrases in the [v1 contract](../../contracts/openapi/procurement-v1.yaml), a typed exact name or SKU with a whole-piece quantity, or explicit `free_text` with a description and quantity. These paths require no AI. The preview accepts 1–999999 pieces and returns the quantity as an exact EA string.

The route requires `procurement.manual-draft.write`. Article lookup also requires `master-data.article.read`: Procurement forwards the caller’s bearer and verified scope to Master Data. A unique match is evidence for review; a missing or ambiguous match returns no command. For ambiguity, select an exact SKU and preview it again. A denial or owner outage returns an error. When explicitly selected, free text is identified as unverified and works without the Article owner.

Review the non-binding proposal before separately posting its `command` to `/v1/procurement/manual-drafts/{draft_id}`. The Article evidence is not a stored reference; the proposed line carries the description, quantity and unit. Supplier and price are missing. The preview does not resolve a machine, check stock or a BOM, consult suppliers, reserve IDs, or save anything. This additive route requires no migration, deployment change, or new grant. Removing it on rollback does not affect drafts saved via the existing endpoint.

## Review a pasted supplier confirmation

On an issued purchase batch, a buyer with `procurement.purchase-order.read` can send `{"text":"…"}` to `POST /v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/confirmation-preview`. Use the supplier code and the purchase order and line UUIDs shown by the authorized purchase batch read. For example, paste:

```text
Supplier: SUP-1042
Purchase order: 00000000-0000-4000-8000-000000000101
Line: 00000000-0000-4000-8000-000000000102
Quantity: 20 EA
Delivery date: 2027-03-17
```

The [v1 contract](../../contracts/openapi/procurement-v1.yaml) defines this bounded format. Review the proposed quantity and date against the numbered lines of the original paste. A match shows the issued line, historical supplier and ordered quantity, and flags a quantity difference. Check any missing, invalid, duplicate or unrecognized lines against the source before relying on the proposal. For example, `Delivery date: as agreed` cannot establish a date. The preview does not compare the proposed date with requested or previously confirmed dates. The plan selects the batch; neither the text nor a guessed ID can extend the verified scope. A matching code identifies the issued supplier snapshot, not the sender.

The preview paste and result are not retained, and the endpoint neither produces an executable command nor contacts suppliers or other services. The same text against the same batch produces the same proposal without a model.

## Apply a reviewed supplier confirmation date

For [#241](https://github.com/erp4us-org/erp4us/issues/241), read `GET .../by-plan/{plan_id}/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/supplier-confirmation` with `procurement.purchase-order.read`. It gives the current confirmed date and line confirmation revision (`0` and a null date before the first confirmation). The v1 response always returns `null` for the requested date.

After review, explicitly `POST` to the same path with an independently granted `procurement.purchase-order.confirmation.write` in that tenant and organization. Include a fresh `command_id`, the reviewed `expected_revision`, `supplier_id`, `supplier_code`, `confirmed_pieces`, `confirmed_delivery_date` and the reviewed `source_excerpt`. All five labeled lines must be present once and match the typed values and issued line. Keep quantity differences in review. The persisted excerpt is attributable to the verified buyer and is not proof of the sender's identity.

Procurement appends one revision containing the exact command, actor, recording time and previous and new dates. Issued prices, quantities and original source facts remain unchanged. No downstream state is written. If the result is uncertain, repeat the exact command with the same ID; the original actor receives the original result, even after a later confirmation. On a stale revision, read and review again before submitting a fresh command.

Startup creates scoped unique revision and command indexes on `procurement.supplier_confirmation_revisions`. Existing batches need no backfill. Retain the collection with the issued batches in Procurement backups to preserve both history and replay. Rolling back the API removes the new read and command; retain the collection for re-upgrade.

For a material shortage, use `GET .../by-plan/{plan_id}/purchase-orders/expected-supply?sku=NM-ENDPLATE` with the same purchase-order read grant. The [evidence guide](../../docs/development/frozen-material-shortages.md#check-purchase-evidence-for-a-shortage) explains the issuance and confirmed dates the owner can verify and why the remaining balance is unavailable.

### Original requested delivery date

For the [buyer review in #139](https://github.com/erp4us-org/erp4us/issues/139), a supplier's confirmation of 17 March 2027 is five calendar days later only if the same issued line has a recorded buyer request for 12 March. The buyer can record `requested_delivery_date: "2027-03-12"` on that exact planned terms row. This is a calendar date with no time or zone. Omission retains that row's request and original actor/revision, or leaves the request unknown if it has never been recorded. Explicit `null` is rejected. An exact retry must preserve whether a date was supplied as well as its value, independent of later edits.

The existing approval flow is bound to the saved terms revision, including date-only edits. After approval, issuance freezes the request together with the verified actor and terms revision that recorded it. Supplier confirmation changes only its own dated record. Inventory handoff and independent manual drafts do not supply this date. A date claimed in a supplier paste is unrecognized input. Never infer the buyer's request from confirmation, order creation, expected-supply evidence or a customer's promised date.

Existing records without this optional data remain unknown. No migration or backfill is required; retain the terms revisions and batches in Procurement backups. If rolling back past the date-aware terms writer, pause terms and issuance writes until a date-aware version is restored: older writers cannot carry the field into new revisions or copy it on issuance.

### UI handoff: supplier confirmation review v2

The [v2 contract](../../contracts/openapi/procurement-v2.yaml) offers these confirmation review operations under `/v2/procurement/proposals/by-plan/{plan_id}/purchase-orders`, both with `procurement.purchase-order.read` in the verified scope:

- The direct form can `GET /{purchase_order_id}/lines/{purchase_line_id}/supplier-confirmation`. It returns `revision`, `confirmed_delivery_date` and `requested_delivery`. A known request is `{"date":"2027-03-12","actor_id":"…","terms_revision":1}`. The actor and revision identify where the buyer recorded the date; omission on later edits can carry it into a newer approved revision. `requested_delivery: null` means unknown. A stored mismatch with the approved issuance evidence returns `503` rather than a date or an unknown value.
- The paste review can `POST /confirmation-preview` with the same `{"text":"…"}` input as v1. The response wraps the unchanged extraction and resolution in `review`, including numbered source lines and `review.extracted.proposed_delivery_date`. `current_confirmation` is the GET representation for an exact supplier/order/line match, or `null` when references do not match or are incomplete. Repeated previews can see newer confirmation revisions. The paste and its result are not saved.

Show the requested, current and proposed dates separately. Compare the proposed date with the requested date only when both are known for the exact line. Subtract the requested date from the proposed date as calendar dates, without parsing either into a local time or UTC instant: 12 March to 17 March 2027 is five calendar days later. Positive means later, zero the same date, negative earlier. Keep the buyer's terms provenance separate from the paste evidence; keep quantity discrepancies and invalid or ambiguous input in review.

After explicit confirmation, the existing v1 apply operation still takes the reviewed `revision` as `expected_revision`. On `409` for a stale revision, refresh and review again. There is no v2 apply or grant change. V1 clients retain their original responses and exact replay behavior. If v2 is unavailable or rolled back, clients can use v1 with the requested date shown as unknown. Keep the existing issuance and confirmation records; rolling back this read-only slice requires no data changes. UI adoption remains a separate follow-up under [#269](https://github.com/erp4us-org/erp4us/issues/269).

### Delivery reliability evidence for one issued line

For [#333](https://github.com/erp4us-org/erp4us/issues/333), a buyer can open
[`GET /v2/procurement/proposals/by-plan/{plan_id}/purchase-orders/{purchase_order_id}/lines/{purchase_line_id}/delivery-reliability`](../../contracts/openapi/procurement-v2.yaml)
with the existing scoped `procurement.purchase-order.read` grant. The response
shows the immutable issued line and its approved buyer request, separately from
the original (revision 1) and latest buyer-reviewed supplier confirmations.
Confirmation applies to the whole ordered line in EA. The actor, command ID and
recording time identify the saved revision. The recording time is neither the
supplier's promise time nor a goods-receipt time. A later date or correction
does not replace the first recorded baseline. Before any confirmation both
confirmation fields are null; if a later record exists but revision 1 is missing
or invalid, the read fails with `503`.

Assessment version 1 reports `unknown` with two missing sources:

- `accepted_receipt_timeline_at_cutoff`: the opt-in [Inventory timing read](../inventory/README.md#purchase-receipt-timing)
  provides per-lot ERP posting times and receiver-attested physical acceptance
  instants where available. Its completeness applies to one committed posting
  snapshot. Late recording, legacy lots with unknown acceptance time, and the
  lack of authoritative reversal and correction history mean it cannot attest
  completeness at a past cutoff. Allocation, stock holds and synthetic closure
  or cancellation attestations cannot supply the missing evidence.
- `business_date_cutoff`: the recorded supplier commitment is a calendar date;
  neither contract supplies an applicable business timezone or the rule turning
  that date into an acceptance deadline. Inventory's observation time is when
  the read completed, not an as-of watermark.

For example, against 10 EA promised for Friday, 6 EA accepted Friday and 4 EA
Monday would mean 6 EA on time and a line **not** delivered in full on time if
those dates and quantities were authoritative. A snapshot of 10 EA cannot
distinguish that case from 10 EA accepted Friday. Before the deadline a line
could be not yet due; after it, overdue-open requires complete evidence at
the cutoff and an authoritative open lifecycle state (see [#257](https://github.com/erp4us-org/erp4us/issues/257)).
The v2.1 read keeps all these cases unknown, rejects a caller-supplied cutoff
and reads only Procurement.

#### Observe reconciled Inventory timing (v2.2 opt-in)

Set `ERP4US_PROCUREMENT_RECEIPT_TIMING_PROOF=1` on the Procurement API in the
isolated Preview to enable `GET …/delivery-reliability/receipt-timing`. It
returns the unchanged v2.1 result as `commitment_evidence`, plus `receipt_timing`
only when Procurement verifies the Inventory owner response. The buyer needs
`procurement.purchase-order.read`; to see receipt evidence the same caller and
scope also need `inventory.purchase-receipt.read` and
`procurement.purchase-order.receipt-source.read`, with the existing separation
of duties enforced when Inventory rechecks Procurement issuance. No grants are
added to the Preview roles. Inventory must run its opt-in receiving proof at
the fixed internal `inventory:8093` peer; credentials and scope are forwarded
only to that peer. The endpoint accepts no query parameters.

The observation must fall between the start and end of the bounded owner read
(synchronized owner clocks required). Procurement verifies exact tenant and
organization, Sales and purchase references, plan, SKU, revision, unit,
complete posting history, unique receipt IDs, contiguous posting sequence and
whole-EA quantities summing to the checkpoint without exceeding issuance.
The owner source, correction support and completeness flags must agree with
the facts. `receipt_timing: null` means that no validated snapshot is
available, including for denied, stale, inconsistent, missing or over-limit
evidence. The full result contains at most 50 lots. A legacy lot keeps its
verified posting evidence with `effective_accepted_at: null`. An attested
empty posting history does not prove that no goods were physically accepted.
Each lot is attributable to its Inventory receipt ID and attestation source;
the Inventory timing contract does not expose the receiving actor's identity.

For 10 EA first promised Friday, the snapshot can show 6 EA physically
accepted Friday and 4 EA Monday, even when both were posted after Monday or
posted in the opposite order. The latest confirmation remains separate. The
owner's `observed_at` and sequence describe the posting snapshot, not
historical coverage. The historical assessment remains `unknown`; see the
[proposed cutoff and completeness policy](../../docs/rfc/procurement-delivery-cutoff.md).
Disable the flag to remove the joined route. No data migration is needed
and existing v2.1 consumers can continue to use their current route.

#### Explain one observed delivery (v2.3 opt-in)

Set `ERP4US_PROCUREMENT_DELIVERY_EXPLANATION_PROOF=1` on the isolated
Procurement API to enable `GET …/delivery-reliability/explanation?business_zone=Europe/Berlin`.
The [line explanation guide](../../docs/development/purchase-delivery-assessment.md)
shows the existing grants, receipt and commitment provenance, and examples of
observed quantity ratios against the original promise. The observation cutoff
comes from the validated Inventory checkpoint. The proposed local end-of-day
boundary applies only to this explanation. Disable the flag to remove the route.

## Save and reopen a manual purchase draft

The [manual purchase slice](https://github.com/erp4us-org/erp4us/issues/228) lets a buyer save a single line, such as a one-off calibration service, without Inventory, a material plan, a BOM or a catalog item. Use `POST /v1/procurement/manual-drafts/{draft_id}` with a client-generated UUID and `expected_revision: 0` to start. Send a new `command_id` and the current revision to replace the line. `GET` on the same path reopens the latest revision. This is an additive change to the [v1 Procurement HTTP contract](../../contracts/openapi/procurement-v1.yaml).

Operators grant `procurement.manual-draft.write` and `procurement.manual-draft.read` independently per verified tenant and organization. Saving a supplier also requires `master-data.partner.read`; Procurement delegates verification to the same scoped Master Data HTTP lookup as planned terms. Reads and authorized replays return the original supplier snapshot, even during a Master Data outage. Replays require the original actor, draft ID, command ID, expected revision and line. If the save outcome is uncertain, repeat the same command.

The response lists missing quantity, unit, supplier and price. Quantity is an exact decimal and the optional EUR unit price is exact to cents. A buyer-entered unit does not identify an Inventory unit. The source is an optional quote reference or HTTP(S) URL kept as supplied and never dereferenced; do not include secrets in either. Procurement accepts no cost target because there is no scoped owner lookup for attribution in this slice. Even with all details present, the result stays `draft` and cannot enter approval, issuance, receiving or payment.

The API creates scoped unique revision and command indexes at startup on `procurement.manual_purchase_draft_revisions`. Each majority-acknowledged insert contains one revision and its command identity together. No backfill or new broker subjects are required. Retain the collection, including prior revisions, with the Procurement backup to preserve replay protection. On rollback, stop the newer API and retain the collection; earlier versions do not serve this route.

## Save non-binding purchase terms

GET `.../by-plan/{plan_id}/terms` returns `404` until there is a saved revision. POST a fresh command ID, `expected_revision: 0` for the first save (otherwise the current revision), and one supplier ID and canonical exact EUR unit price per shortage row. The SKU and revision must match exactly, including explicit `null` for an unrevisioned row. Quantities and units come only from the immutable proposal. For example, four motors at `"12.34"` produce `"49.36"`; a price of `"12.345"` or an attempt to change the quantity is rejected. Responses always show `draft` and retain only supplier ID, code and name as a historical snapshot.

New edits use the existing local Compose Master Data owner at `http://master-data:8080/v1/partners/{id}`. Procurement forwards the verified actor bearer and scope; Master Data rechecks its own grant and scope. A missing partner, a foreign partner or a customer-only partner is not a valid supplier. Lookups share a three-second deadline, do not follow redirects, and never log request or response payloads. The draft and saved terms remain readable even when Master Data is offline.

The API creates two scoped unique indexes at startup on `procurement.purchase_terms_revisions`, by plan and revision, and by plan and command ID. A majority-acknowledged local transaction records the actor, time, command and immutable response. A repeat with the same intent, even with rows reordered, returns the original snapshot with `200` without another supplier lookup. A new edit returns `201`, while stale revisions or a changed saved command return `409`. On an uncertain outcome, retry with the same command body and ID. There are no cross-service writes or new events.

### Review the saved buyer request before approval

Use [`GET /v2/procurement/proposals/by-plan/{plan_id}/terms`](../../contracts/openapi/procurement-v2.yaml) with the same scoped `procurement.proposal.read` grant as v1. The response retains the saved revision, exact shortage rows, supplier snapshots and prices. Each SKU and material revision has `requested_delivery: null` if no date was recorded, or `{"date":"2027-03-12","actor_id":"…","terms_revision":3}`. The source revision and actor identify the explicit recording, even when a later edit has carried the date forward. An unrevisioned SKU row and a revisioned row for the same SKU are distinct.

Procurement checks the saved rows against the immutable proposal, and a carried request against both the preceding revision and the revision that recorded it, in the same scoped database snapshot. Missing or contradictory evidence returns `503` for the whole read. `404` means no saved terms in the authorized scope. To recheck a reviewed revision, pass `?expected_revision=4`; a newer saved revision gives `409`.

Use the returned top-level `revision` as `expected_revision` on a separate v1 POST containing all exact lines. Omit the date on untouched lines to preserve each request and its provenance. On `409`, reload and review the current snapshot before saving again. The saved terms remain readable after issuance, but issuance freezes new edits. A successful read or save does not approve or issue anything. V1 responses and grants retain their existing contract. This v2 GET requires no migration; if rolled back or unavailable, clients can still show the v1 terms but must treat date evidence as unavailable and disable the date editor.

## Opt in to budget approval stages

Mount an explicitly reviewed [policy file](../../contracts/schemas/procurement-budget-policy-v1.json) through `compose.procurement-approvals.yaml`. The base configuration has no default and permits no approval if the policy is absent. A stage decision requires both proposal read and the exact `procurement.approval.<stage_key>` grant. The terms editor cannot approve that revision; if configured, approving actors must also be different across stages. Decisions use the same scoped local write guard as terms edits and bind to the original terms and policy. They are not purchase orders or budget reservations.

The new collections require no backfill. Disable the opt-in to hide approval state without deleting saved terms or decisions. When rolling back the service version, stop the newer API before starting an older writer; do not mix writers that do and do not enforce the same guard. Retain the data for review and replay.

## Legacy stdin adapter

For the original stock-shortage fixture (`procurement` with no arguments), run the demonstration from the repository root:

```sh
cargo build --locked -p procurement
python3 tests/integration/procurement.py
```

The test starts a disposable replica set and drives separate processes through their stdin/stdout contracts. The [shortage fixture](../../contracts/fixtures/stock-shortage-v1.json) stands in for a future Inventory event; it is not a broker envelope or a published event from Inventory. The adapter accepts [shortage snapshots](../../contracts/schemas/stock-shortage-v1.json) and [buyer lookups](../../contracts/schemas/get-draft-proposal-v1.json) by shortage ID. Successful JSON output is a draft object (`proposalId`, `status: "draft"`, `shortageId`, `orderId`, `lineId`, `articleId`, `unit`, `quantity`) or `null` when no draft is found or no units are missing. A zero shortage neither creates nor withdraws a draft.

Use a dedicated MongoDB account for the `procurement` database. Set `PROCUREMENT_MONGO_URI`, `PROCUREMENT_TENANT_ID`, and `PROCUREMENT_ORGANIZATION_ID` in the trusted process environment. Scope is not read from the payload. This fixture adapter has no network listener; it is for trusted local operators, not direct buyer or broker access. Build the runnable image with `docker build -f services/procurement/Dockerfile .`.

`procurement.drafts` stores the initial snapshot and creation metadata. The retry key for this operation is `(tenant ID, organization ID, shortage ID)`. The key and draft are inserted atomically in one MongoDB document. If an operator loses the response to a positive shortage, retrying the same typed snapshot returns the original proposal; retrying with a different positive quantity under that key returns a conflict. An independent tenant or organization can reuse the shortage ID without reading or changing the first draft.

The fixture has no expiry or pruning: replay protection holds while the draft is retained. It does not define a production retry window or actor-level authorization; those are separate decisions for [INT-003](../../docs/requirements/catalog/INT.yaml). Revisions, withdrawal, supplier selection and purchasing approval remain out of scope. Roll back by stopping the adapter and retaining the database; no existing service collections are migrated.

## NovaMotion Automation handoff proof

The [disposable owner test](../../tests/integration/novamotion_sales_admission.py)
stops the legacy relay and worker after their acknowledgement, then uses the
[test overlay](../../tests/integration/compose.novamotion-v2.yaml) with
`ERP4US_PROCUREMENT_AUTOMATION_PROOF=1` for `provision-consumer` and `consume`.
The existing tenant-wide `procurement-material-plans-v1` durable and relay
publisher ACL are reused. Use this mode only on the exclusive disposable
broker; never run it alongside another organization's worker on that durable.

The existing [v1 event](../../contracts/schemas/nats-inventory-material-plan-netted-v1.json)
has no warehouse field. Inventory restricts both staging and publication to
the seeded Automation warehouse; Procurement persists the matching fixed
warehouse binding in the draft alongside the scoped order, line, plan and
original event ID. The worker validates the Inventory producer, user actor,
Automation scope and exact buy row. The existing inbox and draft transaction
acks an identical replay and quarantines conflicting facts. The v1 proposal
read keeps its existing response shape.

For `NM2-AUT-00001`, the scoped catalog maps `NM2-AUT-SF-00001` for
`NM2-AUT-SUPPLIER` to the required Article. Procurement's seeded
`NM2-AUT-Q-00001` is a separate non-binding draft for 12 EA. In the rehearsal,
the Automation buyer opens the actual proposal and explicitly supplies the
synthetic quote `SYNTHETIC-AUTOMATION-SHORTAGE-4EA` at EUR 237.25 per EA,
EUR 949.00 for 4 EA. The buyer reviews and saves the configured-unit quote,
saves the matching non-binding terms, then selects the saved quote on the
actual buy row. The second terms revision freezes the quote reference,
supplier, configured units and price evidence. The proposal keeps its original
order, line and plan. These are test buyer inputs; a real quote would require
confirmation from the supplier for the actual quantity.

The rehearsal checks that wrong quantities, suppliers, scopes and stale
evidence cannot create a selection. After advancing the Article unit-role
revision to exercise the stale check, the buyer reviews and saves a fresh
quote for the same terms with the current unit-role evidence. Reselection
creates terms revision 3 and preserves revisions 1 and 2.

The [disposable synthetic Automation policy](../../tests/integration/fixtures/disposable-automation-budget-policy-v1.json)
uses the existing [v1 budget policy schema](../../contracts/schemas/procurement-budget-policy-v1.json)
and the reviewed demo fixture's two-stage structure. It has its own policy
ID and Automation organization scope. The EUR 0.00 department and EUR 900.00
budget thresholds are test values chosen to exercise both stages at EUR
949.00. They express no customer or production policy.

The [owner rehearsal](../../tests/integration/novamotion_sales_admission.py)
checks that the legacy policy fails closed for Automation, then temporarily
mounts the synthetic policy via `ERP4US_PROCUREMENT_BUDGET_POLICY_FILE` and
`compose.procurement-approvals.yaml`. Two distinct simulated approvers record
decisions through the real v1 owner commands on revision 3, and a separate
simulated issuer explicitly issues the one 4 EA purchase. The rehearsal checks
wrong roles, scopes and revisions, the frozen quote and order/line/plan
references, exact replay after restart and no duplicate order. It restores
the legacy policy and checks that issued history remains scoped and readable.
This exercise records no supplier communication.

For [#453](https://github.com/erp4us-org/erp4us/issues/453), the rehearsal reads
`GET /v1/procurement/proposals/by-plan/{plan_id}/purchase-orders/receipt-source`
as a separate, scoped synthetic reader. It checks the immutable order and
line IDs and 4 EA against the actual plan, including restart and restoration
of the legacy policy. The receiver-source grant does not allow reading the
commercial batch. The purchase reader's expected-supply view keeps the
outstanding quantity unavailable; the confirmation lookup rejects an unknown
line. Before any lot is posted, the Inventory fixture checks 2 EA physical,
2 held and 0 free, with only the opening movement.

The [additional receipt overlay](../../tests/integration/compose.automation-receipts.yaml)
enables `ERP4US_PROCUREMENT_AUTOMATION_RECEIPTS=1` for the exact Automation
tenant and organization. It provisions the dedicated v1 durable, runs the
receipt worker with its own pull/ack principal, and mounts `receipt-status`
with the existing `procurement.purchase-order.read` grant. The worker matches
the persisted plan/warehouse provenance and exact immutable issued line,
then records the receipt inbox and contiguous observation before acknowledgement.
The isolated transport proof separately exercises out-of-order delivery,
conflicts and replay. No observation or a known gap yields `unknown`; an
observed quantity is only as of its recorded sequence.

The owner rehearsal posts 1 and 3 EA on the existing Inventory commands, and
checks the partial 1 received / 3 open observation and final 4 received /
0 open after restart and replay. The seeded 12 EA draft and unrelated legacy
order stay separate. To roll back, stop the receipt relay and worker and remove
the opt-in; the additive observation collections and committed owner records
can be retained. No exact-v2 path is activated.

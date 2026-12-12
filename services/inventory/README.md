# Inventory: reserve a confirmed line

The local fixture adapter accepts one [confirmed stock line](../../contracts/fixtures/confirmed-stock-line-v1.json) on stdin. It implements the approved SC-05 partial allocation in [INV-001](../../docs/requirements/catalog/INV.yaml): ten EA requested, six available, four expected → six reserved and four outstanding. Expected receipts are never eligible. A reservation is neither permission to ship nor a purchase commitment.

Run from the repository root with Rust and Docker:

```sh
cargo build --locked -p inventory
python3 tests/integration/inventory.py
```

The example starts an isolated, disposable MongoDB replica set, provisions an Inventory-only account, seeds eligible stock and launches a fresh Inventory process for each confirmation. It also runs two competing orders against the same six units. No existing database or Sales service is needed.

**Fixture interface.** With no arguments, the one-shot executable reads a [v1 fixture](../../contracts/schemas/confirmed-stock-line-v1.json), prints `{"reserved":6,"outstanding":4}` after commit and exits. Quantities in this slice are positive whole pieces (`EA`). Only the local operator supplies `INVENTORY_MONGO_URI`, `INVENTORY_TENANT_ID` and `INVENTORY_ORGANIZATION_ID`; do not expose this fixture runner as a public ingress. Build the standalone image with `docker build -f services/inventory/Dockerfile .`.

**Persistence v1.** Inventory owns `inventory.balances` (available pieces by scope/warehouse/article/unit) and `inventory.reservations` (original allocation by scope/order/line). Compound document `_id`s enforce uniqueness. A replica-set transaction commits the decrement and reservation together. Repeating the same line returns the current allocation, even if availability has changed; a different item, warehouse or quantity under the same line key is rejected. A missing balance has zero eligible pieces. Stop the runner to roll back the adapter; retain its database to preserve allocations. Receipt processing and shortage publication are later slices.

**Cancel an existing line.** Submit the [cancellation fixture](../../contracts/fixtures/cancel-stock-line-v1.json) in the same trusted scope. Inventory derives the release from its own reservation: for ten requested and six reserved it returns `{"released":6}`, restores six available pieces and closes four outstanding. The original amounts, time and actor are retained in a cancellation record on the line. Retrying returns `{"released":0}`; retrying the original confirmation reports zero reserved and zero outstanding. Unknown lines are rejected rather than acknowledged, so the caller can retry out-of-order delivery after confirmation. No supplier commitment changes.

**Preview runtime.** [`compose.inventory.yaml`](../../compose.inventory.yaml) adds an Inventory-only MongoDB account, a read API and a separately deployed, tenant-filtered NATS consumer for the [Sales order confirmation](../../contracts/schemas/nats-sales-order-confirmed-v1.json). An explicit seed registers the two scoped catalog SKU/revision pairs in the preview finished-goods warehouse. `NM-1000` starts at zero and `NM-2000` at six, with an opening stock movement for the latter. Seed retries preserve existing availability. The `articleId` fixture keys and live catalog SKU/revision keys are distinct; neither crosses into another service's DB. The consumer persists its inbox alongside the reservation and eligible-stock decrement before acknowledging JetStream. Invalid messages store a quarantine reference without their bodies; an unknown stock mapping is retried before quarantine. The preview does not yet expose quarantine repair, a public receipt/cancellation API, or purchasing events.

For `serve`, `/health/live` stays independent of dependencies. `/health/ready`
gives MongoDB one second to answer a fresh ping and returns `503` on failure.
This proves MongoDB responsiveness only; indexes and business prerequisites are
checked by their owner operations. Neither Sales nor NATS is required for this
HTTP health check. SIGINT and SIGTERM stop ingress and drain the HTTP server;
the service then waits up to five seconds for MongoDB cleanup. Named-role logs
are emitted as JSON on stderr.

**Material plan.** The scoped [planning API](../../contracts/openapi/inventory-v1.yaml) resolves the pinned Manufacturing tree and nets it against the warehouse in the recorded reservation. The explicit seed also records component opening stock, with positive changes recorded as opening movements. The plan, verified structure snapshot and component allocations are recorded in one local transaction. Available subassemblies suppress the corresponding child needs; overlapping branches share the remaining stock. The plan supports at most 256 component nodes up to 16 assembly levels and positive whole pieces with an aggregate ceiling of 1,000,000 per row. Partial and fully covered results are both valid. A missing configured component is an error, not a zero-stock assumption. Releasing a stored plan and replanning are not implemented; the trusted cancellation fixture rejects a line with an active material plan rather than orphaning its holds.

**Procurement handoff.** An explicitly authorized command captures positive leaf shortages in one [versioned event](../../contracts/schemas/nats-inventory-material-plan-netted-v1.json) on the stored plan. The separate NATS relay marks it published only after a broker acknowledgement. Procurement alone records its proposal. There is no supplier selection, purchase approval or order issuance in this handoff.

**Opt-in shortage notification producer.** For a new, frozen legacy-v1 plan with
uncovered material rows, Inventory can commit one scoped [SDK business alert](https://github.com/erp4us-org/erp4us-sdk/blob/d58b111ec1472ccab4fb699af68789bdf0b74dc9/crates/erp4us-notifications/README.md#first-backend-integration-inventory-shortage)
in the existing plan transaction. It uses `inventory.material-shortage` (warning),
`material-plan` with ordered IDs `[orderId, lineId, planId]`, and one
`uncovered-materials` count (1–256 distinct leaf rows with positive shortage).
The deduplication key is the plan ID; the timestamp is the frozen plan's
creation time. Where the scoped Sales confirmation inbox is present, use its
correlation and confirmation message ID; historical reservations without the
inbox evidence start a new correlation. The alert links historical netting
evidence; it does not report current stock or start purchasing.

On the regular Inventory `serve` role, set `INVENTORY_SHORTAGE_NOTIFICATION_ACTOR_ID`
to the configured service actor UUID and use `INVENTORY_TENANT_ID` and
`INVENTORY_ORGANIZATION_ID` for its one authorized scope. This applies only to
new legacy-v1 plans in that scope; existing plans are not backfilled. Run the
separate `relay-shortage-notifications` Inventory role with the same scope,
actor and Inventory database; give only that role its `NATS_URL` and dedicated
`NATS_PASSWORD` for `inventory_shortage_relay`. The exact publish subject is
`v1.business.<tenant>.inventory.event.notification.raised.v1` on
`ERP4US_BUSINESS_EVENTS_V1` (protocol and schema `1.0.0` only). Use a separately
reviewed grant for that subject and `_INBOX.inventory_shortage_relay.>` for
PubAck replies; the procurement handoff grant does not cover it. Run one
relay for the scope. It retains pending state on failure or timeout and retries
the same envelope with bounded backoff, marking publication only after the
broker confirms it. Broker deduplication is time-bounded; consumers must
deduplicate by scoped occurrence and message identity. HTTP health and plan
readback remain independent of broker connectivity.

No default deployment provisions the grant, stream subject, or an authorized
notification projection. Review retention and isolate organization access
before enabling the publisher. A future receiving owner must persist
deduplication and handle replay, and recheck both `inventory.material-plan.read`
and `manufacturing.plan.read` before showing the alert or its link. Stop the
relay and remove the opt-in from `serve` to roll back; retained plan/outbox
records are readable and do not require a migration.

**Warehouse configuration and stock.** The [warehouse API guide](warehouses-v1.md) covers scoped layout administration, stock evidence, a scope-wide stock directory, free stock placement, location transfers within and between warehouses, compensating reversals and the movement journal.

## Admit a confirmed Sales line to located stock

A warehouse operator can select one configured, active warehouse for a confirmed
whole-EA Sales v1 line and see exactly how much stock was committed there. The
operation uses the existing Sales read API and Inventory's located balances, and
does not depend on NovaMotion's Automation proof configuration.

1. Configure `INVENTORY_SALES_ADMISSION_PEER` on the standard Inventory `serve`
   process with the trusted Sales HTTP `host:port` (for example `sales:8092` on an
   isolated development service network). Both owners must accept the same
   verified caller identity in the requested tenant and organization. Inventory
   forwards the bearer only to that peer. Leave the setting unset when there is
   no trusted connection; new admissions then return `503`.
2. Read `GET /v1/sales/orders/{order_id}` to obtain the confirmed order revision
   and line ID. Read `GET /v1/inventory/warehouses/{warehouse_id}` for the layout
   revision. Call the [admission API](../../contracts/openapi/inventory-v1.yaml)
   with the same bearer and `X-Erp4us-Tenant` and `X-Erp4us-Organization` headers:

   ```http
   PUT /v1/inventory/order-admissions/{order_id}/{line_id}
   Content-Type: application/json

   {
     "warehouse_id": "57838b89-de8b-4249-a267-3f1322910181",
     "expected_warehouse_revision": 3,
     "expected_order_revision": 2
   }
   ```

3. Use `inventory.warehouse-stock.reserve` and the Sales `sales.order.read`
   grant for a new admission. `GET` on the same path requires
   `inventory.reservation.read`. An identical PUT by the original authorized
   actor returns the original result, including after an uncertain response or
   restart. A different actor, warehouse or revision conflicts.

For example, against ten EA, with four free in bin A and five physical in bin B
of which two are already held independently, the result records four from A,
three from B, and a shortage of three. Inventory only commits unheld stock at
active locations, ordered by immutable location code. Unlocated, expected and
other warehouses' stock is excluded even when the selected warehouse is short.
A service order without a stock-eligible Sales v1 catalog line does not need
this operation.

The existing unlocated consumer and fixture share the same unique scoped line
key. If legacy reservation wins, admission conflicts; if admission wins, the
matching durable confirmation is acknowledged without a legacy allocation.
Query `GET /v1/inventory/reservations/{order_id}/{line_id}` to recover the
legacy result after a conflict. Continue with that workflow in its original
warehouse. Even a legacy release does not transfer the line claim. A new
located commitment needs a distinct eligible Sales line. To make admission
win in a disposable proof, explicitly admit the line before starting delivery
to the existing worker. The worker can then process and replay the same event.

### Review and settle a located order commitment

Read `GET /v1/inventory/order-admissions/{order_id}/{line_id}/settlement` with
`inventory.reservation.read`. The response contains the original `admission`,
the `current_warehouse_revision` and `settlement` (`null` while open).
`409` on this read identifies a legacy claim in the verified scope; `404`
means there is no scoped claim.

An operator with `inventory.warehouse-stock.settle` can explicitly release
or consume the held stock. For the example above, a confirmed consumption
command echoes both exact bin commitments in the returned order:

```http
PUT /v1/inventory/order-admissions/{order_id}/{line_id}/settlement
Content-Type: application/json

{
  "action": "consume",
  "reason": "Reviewed pick for the order line",
  "warehouse_id": "57838b89-de8b-4249-a267-3f1322910181",
  "expected_warehouse_revision": 3,
  "expected_order_revision": 2,
  "confirmation_event_id": "fffe7fb9-f204-4bc8-ac04-6a6b00402243",
  "commitments": [
    {"location_id": "012db03c-3cc5-4fad-8afc-461aeaef2390", "quantity": "4"},
    {"location_id": "0515966f-aa92-4ace-9db6-87722eae95e7", "quantity": "3"}
  ]
}
```

In the request, use the reviewed **current** layout revision and the
persisted **confirmed** Sales revision and event ID. The owner compares
these fields and every bin quantity against the verified admission. Only a
positive hold can be consumed; in this example the warehouse loses 7 EA of
physical and held stock, free stock is unchanged, and the original shortage
of 3 EA remains visible. `"release"` instead records an Inventory cancellation:
physical stock is unchanged, held stock drops by 7 EA, and those pieces
become free in the same bins. For a zero allocation send an empty
`commitments` list with `"release"` to close it without a stock change.

`201` records the terminal decision, signed per-bin physical/held/free
deltas, actor and recording time in one transaction. Reconcile this posting
through the settlement read and use the exact warehouse stock query for
current balances. The v1 warehouse movement list retains its original kind
set; the line settlement read is the journal interface for these postings.
Retain the exact request after an uncertain outcome. With the proof enabled,
an identical replay by the original settling actor returns `200` and the
same result even after layout edits. A different actor or changed intent
returns `409`. Re-read before submitting a fresh decision after a stale
layout; a terminal line cannot be reopened or settled a second time.
The settlement write requires the peer setting; the retained evidence
remains readable with the setting disabled. The write uses Inventory's
original verified Sales snapshot and does not forward the settling actor's
bearer to Sales.

Existing admissions can be settled without a data migration. Restore layouts,
balances, reservations, `stock_movements`, guards and inbox together. Before
rolling back to an Inventory binary without order settlement, settle any open
located commitments. An open hold retained after rollback still occupies its
original bins and requires a settlement-capable binary to close it.

This proof records Inventory actuals, not a Sales shipment, Sales order
cancellation or Manufacturing material issue. Sales ship-complete expects
its shipment terms and an unlocated line reservation. It needs a compatible
located commitment reference and a durable actual-posting result before it can
reconcile these postings. Manufacturing plan release and completion resolve
inputs through material-plan/pool holds; they need owner-verified run and
per-bin input references before they can consume located stock. Procurement
issued-line and Inventory receipt contracts identify a warehouse-pool
destination. Located receiving needs an explicit destination and a reviewed
rule for whether and how to allocate later stock to open shortages. No
existing event contract is repurposed.

The [joined Compose proof](../../tests/integration/inventory_order_admission.py)
runs in CI's `compose-business` job. It uses live Sales, Inventory, MongoDB
and JetStream on the isolated stack with the
[admission overlay](../../tests/integration/compose.order-admission.yaml).
On a disposable project initialized through the preceding Sales-to-Inventory
steps in [the CI workflow](../../.github/workflows/ci.yml), run:

```sh
compose_admission() {
  docker compose -f compose.yaml -f compose.delivery.yaml -f compose.manufacturing.yaml \
    -f compose.sales.yaml -f compose.sales-events.yaml -f compose.inventory.yaml \
    -f tests/integration/compose.order-admission.yaml "$@"
}
compose_admission up --no-build -d inventory
python3 tests/integration/inventory_order_admission.py
compose_admission down --volumes
```

## NovaMotion Automation Inventory proof

The [disposable owner test](../../tests/integration/novamotion_sales_admission.py)
sets `ERP4US_INVENTORY_AUTOMATION_PROOF=1` on `seed-preview`, `serve`,
`provision-consumer`, `consume` and `relay-plans`. All require the same configured
tenant, Automation organization and dedicated warehouse as the
[test overlay](../../tests/integration/compose.novamotion-v2.yaml). The seed
admits `NM2-AUT-00002/A` at zero and `NM2-AUT-00001` with two physical EA.
Seed replay does not replenish held stock. The consumer admits only the pinned
Automation Sales confirmation. The scoped reservation and plan use the
existing v1 contracts, preserving the confirmed event and warehouse identities.

Run the Automation consumer only on a disposable broker with exclusive use
of `inventory-sales-v1`. The broker subject is tenant-wide and the durable
cannot fan out by organization; another Inventory consumer on that durable
could take a delivery intended for Automation. Concurrent multi-company
consumption needs a separate reviewed broker and consumer design. The proof
accepts an authorized confirmed line and saves the v1 material plan. A caller
with `inventory.material-plan.send` can explicitly hand off its single
4 EA uncovered component row. The default API still denies handoff for this
warehouse, even over the same store. See the [exclusive Procurement proof](../procurement/README.md#novamotion-automation-handoff-proof)
for the worker switch and remaining buyer prerequisites.

The option is disabled by default and cannot be combined with the legacy
execution proof. To roll back, stop the Automation roles; preserve committed
records for readback, or tear down the disposable project and its volumes.
There is no schema migration.

The [additional receipt overlay](../../tests/integration/compose.automation-receipts.yaml)
combines that mode with the dedicated `preview-receiving-proof` build and
`ERP4US_INVENTORY_RECEIVING_PROOF=1`. The receiving routes require their
existing scoped grants and the stored Automation plan's warehouse. They verify
the exact issued order and line with Procurement. Each confirmed whole-EA lot
increases physical stock and the waiting plan's hold in the same transaction;
free stock and the original netting snapshot do not change.

In this overlay `relay-automation-receipts` uses an additional pending-outbox
index and publishes only committed `NM2-AUT-00001` receipts for the Automation
warehouse under its dedicated broker ACL. The relay preserves the original
fact and message ID on retry and advances the marker after broker acknowledgement.
Disabling the overlay leaves the existing data and opt-in legacy receiving
proof available.

The [production overlay](../../tests/integration/compose.automation-production.yaml)
adds `ERP4US_AUTOMATION_PRODUCTION_PROOF=1` to the execution-proof builds
alongside the Automation receiving setup. Manufacturing verifies readiness
with the releasing actor's Inventory grants, saves the run, then records
matching whole-EA actuals under a different, explicitly bound actor. Its
completion relay and Inventory's production worker use the existing v1
completion contract with separate broker grants. Run them only on a
disposable broker without the legacy production worker.

Inventory rechecks the frozen plan, warehouse and physical holds in its
transaction. Six held components become two ledger movements: −6 components
and +3 assemblies, with the three assemblies held for the original Sales
line. The plan and receipt checkpoint stay historical; the current receipt
allocation returns a conflict once the run has consumed that hold. Inventory
saves its result outbox in the transaction; this proof does not relay it or
post a shipment. No migration or backfill is needed. Stop the new roles to
disable the flow; an already committed posting is retained, and resetting the
synthetic scenario requires tearing down its disposable volumes.

## Purchase receipt timing

The [opt-in receiving proof](../../contracts/openapi/inventory-v1.yaml) lets an
authorized receiver record `effective_accepted_at` when confirming a lot,
including late entry. Record separate lots for different physical acceptance
instants. Inventory stores the receiver's attestation with the existing actor
attribution and ERP `posted_at` in the same transaction as the movement,
allocation and outbox. Confirmed facts are immutable; an exact retry of the
current intent reuses the result, while a changed instant is rejected. Legacy
and omitted values remain unknown; `posted_at` is never substituted for them.

An authorized reader can request `/receipts/timing` on the exact issued line
with the same scoped Inventory and Procurement source grants as the receipt
checkpoint. Inventory verifies the issuance through Procurement's existing
owner API and reconciles the recorded lots with its own line head in one
committed snapshot. The response distinguishes an attested empty posting
history, unknown acceptance times, and a line exceeding the 50-lot read limit.
Posting sequence can differ from physical acceptance order. There is no
historical completeness watermark and no receipt reversal or correction command
in this preview; a Sales reservation cancellation cannot reverse a purchase
receipt. A future correction needs a separate compensating owner record.

The preview creates an additive index over existing confirmed receipt records;
there is no data rewrite or backfill. Retain the index and committed receipt
documents on restore. To roll back, stop using the timing field and read,
disable the receiving proof or revert its binary, and retain the data. A
previous binary does not compare the timestamp on retry; resolve in-flight
timestamp-bearing confirmations before reverting. Procurement delivery
reliability still requires authoritative cutoff and lifecycle evidence.

## Proposed stock-threshold answer

A stock reader can ask which items have fewer than ten pieces available:
`GET /v1/inventory/warehouses/{warehouse_id}/stock-threshold?unit=EA&threshold=10`.
The [owner contract](../../contracts/openapi/inventory-v1.yaml) and
[synthetic answer](../../contracts/examples/inventory/stock-threshold-v1.json)
describe the exact SKU/revision and interpreted warehouse, unit and threshold.
The result covers only Inventory's persisted catalog balances for those
selectors. A service-only organization without a configured warehouse
has no authorized answer; an authorized warehouse without catalog balance
evidence returns `404`. An eligible zero is a result, and `200` with empty
`rows` means existing balances were checked and none matched.

`available` is the recorded free stock after allocations. `physical` is the
recorded `onHand`, and `held` is its difference from `available` in the same
balance, across reservation types. The latter two fields are omitted together
on legacy balances without `onHand`. No receipt forecasts or historical plan
quantities enter the answer. Names may be resolved separately by a caller
with Master Data read permission. A stale snapshot, bad balance or storage
failure returns `503`; a scope with more than 256 candidates returns `422`.

**Operator opt-in.** Set `INVENTORY_TENANT_ID`, `INVENTORY_ORGANIZATION_ID`
and `INVENTORY_WAREHOUSE_ID` on the owner API for exactly one warehouse. Run
`inventory provision-stock-threshold` once using the Inventory datastore
configuration and an account authorized to create its scoped partial index.
The command is idempotent and can index existing balances without rewriting
them. Keep the index when restoring the owner datastore, or provision it
again before enabling the answer. Grant `inventory.stock-threshold.read`
only to approved principals in the configured scope; existing reservation
and material-plan grants do not imply this permission. Revoke the grant to
disable access; the additive index can be left in place during rollback.
The request is read-only and sends `Cache-Control: no-store`.

# Numbered partial fulfillment reference (#587)

A Sales operator confirms one order with explicitly selected partial delivery.
An Inventory operator can see which confirmed pieces have shipped, which are
still held, and which are waiting for stock. This reference uses whole `EA`
and the existing EUR catalog price snapshot; it introduces no fractional
projection into the legacy contracts.

## Owner boundaries

- **Sales** provides additive `/v1/sales/partial-orders` operations. The
  numbered confirmation freezes two to eight lines with independent line
  identities. It uses the existing Sales order series in the same scope and
  commits the number and all pending line facts together. One existing
  `sales.event.order.confirmed.v1` fact per line carries that line's identity,
  pin and quantity at revision 2. A scoped line read returns only the facts
  Inventory needs. Existing single-line APIs do not project these orders.
- **Inventory** provides `/v1/inventory/order-admissions/{order_id}/{line_id}/fulfillment`.
  Admission verifies the frozen partial-delivery line with Sales using the
  caller's bearer and scope. Inventory uses its existing scoped line claim
  and warehouse commitments; a legacy reservation or terminal settlement
  cannot also own the line. The initial result records the original holds.
  An explicit additional allocation uses eligible free stock, capped by the
  remaining unallocated demand. An explicit dispatch consumes only that
  line's held quantity and posts the physical outflow. A dispatch command is
  not customer acceptance or a carrier delivery.
- **Replenishment** in the reference is an existing Inventory inter-warehouse
  stock transfer: the destination's inbound transfer leg is the receipt.
  Receiving stock does not itself ship it or assign it to the waiting line.
  The operator can allocate it to that same line and then explicitly dispatch.
  External supplier receiving and automatic prioritization of waiting orders
  are separate workflows.

Use the isolated reference policy: keep the legacy automatic Sales reservation
worker off this scope; it is configured for its own preview product/scope and
can otherwise claim the same line before located admission. The existing
Sales relay publishes the same wire contract; tenant subject, version,
publisher identity, publisher ACK and replay semantics are unchanged. Each
line has its own stable message identity; neither line's delivery asserts that
the other has arrived. The reference does not add a new broker principal.

Inventory commits the updated line, bin changes and immutable command journal
in one local transaction. Use a scoped command ID, expected fulfillment
revision and current warehouse revision. Actor/intent mismatch conflicts;
an exact authorized replay recovers its saved outcome before checking current
revisions within seven days. The durable journal remains readable after
expiry. On uncertain outcome, read or retry exactly. A current line is
reconciled as `ordered = shipped + held + backordered`. Each dispatch is an
immutable posting; receiving, allocating and dispatching are separate facts.
No shared database, Sales-side shipment projection or distributed transaction
is needed to reconcile the Sales confirmation to the Inventory record.

This reference finishes by shipping the remainder. Commercial cancellation,
returns, customer defaults and wider ship-complete policy are outside the
reference. A generalized quantity/date adoption needs owner contracts and
the migration described in [ADR 0009](../docs/adr/0009-business-value-vocabulary.md);
the [numbering decision](../docs/adr/0007-business-foundation-policies.md)
does not authorize an additional numbering series or a year reset here.

## Run and interpret the proof

The existing `compose-business` job runs
[`tests/integration/partial_fulfillment.py`](../tests/integration/partial_fulfillment.py)
in its disposable project, after seeding the live catalog owners and
starting the existing Sales relay and Inventory durable. The
[order admission overlay](../tests/integration/compose.order-admission.yaml)
enables the Sales reference routes and the trusted Inventory-to-Sales peer.
The [owner OpenAPI](openapi/sales-v1.yaml) and [Inventory API](openapi/inventory-v1.yaml)
describe the requests, permissions and saved facts.

The fixture opens bin stock of 6 EA and 3 EA for two different pinned items.
After confirmation, the first dispatch uses 6 EA; 4 EA remain open and the
second line's 3 EA remain held. Receive 4 EA from the source warehouse,
allocate them to the original line and dispatch both remaining quantities.
The first bin reconciles as `6 + 4 − 6 − 4 = 0`, and the second as
`3 − 3 = 0`. The test checks the scoped line positions, transfer receipt,
immutable dispatch entries, live bin balances and broker confirmation
identities. It races identical commands, restarts both owners and JetStream,
replays a confirmation and checks tenant, organization and role denial.

Legacy Sales orders and Inventory terminal settlements retain their original
contract and read paths. Partial orders are stored separately from
single-line orders, and partial Inventory claims cannot be settled by the
terminal operation. Stop new reference writes by withdrawing their opt-in
or grants; retain the owner data, order series, immutable postings and
compatible readers for reconciliation. Rolling binaries back does not migrate
or discard reference records; drain pending confirmations with compatible
code and reconcile outstanding holds before relying on older binaries.

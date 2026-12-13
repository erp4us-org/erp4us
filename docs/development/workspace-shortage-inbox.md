# Workspace Inventory shortage inbox v1

A planner can see a warning that a saved material plan had uncovered materials, open the exact
historical evidence, and acknowledge the warning for themselves. Registry already hosts the Workspace
entry points and owns this disposable projection and personal state in its own MongoDB database.
Inventory still owns the frozen plan and its business consequences. Diagnostics is a separate
platform-operator boundary; its global broker credentials and `platform.health.read` grant do not
authorize the inbox. There is no browser NATS access or new service.

## Contracts

- **Input** is the [pinned SDK scoped notification envelope and payload][wire] and the
  [canonical Inventory shortage binding][example]: `v1.business.<tenant>.inventory.event.notification.raised.v1`
  on `ERP4US_BUSINESS_EVENTS_V1`; protocol and schema exactly `1.0.0`. Registry verifies the actual subject,
  headers, source `erp4us.inventory`, configured tenant/organization/service actor and correlation
  using the SDK binding. Accept only `inventory.material-shortage`, `business-alert`, `warning`,
  one `uncovered-materials` count (1–256) and the ordered `material-plan` IDs
  `[orderId, lineId, planId]`, with deduplication key `planId`. Organization and actor claims
  narrow the trusted broker boundary; claims alone never authenticate the publisher.
- **Output** is the [Workspace HTTP contract][api]. List, count, and personal read/ack require
  **both** `inventory.material-plan.read` and `manufacturing.plan.read` in the exact configured company.
  The state belongs to the authenticated actor; ack implies read and is monotonic. The evidence
  link calls Inventory's [historical shortage read][historical], which checks its own grants.
  Neither the alert nor its acknowledgment measures current stock, authorizes purchasing, or resolves
  a business condition. A company with no configured Inventory projection gets unavailable; in a
  configured company a service-only order with no frozen material plan produces no alert.
- Empty results describe retained alerts already projected from the broker. They make no claim
  about publisher outbox delay, legacy plans created before opt-in or current build readiness.
  Registry requires an idle, caught-up broker observation less than four seconds old.
  Disabled, unverified, or catching-up projections return `503`, without a count or partial list.

## Opt-in boundary for Platform

Use an isolated NATS account (or dedicated broker) for **one** authorized tenant and organization.
The subject includes only the tenant; an organization filter on an envelope does not prevent
other subscribers from seeing the bytes. Provision the stream and one durable with an operator
identity. Do not mix other companies or add this subject to a broadly readable account.

| Principal | Publish | Subscribe |
|---|---|---|
| `inventory_shortage_relay` | Exact notification subject | `_INBOX.inventory_shortage_relay.>` (PubAck) |
| `registry_shortage_inbox` | `$JS.API.CONSUMER.INFO.ERP4US_BUSINESS_EVENTS_V1.workspace-shortage-v1`, `$JS.API.CONSUMER.MSG.NEXT.ERP4US_BUSINESS_EVENTS_V1.workspace-shortage-v1`, `$JS.ACK.ERP4US_BUSINESS_EVENTS_V1.workspace-shortage-v1.>` | `_INBOX.registry_shortage_inbox.>` (API, pull and confirmed ACK replies) |

Use the standard (non-domain) JetStream API/ACK namespace. The consumer needs neither broad
business-subject subscriptions nor stream read/management privileges. The isolated rehearsal uses a stream with
file-backed limits retention, 30 days maximum age, 32 MiB/4,096 messages, 8 KiB maximum message size, and
rejects new messages at capacity rather than silently evicting an unprojected alert. Provision a
pull durable with the exact single subject filter, deliver all, explicit ACK, 30-second ACK
wait, at most one ACK pending, unlimited broker redelivery within the retention window, instant
replay, and no inactivity deletion. Keep a single Workspace receiver per configured company.

Enable the receiver with `REGISTRY_SHORTAGE_TENANT_ID`; also set `REGISTRY_SHORTAGE_ORGANIZATION_ID`,
`REGISTRY_SHORTAGE_PRODUCER_ACTOR_ID`, `REGISTRY_SHORTAGE_NATS_URL` and
`REGISTRY_SHORTAGE_NATS_PASSWORD` on Registry only when enabling the inbox. The three IDs match the
[Inventory producer opt-in][producer]. Keep Registry's existing identity files and its own MongoDB
credentials. Use a protected/TLS broker connection and private HTTP ingress. The default stack
does not add the publisher, stream subject, consumer, credentials or grants.

## Retention and recovery

The immutable alert row doubles as the durable inbox marker. Majority persistence precedes
confirmed ACK; replay of the same scoped occurrence and message is a no-op, including after process
restart or past broker deduplication. Reused plan or message identity with different content does
not replace an alert. Malformed, foreign or conflicting deliveries leave only a redacted and
expiring delivery reference before terminal handling. Transient errors keep the delivery pending
with delayed retries. Never purge or recreate the durable as a way to clear a pending alert.

Alerts and actor state expire 30 days from the original occurrence, not from redelivery or last
read. Occurrences more than five minutes ahead of receiver time are quarantined. Expired facts
are ignored even if the broker replays them. Reads exclude expired documents
independently of the MongoDB TTL sweep. No backfill or migration from older plans is needed.
Before restore, preserve or reconcile Registry's alert and personal-state collections with the
broker stream and durable position; restoring only the database can lose alerts already ACKed.
Personal state cannot be rebuilt from broker events. To disable the capability, stop the receiver
and remove its opt-in and ACL; persisted alerts and personal state can expire in place. Disable
the Inventory opt-in separately if shortage publishing should stop.

UI navigation and badge rendering, live updates, combined notification types, exact-v2 material
plans, real OIDC ingress and coordinated deployment/restore qualification are follow-up work.

[wire]: https://github.com/erp4us-org/erp4us-sdk/blob/d58b111ec1472ccab4fb699af68789bdf0b74dc9/contracts/schemas/nats-scoped-notification-v1.json
[example]: https://github.com/erp4us-org/erp4us-sdk/blob/d58b111ec1472ccab4fb699af68789bdf0b74dc9/contracts/examples/nats/inventory-shortage-notification-v1.json
[producer]: ../../services/inventory/README.md
[api]: ../../contracts/openapi/registry-workspace-notifications-v1.yaml
[historical]: frozen-material-shortages.md

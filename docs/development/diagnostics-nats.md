# Read NATS and JetStream diagnostics in System Administration

The [Diagnostics v1 API](../../contracts/openapi/diagnostics-v1.yaml) adds
`GET /v1/admin/nats` for [#392](https://github.com/erp4us-org/erp4us/issues/392).
A platform operator can see whether the broker responds and distinguish messages
waiting for delivery from deliveries waiting for acknowledgement or being retried.
`GET /v1/admin/application-health` and its heartbeat and counter fields still
serve existing callers.

Use the Diagnostics service origin already configured for Administration. Send
`Authorization: Bearer <operator access token>` with the existing
`platform.nats.read` grant, assigned in the trusted identity policy only to
platform operators who need this view. The isolated preview policy generator
assigns it to the separate `platform-monitor` principal. `platform.health.read`
continues to authorize application health, including the scoped demo's existing
health access. Send no query string, `X-Erp4us-Tenant`, or
`X-Erp4us-Organization` header. The owner returns `401` without a verified token,
`403` without the platform grant (including tenant administrators and demo
visitors), `400` for selectors supplied by an authorized caller, and `503` if all
four diagnostic probe slots are occupied or the service cannot timestamp the
observation. Responses carry `Cache-Control: no-store`.

## Example: the broker responds and Article receipts are behind

```json
{
  "observed_at_unix_ms": 1797237000000,
  "expires_at_unix_ms": 1797237010000,
  "server": {
    "state": "reachable",
    "observer_connection": "connected",
    "observer_successful_connections": 1
  },
  "jetstream": {
    "readiness": "ready",
    "account_storage": { "memory_bytes": 0, "file_bytes": 8960 },
    "stream": {
      "name": "ERP4US_BUSINESS_EVENTS_V1",
      "metrics": {
        "messages": 24,
        "bytes": 8960,
        "storage": "file",
        "max_bytes": 33554432,
        "subject_filter": "v1.business.*.*.event.*.*.*",
        "other_subject_filters": false
      }
    },
    "consumers": [
      {
        "name": "article-receipts",
        "metrics": {
          "pending": 5,
          "ack_pending": 1,
          "redelivered": 1,
          "delivered_consumer_sequence": 20,
          "ack_floor_consumer_sequence": 18
        }
      },
      { "name": "inventory-sales-v1", "metrics": null },
      { "name": "procurement-material-plans-v1", "metrics": null }
    ]
  },
  "unobserved": {
    "connections": "unavailable",
    "traffic_rates": "unavailable",
    "quarantine": "unavailable",
    "correlation_history": "unavailable"
  }
}
```

In this example, 5 messages are waiting for delivery. One is awaiting ACK and
JetStream currently counts one as redelivered; these counters can overlap.
Use `pending` for delivery backlog. The two consumer sequence values track
progress; their difference does not measure backlog, and ACKs do not establish
business outcomes. File and memory usage is account-scoped. The stream's
`subject_filter` is a reviewed configured pattern. An unrecognized configured
filter sets `other_subject_filters: true` without exposing the filter string.

## Example: broker outage or incomplete evidence

A disconnected observation is `200` with
`server.state: "unavailable"`, `jetstream.readiness: "unreachable"`,
`jetstream.account_storage: null` and `metrics: null` for the stream and each
named consumer. If the observer is connected but none of the probes supplies
usable evidence, `server.state` is `"unknown"`. A single missing consumer may
have `metrics: null` while the stream and broker still respond. Display those
measurements as unavailable instead of reporting zero or inferring the resource
is absent. The SDK connection state and successful connection count describe
Diagnostics' own client. They do not measure broker-wide connection health.

Use the two timestamps to age the client copy without assuming synchronized
browser and server clocks: the source gives at most a ten-second validity window
from sample start. For example, subtract the request's elapsed time from the
window as a conservative local countdown on a monotonic timer. Mark the retained
sample **stale** and suppress its metrics when the countdown expires. A newer
unavailable response replaces old measurements immediately. Refresh while the
view is open (e.g. every five seconds, with one request in flight); clear the
report on sign-out or access denial. Samples come from independent probes, so
their counts need not reconcile at one instant.

## Source and verification

Diagnostics uses the existing `platform_diagnostics` NATS principal and pinned
SDK. Each request issues at most five native metadata reads in parallel with a
two-second deadline. There are no additional broker grants, public monitoring
ports, message reads, mutations, databases, or saved snapshots. No broker-wide
connection inventory, traffic-rate series, owner-authorized quarantine source
or correlation-ID history is provided by this principal. The API reports those
as unavailable; it does not derive them from redelivery or open owner stores.

The existing Compose business job runs
[`tests/integration/diagnostics.py`](../../tests/integration/diagnostics.py)
against disposable NATS with the scoped demo identity fixture enabled
(`ERP4US_TEST_SCOPED_DEMO=1`). It checks role and selector denials, metadata
redaction, real pending/ACK/redelivery transitions, ACLs and broker stop/recovery
alongside the legacy health proof. This API is additive. Existing operator
policies need an explicit `platform.nats.read` assignment to enable the new
view, with no data or broker migration. Rolling back Diagnostics removes the
new endpoint; the existing application-health endpoint and broker setup remain
usable.

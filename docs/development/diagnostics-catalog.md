# Service catalog and MongoDB diagnostics

An operator can see which configured services are ready and whether MongoDB
responds, then check storage and index metadata for explicitly approved
collections. The [Diagnostics v1 OpenAPI](../../contracts/openapi/diagnostics-v1.yaml)
defines both reads. Use the existing Diagnostics origin (loopback `8091` in
the source preview) through the existing authenticated admin access path.
For per-replica observations and scoped event windows, use
[configured runtime diagnostics](diagnostics-runtime-v2.md) and join on
the catalog's existing service IDs.

| Request | Explicit verified platform grant |
|---|---|
| `GET /v1/admin/services` | `platform.services.read` |
| `GET /v1/admin/databases` | `platform.database.read` |

Send `Authorization: Bearer <operator access token>`. Send no query string,
`X-Erp4us-Tenant`, or `X-Erp4us-Organization` header. The API returns `401`
without verified credentials, `403` without the specific platform grant, `400`
for a selector sent by an authorized caller, and `503` when the source is
unconfigured, Diagnostics cannot timestamp the sample, or all four probe slots
are busy. Responses use `Cache-Control: no-store`. The two grants are
independent. Legacy application health and its scoped demo access, the separate
NATS API, and runtime/log permissions retain their existing behavior.

## Configure a local Diagnostics instance

Provide the following optional environment variables as **file paths** inside
Diagnostics. In Compose, add read-only file mounts and the environment entries
to the existing Diagnostics service in a local override. Keep the listener
loopback/private. The source preview and public-demo policy do not enable these
reads by default. In a trusted local identity policy assign the specific
permission in the operator's `platform_permissions`, separate from tenant
`grants`. Restart Diagnostics to reload changes.

### Service catalog

`ERP4US_DIAGNOSTICS_CATALOG_FILE` points to a JSON object such as:

```json
{
  "services": [
    { "id": "article-relay", "display_name": "Article Relay", "probe": { "kind": "none" } },
    { "id": "diagnostics", "display_name": "Diagnostics", "probe": { "kind": "diagnostics" } },
    { "id": "jetstream", "display_name": "NATS / JetStream", "probe": { "kind": "jetstream" },
      "runtime_service": "nats" },
    { "id": "manufacturing", "display_name": "Manufacturing",
      "probe": { "kind": "http", "host": "manufacturing", "port": 8090,
                 "path": "/health/ready", "ready_status": 204 } },
    { "id": "mongo", "display_name": "MongoDB", "probe": { "kind": "mongodb" } }
  ]
}
```

List each configured service once (up to 32 entries in 32 KiB). Omit services
that are not installed. Use stable IDs matching `[a-z][a-z0-9-]{0,62}` and
plain display labels of at most 80 characters. An unknown config field,
duplicate ID or invalid target fails startup with a redacted error.
For other source-preview HTTP owners, Master Data, Sales, Inventory and
Procurement use `/health/ready` with `204` on internal ports `8080`, `8092`,
`8093` and `8094`, respectively. Select `none` for roles that have no usable
readiness source; for example, Article Relay presence remains a separate
heartbeat signal in legacy application health. Keep one-shot provisioning jobs
out of the catalog.

- `http`: operator-controlled internal DNS name or IPv4, port, slash-separated
  literal path, and one expected `2xx` status. The direct private HTTP GET
  has a two-second deadline. It does not follow redirects, forward credentials
  or content, or use a client-supplied target. A matching response may advertise
  `X-Erp4us-Service-Version: 1.2.3` (a numeric release version, max 32
  bytes). Current owners that send no version show `null`. Use private,
  operator-trusted DNS and endpoints.
- `jetstream`: probes the current SDK connection's native JetStream account
  readiness with the existing broker ACL. No broker-wide data or additional
  subjects. `mongodb`: observes the MongoDB ping and optional build version
  described below; it does not fetch collection metadata for catalog readers.
- `diagnostics`: the serving Diagnostics instance and its compiled package
  version. This says it served the request; dependencies are independent rows.
- `none`: displays the configured service with `unknown` readiness.

Example from `GET /v1/admin/services`, with Manufacturing stopped:

```json
{
  "observed_at_unix_ms": 1797237000000,
  "expires_at_unix_ms": 1797237010000,
  "services": [
    { "id": "article-relay", "display_name": "Article Relay", "readiness": "unknown", "version": null },
    { "id": "diagnostics", "display_name": "Diagnostics", "readiness": "ready", "version": "0.2.0" },
    { "id": "jetstream", "display_name": "NATS / JetStream", "readiness": "ready", "version": null },
    { "id": "manufacturing", "display_name": "Manufacturing", "readiness": "unavailable", "version": null },
    { "id": "mongo", "display_name": "MongoDB", "readiness": "ready", "version": "8.0.38" }
  ]
}
```

An HTTP error status (e.g. `503`) is `unready`; a timeout or transport failure
is `unavailable`. Catalog membership, readiness, and optional version do not
give container presence, image identity, uptime, lifecycle authority or logs.

### MongoDB

Enable `ERP4US_DIAGNOSTICS_MONGODB_FILE` and
`ERP4US_DIAGNOSTICS_MONGODB_URI_FILE` together. Put only the MongoDB observer
connection string in the latter (max 4 KiB). Mount it read-only and restrict
access to Diagnostics; use the local secret mechanism and never reuse an owner
or root identity. MongoDB authentication and an isolated network are required;
preserve the MongoDB TLS and topology settings for the intended environment.
The adapter selects the primary for explicit commands and uses the SDK's shared
ping. `ready` is a successful authenticated `ping`, independent of collection
access. Version is an optional release string from `buildInfo`. No secret,
endpoint, driver error, or server configuration is returned.

The allowlist (max 32 KiB; up to 16 total collections in one configured MongoDB
deployment) is separate:

```json
{
  "databases": [
    {
      "name": "master_data",
      "owner_service": "master-data",
      "collections": [{"name": "articles", "index_names": ["article_scope_sku_v1"]}]
    }
  ]
}
```

Database and collection names in this adapter use only ASCII letters, digits,
hyphens and underscores; the system databases are excluded. Review each
namespace for platform-wide metadata disclosure. `index_names` can be omitted
and only controls which names are disclosed (the standard `_id_` is always
eligible). An exact namespace allowlist is enforced both here and in the
MongoDB role:

```javascript
// One-time provisioning by the MongoDB operator against the isolated store.
db.getSiblingDB("admin").createRole({
  role: "erp4usDiagnosticsMetadata",
  privileges: [
    { resource: { db: "master_data", collection: "articles" },
      actions: ["collStats", "listIndexes"] }
  ],
  roles: []
});
```

Assign only that custom role to the dedicated observer identity. Add one
privilege per reviewed namespace for other entries. No `find`, `read`,
`readAnyDatabase`, `clusterMonitor`, database enumeration or write privileges
are needed. The service uses collection statistics metadata, not a document
scan, and projects only counts, sizes and bounded index summaries. An
unapproved index name becomes `null`; field names, filters, raw definitions
and engine internals are withheld. The probe does not scan for databases or
collections outside the allowlist. Scoped business reads still go through
their owners. This adapter does not provide per-tenant or per-organization
statistics.

Example from `GET /v1/admin/databases`:

```json
{
  "observed_at_unix_ms": 1797237000000,
  "expires_at_unix_ms": 1797237010000,
  "server": {"readiness": "ready", "version": "8.0.38"},
  "databases": [
    {"name": "master_data", "owner_service": "master-data", "storage_bytes": 20480,
     "collections": [
       {"name": "articles", "state": "observed",
        "stats": {"documents": 24, "data_bytes": 18560, "storage_bytes": 20480, "index_bytes": 16384},
        "indexes": [
          {"name": "_id_", "key_count": 1, "unique": true, "sparse": false, "hidden": false},
          {"name": "article_scope_sku_v1", "key_count": 3, "unique": true, "sparse": false, "hidden": false}
        ]}
     ]}
  ]
}
```

The count is an estimate from storage metadata, and the reads are independent
rather than an atomic snapshot. Database storage is allocated collection
storage summed **only over the allowlist** (excluding index bytes); any
unknown collection stats make the sum unknown. MongoDB may confirm a
configured collection is `missing`; lacking authorization or a usable
response is `unavailable`. Without a successful ping the API still returns
the configured entries with `unavailable` state and null metrics. Display
unknown separately from a confirmed zero.

## UI freshness and setup

For both reads use `expires_at_unix_ms - observed_at_unix_ms` as the validity
window. Subtract the time the request took, track the remainder on the
client's monotonic clock, and mark the sample **stale** at expiry. Stop showing
old values as current. Replace an earlier success immediately when a newer
response reports a dependency unavailable. Poll only while viewing the panel
(for example every five seconds, one request in flight); clear reports when
access changes or the operator signs out. Neither API stores observations.

[`diagnostics_catalog.py`](../../tests/integration/diagnostics_catalog.py) in
the existing Compose business lane includes working local configuration,
distinct synthetic grants and a live authenticated replica-set fixture. It
tests role/selector denial, absence vs. unavailability, exact metadata
privileges, canary withholding, and stop/recovery of an HTTP owner and MongoDB.
The implementation reuses `erp4us-identity`, `erp4us-messaging`, and
`erp4us-service-runtime` from the [existing SDK pin](https://github.com/erp4us-org/erp4us-sdk/tree/e21c9f6d6ad2a855d5b44b4cc732c4c91b7970fb).
There is no SDK or persisted-data migration. Roll back by removing the opt-in config, identity
grants, and custom metadata principal or by running the prior Diagnostics
binary; legacy reads need no change.

## Document explorer follow-up (#391)

Proposed interface for separate review: `GET /v1/admin/databases/{database}/collections/{collection}/documents?limit=25&cursor=…`.
It would require a new explicit `platform.database.documents.read` grant and a
separate narrowly scoped document credential; metadata grants and the metadata
credential do not inherit that access. Only separately approved collections
would be eligible. Return `items` (owner-approved scalars only),
`next_cursor` (opaque or `null`), `observed_at_unix_ms`, and
`expires_at_unix_ms`. Optional `filter.<field-id>=<value>` controls would
allow one exact typed, length-bounded value per approved field. No user
projection, sort, operators, raw JSON queries, or arbitrary paths. Use a fixed
indexed ordering and bind cursors to the verified actor, authorized scope,
approved collection and query, with expiration. Cap both page
size (proposed maximum 50) and encoded bytes (proposed maximum 64 KiB); apply
default-deny field projection and explicit redaction before serialization.

Require audited reads and denials recording actor, approved namespace,
correlation ID, time, outcome and count, with no documents, filter values, or
credentials in the audit. Return `400` for invalid controls, `401`/`403` for
authentication/authorization failure, `404` for namespaces outside the
approved explorer view to authorized callers, and `503` when safe results
cannot be obtained (including loss of the audit path). Approve projections,
tenant/organization access and data handling with the collection owner before
implementing it. **There is no document endpoint or grant in this change.**

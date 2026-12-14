# Configured runtime diagnostics

A local platform operator can tell whether a configured service is running,
which replicas it has, and what the runtime actually measured. Use the
[v2 runtime and event APIs](../../contracts/openapi/diagnostics-runtime-v2.yaml)
with the [v1 service and MongoDB catalog](diagnostics-catalog.md).
Join `runtime.services[].id` to `services[].id` and to the database catalog's
`owner_service`. MongoDB storage measurements apply to allowlisted
collections; volume attachments are container facts. Application readiness
is independent of container state.

| Read | Verified platform permissions |
|---|---|
| `GET /v1/admin/services` | `platform.services.read` |
| `GET /v2/admin/runtime` | `platform.runtime.read` **and** `platform.services.read` |
| `GET /v2/admin/diagnostic-logs?service=manufacturing&limit=25` | `platform.logs.read` |
| `GET /v1/admin/databases` | `platform.database.read` |

Use the existing private Diagnostics origin with `Authorization: Bearer
<operator access token>`. Send neither tenant nor organization headers.
The inventory accepts no query parameters. For events, `service` selects a
configured catalog ID only; the two optional controls are `limit` and
`cursor`. There is no project, host, log source or container selector.
The scoped Alpha Demo retains legacy v1 runtime access; its grant does not
authorize v2 inventory or events.

## Enable on an isolated local stack

Follow the [Platform observer instructions at its merged revision][observer].
Use the same reviewed Compose project, profiles and services as the running
installation. Opt in to v2 with `--compose-file` or `--service` and run the
observer continuously with `--directory` for event windows. An initial
snapshot can show runtime evidence but cannot establish event history.

1. Mount the dedicated sanitized directory **read-only**, using the
   [Platform v2 overlay][overlay], at `/run/erp4us/runtime-observation`.
   Diagnostics reads only `observation-v2.json` there. The trusted operator
   owns the directory, and readers can traverse it without permission to write.
2. Set `ERP4US_DIAGNOSTICS_RUNTIME_PROJECT` inside Diagnostics to the exact
   observer project name (e.g. `erp4us-workspace-local`). Configure
   `ERP4US_DIAGNOSTICS_CATALOG_FILE` as usual. If the catalog ID differs from
   the Compose service name, add a unique `runtime_service` to that catalog
   entry, such as `"runtime_service": "nats"` on `jetstream`. Otherwise the
   catalog ID is also the runtime lookup name. Membership in the artifact
   alone never adds a catalog row.
3. For custom structured events, mount the *same* reviewed event-catalog
   file passed to the Platform observer's `--event-catalog` in Diagnostics
   and set `ERP4US_DIAGNOSTICS_EVENT_CATALOG_FILE` to that file's in-container
   path. Both readers ship the Manufacturing and Article Relay legacy code
   set. Custom events require an exact service, code, severity and correlation
   policy match. An approved correlation is an opaque UUIDv4; it must not
   identify a user, customer, session or business record.
4. Recreate Diagnostics with the opt-in settings, private listener and
   operator credential policy.

Leave `ERP4US_DIAGNOSTICS_RUNTIME_PROJECT` unset to disable the v2 source.
The legacy `ERP4US_DIAGNOSTICS_PROJECT` and
`/run/erp4us/diagnostics/observation-v1.json` remain independent. Stop the
v2 observer and remove its settings/mount to roll back. If also reverting
the Diagnostics binary, remove any `runtime_service` entries from the
catalog config; older binaries reject unknown config fields. No stored data
migration, new database permissions or Docker access for Diagnostics are
needed. The file is a trusted host-side handoff, not a signed attestation.

## Use the evidence

- Use the artifact UTC expiry (at most 30 seconds from scan start) to stop
  presenting observations as current. Replace an earlier success on receipt
  of `stale` or `unavailable`; neither is proof a service stopped. A fresh
  scan reports `absent` only for an enrolled service with no eligible replica,
  `unsupported` for a catalog service omitted by the observer, and
  `unavailable` for ambiguous selection or a failed replica inspection.
  Drop cached evidence when access changes.
- Preserve `available` measurements of zero. Unavailable or unsupported
  measurements are null. CPU is percentage of one logical CPU; RAM is cgroup
  working set in bytes. An exited replica has no running CPU/RAM or uptime.
  Use the configured image reference, optional tag and local image
  configuration digest as distinct fields. None establish the component
  version or the published OCI manifest digest.
- For events, `pending` is an initial watermark and `unsupported` is no
  approved source. An `available` page has up to 100 records in retention
  order. The oldest retained boundary and reported gap matter even on an
  empty page. On `410`, discard cursor and rows, indicate a gap, and reload
  without a cursor. Events are operational evidence, not an audit log.
- Recorded Platform installation and verified candidate metadata are optional
  and expire independently of inventory. `newer` compares recorded manifest
  versions; it does not establish a compatible update or a running image.

## SDK and UI handoff

SDK [#214](https://github.com/erp4us-org/erp4us-sdk/issues/214) / [PR #215][sdk]
owns shared service identity and actual dependency provenance. While it is
unmerged the Backend keeps its existing SDK pin and the catalog's optional
observed version. Merged SDK #213 offers a restart client for consumers;
this ingestion owner does not call its own restart endpoint.

After #215 merges, verify the exact merge revision, crate requirements and
shared bundle compatibility. Adopt that immutable pin with the matching
`Cargo.lock` and run the pinned bundle and locked Rust checks. Wire the SDK
helper into a real owner build and project verified service ID/package
version, supported REST/NATS contracts, optional injected build SHA/time,
process start, and actual resolved SDK crate versions and Git revisions into
the authorized catalog. Check the build graph/lock against the service that
was actually built and exercise absent metadata and mismatched identity.
The local UI can already join v2 runtime, v1 readiness and v1 database
metadata by catalog ID. Build and SDK provenance should remain unreported
until the owner supplies it.

[observer]: https://github.com/erp4us-org/erp4us-platform/blob/61e6cb544c684e6495cf882ace62f1bdb948a0ac/docs/development/runtime-observer.md
[overlay]: https://github.com/erp4us-org/erp4us-platform/blob/61e6cb544c684e6495cf882ace62f1bdb948a0ac/compose.runtime-observer.yaml
[sdk]: https://github.com/erp4us-org/erp4us-sdk/pull/215

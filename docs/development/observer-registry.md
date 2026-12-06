# Reviewed Article observer lifecycle intent

This backend-only slice extends the discovery proof in
[#276](https://github.com/erp4us-org/erp4us/issues/276) with persisted intent
and scoped broker permission evidence for
[#280](https://github.com/erp4us-org/erp4us/issues/280). It covers one Python Article observer manifest bundle from
[SDK `c589ba27435a79f8684815e397ac49a0ceafb19e`](https://github.com/erp4us-org/erp4us-sdk/tree/c589ba27435a79f8684815e397ac49a0ceafb19e/contracts/examples/article-observer).
An operator decides whether the exact reviewed bundle should be discoverable
for one tenant and organization. A scoped discovery reader sees only active
metadata. A service-only company that does not need the observer can leave the
registry off.

The host operator verifies the publisher independently and supplies the
resulting publisher identity, exact reviewed digest, assigned scope and
authorized operator actor ID in a trusted startup approval file. The manifest's
`publisher` text is not an identity claim, and the digest is not a signature.
The registry additionally requires the existing verified access token and a
scope-specific grant for each operation. It accepts only the pinned SDK bundle
and checks the exact index and all its members; references were reviewed and
validated offline at that revision. Uploaded inventory entries are keys, never
filesystem paths, network destinations or execution instructions.

Registration stages the record. Activation records active intent and makes the
metadata discoverable. Deactivation hides it from subsequent discovery reads
and removes the proposed ACL from the operator response. `phase` is the desired
state; `observedState` is always `unknown`. A successful command does not apply
or revoke permissions, start or stop a process, or report runtime health.

The Registry owns `registry.article_observer_v1` in MongoDB. Its `_id` is the
tenant/organization pair; one document stores immutable manifest provenance
and the latest phase, revision and acting operator. Writes use majority write
concern and transitions compare the expected revision in the atomic update.
The same trusted approval and database recover the latest state after restart.
JSON stdout carries successful transition events; collect it separately if
audit history is needed. The API remains loopback-only for local synthetic use.

## Local operator path

1. Use the SDK's [export and offline verification procedure](https://github.com/erp4us-org/erp4us-sdk/blob/c589ba27435a79f8684815e397ac49a0ceafb19e/examples/article-observer/README.md#manifest-handoff)
   at the exact revision linked above. Verify the publisher separately before
   writing the host approval. Its JSON must contain `publisherId` (a stable
   identity identifier), `bundleSha256` (the lowercase SHA-256 below, without
   a prefix), `tenantId`, `organizationId` and `operatorActorId` (non-nil UUIDs).
   Keep the approval, issuer JWKS and identity policy under trusted operator
   control. The whole bundle digest excludes the Python runtime; a deployment
   artifact requires its own review.
2. With the existing [identity model](identity.md), give the approved actor
   `registry.observer.manage` only in the approved tenant/organization. Give
   discovery readers `registry.observer.discover` in that same scope. Start
   `cargo run --locked -p registry` with `ERP4US_OBSERVER_APPROVAL`,
   `ERP4US_IDENTITY_POLICY` and `ERP4US_ISSUER_JWKS` pointing to those files,
   plus `ERP4US_REGISTRY_PORT` set to the chosen loopback port. Provide
   `ERP4US_REGISTRY_MONGO_URI` for a MongoDB replica set with database-local
   `readWrite` access to `registry`. Missing or invalid approval prevents
   startup. An unavailable store fails registration, discovery and commands
   with `503`; liveness is process-only.
3. Use the [observer API](../../contracts/openapi/registry-observer-v1.yaml),
   passing the access token and both scope headers. `POST
   /v1/registry/observer/registration` takes the approval's `publisherId`,
   `bundleSha256` equal to
   `2a1d0ad7b8ab85dd26e00d6f8123eedf2fedf7f39501bc9f2298a64be491e65f`,
   the verbatim `bundle-v1.json` text as `bundleIndex`, and each indexed
   document as a `files` entry with `path` and verbatim `contents`. Preserve
   newlines and whitespace within the JSON strings. A repeat with identical
   verified bytes returns the existing record without changing its phase.
4. To expose or hide discovery, `POST` to `/activate` or `/deactivate` under
   `/v1/registry/observer` with `{"expectedRevision":"<current revision>"}`.
   Activation is allowed from `registered` or `inactive`; deactivation
   requires `active`. The revision changes on each transition. After a lost
   reply or a `409`, use `GET /v1/registry/observer/registration` to reconcile
  the current phase and revision before deciding whether to submit again.
   A `503` during a write can also leave its outcome unknown; reconcile when
   access returns. `GET /v1/registry/observer` returns active metadata or
   `404`. Health and contract references are descriptive and bundle-relative.

To withdraw host approval, stop the registry and remove the approval, or
replace reviewed startup inputs before restarting. A different publisher
cannot adopt an existing scope record. The previous registry had no persistent
state to migrate: submit the same reviewed bundle and explicitly choose the
initial intent. Rolling back to #277 leaves the collection untouched but
returns to in-memory discovery; a later upgrade with the same approval reads
the persisted intent again. Back up or restore the Registry collection with
its trusted approval inputs; decide whether its recovered intent is still
wanted before reconnecting any future controller. There are no broker writes
or changes to existing deployment grants to migrate or roll back.

## Broker permission evidence

The active management response includes a plan derived from the verified scope
and the pinned bundle policy. The plan uses the existing business stream and
the exact Article Registered v1 subject for that tenant, one stable pull durable
name scoped to the tenant and organization, and the SDK reply inbox prefix.
It lists only INFO, pull, ACK and reply-inbox access. Neither the Registry nor
the manifest can install it. A trusted operator would separately have to
review the runtime and verify the actual consumer settings and filter before
provisioning any access.

The broker boundary is tenant-level. The SDK observer checks the organization
and source in the envelope after receiving a delivery. That check does not
keep same-tenant messages out of an untrusted process. This synthetic plan
requires an isolated account with a dedicated reply inbox and only approved
organization data on the assigned Article subject. It does not authorize an
external principal on a shared tenant stream containing private data.

The integration test submits the unmodified SDK bundle over authenticated
HTTP, checks scope, revisions and restart, and uses the returned active plan
as the observer ACL on a disposable JetStream broker. It checks INFO, pull
and ACK, and broker denial of direct business publication/subscription,
foreign durable access, raw stream reads, administration and unrelated inbox
subscriptions. It also checks that deactivation leaves the independently
installed fixture ACL intact.

```sh
scratch=$(mktemp -d)
python3 -m venv "$scratch/venv"
"$scratch/venv/bin/python" -m pip install --require-hashes -r tests/integration/requirements-observer.txt
cargo build --locked -p registry
"$scratch/venv/bin/python" tests/integration/observer_registry.py
```

The test uses disposable, loopback-only Docker MongoDB and JetStream fixtures.
Without Docker, set `OBSERVER_TEST_MONGO_URI` to a fresh, disposable loopback
MongoDB instance and `OBSERVER_TEST_NATS_SERVER` to a verified native NATS
2.12.15 binary. The test owns the native broker process and its scratch store.

## Platform integration still required

Operational activation requires a separate Platform gate: verify the reviewed
runtime artifact and deployment identity, prove organization data isolation,
provision and verify the assigned durable and ACL, verify readiness with real
scoped identity, and prove that stop/revocation prevents further consumption.
The existing Master Data manifest path is independent. The broader
requirements in #20, #3, #189 and #191 remain open.

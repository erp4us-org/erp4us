# Reviewed Article observer lifecycle intent

This backend-only slice extends the discovery proof in
[#276](https://github.com/erp4us-org/erp4us/issues/276) and the persisted intent
in [#281](https://github.com/erp4us-org/erp4us/pull/281) with an
[external access refusal](https://github.com/erp4us-org/erp4us/issues/284).
It covers one Python Article observer manifest bundle from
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
metadata discoverable. Deactivation hides it from subsequent discovery reads.
`phase` is the desired discovery state; `observedState` is always `unknown`.
A successful command does not apply or revoke permissions, start or stop a
process, or report runtime health.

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

## External Article event access is blocked

Master Data authorizes Article registration in the verified tenant and
organization, then writes the article and its outbox event in one transaction.
The [owner's event builder](../../services/master-data/src/store.rs) routes
Article Registered v1 to
`v1.business.<tenant-uuid>.master-data.event.article.registered.v1`.
[Article Delivery](../../services/article-delivery/src/main.rs) publishes to
`ERP4US_BUSINESS_EVENTS_V1`; the organization is recorded in the envelope and
headers. An exact tenant filter excludes another tenant, but selects events
for every organization on that tenant subject. An organization-specific
durable name only labels a consumer. The SDK's envelope check happens after
delivery and cannot authorize access.

The v1.2 draft management response reports
`runtimeBlocker: "organization_isolation_unavailable"` while discovery intent
is active. The server never returns the optional historical `grantPlan`.
Clients must treat the active phase, discovery metadata and any cached plan
from #281 as insufficient to start an external runtime or materialize an ACL.
Registered and inactive phases omit the blocker because discovery intent is
absent; neither permits access. There is no single-organization exception
inferred from current stream contents. Existing persisted records require no
migration: active records immediately report the blocker when read after
upgrade. A rollback to a version that still emits the synthetic plan must
keep external access disabled and discard that plan too.

The existing integration suite registers real Articles in two organizations
of one synthetic tenant plus a second tenant, runs the normal relay and
inspects the retained events as a trusted fixture provisioner. It checks
that the same-tenant filter selects both organizations but excludes the
second tenant, and that an observer with no grant is denied direct
subscriptions, consumer access and raw reads. The legitimate scoped operator
can activate discovery and recover that intent after restart, but receives
no broker grant. There is no positive external event-access case on this route
because organization isolation cannot be enforced there.

```sh
scratch=$(mktemp -d)
python3 -m venv "$scratch/venv"
"$scratch/venv/bin/python" -m pip install --require-hashes -r tests/integration/requirements-observer.txt
cargo build --locked -p registry -p master-data -p article-delivery
"$scratch/venv/bin/python" tests/integration/observer_registry.py
```

The test uses disposable, loopback-only Docker MongoDB and JetStream fixtures.
Without Docker, set `OBSERVER_TEST_MONGO_URI` and
`OBSERVER_TEST_MASTER_DATA_MONGO_URI` to fresh, disposable loopback MongoDB
replica-set connections with database-local `readWrite` access to `registry`
and `master_data` respectively. Set `OBSERVER_TEST_NATS_SERVER` to a verified
native NATS 2.12.15 binary. The test owns the native broker and its scratch store.

## Platform integration still required

Operational activation requires a separate Platform gate: verify the reviewed
runtime artifact and deployment identity and use an independently reviewed
owner-side, organization-isolated event boundary before provisioning any
external durable or ACL. Verify readiness with real scoped identity and
prove that stop/revocation prevents further consumption.
The existing Master Data manifest path is independent. The broader
requirements in #20, #3, #189 and #191 remain open.

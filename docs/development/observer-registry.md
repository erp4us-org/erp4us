# Reviewed Article observer discovery

This backend-only slice for [#276](https://github.com/erp4us-org/erp4us/issues/276)
covers one Python Article observer manifest bundle from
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

Registration stages the record. Activation makes it discoverable. Deactivation
hides it immediately from subsequent discovery reads. These are separate
operator actions, with audit events on successful transitions. This development
slice is single-instance and in-memory: restart clears registration and
discovery and requires explicit re-registration and activation. Transition
events go to JSON stdout; capture that stream with the operator's protected log
collector if a record must survive restart. Do not attach it to a production
ingress or run replicas behind a load balancer.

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
   plus `ERP4US_REGISTRY_PORT` set to the chosen loopback port. Missing or
   invalid approval prevents startup.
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
   `GET /v1/registry/observer` returns active metadata or `404`. The health
   and contract references in the manifest are descriptive and bundle-relative.

To withdraw host approval, stop the registry and remove the approval, or
replace reviewed startup inputs before restarting. No database or existing
consumer migration is required. The local synthetic proof uses the unmodified
SDK bundle bytes and the real registry HTTP and identity paths:

```sh
cargo build --locked -p registry
python3 tests/integration/observer_registry.py
```

## Platform integration still required

Operational activation requires a separate Platform gate: verify the reviewed
runtime artifact and deployment identity, provision the assigned tenant's
existing Article durable and its exact `INFO`, pull, ACK and reply-inbox
grants, enforce the assigned organization in the observer, verify readiness
with real scoped identity, and prove that stop/revocation prevents further
consumption. Discovery deactivation only removes metadata. The Backend does
not start or stop a container, issue identities or credentials, grant broker
access, or attest runtime health. The existing Master Data manifest path is
independent. The broader requirements in #20, #3, #189 and #191 remain open.

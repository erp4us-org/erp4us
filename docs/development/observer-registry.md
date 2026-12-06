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
discovery and requires explicit re-registration and activation. Do not attach
it to a production ingress or run replicas behind a load balancer.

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

# Backend component versions

[Maintainer decision #617](https://github.com/erp4us-org/erp4us/issues/617).
Version deployable components independently using the package's SemVer in
`services/<name>/Cargo.toml`. At the completion of a coherent `0.x` functional
change, bump the patch for a fix or the minor for a feature. An explicitly
reviewed incompatible pre-1.0 component change also needs at least a minor
bump; the existing contract compatibility and migration rules still apply.
Docs-only changes and intermediate checkpoints do not need a component bump.
Update `Cargo.lock` with the manifest and record the reason, interface impact
and compatibility in the component's lightweight change notes. Use actual
repository history; do not assign retroactive versions. A version bump does
not publish artifacts, create a release or tag, or authorize deployment.

| Identifier | Answers |
|---|---|
| Product release version | Which reviewed Platform bundle was installed? |
| Service package version | Which independently versioned component was built? |
| REST/NATS contract versions | Which wire interfaces does it support? |
| Git revision | Which exact source was used? |
| OCI manifest/index digest | Which exact distributable image artifact was selected? |
| Engine image configuration digest | Which local image configuration underlies a replica? |

Use the shared SDK metadata helper when a compatible merged revision is
available. Report the build SHA and timestamp only if actually injected.
Report SDK dependencies from the service's resolved build graph and
`Cargo.lock`, with each crate's own version and exact Git revision. A
workspace pin, an image tag, or the latest SDK revision is not provenance
for an observed service. Preserve reviewed immutable SDK pins; when changing
one, reconcile the manifests, lock and shared wire evidence together.

## Inventory at Backend `366a66be9f99`

Master Data was `0.2.0`. Article Delivery, Diagnostics, Documents, Inventory,
Manufacturing, Procurement, Registry and Sales were `0.1.0`. The Diagnostics
baseline already included legacy runtime/logs and restart, a configured
service/MongoDB catalog, and JetStream metadata. Its first tracked bump for
Platform v2 ingestion is recorded in its
[change notes](../../services/diagnostics/CHANGELOG.md).

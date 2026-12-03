# CI service catalog

`services/catalog.json` is the canonical inventory of backend Dockerfiles used by CI. Add a service entry when introducing `services/<name>/Dockerfile`. CI rejects missing, duplicate or stale entries. Each entry selects its native architectures and whether the existing runtime-image action generates SBOM/provenance evidence. AMD64 images are built once and transferred only within the same workflow run; ARM64 evidence is generated independently. Existing Compose test scenarios remain explicit until their dependencies are separately modeled and tested. A catalog entry does not automatically create business integration tests.

The artifact loader checks the archive checksum, source revision, target architecture, runtime config and uncompressed layer digests. The single-platform export may change the outer OCI index identity; it must not change the actual runtime config or layers. No artifact is promoted to a release or shared across PR runs.

# RFC: Platform release trust v1 (proposed)

An operator selecting a release needs to know whether the exact manifest and its image digests came from a signer authorized for the deployment channel. This proposal for [#143](https://github.com/erp4us-org/erp4us/issues/143) adds an offline verification boundary to `erpctl`. An operator can verify a nightly manifest against a provisioned nightly signer; a correctly signed preview manifest or a signature from a different workflow does not authorize that installation.

## Trust pin and policy

Provision the current policy's exact-byte SHA-256 (`--trust-sha256`, 64 lowercase hex characters) independently of release delivery, using trusted operator configuration or a reviewed `erpctl` distribution. The pin authenticates the policy (`--trust-policy`); the policy may be transported alongside artifacts only when the pin is independently provisioned. Neither the manifest nor its signature can select a policy or pin. Missing or invalid input fails closed; there is no download, default key, or trust on first use.

The policy is UTF-8 JSON, at most 64 KiB, with exactly these required fields:

| Field | Meaning |
|---|---|
| `schema_version` | Integer `1`. |
| `valid_from`, `expires_at` | UTC RFC 3339 instants. The local trusted system clock must satisfy `valid_from <= now < expires_at`. |
| `signers` | Nonempty list of records with unique `id` and `public_key`. |

Each record contains `id` (nonempty lowercase letters/digits with hyphen separators), `public_key` (32-byte raw Ed25519 public key, lowercase hex), `channel` (`nightly`, `preview` or `stable`), `workflow` (exact, case-sensitive workflow identity, printable ASCII without spaces, e.g. `https://github.com/erp4us-org/erp4us/.github/workflows/publish.yml@refs/heads/main`), and `revoked` (boolean). There are no wildcard matches. A signing key is dedicated to that workflow and channel.

## Signed release statement

The `--signature` file for `release verify`, `install` and `update` artifact commands is a UTF-8 JSON object at most 8 KiB. It contains exactly `schema_version` (integer `1`), `signer` (policy signer ID), `workflow`, `channel`, `manifest_sha256` (64 lowercase hex digits), and `signature` (64 raw Ed25519 bytes encoded as 128 lowercase hex digits).

The Ed25519 message is the ASCII prefix `erp4us-release-authority-v1` followed by a NUL; then the ASCII values `signer`, `workflow` and `channel`, each followed by a NUL; then the 32 raw bytes of `manifest_sha256`. JSON whitespace and serialization order in the statement do not affect this signature. The digest covers the exact [manifest](../specifications/platform-release-manifest.md) bytes, including whitespace. Its image references bind the provider to `repository@sha256:…`; OCI digest checks and platform resolution remain the runtime's responsibility.

`erpctl` authenticates and checks the policy before accepting a signer. It checks the statement against that policy and the independently selected channel, verifies its signature, compares the manifest digest, and only then parses the manifest. The manifest's channel must also match. Nothing supplied solely by the artifact can authorize Docker access. Compatibility, exact installed-release matching and image-set checks still apply to provider operations. `release verify --output json` reports the manifest summary in `release` and the authenticated exact-byte digest in `manifest_sha256`. CLI verification denials use `trust_policy_io` (exit 3), `trust_policy_mismatch` or `release_trust_denied` (exit 4), or `invalid_release_trust` (exit 6), in addition to the manifest and signature errors.

The signature proves possession of the key assigned to the workflow; it does not attest that GitHub ran the workflow. [#144](https://github.com/erp4us-org/erp4us/issues/144) must restrict key use to the reviewed publishing workflow and establish CI evidence binding tested artifacts to the release. Provision the verifier itself through a trusted distribution; this check does not bootstrap trust in a downloaded `erpctl` binary. No official keys, trust pin, or publishing authority are provisioned by this proposal. `release validate` retains its existing format/digest/signature diagnostics and cannot authorize provider operations.

## Compatibility and alternatives

A bare public-key pin cannot express workflow/channel policy, its expiry or key revocation. An online identity verifier would need a separate approved choice of CI issuer, verification roots and offline evidence policy. The proposed offline verifier reuses Ed25519, requires independent pin distribution, and supports self-hosted trust. It changes the draft install and update CLI: replace `--public-key` with the policy and pin and obtain a new statement over the original manifest bytes. The manifest wire format and installed state do not change; there is no data migration or raw-signature fallback. See the [operator runbook](../development/erpctl.md#install-the-development-stack).

## Rotation and revocation

Distribute a new policy and its new pin as one operator-controlled configuration change. For planned rotation, provision an overlap policy listing the old and new keys, switch the workflow's signer, and then remove or revoke the old key in a fresh policy. Both update manifests are verified against the current policy; if an installed manifest's old signer is no longer trusted, obtain a new authorized statement over those same manifest bytes before upgrading.

On compromise, distribute a replacement pin with the key revoked (or removed); replace any previous pin in operator configuration. The verifier is offline: it cannot discover revocations, and a deliberately retained old pin can still authorize its unexpired policy. Expiry bounds this window for disconnected operators. Pin selection and clock integrity belong to the operator; never revert to an old pin to work around denial. It is not a continuous runtime revocation mechanism: existing start/stop, backup restore and update recovery operate on protected local state for previously committed images, without accepting new release artifacts.

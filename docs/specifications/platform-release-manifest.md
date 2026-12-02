# Platform release manifest v1 (proposed)

An operator needs to select one compatible release, not resolve independent service tags. This is the proposed metadata boundary for the deployment lifecycle ([#142](https://github.com/erp4us-org/erp4us/issues/142), [PLT-002](../requirements/catalog/PLT.yaml)). Review the release trust and publishing policy separately in [#143](https://github.com/erp4us-org/erp4us/issues/143) and [#144](https://github.com/erp4us-org/erp4us/issues/144). This format does not authorize publishing, installing or running code.

The manifest is a UTF-8 JSON object, at most 1 MiB. All fields are required; unknown fields are rejected by this v1 reader. An incompatible format needs an explicit new schema version with a compatible reader, not silent reinterpretation.

| Field | Meaning |
|---|---|
| `schema_version` | Integer `1`. Format version, independent of the platform version. |
| `platform_version` | Exact SemVer release identifier, without build metadata. Stable requires a normal version; preview and nightly require a pre-release version. |
| `channel` | `nightly` (tested development), `preview` (test installations), or `stable` (approved production). Channel selection and acceptance are separate from discovery. |
| `git_commit`, `created_at` | Full 40-digit lowercase hexadecimal commit ID and UTC RFC 3339 creation instant. |
| `images` | Nonempty list with unique `service`, SemVer `service_version`, lowercase fully qualified `repository` (registry hostname or IPv4, optional port, no tags or digest in the path) and a `sha256:` digest with 64 lowercase hexadecimal digits. The runtime reference is `repository@digest`. |
| `database_schemas`, `protocol_versions` | Nonempty lists of `component` and exact SemVer `version`; names must be unique within each list. Versions describe independent owner contracts. |
| `demo_dataset_version` | Exact SemVer for the compatible seed bundle, or `null` when the release supplies none. |
| `min_erpctl_version`, `compatible_architectures` | Minimum SemVer client version and a nonempty list of unique architectures (`amd64`, `arm64`). The publisher needs to prove component coverage for the declared architectures. |
| `upgrade_paths` | A list of explicitly rehearsed direct sources (`from`, exact older SemVer without build metadata) and `migration` (`none`, `backup_required`, `offline_backup_required`). Empty means no declared upgrade. An already selected identical platform version is not an upgrade. No downgrade or implicit transitive path is authorized. |
| `release_notes` | Nonblank public release notes. Do not include secrets, private endpoints or operator configuration. |

Service and component identifiers consist of lowercase ASCII letters and digits, with hyphens between nonempty segments. Repository paths permit dots, hyphens or underscores between lowercase alphanumeric segments. Review metadata alongside the actual CI inventory: a well-formed manifest alone does not prove that the image set is complete, the registry is trusted, the images are available, or a migration actually ran.

## Validate locally

```sh
cargo build --locked -p erpctl
target/debug/erpctl version
target/debug/erpctl release validate crates/erpctl/tests/fixtures/nightly.json \
  --channel nightly --from 0.1.0 --output json
```

The example is synthetic and cannot be deployed. `--sha256 <hex>` compares the raw file bytes with a digest obtained through a separately trusted channel. A digest served beside an untrusted file cannot authenticate it.

To check a detached Ed25519 signature, pass `--signature <file> --public-key <hex>`. The public key is the 32-byte raw, independently provisioned trust pin represented in lowercase hex. The signature is exactly 64 raw bytes and signs the ASCII domain `erp4us-release-manifest-v1` followed by a NUL and the 32 raw SHA-256 bytes of the exact JSON file. This domain prefix separates release-manifest signatures from other uses of the same key. Do not fetch a trust pin from the same untrusted release metadata. Origin policy, key provisioning and rotation, freshness, and trusted CI provenance remain outside local validation. JSON distinguishes `digest_checked` and `signature_checked`; either can be false.

Successful JSON goes to stdout; execution errors go to stderr with `code` and `message`. Exit codes: `0` success, `1` internal/output failure, `2` argument usage error (standard CLI diagnostics), `3` input I/O, `4` digest or signature mismatch, `5` incompatible release, `6` invalid manifest, digest or signature input. Commands are read-only and non-interactive.

## Rehearse signing offline

Run `python3 tests/integration/erpctl_signing.py --erpctl target/debug/erpctl` with OpenSSL 3 available. The rehearsal generates temporary Ed25519 keys, calls `scripts/sign-release-manifest.py` on a synthetic fixture, and verifies the detached signature with the real CLI. It also checks that a mismatched pin or channel leaves no output, an existing signature is preserved, and modified manifest bytes are rejected.

The helper takes a local test PEM key, an independently supplied hex public pin, a manifest, an expected channel and a new signature path. It validates one snapshot of the input, verifies the result before creating the destination, and does not print tool diagnostics or take private key material on the command line. Use a private, operator-controlled working directory and ephemeral test keys only. This is not a trusted signing service; it has no CI-provenance gate or publishing credentials.

## Publication and deployment boundaries

```mermaid
flowchart LR
  CI[Required CI and image builds] --> Signed[Signed release manifest and provenance]
  Signed --> Verify[Independent operator verification]
  Verify --> Plan[Compatibility and deployment planning]
  Plan --> Apply[Privileged provider with fixed rollout definitions]
```

Local validation, offline test signing and verification against independently supplied trust pins are implemented here. Future publishing must prove tested image digests, signing identity, approval and manifest completeness before publication. Future providers must verify origin and bind the selected manifest and release-owned rollout inputs to the deployment plan before any privileged operation. These obligations apply to both demo and production; there is no unsigned demo shortcut.

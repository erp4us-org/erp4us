use std::{io, process::Command};

use ed25519_dalek::SigningKey;
use erpctl::release::{
    Architecture, Channel, Manifest, ReleaseError, SignatureCheck, TrustPolicy, VerifiedManifest,
};
use semver::Version;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod support;
use support::{WORKFLOW, policy, signer_rule, statement};

const FIXTURE: &[u8] = include_bytes!("fixtures/nightly.json");
const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/nightly.json");
const SHA256: &str = "08848bb20c15ed260e32f31b1063ff6811a73d04cf86fcb689eb107c06c8f353";
const PUBLIC_KEY: &str = "04510b3675c3f4cfcb0dbb383f8f54e1187a2cd9719827a1252be8622633cf37";
const DETACHED_SIGNATURE: &str = concat!(
    "507a0e72398dbfe876d5df08d5ba89da7212248c34a10429d6059e20d7fbf5ec1b",
    "e0a616b17ad3d0ac8bd6e2bcd90c9ea082127ac603785191f6e3e8ab15ba01",
);

#[test]
fn accepts_a_pinned_manifest_and_its_declared_upgrade() {
    let manifest = Manifest::read(FIXTURE, Some(SHA256), None).unwrap();
    let version = Version::new(0, 1, 0);
    manifest
        .check_selection(Some(Channel::Nightly), &version, Some(&version))
        .unwrap();
    manifest
        .check_selection(None, &version, Some(manifest.summary().platform_version))
        .unwrap();
}

#[test]
fn rejects_unknown_or_ambiguous_release_data() {
    let fixture: Value = serde_json::from_slice(FIXTURE).unwrap();
    for (field, invalid) in [
        ("schema_version", json!(2)),
        ("git_commit", json!("main")),
        ("created_at", json!("2026-02-30T00:00:00Z")),
        ("channel", json!("stable")),
        ("compatible_architectures", json!(["amd64", "amd64"])),
        (
            "upgrade_paths",
            json!([{"from": "0.3.0", "migration": "none"}]),
        ),
        (
            "images",
            json!([fixture["images"][0], fixture["images"][0]]),
        ),
    ] {
        let mut bad = fixture.clone();
        bad[field] = invalid;
        assert!(
            Manifest::read(bad.to_string().as_bytes(), None, None).is_err(),
            "{field}"
        );
    }
    for (field, value) in [("digest", "latest"), ("repository", "ghcr.io/a/b:latest")] {
        let mut bad = fixture.clone();
        bad["images"][0][field] = json!(value);
        assert!(matches!(
            Manifest::read(bad.to_string().as_bytes(), None, None),
            Err(ReleaseError::InvalidField("images"))
        ));
    }
}

#[test]
fn rejects_substitution_and_bounds_manifest_reads() {
    let mut changed = FIXTURE.to_vec();
    changed.push(b'\n');
    assert!(matches!(
        Manifest::read(changed.as_slice(), Some(SHA256), None),
        Err(ReleaseError::DigestMismatch)
    ));
    assert!(matches!(
        Manifest::read(io::repeat(b' '), None, None),
        Err(ReleaseError::TooLarge)
    ));
}

#[test]
fn verifies_a_detached_signature_and_rejects_substituted_bytes_or_wrong_signer() {
    let signature = hex::decode(DETACHED_SIGNATURE).unwrap();
    let check = SignatureCheck::read(PUBLIC_KEY, signature.as_slice()).unwrap();
    Manifest::read(FIXTURE, Some(SHA256), Some(&check)).unwrap();
    let mut changed = FIXTURE.to_vec();
    changed.push(b'\n');
    assert!(matches!(
        Manifest::read(changed.as_slice(), None, Some(&check)),
        Err(ReleaseError::SignatureMismatch)
    ));

    let unrelated = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    let check = SignatureCheck::read(unrelated, signature.as_slice()).unwrap();
    assert!(matches!(
        Manifest::read(FIXTURE, None, Some(&check)),
        Err(ReleaseError::SignatureMismatch)
    ));
    assert!(matches!(
        SignatureCheck::read(PUBLIC_KEY, io::repeat(b' ')),
        Err(ReleaseError::InvalidSignature)
    ));
}

#[test]
fn plan_checks_architecture_and_distinguishes_same_version() {
    let key = SigningKey::from_bytes(&[42; 32]);
    let policy = pinned_policy(&policy(vec![signer_rule("old", &key)]));
    let signed = statement(FIXTURE, "old", WORKFLOW, "nightly", &key).to_string();
    let release =
        VerifiedManifest::read(FIXTURE, signed.as_bytes(), &policy, Channel::Nightly).unwrap();
    let client = Version::new(0, 1, 0);
    let current = Version::parse("0.2.0-nightly.1").unwrap();
    assert!(matches!(
        release.plan_update(Channel::Nightly, &client, &current, Architecture::Arm64),
        Err(ReleaseError::UnsupportedArchitecture)
    ));
    let same = release
        .plan_update(Channel::Nightly, &client, &current, Architecture::Amd64)
        .unwrap();
    assert_eq!(
        serde_json::to_value(same).unwrap()["change"],
        json!({"action": "same_version"})
    );
}

#[test]
#[cfg(all(unix, target_arch = "x86_64"))]
fn cli_plans_a_signed_upgrade_without_modifying_deployment() {
    let files = tempfile::tempdir().unwrap();
    let root = files.path().join("deployment");
    let registered = Command::new(env!("CARGO_BIN_EXE_erpctl"))
        .arg("--root")
        .arg(&root)
        .args(["init", "--profile", "demo"])
        .output()
        .unwrap();
    assert!(registered.status.success());
    let config_file = root.join("deployment.json");
    let before = std::fs::read(&config_file).unwrap();
    let key = SigningKey::from_bytes(&[42; 32]);
    let signature = files.path().join("fixture.sig");
    let mut signed = statement(FIXTURE, "old", WORKFLOW, "nightly", &key);
    std::fs::write(&signature, signed.to_string()).unwrap();
    let trust_policy = files.path().join("policy.json");
    let policy = policy(vec![signer_rule("old", &key)]).to_string();
    let pin = hex::encode(Sha256::digest(policy.as_bytes()));
    std::fs::write(&trust_policy, policy).unwrap();

    let plan = |from: &str| {
        Command::new(env!("CARGO_BIN_EXE_erpctl"))
            .arg("--root")
            .arg(&root)
            .args([
                "update",
                "plan",
                "--output",
                "json",
                "--from",
                from,
                "--manifest",
                FILE,
                "--signature",
            ])
            .arg(&signature)
            .arg("--trust-policy")
            .arg(&trust_policy)
            .args(["--trust-sha256", &pin])
            .output()
            .unwrap()
    };
    let accepted = plan("0.1.0");
    assert!(accepted.status.success(), "{:?}", accepted.stderr);
    let json: Value = serde_json::from_slice(&accepted.stdout).unwrap();
    assert_eq!(json["from"], "0.1.0");
    assert_eq!(json["to"], "0.2.0-nightly.1");
    assert_eq!(json["change"]["migration"], "offline_backup_required");
    assert_eq!(
        json["images"][0]["reference"],
        "ghcr.io/example/master-data@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    );

    let denied = plan("0.1.1");
    assert_eq!(denied.status.code(), Some(5));
    assert!(denied.stdout.is_empty());
    signed["signature"] = json!("00".repeat(64));
    std::fs::write(&signature, signed.to_string()).unwrap();
    assert_eq!(plan("0.1.0").status.code(), Some(4));
    assert_eq!(std::fs::read(config_file).unwrap(), before);
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
}

fn pinned_policy(document: &Value) -> TrustPolicy {
    let bytes = serde_json::to_vec(document).unwrap();
    let pin = hex::encode(Sha256::digest(&bytes));
    TrustPolicy::read(bytes.as_slice(), &pin).unwrap()
}

#[test]
fn release_authority_checks_signer_workflow_channel_and_exact_manifest() {
    let key = SigningKey::from_bytes(&[42; 32]);
    let outsider = SigningKey::from_bytes(&[43; 32]);
    let trust = pinned_policy(&policy(vec![signer_rule("release", &key)]));
    let signed = statement(FIXTURE, "release", WORKFLOW, "nightly", &key);
    let verify = |manifest, claim: &Value, channel| {
        VerifiedManifest::read(manifest, claim.to_string().as_bytes(), &trust, channel)
    };
    assert!(verify(FIXTURE, &signed, Channel::Nightly).is_ok());
    assert!(matches!(
        verify(FIXTURE, &signed, Channel::Preview),
        Err(ReleaseError::UnauthorizedSigner)
    ));
    for (id, workflow, channel) in [
        ("outsider", WORKFLOW, "nightly"),
        ("release", "different-workflow", "nightly"),
        ("release", WORKFLOW, "preview"),
    ] {
        let claim = statement(FIXTURE, id, workflow, channel, &key);
        assert!(matches!(
            verify(FIXTURE, &claim, Channel::Nightly),
            Err(ReleaseError::UnauthorizedSigner)
        ));
    }
    let forged = statement(FIXTURE, "release", WORKFLOW, "nightly", &outsider);
    assert!(matches!(
        verify(FIXTURE, &forged, Channel::Nightly),
        Err(ReleaseError::SignatureMismatch)
    ));
    let rewritten = statement(FIXTURE, "release", "different-workflow", "nightly", &key);
    let mut rewritten = rewritten;
    rewritten["workflow"] = json!(WORKFLOW);
    assert!(matches!(
        verify(FIXTURE, &rewritten, Channel::Nightly),
        Err(ReleaseError::SignatureMismatch)
    ));
    let mut changed: Value = serde_json::from_slice(FIXTURE).unwrap();
    changed["images"][0]["digest"] = json!(format!("sha256:{}", "a".repeat(64)));
    let bytes = changed.to_string();
    assert!(matches!(
        verify(bytes.as_bytes(), &signed, Channel::Nightly),
        Err(ReleaseError::DigestMismatch)
    ));
    let mut rewritten_digest = signed.clone();
    rewritten_digest["manifest_sha256"] = json!(hex::encode(Sha256::digest(bytes.as_bytes())));
    assert!(matches!(
        verify(bytes.as_bytes(), &rewritten_digest, Channel::Nightly),
        Err(ReleaseError::SignatureMismatch)
    ));
    changed["channel"] = json!("preview");
    let bytes = changed.to_string();
    let wrong_manifest_channel = statement(bytes.as_bytes(), "release", WORKFLOW, "nightly", &key);
    assert!(matches!(
        verify(bytes.as_bytes(), &wrong_manifest_channel, Channel::Nightly),
        Err(ReleaseError::ChannelMismatch)
    ));
    assert!(matches!(
        verify(b"substituted invalid JSON", &signed, Channel::Nightly),
        Err(ReleaseError::DigestMismatch)
    ));
}

#[test]
fn policy_rotation_requires_a_new_pin_and_denies_stale_or_revoked_trust() {
    let old = SigningKey::from_bytes(&[42; 32]);
    let new = SigningKey::from_bytes(&[43; 32]);
    let old_rule = signer_rule("old", &old);
    let new_rule = signer_rule("new", &new);
    let original = policy(vec![old_rule.clone()]);
    let original_pin = hex::encode(Sha256::digest(original.to_string().as_bytes()));
    let overlap = policy(vec![old_rule, new_rule]);
    let trust = pinned_policy(&overlap);
    let old_statement = statement(FIXTURE, "old", WORKFLOW, "nightly", &old).to_string();
    let new_statement = statement(FIXTURE, "new", WORKFLOW, "nightly", &new).to_string();
    let verify = |trust: &TrustPolicy, signed: &str| {
        VerifiedManifest::read(FIXTURE, signed.as_bytes(), trust, Channel::Nightly)
    };
    assert!(matches!(
        TrustPolicy::read(overlap.to_string().as_bytes(), &original_pin),
        Err(ReleaseError::PolicyMismatch)
    ));
    assert!(verify(&trust, &old_statement).is_ok());
    assert!(verify(&trust, &new_statement).is_ok());
    let mut revoked = overlap.clone();
    revoked["signers"][0]["revoked"] = json!(true);
    let current_pin = hex::encode(Sha256::digest(revoked.to_string().as_bytes()));
    assert!(matches!(
        TrustPolicy::read(original.to_string().as_bytes(), &current_pin),
        Err(ReleaseError::PolicyMismatch)
    ));
    let trust = pinned_policy(&revoked);
    assert!(matches!(
        verify(&trust, &old_statement),
        Err(ReleaseError::UnauthorizedSigner)
    ));
    assert!(verify(&trust, &new_statement).is_ok());

    let mut expired = overlap.clone();
    expired["valid_from"] = json!("1999-01-01T00:00:00Z");
    expired["expires_at"] = json!("2000-01-01T00:00:00Z");
    let mut future = overlap;
    future["valid_from"] = json!("2098-01-01T00:00:00Z");
    for inactive in [expired, future] {
        assert!(matches!(
            verify(&pinned_policy(&inactive), &new_statement),
            Err(ReleaseError::InactivePolicy)
        ));
    }
}

#[test]
fn rejects_wrong_channel_old_client_and_undeclared_upgrade() {
    let manifest = Manifest::read(FIXTURE, None, None).unwrap();
    let client = Version::new(0, 1, 0);
    assert!(matches!(
        manifest.check_selection(Some(Channel::Stable), &client, None),
        Err(ReleaseError::ChannelMismatch)
    ));
    assert!(matches!(
        manifest.check_selection(None, &Version::new(0, 0, 9), None),
        Err(ReleaseError::ClientTooOld)
    ));
    assert!(matches!(
        manifest.check_selection(None, &client, Some(&Version::new(0, 1, 1))),
        Err(ReleaseError::UnsupportedUpgrade)
    ));
}

#[test]
fn cli_separates_json_results_from_errors_and_returns_failure_status() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_erpctl"))
            .args(["release", "validate", FILE, "--output", "json"])
            .args(args)
            .output()
            .unwrap()
    };
    let accepted = run(&[]);
    let result: Value = serde_json::from_slice(&accepted.stdout).unwrap();
    assert!(accepted.status.success());
    assert!(accepted.stderr.is_empty());
    assert_eq!(result["digest_checked"], false);
    assert_eq!(result["signature_checked"], false);
    assert_eq!(result["release"]["channel"], "nightly");

    let wrong = "0".repeat(64);
    let rejected = run(&["--sha256", &wrong]);
    let error: Value = serde_json::from_slice(&rejected.stderr).unwrap();
    assert_eq!(rejected.status.code(), Some(4));
    assert!(rejected.stdout.is_empty());
    assert_eq!(error["code"], "digest_mismatch");
    assert!(!String::from_utf8_lossy(&rejected.stderr).contains(&wrong));
}

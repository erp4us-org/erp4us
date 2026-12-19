use std::{io, process::Command};

use nabsctl::release::{
    Architecture, Channel, Manifest, ReleaseError, SignatureCheck, VerifiedManifest,
};
use semver::Version;
use serde_json::{Value, json};

const FIXTURE: &[u8] = include_bytes!("fixtures/nightly.json");
const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/nightly.json");
const SHA256: &str = "67d619d4ed35d8d6c6128f9dd44133e47b375232e7ce13a5106f3b67d0dc7668";
const PUBLIC_KEY: &str = "d6dd91c3e256e69af4334d7e6ec2f51c0da834c0f8221bcc2fc58c26c15d6133";
const DETACHED_SIGNATURE: &str = concat!(
    "a262130c8f02e9c127e0d59141bab6029f9816b96bff3df5af0aef03b1780280d0",
    "bc311bb19fb10d7fb19e492a36215d8aa51156ab74d2f5109cf4cb1281880a",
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
    let signature = hex::decode(DETACHED_SIGNATURE).unwrap();
    let signature = SignatureCheck::read(PUBLIC_KEY, signature.as_slice()).unwrap();
    let release = VerifiedManifest::read(FIXTURE, &signature).unwrap();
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
    let registered = Command::new(env!("CARGO_BIN_EXE_nabsctl"))
        .arg("--root")
        .arg(&root)
        .args(["init", "--profile", "demo"])
        .output()
        .unwrap();
    assert!(registered.status.success());
    let config_file = root.join("deployment.json");
    let before = std::fs::read(&config_file).unwrap();
    let signature = files.path().join("fixture.sig");
    std::fs::write(&signature, hex::decode(DETACHED_SIGNATURE).unwrap()).unwrap();

    let plan = |from: &str| {
        Command::new(env!("CARGO_BIN_EXE_nabsctl"))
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
            .args(["--public-key", PUBLIC_KEY])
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
    std::fs::write(&signature, [0; 64]).unwrap();
    assert_eq!(plan("0.1.0").status.code(), Some(4));
    assert_eq!(std::fs::read(config_file).unwrap(), before);
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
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
        Command::new(env!("CARGO_BIN_EXE_nabsctl"))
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

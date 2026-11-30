use std::{io, process::Command};

use erpctl::release::{Channel, Manifest, ReleaseError, SignatureCheck};
use semver::Version;
use serde_json::{Value, json};

const FIXTURE: &[u8] = include_bytes!("fixtures/nightly.json");
const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/nightly.json");
const SHA256: &str = "08848bb20c15ed260e32f31b1063ff6811a73d04cf86fcb689eb107c06c8f353";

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
    let public_key = "04510b3675c3f4cfcb0dbb383f8f54e1187a2cd9719827a1252be8622633cf37";
    let signature = hex::decode(concat!(
        "507a0e72398dbfe876d5df08d5ba89da7212248c34a10429d6059e20d7fbf5ec1b",
        "e0a616b17ad3d0ac8bd6e2bcd90c9ea082127ac603785191f6e3e8ab15ba01",
    ))
    .unwrap();
    let check = SignatureCheck::read(public_key, signature.as_slice()).unwrap();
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
        SignatureCheck::read(public_key, io::repeat(b' ')),
        Err(ReleaseError::InvalidSignature)
    ));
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

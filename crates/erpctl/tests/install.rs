#![cfg(all(unix, target_arch = "x86_64"))]

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

mod support;
use support::{WORKFLOW, policy, signer_rule, statement};

const BIN: &str = env!("CARGO_BIN_EXE_erpctl");
const MANIFEST: &str = include_str!("fixtures/nightly.json");

#[test]
fn installer_rejects_demo_and_production_before_accessing_any_artifacts() {
    let staging = tempfile::tempdir().unwrap();
    for profile in ["demo", "production"] {
        let root = staging.path().join(profile);
        let cli = |args: &[&str]| {
            Command::new(BIN)
                .arg("--root")
                .arg(&root)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(cli(&["init", "--profile", profile]).status.success());
        let denied = cli(&[
            "install",
            "--output",
            "json",
            "--manifest",
            "absent",
            "--signature",
            "absent",
            "--trust-policy",
            "absent",
            "--trust-sha256",
            "absent",
        ]);
        assert_eq!(denied.status.code(), Some(6));
        assert_eq!(
            serde_json::from_slice::<Value>(&denied.stderr).unwrap()["code"],
            "invalid_install_target"
        );
        for args in [
            &["--output", "json", "backup", "create"][..],
            &["--output", "json", "backup", "restore", "absent", "--yes"],
        ] {
            let denied = cli(args);
            assert_eq!(denied.status.code(), Some(6));
            assert_eq!(
                serde_json::from_slice::<Value>(&denied.stderr).unwrap()["code"],
                "invalid_backup"
            );
        }
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }
}

#[test]
fn install_stages_only_fixed_assets_and_retries_the_same_release() {
    let staging = tempfile::tempdir().unwrap();
    let root = staging.path().join("deployment");
    let manifest = staging.path().join("manifest.json");
    let signature = staging.path().join("manifest.sig");
    let trust_policy = staging.path().join("trust.json");
    let docker = staging.path().join("docker");
    let docker_trace = staging.path().join("trace");
    let local = |args: &[&str]| {
        Command::new(BIN)
            .arg("--root")
            .arg(&root)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(
        local(&["init", "--profile", "development"])
            .status
            .success()
    );

    let phase = || {
        let output = local(&["status", "--output", "json"]);
        assert!(output.status.success());
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["install"]["phase"].clone()
    };
    assert_eq!(phase(), "not_installed");

    let auth = root.join(".dev-auth");
    fs::create_dir(&auth).unwrap();
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["identity-policy.json", "issuer-jwks.json"] {
        fs::write(auth.join(name), "{}").unwrap();
        fs::set_permissions(auth.join(name), fs::Permissions::from_mode(0o644)).unwrap();
    }

    let mut signing_seed = [0; 32];
    signing_seed[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    signing_seed[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    let signing = SigningKey::from_bytes(&signing_seed);
    let policy = policy(vec![signer_rule("release", &signing)]).to_string();
    let trust_pin = hex::encode(Sha256::digest(policy.as_bytes()));
    fs::write(&trust_policy, &policy).unwrap();
    let write_release = |version, changes: bool, path: bool| {
        let mut release: Value = serde_json::from_str(MANIFEST).unwrap();
        release["platform_version"] = json!(version);
        if changes {
            release["release_notes"] = json!("A different signed manifest");
        }
        if path {
            release["upgrade_paths"] = json!([{
                "from": "0.2.0-nightly.1",
                "migration": "offline_backup_required",
            }]);
        }
        release["images"].as_array_mut().unwrap().push(json!({
            "service": "mongo", "service_version": "8.0.38",
            "repository": "docker.io/library/mongo",
            "digest": format!("sha256:{}", "a".repeat(64)),
        }));
        let bytes = serde_json::to_vec(&release).unwrap();
        let signed = statement(&bytes, "release", WORKFLOW, "nightly", &signing);
        fs::write(&manifest, bytes).unwrap();
        fs::write(&signature, signed.to_string()).unwrap();
    };
    write_release("0.2.0-nightly.1", false, false);

    fs::write(
        &docker,
        "#!/bin/sh\n\
         case \"$*\" in '--host unix:///var/run/docker.sock '*);; *) exit 2;; esac\n\
         test -z \"${COMPOSE_FILE-}${DOCKER_HOST-}${DOCKER_CONTEXT-}\" || exit 3\n\
         case \"$*\" in\n\
           *'image pull --platform linux/amd64 '*)\n\
             IFS= read -r state < \"$DOWNLOAD_STATE\";\n\
             case \"$state\" in *'\"phase\":\"started\"'*) ;; *) exit 6 ;; esac;\n\
             printf '%s\\n' \"$7\" >> \"$TRACE\";\n\
             case \"$7\" in ghcr.io/example/master-data@*) test -z \"${FAIL_PULL-}\" && exit 0; exit 1 ;; docker.io/library/mongo@*) exit 0 ;; esac; exit 4 ;;\n\
           '--host unix:///var/run/docker.sock compose '*) ;;\n\
           *) exit 5 ;;\n\
         esac\n\
         case \"$ERP4US_MONGO_IMAGE $ERP4US_MASTER_DATA_IMAGE\" in *'@sha256:'*'@sha256:'*) ;; *) exit 4 ;; esac\n\
         case \"$*\" in\n\
           *'pull --policy always') printf 'pull\\n' >> \"$TRACE\"; test -z \"${FAIL_PULL-}\" ;;\n\
           *'up --detach --no-build --pull never --wait --wait-timeout 90') printf 'up\\n' >> \"$TRACE\" ;;\n\
           *) exit 5 ;;\n\
         esac\n",
    )
    .unwrap();
    fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let install = |extra: &[&str], fail: bool| -> Output {
        let mut command = Command::new(BIN);
        command
            .arg("--root")
            .arg(&root)
            .args(["install", "--output", "json", "--port", &port, "--manifest"])
            .arg(&manifest)
            .arg("--signature")
            .arg(&signature)
            .arg("--trust-policy")
            .arg(&trust_policy)
            .args(["--trust-sha256", &trust_pin])
            .args(extra)
            .env("TRACE", &docker_trace)
            .env("PATH", staging.path())
            .env("COMPOSE_FILE", "ignored")
            .env("DOCKER_HOST", "ignored");
        if fail {
            command.env("FAIL_PULL", "yes");
        }
        command.output().unwrap()
    };
    let download = |extra: &[&str], fail: bool| -> Output {
        let mut command = Command::new(BIN);
        command
            .arg("--root")
            .arg(&root)
            .args(["update", "download", "--output", "json", "--manifest"])
            .arg(&manifest)
            .arg("--signature")
            .arg(&signature)
            .arg("--trust-policy")
            .arg(&trust_policy)
            .args(["--trust-sha256", &trust_pin])
            .args(extra)
            .env("TRACE", &docker_trace)
            .env("PATH", staging.path())
            .env("DOWNLOAD_STATE", root.join("update-download.json"))
            .env("DOCKER_CONTEXT", "ignored")
            .env("DOCKER_HOST", "ignored");
        if fail {
            command.env("FAIL_PULL", "yes");
        }
        command.output().unwrap()
    };
    let denied = |out: Output, code: &str| {
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stderr).unwrap()["code"],
            code
        );
    };
    fs::write(&trust_policy, format!("{policy}\n")).unwrap();
    denied(install(&[], false), "trust_policy_mismatch");
    fs::write(&trust_policy, policy).unwrap();
    let original = fs::read(&manifest).unwrap();
    fs::write(&manifest, b"not the signed manifest").unwrap();
    denied(install(&[], false), "digest_mismatch");
    fs::write(&manifest, original).unwrap();
    assert!(!root.join("operation.lock").exists());
    let dry = install(&["--dry-run"], false);
    assert!(dry.status.success(), "{:?}", dry.stderr);
    assert!(!docker_trace.exists());
    assert!(!root.join("install.intent").exists());
    assert!(!root.join("erpctl.env").exists());

    let lock = root.join("operation.lock");
    fs::write(&lock, "").unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
    let held = fs::File::open(&lock).unwrap();
    held.lock().unwrap();
    assert_eq!(install(&[], false).status.code(), Some(8));
    denied(
        local(&["--output", "json", "backup", "create"]),
        "operation_locked",
    );
    drop(held);
    assert!(!docker_trace.exists());

    let failure = install(&[], true);
    assert_eq!(failure.status.code(), Some(9));
    assert!(root.join("install.intent").exists());
    for path in ["infrastructure", "infrastructure/compose"] {
        let permissions = fs::metadata(root.join(path)).unwrap().permissions();
        assert_eq!(permissions.mode() & 0o077, 0);
    }
    assert!(!root.join("installed.release").exists());
    assert_eq!(phase(), "install_incomplete");
    let credentials = fs::read(root.join("erpctl.env")).unwrap();
    let server = thread::spawn(move || {
        let limit = Instant::now() + Duration::from_secs(5);
        let mut responses = 0;
        while responses < 2 {
            if let Ok((mut socket, _)) = listener.accept() {
                let mut request = [0; 17];
                socket
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                socket.read_exact(&mut request).unwrap();
                assert_eq!(&request, b"GET /health/ready");
                socket
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .unwrap();
                responses += 1;
            }
            assert!(Instant::now() < limit, "no readiness request");
            thread::sleep(Duration::from_millis(10));
        }
    });
    let success = install(&[], false);
    assert!(success.status.success(), "{:?}", success.stderr);
    let available = local(&["--output", "json", "status", "--require-ready"]);
    assert!(available.status.success(), "{:?}", available.stderr);
    assert_eq!(
        serde_json::from_slice::<Value>(&available.stdout).unwrap()["install"]["ready"],
        true
    );
    server.join().unwrap();
    assert!(root.join("installed.release").exists());
    assert_eq!(phase(), "installed");
    let unavailable = local(&["--output", "json", "status", "--require-ready"]);
    assert_eq!(unavailable.status.code(), Some(9));
    assert_eq!(
        serde_json::from_slice::<Value>(&unavailable.stderr).unwrap()["code"],
        "deployment_not_ready"
    );
    assert!(unavailable.stdout.is_empty());
    assert_eq!(fs::read(root.join("erpctl.env")).unwrap(), credentials);
    assert_eq!(
        fs::read_to_string(&docker_trace).unwrap(),
        "pull\npull\nup\n"
    );

    let snapshot = fs::read(root.join("installed.release")).unwrap();
    let result = |out: Output| {
        assert!(out.status.success(), "{:?}", out.stderr);
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(result(download(&[], false))["action"], "already_installed");
    write_release("0.2.0-nightly.1", true, false);
    denied(download(&[], false), "release_version_conflict");
    write_release("0.2.0-nightly.2", false, false);
    denied(download(&[], false), "incompatible_release");
    assert_eq!(install(&[], false).status.code(), Some(8));
    write_release("0.2.0-nightly.2", false, true);
    let signed = fs::read(&signature).unwrap();
    let mut damaged: Value = serde_json::from_slice(&signed).unwrap();
    damaged["signature"] = json!("00".repeat(64));
    fs::write(&signature, damaged.to_string()).unwrap();
    denied(download(&[], false), "signature_mismatch");
    fs::write(&signature, signed).unwrap();
    let dry = result(download(&["--dry-run"], false));
    assert_eq!(dry["action"], "would_download");
    assert_eq!(dry["plan"]["from"], "0.2.0-nightly.1");
    assert_eq!(
        dry["plan"]["change"]["migration"],
        "offline_backup_required"
    );
    let download_status = || result(local(&["--output", "json", "update", "status"]));
    assert!(download_status().is_null());
    let held = fs::File::open(&lock).unwrap();
    held.lock().unwrap();
    denied(download(&[], false), "operation_locked");
    drop(held);
    assert_eq!(
        fs::read_to_string(&docker_trace).unwrap(),
        "pull\npull\nup\n"
    );
    denied(download(&[], true), "update_download_failed");
    assert_eq!(download_status()["phase"], "failed");
    assert_eq!(result(download(&[], false))["action"], "downloaded");
    assert_eq!(download_status()["phase"], "downloaded");
    assert_eq!(download_status()["to"], "0.2.0-nightly.2");
    let refs = format!(
        "docker.io/library/mongo@sha256:{}\nghcr.io/example/master-data@sha256:{}\n",
        "a".repeat(64),
        "0123456789abcdef".repeat(4),
    );
    assert_eq!(
        fs::read_to_string(&docker_trace).unwrap(),
        format!("pull\npull\nup\n{refs}{refs}")
    );
    assert_eq!(fs::read(root.join("installed.release")).unwrap(), snapshot);
    assert_eq!(fs::read(root.join("install.intent")).unwrap(), snapshot);

    let update_status = || local(&["--output", "json", "update", "status", "--recovery"]);
    assert!(result(update_status()).is_null());
    let recorded: Value = serde_json::from_slice(&snapshot).unwrap();
    let actual_digest = recorded["manifest_sha256"].as_str().unwrap();
    let other_digest = "f".repeat(64);
    let marker = root.join("update.incomplete");
    let marker_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&marker)
        .unwrap();
    drop(marker_file);
    let held = fs::File::open(&lock).unwrap();
    held.lock().unwrap();
    for (source, target, recorded_as) in [
        (actual_digest, other_digest.as_str(), "source"),
        (other_digest.as_str(), actual_digest, "target"),
    ] {
        let contents =
            serde_json::to_vec(&serde_json::json!({"source": source, "target": target})).unwrap();
        fs::write(&marker, &contents).unwrap();
        assert_eq!(
            result(update_status()),
            serde_json::json!({
                "release_record": recorded_as, "platform_version": "0.2.0-nightly.1",
                "last_checkpoint": null
            })
        );
        assert_eq!(fs::read(&marker).unwrap(), contents);
    }
    fs::write(
        &marker,
        serde_json::json!({"source": actual_digest, "target": actual_digest}).to_string(),
    )
    .unwrap();
    denied(update_status(), "invalid_install_target");
    assert_eq!(fs::read(root.join("installed.release")).unwrap(), snapshot);
    assert_eq!(
        fs::read_to_string(&docker_trace).unwrap(),
        format!("pull\npull\nup\n{refs}{refs}")
    );
}

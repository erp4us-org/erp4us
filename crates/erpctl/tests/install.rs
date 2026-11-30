#![cfg(all(unix, target_arch = "x86_64"))]

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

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
            "--public-key",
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
    let public = hex::encode(signing.verifying_key().as_bytes());
    let write_release = |version| {
        let mut release: Value = serde_json::from_str(MANIFEST).unwrap();
        release["platform_version"] = json!(version);
        release["images"].as_array_mut().unwrap().push(json!({
            "service": "mongo", "service_version": "8.0.38",
            "repository": "docker.io/library/mongo",
            "digest": format!("sha256:{}", "a".repeat(64)),
        }));
        let bytes = serde_json::to_vec(&release).unwrap();
        let digest = Sha256::digest(&bytes);
        let signed = [b"erp4us-release-manifest-v1\0".as_slice(), &digest].concat();
        fs::write(&manifest, bytes).unwrap();
        fs::write(&signature, signing.sign(&signed).to_bytes()).unwrap();
    };
    write_release("0.2.0-nightly.1");

    fs::write(
        &docker,
        "#!/bin/sh\n\
         case \"$*\" in '--host unix:///var/run/docker.sock compose '*);; *) exit 2;; esac\n\
         test -z \"${COMPOSE_FILE-}${DOCKER_HOST-}\" || exit 3\n\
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
            .args(["--public-key", &public])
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
    let denied = local(&["--output", "json", "backup", "create"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&denied.stderr).unwrap()["code"],
        "operation_locked"
    );
    drop(held);
    assert!(!docker_trace.exists());

    let failure = install(&[], true);
    assert_eq!(failure.status.code(), Some(9));
    assert!(root.join("install.intent").exists());
    assert!(!root.join("installed.release").exists());
    assert_eq!(phase(), "install_incomplete");
    let credentials = fs::read(root.join("erpctl.env")).unwrap();
    let server = thread::spawn(move || {
        let limit = Instant::now() + Duration::from_secs(5);
        loop {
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
                return;
            }
            assert!(Instant::now() < limit, "no readiness request");
            thread::sleep(Duration::from_millis(10));
        }
    });
    let success = install(&[], false);
    assert!(success.status.success(), "{:?}", success.stderr);
    server.join().unwrap();
    assert!(root.join("installed.release").exists());
    assert_eq!(phase(), "installed");
    assert_eq!(fs::read(root.join("erpctl.env")).unwrap(), credentials);
    assert_eq!(
        fs::read_to_string(&docker_trace).unwrap(),
        "pull\npull\nup\n"
    );

    write_release("0.2.0-nightly.2");
    assert_eq!(install(&[], false).status.code(), Some(8));
    assert_eq!(
        fs::read_to_string(&docker_trace).unwrap(),
        "pull\npull\nup\n"
    );
}

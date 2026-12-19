#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_nabsctl");

fn cli(root: &Path) -> Command {
    let mut command = Command::new(BIN);
    command.args(["--output", "json", "--root"]).arg(root);
    command
}

fn run(root: &Path, args: &[&str]) -> Output {
    cli(root).args(args).output().unwrap()
}

fn result(output: Output) -> Value {
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn failure(output: Output, status: i32, code: &str) -> Value {
    assert_eq!(output.status.code(), Some(status));
    assert!(output.stdout.is_empty());
    let body: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(body["code"], code);
    body
}

fn target() -> (tempfile::TempDir, PathBuf) {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("deployment");
    (parent, root)
}

#[test]
fn plan_does_not_create_files_and_demo_init_is_idempotent() {
    let (_parent, root) = target();
    let plan = result(run(&root, &["init", "--profile", "demo", "--dry-run"]));
    assert_eq!(plan["action"], "would_create");
    assert_eq!(plan["channel"], "nightly");
    assert!(plan["deployment_id"].is_null());
    assert!(!root.exists());
    failure(
        run(&root.join("nested"), &["init", "--dry-run"]),
        6,
        "invalid_config",
    );

    let created = result(run(&root, &["init", "--profile", "demo"]));
    assert_eq!(created["action"], "created");
    let config_file = root.join("deployment.json");
    assert_eq!(
        fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&config_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let original = fs::read(&config_file).unwrap();

    let repeated = result(run(&root, &["init", "--profile", "demo"]));
    assert_eq!(repeated["action"], "unchanged");
    assert_eq!(repeated["deployment_id"], created["deployment_id"]);
    assert_eq!(fs::read(config_file).unwrap(), original);
    let config = result(run(&root, &["config", "show"]));
    assert_eq!(config["deployment_id"], created["deployment_id"]);
    assert_eq!(config["profile"], "demo");
    assert_eq!(config["channel"], "nightly");
    assert_eq!(result(run(&root, &["config", "validate"]))["valid"], true);
}

#[test]
fn incompatible_profile_cannot_replace_the_registered_deployment() {
    let (_parent, root) = target();
    failure(
        run(&root, &["init", "--channel", "nightly"]),
        6,
        "invalid_config",
    );
    assert!(!root.exists());
    failure(run(&root, &["config", "validate"]), 7, "not_initialized");
    assert_eq!(result(run(&root, &["init"]))["channel"], "stable");
    let before = fs::read(root.join("deployment.json")).unwrap();
    failure(
        run(&root, &["init", "--profile", "demo"]),
        8,
        "deployment_conflict",
    );
    assert_eq!(fs::read(root.join("deployment.json")).unwrap(), before);
}

#[test]
fn concurrent_initializations_agree_on_one_identity() {
    let (_parent, root) = target();
    let spawn = || {
        cli(&root)
            .arg("init")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let one = spawn();
    let two = spawn();
    let one = result(one.wait_with_output().unwrap());
    let two = result(two.wait_with_output().unwrap());
    assert_eq!(one["deployment_id"], two["deployment_id"]);
    assert_ne!(one["action"], two["action"]);
}

#[test]
fn unsafe_files_and_unrecognized_values_are_not_returned() {
    let (parent, root) = target();
    let sibling = parent.path().join("outside");
    fs::create_dir(&sibling).unwrap();
    symlink(&sibling, &root).unwrap();
    failure(run(&root, &["init"]), 6, "invalid_config");
    failure(run(&root.join("."), &["init"]), 6, "invalid_config");
    assert_eq!(fs::read_dir(sibling).unwrap().count(), 0);
    fs::remove_file(&root).unwrap();

    result(run(&root, &["init"]));
    let config_file = root.join("deployment.json");
    let mut malformed: Value = serde_json::from_slice(&fs::read(&config_file).unwrap()).unwrap();
    malformed["private_example"] = serde_json::json!("must-not-appear-in-output");
    fs::write(&config_file, malformed.to_string()).unwrap();
    let error = failure(run(&root, &["config", "show"]), 6, "invalid_config");
    assert!(!error.to_string().contains("must-not-appear"));
    assert!(!error.to_string().contains("private_example"));
    fs::set_permissions(&config_file, fs::Permissions::from_mode(0o644)).unwrap();
    let error = failure(run(&root, &["config", "show"]), 6, "invalid_config");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("private regular file")
    );
}

#[test]
fn doctor_uses_the_local_daemon_and_redacts_process_output() {
    let (parent, root) = target();
    result(run(&root, &["init", "--profile", "development"]));
    let docker = parent.path().join("docker");
    fs::write(
        &docker,
        "#!/bin/sh\n\
         case \"$1 $2 $3\" in\n\
           'compose version --short') exit 0 ;;\n\
           '--host unix:///var/run/docker.sock version')\n\
             test -z \"${DOCKER_CONTEXT-}${DOCKER_HOST-}\" || exit 2\n\
             if test -n \"${FAIL_DAEMON-}\"; then\n\
               printf '%s\\n' 'synthetic secret diagnostic' >&2\n\
               exit 1\n\
             fi ;;\n\
           *) exit 2 ;;\n\
         esac\n",
    )
    .unwrap();
    fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
    let mut command = cli(&root);
    command
        .arg("doctor")
        .env("PATH", parent.path())
        .env("DOCKER_CONTEXT", "ignored")
        .env("DOCKER_HOST", "ignored");
    let healthy = result(command.output().unwrap());
    assert_eq!(healthy["local_docker"], "reachable");
    let error = failure(
        command.env("FAIL_DAEMON", "1").output().unwrap(),
        9,
        "docker_daemon_unavailable",
    );
    assert!(!error.to_string().contains("synthetic secret"));
}

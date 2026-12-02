use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    config::{DeploymentConfig, Profile, private},
    release::{InstallPlan, pinned_reference},
};

pub mod backup;
pub mod update;

const LOCAL_HOST: &str = "unix:///var/run/docker.sock";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const COMPOSE: &[u8] = include_bytes!("../../../compose.yaml");
const OVERRIDE: &[u8] = include_bytes!("../../../infrastructure/compose/erpctl.override.yaml");
const SCRIPTS: [(&str, &[u8]); 3] = [
    (
        "start-mongo.sh",
        include_bytes!("../../../infrastructure/compose/start-mongo.sh"),
    ),
    (
        "init-master-data.sh",
        include_bytes!("../../../infrastructure/compose/init-master-data.sh"),
    ),
    (
        "init-replica-set.sh",
        include_bytes!("../../../infrastructure/compose/init-replica-set.sh"),
    ),
];

#[derive(Debug, Error)]
pub enum ProbeError {
    #[error("Docker is not installed or is not on PATH")]
    DockerMissing,
    #[error("Docker Compose plugin is unavailable")]
    ComposeUnavailable,
    #[error("cannot reach the local Docker daemon or the operator lacks access")]
    DaemonUnavailable,
    #[error("local Docker probe timed out")]
    Timeout,
    #[error("cannot run the local Docker probe ({0})")]
    Io(io::ErrorKind),
}

#[derive(Debug, Error)]
pub enum InstallError {
    #[error("the current Compose provider supports the development profile only")]
    UnsupportedProfile,
    #[error("another operation holds the deployment lock")]
    Locked,
    #[error(
        "local deployment files are missing, have unsafe permissions, or differ from the expected inputs"
    )]
    UnsafeInput,
    #[error("a different release owns the install intent; use a separate development deployment")]
    ReleaseConflict,
    #[error("no completed installation exists for this deployment")]
    NotInstalled,
    #[error(
        "a restore may have partially modified this deployment; keep it stopped and use a fresh target"
    )]
    RestoreIncomplete,
    #[error("an update may have changed the running service; use update recover before continuing")]
    UpdateIncomplete,
    #[error("cannot access the deployment layout ({0})")]
    Io(io::ErrorKind),
    #[error("Compose operation failed: {0}")]
    Compose(&'static str),
    #[error("Compose operation timed out: {0}")]
    Timeout(&'static str),
    #[error("Master Data did not become ready on its configured loopback port")]
    Readiness,
}

impl From<io::Error> for InstallError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

#[derive(Serialize)]
pub struct InstallResult {
    pub action: &'static str,
    pub project: String,
    pub port: u16,
}

#[derive(Clone, Copy)]
pub enum Control {
    Start,
    Stop,
    Restart,
}

impl Control {
    fn result(self) -> &'static str {
        match self {
            Self::Start => "started",
            Self::Stop => "stopped",
            Self::Restart => "restarted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InstallRecord {
    platform_version: semver::Version,
    manifest_sha256: String,
    port: u16,
    master_data: String,
    mongo: String,
}

#[derive(Serialize)]
pub struct InstallStatus {
    pub phase: &'static str,
    pub platform_version: Option<semver::Version>,
    pub port: Option<u16>,
    pub ready: Option<bool>,
}

pub fn status(root: &Path) -> Result<InstallStatus, InstallError> {
    let root = DeploymentConfig::normalize_root(root).map_err(|_| InstallError::UnsafeInput)?;
    let committed = read_record(&root.join("installed.release"))?;
    let intent = read_record(&root.join("install.intent"))?;
    match (intent, committed) {
        (None, None) => Ok(InstallStatus {
            phase: "not_installed",
            platform_version: None,
            port: None,
            ready: None,
        }),
        (Some(record), None) => Ok(InstallStatus {
            phase: "install_incomplete",
            platform_version: Some(record.platform_version),
            port: Some(record.port),
            ready: None,
        }),
        (Some(intent), Some(record)) if matches_bootstrap(&intent, &record) => Ok(InstallStatus {
            phase: if read_private(&root.join("restore.incomplete"))?.is_some()
                || update::pending(&root)?
            {
                "recovery_required"
            } else {
                "installed"
            },
            platform_version: Some(record.platform_version),
            port: Some(record.port),
            ready: Some(ready(record.port)),
        }),
        _ => Err(InstallError::UnsafeInput),
    }
}

pub fn install(
    config: &DeploymentConfig,
    root: &Path,
    plan: &InstallPlan,
    port: u16,
    dry_run: bool,
) -> Result<InstallResult, InstallError> {
    if config.profile() != Profile::Development {
        return Err(InstallError::UnsupportedProfile);
    }
    if port == 0 || plan.channel != config.channel() {
        return Err(InstallError::UnsafeInput);
    }
    let root = DeploymentConfig::normalize_root(root).map_err(|_| InstallError::UnsafeInput)?;
    let project = format!("erp4us-{}", config.deployment_id().simple());
    let intent = InstallRecord {
        platform_version: plan.platform_version.clone(),
        manifest_sha256: plan.manifest_sha256.clone(),
        port,
        master_data: plan.master_data.clone(),
        mongo: plan.mongo.clone(),
    };
    ensure_operable(&root)?;
    check_intent(&root, &intent)?;
    for name in ["identity-policy.json", "issuer-jwks.json"] {
        check_identity(&root, name)?;
    }
    if dry_run {
        return Ok(InstallResult {
            action: "would_install",
            project,
            port,
        });
    }

    let _lock = lock_operations(&root)?;
    ensure_operable(&root)?;
    check_intent(&root, &intent)?;
    let record = serde_json::to_vec(&intent).map_err(|_| InstallError::UnsafeInput)?;
    if read_record(&root.join("installed.release"))?.is_none() {
        put_fixed(&root, "install.intent", &record)?;
    }
    put_fixed(&root, "erpctl.compose.yaml", COMPOSE)?;
    put_fixed(&root, "erpctl.override.yaml", OVERRIDE)?;
    let scripts = checked_dir(&root, "infrastructure")?;
    let scripts = checked_dir(&scripts, "compose")?;
    for (name, contents) in SCRIPTS {
        put(&scripts, name, contents, true)?;
    }

    let secret_path = root.join("erpctl.env");
    if !secret_path.exists() {
        let password = || format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let env = format!(
            "DEV_MONGO_ROOT_PASSWORD={}\nDEV_MASTER_DATA_PASSWORD={}\n",
            password(),
            password()
        );
        put_fixed(&root, "erpctl.env", env.as_bytes())?;
    }
    let project_runner = Project {
        root: &root,
        name: &project,
        record: &intent,
    };
    project_runner.run(
        "pull",
        &["pull", "--policy", "always"],
        Duration::from_secs(300),
    )?;
    project_runner.run(
        "up",
        &[
            "up",
            "--detach",
            "--no-build",
            "--pull",
            "never",
            "--wait",
            "--wait-timeout",
            "90",
        ],
        Duration::from_secs(105),
    )?;
    wait_ready(port)?;
    put_fixed(&root, "installed.release", &record)?;
    Ok(InstallResult {
        action: "installed",
        project,
        port,
    })
}

pub fn control(
    config: &DeploymentConfig,
    root: &Path,
    action: Control,
) -> Result<InstallResult, InstallError> {
    if config.profile() != Profile::Development {
        return Err(InstallError::UnsupportedProfile);
    }
    let root = DeploymentConfig::normalize_root(root).map_err(|_| InstallError::UnsafeInput)?;
    let _lock = lock_operations(&root)?;
    let record = installed_record(&root)?;
    if matches!(action, Control::Start | Control::Restart) {
        ensure_operable(&root)?;
        check_bootstrap_files(&root)?;
    }
    let project = format!("erp4us-{}", config.deployment_id().simple());
    let runner = Project {
        root: &root,
        name: &project,
        record: &record,
    };
    if matches!(action, Control::Stop | Control::Restart) {
        runner.run(
            "stop",
            &["stop", "--timeout", "20"],
            Duration::from_secs(50),
        )?;
    }
    if matches!(action, Control::Start | Control::Restart) {
        runner.run("start", &["start"], Duration::from_secs(90))?;
        wait_ready(record.port)?;
    }
    Ok(InstallResult {
        action: action.result(),
        project,
        port: record.port,
    })
}

fn installed_record(root: &Path) -> Result<InstallRecord, InstallError> {
    let record = read_record(&root.join("installed.release"))?.ok_or(InstallError::NotInstalled)?;
    if !read_record(&root.join("install.intent"))?
        .is_some_and(|intent| matches_bootstrap(&intent, &record))
    {
        return Err(InstallError::UnsafeInput);
    }
    Ok(record)
}

fn matches_bootstrap(intent: &InstallRecord, record: &InstallRecord) -> bool {
    intent == record
        || (record
            .platform_version
            .cmp_precedence(&intent.platform_version)
            .is_gt()
            && intent.port == record.port
            && intent.mongo == record.mongo)
}

fn check_bootstrap_files(root: &Path) -> Result<(), InstallError> {
    let infrastructure = require_dir(root, "infrastructure")?;
    let scripts = require_dir(&infrastructure, "compose")?;
    for (name, contents) in SCRIPTS {
        if read_fixed(&scripts.join(name), true)?.as_deref() != Some(contents) {
            return Err(InstallError::UnsafeInput);
        }
    }
    for name in ["identity-policy.json", "issuer-jwks.json"] {
        check_identity(root, name)?;
    }
    Ok(())
}

fn ensure_operable(root: &Path) -> Result<(), InstallError> {
    ensure_no_restore(root)?;
    if update::pending(root)? {
        return Err(InstallError::UpdateIncomplete);
    }
    Ok(())
}

fn ensure_no_restore(root: &Path) -> Result<(), InstallError> {
    if read_private(&root.join("restore.incomplete"))?.is_some() {
        return Err(InstallError::RestoreIncomplete);
    }
    Ok(())
}

struct Project<'a> {
    root: &'a Path,
    name: &'a str,
    record: &'a InstallRecord,
}

impl Project<'_> {
    fn run(
        &self,
        operation: &'static str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<(), InstallError> {
        self.run_io(operation, args, timeout, Stdio::null(), Stdio::null())
    }

    fn run_io(
        &self,
        operation: &'static str,
        args: &[&str],
        timeout: Duration,
        stdin: Stdio,
        stdout: Stdio,
    ) -> Result<(), InstallError> {
        let command = self.command(args)?;
        match run_command_with_io(command, timeout, stdin, stdout)? {
            Some(true) => Ok(()),
            Some(false) => Err(InstallError::Compose(operation)),
            None => Err(InstallError::Timeout(operation)),
        }
    }

    fn command(&self, args: &[&str]) -> Result<Command, InstallError> {
        let context = self.root.join("erpctl.compose.yaml");
        let overlay = self.root.join("erpctl.override.yaml");
        if read_private(&context)?.as_deref() != Some(COMPOSE)
            || read_private(&overlay)?.as_deref() != Some(OVERRIDE)
        {
            return Err(InstallError::UnsafeInput);
        }
        let secret =
            read_private(&self.root.join("erpctl.env"))?.ok_or(InstallError::UnsafeInput)?;
        let secret = std::str::from_utf8(&secret).map_err(|_| InstallError::UnsafeInput)?;
        let mut fields = secret.lines();
        let root_password = password_field(fields.next(), "DEV_MONGO_ROOT_PASSWORD=")?;
        let service_password = password_field(fields.next(), "DEV_MASTER_DATA_PASSWORD=")?;
        if fields.next().is_some() {
            return Err(InstallError::UnsafeInput);
        }
        let mut command = local_docker();
        command
            .args(["--host", LOCAL_HOST, "compose"])
            .arg("--project-directory")
            .arg(self.root)
            .arg("--project-name")
            .arg(self.name)
            .arg("--file")
            .arg(context)
            .arg("--file")
            .arg(overlay)
            .args(["--env-file", "/dev/null"])
            .env("DEV_MONGO_ROOT_PASSWORD", root_password)
            .env("DEV_MASTER_DATA_PASSWORD", service_password)
            .env("ERP4US_MONGO_IMAGE", &self.record.mongo)
            .env("ERP4US_MASTER_DATA_IMAGE", &self.record.master_data)
            .env("ERP4US_PORT", self.record.port.to_string())
            .args(args);
        Ok(command)
    }
}

fn wait_ready(port: u16) -> Result<(), InstallError> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready(port) {
        if Instant::now() >= deadline {
            return Err(InstallError::Readiness);
        }
        sleep(Duration::from_millis(250));
    }
    Ok(())
}

fn ready(port: u16) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let timeout = Duration::from_secs(1);
    let request = b"GET /health/ready HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    let mut prefix = [0; 13];
    TcpStream::connect_timeout(&address, timeout)
        .and_then(|mut stream| {
            stream.set_read_timeout(Some(timeout))?;
            stream.set_write_timeout(Some(timeout))?;
            stream.write_all(request)?;
            stream.read_exact(&mut prefix)
        })
        .is_ok_and(|()| &prefix == b"HTTP/1.1 204 ")
}

fn read_record(path: &Path) -> Result<Option<InstallRecord>, InstallError> {
    read_private(path)?
        .map(|bytes| {
            let record: InstallRecord =
                serde_json::from_slice(&bytes).map_err(|_| InstallError::UnsafeInput)?;
            if record.port == 0
                || !pinned_reference(&record.master_data)
                || !pinned_reference(&record.mongo)
                || record.manifest_sha256.len() != 64
                || !record
                    .manifest_sha256
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(InstallError::UnsafeInput);
            }
            Ok(record)
        })
        .transpose()
}

fn check_intent(root: &Path, expected: &InstallRecord) -> Result<(), InstallError> {
    let current = match read_record(&root.join("installed.release"))? {
        Some(_) => Some(installed_record(root)?),
        None => read_record(&root.join("install.intent"))?,
    };
    if current.is_some_and(|current| current != *expected) {
        return Err(InstallError::ReleaseConflict);
    }
    Ok(())
}

fn check_identity(root: &Path, name: &str) -> Result<(), InstallError> {
    let dir = root.join(".dev-auth");
    let metadata = fs::symlink_metadata(&dir).map_err(|_| InstallError::UnsafeInput)?;
    if !metadata.is_dir() || !private(&metadata) {
        return Err(InstallError::UnsafeInput);
    }
    let metadata = fs::symlink_metadata(dir.join(name)).map_err(|_| InstallError::UnsafeInput)?;
    if !metadata.is_file() || !mounted_input(&metadata) || metadata.len() > 1024 * 1024 {
        return Err(InstallError::UnsafeInput);
    }
    Ok(())
}

fn checked_dir(parent: &Path, name: &str) -> Result<PathBuf, InstallError> {
    let path = parent.join(name);
    #[cfg(unix)]
    let creation = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&path)
    };
    #[cfg(not(unix))]
    let creation = fs::create_dir(&path);
    match creation {
        Ok(()) => File::open(parent)?.sync_all()?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    require_dir(parent, name)
}

fn require_dir(parent: &Path, name: &str) -> Result<PathBuf, InstallError> {
    let path = parent.join(name);
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir() || !(private(&metadata) || mounted_input(&metadata)) {
        return Err(InstallError::UnsafeInput);
    }
    Ok(path)
}

fn read_private(path: &Path) -> Result<Option<Vec<u8>>, InstallError> {
    read_fixed(path, false)
}

fn read_fixed(path: &Path, mount: bool) -> Result<Option<Vec<u8>>, InstallError> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.is_file()
                && if mount {
                    mounted_input(&metadata)
                } else {
                    private(&metadata)
                } => {}
        Ok(_) => return Err(InstallError::UnsafeInput),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(InstallError::UnsafeInput);
    }
    Ok(Some(bytes))
}

fn put_fixed(parent: &Path, name: &str, data: &[u8]) -> Result<(), InstallError> {
    put(parent, name, data, false)
}

fn put(parent: &Path, name: &str, data: &[u8], mount: bool) -> Result<(), InstallError> {
    let path = parent.join(name);
    if let Some(existing) = read_fixed(&path, mount)? {
        return if existing == data {
            Ok(())
        } else {
            Err(InstallError::UnsafeInput)
        };
    }
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(data)?;
    #[cfg(unix)]
    if mount {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path).map_err(|error| error.error)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn mounted_input(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.uid() == rustix::process::geteuid().as_raw() && metadata.mode() & 0o026 == 0o004
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

fn open_lock(root: &Path) -> Result<File, InstallError> {
    let path = root.join("operation.lock");
    if read_private(&path)?.is_none() {
        let _ = NamedTempFile::new_in(root)?
            .persist_noclobber(&path)
            .or_else(|error| {
                if error.error.kind() == io::ErrorKind::AlreadyExists {
                    OpenOptions::new().read(true).write(true).open(&path)
                } else {
                    Err(error.error)
                }
            })?;
    }
    read_private(&path)?.ok_or(InstallError::UnsafeInput)?;
    Ok(OpenOptions::new().read(true).write(true).open(path)?)
}

fn lock_operations(root: &Path) -> Result<File, InstallError> {
    let lock = open_lock(root)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(InstallError::Locked),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

fn password_field<'a>(line: Option<&'a str>, name: &str) -> Result<&'a str, InstallError> {
    line.and_then(|line| line.strip_prefix(name))
        .filter(|value| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
        .ok_or(InstallError::UnsafeInput)
}

/// Check tooling and access, not whether an ERP stack is installed or healthy.
pub fn probe_local() -> Result<(), ProbeError> {
    if !run_probe(&["compose", "version", "--short"])? {
        return Err(ProbeError::ComposeUnavailable);
    }
    if !run_probe(&[
        "--host",
        LOCAL_HOST,
        "version",
        "--format",
        "{{.Server.Version}}",
    ])? {
        return Err(ProbeError::DaemonUnavailable);
    }
    Ok(())
}

fn run_probe(args: &[&str]) -> Result<bool, ProbeError> {
    let mut command = local_docker();
    command.args(args);
    run_command(command, PROBE_TIMEOUT)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ProbeError::DockerMissing
            } else {
                ProbeError::Io(error.kind())
            }
        })?
        .ok_or(ProbeError::Timeout)
}

fn local_docker() -> Command {
    let mut command = Command::new("docker");
    command
        .env_remove("DOCKER_CONTEXT")
        .env_remove("DOCKER_HOST")
        .env_remove("DOCKER_TLS_VERIFY")
        .env_remove("DOCKER_CERT_PATH");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("COMPOSE_") {
            command.env_remove(name);
        }
    }
    command
}

fn run_command(command: Command, timeout: Duration) -> io::Result<Option<bool>> {
    run_command_with_io(command, timeout, Stdio::null(), Stdio::null())
}

fn run_command_with_io(
    mut command: Command,
    timeout: Duration,
    stdin: Stdio,
    stdout: Stdio,
) -> io::Result<Option<bool>> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()?;

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status.success())),
            Ok(None) if started.elapsed() < timeout => sleep(Duration::from_millis(25)),
            Ok(None) => {
                kill_probe_group(&mut child)?;
                child.wait()?;
                return Ok(None);
            }

            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
fn kill_probe_group(child: &mut std::process::Child) -> io::Result<()> {
    use rustix::process::{Pid, Signal, kill_process_group};

    let raw = i32::try_from(child.id()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let pid = Pid::from_raw(raw).ok_or(io::ErrorKind::InvalidInput)?;
    match kill_process_group(pid, Signal::KILL) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
fn kill_probe_group(child: &mut std::process::Child) -> io::Result<()> {
    child.kill()
}

use std::{
    fs::{self, DirBuilder, File},
    io::{self, Seek, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::Uuid;

use super::{
    InstallError, Project, ensure_no_restore, installed_record, lock_operations, private,
    put_fixed, read_private, ready, wait_ready,
};
use crate::config::{DeploymentConfig, Profile};

const ARCHIVE: &str = "master-data.archive";
const METADATA: &str = "metadata.json";
const TOOL_TIMEOUT: Duration = Duration::from_secs(300);
const STOP: &[&str] = &["stop", "--timeout", "20", "master-data"];
const START: &[&str] = &["start", "master-data"];
const MONGO_TOOL: &str = r#"
tool=$1
shift
exec "$tool" --username "$MONGO_INITDB_ROOT_USERNAME" --password "$MONGO_INITDB_ROOT_PASSWORD" --authenticationDatabase admin "$@"
"#;
const EMPTY_DB: &str = r#"
const dbTarget = db.getSiblingDB('master_data');
if (!dbTarget.getCollectionNames().every(name => dbTarget.getCollection(name).countDocuments({}) === 0)) quit(42);
"#;

#[derive(Debug, Error)]
pub enum BackupError {
    #[error(transparent)]
    Install(#[from] InstallError),
    #[error("backup bundle is missing, malformed, unsafe, or incomplete")]
    InvalidBundle,
    #[error("backup archive size or SHA-256 does not match the recorded bundle")]
    Integrity,
    #[error("the deployment must be ready before a backup or restore")]
    NotReady,
    #[error("backup and restore support the development profile only")]
    UnsupportedProfile,
    #[error("restore requires an explicitly different deployment with the same signed release")]
    IncompatibleTarget,
    #[error("restore target could not be established as an empty database: {0}")]
    TargetInspection(InstallError),
    #[error("restore failed and may have partially modified the target; keep it stopped: {0}")]
    RestoreFailed(InstallError),
    #[error("restore requires explicit confirmation with --yes")]
    Confirmation,
    #[error("backup I/O failed ({0})")]
    Io(io::ErrorKind),
    #[error("Master Data could not be resumed after a quiesced operation")]
    Resume,
}

impl From<io::Error> for BackupError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    schema_version: u32,
    id: Uuid,
    source_deployment: Uuid,
    platform_version: semver::Version,
    release_sha256: String,
    archive_sha256: String,
    archive_bytes: u64,
}

impl Metadata {
    pub fn id(&self) -> Uuid {
        self.id
    }
}

#[derive(Serialize)]
pub struct CreatedBackup {
    pub bundle: PathBuf,
    pub metadata: Metadata,
}

pub fn create(config: &DeploymentConfig, root: &Path) -> Result<CreatedBackup, BackupError> {
    let root = development_root(config, root)?;
    let _lock = lock_operations(&root)?;
    ensure_no_restore(&root)?;
    let installed = installed_record(&root)?;
    if !ready(installed.port) {
        return Err(BackupError::NotReady);
    }
    let base = backup_root(&root, true)?.ok_or(BackupError::InvalidBundle)?;
    let mut staging = tempfile::Builder::new();
    staging.prefix(".partial-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage = staging.tempdir_in(&base)?;
    let archive = NamedTempFile::new_in(stage.path())?;
    let project = format!("erp4us-{}", config.deployment_id().simple());
    let runner = Project {
        root: &root,
        name: &project,
        record: &installed,
    };
    runner.run("quiesce Master Data", STOP, Duration::from_secs(50))?;
    let result = (|| {
        runner.run_io(
            "archive Master Data",
            &[
                "exec",
                "-T",
                "mongo",
                "sh",
                "-ec",
                MONGO_TOOL,
                "mongo-tool",
                "mongodump",
                "--db",
                "master_data",
                "--archive",
                "--gzip",
            ],
            TOOL_TIMEOUT,
            Stdio::null(),
            archive.reopen()?.into(),
        )?;
        archive.as_file().sync_all()?;
        let mut file = archive.reopen()?;
        let (archive_bytes, archive_sha256) = checksum(&mut file)?;
        if archive_bytes == 0 {
            return Err(BackupError::Integrity);
        }
        let manifest = Metadata {
            schema_version: 1,
            id: Uuid::new_v4(),
            source_deployment: config.deployment_id(),
            platform_version: installed.platform_version.clone(),
            release_sha256: installed.manifest_sha256.clone(),
            archive_sha256,
            archive_bytes,
        };
        archive
            .persist_noclobber(stage.path().join(ARCHIVE))
            .map_err(|error| error.error)?;
        let index = serde_json::to_vec_pretty(&manifest).map_err(|_| BackupError::InvalidBundle)?;
        put_fixed(stage.path(), METADATA, &index)?;
        let bundle = base.join(manifest.id.to_string());
        fs::rename(stage.path(), &bundle)?;
        File::open(&base)?.sync_all()?;
        Ok(CreatedBackup {
            bundle,
            metadata: manifest,
        })
    })();
    resume(&runner)?;
    result
}

pub fn list(config: &DeploymentConfig, root: &Path) -> Result<Vec<Metadata>, BackupError> {
    let root = development_root(config, root)?;
    let Some(base) = backup_root(&root, false)? else {
        return Ok(Vec::new());
    };
    let mut bundles = Vec::new();
    for entry in fs::read_dir(base)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(".partial-") {
            continue;
        }
        bundles.push(bundle_metadata(&entry.path())?);
    }
    bundles.sort_unstable_by_key(|metadata| metadata.id);
    Ok(bundles)
}

pub fn verify(bundle: &Path) -> Result<Metadata, BackupError> {
    verified_archive(bundle).map(|(metadata, _)| metadata)
}

pub fn restore(
    config: &DeploymentConfig,
    root: &Path,
    bundle: &Path,
    confirmed: bool,
) -> Result<Metadata, BackupError> {
    if !confirmed {
        return Err(BackupError::Confirmation);
    }
    let root = development_root(config, root)?;
    let _lock = lock_operations(&root)?;
    ensure_no_restore(&root)?;
    let installed = installed_record(&root)?;
    let (metadata, archive) = verified_archive(bundle)?;
    if metadata.source_deployment == config.deployment_id()
        || metadata.platform_version != installed.platform_version
        || metadata.release_sha256 != installed.manifest_sha256
    {
        return Err(BackupError::IncompatibleTarget);
    }
    if !ready(installed.port) {
        return Err(BackupError::NotReady);
    }
    let project = format!("erp4us-{}", config.deployment_id().simple());
    let runner = Project {
        root: &root,
        name: &project,
        record: &installed,
    };
    runner.run("quiesce Master Data", STOP, Duration::from_secs(50))?;
    if let Err(error) = runner.run(
        "inspect empty Master Data target",
        &[
            "exec",
            "-T",
            "mongo",
            "sh",
            "-ec",
            MONGO_TOOL,
            "mongo-tool",
            "mongosh",
            "--quiet",
            "--norc",
            "--eval",
            EMPTY_DB,
        ],
        Duration::from_secs(30),
    ) {
        resume(&runner)?;
        return Err(BackupError::TargetInspection(error));
    }
    put_fixed(
        &root,
        "restore.incomplete",
        metadata.id.to_string().as_bytes(),
    )?;
    runner
        .run_io(
            "restore Master Data",
            &[
                "exec",
                "-T",
                "mongo",
                "sh",
                "-ec",
                MONGO_TOOL,
                "mongo-tool",
                "mongorestore",
                "--archive",
                "--gzip",
                "--stopOnError",
                "--nsInclude=master_data.*",
            ],
            TOOL_TIMEOUT,
            archive.into(),
            Stdio::null(),
        )
        .map_err(BackupError::RestoreFailed)?;
    fs::remove_file(root.join("restore.incomplete"))?;
    File::open(&root)?.sync_all()?;
    resume(&runner)?;
    Ok(metadata)
}

fn resume(runner: &Project<'_>) -> Result<(), BackupError> {
    runner
        .run("resume Master Data", START, Duration::from_secs(90))
        .and_then(|()| wait_ready(runner.record.port))
        .map_err(|_| BackupError::Resume)
}

fn development_root(config: &DeploymentConfig, root: &Path) -> Result<PathBuf, BackupError> {
    if config.profile() != Profile::Development {
        return Err(BackupError::UnsupportedProfile);
    }
    DeploymentConfig::normalize_root(root).map_err(|_| BackupError::InvalidBundle)
}

fn backup_root(root: &Path, create: bool) -> Result<Option<PathBuf>, BackupError> {
    let base = root.join("backups");
    if create {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            match DirBuilder::new().mode(0o700).create(&base) {
                Ok(()) => File::open(root)?.sync_all()?,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    match fs::symlink_metadata(&base) {
        Ok(metadata) if metadata.is_dir() && private(&metadata) => Ok(Some(base)),
        Ok(_) => Err(BackupError::InvalidBundle),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn bundle_metadata(bundle: &Path) -> Result<Metadata, BackupError> {
    let bundle =
        DeploymentConfig::normalize_root(bundle).map_err(|_| BackupError::InvalidBundle)?;
    let dir = fs::symlink_metadata(&bundle)?;
    if !dir.is_dir() || !private(&dir) {
        return Err(BackupError::InvalidBundle);
    }
    let bytes = read_private(&bundle.join(METADATA))?.ok_or(BackupError::InvalidBundle)?;
    let metadata: Metadata =
        serde_json::from_slice(&bytes).map_err(|_| BackupError::InvalidBundle)?;
    if metadata.schema_version != 1
        || bundle
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| Uuid::parse_str(name).ok())
            != Some(metadata.id)
        || !digest_field(&metadata.archive_sha256)
        || !digest_field(&metadata.release_sha256)
        || metadata.archive_bytes == 0
    {
        return Err(BackupError::InvalidBundle);
    }
    Ok(metadata)
}

fn verified_archive(bundle: &Path) -> Result<(Metadata, File), BackupError> {
    let metadata = bundle_metadata(bundle)?;
    let path = bundle.join(ARCHIVE);
    let attrs = fs::symlink_metadata(&path)?;
    if !attrs.is_file() || !private(&attrs) {
        return Err(BackupError::InvalidBundle);
    }
    let mut archive = File::open(path)?;
    if archive.metadata()?.len() != metadata.archive_bytes
        || checksum(&mut archive)? != (metadata.archive_bytes, metadata.archive_sha256.clone())
    {
        return Err(BackupError::Integrity);
    }
    archive.rewind()?;
    Ok((metadata, archive))
}

fn checksum(archive: &mut File) -> Result<(u64, String), BackupError> {
    let mut digest = Sha256::new();
    let len = io::copy(archive, &mut HasherWriter(&mut digest))?;
    Ok((len, hex::encode(digest.finalize())))
}

struct HasherWriter<'a>(&'a mut Sha256);

impl Write for HasherWriter<'_> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        self.0.update(input);
        Ok(input.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn digest_field(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use semver::Version;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;

use super::{
    InstallError, InstallRecord, LOCAL_HOST, Project, check_bootstrap_files, ensure_no_restore,
    ensure_operable, installed_record, local_docker, lock_operations, put_fixed, read_private,
    ready, run_command, wait_ready,
};
use crate::{
    config::{DeploymentConfig, Profile},
    release::{
        Architecture, InstallPlan, Migration, PlannedChange, ReleaseError, UpdatePlan,
        VerifiedManifest,
    },
};

const DOWNLOAD_STATE: &str = "update-download.json";
const UPDATE_INTENT: &str = "update.incomplete";
const STOP_MASTER_DATA: &[&str] = &["stop", "--timeout", "20", "master-data"];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ApplyIntent {
    source: String,
    target: String,
    #[serde(default)]
    last_checkpoint: Option<ApplyCheckpoint>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ApplyCheckpoint {
    Draining,
    Deploying,
    Verifying,
    Committing,
    Recovering,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ReleaseRecord {
    Source,
    Target,
}

impl ApplyIntent {
    fn advance(&mut self, root: &Path, checkpoint: ApplyCheckpoint) -> Result<(), InstallError> {
        self.last_checkpoint = Some(checkpoint);
        persist_state(root, UPDATE_INTENT, self)
    }

    fn release_record(&self, current: &InstallRecord) -> Result<ReleaseRecord, InstallError> {
        if self.source == self.target {
            return Err(InstallError::UnsafeInput);
        }
        if current.manifest_sha256 == self.source {
            Ok(ReleaseRecord::Source)
        } else if current.manifest_sha256 == self.target {
            Ok(ReleaseRecord::Target)
        } else {
            Err(InstallError::UnsafeInput)
        }
    }
}

#[derive(Serialize)]
pub struct RecoveryStatus {
    release_record: ReleaseRecord,
    pub platform_version: Version,
    last_checkpoint: Option<ApplyCheckpoint>,
}

#[derive(Serialize)]
pub struct ApplyResult {
    pub action: &'static str,
    pub platform_version: Version,
}

pub(super) fn pending(root: &Path) -> Result<bool, InstallError> {
    Ok(read_private(&root.join(UPDATE_INTENT))?.is_some())
}

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error(transparent)]
    Install(#[from] InstallError),
    #[error(transparent)]
    Release(#[from] ReleaseError),
    #[error("the target reuses the installed version with different signed content")]
    VersionConflict,
    #[error("could not pull the signed {0} image; the installed stack was not changed")]
    PullFailed(&'static str),
    #[error("pulling the signed {0} image timed out; the installed stack was not changed")]
    PullTimeout(&'static str),
    #[error("could not run the local Docker image pull ({0})")]
    PullIo(io::ErrorKind),
    #[error("update operation requires explicit approval with --yes")]
    Confirmation,
    #[error("the signed source release must match the installed release exactly")]
    WrongSource,
    #[error("development updates cannot change MongoDB, data contracts, or require migrations")]
    IncompatibleChange,
    #[error("Master Data must be ready before starting an update")]
    NotReady,
    #[error("the previous Master Data image must be available locally before an update")]
    RecoveryImageUnavailable,
    #[error("no interrupted update was recorded")]
    NoRecovery,
    #[error("an update may have changed the running service; use update recover: {0}")]
    ApplyInterrupted(InstallError),
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadAction {
    AlreadyInstalled,
    WouldDownload,
    Downloaded,
}

impl DownloadAction {
    pub fn description(&self) -> &'static str {
        match self {
            Self::AlreadyInstalled => "Already installed:",
            Self::WouldDownload => "Would download images for",
            Self::Downloaded => "Downloaded images for",
        }
    }
}

#[derive(Serialize)]
pub struct DownloadResult<'a> {
    pub action: DownloadAction,
    pub manifest_sha256: String,
    pub plan: UpdatePlan<'a>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadPhase {
    Started,
    Downloaded,
    Failed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadState {
    phase: DownloadPhase,
    from: Version,
    to: Version,
    manifest_sha256: String,
}

impl DownloadState {
    pub fn description(&self) -> &'static str {
        match self.phase {
            DownloadPhase::Started => "Download started; no outcome recorded",
            DownloadPhase::Downloaded => "Last download succeeded",
            DownloadPhase::Failed => "Download failed; retry the signed release",
        }
    }
}

pub fn status(
    config: &DeploymentConfig,
    root: &Path,
) -> Result<Option<DownloadState>, InstallError> {
    let root = development_root(config, root)?;
    read_private(&root.join(DOWNLOAD_STATE))?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| InstallError::UnsafeInput))
        .transpose()
}

pub fn recovery_status(
    config: &DeploymentConfig,
    root: &Path,
) -> Result<Option<RecoveryStatus>, InstallError> {
    let root = development_root(config, root)?;
    let Some(intent) = read_intent(&root)? else {
        return Ok(None);
    };
    let current = installed_record(&root)?;
    Ok(Some(RecoveryStatus {
        release_record: intent.release_record(&current)?,
        platform_version: current.platform_version,
        last_checkpoint: intent.last_checkpoint,
    }))
}

fn read_intent(root: &Path) -> Result<Option<ApplyIntent>, InstallError> {
    read_private(&root.join(UPDATE_INTENT))?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| InstallError::UnsafeInput))
        .transpose()
}

fn development_root(config: &DeploymentConfig, root: &Path) -> Result<PathBuf, InstallError> {
    if config.profile() != Profile::Development {
        return Err(InstallError::UnsupportedProfile);
    }
    DeploymentConfig::normalize_root(root).map_err(|_| InstallError::UnsafeInput)
}

fn persist_state(root: &Path, name: &str, state: &impl Serialize) -> Result<(), InstallError> {
    let bytes = serde_json::to_vec(state).map_err(|_| InstallError::UnsafeInput)?;
    let mut file = NamedTempFile::new_in(root)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(root.join(name)).map_err(|error| error.error)?;
    File::open(root)?.sync_all()?;
    Ok(())
}

pub fn download<'a>(
    config: &DeploymentConfig,
    root: &Path,
    manifest: &'a VerifiedManifest,
    client_version: &Version,
    dry_run: bool,
) -> Result<DownloadResult<'a>, DownloadError> {
    let root = development_root(config, root)?;
    let _lock = if dry_run {
        None
    } else {
        Some(lock_operations(&root)?)
    };
    ensure_operable(&root)?;
    let installed = installed_record(&root)?;
    let architecture = Architecture::current()?;
    let target = manifest.plan_install(config.channel(), client_version, architecture)?;
    let plan = manifest.plan_update(
        config.channel(),
        client_version,
        &installed.platform_version,
        architecture,
    )?;
    let action = if target.platform_version == installed.platform_version {
        if target.manifest_sha256 != installed.manifest_sha256
            || target.master_data != installed.master_data
            || target.mongo != installed.mongo
        {
            return Err(DownloadError::VersionConflict);
        }
        DownloadAction::AlreadyInstalled
    } else if dry_run {
        DownloadAction::WouldDownload
    } else {
        let _previous = status(config, &root)?;
        let mut state = DownloadState {
            phase: DownloadPhase::Started,
            from: plan.from.clone(),
            to: plan.to.clone(),
            manifest_sha256: target.manifest_sha256.clone(),
        };
        persist_state(&root, DOWNLOAD_STATE, &state)?;
        let result = pull_images(architecture, &target);
        state.phase = if result.is_ok() {
            DownloadPhase::Downloaded
        } else {
            DownloadPhase::Failed
        };
        persist_state(&root, DOWNLOAD_STATE, &state)?;
        result?;
        DownloadAction::Downloaded
    };
    Ok(DownloadResult {
        action,
        manifest_sha256: target.manifest_sha256,
        plan,
    })
}

fn pull_images(architecture: Architecture, target: &InstallPlan) -> Result<(), DownloadError> {
    let platform = match architecture {
        Architecture::Amd64 => "linux/amd64",
        Architecture::Arm64 => "linux/arm64",
    };
    for (service, reference) in [
        ("mongo", &target.mongo),
        ("master-data", &target.master_data),
    ] {
        let mut command = local_docker();
        command.args([
            "--host",
            LOCAL_HOST,
            "image",
            "pull",
            "--platform",
            platform,
            reference,
        ]);
        match run_command(command, Duration::from_secs(300))
            .map_err(|error| DownloadError::PullIo(error.kind()))?
        {
            Some(true) => {}
            Some(false) => return Err(DownloadError::PullFailed(service)),
            None => return Err(DownloadError::PullTimeout(service)),
        }
    }
    Ok(())
}

pub fn apply(
    config: &DeploymentConfig,
    root: &Path,
    source: &VerifiedManifest,
    target: &VerifiedManifest,
    client_version: &Version,
    confirmed: bool,
    dry_run: bool,
) -> Result<ApplyResult, DownloadError> {
    if !confirmed && !dry_run {
        return Err(DownloadError::Confirmation);
    }
    let root = development_root(config, root)?;
    let _lock = if dry_run {
        None
    } else {
        Some(lock_operations(&root)?)
    };
    ensure_operable(&root)?;
    let current = installed_record(&root)?;
    let architecture = Architecture::current()?;
    let source_plan = source.plan_install(config.channel(), client_version, architecture)?;
    let candidate = target.plan_install(config.channel(), client_version, architecture)?;
    let target_plan = target.plan_update(
        config.channel(),
        client_version,
        &current.platform_version,
        architecture,
    )?;
    let next = InstallRecord {
        platform_version: candidate.platform_version.clone(),
        manifest_sha256: candidate.manifest_sha256.clone(),
        port: current.port,
        master_data: candidate.master_data.clone(),
        mongo: candidate.mongo.clone(),
    };
    if matches!(target_plan.change, PlannedChange::SameVersion) {
        return if next == current {
            Ok(ApplyResult {
                action: "already_installed",
                platform_version: current.platform_version,
            })
        } else {
            Err(DownloadError::VersionConflict)
        };
    }
    if source_plan.platform_version != current.platform_version
        || source_plan.manifest_sha256 != current.manifest_sha256
        || source_plan.master_data != current.master_data
        || source_plan.mongo != current.mongo
    {
        return Err(DownloadError::WrongSource);
    }
    if next.mongo != current.mongo
        || !source.same_data_contracts(target)
        || !matches!(
            target_plan.change,
            PlannedChange::Upgrade {
                migration: Migration::None
            }
        )
    {
        return Err(DownloadError::IncompatibleChange);
    }
    check_bootstrap_files(&root)?;
    if dry_run {
        return Ok(ApplyResult {
            action: "would_install",
            platform_version: next.platform_version,
        });
    }
    pull_images(architecture, &candidate)?;
    if !local_image_present(&current.master_data)? {
        return Err(DownloadError::RecoveryImageUnavailable);
    }
    if !ready(current.port) {
        return Err(DownloadError::NotReady);
    }
    let mut intent = ApplyIntent {
        source: current.manifest_sha256.clone(),
        target: next.manifest_sha256.clone(),
        last_checkpoint: Some(ApplyCheckpoint::Draining),
    };
    let bytes = serde_json::to_vec(&intent).map_err(|_| InstallError::UnsafeInput)?;
    put_fixed(&root, UPDATE_INTENT, &bytes)?;
    let mut complete = || {
        reconcile(config, &root, &next, |checkpoint| {
            intent.advance(&root, checkpoint)
        })?;
        intent.advance(&root, ApplyCheckpoint::Committing)?;
        persist_state(&root, "installed.release", &next)?;
        clear_intent(&root)
    };
    complete().map_err(DownloadError::ApplyInterrupted)?;
    Ok(ApplyResult {
        action: "installed",
        platform_version: next.platform_version,
    })
}

pub fn recover(
    config: &DeploymentConfig,
    root: &Path,
    confirmed: bool,
) -> Result<ApplyResult, DownloadError> {
    if !confirmed {
        return Err(DownloadError::Confirmation);
    }
    let root = development_root(config, root)?;
    let _lock = lock_operations(&root)?;
    ensure_no_restore(&root)?;
    let mut intent = read_intent(&root)?.ok_or(DownloadError::NoRecovery)?;
    let current = installed_record(&root)?;
    intent.release_record(&current)?;
    check_bootstrap_files(&root)?;
    if !local_image_present(&current.master_data)? {
        return Err(DownloadError::RecoveryImageUnavailable);
    }
    intent.advance(&root, ApplyCheckpoint::Recovering)?;
    reconcile(config, &root, &current, |_| Ok(())).map_err(DownloadError::ApplyInterrupted)?;
    clear_intent(&root).map_err(DownloadError::ApplyInterrupted)?;
    Ok(ApplyResult {
        action: "recovered",
        platform_version: current.platform_version,
    })
}

fn reconcile(
    config: &DeploymentConfig,
    root: &Path,
    record: &InstallRecord,
    mut advance: impl FnMut(ApplyCheckpoint) -> Result<(), InstallError>,
) -> Result<(), InstallError> {
    let name = format!("erp4us-{}", config.deployment_id().simple());
    let project = Project {
        root,
        name: &name,
        record,
    };
    project.run(
        "drain Master Data",
        STOP_MASTER_DATA,
        Duration::from_secs(50),
    )?;
    advance(ApplyCheckpoint::Deploying)?;
    let result = project
        .run(
            "converge Master Data",
            &[
                "up",
                "--detach",
                "--no-build",
                "--pull",
                "never",
                "--no-deps",
                "master-data",
            ],
            Duration::from_secs(90),
        )
        .and_then(|()| {
            advance(ApplyCheckpoint::Verifying)?;
            wait_ready(record.port)
        });
    if result.is_err() {
        project.run(
            "stop unhealthy Master Data",
            STOP_MASTER_DATA,
            Duration::from_secs(50),
        )?;
    }
    result
}

fn clear_intent(root: &Path) -> Result<(), InstallError> {
    fs::remove_file(root.join(UPDATE_INTENT))?;
    File::open(root)?.sync_all()?;
    Ok(())
}

fn local_image_present(reference: &str) -> Result<bool, DownloadError> {
    let mut command = local_docker();
    command.args(["--host", LOCAL_HOST, "image", "inspect", reference]);
    Ok(run_command(command, Duration::from_secs(10))
        .map_err(|error| DownloadError::PullIo(error.kind()))?
        == Some(true))
}

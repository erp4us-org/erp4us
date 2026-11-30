use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use semver::Version;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;

use super::{
    InstallError, LOCAL_HOST, ensure_no_restore, installed_record, local_docker, lock_operations,
    read_private, run_command,
};
use crate::{
    config::{DeploymentConfig, Profile},
    release::{Architecture, ReleaseError, UpdatePlan, VerifiedManifest},
};

const DOWNLOAD_STATE: &str = "update-download.json";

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
            DownloadPhase::Downloaded => "Download succeeded; release not applied",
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

fn development_root(config: &DeploymentConfig, root: &Path) -> Result<PathBuf, InstallError> {
    if config.profile() != Profile::Development {
        return Err(InstallError::UnsupportedProfile);
    }
    DeploymentConfig::normalize_root(root).map_err(|_| InstallError::UnsafeInput)
}

fn persist_state(root: &Path, state: &DownloadState) -> Result<(), InstallError> {
    let bytes = serde_json::to_vec(state).map_err(|_| InstallError::UnsafeInput)?;
    let mut file = NamedTempFile::new_in(root)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(root.join(DOWNLOAD_STATE))
        .map_err(|error| error.error)?;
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
    ensure_no_restore(&root)?;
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
        persist_state(&root, &state)?;
        let result = pull_images(architecture, &target);
        state.phase = if result.is_ok() {
            DownloadPhase::Downloaded
        } else {
            DownloadPhase::Failed
        };
        persist_state(&root, &state)?;
        result?;
        DownloadAction::Downloaded
    };
    Ok(DownloadResult {
        action,
        manifest_sha256: target.manifest_sha256,
        plan,
    })
}

fn pull_images(
    architecture: Architecture,
    target: &crate::release::InstallPlan,
) -> Result<(), DownloadError> {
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

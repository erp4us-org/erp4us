use std::{io, path::Path, time::Duration};

use semver::Version;
use serde::Serialize;
use thiserror::Error;

use super::{
    InstallError, LOCAL_HOST, ensure_no_restore, installed_record, local_docker, lock_operations,
    run_command,
};
use crate::{
    config::{DeploymentConfig, Profile},
    release::{Architecture, ReleaseError, UpdatePlan, VerifiedManifest},
};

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

pub fn download<'a>(
    config: &DeploymentConfig,
    root: &Path,
    manifest: &'a VerifiedManifest,
    client_version: &Version,
    dry_run: bool,
) -> Result<DownloadResult<'a>, DownloadError> {
    if config.profile() != Profile::Development {
        return Err(InstallError::UnsupportedProfile.into());
    }
    let root = DeploymentConfig::normalize_root(root).map_err(|_| InstallError::UnsafeInput)?;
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
        let platform = match architecture {
            Architecture::Amd64 => "linux/amd64",
            Architecture::Arm64 => "linux/arm64",
        };
        for (service, reference) in [("mongo", target.mongo), ("master-data", target.master_data)] {
            let mut command = local_docker();
            command.args([
                "--host",
                LOCAL_HOST,
                "image",
                "pull",
                "--platform",
                platform,
                &reference,
            ]);
            match run_command(command, Duration::from_secs(300))
                .map_err(|error| DownloadError::PullIo(error.kind()))?
            {
                Some(true) => {}
                Some(false) => return Err(DownloadError::PullFailed(service)),
                None => return Err(DownloadError::PullTimeout(service)),
            }
        }
        DownloadAction::Downloaded
    };
    Ok(DownloadResult {
        action,
        manifest_sha256: target.manifest_sha256,
        plan,
    })
}

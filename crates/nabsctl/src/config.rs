use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    path::{Component, Path, PathBuf, absolute},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::{Uuid, Version};

use crate::release::Channel;

const FILE_NAME: &str = "deployment.json";
const SCHEMA_VERSION: u32 = 1;
const MAX_BYTES: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Development,
    Demo,
    Production,
}

impl Profile {
    pub fn default_channel(self) -> Channel {
        match self {
            Self::Development | Self::Demo => Channel::Nightly,
            Self::Production => Channel::Stable,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Demo => "demo",
            Self::Production => "production",
        }
    }

    fn check_channel(self, channel: Channel) -> Result<(), ConfigError> {
        if self == Self::Production && channel != Channel::Stable {
            return Err(ConfigError::ProductionChannel);
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("the deployment has not been initialized")]
    NotInitialized,
    #[error("deployment root must be a private directory owned by the operator, not a symlink")]
    UnsafeRoot,
    #[error("the deployment root requires an existing parent directory")]
    MissingParent,
    #[error(
        "deployment configuration must be a private regular file owned by the operator, not a symlink"
    )]
    UnsafeFile,
    #[error("deployment is already initialized with a different profile or channel")]
    Conflict,
    #[error("production deployments must use the stable channel")]
    ProductionChannel,
    #[error("unsupported deployment configuration schema")]
    Schema,
    #[error("deployment configuration requires a random deployment UUID")]
    DeploymentId,
    #[error("deployment configuration exceeds 4 KiB")]
    TooLarge,
    #[error("invalid deployment configuration (line {0}, column {1})")]
    InvalidJson(usize, usize),
    #[error("cannot access deployment configuration ({0})")]
    Io(io::ErrorKind),
    #[error("cannot encode deployment configuration")]
    Serialize,
}

impl From<io::Error> for ConfigError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentConfig {
    schema_version: u32,
    deployment_id: Uuid,
    profile: Profile,
    channel: Channel,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InitAction {
    Created,
    Unchanged,
    WouldCreate,
}

#[derive(Serialize)]
pub struct InitResult {
    pub action: InitAction,
    pub profile: Profile,
    pub channel: Channel,
    pub deployment_id: Option<Uuid>,
}

impl InitAction {
    pub fn description(self) -> &'static str {
        match self {
            Self::Created => "Deployment initialized",
            Self::Unchanged => "Deployment is already initialized",
            Self::WouldCreate => "Would initialize deployment",
        }
    }
}

impl DeploymentConfig {
    pub fn load(root: &Path) -> Result<Self, ConfigError> {
        let root = Self::normalize_root(root)?;
        match check_root(&root)? {
            true => read_config(&root)?.ok_or(ConfigError::NotInitialized),
            false => Err(ConfigError::NotInitialized),
        }
    }

    pub fn init(
        root: &Path,
        profile: Profile,
        channel: Channel,
        dry_run: bool,
    ) -> Result<InitResult, ConfigError> {
        profile.check_channel(channel)?;
        let root = Self::normalize_root(root)?;
        let exists = check_root(&root)?;
        if exists && let Some(config) = read_config(&root)? {
            return config.repeat_init(profile, channel);
        }
        let parent = root.parent().ok_or(ConfigError::UnsafeRoot)?;
        if !exists {
            match fs::metadata(parent) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => return Err(ConfigError::MissingParent),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(ConfigError::MissingParent);
                }
                Err(error) => return Err(error.into()),
            }
        }
        if dry_run {
            return Ok(InitResult {
                action: InitAction::WouldCreate,
                profile,
                channel,
                deployment_id: None,
            });
        }
        if !exists {
            create_root(&root, parent)?;
            if !check_root(&root)? {
                return Err(ConfigError::NotInitialized);
            }
        }
        let config = Self {
            schema_version: SCHEMA_VERSION,
            deployment_id: Uuid::new_v4(),
            profile,
            channel,
        };
        let temp = NamedTempFile::new_in(&root)?;
        serde_json::to_writer_pretty(temp.as_file(), &config).map_err(|error| {
            error
                .io_error_kind()
                .map_or(ConfigError::Serialize, ConfigError::Io)
        })?;
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(root.join(FILE_NAME)) {
            Ok(_) => {
                File::open(&root)?.sync_all()?;
                Ok(config.result(InitAction::Created))
            }
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                Self::load(&root)?.repeat_init(profile, channel)
            }
            Err(error) => Err(ConfigError::from(error.error)),
        }
    }

    pub(crate) fn normalize_root(root: &Path) -> Result<PathBuf, ConfigError> {
        let root = absolute(root)?;
        if root.file_name().is_none() || root.components().any(|part| part == Component::ParentDir)
        {
            return Err(ConfigError::UnsafeRoot);
        }
        Ok(root.components().collect())
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    pub fn channel(&self) -> Channel {
        self.channel
    }

    pub fn deployment_id(&self) -> Uuid {
        self.deployment_id
    }

    fn result(&self, action: InitAction) -> InitResult {
        InitResult {
            action,
            profile: self.profile,
            channel: self.channel,
            deployment_id: Some(self.deployment_id),
        }
    }

    fn repeat_init(&self, profile: Profile, channel: Channel) -> Result<InitResult, ConfigError> {
        if (self.profile, self.channel) != (profile, channel) {
            return Err(ConfigError::Conflict);
        }
        Ok(self.result(InitAction::Unchanged))
    }
}

fn check_root(root: &Path) -> Result<bool, ConfigError> {
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() && private(&metadata) => Ok(true),
        Ok(_) => Err(ConfigError::UnsafeRoot),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn read_config(root: &Path) -> Result<Option<DeploymentConfig>, ConfigError> {
    let path = root.join(FILE_NAME);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && private(&metadata) => {}
        Ok(_) => return Err(ConfigError::UnsafeFile),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ConfigError::TooLarge);
    }
    let config: DeploymentConfig = serde_json::from_slice(&bytes)
        .map_err(|error| ConfigError::InvalidJson(error.line(), error.column()))?;
    if config.schema_version != SCHEMA_VERSION {
        return Err(ConfigError::Schema);
    }
    if config.deployment_id.get_version() != Some(Version::Random) {
        return Err(ConfigError::DeploymentId);
    }
    config.profile.check_channel(config.channel)?;
    Ok(Some(config))
}

#[cfg(unix)]
fn create_root(root: &Path, parent: &Path) -> Result<(), ConfigError> {
    use std::{fs::DirBuilder, os::unix::fs::DirBuilderExt};

    match DirBuilder::new().mode(0o700).create(root) {
        Ok(()) => {
            File::open(parent)?.sync_all()?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
fn create_root(_root: &Path, _parent: &Path) -> Result<(), ConfigError> {
    Err(ConfigError::Io(io::ErrorKind::Unsupported))
}

pub(crate) fn private(metadata: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.uid() == rustix::process::geteuid().as_raw() && metadata.mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

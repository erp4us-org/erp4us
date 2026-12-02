use std::{fs::File, io, path::PathBuf, process::ExitCode};

use clap::{Args, Parser, Subcommand, ValueEnum};
use erpctl::compose::backup::{self, BackupError};
use erpctl::compose::update::{self, DownloadError};
use erpctl::compose::{self, Control, InstallError, ProbeError};
use erpctl::config::{ConfigError, DeploymentConfig, Profile};
use erpctl::release::{
    Architecture, Channel, Manifest, ReleaseError, SignatureCheck, TrustPolicy, VerifiedManifest,
};
use semver::Version;
use serde::Serialize;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(version, about = "Operate erp4us deployments")]
struct Cli {
    #[arg(long, global = true, value_enum, default_value_t = Output::Text)]
    output: Output,

    /// Operator-owned deployment directory (its parent must exist).
    #[arg(long, global = true, default_value = "/var/lib/erp4us")]
    root: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Output {
    Text,
    Json,
}

#[derive(Subcommand)]
enum Command {
    /// Initialize deployment identity and policy without starting services.
    Init {
        #[arg(long, value_enum, default_value_t = Profile::Production)]
        profile: Profile,
        #[arg(long, value_enum)]
        channel: Option<Channel>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Install the loopback-only Master Data development stack from a signed release.
    Install {
        #[command(flatten)]
        release: ReleaseInput,
        #[arg(long, default_value_t = 8080, value_parser = clap::value_parser!(u16).range(1..))]
        port: u16,
        #[arg(long)]
        dry_run: bool,
    },
    /// Inspect local deployment configuration, never secrets.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Check local configuration, Compose and Docker access without changing services.
    Doctor,
    /// Show local install state and the last observed loopback readiness.
    Status {
        /// Exit unsuccessfully unless the installed deployment is ready.
        #[arg(long)]
        require_ready: bool,
    },
    /// Start an existing development installation without pulling or creating containers.
    Start,
    /// Stop the development stack without deleting persistent data.
    Stop,
    /// Stop and start the existing development stack without deleting data.
    Restart,
    /// Print the erpctl version.
    Version,
    /// Inspect local release metadata without deploying it.
    Release {
        #[command(subcommand)]
        command: ReleaseCommand,
    },
    /// Prepare changes to a registered deployment using verified release metadata.
    Update {
        #[command(subcommand)]
        command: UpdateCommand,
    },
    /// Create, inspect, verify or restore a scoped development backup.
    Backup {
        #[command(subcommand)]
        command: BackupCommand,
    },
}

#[derive(Subcommand)]
enum BackupCommand {
    /// Quiesce Master Data, create a verified archive, and resume the service.
    Create,
    /// List complete backup bundles in the local deployment.
    List,
    /// Check a local bundle's archive size and SHA-256 without accessing Docker.
    Verify { bundle: PathBuf },
    /// Restore a verified backup into a separate empty development deployment.
    Restore {
        bundle: PathBuf,
        /// Explicitly allow restoring into the selected empty target.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum UpdateCommand {
    /// Build a read-only plan from the explicitly reported installed version.
    Plan {
        #[arg(long)]
        from: Version,
        #[command(flatten)]
        release: ReleaseInput,
    },
    /// Pull signed update images without changing the installed development stack.
    Download {
        #[command(flatten)]
        release: ReleaseInput,
        /// Validate inputs and show the planned pulls without contacting Docker.
        #[arg(long)]
        dry_run: bool,
    },
    /// Inspect local update metadata without accessing Docker.
    Status {
        /// Report which release is recorded if an apply or recovery may be incomplete.
        #[arg(long)]
        recovery: bool,
    },
    /// Apply a signed development update that requires no migration.
    Install {
        #[arg(long)]
        source_manifest: PathBuf,
        #[arg(long)]
        source_signature: PathBuf,
        #[command(flatten)]
        release: ReleaseInput,
        /// Explicitly allow stopping and replacing Master Data.
        #[arg(long)]
        yes: bool,
        /// Validate the signed upgrade without touching Docker.
        #[arg(long)]
        dry_run: bool,
    },
    /// Reconcile an interrupted development update to the last committed release.
    Recover {
        /// Explicitly allow stopping and reconciling Master Data.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Validate the local deployment configuration.
    Validate,
    /// Show the deployment identity, profile and channel.
    Show,
}

#[derive(Subcommand)]
enum ReleaseCommand {
    /// Verify a release against a pinned policy without accessing Docker.
    Verify {
        #[command(flatten)]
        release: ReleaseInput,
        #[arg(long, value_enum)]
        channel: Channel,
    },
    /// Validate a local manifest and optionally check a trusted pin or signature.
    Validate {
        manifest: PathBuf,
        #[arg(long)]
        sha256: Option<String>,
        /// Detached 64-byte Ed25519 signature.
        #[arg(long, requires = "public_key")]
        signature: Option<PathBuf>,
        /// Independently trusted public key (64 lowercase hexadecimal characters).
        #[arg(long, requires = "signature")]
        public_key: Option<String>,
        #[arg(long, value_enum)]
        channel: Option<Channel>,
        #[arg(long)]
        from: Option<Version>,
    },
}

#[derive(Args)]
struct ReleaseInput {
    #[arg(long)]
    manifest: PathBuf,
    /// Signed release statement (JSON).
    #[arg(long)]
    signature: PathBuf,
    /// Release trust policy (JSON).
    #[arg(long)]
    trust_policy: PathBuf,
    /// Independently provisioned SHA-256 pin for the current trust policy.
    #[arg(long)]
    trust_sha256: String,
}

impl ReleaseInput {
    fn policy(&self) -> Result<TrustPolicy, CliError> {
        let file = File::open(&self.trust_policy)
            .map_err(|error| ReleaseError::ReadPolicy(error.kind()))?;
        Ok(TrustPolicy::read(file, &self.trust_sha256)?)
    }

    fn verify(self, channel: Channel) -> Result<VerifiedManifest, CliError> {
        let policy = self.policy()?;
        read_verified(self.manifest, self.signature, &policy, channel)
    }
}

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("cannot open the manifest ({0})")]
    Open(io::ErrorKind),
    #[error("cannot open the detached signature ({0})")]
    OpenSignature(io::ErrorKind),
    #[error("the installed erpctl build has an invalid version")]
    Version,
    #[error("the installed deployment did not respond as ready")]
    DeploymentNotReady,
    #[error("the deployment requires operator recovery")]
    DeploymentRecoveryRequired,
    #[error(transparent)]
    Release(#[from] ReleaseError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Probe(#[from] ProbeError),
    #[error(transparent)]
    Install(#[from] InstallError),
    #[error(transparent)]
    Backup(BackupError),
    #[error(transparent)]
    Download(DownloadError),
    #[error("cannot write command output")]
    Output,
}

impl From<BackupError> for CliError {
    fn from(error: BackupError) -> Self {
        match error {
            BackupError::Install(error) => Self::Install(error),
            error => Self::Backup(error),
        }
    }
}

impl From<DownloadError> for CliError {
    fn from(error: DownloadError) -> Self {
        match error {
            DownloadError::Install(error) => Self::Install(error),
            DownloadError::Release(error) => Self::Release(error),
            error => Self::Download(error),
        }
    }
}

impl CliError {
    fn kind(&self) -> (&'static str, u8) {
        match self {
            Self::Open(_) | Self::Release(ReleaseError::Read(_)) => ("manifest_io", 3),
            Self::Release(ReleaseError::DigestMismatch) => ("digest_mismatch", 4),
            Self::Release(ReleaseError::SignatureMismatch) => ("signature_mismatch", 4),
            Self::Release(ReleaseError::ReadPolicy(_)) => ("trust_policy_io", 3),
            Self::Release(ReleaseError::PolicyMismatch) => ("trust_policy_mismatch", 4),
            Self::Release(ReleaseError::InactivePolicy | ReleaseError::UnauthorizedSigner) => {
                ("release_trust_denied", 4)
            }
            Self::Release(ReleaseError::InvalidTrust) => ("invalid_release_trust", 6),
            Self::OpenSignature(_) | Self::Release(ReleaseError::ReadSignature(_)) => {
                ("signature_io", 3)
            }
            Self::Release(ReleaseError::InvalidPublicKey | ReleaseError::InvalidSignature) => {
                ("invalid_signature_input", 6)
            }
            Self::Release(
                ReleaseError::ChannelMismatch
                | ReleaseError::ClientTooOld
                | ReleaseError::UnsupportedUpgrade
                | ReleaseError::UnsupportedArchitecture
                | ReleaseError::UnsupportedImageSet,
            ) => ("incompatible_release", 5),
            Self::Release(_) => ("invalid_manifest", 6),
            Self::Config(ConfigError::NotInitialized) => ("not_initialized", 7),
            Self::Config(ConfigError::Conflict) => ("deployment_conflict", 8),
            Self::Config(ConfigError::Io(_)) => ("config_io", 3),
            Self::Config(ConfigError::Serialize) => ("internal", 1),
            Self::Config(_) => ("invalid_config", 6),
            Self::Probe(ProbeError::DockerMissing) => ("docker_missing", 9),
            Self::Probe(ProbeError::ComposeUnavailable) => ("compose_unavailable", 9),
            Self::Probe(ProbeError::DaemonUnavailable) => ("docker_daemon_unavailable", 9),
            Self::Probe(ProbeError::Timeout) => ("docker_timeout", 9),
            Self::Probe(ProbeError::Io(_)) => ("docker_io", 9),
            Self::DeploymentNotReady => ("deployment_not_ready", 9),
            Self::DeploymentRecoveryRequired => ("recovery_required", 8),
            Self::Install(InstallError::Locked) => ("operation_locked", 8),
            Self::Install(InstallError::ReleaseConflict) => ("install_conflict", 8),
            Self::Install(InstallError::NotInstalled) => ("not_installed", 7),
            Self::Install(InstallError::RestoreIncomplete | InstallError::UpdateIncomplete) => {
                ("recovery_required", 8)
            }
            Self::Install(InstallError::Io(_)) => ("install_io", 3),
            Self::Install(InstallError::UnsafeInput | InstallError::UnsupportedProfile) => {
                ("invalid_install_target", 6)
            }
            Self::Install(_) => ("install_failed", 9),
            Self::Backup(BackupError::Confirmation) => ("confirmation_required", 6),
            Self::Backup(BackupError::Integrity) => ("backup_integrity", 4),
            Self::Backup(BackupError::Io(_)) => ("backup_io", 3),
            Self::Backup(BackupError::IncompatibleTarget | BackupError::TargetInspection(_)) => {
                ("invalid_restore_target", 8)
            }
            Self::Backup(BackupError::RestoreFailed(_)) => ("recovery_required", 8),
            Self::Backup(BackupError::NotReady | BackupError::Resume) => ("backup_failed", 9),
            Self::Backup(_) => ("invalid_backup", 6),
            Self::Download(DownloadError::VersionConflict) => ("release_version_conflict", 8),
            Self::Download(DownloadError::Confirmation) => ("confirmation_required", 6),
            Self::Download(DownloadError::WrongSource | DownloadError::IncompatibleChange) => {
                ("incompatible_release", 5)
            }
            Self::Download(DownloadError::NoRecovery) => ("no_update_recovery", 7),
            Self::Download(DownloadError::ApplyInterrupted(_)) => ("recovery_required", 8),
            Self::Download(DownloadError::NotReady | DownloadError::RecoveryImageUnavailable) => {
                ("update_preflight_failed", 9)
            }
            Self::Download(_) => ("update_download_failed", 9),
            Self::Version | Self::Output => ("internal", 1),
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command, cli.output, &cli.root) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let (code, status) = error.kind();
            let message = error.to_string();
            if cli.output == Output::Json {
                eprintln!("{}", serde_json::json!({"code": code, "message": message}));
            } else {
                eprintln!("erpctl: {message}");
            }
            ExitCode::from(status)
        }
    }
}

fn run(command: Command, output: Output, root: &std::path::Path) -> Result<(), CliError> {
    match command {
        Command::Install {
            release,
            port,
            dry_run,
        } => {
            let config = DeploymentConfig::load(root)?;
            if config.profile() != Profile::Development {
                return Err(InstallError::UnsupportedProfile.into());
            }
            let release = release.verify(config.channel())?;
            let plan = release.plan_install(
                config.channel(),
                &client_version()?,
                Architecture::current()?,
            )?;
            let result = compose::install(&config, root, &plan, port, dry_run)?;
            write_result(
                output,
                &serde_json::json!({"deployment": &result, "release": &plan}),
                format_args!(
                    "{}: {} on 127.0.0.1:{}",
                    result.action,
                    plan.platform_version(),
                    result.port
                ),
            )
        }
        Command::Init {
            profile,
            channel,
            dry_run,
        } => {
            let result = DeploymentConfig::init(
                root,
                profile,
                channel.unwrap_or_else(|| profile.default_channel()),
                dry_run,
            )?;
            write_result(
                output,
                &result,
                format_args!(
                    "{} ({}, {})",
                    result.action.description(),
                    result.profile.as_str(),
                    result.channel.as_str(),
                ),
            )
        }
        Command::Config { command } => {
            let config = DeploymentConfig::load(root)?;
            match command {
                ConfigCommand::Validate => write_result(
                    output,
                    &serde_json::json!({"valid": true}),
                    format_args!("Deployment configuration is valid"),
                ),
                ConfigCommand::Show => write_result(
                    output,
                    &serde_json::json!({
                        "deployment_id": config.deployment_id(),
                        "profile": config.profile(),
                        "channel": config.channel(),
                    }),
                    format_args!(
                        "Deployment {} ({}, {})",
                        config.deployment_id(),
                        config.profile().as_str(),
                        config.channel().as_str(),
                    ),
                ),
            }
        }
        Command::Version => write_result(
            output,
            &serde_json::json!({"version": VERSION}),
            format_args!("erpctl {VERSION}"),
        ),
        Command::Doctor => {
            DeploymentConfig::load(root)?;
            compose::probe_local()?;
            write_result(
                output,
                &serde_json::json!({"config": "valid", "compose": "available", "local_docker": "reachable"}),
                format_args!("Deployment configuration, Compose and local Docker access are ready"),
            )
        }
        Command::Status { require_ready } => {
            let config = DeploymentConfig::load(root)?;
            let status = compose::status(root)?;
            if require_ready {
                match status.phase {
                    "recovery_required" => return Err(CliError::DeploymentRecoveryRequired),
                    "installed" if status.ready == Some(true) => {}
                    "installed" => return Err(CliError::DeploymentNotReady),
                    _ => return Err(InstallError::NotInstalled.into()),
                }
            }
            write_result(
                output,
                &serde_json::json!({
                    "profile": config.profile(),
                    "channel": config.channel(),
                    "install": &status,
                }),
                format_args!(
                    "{} ({}): {}",
                    config.profile().as_str(),
                    config.channel().as_str(),
                    match (status.phase, status.ready) {
                        ("recovery_required", _) =>
                            "recovery required; do not start this deployment",
                        (_, Some(true)) => "installed; loopback endpoint ready",
                        (_, Some(false)) => "installed; loopback endpoint not ready",
                        _ => status.phase,
                    },
                ),
            )
        }
        Command::Start | Command::Stop | Command::Restart => {
            let config = DeploymentConfig::load(root)?;
            let action = match command {
                Command::Start => Control::Start,
                Command::Stop => Control::Stop,
                _ => Control::Restart,
            };
            let result = compose::control(&config, root, action)?;
            write_result(
                output,
                &result,
                format_args!("Deployment {}", result.action),
            )
        }
        Command::Backup { command } => match command {
            BackupCommand::Create => {
                let config = DeploymentConfig::load(root)?;
                let result = backup::create(&config, root)?;
                write_result(
                    output,
                    &result,
                    format_args!("Backup created at {}", result.bundle.display()),
                )
            }
            BackupCommand::List => {
                let config = DeploymentConfig::load(root)?;
                let entries = backup::list(&config, root)?;
                let ids = entries
                    .iter()
                    .map(|entry| entry.id().to_string())
                    .collect::<Vec<_>>();
                write_result(
                    output,
                    &entries,
                    format_args!("{} backups\n{}", entries.len(), ids.join("\n")),
                )
            }
            BackupCommand::Verify { bundle } => {
                let verified = backup::verify(&bundle)?;
                write_result(
                    output,
                    &verified,
                    format_args!("Backup {} verified", verified.id()),
                )
            }
            BackupCommand::Restore { bundle, yes } => {
                let config = DeploymentConfig::load(root)?;
                let restored = backup::restore(&config, root, &bundle, yes)?;
                write_result(
                    output,
                    &restored,
                    format_args!("Backup {} restored", restored.id()),
                )
            }
        },
        Command::Update {
            command:
                UpdateCommand::Install {
                    source_manifest,
                    source_signature,
                    release,
                    yes,
                    dry_run,
                },
        } => {
            let config = DeploymentConfig::load(root)?;
            if config.profile() != Profile::Development {
                return Err(InstallError::UnsupportedProfile.into());
            }
            let policy = release.policy()?;
            let source =
                read_verified(source_manifest, source_signature, &policy, config.channel())?;
            let target = read_verified(
                release.manifest,
                release.signature,
                &policy,
                config.channel(),
            )?;
            let result = update::apply(
                &config,
                root,
                &source,
                &target,
                &client_version()?,
                yes,
                dry_run,
            )?;
            write_result(
                output,
                &result,
                format_args!("{}: {}", result.action, result.platform_version),
            )
        }
        Command::Update {
            command: UpdateCommand::Recover { yes },
        } => {
            let config = DeploymentConfig::load(root)?;
            let result = update::recover(&config, root, yes)?;
            write_result(
                output,
                &result,
                format_args!("Recovered {}", result.platform_version),
            )
        }
        Command::Update {
            command: UpdateCommand::Status { recovery },
        } => {
            let config = DeploymentConfig::load(root)?;
            if recovery {
                let state = update::recovery_status(&config, root)?;
                let message = state.as_ref().map_or_else(
                    || "No update recovery marker found".to_owned(),
                    |state| {
                        format!(
                            "Update recovery marker found; recorded release: {}",
                            state.platform_version
                        )
                    },
                );
                return write_result(output, &state, format_args!("{message}"));
            }
            let state = update::status(&config, root)?;
            let message = state.as_ref().map_or(
                "No download attempt recorded",
                update::DownloadState::description,
            );
            write_result(output, &state, format_args!("{message}"))
        }
        Command::Update {
            command: UpdateCommand::Download { release, dry_run },
        } => {
            let config = DeploymentConfig::load(root)?;
            if config.profile() != Profile::Development {
                return Err(InstallError::UnsupportedProfile.into());
            }
            let manifest = release.verify(config.channel())?;
            let result = update::download(&config, root, &manifest, &client_version()?, dry_run)?;
            write_result(
                output,
                &result,
                format_args!("{} {}", result.action.description(), result.plan.to),
            )
        }
        Command::Update {
            command: UpdateCommand::Plan { from, release },
        } => {
            let config = DeploymentConfig::load(root)?;
            let manifest = release.verify(config.channel())?;
            let plan = manifest.plan_update(
                config.channel(),
                &client_version()?,
                &from,
                Architecture::current()?,
            )?;
            write_result(
                output,
                &plan,
                format_args!(
                    "{}: {} -> {} ({})",
                    plan.change.description(),
                    plan.from,
                    plan.to,
                    plan.channel.as_str(),
                ),
            )
        }
        Command::Release {
            command: ReleaseCommand::Verify { release, channel },
        } => {
            let manifest = release.verify(channel)?;
            let summary = manifest.summary();
            write_result(
                output,
                &serde_json::json!({
                    "release": &summary,
                    "manifest_sha256": manifest.manifest_sha256(),
                }),
                format_args!(
                    "Verified release: {} ({}; SHA-256 {})",
                    summary.platform_version,
                    summary.channel.as_str(),
                    manifest.manifest_sha256(),
                ),
            )
        }
        Command::Release {
            command:
                ReleaseCommand::Validate {
                    manifest,
                    sha256,
                    signature,
                    public_key,
                    channel,
                    from,
                },
        } => {
            let input = File::open(manifest).map_err(|error| CliError::Open(error.kind()))?;
            let signature = signature
                .zip(public_key)
                .map(|(path, key)| read_signature(path, &key))
                .transpose()?;
            let manifest = Manifest::read(input, sha256.as_deref(), signature.as_ref())?;
            manifest.check_selection(channel, &client_version()?, from.as_ref())?;
            let digest_checked = sha256.is_some();
            let signature_checked = signature.is_some();
            let summary = manifest.summary();
            write_result(
                output,
                &serde_json::json!({
                    "release": &summary,
                    "digest_checked": digest_checked,
                    "signature_checked": signature_checked,
                }),
                format_args!(
                    "Valid release manifest: {} ({}, {} images; digest {}; signature {})",
                    summary.platform_version,
                    summary.channel.as_str(),
                    summary.images,
                    if digest_checked {
                        "matched"
                    } else {
                        "not checked"
                    },
                    if signature_checked {
                        "verified"
                    } else {
                        "not checked"
                    }
                ),
            )
        }
    }
}

fn read_signature(path: PathBuf, public_key: &str) -> Result<SignatureCheck, CliError> {
    let file = File::open(path).map_err(|error| CliError::OpenSignature(error.kind()))?;
    Ok(SignatureCheck::read(public_key, file)?)
}

fn client_version() -> Result<Version, CliError> {
    Version::parse(VERSION).map_err(|_| CliError::Version)
}

fn read_verified(
    manifest: PathBuf,
    signature: PathBuf,
    policy: &TrustPolicy,
    channel: Channel,
) -> Result<VerifiedManifest, CliError> {
    let signature = File::open(signature).map_err(|error| CliError::OpenSignature(error.kind()))?;
    let input = File::open(manifest).map_err(|error| CliError::Open(error.kind()))?;
    Ok(VerifiedManifest::read(input, signature, policy, channel)?)
}

fn write_result(
    output: Output,
    json: &impl Serialize,
    text: std::fmt::Arguments<'_>,
) -> Result<(), CliError> {
    use std::io::Write;
    let mut stdout = io::stdout().lock();
    match output {
        Output::Text => writeln!(stdout, "{text}").map_err(|_| CliError::Output),
        Output::Json => {
            serde_json::to_writer(&mut stdout, json).map_err(|_| CliError::Output)?;
            writeln!(stdout).map_err(|_| CliError::Output)
        }
    }
}

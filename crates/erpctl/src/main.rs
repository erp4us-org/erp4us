use std::{fs::File, io, path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand, ValueEnum};
use erpctl::compose::{self, ProbeError};
use erpctl::config::{ConfigError, DeploymentConfig, Profile};
use erpctl::release::{
    Architecture, Channel, Manifest, ReleaseError, SignatureCheck, VerifiedManifest,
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
    /// Inspect local deployment configuration, never secrets.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Check local configuration, Compose and Docker access without changing services.
    Doctor,
    /// Print the erpctl version.
    Version,
    /// Inspect local release metadata without deploying it.
    Release {
        #[command(subcommand)]
        command: ReleaseCommand,
    },
    /// Plan changes to a registered deployment using verified release metadata.
    Update {
        #[command(subcommand)]
        command: UpdateCommand,
    },
}

#[derive(Subcommand)]
enum UpdateCommand {
    /// Build a read-only plan from the explicitly reported installed version.
    Plan {
        #[arg(long)]
        from: Version,
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        signature: PathBuf,
        /// Independently trusted public key (64 lowercase hexadecimal characters).
        #[arg(long)]
        public_key: String,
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

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("cannot open the manifest ({0})")]
    Open(io::ErrorKind),
    #[error("cannot open the detached signature ({0})")]
    OpenSignature(io::ErrorKind),
    #[error("the installed erpctl build has an invalid version")]
    Version,
    #[error(transparent)]
    Release(#[from] ReleaseError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Probe(#[from] ProbeError),
    #[error("cannot write command output")]
    Output,
}

impl CliError {
    fn kind(&self) -> (&'static str, u8) {
        match self {
            Self::Open(_) | Self::Release(ReleaseError::Read(_)) => ("manifest_io", 3),
            Self::Release(ReleaseError::DigestMismatch) => ("digest_mismatch", 4),
            Self::Release(ReleaseError::SignatureMismatch) => ("signature_mismatch", 4),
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
                | ReleaseError::UnsupportedArchitecture,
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
        Command::Update {
            command:
                UpdateCommand::Plan {
                    from,
                    manifest,
                    signature,
                    public_key,
                },
        } => {
            let config = DeploymentConfig::load(root)?;
            let signature = read_signature(signature, &public_key)?;
            let input = File::open(manifest).map_err(|error| CliError::Open(error.kind()))?;
            let manifest = VerifiedManifest::read(input, &signature)?;
            let installed_client = Version::parse(VERSION).map_err(|_| CliError::Version)?;
            let plan = manifest.plan_update(
                config.channel(),
                &installed_client,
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
            let client_version = Version::parse(VERSION).map_err(|_| CliError::Version)?;
            manifest.check_selection(channel, &client_version, from.as_ref())?;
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

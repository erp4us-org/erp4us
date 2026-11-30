use std::{fs::File, io, path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand, ValueEnum};
use erpctl::release::{Channel, Manifest, ReleaseError, SignatureCheck};
use semver::Version;
use serde::Serialize;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(version, about = "Operate erp4us deployments")]
struct Cli {
    #[arg(long, global = true, value_enum, default_value_t = Output::Text)]
    output: Output,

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
    /// Print the erpctl version.
    Version,
    /// Inspect local release metadata without deploying it.
    Release {
        #[command(subcommand)]
        command: ReleaseCommand,
    },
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
                | ReleaseError::UnsupportedUpgrade,
            ) => ("incompatible_release", 5),
            Self::Release(_) => ("invalid_manifest", 6),
            Self::Version | Self::Output => ("internal", 1),
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command, cli.output) {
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

fn run(command: Command, output: Output) -> Result<(), CliError> {
    match command {
        Command::Version => write_result(
            output,
            &serde_json::json!({"version": VERSION}),
            format_args!("erpctl {VERSION}"),
        ),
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
                .map(|(path, key)| {
                    let file =
                        File::open(path).map_err(|error| CliError::OpenSignature(error.kind()))?;
                    SignatureCheck::read(&key, file).map_err(CliError::from)
                })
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

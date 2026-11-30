use std::{
    io,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use thiserror::Error;

const LOCAL_HOST: &str = "unix:///var/run/docker.sock";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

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
    let mut child = Command::new("docker")
        .args(args)
        .env_remove("DOCKER_CONTEXT")
        .env_remove("DOCKER_HOST")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ProbeError::DockerMissing
            } else {
                ProbeError::Io(error.kind())
            }
        })?;

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if started.elapsed() < PROBE_TIMEOUT => sleep(Duration::from_millis(25)),
            Ok(None) => {
                child
                    .kill()
                    .and_then(|()| child.wait())
                    .map_err(|error| ProbeError::Io(error.kind()))?;
                return Err(ProbeError::Timeout);
            }
            Err(error) => return Err(ProbeError::Io(error.kind())),
        }
    }
}

use super::{Extraction, MAX_LINES, MAX_PAGES, MAX_PDF_BYTES, MAX_TEXT_BYTES, parser};
use crate::{
    downloads::verified_bytes,
    http::{App, Reply, unavailable},
    model::VersionRecord,
};
use rustix::process::{Resource, Rlimit, Signal, setrlimit};
use std::{
    env,
    io::{self, Read},
    os::unix::process::ExitStatusExt,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
    time::timeout,
};

pub(crate) const WORKER_ARG: &str = "--read-pdf-evidence";
const WORKER_TIMEOUT: Duration = Duration::from_secs(2);
// Printable ASCII and line breaks can each take two bytes in JSON.
const MAX_REPLY_BYTES: u64 = 2 * MAX_TEXT_BYTES as u64 + 128;
static EXTRACTIONS: Semaphore = Semaphore::const_new(2);

pub(super) async fn extract(app: &App, version: &VersionRecord) -> Reply<Extraction> {
    let permit = EXTRACTIONS.try_acquire().map_err(|_| unavailable())?;
    let bytes = verified_bytes(app, version).await?;
    // Keep the slot until the child exits, including when a caller disconnects.
    tokio::spawn(async move {
        let _permit = permit;
        extract_in_child(&bytes).await.map_err(|_| unavailable())
    })
    .await
    .map_err(|_| unavailable())?
}

async fn extract_in_child(bytes: &[u8]) -> io::Result<Extraction> {
    let mut child = Command::new(env::current_exe()?)
        .arg(WORKER_ARG)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let pipe_error = || io::Error::other("Missing PDF worker pipe");
    let mut stdin = child.stdin.take().ok_or_else(pipe_error)?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(pipe_error)?
        .take(MAX_REPLY_BYTES + 1);
    let mut reply = Vec::new();
    let exchange = async {
        let (write, read) = tokio::join!(
            async move { stdin.write_all(bytes).await },
            stdout.read_to_end(&mut reply),
        );
        Ok::<_, io::Error>((write, read, child.wait().await?))
    };
    let Ok(result) = timeout(WORKER_TIMEOUT, exchange).await else {
        child.kill().await?;
        return Ok(Extraction::PdfLimitExceeded);
    };
    let (write, read, status) = result?;
    if status
        .signal()
        .is_some_and(|signal| signal == Signal::XCPU.as_raw() || signal == Signal::KILL.as_raw())
    {
        return Ok(Extraction::PdfLimitExceeded);
    }
    if !status.success() || reply.len() as u64 > MAX_REPLY_BYTES {
        return Err(io::Error::other("PDF worker failed"));
    }
    write?;
    read?;
    let result: Extraction = serde_json::from_slice(&reply)?;
    if let Extraction::TextAvailable { page, text } = &result
        && (!(1..=MAX_PAGES).contains(page)
            || text.is_empty()
            || text.len() > MAX_TEXT_BYTES
            || text.lines().count() > MAX_LINES)
    {
        return Err(io::Error::other("PDF worker returned invalid evidence"));
    }
    Ok(result)
}

pub(crate) fn run_worker() -> io::Result<()> {
    const ADDRESS_SPACE_BYTES: u64 = 256 * 1024 * 1024;
    for (resource, soft, hard) in [
        (Resource::As, ADDRESS_SPACE_BYTES, ADDRESS_SPACE_BYTES),
        (Resource::Cpu, 1, 2),
        (Resource::Core, 0, 0),
    ] {
        setrlimit(
            resource,
            Rlimit {
                current: Some(soft),
                maximum: Some(hard),
            },
        )?;
    }
    let mut bytes = Vec::new();
    io::stdin()
        .take(MAX_PDF_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let result = if bytes.len() <= MAX_PDF_BYTES {
        parser::extract(&bytes)
    } else {
        Extraction::PdfLimitExceeded
    };
    serde_json::to_writer(io::stdout().lock(), &result)?;
    Ok(())
}

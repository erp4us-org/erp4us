use super::{
    Extraction, MAX_LINES, MAX_PAGES, MAX_PDF_BYTES, MAX_TEXT_BYTES, PdfText, pages, parser,
};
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
pub(crate) const TEXT_WORKER_ARG: &str = "--read-pdf-text";
const WORKER_TIMEOUT: Duration = Duration::from_secs(2);
const TEXT_WORKER_TIMEOUT: Duration = Duration::from_secs(20);
/// Larger PDFs are not indexed.
pub(crate) const MAX_TEXT_PDF_BYTES: usize = 16 * 1024 * 1024;
// JSON escaping at most doubles printable text; control characters take six bytes.
const MAX_TEXT_REPLY_BYTES: u64 = 6 * pages::MAX_TEXT_BYTES as u64 + 64 * pages::MAX_PAGES as u64;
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

/// Page text for the search index, read by a sandboxed child process. One at a
/// time, so indexing cannot starve evidence reads.
pub(crate) async fn page_text(bytes: Vec<u8>) -> io::Result<PdfText> {
    static TEXT: Semaphore = Semaphore::const_new(1);
    if bytes.len() > MAX_TEXT_PDF_BYTES {
        return Ok(PdfText::LimitExceeded);
    }
    let _permit = TEXT
        .acquire()
        .await
        .map_err(|_| io::Error::other("closed"))?;
    let (reply, status) = match run_child(
        TEXT_WORKER_ARG,
        &bytes,
        MAX_TEXT_REPLY_BYTES,
        TEXT_WORKER_TIMEOUT,
    )
    .await?
    {
        Some(result) => result,
        None => return Ok(PdfText::LimitExceeded),
    };
    if limit_signal(status) {
        return Ok(PdfText::LimitExceeded);
    }
    if !status.success() || reply.len() as u64 > MAX_TEXT_REPLY_BYTES {
        return Err(io::Error::other("PDF text worker failed"));
    }
    let result: PdfText = serde_json::from_slice(&reply)?;
    if let PdfText::Pages { pages: list } = &result
        && (list.is_empty()
            || list.len() > pages::MAX_PAGES
            || list.iter().map(|page| page.text.len()).sum::<usize>() > pages::MAX_TEXT_BYTES)
    {
        return Err(io::Error::other("PDF text worker returned invalid text"));
    }
    Ok(result)
}

fn limit_signal(status: std::process::ExitStatus) -> bool {
    status
        .signal()
        .is_some_and(|signal| signal == Signal::XCPU.as_raw() || signal == Signal::KILL.as_raw())
}

/// Runs this binary as a worker with an empty environment. `None` means it timed out.
async fn run_child(
    arg: &str,
    bytes: &[u8],
    max_reply: u64,
    limit: Duration,
) -> io::Result<Option<(Vec<u8>, std::process::ExitStatus)>> {
    let mut child = Command::new(env::current_exe()?)
        .arg(arg)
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
        .take(max_reply + 1);
    let mut reply = Vec::new();
    let exchange = async {
        let (write, read) = tokio::join!(
            async move { stdin.write_all(bytes).await },
            stdout.read_to_end(&mut reply),
        );
        Ok::<_, io::Error>((write, read, child.wait().await?))
    };
    let Ok(result) = timeout(limit, exchange).await else {
        child.kill().await?;
        return Ok(None);
    };
    let (write, read, status) = result?;
    if status.success() {
        write?;
        read?;
    }
    Ok(Some((reply, status)))
}

async fn extract_in_child(bytes: &[u8]) -> io::Result<Extraction> {
    let Some((reply, status)) =
        run_child(WORKER_ARG, bytes, MAX_REPLY_BYTES, WORKER_TIMEOUT).await?
    else {
        return Ok(Extraction::PdfLimitExceeded);
    };
    if limit_signal(status) {
        return Ok(Extraction::PdfLimitExceeded);
    }
    if !status.success() || reply.len() as u64 > MAX_REPLY_BYTES {
        return Err(io::Error::other("PDF worker failed"));
    }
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
    limit_self(256 * 1024 * 1024, 1)?;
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

pub(crate) fn run_text_worker() -> io::Result<()> {
    limit_self(768 * 1024 * 1024, 10)?;
    let mut bytes = Vec::new();
    io::stdin()
        .take(MAX_TEXT_PDF_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let result = if bytes.len() <= MAX_TEXT_PDF_BYTES {
        pages::extract(&bytes)
    } else {
        PdfText::LimitExceeded
    };
    serde_json::to_writer(io::stdout().lock(), &result)?;
    Ok(())
}

fn limit_self(address_space: u64, cpu_seconds: u64) -> io::Result<()> {
    for (resource, soft, hard) in [
        (Resource::As, address_space, address_space),
        (Resource::Cpu, cpu_seconds, cpu_seconds + 1),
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
    Ok(())
}

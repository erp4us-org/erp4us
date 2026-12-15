//! Read-only PDF evidence; the parser runs outside the HTTP server process.
use crate::{
    content::PDF,
    http::{App, Reply},
    purchase_order_evidence::Source,
};
use axum::{
    Extension,
    extract::{Path, State},
    http::HeaderMap,
};
use erp4us_identity::Scope;
use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
mod pages;
#[cfg(target_os = "linux")]
mod parser;
#[cfg(target_os = "linux")]
mod worker;
#[cfg(target_os = "linux")]
pub(crate) use worker::{TEXT_WORKER_ARG, WORKER_ARG, page_text, run_text_worker, run_worker};

const MAX_PDF_BYTES: usize = 512 * 1024;
const MAX_PAGES: usize = 8;
const MAX_TEXT_BYTES: usize = 4096;
const MAX_LINES: usize = 32;

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Extraction {
    TextAvailable { page: usize, text: String },
    UnsupportedMediaType,
    UnsupportedPdf,
    ScanOrNoText,
    EncryptedPdf,
    MalformedPdf,
    AmbiguousText,
    PdfLimitExceeded,
}

/// Text of each page with text, for the search index.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum PdfText {
    Pages { pages: Vec<PageText> },
    NoText,
    Encrypted,
    Malformed,
    LimitExceeded,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageText {
    pub(crate) page: u32,
    pub(crate) text: String,
}

pub(crate) async fn read(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path(path): Path<(String, i64, String)>,
    headers: HeaderMap,
) -> Reply {
    let source = Source::load(&app, &headers, scope, path).await?;
    let version = &source.version;
    let extraction = match version.media_type.as_str() {
        PDF if version.size_bytes > MAX_PDF_BYTES as i64 => Extraction::PdfLimitExceeded,
        PDF => {
            #[cfg(target_os = "linux")]
            {
                worker::extract(&app, version).await?
            }
            #[cfg(not(target_os = "linux"))]
            {
                Extraction::UnsupportedPdf
            }
        }
        _ => Extraction::UnsupportedMediaType,
    };
    source.finish(&app, &headers, scope, extraction).await
}

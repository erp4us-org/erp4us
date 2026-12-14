//! Read-only extraction from one authorized, immutable purchase-order EML.
use crate::{
    content::{self, EML, MSG},
    downloads::verified_bytes,
    http::{App, Reply, db_error, json, not_found, parse_uuid, unavailable},
    model::DocumentRecord,
    uploads::readable,
};
use axum::{
    Extension,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use erp4us_identity::Scope;
use mail_parser::{DecodeProblems, HeaderName, MessageParser, MessagePart, PartFlags};
use serde::Serialize;
use std::collections::BTreeSet;
use tokio::sync::Semaphore;
use uuid::Uuid;

const MAX_MAIL_BYTES: i64 = 256 * 1024;
const MAX_TEXT_BYTES: usize = 4096;
const MAX_TEXT_LINES: usize = 32;
const MAX_PARTS: usize = 32;
const MAX_DEPTH: usize = 6;
static EXTRACTIONS: Semaphore = Semaphore::const_new(4);

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Extraction {
    TextAvailable { mime_part: u32, text: String },
    AmbiguousPlainText,
    MalformedMail,
    MailTooLarge,
    TextTooLarge,
    UnsupportedMsg,
    UnsupportedMediaType,
    NoPlainText,
    UnsupportedEncoding,
    BinaryText,
}

#[derive(Serialize)]
struct Evidence {
    document_id: Uuid,
    version: i64,
    purchase_order_id: Uuid,
    sha256: String,
    media_type: String,
    #[serde(flatten)]
    extraction: Extraction,
}

pub(crate) async fn read(
    State(app): State<App>,
    Extension(scope): Extension<Scope>,
    Path((document, number, purchase)): Path<(String, i64, String)>,
    headers: HeaderMap,
) -> Reply {
    let document_id = parse_uuid(&document)?;
    let purchase_order_id = parse_uuid(&purchase)?;
    let id = document_id.to_string();
    let record = app
        .store
        .document(scope, &id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    authorize_link(&app, &headers, scope, &record, purchase_order_id).await?;
    let version = app
        .store
        .version(scope, &id, number)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    let extraction = match version.media_type.as_str() {
        EML if version.size_bytes > MAX_MAIL_BYTES => Extraction::MailTooLarge,
        EML => {
            let permit = EXTRACTIONS.try_acquire().map_err(|_| unavailable())?;
            let bytes = verified_bytes(&app, &version).await?;
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                extract(&bytes)
            })
            .await
            .map_err(|_| unavailable())?
        }
        MSG => Extraction::UnsupportedMsg,
        _ => Extraction::UnsupportedMediaType,
    };
    // Link edits during storage I/O must not return evidence for a removed PO.
    let current = app
        .store
        .document(scope, &id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_found)?;
    if current.revision != record.revision {
        authorize_link(&app, &headers, scope, &current, purchase_order_id).await?;
    }
    Ok(json(
        StatusCode::OK,
        &Evidence {
            document_id,
            version: version.version,
            purchase_order_id,
            sha256: version.sha256,
            media_type: version.media_type,
            extraction,
        },
    ))
}

async fn authorize_link(
    app: &App,
    headers: &HeaderMap,
    scope: Scope,
    record: &DocumentRecord,
    purchase_order_id: Uuid,
) -> Reply<()> {
    if !record.references().is_some_and(|references| {
        references.iter().any(|reference| {
            reference.kind == "purchase-order" && reference.id == purchase_order_id
        })
    }) {
        return Err(not_found());
    }
    readable(app, headers, scope, record).await
}

fn extract(bytes: &[u8]) -> Extraction {
    use Extraction::*;
    if content::validate(EML, bytes).is_err() {
        return MalformedMail;
    }
    let parser = MessageParser::new()
        .max_depth(MAX_DEPTH)
        .max_parts(MAX_PARTS)
        .max_encoded_nesting(0);
    let Some(message) = parser.parse(bytes) else {
        return MalformedMail;
    };
    if message
        .parts()
        .any(|part| part.flags().contains(PartFlags::LIMIT_REACHED))
    {
        return MailTooLarge;
    }
    let mut pending = vec![message.root_part()];
    let mut plain = None;
    while let Some(part) = pending.pop() {
        if conflicting_headers(part) {
            return MalformedMail;
        }
        if part.attachment_name().is_some()
            || part
                .content_disposition()
                .is_some_and(|value| !value.is_inline())
        {
            continue;
        }
        if part.flags().intersects(
            PartFlags::MISSING_DELIMITER
                | PartFlags::FALLBACK_DELIMITER
                | PartFlags::NO_BLANK_LINE
                | PartFlags::UNTERMINATED,
        ) {
            return MalformedMail;
        }
        if part.is_content_type("multipart", "mixed")
            || part.is_content_type("multipart", "alternative")
        {
            if !part.is_multipart() || part.children().len() == 0 {
                return MalformedMail;
            }
            if part.content_transfer_encoding().is_some_and(|encoding| {
                !encoding.eq_ignore_ascii_case("7bit") && !encoding.eq_ignore_ascii_case("8bit")
            }) {
                return UnsupportedEncoding;
            }
            pending.extend(part.children().rev());
            continue;
        }
        if part
            .content_type()
            .is_some_and(|value| value.ctype() == "multipart")
        {
            return UnsupportedMediaType;
        }
        if part.content_type().is_some() && !part.is_content_type("text", "plain") {
            continue;
        }
        if plain.is_some() {
            return AmbiguousPlainText;
        }
        plain = Some(part);
    }
    plain.map_or(NoPlainText, decode_plain)
}

fn conflicting_headers(part: MessagePart<'_>) -> bool {
    let headers = part.headers();
    [
        (HeaderName::ContentType, part.content_type().is_some()),
        (
            HeaderName::ContentDisposition,
            part.content_disposition().is_some(),
        ),
        (
            HeaderName::ContentTransferEncoding,
            part.content_transfer_encoding().is_some(),
        ),
    ]
    .into_iter()
    .any(|(name, parsed)| headers.all(name).take(2).count() != usize::from(parsed))
        || part
            .content_type()
            .into_iter()
            .chain(part.content_disposition())
            .any(|field| {
                let mut names = BTreeSet::new();
                field.attributes().any(|(name, _)| !names.insert(name))
            })
}

fn decode_plain(part: MessagePart<'_>) -> Extraction {
    use Extraction::*;
    let content_type = part.content_type();
    let charset = content_type.and_then(|value| value.attribute("charset"));
    let utf8 = charset.is_some_and(|name| name.eq_ignore_ascii_case("utf-8"));
    if !utf8 && charset.is_some_and(|name| !name.eq_ignore_ascii_case("us-ascii"))
        || content_type.is_some_and(|value| {
            value
                .attribute("format")
                .is_some_and(|format| !format.eq_ignore_ascii_case("fixed"))
        })
    {
        return UnsupportedEncoding;
    }
    let encoding = part.content_transfer_encoding().unwrap_or("7bit");
    if encoding.eq_ignore_ascii_case("binary") {
        return BinaryText;
    }
    let (decoded, problems) = part.decoded_checked();
    if problems.contains(DecodeProblems::UNKNOWN_TRANSFER_ENCODING) {
        return UnsupportedEncoding;
    }
    if !problems.is_empty() {
        return MalformedMail;
    }
    let Ok(text) = std::str::from_utf8(&decoded) else {
        return BinaryText;
    };
    if !text.is_ascii() && (!utf8 || encoding.eq_ignore_ascii_case("7bit")) {
        return BinaryText;
    }
    if text.len() > MAX_TEXT_BYTES || text.lines().count() > MAX_TEXT_LINES {
        return TextTooLarge;
    }
    if text
        .lines()
        .any(|line| line.chars().any(|ch| ch != '\t' && ch.is_control()))
    {
        return BinaryText;
    }
    if text.trim_ascii().is_empty() {
        return NoPlainText;
    }
    TextAvailable {
        mime_part: part.id() + 1,
        text: text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str =
        "From: fixture@example.invalid\r\nDate: Mon, 14 Dec 2026 10:00:00 +0000\r\n";

    #[test]
    fn uses_only_the_inline_plain_part() {
        let mail = format!(
            "{HEADER}Content-Type: multipart/mixed; boundary=test\r\n\r\n\
             --test\r\nContent-Type: text/plain; charset=UTF-8\r\n\
             Content-Transfer-Encoding: quoted-printable\r\n\r\nA=C3=A4\r\n\
             --test\r\nContent-Type: text/plain; name=attachment.txt\r\n\r\nIgnore me\r\n\
             --test\r\nContent-Type: message/rfc822\r\n\r\n{HEADER}\r\nForwarded\r\n\
             --test--\r\n"
        );
        assert_eq!(
            extract(mail.as_bytes()),
            Extraction::TextAvailable {
                mime_part: 2,
                text: "Aä".into()
            }
        );
    }

    #[test]
    fn refuses_ambiguous_mime_metadata_and_decoding() {
        for (fields, outcome) in [
            (
                "Content-Type: text/html\r\nContent-Type: text/plain\r\n",
                Extraction::MalformedMail,
            ),
            (
                "Content-Type: text/plain; charset=us-ascii; charset=utf-8\r\n",
                Extraction::MalformedMail,
            ),
            (
                "Content-Type: text/plain; charset=x-unknown\r\n",
                Extraction::UnsupportedEncoding,
            ),
            (
                "Content-Transfer-Encoding: x-unknown\r\n",
                Extraction::UnsupportedEncoding,
            ),
            (
                "Content-Transfer-Encoding: binary\r\n",
                Extraction::BinaryText,
            ),
        ] {
            assert_eq!(
                extract(format!("{HEADER}{fields}\r\nbody").as_bytes()),
                outcome
            );
        }
    }

    #[test]
    fn refuses_partial_results_after_a_parser_limit() {
        let parts = "--outer\r\nContent-Type: text/plain\r\n\r\nBody\r\n".repeat(MAX_PARTS);
        let mail = format!(
            "{HEADER}Content-Type: multipart/mixed; boundary=outer\r\n\r\n{parts}--outer--"
        );
        assert_eq!(extract(mail.as_bytes()), Extraction::MailTooLarge);
    }
}

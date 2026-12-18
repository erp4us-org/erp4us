//! The inbound mail filter, decided at intake.
//!
//! An allowlist: the mail body, PDF, XML e-invoices, PNG, JPEG, and plain text or CSV files.
//! The type comes from the bytes, never from the file name or the declared MIME type, so a
//! renamed program is still refused. Everything else is skipped with a short reason; a skipped
//! part is never stored or opened. Nothing here executes or renders content: HTML bodies are
//! reduced to text when read, and accepted files are only stored and served as downloads.
use crate::content;
use mail_parser::{Message, MessagePart, MessageRef, PartKind};
use std::io::Cursor;

pub(crate) const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
pub(crate) const MAX_ATTACHMENTS: usize = 20;
/// Nested forwarded mails whose attachments are still looked at.
const MAX_NESTING: usize = 3;

pub(crate) const ARCHIVE: &str = "archives are not processed";
pub(crate) const PROGRAM: &str = "programs and scripts are not processed";
pub(crate) const MACRO: &str = "Office files with macros are not processed";
pub(crate) const OFFICE: &str = "Office documents are not processed; ask for a PDF";
pub(crate) const OLD_OFFICE: &str = "files in the old Office or installer format are not processed";
pub(crate) const ENCRYPTED: &str = "encrypted or password-protected files are not processed";
pub(crate) const ACTIVE_PDF: &str = "PDF files with scripts or launch actions are not processed";
pub(crate) const DAMAGED: &str = "the file is damaged or not what its content claims to be";
pub(crate) const MARKUP: &str = "HTML and other web files are not processed";
pub(crate) const DOCTYPE: &str = "XML with a document type declaration is not processed";
pub(crate) const NOT_INVOICE: &str = "only XML e-invoices (XRechnung, ZUGFeRD) are processed";
pub(crate) const TEXT_NAME: &str = "only .txt and .csv text files are processed";
pub(crate) const TEXT_ENCODING: &str = "the text file has an unknown character encoding";
pub(crate) const UNKNOWN: &str = "this file type is not processed";
pub(crate) const EMPTY: &str = "the file is empty";
pub(crate) const TOO_LARGE: &str = "the file is larger than the 10 MB attachment limit";
pub(crate) const TOO_MANY: &str = "a mail is processed with at most 20 attachments";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Pdf,
    EInvoice,
    Png,
    Jpeg,
    Text,
    Csv,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::EInvoice => "e_invoice",
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Text => "text",
            Self::Csv => "csv",
        }
    }

    pub(crate) fn media_type(self) -> &'static str {
        match self {
            Self::Pdf => content::PDF,
            Self::EInvoice => "application/xml",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Text => "text/plain",
            Self::Csv => "text/csv",
        }
    }
}

/// One attachment as found in the mail, with the filter's verdict.
pub(crate) struct Item {
    pub(crate) file_name: String,
    pub(crate) declared_type: String,
    pub(crate) size_bytes: usize,
    /// The accepted kind and the bytes to store, or why the part was skipped.
    pub(crate) verdict: Result<(Kind, Vec<u8>), &'static str>,
}

fn clip(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_control())
        .take(max)
        .collect()
}

/// Every attachment of the mail and of mails forwarded as attachments, each with a verdict.
pub(crate) fn items(message: &Message<'_>) -> Vec<Item> {
    let mut out = Vec::new();
    walk(message.root(), 0, &mut out);
    out
}

fn walk(message: MessageRef<'_>, depth: usize, out: &mut Vec<Item>) {
    for part in message.attachments() {
        if let PartKind::Message(nested) = part.kind()
            && depth < MAX_NESTING
        {
            walk(nested, depth + 1, out);
            continue;
        }
        let declared_type = part
            .content_type()
            .map(|kind| {
                clip(
                    &format!(
                        "{}/{}",
                        kind.ctype(),
                        kind.subtype().unwrap_or("octet-stream")
                    ),
                    100,
                )
                .to_ascii_lowercase()
            })
            .unwrap_or_else(|| "application/octet-stream".into());
        let name = part.attachment_name();
        let size_bytes = part.decoded_len();
        let verdict = if out.len() >= MAX_ATTACHMENTS {
            Err(TOO_MANY)
        } else if size_bytes > MAX_ATTACHMENT_BYTES {
            Err(TOO_LARGE)
        } else {
            judge(&part, name, &declared_type)
        };
        out.push(Item {
            file_name: clip(name.unwrap_or("attachment"), 200),
            declared_type,
            size_bytes,
            verdict,
        });
    }
}

fn judge(
    part: &MessagePart<'_>,
    name: Option<&str>,
    declared: &str,
) -> Result<(Kind, Vec<u8>), &'static str> {
    let bytes = part.decoded();
    match classify(name, declared, &bytes) {
        Ok(kind) => Ok((kind, bytes.into_owned())),
        // A text part in a legacy charset is stored as UTF-8.
        Err(TEXT_ENCODING) if matches!(part.kind(), PartKind::Text) => {
            let text = part.text().ok_or(TEXT_ENCODING)?;
            let kind = classify(name, declared, text.as_bytes())?;
            Ok((kind, text.into_owned().into_bytes()))
        }
        Err(reason) => Err(reason),
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// A PDF name such as `/JS`, not the start of a longer name such as `/JSON`.
fn has_pdf_name(bytes: &[u8], name: &[u8]) -> bool {
    bytes.windows(name.len() + 1).any(|window| {
        &window[..name.len()] == name
            && matches!(
                window[name.len()],
                b' ' | b'\t' | b'\r' | b'\n' | b'(' | b'<' | b'[' | b'/' | b'>'
            )
    })
}

fn extension(name: Option<&str>) -> Option<String> {
    name?
        .rsplit_once('.')
        .map(|(_, extension)| extension.trim().to_ascii_lowercase())
}

/// The allowed kind of the bytes, or why they are skipped. The name and the declared type
/// never make a file acceptable; they only tell text from CSV and pick a clearer reason.
pub(crate) fn classify(
    name: Option<&str>,
    declared: &str,
    bytes: &[u8],
) -> Result<Kind, &'static str> {
    if bytes.is_empty() {
        return Err(EMPTY);
    }
    if bytes.starts_with(b"%PDF-") {
        content::validate(content::PDF, bytes).map_err(|_| DAMAGED)?;
        if has_pdf_name(bytes, b"/Encrypt") {
            return Err(ENCRYPTED);
        }
        if has_pdf_name(bytes, b"/JavaScript")
            || has_pdf_name(bytes, b"/JS")
            || has_pdf_name(bytes, b"/Launch")
        {
            return Err(ACTIVE_PDF);
        }
        return Ok(Kind::Pdf);
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return content::validate("image/png", bytes)
            .map(|()| Kind::Png)
            .map_err(|_| DAMAGED);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return content::validate("image/jpeg", bytes)
            .map(|()| Kind::Jpeg)
            .map_err(|_| DAMAGED);
    }
    if let Some(reason) = refused_binary(bytes) {
        return Err(reason);
    }
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if text.trim_ascii_start().starts_with(b"<") {
        return markup(text);
    }
    if text.starts_with(b"{\\rtf") {
        return Err(OFFICE);
    }
    let plain = std::str::from_utf8(text).ok().filter(|text| {
        !text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n' | '\x0c'))
    });
    if plain.is_none() {
        let binary = text
            .iter()
            .take(4096)
            .any(|&byte| byte == 0 || (byte < 0x20 && !b"\t\r\n\x0c".contains(&byte)));
        return Err(if binary {
            if declared.contains("pkcs7") || declared.contains("pgp") {
                ENCRYPTED
            } else {
                UNKNOWN
            }
        } else {
            TEXT_ENCODING
        });
    }
    if text.starts_with(b"#!") {
        return Err(PROGRAM);
    }
    if find(
        text.get(..256).unwrap_or(text),
        b"-----BEGIN PGP MESSAGE-----",
    ) {
        return Err(ENCRYPTED);
    }
    match extension(name).as_deref() {
        Some("csv") => Ok(Kind::Csv),
        Some("txt") => Ok(Kind::Text),
        None if declared == "text/plain" => Ok(Kind::Text),
        None if declared == "text/csv" => Ok(Kind::Csv),
        _ => Err(TEXT_NAME),
    }
}

fn refused_binary(bytes: &[u8]) -> Option<&'static str> {
    const ARCHIVES: [&[u8]; 7] = [
        b"Rar!\x1a\x07",
        b"7z\xBC\xAF\x27\x1C",
        b"\x1f\x8b",
        b"BZh",
        b"\xFD7zXZ\x00",
        b"MSCF",
        b"\x28\xB5\x2F\xFD",
    ];
    const PROGRAMS: [&[u8]; 6] = [
        b"MZ",
        b"\x7fELF",
        b"\xCA\xFE\xBA\xBE",
        b"\xCF\xFA\xED\xFE",
        b"\xCE\xFA\xED\xFE",
        b"\0asm",
    ];
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return Some(
            if find(bytes, b"vbaProject.bin") || find(bytes, b"vbaData.xml") {
                MACRO
            } else if find(bytes, b"[Content_Types].xml")
                || find(bytes, b"mimetypeapplication/vnd.oasis")
            {
                OFFICE
            } else {
                ARCHIVE
            },
        );
    }
    if bytes.starts_with(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
        // Encrypted Office files of every version are compound files with this stream.
        let encrypted = cfb::CompoundFile::open(Cursor::new(bytes))
            .map(|file| file.exists("/EncryptedPackage"))
            .unwrap_or(false);
        return Some(if encrypted { ENCRYPTED } else { OLD_OFFICE });
    }
    if ARCHIVES.iter().any(|magic| bytes.starts_with(magic))
        || bytes.get(257..262) == Some(b"ustar")
    {
        return Some(ARCHIVE);
    }
    PROGRAMS
        .iter()
        .any(|magic| bytes.starts_with(magic))
        .then_some(PROGRAM)
}

/// XML is accepted only as an e-invoice: a CII (ZUGFeRD, Factur-X, XRechnung) or UBL
/// (XRechnung) root in its namespace, without a document type declaration.
fn markup(text: &[u8]) -> Result<Kind, &'static str> {
    let Ok(text) = std::str::from_utf8(text) else {
        return Err(UNKNOWN);
    };
    let lower = text
        .get(..text.len().min(1024))
        .unwrap_or(text)
        .to_ascii_lowercase();
    if lower.contains("<!doctype html") || lower.contains("<html") || lower.contains("<svg") {
        return Err(MARKUP);
    }
    if text.contains("<!DOCTYPE") || text.contains("<!ENTITY") {
        return Err(DOCTYPE);
    }
    let mut rest = text.trim_start();
    // Skip the XML declaration, processing instructions and comments before the root.
    loop {
        if let Some(after) = rest.strip_prefix("<?") {
            rest = after.split_once("?>").ok_or(NOT_INVOICE)?.1.trim_start();
        } else if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.split_once("-->").ok_or(NOT_INVOICE)?.1.trim_start();
        } else {
            break;
        }
    }
    let root = rest
        .strip_prefix('<')
        .and_then(|tag| tag.split([' ', '\t', '\r', '\n', '>', '/']).next())
        .ok_or(NOT_INVOICE)?;
    let local = root.rsplit_once(':').map_or(root, |(_, local)| local);
    let namespace = match local {
        "CrossIndustryInvoice" => "urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100",
        "Invoice" => "urn:oasis:names:specification:ubl:schema:xsd:Invoice-2",
        "CreditNote" => "urn:oasis:names:specification:ubl:schema:xsd:CreditNote-2",
        _ => return Err(NOT_INVOICE),
    };
    if text.contains(namespace) {
        Ok(Kind::EInvoice)
    } else {
        Err(NOT_INVOICE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_parser::MessageParser;

    fn pdf(extra: &str) -> Vec<u8> {
        let body = format!("%PDF-1.4\n1 0 obj\n<< /Type /Catalog {extra}>>\nendobj\n");
        let mut bytes = body.clone().into_bytes();
        bytes.extend_from_slice(
            format!(
                "xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 1 >>\nstartxref\n{}\n%%EOF\n",
                body.len()
            )
            .as_bytes(),
        );
        bytes
    }

    const CII: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- synthetic -->\n\
        <rsm:CrossIndustryInvoice xmlns:rsm=\"urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100\">\
        </rsm:CrossIndustryInvoice>";

    #[test]
    fn accepts_only_the_allowlist_by_content() {
        let none = "application/octet-stream";
        assert_eq!(classify(Some("offer.bin"), none, &pdf("")), Ok(Kind::Pdf));
        assert_eq!(
            classify(Some("x.xml"), "text/xml", CII.as_bytes()),
            Ok(Kind::EInvoice)
        );
        let ubl = "<Invoice xmlns=\"urn:oasis:names:specification:ubl:schema:xsd:Invoice-2\"/>";
        assert_eq!(
            classify(Some("x.xml"), none, ubl.as_bytes()),
            Ok(Kind::EInvoice)
        );
        assert_eq!(
            classify(Some("list.CSV"), none, b"a;b\n1;2\n"),
            Ok(Kind::Csv)
        );
        assert_eq!(
            classify(Some("note.txt"), none, "Grüße".as_bytes()),
            Ok(Kind::Text)
        );
        assert_eq!(classify(None, "text/plain", b"hello"), Ok(Kind::Text));
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xDA, 0, 0xFF, 0xD9];
        assert_eq!(
            classify(Some("photo.pdf"), "application/pdf", &jpeg),
            Ok(Kind::Jpeg)
        );
    }

    #[test]
    fn skips_everything_else_with_a_reason() {
        let pdf_type = "application/pdf";
        for (name, bytes, reason) in [
            ("invoice.pdf", b"MZ\x90\x00\x03".to_vec(), PROGRAM),
            (
                "invoice.zip",
                b"PK\x03\x04\x14\0\0\0invoice.pdf".to_vec(),
                ARCHIVE,
            ),
            (
                "o.docm",
                b"PK\x03\x04[Content_Types].xml word/vbaProject.bin".to_vec(),
                MACRO,
            ),
            (
                "o.docx",
                b"PK\x03\x04[Content_Types].xml word/document.xml".to_vec(),
                OFFICE,
            ),
            ("a.rar", b"Rar!\x1a\x07\x01\0".to_vec(), ARCHIVE),
            ("a.7z", b"7z\xBC\xAF\x27\x1C\0\x04".to_vec(), ARCHIVE),
            (
                "old.xls",
                b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1\0\0".to_vec(),
                OLD_OFFICE,
            ),
            ("s.pdf", pdf("/Encrypt 5 0 R "), ENCRYPTED),
            (
                "s.pdf",
                pdf("/OpenAction << /S /JavaScript /JS (app.alert(1)) >> "),
                ACTIVE_PDF,
            ),
            (
                "s.pdf",
                pdf("/OpenAction << /S /Launch /F (calc) >> "),
                ACTIVE_PDF,
            ),
            ("s.pdf", b"%PDF-1.4 not a document".to_vec(), DAMAGED),
            ("run.js", b"alert(1)".to_vec(), TEXT_NAME),
            ("run.txt", b"#!/bin/sh\nrm -rf /\n".to_vec(), PROGRAM),
            (
                "page.html",
                b"<!DOCTYPE html><html><script>x</script>".to_vec(),
                MARKUP,
            ),
            (
                "x.xml",
                b"<?xml version=\"1.0\"?><order/>".to_vec(),
                NOT_INVOICE,
            ),
            (
                "x.xml",
                b"<!DOCTYPE a [<!ENTITY e SYSTEM \"file:///etc/passwd\">]><Invoice/>".to_vec(),
                DOCTYPE,
            ),
            (
                "x.xml",
                b"<Invoice xmlns=\"urn:other\"/>".to_vec(),
                NOT_INVOICE,
            ),
            ("b.bin", vec![0, 1, 2, 3], UNKNOWN),
            ("smime.p7m", vec![0x30, 0x80, 0x06, 0], UNKNOWN),
            ("t.txt", vec![0xE4, b'a'], TEXT_ENCODING),
            ("e.txt", Vec::new(), EMPTY),
        ] {
            assert_eq!(
                classify(Some(name), pdf_type, &bytes),
                Err(reason),
                "{name}"
            );
        }
        assert_eq!(
            classify(
                Some("smime.p7m"),
                "application/pkcs7-mime",
                &[0x30, 0x80, 0x06, 0]
            ),
            Err(ENCRYPTED)
        );
        assert!(!has_pdf_name(b"/JSON ", b"/JS"));
    }

    #[test]
    fn walks_attachments_and_forwarded_mails() {
        let pdf = String::from_utf8(pdf("")).expect("ascii");
        let mail = format!(
            "From: Supplier <a@supplier.example>\r\nTo: buyer@example.test\r\nSubject: Offer\r\n\
             MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b1\r\n\r\n\
             --b1\r\nContent-Type: text/html\r\n\r\n<p>Hi<script>evil()</script></p>\r\n\
             --b1\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=offer.pdf\r\n\r\n{pdf}\r\n\
             --b1\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=setup.pdf\r\n\
             Content-Transfer-Encoding: base64\r\n\r\nTVqQAAMAAAAEAAAA\r\n\
             --b1\r\nContent-Type: text/plain; charset=iso-8859-1\r\nContent-Disposition: attachment; filename=list.csv\r\n\r\n\
             LATIN1;1\r\n\
             --b1\r\nContent-Type: message/rfc822\r\n\r\n\
             From: b@example.test\r\nSubject: Fwd\r\nContent-Type: multipart/mixed; boundary=b2\r\n\r\n\
             --b2\r\nContent-Type: text/plain\r\n\r\ninner\r\n\
             --b2\r\nContent-Type: application/zip\r\nContent-Disposition: attachment; filename=more.zip\r\n\r\nPK\x05\x06\r\n\
             --b2--\r\n\
             --b1--\r\n"
        );
        // The CSV is in ISO-8859-1: "Grüße".
        let at = mail.find("LATIN1").expect("marker");
        let mut mail = mail.into_bytes();
        mail.splice(at..at + 6, *b"Gr\xfc\xdfe");
        let message = MessageParser::new().parse(&mail).expect("parses");
        assert_eq!(message.body_text(0).as_deref().map(str::trim), Some("Hi"));
        let found = items(&message);
        let verdicts: Vec<_> = found
            .iter()
            .map(|item| {
                (
                    item.file_name.as_str(),
                    item.verdict.as_ref().map(|(kind, _)| *kind).map_err(|r| *r),
                )
            })
            .collect();
        assert_eq!(
            verdicts,
            [
                ("offer.pdf", Ok(Kind::Pdf)),
                ("setup.pdf", Err(PROGRAM)),
                ("list.csv", Ok(Kind::Csv)),
                ("more.zip", Err(ARCHIVE)),
            ]
        );
        let csv = found[2].verdict.as_ref().expect("accepted");
        assert_eq!(
            std::str::from_utf8(&csv.1).expect("utf-8").trim(),
            "Grüße;1"
        );
    }
}

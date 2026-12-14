//! Use lopdf for file, stream and operator parsing. Keep evidence to a
//! simple text layout whose logical line breaks do not need to be inferred.
use super::{Extraction, MAX_LINES, MAX_PAGES, MAX_TEXT_BYTES};
use lopdf::{
    DecompressError, Dictionary, Document, Error, LoadOptions, Object,
    content::{Content, Operation},
};
use std::collections::BTreeSet;

const MAX_STREAM_BYTES: usize = 128 * 1024;
const MAX_OBJECTS: usize = 1024;

type Parsed<T> = Result<T, Extraction>;

pub(super) fn extract(bytes: &[u8]) -> Extraction {
    extract_text(bytes).unwrap_or_else(|outcome| outcome)
}

fn extract_text(bytes: &[u8]) -> Parsed<Extraction> {
    let pdf = Document::load_mem_with_options(
        bytes,
        LoadOptions {
            strict: true,
            max_decompressed_size: Some(MAX_STREAM_BYTES),
            ..LoadOptions::default()
        },
    )
    .map_err(parse_error)?;
    // lopdf can open an empty-password PDF and remove /Encrypt from the
    // trailer. Evidence from any encrypted file remains unsupported.
    if pdf.trailer.has(b"Encrypt") || pdf.was_encrypted() {
        return Err(Extraction::EncryptedPdf);
    }
    if pdf.objects.len() > MAX_OBJECTS {
        return Err(Extraction::PdfLimitExceeded);
    }
    let catalog = pdf.catalog().map_err(parse_error)?;
    if catalog.has(b"AcroForm") || catalog.has(b"OCProperties") {
        return Err(Extraction::UnsupportedPdf);
    }
    let pages_id = catalog
        .get(b"Pages")
        .and_then(Object::as_reference)
        .map_err(parse_error)?;
    let tree = pdf
        .get_object(pages_id)
        .and_then(Object::as_dict)
        .map_err(parse_error)?;
    let kids = tree
        .get(b"Kids")
        .and_then(Object::as_array)
        .map_err(parse_error)?;
    let count = tree
        .get(b"Count")
        .and_then(Object::as_i64)
        .map_err(parse_error)?;
    if count > MAX_PAGES as i64 || kids.len() > MAX_PAGES {
        return Err(Extraction::PdfLimitExceeded);
    }
    if !tree.has_type(b"Pages") || kids.is_empty() {
        return Err(Extraction::MalformedPdf);
    }
    let mut seen = BTreeSet::new();
    let mut only_text = None;
    let mut has_image = false;
    for (index, kid) in kids.iter().enumerate() {
        let id = kid.as_reference().map_err(parse_error)?;
        let page = pdf
            .get_object(id)
            .and_then(Object::as_dict)
            .map_err(parse_error)?;
        if !seen.insert(id)
            || page.get(b"Parent").and_then(Object::as_reference).ok() != Some(pages_id)
        {
            return Err(Extraction::MalformedPdf);
        }
        if page.has_type(b"Pages") {
            return Err(Extraction::UnsupportedPdf);
        }
        if !page.has_type(b"Page") {
            return Err(Extraction::MalformedPdf);
        }
        match read_page(&pdf, tree, page)? {
            Page::Text(text) if only_text.is_none() => only_text = Some((index + 1, text)),
            Page::Text(_) => return Err(Extraction::AmbiguousText),
            Page::Image => has_image = true,
            Page::Blank => {}
        }
    }
    if count != kids.len() as i64 {
        return Err(Extraction::MalformedPdf);
    }
    Ok(match (only_text, has_image) {
        (Some(_), true) => Extraction::AmbiguousText,
        (Some((page, text)), false) => Extraction::TextAvailable { page, text },
        (None, _) => Extraction::ScanOrNoText,
    })
}

enum Page {
    Text(String),
    Image,
    Blank,
}

fn read_page(pdf: &Document, tree: &Dictionary, page: &Dictionary) -> Parsed<Page> {
    if page.has(b"Annots") || page.has(b"Group") {
        return Err(Extraction::UnsupportedPdf);
    }
    if !page.has(b"Contents") {
        return Ok(Page::Blank);
    }
    let contents = page.get_deref(b"Contents", pdf).map_err(parse_error)?;
    if matches!(contents, Object::Array(_)) {
        return Err(Extraction::UnsupportedPdf);
    }
    let stream = contents.as_stream().map_err(parse_error)?;
    if stream.dict.has(b"F") {
        return Err(Extraction::UnsupportedPdf);
    }
    if let Ok(filter) = stream.dict.get(b"Filter")
        && !matches!(filter.as_name(), Ok(b"FlateDecode"))
    {
        return Err(Extraction::UnsupportedPdf);
    }
    let bytes = stream
        .decompressed_content_with_limit(MAX_STREAM_BYTES)
        .map_err(parse_error)?;
    let content = Content::decode_strict(&bytes).map_err(parse_error)?;
    let operations = content.operations.as_slice();
    if operations.is_empty() {
        return Ok(Page::Blank);
    }
    let resources = if page.has(b"Resources") { page } else { tree }
        .get_deref(b"Resources", pdf)
        .and_then(Object::as_dict)
        .map_err(parse_error)?;
    if operations.iter().any(|op| op.operator == "Do") {
        return read_image_page(pdf, resources, operations);
    }
    read_text_page(pdf, resources, operations).map(Page::Text)
}

fn read_image_page(pdf: &Document, resources: &Dictionary, ops: &[Operation]) -> Parsed<Page> {
    let xobjects = resources
        .get_deref(b"XObject", pdf)
        .and_then(Object::as_dict)
        .map_err(parse_error)?;
    for op in ops {
        match (op.operator.as_str(), op.operands.as_slice()) {
            ("q" | "Q", []) | ("cm", [_, _, _, _, _, _]) => {}
            ("Do", [Object::Name(name)]) => {
                let image = xobjects
                    .get_deref(name, pdf)
                    .and_then(Object::as_stream)
                    .map_err(parse_error)?;
                if !matches!(
                    image.dict.get(b"Subtype").and_then(Object::as_name),
                    Ok(b"Image")
                ) {
                    return Err(Extraction::UnsupportedPdf);
                }
            }
            ("Tj" | "TJ" | "'" | "\"", _) => return Err(Extraction::AmbiguousText),
            ("BT" | "ET" | "Tf" | "Td" | "TL" | "T*", _) => {}
            _ => return Err(Extraction::UnsupportedPdf),
        }
    }
    Ok(Page::Image)
}

fn read_text_page(pdf: &Document, resources: &Dictionary, ops: &[Operation]) -> Parsed<String> {
    let [begin, font, position, leading, lines @ .., end] = ops else {
        return Err(Extraction::UnsupportedPdf);
    };
    let ("BT", []) = (begin.operator.as_str(), begin.operands.as_slice()) else {
        return Err(Extraction::UnsupportedPdf);
    };
    let ("Tf", [Object::Name(font_name), font_size]) =
        (font.operator.as_str(), font.operands.as_slice())
    else {
        return Err(Extraction::UnsupportedPdf);
    };
    let ("Td", [x, y]) = (position.operator.as_str(), position.operands.as_slice()) else {
        return Err(Extraction::UnsupportedPdf);
    };
    let ("TL", [line_step]) = (leading.operator.as_str(), leading.operands.as_slice()) else {
        return Err(Extraction::UnsupportedPdf);
    };
    if !operator(end, "ET", 0) {
        return Err(Extraction::UnsupportedPdf);
    }
    let positive = |value: &Object| value.as_float().is_ok_and(|n| n.is_finite() && n > 0.0);
    if ![font_size, x, y, line_step].into_iter().all(positive) {
        return Err(Extraction::AmbiguousText);
    }
    check_font(pdf, resources, font_name)?;
    let mut text = String::new();
    for (index, op) in lines.iter().enumerate() {
        match (index % 2, op.operator.as_str(), op.operands.as_slice()) {
            (1, "T*", []) => text.push('\n'),
            (0, "Tj", [Object::String(line, _)]) => {
                if line.is_empty() || !line.iter().all(|byte| matches!(byte, b' '..=b'~')) {
                    return Err(Extraction::UnsupportedPdf);
                }
                if text.len() + line.len() > MAX_TEXT_BYTES || index / 2 >= MAX_LINES {
                    return Err(Extraction::PdfLimitExceeded);
                }
                text.push_str(std::str::from_utf8(line).map_err(|_| Extraction::UnsupportedPdf)?);
            }
            _ => return Err(Extraction::AmbiguousText),
        }
    }
    if text.trim().is_empty() || text.ends_with('\n') {
        return Err(Extraction::AmbiguousText);
    }
    Ok(text)
}

fn operator(op: &Operation, name: &str, operands: usize) -> bool {
    op.operator == name && op.operands.len() == operands
}

fn check_font(pdf: &Document, resources: &Dictionary, name: &[u8]) -> Parsed<()> {
    let font = resources
        .get_deref(b"Font", pdf)
        .and_then(Object::as_dict)
        .and_then(|fonts| fonts.get_deref(name, pdf))
        .and_then(Object::as_dict)
        .map_err(parse_error)?;
    if matches!(font.get(b"Subtype").and_then(Object::as_name), Ok(b"Type1"))
        && matches!(
            font.get(b"BaseFont").and_then(Object::as_name),
            Ok(b"Helvetica" | b"Times-Roman" | b"Courier")
        )
        && font.iter().all(|(key, _)| {
            matches!(
                key.as_slice(),
                b"Type" | b"Subtype" | b"BaseFont" | b"Name" | b"Encoding"
            )
        })
        && (!font.has(b"Encoding")
            || matches!(
                font.get(b"Encoding").and_then(Object::as_name),
                Ok(b"StandardEncoding" | b"WinAnsiEncoding")
            ))
    {
        Ok(())
    } else {
        Err(Extraction::UnsupportedPdf)
    }
}

fn parse_error(error: Error) -> Extraction {
    match error {
        Error::InvalidPassword | Error::Decryption(_) | Error::UnsupportedSecurityHandler(_) => {
            Extraction::EncryptedPdf
        }
        Error::Decompress(DecompressError::MemoryLimitExceeded { .. })
        | Error::RecursionLimit
        | Error::ReferenceLimit => Extraction::PdfLimitExceeded,
        Error::Unimplemented(_) => Extraction::UnsupportedPdf,
        _ => Extraction::MalformedPdf,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{EncryptionState, EncryptionVersion, Permissions, dictionary};

    #[test]
    fn refuses_encrypted_pdfs_even_with_an_empty_user_password() {
        for password in ["", "synthetic-pdf-password"] {
            let mut pdf = Document::with_version("1.4");
            let pages = pdf.new_object_id();
            let page = pdf.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            pdf.objects.insert(
                pages,
                dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
            );
            let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
            pdf.trailer.set("Root", catalog);
            pdf.trailer.set(
                "ID",
                vec![
                    Object::string_literal("fixture-file-id1"),
                    Object::string_literal("fixture-file-id2"),
                ],
            );
            let encryption = EncryptionState::try_from(EncryptionVersion::V1 {
                document: &pdf,
                owner_password: "synthetic-owner-password",
                user_password: password,
                permissions: Permissions::PRINTABLE,
            })
            .expect("fixture encryption");
            pdf.encrypt(&encryption).expect("encrypt fixture");
            let mut bytes = Vec::new();
            pdf.save_to(&mut bytes).expect("serialize fixture");
            assert_eq!(extract(&bytes), Extraction::EncryptedPdf);
        }
    }
}

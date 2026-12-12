//! Content validation for Article images.
//!
//! The declared media type is never trusted. The bytes must be a structurally
//! complete PNG, JPEG or WebP whose dimensions are within bounds. GIF and SVG
//! are rejected: SVG can carry active content and GIF animation adds no value.

pub(crate) const MAX_SIDE: u32 = 16_384;
const MAX_PIXELS: u64 = 50_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Png,
    Jpeg,
    Webp,
}

impl Format {
    pub(crate) fn media_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }

    pub(crate) fn from_media_type(value: &str) -> Option<Self> {
        match value {
            "image/png" => Some(Self::Png),
            "image/jpeg" => Some(Self::Jpeg),
            "image/webp" => Some(Self::Webp),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Image {
    pub(crate) format: Format,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Invalid {
    Unsupported,
    Corrupt,
    Dimensions,
}

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn le24(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | u32::from(bytes[1]) << 8 | u32::from(bytes[2]) << 16
}

pub(crate) fn inspect(bytes: &[u8]) -> Result<Image, Invalid> {
    let (format, width, height) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (width, height) = png(bytes)?;
        (Format::Png, width, height)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        let (width, height) = jpeg(bytes)?;
        (Format::Jpeg, width, height)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let (width, height) = webp(bytes)?;
        (Format::Webp, width, height)
    } else {
        return Err(Invalid::Unsupported);
    };
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(Invalid::Dimensions);
    }
    Ok(Image {
        format,
        width,
        height,
    })
}

fn png(bytes: &[u8]) -> Result<(u32, u32), Invalid> {
    // Signature, IHDR chunk (length 13), then chunks until a closing IEND.
    if bytes.len() < 8 + 25 + 12 || &bytes[12..16] != b"IHDR" || be32(&bytes[8..12]) != 13 {
        return Err(Invalid::Corrupt);
    }
    let (width, height) = (be32(&bytes[16..20]), be32(&bytes[20..24]));
    let mut offset = 8;
    loop {
        let header = bytes.get(offset..offset + 8).ok_or(Invalid::Corrupt)?;
        let length = usize::try_from(be32(header)).map_err(|_| Invalid::Corrupt)?;
        let kind = &header[4..8];
        let end = offset
            .checked_add(12)
            .and_then(|value| value.checked_add(length))
            .filter(|end| *end <= bytes.len())
            .ok_or(Invalid::Corrupt)?;
        if kind == b"IEND" {
            return if length == 0 && end == bytes.len() {
                Ok((width, height))
            } else {
                Err(Invalid::Corrupt)
            };
        }
        offset = end;
    }
}

fn jpeg(bytes: &[u8]) -> Result<(u32, u32), Invalid> {
    let mut offset = 2;
    let mut size = None;
    loop {
        // Skip fill bytes, then read a marker.
        while bytes.get(offset) == Some(&0xFF) && bytes.get(offset + 1) == Some(&0xFF) {
            offset += 1;
        }
        if bytes.get(offset) != Some(&0xFF) {
            return Err(Invalid::Corrupt);
        }
        let marker = *bytes.get(offset + 1).ok_or(Invalid::Corrupt)?;
        offset += 2;
        match marker {
            0xD9 => {
                return size.ok_or(Invalid::Corrupt);
            }
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let length = bytes
            .get(offset..offset + 2)
            .map(|value| usize::from(value[0]) << 8 | usize::from(value[1]))
            .filter(|length| *length >= 2)
            .ok_or(Invalid::Corrupt)?;
        let segment = bytes
            .get(offset + 2..offset + length)
            .ok_or(Invalid::Corrupt)?;
        offset += length;
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            if segment.len() < 6 {
                return Err(Invalid::Corrupt);
            }
            let height = u32::from(segment[1]) << 8 | u32::from(segment[2]);
            let width = u32::from(segment[3]) << 8 | u32::from(segment[4]);
            size = Some((width, height));
        } else if marker == 0xDA {
            // Entropy-coded data follows. Find the next real marker.
            if size.is_none() {
                return Err(Invalid::Corrupt);
            }
            loop {
                let position = bytes[offset..]
                    .iter()
                    .position(|byte| *byte == 0xFF)
                    .ok_or(Invalid::Corrupt)?;
                offset += position;
                match bytes.get(offset + 1) {
                    Some(0x00 | 0xD0..=0xD7) => offset += 2,
                    Some(0xFF) => offset += 1,
                    Some(_) => break,
                    None => return Err(Invalid::Corrupt),
                }
            }
        }
    }
}

fn webp(bytes: &[u8]) -> Result<(u32, u32), Invalid> {
    let declared = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if declared + 8 != bytes.len() || bytes.len() < 30 {
        return Err(Invalid::Corrupt);
    }
    let chunk = &bytes[12..16];
    let body = &bytes[20..];
    match chunk {
        b"VP8 " => {
            if body.len() < 10 || body[3..6] != [0x9D, 0x01, 0x2A] {
                return Err(Invalid::Corrupt);
            }
            let width = u32::from(u16::from_le_bytes([body[6], body[7]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([body[8], body[9]]) & 0x3FFF);
            Ok((width, height))
        }
        b"VP8L" => {
            if body.len() < 5 || body[0] != 0x2F {
                return Err(Invalid::Corrupt);
            }
            let bits = u32::from_le_bytes([body[1], body[2], body[3], body[4]]);
            Ok(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => {
            if body.len() < 10 {
                return Err(Invalid::Corrupt);
            }
            Ok((le24(&body[4..7]) + 1, le24(&body[7..10]) + 1))
        }
        _ => Err(Invalid::Corrupt),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn tiny_png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13_u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 2, 0, 0, 0]);
        bytes.extend_from_slice(&[0; 4]);
        bytes.extend_from_slice(&0_u32.to_be_bytes());
        bytes.extend_from_slice(b"IEND");
        bytes.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
        bytes
    }

    fn tiny_jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8];
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[1, 1, 0x11, 0]);
        bytes.extend_from_slice(&[
            0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0x3F, 0, 0x12, 0x34, 0xFF, 0x00,
        ]);
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        bytes
    }

    fn tiny_webp(width: u32, height: u32) -> Vec<u8> {
        let mut body = b"WEBPVP8X".to_vec();
        body.extend_from_slice(&10_u32.to_le_bytes());
        body.extend_from_slice(&[0, 0, 0, 0]);
        body.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        body.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&(u32::try_from(body.len()).unwrap()).to_le_bytes());
        bytes.extend_from_slice(&body);
        bytes
    }

    #[test]
    fn accepts_complete_images_and_reports_dimensions() {
        let png = inspect(&tiny_png(640, 480)).unwrap();
        assert_eq!((png.format, png.width, png.height), (Format::Png, 640, 480));
        let jpeg = inspect(&tiny_jpeg(300, 200)).unwrap();
        assert_eq!(
            (jpeg.format, jpeg.width, jpeg.height),
            (Format::Jpeg, 300, 200)
        );
        let webp = inspect(&tiny_webp(1024, 768)).unwrap();
        assert_eq!(
            (webp.format, webp.width, webp.height),
            (Format::Webp, 1024, 768)
        );
    }

    #[test]
    fn rejects_other_formats_and_active_content() {
        assert_eq!(
            inspect(b"GIF89a\x01\x00\x01\x00"),
            Err(Invalid::Unsupported)
        );
        assert_eq!(
            inspect(b"<svg xmlns='http://www.w3.org/2000/svg'><script/></svg>"),
            Err(Invalid::Unsupported)
        );
        assert_eq!(inspect(b""), Err(Invalid::Unsupported));
        assert_eq!(inspect(b"MZ\x90\x00"), Err(Invalid::Unsupported));
    }

    #[test]
    fn rejects_truncated_and_padded_images() {
        let png = tiny_png(10, 10);
        assert_eq!(inspect(&png[..png.len() - 5]), Err(Invalid::Corrupt));
        let mut trailing = png.clone();
        trailing.extend_from_slice(b"<script>");
        assert_eq!(inspect(&trailing), Err(Invalid::Corrupt));
        let jpeg = tiny_jpeg(10, 10);
        assert_eq!(inspect(&jpeg[..jpeg.len() - 2]), Err(Invalid::Corrupt));
        let mut webp = tiny_webp(10, 10);
        webp.push(0);
        assert_eq!(inspect(&webp), Err(Invalid::Corrupt));
        assert_eq!(inspect(&[0xFF, 0xD8]), Err(Invalid::Corrupt));
    }

    #[test]
    fn rejects_empty_and_oversized_dimensions() {
        assert_eq!(inspect(&tiny_png(0, 10)), Err(Invalid::Dimensions));
        assert_eq!(inspect(&tiny_png(20_000, 10)), Err(Invalid::Dimensions));
        assert_eq!(inspect(&tiny_png(16_000, 16_000)), Err(Invalid::Dimensions));
    }
}

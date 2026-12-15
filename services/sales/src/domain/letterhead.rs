//! The sender's letterhead: a revision of the Master Data company profile as Sales keeps it, so
//! every document issued with that revision prints the same header and footer.
use super::Address;
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Bank {
    pub(crate) bank_name: String,
    pub(crate) iban: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bic: Option<String>,
}

/// The printed parts of a company profile revision. Reads the Master Data profile as published;
/// other fields (ID, logo metadata, audit) are ignored.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Letterhead {
    pub(crate) revision: u32,
    pub(crate) legal_name: String,
    pub(crate) address: Address,
    #[serde(default)]
    pub(crate) contact_lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) vat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) register_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bank: Option<Bank>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) footer_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) accent_color: Option<String>,
    /// The normalized RGBA PNG Master Data keeps for this revision.
    #[serde(skip)]
    pub(crate) logo: Option<Vec<u8>>,
}

/// A decoded logo, ready for a PDF image: 8-bit RGB samples and, when not fully opaque, an
/// 8-bit alpha mask, both zlib-compressed.
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgb: Vec<u8>,
    pub(crate) alpha: Option<Vec<u8>>,
}

impl Letterhead {
    /// `#1F4E79` → `(0.12, 0.31, 0.47)`.
    pub(crate) fn accent(&self) -> Option<(f32, f32, f32)> {
        let hex = self.accent_color.as_deref()?.strip_prefix('#')?;
        let channel = |index: usize| {
            hex.get(index..index + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .map(|value| f32::from(value) / 255.0)
        };
        Some((channel(0)?, channel(2)?, channel(4)?))
    }

    /// `Name · Street · 12345 City`, the return address above the address window.
    pub(crate) fn sender_line(&self) -> String {
        format!(
            "{} · {} · {} {}",
            self.legal_name, self.address.street, self.address.postal_code, self.address.city
        )
    }

    /// The logo as PDF image data; `None` when there is none or it cannot be read.
    pub(crate) fn picture(&self) -> Option<Picture> {
        let bytes = self.logo.as_deref()?;
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().ok()?;
        let mut buffer = vec![0; reader.output_buffer_size()?];
        let frame = reader.next_frame(&mut buffer).ok()?;
        let pixels = buffer.get(..frame.buffer_size())?;
        let (rgb, alpha): (Vec<u8>, Vec<u8>) = match frame.color_type {
            png::ColorType::Rgba => {
                let (quads, _) = pixels.as_chunks::<4>();
                (
                    quads.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect(),
                    quads.iter().map(|&[_, _, _, a]| a).collect(),
                )
            }
            png::ColorType::Rgb => (pixels.to_vec(), Vec::new()),
            _ => return None,
        };
        let compress = |data: &[u8]| miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
        Some(Picture {
            width: frame.width,
            height: frame.height,
            rgb: compress(&rgb),
            alpha: (!alpha.iter().all(|&a| a == 255)).then(|| compress(&alpha)),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// The synthetic letterhead the document tests print, read from a Master Data profile.
    pub(crate) fn letterhead() -> Letterhead {
        serde_json::from_value(json!({
            "id": "6a3c1f0e-0000-4000-8000-000000000001", "revision": 3,
            "legal_name": "Beispiel Maschinenbau GmbH",
            "address": {"street": "Musterstraße 12", "postal_code": "70565",
                        "city": "Stuttgart", "country": "DE"},
            "contact_lines": ["Phone +49 711 000000-0", "info@machine-builder.example.com",
                              "www.machine-builder.example.com"],
            "vat_id": "DE000000001", "register_entry": "Amtsgericht Stuttgart HRB 000001",
            "bank": {"bank_name": "Beispielbank Stuttgart", "iban": "DE22600501010001234567",
                     "bic": "SOLADEST600"},
            "footer_text": "Managing directors: Erika Beispiel, Max Muster",
            "accent_color": "#1F4E79",
            "logo": null, "updated_at": "2026-12-14T09:00:00Z",
            "updated_by": "6a3c1f0e-0000-4000-8000-000000000002",
        }))
        .unwrap()
    }

    /// A 4 x 2 RGBA PNG with a transparent pixel.
    pub(crate) fn logo() -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 4, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let mut pixels = [31_u8, 78, 121, 255].repeat(8);
        pixels[3] = 0;
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        bytes
    }

    #[test]
    fn reads_the_profile_accent_and_logo() {
        let mut head = letterhead();
        assert_eq!(head.revision, 3);
        assert_eq!(
            head.sender_line(),
            "Beispiel Maschinenbau GmbH · Musterstraße 12 · 70565 Stuttgart"
        );
        let (r, g, b) = head.accent().unwrap();
        assert!((r - 31.0 / 255.0).abs() < 1e-6 && (g - 78.0 / 255.0).abs() < 1e-6);
        assert!(b > 0.47 && b < 0.48);
        assert!(head.picture().is_none());
        head.logo = Some(logo());
        let picture = head.picture().unwrap();
        assert_eq!((picture.width, picture.height), (4, 2));
        let alpha = miniz_oxide::inflate::decompress_to_vec_zlib(&picture.alpha.unwrap()).unwrap();
        assert_eq!(alpha, [0, 255, 255, 255, 255, 255, 255, 255]);
        head.logo = Some(b"not a png".to_vec());
        assert!(head.picture().is_none());
    }
}

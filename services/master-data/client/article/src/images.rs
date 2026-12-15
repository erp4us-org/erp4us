use serde::{Deserialize, Serialize};
use std::{fmt, num::NonZeroUsize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[non_exhaustive]
pub enum ImageContentType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/webp")]
    Webp,
}

impl ImageContentType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct ImageThumbnail {
    /// Owner-supplied reference, never followed by the client.
    pub url: String,
    pub content_type: ImageContentType,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ArticleImage {
    pub id: Uuid,
    pub position: u32,
    pub is_primary: bool,
    pub alt_text: String,
    pub description: Option<String>,
    pub content_type: ImageContentType,
    pub size_bytes: u64,
    pub sha256: String,
    pub width: u32,
    pub height: u32,
    pub uploaded_by: Uuid,
    pub uploaded_at: String,
    /// Owner-supplied reference, never followed by the client.
    pub content_url: String,
    pub thumbnail: Option<ImageThumbnail>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ImageStorage {
    pub configured: bool,
    pub max_image_bytes: usize,
    pub max_images_per_article: usize,
    pub accepted_content_types: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ArticleImages {
    pub article_id: Uuid,
    /// Image list revision, independent of the Article master revision.
    pub images_revision: u32,
    pub primary_image_id: Option<Uuid>,
    pub created_image_id: Option<Uuid>,
    pub items: Vec<ArticleImage>,
    pub storage: ImageStorage,
}

#[derive(Clone, Debug, Serialize)]
pub struct ImageDescription {
    pub alt_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageVariant {
    Original,
    Thumbnail,
}

impl ImageVariant {
    pub(crate) const fn suffix(self) -> &'static str {
        match self {
            Self::Original => "content",
            Self::Thumbnail => "thumbnail",
        }
    }

    /// Allowed response media types for HTTP 200. The adapter checks the
    /// response header before returning bytes.
    pub const fn accepted_content_types(self) -> &'static [&'static str] {
        match self {
            Self::Original => &["image/png", "image/jpeg", "image/webp"],
            Self::Thumbnail => &["image/png", "image/jpeg"],
        }
    }
}

/// Extra instructions for an opted-in adapter. Apply normal scoped identity,
/// trusted owner routing, deadlines, redaction and no redirects to these calls.
#[non_exhaustive]
pub enum ImageHttp {
    /// Send the exact bytes with the declared Content-Type and encoded query.
    Upload {
        content_type: ImageContentType,
        bytes: Vec<u8>,
    },
    /// For HTTP 200 require an allowed Content-Type and enforce the byte
    /// limit while reading. Non-200 replies need only the status.
    Download {
        variant: ImageVariant,
        max_bytes: NonZeroUsize,
    },
    /// Send DELETE with the encoded query and no body.
    Delete,
}

impl fmt::Debug for ImageHttp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Upload { .. } => "ImageHttp::Upload",
            Self::Download { .. } => "ImageHttp::Download",
            Self::Delete => "ImageHttp::Delete",
        })
    }
}

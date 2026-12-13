//! Master Data's configuration and integrity checks for private Article images.
use erp4us_s3::{PutMode, Settings, Storage};
use sha2::{Digest, Sha256};
use std::{io, path::Path, time::Duration};

pub(crate) const DEFAULT_MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MIN_MAX_IMAGE_BYTES: usize = 1024;
const MAX_MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StorageError {
    NotFound,
    Unavailable,
}

pub(crate) struct ObjectStorage {
    transport: Storage,
    max_object_bytes: usize,
}

impl ObjectStorage {
    /// An unset endpoint disables image storage. Partial configuration fails startup.
    pub(crate) fn from_env() -> io::Result<Option<Self>> {
        let Some(endpoint) = std::env::var_os("MASTER_DATA_IMAGE_STORAGE_ENDPOINT") else {
            return Ok(None);
        };
        let required = |name: &str| {
            std::env::var(name).map_err(|_| io::Error::other(format!("{name} is required")))
        };
        let endpoint = endpoint
            .into_string()
            .map_err(|_| io::Error::other("Invalid image storage endpoint"))?;
        let bucket = required("MASTER_DATA_IMAGE_STORAGE_BUCKET")?;
        let access_key_id = required("MASTER_DATA_IMAGE_STORAGE_ACCESS_KEY_ID")?;
        let secret_path = required("MASTER_DATA_IMAGE_STORAGE_SECRET_ACCESS_KEY_FILE")?;
        let region = std::env::var("MASTER_DATA_IMAGE_STORAGE_REGION")
            .unwrap_or_else(|_| "us-east-1".into());
        let max_object_bytes = match std::env::var("MASTER_DATA_IMAGE_MAX_BYTES") {
            Ok(value) => value
                .parse()
                .map_err(|_| io::Error::other("Invalid MASTER_DATA_IMAGE_MAX_BYTES"))?,
            Err(_) => DEFAULT_MAX_IMAGE_BYTES,
        };
        if !(MIN_MAX_IMAGE_BYTES..=MAX_MAX_IMAGE_BYTES).contains(&max_object_bytes) {
            return Err(io::Error::other(
                "MASTER_DATA_IMAGE_MAX_BYTES must be between 1 KiB and 25 MiB",
            ));
        }
        let transport = Storage::from_secret_file(&Settings {
            endpoint: &endpoint,
            bucket: &bucket,
            region: &region,
            access_key_id: &access_key_id,
            secret_access_key_file: Path::new(&secret_path),
            max_object_bytes,
            connect_timeout: Duration::from_secs(3),
            operation_timeout: Duration::from_secs(10),
        })
        .map_err(io::Error::other)?;
        Ok(Some(Self {
            transport,
            max_object_bytes,
        }))
    }

    pub(crate) fn max_object_bytes(&self) -> usize {
        self.max_object_bytes
    }

    /// Write once to a key freshly reserved by the owner. Garage does not
    /// enforce IfAbsent, so the owner must never reuse a key for another PUT.
    /// Return the digest only if the write succeeded or its bytes were verified.
    pub(crate) async fn put_new(
        &self,
        key: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Result<String, StorageError> {
        let length = body.len();
        let digest = sha256_hex(&body);
        match self
            .transport
            .put(key, content_type, body, PutMode::IfAbsent)
            .await
        {
            Ok(()) => Ok(digest),
            Err(error) => {
                tracing::warn!(%error, "Article image PUT failed");
                if matches!(
                    error,
                    erp4us_s3::StorageError::Timeout | erp4us_s3::StorageError::Unavailable
                ) && self
                    .get(key)
                    .await
                    .is_ok_and(|stored| stored.len() == length && sha256_hex(&stored) == digest)
                {
                    Ok(digest)
                } else {
                    Err(StorageError::Unavailable)
                }
            }
        }
    }

    pub(crate) async fn get(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        self.transport.get(key).await.map_err(|error| {
            if error == erp4us_s3::StorageError::NotFound {
                StorageError::NotFound
            } else {
                unavailable(error)
            }
        })
    }

    pub(crate) async fn delete(&self, key: &str) -> Result<(), StorageError> {
        self.transport.delete(key).await.map_err(unavailable)
    }
}

fn unavailable(error: erp4us_s3::StorageError) -> StorageError {
    tracing::warn!(%error, "Article image storage request failed");
    StorageError::Unavailable
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_are_lowercase_hex() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}

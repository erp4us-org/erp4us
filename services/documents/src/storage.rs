//! Documents configuration and error mapping for the shared private S3 transport.
use erp4us_s3::{PutMode, Settings, Storage as Transport, StorageError as TransportError};
use std::{env, io, path::Path, time::Duration};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StorageError {
    NotFound,
    Exists,
    Unavailable,
}

impl From<TransportError> for StorageError {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::NotFound => Self::NotFound,
            TransportError::PreconditionFailed => Self::Exists,
            _ => {
                tracing::warn!(%error, "Object storage request failed");
                Self::Unavailable
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct Storage(Transport);

impl Storage {
    pub(crate) fn from_env(max_object_bytes: usize) -> io::Result<Self> {
        let required =
            |name| env::var(name).map_err(|_| io::Error::other(format!("{name} is required")));
        let endpoint = required("DOCUMENTS_STORAGE_ENDPOINT")?;
        let bucket = required("DOCUMENTS_STORAGE_BUCKET")?;
        let access_key_id = required("DOCUMENTS_STORAGE_ACCESS_KEY_ID")?;
        let secret_file = required("DOCUMENTS_STORAGE_SECRET_ACCESS_KEY_FILE")?;
        let region = env::var("DOCUMENTS_STORAGE_REGION").unwrap_or_else(|_| "us-east-1".into());
        Transport::from_secret_file(&Settings {
            endpoint: &endpoint,
            bucket: &bucket,
            region: &region,
            access_key_id: &access_key_id,
            secret_access_key_file: Path::new(&secret_file),
            max_object_bytes,
            connect_timeout: Duration::from_secs(3),
            operation_timeout: Duration::from_secs(15),
        })
        .map(Self)
        .map_err(io::Error::other)
    }

    pub(crate) async fn ping(&self) -> Result<(), StorageError> {
        self.0.ping().await.map_err(Into::into)
    }

    /// Ask for create-only mode. Immutability relies on a fresh claim key
    /// because some stores ignore the conditional PUT header.
    pub(crate) async fn put_new(
        &self,
        key: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        self.0
            .put(key, content_type, body, PutMode::IfAbsent)
            .await
            .map_err(Into::into)
    }

    pub(crate) async fn get(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        self.0.get(key).await.map_err(Into::into)
    }

    pub(crate) async fn delete(&self, key: &str) -> Result<(), StorageError> {
        self.0.delete(key).await.map_err(Into::into)
    }
}

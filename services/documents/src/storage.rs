//! Private S3-compatible object storage for Document content.
//!
//! Requests go through the AWS SDK for Rust, as in Master Data's Article image
//! storage; the endpoint is operator-selected and path-style. Keys are chosen by
//! the service for one claimed write and never returned to clients. Writes use
//! `If-None-Match: *` and never reuse a key after an uncertain PUT. Credentials
//! stay server-side and are not logged or printed by `Debug`.
use aws_sdk_s3::{
    Client,
    config::{
        BehaviorVersion, Credentials, Region, RequestChecksumCalculation,
        ResponseChecksumValidation, http::HttpResponse, retry::RetryConfig, timeout::TimeoutConfig,
    },
    error::SdkError,
    primitives::ByteStream,
};
use std::{fmt, fs, io, time::Duration};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const OPERATION_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StorageError {
    NotFound,
    /// A create-only write found an existing object under the key.
    Exists,
    Unavailable,
}

pub(crate) struct Storage {
    client: Client,
    endpoint: String,
    bucket: String,
    max_object_bytes: usize,
}

impl fmt::Debug for Storage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Storage")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("credentials", &"<redacted>")
            .finish_non_exhaustive()
    }
}

fn config_error(message: &'static str) -> io::Error {
    io::Error::other(message)
}

fn valid_endpoint(endpoint: &str) -> bool {
    let Some(host) = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))
    else {
        return false;
    };
    let host = host.trim_end_matches('/');
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        && port.is_none_or(|port| {
            !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit())
        })
}

impl Storage {
    /// Storage is mandatory: Documents cannot accept content without it.
    pub(crate) fn from_env(max_object_bytes: usize) -> io::Result<Self> {
        let required = |name: &str| {
            std::env::var(name).map_err(|_| io::Error::other(format!("{name} is required")))
        };
        let endpoint = required("DOCUMENTS_STORAGE_ENDPOINT")?;
        let bucket = required("DOCUMENTS_STORAGE_BUCKET")?;
        let access_key_id = required("DOCUMENTS_STORAGE_ACCESS_KEY_ID")?;
        let secret_path = required("DOCUMENTS_STORAGE_SECRET_ACCESS_KEY_FILE")?;
        let secret = fs::read_to_string(secret_path)
            .map_err(|_| config_error("Cannot read the Documents storage secret file"))?;
        let region =
            std::env::var("DOCUMENTS_STORAGE_REGION").unwrap_or_else(|_| "us-east-1".into());
        Self::new(
            &endpoint,
            &bucket,
            &region,
            &access_key_id,
            secret.trim(),
            max_object_bytes,
        )
    }

    pub(crate) fn new(
        endpoint: &str,
        bucket: &str,
        region: &str,
        access_key_id: &str,
        secret_access_key: &str,
        max_object_bytes: usize,
    ) -> io::Result<Self> {
        if !valid_endpoint(endpoint) {
            return Err(config_error(
                "Documents storage endpoint must be http://host[:port] on a private network or https://host[:port]",
            ));
        }
        let bucket_ok = (3..=63).contains(&bucket.len())
            && bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
        if !bucket_ok {
            return Err(config_error("Invalid Documents storage bucket name"));
        }
        if access_key_id.is_empty()
            || secret_access_key.is_empty()
            || region.is_empty()
            || region
                .bytes()
                .any(|b| !b.is_ascii_alphanumeric() && b != b'-')
        {
            return Err(config_error("Incomplete Documents storage credentials"));
        }
        let credentials = Credentials::new(
            access_key_id,
            secret_access_key,
            None,
            None,
            "erp4us-documents",
        );
        let config = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .endpoint_url(endpoint.trim_end_matches('/'))
            .region(Region::new(region.to_owned()))
            .credentials_provider(credentials)
            .force_path_style(true)
            // The service verifies its own SHA-256 of the exact bytes.
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            // A retry is a new application claim. Do not retry a PUT at the
            // transport layer against a potentially live key.
            .retry_config(RetryConfig::standard().with_max_attempts(1))
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(CONNECT_TIMEOUT)
                    .operation_timeout(OPERATION_TIMEOUT)
                    .build(),
            )
            .build();
        Ok(Self {
            client: Client::from_conf(config),
            endpoint: endpoint.to_owned(),
            bucket: bucket.to_owned(),
            max_object_bytes,
        })
    }

    pub(crate) async fn ping(&self) -> Result<(), StorageError> {
        self.client
            .head_bucket()
            .bucket(&self.bucket)
            .send()
            .await
            .map(drop)
            .map_err(|error| failed("ping", &error))
    }

    /// Writes only if no object exists under `key`; it never replaces bytes.
    pub(crate) async fn put_new(
        &self,
        key: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .content_type(content_type)
            .if_none_match("*")
            .body(ByteStream::from(body))
            .send()
            .await
            .map(drop)
            .map_err(|error| match status(&error) {
                Some(412) => StorageError::Exists,
                _ => failed("write", &error),
            })
    }

    pub(crate) async fn get(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        tokio::time::timeout(OPERATION_TIMEOUT, self.read_bytes(key))
            .await
            .map_err(|_| {
                tracing::warn!("Object storage read timed out");
                StorageError::Unavailable
            })?
    }

    async fn read_bytes(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        let output = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .map_err(|error| {
                if status(&error) == Some(404) {
                    StorageError::NotFound
                } else {
                    failed("read", &error)
                }
            })?;
        let limit = self.max_object_bytes as u64;
        if output
            .content_length()
            .is_some_and(|length| u64::try_from(length).map_or(true, |length| length > limit))
        {
            tracing::warn!("Object storage returned an object above the configured limit");
            return Err(StorageError::Unavailable);
        }
        let mut body = output.body;
        let mut bytes = Vec::new();
        loop {
            match body.try_next().await {
                Ok(Some(chunk)) => {
                    if (bytes.len() + chunk.len()) as u64 > limit {
                        tracing::warn!(
                            "Object storage returned an object above the configured limit"
                        );
                        return Err(StorageError::Unavailable);
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => return Ok(bytes),
                Err(_) => {
                    tracing::warn!("Object storage read was interrupted");
                    return Err(StorageError::Unavailable);
                }
            }
        }
    }

    /// Deleting an absent object succeeds, so retries and sweeps are safe.
    pub(crate) async fn delete(&self, key: &str) -> Result<(), StorageError> {
        match self
            .client
            .delete_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if status(&error) == Some(404) => Ok(()),
            Err(error) => Err(failed("delete", &error)),
        }
    }
}

fn status<E>(error: &SdkError<E, HttpResponse>) -> Option<u16> {
    match error {
        SdkError::ServiceError(error) => Some(error.raw().status().as_u16()),
        _ => None,
    }
}

/// Only the status class is logged: SDK errors can echo keys and request details.
fn failed<E>(operation: &str, error: &SdkError<E, HttpResponse>) -> StorageError {
    tracing::warn!(
        operation,
        status = status(error),
        "Object storage request failed"
    );
    StorageError::Unavailable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_endpoints_and_incomplete_credentials() {
        let new = |endpoint: &str, bucket: &str, secret: &str| {
            Storage::new(endpoint, bucket, "us-east-1", "key", secret, 1024)
        };
        assert!(new("http://storage:9000", "documents", "secret").is_ok());
        assert!(new("ftp://storage", "documents", "secret").is_err());
        assert!(new("http://user:pw@storage", "documents", "secret").is_err());
        assert!(new("http://storage", "Docs", "secret").is_err());
        assert!(new("http://storage", "documents", "").is_err());
    }

    #[test]
    fn debug_output_redacts_credentials() {
        let storage = Storage::new(
            "http://storage",
            "documents",
            "us-east-1",
            "key",
            "topsecret",
            1024,
        )
        .expect("valid settings");
        assert!(!format!("{storage:?}").contains("topsecret"));
    }
}

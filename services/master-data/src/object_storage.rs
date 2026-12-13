//! Private S3-compatible object storage for Article image content.
//!
//! Requests go through the official AWS SDK for Rust, which owns request
//! signing, retries and the HTTP transport. The endpoint is operator-selected
//! and path-style, so MinIO-, Garage-, SeaweedFS- and AWS-style stores work.
//! A plain `http://` endpoint is only meant for a private service network;
//! use `https://` for anything else. Credentials stay server-side: they are
//! never logged, returned in errors or printed by `Debug`.
use aws_sdk_s3::{
    Client,
    config::{
        BehaviorVersion, Credentials, Region, RequestChecksumCalculation,
        ResponseChecksumValidation, http::HttpResponse, retry::RetryConfig, timeout::TimeoutConfig,
    },
    error::SdkError,
    primitives::ByteStream,
};
use sha2::{Digest, Sha256};
use std::{fmt, fs, io, time::Duration};

pub(crate) const DEFAULT_MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MIN_MAX_IMAGE_BYTES: usize = 1024;
const MAX_MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const OPERATION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StorageError {
    NotFound,
    Unavailable,
}

pub(crate) struct ObjectStorage {
    client: Client,
    endpoint: String,
    bucket: String,
    max_object_bytes: usize,
}

impl fmt::Debug for ObjectStorage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ObjectStorage")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("credentials", &"<redacted>")
            .finish_non_exhaustive()
    }
}

pub(crate) struct Settings<'a> {
    pub(crate) endpoint: &'a str,
    pub(crate) bucket: &'a str,
    pub(crate) region: &'a str,
    pub(crate) access_key_id: &'a str,
    pub(crate) secret_access_key: &'a str,
    pub(crate) max_object_bytes: usize,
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

impl ObjectStorage {
    /// Reads optional image storage settings. Unset means disabled; a partial
    /// or invalid configuration stops startup instead of silently disabling it.
    pub(crate) fn from_env() -> io::Result<Option<Self>> {
        let Some(endpoint) = std::env::var_os("MASTER_DATA_IMAGE_STORAGE_ENDPOINT") else {
            return Ok(None);
        };
        let required = |name: &str| {
            std::env::var(name).map_err(|_| io::Error::other(format!("{name} is required")))
        };
        let endpoint = endpoint
            .into_string()
            .map_err(|_| config_error("Invalid image storage endpoint"))?;
        let bucket = required("MASTER_DATA_IMAGE_STORAGE_BUCKET")?;
        let access_key_id = required("MASTER_DATA_IMAGE_STORAGE_ACCESS_KEY_ID")?;
        let secret_path = required("MASTER_DATA_IMAGE_STORAGE_SECRET_ACCESS_KEY_FILE")?;
        let secret = fs::read_to_string(secret_path)
            .map_err(|_| config_error("Cannot read the image storage secret file"))?;
        let region = std::env::var("MASTER_DATA_IMAGE_STORAGE_REGION")
            .unwrap_or_else(|_| "us-east-1".into());
        let max_object_bytes = match std::env::var("MASTER_DATA_IMAGE_MAX_BYTES") {
            Ok(value) => value
                .parse()
                .map_err(|_| config_error("Invalid MASTER_DATA_IMAGE_MAX_BYTES"))?,
            Err(_) => DEFAULT_MAX_IMAGE_BYTES,
        };
        Self::new(&Settings {
            endpoint: &endpoint,
            bucket: &bucket,
            region: &region,
            access_key_id: &access_key_id,
            secret_access_key: secret.trim(),
            max_object_bytes,
        })
        .map(Some)
    }

    pub(crate) fn new(settings: &Settings<'_>) -> io::Result<Self> {
        if !valid_endpoint(settings.endpoint) {
            return Err(config_error(
                "Image storage endpoint must be http://host[:port] on a private network or https://host[:port]",
            ));
        }
        let bucket_ok = (3..=63).contains(&settings.bucket.len())
            && settings
                .bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
        if !bucket_ok {
            return Err(config_error("Invalid image storage bucket name"));
        }
        if settings.access_key_id.is_empty()
            || settings.secret_access_key.is_empty()
            || settings.region.is_empty()
            || settings
                .region
                .bytes()
                .any(|b| !b.is_ascii_alphanumeric() && b != b'-')
        {
            return Err(config_error("Incomplete image storage credentials"));
        }
        if !(MIN_MAX_IMAGE_BYTES..=MAX_MAX_IMAGE_BYTES).contains(&settings.max_object_bytes) {
            return Err(config_error(
                "MASTER_DATA_IMAGE_MAX_BYTES must be between 1 KiB and 25 MiB",
            ));
        }
        let credentials = Credentials::new(
            settings.access_key_id,
            settings.secret_access_key,
            None,
            None,
            "erp4us-master-data",
        );
        let config = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .endpoint_url(settings.endpoint.trim_end_matches('/'))
            .region(Region::new(settings.region.to_owned()))
            .credentials_provider(credentials)
            .force_path_style(true)
            // Some S3-compatible stores do not implement the newer default
            // integrity trailers; the service verifies its own SHA-256.
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .retry_config(RetryConfig::standard().with_max_attempts(2))
            .timeout_config(
                TimeoutConfig::builder()
                    .connect_timeout(CONNECT_TIMEOUT)
                    .operation_timeout(OPERATION_TIMEOUT)
                    .build(),
            )
            .build();
        Ok(Self {
            client: Client::from_conf(config),
            endpoint: settings.endpoint.to_owned(),
            bucket: settings.bucket.to_owned(),
            max_object_bytes: settings.max_object_bytes,
        })
    }

    pub(crate) fn max_object_bytes(&self) -> usize {
        self.max_object_bytes
    }

    pub(crate) async fn put(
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
            .body(ByteStream::from(body))
            .send()
            .await
            .map(drop)
            .map_err(|error| failed("write", &error))
    }

    pub(crate) async fn get(&self, key: &str) -> Result<Vec<u8>, StorageError> {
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

/// Only the status class is logged: SDK errors can echo request details.
fn failed<E>(operation: &str, error: &SdkError<E, HttpResponse>) -> StorageError {
    tracing::warn!(
        operation,
        status = status(error),
        "Object storage request failed"
    );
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

    fn settings<'a>() -> Settings<'a> {
        Settings {
            endpoint: "http://storage:9000",
            bucket: "erp4us-images",
            region: "us-east-1",
            access_key_id: "access",
            secret_access_key: "very-secret-value",
            max_object_bytes: DEFAULT_MAX_IMAGE_BYTES,
        }
    }

    #[test]
    fn accepts_private_http_and_https_endpoints() {
        for endpoint in [
            "http://storage:9000",
            "http://127.0.0.1:3900/",
            "https://s3.example.com",
        ] {
            assert!(
                ObjectStorage::new(&Settings {
                    endpoint,
                    ..settings()
                })
                .is_ok(),
                "{endpoint}"
            );
        }
    }

    #[test]
    fn rejects_unsafe_configuration_without_echoing_secrets() {
        for endpoint in [
            "ftp://storage",
            "http://",
            "http://user:pass@storage",
            "http://storage/bucket",
            "http://storage:port",
            "storage:9000",
        ] {
            assert!(
                ObjectStorage::new(&Settings {
                    endpoint,
                    ..settings()
                })
                .is_err(),
                "{endpoint}"
            );
        }
        for bad in [
            Settings {
                bucket: "A",
                ..settings()
            },
            Settings {
                bucket: "has space",
                ..settings()
            },
            Settings {
                access_key_id: "",
                ..settings()
            },
            Settings {
                secret_access_key: "",
                ..settings()
            },
            Settings {
                region: "us east",
                ..settings()
            },
            Settings {
                max_object_bytes: 10,
                ..settings()
            },
            Settings {
                max_object_bytes: 1 << 30,
                ..settings()
            },
        ] {
            let error = ObjectStorage::new(&bad).unwrap_err().to_string();
            assert!(!error.contains("very-secret-value"));
        }
    }

    #[test]
    fn debug_output_redacts_credentials() {
        let storage = ObjectStorage::new(&settings()).unwrap();
        let shown = format!("{storage:?}");
        assert!(!shown.contains("very-secret-value") && !shown.contains("access\""));
        assert!(shown.contains("<redacted>"));
    }

    #[test]
    fn digests_are_lowercase_hex() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_is_unavailable_not_a_panic() {
        let storage = ObjectStorage::new(&Settings {
            endpoint: "http://127.0.0.1:1",
            ..settings()
        })
        .unwrap();
        assert_eq!(storage.get("k").await, Err(StorageError::Unavailable));
        assert_eq!(
            storage.put("k", "image/png", vec![1]).await,
            Err(StorageError::Unavailable)
        );
    }
}

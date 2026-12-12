//! A minimal private S3-compatible object client for Article image content.
//!
//! It speaks path-style S3 over plain HTTP to an operator-controlled private
//! endpoint (for example a storage container on the service network) and signs
//! each request with AWS Signature Version 4. Credentials stay server-side:
//! they are never logged, returned in errors or printed by `Debug`.
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::{fmt, fs, io, time::Duration};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

pub(crate) const DEFAULT_MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MIN_MAX_IMAGE_BYTES: usize = 1024;
const MAX_MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_HEADER_BYTES: usize = 16 * 1024;
const SERVICE: &str = "s3";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StorageError {
    NotFound,
    Unavailable,
}

pub(crate) struct ObjectStorage {
    host: String,
    bucket: String,
    region: String,
    access_key_id: String,
    secret_access_key: String,
    max_object_bytes: usize,
}

impl fmt::Debug for ObjectStorage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ObjectStorage")
            .field("host", &self.host)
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
        let host = settings
            .endpoint
            .strip_prefix("http://")
            .ok_or_else(|| {
                config_error(
                    "Image storage endpoint must be an http:// URL on a private network; HTTPS is not supported yet",
                )
            })?
            .trim_end_matches('/');
        if host.is_empty()
            || host.contains(['/', '@', '?', '#', ' '])
            || !host
                .rsplit(':')
                .next()
                .is_some_and(|port| port.bytes().all(|b| b.is_ascii_digit()) || !host.contains(':'))
        {
            return Err(config_error(
                "Image storage endpoint must be http://host[:port]",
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
        Ok(Self {
            host: if host.contains(':') {
                host.to_owned()
            } else {
                format!("{host}:80")
            },
            bucket: settings.bucket.to_owned(),
            region: settings.region.to_owned(),
            access_key_id: settings.access_key_id.to_owned(),
            secret_access_key: settings.secret_access_key.to_owned(),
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
        body: &[u8],
    ) -> Result<(), StorageError> {
        let response = self.send("PUT", key, Some(content_type), body).await?;
        if response.status == 200 {
            Ok(())
        } else {
            tracing::warn!(status = response.status, "Object storage rejected a write");
            Err(StorageError::Unavailable)
        }
    }

    pub(crate) async fn get(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        let response = self.send("GET", key, None, &[]).await?;
        match response.status {
            200 => Ok(response.body),
            404 => Err(StorageError::NotFound),
            status => {
                tracing::warn!(status, "Object storage rejected a read");
                Err(StorageError::Unavailable)
            }
        }
    }

    pub(crate) async fn delete(&self, key: &str) -> Result<(), StorageError> {
        let response = self.send("DELETE", key, None, &[]).await?;
        if matches!(response.status, 200 | 204 | 404) {
            Ok(())
        } else {
            tracing::warn!(status = response.status, "Object storage rejected a delete");
            Err(StorageError::Unavailable)
        }
    }

    async fn send(
        &self,
        method: &str,
        key: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<Response, StorageError> {
        let path = format!("/{}/{}", self.bucket, encode_path(key));
        let payload_hash = hex(&Sha256::digest(body));
        let amz_date = amz_date(OffsetDateTime::now_utc());
        let headers = [
            ("host", self.host.as_str()),
            ("x-amz-content-sha256", payload_hash.as_str()),
            ("x-amz-date", amz_date.as_str()),
        ];
        let (signed_headers, signature) = sign(
            &self.secret_access_key,
            &self.region,
            method,
            &path,
            &headers,
            &payload_hash,
        );
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nx-amz-content-sha256: {payload_hash}\r\n\
             x-amz-date: {amz_date}\r\nAuthorization: AWS4-HMAC-SHA256 Credential={access}/{scope}, \
             SignedHeaders={signed_headers}, Signature={signature}\r\n",
            host = self.host,
            access = self.access_key_id,
            scope = credential_scope(&amz_date[..8], &self.region),
        );
        if let Some(content_type) = content_type {
            request.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        request.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        let exchange = async {
            let mut stream = TcpStream::connect(&self.host).await?;
            stream.write_all(request.as_bytes()).await?;
            stream.write_all(body).await?;
            stream.flush().await?;
            read_response(&mut stream, self.max_object_bytes).await
        };
        match timeout(IO_TIMEOUT, exchange).await {
            Ok(Ok(response)) => Ok(response),
            _ => {
                tracing::warn!("Object storage request failed");
                Err(StorageError::Unavailable)
            }
        }
    }
}

struct Response {
    status: u16,
    body: Vec<u8>,
}

async fn read_response(stream: &mut TcpStream, max_body: usize) -> io::Result<Response> {
    let invalid = || io::Error::other("Invalid object storage response");
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0_u8; 8192];
    let header_end = loop {
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(invalid());
        }
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(invalid());
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = std::str::from_utf8(&buffer[..header_end]).map_err(|_| invalid())?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(invalid)?;
    let mut length = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse::<usize>().map_err(|_| invalid())?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(invalid());
        }
    }
    let mut body = buffer.split_off(header_end + 4);
    let expected = length.unwrap_or(0);
    if expected > max_body {
        return Err(invalid());
    }
    while body.len() < expected {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(invalid());
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(expected);
    Ok(Response { status, body })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn amz_date(now: OffsetDateTime) -> String {
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

fn credential_scope(date: &str, region: &str) -> String {
    format!("{date}/{region}/{SERVICE}/aws4_request")
}

fn encode_path(key: &str) -> String {
    let mut encoded = String::with_capacity(key.len());
    for byte in key.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Returns the signed header list and the lowercase hexadecimal signature.
/// `headers` are lowercase and sorted by name; `amz_date` is one of them.
fn sign(
    secret: &str,
    region: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    payload_hash: &str,
) -> (String, String) {
    let amz_date = headers
        .iter()
        .find(|(name, _)| *name == "x-amz-date")
        .map_or("", |(_, value)| *value);
    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();
    let signed_headers = headers
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request =
        format!("{method}\n{path}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}");
    let date = &amz_date[..8.min(amz_date.len())];
    let scope = credential_scope(date, region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical_request.as_bytes()))
    );
    let key = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let key = hmac(&key, region.as_bytes());
    let key = hmac(&key, SERVICE.as_bytes());
    let key = hmac(&key, b"aws4_request");
    (signed_headers, hex(&hmac(&key, string_to_sign.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };
    use tokio::net::TcpListener;

    #[test]
    fn signs_the_documented_aws_get_object_example() {
        let (signed, signature) = sign(
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "us-east-1",
            "GET",
            "/test.txt",
            &[
                ("host", "examplebucket.s3.amazonaws.com"),
                ("range", "bytes=0-9"),
                (
                    "x-amz-content-sha256",
                    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                ),
                ("x-amz-date", "20130524T000000Z"),
            ],
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        );
        assert_eq!(signed, "host;range;x-amz-content-sha256;x-amz-date");
        assert_eq!(
            signature,
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn formats_utc_timestamps_for_signing() {
        let time = OffsetDateTime::from_unix_timestamp(1_369_353_600).unwrap();
        assert_eq!(amz_date(time), "20130524T000000Z");
    }

    #[test]
    fn rejects_unsafe_configuration_without_echoing_secrets() {
        let base = Settings {
            endpoint: "http://storage:9000",
            bucket: "article-images",
            region: "us-east-1",
            access_key_id: "AKIDEXAMPLE",
            secret_access_key: "very-secret-value",
            max_object_bytes: DEFAULT_MAX_IMAGE_BYTES,
        };
        assert!(ObjectStorage::new(&base).is_ok());
        for settings in [
            Settings {
                endpoint: "https://storage:9000",
                ..base_clone(&base)
            },
            Settings {
                endpoint: "http://storage/path",
                ..base_clone(&base)
            },
            Settings {
                endpoint: "http://user@storage",
                ..base_clone(&base)
            },
            Settings {
                bucket: "Bad_Bucket",
                ..base_clone(&base)
            },
            Settings {
                secret_access_key: "",
                ..base_clone(&base)
            },
            Settings {
                max_object_bytes: 10,
                ..base_clone(&base)
            },
            Settings {
                max_object_bytes: usize::MAX,
                ..base_clone(&base)
            },
        ] {
            let error = ObjectStorage::new(&settings).unwrap_err().to_string();
            assert!(!error.contains("very-secret-value"));
        }
        let storage = ObjectStorage::new(&base).unwrap();
        let debug = format!("{storage:?}");
        assert!(!debug.contains("very-secret-value") && !debug.contains("AKIDEXAMPLE"));
    }

    fn base_clone<'a>(settings: &Settings<'a>) -> Settings<'a> {
        Settings { ..*settings }
    }

    type Objects = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    /// A tiny in-process S3 stand-in that records requests and checks the signature shape.
    async fn mock() -> (String, Objects, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let objects: Objects = Arc::default();
        let authorizations = Arc::new(Mutex::new(Vec::new()));
        let (store, seen) = (objects.clone(), authorizations.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let (store, seen) = (store.clone(), seen.clone());
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut chunk = [0_u8; 4096];
                    let (head_end, length) = loop {
                        let read = stream.read(&mut chunk).await.unwrap();
                        data.extend_from_slice(&chunk[..read]);
                        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
                            let length = head
                                .lines()
                                .find_map(|line| line.strip_prefix("content-length: "))
                                .map_or(0, |value| value.trim().parse::<usize>().unwrap());
                            break (end + 4, length);
                        }
                    };
                    while data.len() < head_end + length {
                        let read = stream.read(&mut chunk).await.unwrap();
                        data.extend_from_slice(&chunk[..read]);
                    }
                    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
                    let mut first = head.lines().next().unwrap().split(' ');
                    let (method, path) = (first.next().unwrap(), first.next().unwrap().to_owned());
                    seen.lock().unwrap().push(
                        head.lines()
                            .find(|line| line.starts_with("Authorization:"))
                            .unwrap_or_default()
                            .to_owned(),
                    );
                    let body = data[head_end..].to_vec();
                    let (status, payload) = match method {
                        "PUT" => {
                            store.lock().unwrap().insert(path, body);
                            ("200 OK", Vec::new())
                        }
                        "GET" => match store.lock().unwrap().get(&path) {
                            Some(found) => ("200 OK", found.clone()),
                            None => ("404 Not Found", b"<Error/>".to_vec()),
                        },
                        _ => {
                            store.lock().unwrap().remove(&path);
                            ("204 No Content", Vec::new())
                        }
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                    stream.write_all(&payload).await.unwrap();
                });
            }
        });
        (format!("http://{address}"), objects, authorizations)
    }

    #[tokio::test]
    async fn stores_reads_and_deletes_objects_with_signed_requests() {
        let (endpoint, objects, authorizations) = mock().await;
        let storage = ObjectStorage::new(&Settings {
            endpoint: &endpoint,
            bucket: "article-images",
            region: "eu-central-1",
            access_key_id: "AKIDEXAMPLE",
            secret_access_key: "very-secret-value",
            max_object_bytes: 4096,
        })
        .unwrap();
        let payload = vec![7_u8; 3000];
        storage.put("a/b/c-1", "image/png", &payload).await.unwrap();
        assert_eq!(objects.lock().unwrap().len(), 1);
        assert_eq!(storage.get("a/b/c-1").await.unwrap(), payload);
        assert_eq!(storage.get("missing").await, Err(StorageError::NotFound));
        storage.delete("a/b/c-1").await.unwrap();
        assert!(objects.lock().unwrap().is_empty());
        for authorization in authorizations.lock().unwrap().iter() {
            assert!(authorization.contains("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"));
            assert!(authorization.contains("/eu-central-1/s3/aws4_request"));
            assert!(authorization.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
            assert!(!authorization.contains("very-secret-value"));
        }
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_is_unavailable() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let storage = ObjectStorage::new(&Settings {
            endpoint: &endpoint,
            bucket: "article-images",
            region: "us-east-1",
            access_key_id: "AKIDEXAMPLE",
            secret_access_key: "very-secret-value",
            max_object_bytes: 4096,
        })
        .unwrap();
        assert_eq!(storage.get("x").await, Err(StorageError::Unavailable));
    }
}

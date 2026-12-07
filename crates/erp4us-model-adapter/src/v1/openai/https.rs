use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use hyper::http::uri::Authority;
use tokio::net::TcpStream;
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

use super::{OpenAiConfigError, ProviderError};

/// One HTTPS origin pinned to an operator-approved socket and CA.
pub struct TrustedHttps {
    authority: Authority,
    server_name: ServerName<'static>,
    socket: SocketAddr,
    connector: TlsConnector,
}

impl TrustedHttps {
    /// Accept a bare HTTPS origin with a DNS name and optional port, a literal
    /// connect IP, and one DER-encoded CA certificate. The DNS name is used
    /// only for HTTP Host, SNI and certificate verification.
    pub fn new(
        origin: &str,
        connect_ip: IpAddr,
        ca_der: Vec<u8>,
    ) -> Result<Self, OpenAiConfigError> {
        let invalid = OpenAiConfigError::InvalidEndpoint;
        let authority: Authority = origin
            .strip_prefix("https://")
            .ok_or(invalid)?
            .parse()
            .map_err(|_| invalid)?;
        let host = authority.host();
        let server_name = ServerName::try_from(host.to_owned()).map_err(|_| invalid)?;
        let port = match authority.as_str().strip_prefix(host).ok_or(invalid)? {
            "" => 443,
            suffix => suffix
                .strip_prefix(':')
                .filter(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|port| port.parse::<u16>().ok())
                .filter(|port| *port > 0)
                .ok_or(invalid)?,
        };
        if !matches!(server_name, ServerName::DnsName(_))
            || host
                .bytes()
                .any(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'.' | b'-'))
            || connect_ip.is_unspecified()
            || connect_ip.is_multicast()
            || connect_ip == IpAddr::V4(std::net::Ipv4Addr::BROADCAST)
        {
            return Err(invalid);
        }

        let mut roots = RootCertStore::empty();
        roots
            .add(ca_der.into())
            .map_err(|_| OpenAiConfigError::InvalidTrustAnchor)?;
        let config = ClientConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|_| OpenAiConfigError::InvalidTrustAnchor)?
        .with_root_certificates(roots)
        .with_no_client_auth();
        Ok(Self {
            authority,
            server_name,
            socket: SocketAddr::new(connect_ip, port),
            connector: TlsConnector::from(Arc::new(config)),
        })
    }

    pub(super) fn authority(&self) -> &str {
        self.authority.as_str()
    }

    pub(super) async fn connect(&self) -> Result<TlsStream<TcpStream>, ProviderError> {
        let socket = TcpStream::connect(self.socket)
            .await
            .map_err(|_| ProviderError::Unavailable)?;
        self.connector
            .connect(self.server_name.clone(), socket)
            .await
            .map_err(|_| ProviderError::Unavailable)
    }
}

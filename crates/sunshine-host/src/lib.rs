//! Local administration for Sunshine v2026.914.233613.
//! API source: https://github.com/LizardByte/Sunshine/blob/63d35f702ee9e362e43263742981836ec0710384/src/confighttp.cpp
//! Provision the peer leaf certificate locally. Rustls verifies the TLS handshake signature.

use reqwest::{Client, Method, RequestBuilder, StatusCode, header::HeaderValue, redirect};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use uuid::Uuid;
use zeroize::Zeroizing;

pub const SUNSHINE_VERSION: &str = "2026.914.233613";
pub const MAX_PASSWORD_BYTES: usize = 4096;
pub const MAX_LEASE_MS: u32 = 5_000;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Sunshine administration requires a literal loopback address with a port")]
    Address,
    #[error("Sunshine administration requires valid Basic credentials")]
    Credentials,
    #[error("TLS configuration failed")]
    Tls(#[from] rustls::Error),
    #[error("Sunshine HTTPS request failed")]
    Request(#[from] reqwest::Error),
    #[error("Sunshine rejected authentication or local administration")]
    AccessDenied,
    #[error("Sunshine returned HTTP {0}")]
    HttpStatus(StatusCode),
    #[error("Sunshine response exceeded the size limit")]
    ResponseSize,
    #[error("Sunshine returned invalid JSON")]
    Json(#[from] serde_json::Error),
    #[error("Sunshine rejected the operation")]
    Rejected,
    #[error("Expected Sunshine {SUNSHINE_VERSION}")]
    Version,
    #[error("Sunshine configuration must explicitly set origin_web_ui_allowed to pc")]
    WebUiPolicy,
    #[error(
        "Sunshine configuration must explicitly set lan_encryption_mode and wan_encryption_mode to 2"
    )]
    EncryptionPolicy,
    #[error("Sunshine configuration must explicitly set upnp to disabled")]
    UpnpPolicy,
    #[error("Sunshine returned an invalid CSRF token")]
    Csrf,
    #[error("Sunshine lease duration must be at most {MAX_LEASE_MS} ms")]
    LeaseDuration,
    #[error(
        "Sunshine pairing requires a lowercase SHA-256 fingerprint, a four-digit PIN, and a client name of 1 to 128 bytes"
    )]
    PairingInput,
    #[error("Sunshine did not return a unique valid pending pairing for the expected certificate")]
    PendingPairing,
    #[error("Sunshine did not return a unique paired client for the expected certificate")]
    PairedCertificate,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PairedClient {
    pub name: String,
    pub uuid: Uuid,
    pub enabled: bool,
    #[serde(skip_serializing)]
    pub certificate_sha256: Option<String>,
}

pub struct Admin {
    client: Client,
    origin: String,
    username: String,
    password: Zeroizing<String>,
}

impl Admin {
    /// Authenticate to a running Sunshine process using its provisioned leaf certificate.
    /// Verify the API version and the declared Web UI, encryption, and UPnP settings.
    pub async fn connect(
        address: SocketAddr,
        leaf_certificate: CertificateDer<'static>,
        username: String,
        password: Zeroizing<String>,
    ) -> Result<Self, Error> {
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(Error::Address);
        }
        if username.is_empty()
            || username.len() > 256
            || username
                .bytes()
                .any(|byte| byte == b':' || byte.is_ascii_control())
            || password.is_empty()
            || password.len() > MAX_PASSWORD_BYTES
            || password.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err(Error::Credentials);
        }
        let provider = Arc::new(ring::default_provider());
        let verifier = PinnedLeaf {
            certificate: leaf_certificate,
            algorithms: provider.signature_verification_algorithms,
        };
        let tls = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        let client = Client::builder()
            .use_preconfigured_tls(tls)
            .https_only(true)
            .no_proxy()
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()?;
        let admin = Self {
            client,
            origin: format!("https://{address}"),
            username,
            password,
        };
        let config: Configuration = json(admin.request(Method::GET, "/api/config")).await?;
        check_status(config.status)?;
        if config.version != SUNSHINE_VERSION {
            return Err(Error::Version);
        }
        if config.origin_web_ui_allowed.as_deref() != Some("pc") {
            return Err(Error::WebUiPolicy);
        }
        if config.lan_encryption_mode.as_deref() != Some("2")
            || config.wan_encryption_mode.as_deref() != Some("2")
        {
            return Err(Error::EncryptionPolicy);
        }
        if config.upnp.as_deref() != Some("disabled") {
            return Err(Error::UpnpPolicy);
        }
        Ok(admin)
    }

    pub async fn clients(&self) -> Result<Vec<PairedClient>, Error> {
        let response: Clients = json(self.request(Method::GET, "/api/clients/list")).await?;
        check_status(response.status)?;
        Ok(response.named_certs)
    }

    /// Approve the unique pending request matching the certificate authenticated by XSCC.
    /// Patched Sunshine also checks the certificate when it applies the PIN.
    pub async fn approve_pairing(
        &mut self,
        expected_certificate_sha256: &str,
        pin: &str,
        name: &str,
    ) -> Result<Uuid, Error> {
        if !is_lowercase_hex(expected_certificate_sha256, 64)
            || pin.len() != 4
            || !pin.bytes().all(|byte| byte.is_ascii_digit())
            || name.is_empty()
            || name.len() > 128
        {
            return Err(Error::PairingInput);
        }
        let pending: PendingPairings = json(self.request(Method::GET, "/api/pin")).await?;
        let mut matches = pending
            .pairings
            .iter()
            .filter(|pairing| pairing.certificate_sha256 == expected_certificate_sha256);
        let (Some(pairing), None) = (matches.next(), matches.next()) else {
            return Err(Error::PendingPairing);
        };
        if !is_lowercase_hex(&pairing.id, 32) {
            return Err(Error::PendingPairing);
        }
        self.post(
            "/api/pin",
            &ApprovePairing {
                pairing_id: &pairing.id,
                pin,
                name,
                certificate_sha256: expected_certificate_sha256,
            },
        )
        .await?;

        let clients = self.clients().await?;
        let mut matches = clients.iter().filter(|client| {
            client.certificate_sha256.as_deref() == Some(expected_certificate_sha256)
        });
        let (Some(client), None) = (matches.next(), matches.next()) else {
            return Err(Error::PairedCertificate);
        };
        Ok(client.uuid)
    }

    /// Disable this pairing. Sunshine also terminates active sessions for its certificate.
    pub async fn disable_client(&mut self, uuid: Uuid) -> Result<(), Error> {
        self.post(
            "/api/clients/update",
            &DisableClient {
                uuid,
                enabled: false,
            },
        )
        .await
    }

    /// Set an admission lease on patched Sunshine. A zero duration revokes the lease.
    pub async fn set_lease(&mut self, uuid: Uuid, lease_ms: u32) -> Result<(), Error> {
        if lease_ms > MAX_LEASE_MS {
            return Err(Error::LeaseDuration);
        }
        self.post("/api/xscc/lease", &SetLease { uuid, lease_ms })
            .await
    }

    async fn post<T: Serialize>(&mut self, path: &'static str, body: &T) -> Result<(), Error> {
        // Sunshine stores one CSRF token per username. Keep refresh and use serial per client.
        let token: CsrfToken = json(self.request(Method::GET, "/api/csrf-token")).await?;
        if token.csrf_token.len() != 32
            || !token
                .csrf_token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!%&()=-".contains(&byte))
        {
            return Err(Error::Csrf);
        }
        let mut header = HeaderValue::from_str(&token.csrf_token).map_err(|_| Error::Csrf)?;
        header.set_sensitive(true);
        let status: Status = json(
            self.request(Method::POST, path)
                .header("X-CSRF-Token", header)
                .json(body),
        )
        .await?;
        check_status(status.status)
    }

    fn request(&self, method: Method, path: &'static str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.origin))
            .basic_auth(&self.username, Some(self.password.as_str()))
    }
}

#[derive(Deserialize)]
struct Status {
    status: bool,
}

fn check_status(status: bool) -> Result<(), Error> {
    if status { Ok(()) } else { Err(Error::Rejected) }
}

fn is_lowercase_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Deserialize)]
struct Configuration {
    status: bool,
    version: String,
    origin_web_ui_allowed: Option<String>,
    lan_encryption_mode: Option<String>,
    wan_encryption_mode: Option<String>,
    upnp: Option<String>,
}

#[derive(Deserialize)]
struct Clients {
    status: bool,
    named_certs: Vec<PairedClient>,
}

#[derive(Deserialize)]
struct PendingPairings {
    pairings: Vec<PendingPairing>,
}

#[derive(Deserialize)]
struct PendingPairing {
    id: String,
    certificate_sha256: String,
}

#[derive(Serialize)]
struct ApprovePairing<'a> {
    pairing_id: &'a str,
    pin: &'a str,
    name: &'a str,
    certificate_sha256: &'a str,
}

#[derive(Deserialize)]
struct CsrfToken {
    csrf_token: String,
}

#[derive(Serialize)]
struct DisableClient {
    uuid: Uuid,
    enabled: bool,
}

#[derive(Serialize)]
struct SetLease {
    uuid: Uuid,
    lease_ms: u32,
}

async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, Error> {
    let mut response = request.send().await?;
    let status = response.status();
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(Error::AccessDenied);
    }
    if !status.is_success() {
        return Err(Error::HttpStatus(status));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(Error::ResponseSize);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err(Error::ResponseSize);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&body)?)
}

#[derive(Debug)]
struct PinnedLeaf {
    certificate: CertificateDer<'static>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedLeaf {
    fn verify_server_cert(
        &self,
        presented: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if presented == &self.certificate {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

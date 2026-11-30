//! Local administration for Sunshine v2026.914.233613.
//! The managed API is implemented in `vendor/sunshine/src/confighttp.cpp`.
//! Provision the peer leaf certificate locally. Rustls verifies the TLS handshake signature.

pub mod identity;
pub mod stream_control;

use reqwest::{Client, Method, RequestBuilder, StatusCode, header::HeaderValue, redirect};
use ring::digest::{SHA256, digest};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{
        WebPkiSupportedAlgorithms, ring::default_provider, verify_tls12_signature,
        verify_tls13_signature,
    },
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
    server::ParsedCertificate,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use uuid::Uuid;
use zeroize::Zeroizing;

pub const SUNSHINE_VERSION: &str = "2026.914.233613";
pub const MAX_PASSWORD_BYTES: usize = 4096;
pub const MAX_LEASE_MS: u32 = 5_000;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_CERTIFICATE_PEM_BYTES: usize = 16 * 1024;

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
    #[error("Sunshine must restrict local administration to loopback")]
    WebUiPolicy,
    #[error("Sunshine must require encryption for LAN and WAN sessions")]
    EncryptionPolicy,
    #[error("Sunshine must disable UPnP port mapping")]
    UpnpPolicy,
    #[error("Sunshine returned an invalid CSRF token")]
    Csrf,
    #[error("Sunshine lease duration must be at most {MAX_LEASE_MS} ms")]
    LeaseDuration,
    #[error(
        "Sunshine registration requires one client PEM certificate matching the expected SHA-256 fingerprint and a valid name of 1 to 128 bytes"
    )]
    RegistrationInput,
    #[error(
        "Sunshine did not confirm a unique enabled registration for the expected client certificate"
    )]
    RegisteredCertificate,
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
    /// Verify the API version and the effective administration, encryption, and UPnP policies.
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
        let provider = Arc::new(default_provider());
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

    /// Register the client certificate whose fingerprint Handy Desk has already authenticated.
    pub async fn register_client(
        &mut self,
        expected_certificate_sha256: &str,
        certificate_pem: &str,
        name: &str,
    ) -> Result<Uuid, Error> {
        let request = RegisterClient {
            name,
            certificate_pem,
            certificate_sha256: expected_certificate_sha256,
        };
        request.validate()?;
        let registration: Registration = self.post_json("/api/managed/clients", &request).await?;
        check_status(registration.status)?;
        let uuid = registration
            .uuid
            .filter(|uuid| !uuid.is_nil())
            .ok_or(Error::RegisteredCertificate)?;
        let clients = self.clients().await?;
        let mut matches = clients.iter().filter(|client| {
            client.uuid == uuid
                || client.certificate_sha256.as_deref() == Some(expected_certificate_sha256)
        });
        let (Some(client), None) = (matches.next(), matches.next()) else {
            return Err(Error::RegisteredCertificate);
        };
        if client.uuid != uuid
            || !client.enabled
            || client.certificate_sha256.as_deref() != Some(expected_certificate_sha256)
        {
            return Err(Error::RegisteredCertificate);
        }
        Ok(uuid)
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
        self.post("/api/managed/lease", &SetLease { uuid, lease_ms })
            .await
    }

    async fn post<T: Serialize>(&mut self, path: &'static str, body: &T) -> Result<(), Error> {
        let response: Status = self.post_json(path, body).await?;
        check_status(response.status)
    }

    async fn post_json<T: Serialize, R: DeserializeOwned>(
        &mut self,
        path: &'static str,
        body: &T,
    ) -> Result<R, Error> {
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
        json(
            self.request(Method::POST, path)
                .header("X-CSRF-Token", header)
                .json(body),
        )
        .await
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
struct Registration {
    status: bool,
    uuid: Option<Uuid>,
}

#[derive(Serialize)]
struct RegisterClient<'a> {
    name: &'a str,
    certificate_pem: &'a str,
    certificate_sha256: &'a str,
}

impl RegisterClient<'_> {
    fn validate(&self) -> Result<(), Error> {
        if !(1..=128).contains(&self.name.len())
            || self.name.bytes().any(|byte| byte.is_ascii_control())
            || self.certificate_pem.len() > MAX_CERTIFICATE_PEM_BYTES
            || self.certificate_sha256.len() != 64
        {
            return Err(Error::RegistrationInput);
        }
        let pem = self.certificate_pem.trim_matches([' ', '\t', '\r', '\n']);
        let body = pem
            .strip_prefix("-----BEGIN CERTIFICATE-----")
            .and_then(|pem| pem.strip_suffix("-----END CERTIFICATE-----"))
            .ok_or(Error::RegistrationInput)?;
        if body.contains('-') {
            return Err(Error::RegistrationInput);
        }
        let der =
            CertificateDer::from_pem_slice(pem.as_bytes()).map_err(|_| Error::RegistrationInput)?;
        ParsedCertificate::try_from(&der).map_err(|_| Error::RegistrationInput)?;
        let digest = digest(&SHA256, der.as_ref());
        const HEX: &[u8] = b"0123456789abcdef";
        let (expected, _) = self.certificate_sha256.as_bytes().as_chunks::<2>();
        if !digest.as_ref().iter().zip(expected).all(|(&byte, &part)| {
            part == [HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 0xf)]]
        }) {
            return Err(Error::RegistrationInput);
        }
        Ok(())
    }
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

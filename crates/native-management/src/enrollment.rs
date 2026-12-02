use crate::{account::valid_email, identity::ApplicationIdentity};
use device_management::{
    protocol::{
        self, Binding, EnrollmentRequest, HostActivation, HostActivationRequest, PairingRequest,
        PairingResponse, RedeemHostActivationRequest,
        compact_access::{COMPACT_WEBSOCKET_SUBPROTOCOL, MANAGEMENT_SUBPROTOCOL_HEADER},
    },
    transport::is_local_manager_host,
};
use rand::{TryRng, rngs::SysRng};
use reqwest::{
    Client, Response, StatusCode,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
    redirect::Policy,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{borrow::Cow, time::Duration};
use thiserror;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EnrollmentError {
    #[error("invalid management server or enrollment input")]
    Configuration,
    #[error("protected management storage unavailable")]
    Storage,
    #[error("a binding already exists for this server; recover it first")]
    ExistingBinding,
    #[error("no pending binding exists for this server")]
    MissingBinding,
    #[error("management server unavailable")]
    Unavailable,
    #[error("management request rejected")]
    Rejected,
    #[error("management credential rejected")]
    Unauthorized,
    #[error("management response does not match the saved binding")]
    BindingMismatch,
    #[error("invalid management response")]
    Protocol,
    #[error("this platform supports controller instances only")]
    RoleUnsupported,
    #[error("the instance role or backend does not match this application")]
    InstanceMismatch,
}

type Result<T> = std::result::Result<T, EnrollmentError>;
const SHARING_PATH: &str = "/device-management/v4/sharing";

/// A single origin is also the protected-store namespace. HTTP is supported for
/// explicit loopback or private-IP testing origins; public servers require HTTPS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerOrigin(Url);

impl TryFrom<String> for ServerOrigin {
    type Error = EnrollmentError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<ServerOrigin> for String {
    fn from(value: ServerOrigin) -> Self {
        value.0.into()
    }
}

impl ServerOrigin {
    pub fn parse(value: &str) -> Result<Self> {
        let url = Url::parse(value).map_err(|_| EnrollmentError::Configuration)?;
        let local_http = url.scheme() == "http" && is_local_manager_host(&url);
        if (url.scheme() != "https" && !local_http)
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(EnrollmentError::Configuration);
        }
        Ok(Self(url))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    fn endpoint(&self, path: &str) -> Url {
        let mut url = self.0.clone();
        url.set_path(path);
        url
    }

    pub fn connection_url(&self) -> Url {
        let mut url = self.endpoint(protocol::CONNECT_PATH);
        url.set_scheme(if self.0.scheme() == "http" {
            "ws"
        } else {
            "wss"
        })
        .expect("invariant: validated HTTP origin supports a WebSocket scheme");
        url
    }
}

/// No Debug implementation: the independent credential belongs only in protected
/// service storage. The one-time authorization code is deliberately absent.
#[derive(Clone)]
pub struct SavedBinding {
    server: ServerOrigin,
    binding: Binding,
    credential: Zeroizing<String>,
}

impl SavedBinding {
    pub fn restore(
        server: ServerOrigin,
        binding: Binding,
        credential: Zeroizing<String>,
    ) -> Result<Self> {
        if binding.manager_id.is_nil()
            || binding.device_id.is_nil()
            || binding.installation_id.is_nil()
            || credential.len() != 64
            || !credential
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(EnrollmentError::Configuration);
        }
        Ok(Self {
            server,
            binding,
            credential,
        })
    }

    pub fn server(&self) -> &ServerOrigin {
        &self.server
    }
    pub fn binding(&self) -> &Binding {
        &self.binding
    }
    /// Only platform protected-storage implementations should persist this value.
    pub fn credential(&self) -> &str {
        self.credential.as_str()
    }

    pub fn connection(&self) -> Result<device_management::transport::ManagerConnection> {
        device_management::transport::ManagerConnection::new(
            self.server.connection_url().as_str(),
            Zeroizing::new(self.credential.to_string()),
        )
        .map_err(|_| EnrollmentError::Configuration)
    }
}

/// Implement in the actual host service context, with an exclusive installation
/// namespace. create must atomically fail if present and durably commit before
/// returning; mark_enrolled must durably retain the same identity and credential.
/// Never implement this using GUI preferences or world-readable config files.
#[async_trait::async_trait]
pub trait BindingStore: Send + Sync {
    async fn load(&self, server: &ServerOrigin) -> Result<Option<SavedBinding>>;
    async fn create(&self, pending: &SavedBinding) -> Result<()>;
    async fn mark_enrolled(&self, saved: &SavedBinding) -> Result<()>;
}

pub struct EnrollmentClient {
    http: Client,
    server: ServerOrigin,
    identity: ApplicationIdentity,
}

#[derive(Serialize)]
struct AccountEnrollment<'a> {
    username: &'a str,
    password: &'a str,
    installation_id: Uuid,
    credential: &'a str,
    name: &'a str,
    role: protocol::InstanceRole,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sharing {
    users: Vec<String>,
}

pub(crate) fn new_credential() -> Result<Zeroizing<String>> {
    let mut random = Zeroizing::new([0u8; 32]);
    SysRng
        .try_fill_bytes(random.as_mut())
        .map_err(|_| EnrollmentError::Unavailable)?;
    Ok(Zeroizing::new(hex::encode(random.as_ref())))
}

impl EnrollmentClient {
    pub fn new(server: ServerOrigin, identity: ApplicationIdentity) -> Result<Self> {
        let http = Client::builder()
            .https_only(server.0.scheme() == "https")
            .use_rustls_tls()
            .redirect(Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| EnrollmentError::Configuration)?;
        Ok(Self {
            http,
            server,
            identity,
        })
    }

    pub async fn check_pairing_code(&self, code: &str) -> Result<()> {
        if !protocol::is_valid_authorization_code(code) {
            return Err(EnrollmentError::Configuration);
        }
        self.pairing(code).await?;
        Ok(())
    }

    pub(crate) async fn issue_host_activation(
        &self,
        saved: &SavedBinding,
        request: &HostActivationRequest,
    ) -> Result<HostActivation> {
        let response = self
            .http
            .post(self.server.endpoint(protocol::HOST_ACTIVATION_PATH))
            .header(AUTHORIZATION, self.authorization(saved)?)
            .json(request)
            .send()
            .await
            .map_err(|_| EnrollmentError::Unavailable)?;
        let activation: HostActivation = decode(response).await?;
        verify_binding(saved.binding(), &activation.binding)?;
        Ok(activation)
    }

    pub(crate) async fn redeem_host_activation(
        &self,
        saved: &SavedBinding,
        installation_id: Uuid,
        ticket: String,
    ) -> Result<()> {
        let response = self
            .http
            .post(self.server.endpoint(protocol::REDEEM_HOST_ACTIVATION_PATH))
            .json(&RedeemHostActivationRequest {
                installation_id,
                ticket,
                credential: saved.credential().to_owned(),
            })
            .send()
            .await
            .map_err(|_| EnrollmentError::Unavailable)?;
        let binding: Binding = decode(response).await?;
        verify_binding(saved.binding(), &binding)
    }

    pub(crate) async fn sign_in(
        &self,
        installation_id: Uuid,
        username: &str,
        password: &str,
        name: &str,
        previous: Option<&SavedBinding>,
    ) -> Result<SavedBinding> {
        let credential = match previous {
            Some(saved) => Zeroizing::new(saved.credential().to_owned()),
            None => new_credential()?,
        };
        let response = self
            .http
            .post(self.server.endpoint("/device-management/v4/account/enroll"))
            .json(&AccountEnrollment {
                username,
                password,
                installation_id,
                credential: credential.as_str(),
                name,
                role: self.identity.role,
            })
            .send()
            .await
            .map_err(|_| EnrollmentError::Unavailable)?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(EnrollmentError::Unauthorized);
        }
        let binding: Binding = decode(response).await?;
        if binding.installation_id != installation_id {
            return Err(EnrollmentError::BindingMismatch);
        }
        if let Some(previous) = previous {
            verify_binding(previous.binding(), &binding)?;
        }
        SavedBinding::restore(self.server.clone(), binding, credential)
    }

    /// installation_id must come from base::managed_identity in the service's
    /// existing shared installation directory, never a GUI/session-generated ID.
    pub async fn enroll_new<S: BindingStore>(
        &self,
        store: &S,
        installation_id: Uuid,
        authorization_code: &str,
    ) -> Result<Binding> {
        if installation_id.is_nil() || !protocol::is_valid_authorization_code(authorization_code) {
            return Err(EnrollmentError::Configuration);
        }
        if store.load(&self.server).await?.is_some() {
            return Err(EnrollmentError::ExistingBinding);
        }
        let pairing = self.pairing(authorization_code).await?;
        if cfg!(any(target_os = "android", target_os = "ios"))
            && pairing.role != protocol::InstanceRole::Controller
        {
            return Err(EnrollmentError::RoleUnsupported);
        }
        let saved = SavedBinding::restore(
            self.server.clone(),
            Binding {
                manager_id: pairing.manager_id,
                device_id: pairing.device_id,
                installation_id,
            },
            new_credential()?,
        )?;
        store.create(&saved).await?;
        self.submit(store, &saved, authorization_code).await
    }

    /// First action after an ambiguous enrollment result, including a restart.
    /// Failure never deletes the original credential or creates another identity.
    /// Returns the verified saved binding too, so the caller does not reload
    /// and re-validate the same record from disk right after.
    pub async fn recover<S: BindingStore>(&self, store: &S) -> Result<(SavedBinding, Binding)> {
        self.recover_with_mode(store, false)
            .await
            .map(|(saved, binding, _)| (saved, binding))
    }

    pub(crate) async fn recover_with_policy_mode<S: BindingStore>(
        &self,
        store: &S,
    ) -> Result<(SavedBinding, Binding, bool)> {
        self.recover_with_mode(store, self.identity.backend == protocol::Backend::Rustdesk)
            .await
    }

    async fn recover_with_mode<S: BindingStore>(
        &self,
        store: &S,
        select_mode: bool,
    ) -> Result<(SavedBinding, Binding, bool)> {
        let saved = self.load(store).await?;
        let response = self.identity_response(&saved).await?;
        let advertised = select_mode.then(|| advertised_compact_policy(response.headers()));
        let binding = decode(response).await?;
        verify_binding(&saved.binding, &binding)?;
        let compact = advertised.transpose()?.unwrap_or(false);
        store.mark_enrolled(&saved).await?;
        Ok((saved, binding, compact))
    }

    /// Retry only the same saved transaction. Identity recovery always precedes
    /// reusing an authorization code; a mismatched pairing cannot replace it.
    pub async fn retry_enrollment<S: BindingStore>(
        &self,
        store: &S,
        authorization_code: &str,
    ) -> Result<Binding> {
        if !protocol::is_valid_authorization_code(authorization_code) {
            return Err(EnrollmentError::Configuration);
        }
        let saved = self.load(store).await?;
        match self.identity(&saved).await {
            Ok(binding) => {
                verify_binding(&saved.binding, &binding)?;
                store.mark_enrolled(&saved).await?;
                return Ok(binding);
            }
            Err(EnrollmentError::Unauthorized) => {}
            Err(error) => return Err(error),
        }
        let pairing = self.pairing(authorization_code).await?;
        if pairing.manager_id != saved.binding.manager_id
            || pairing.device_id != saved.binding.device_id
        {
            return Err(EnrollmentError::BindingMismatch);
        }
        self.submit(store, &saved, authorization_code).await
    }

    pub async fn unbind(&self, saved: &SavedBinding) -> Result<()> {
        let response = self
            .http
            .post(self.server.endpoint(protocol::UNBIND_PATH))
            .header(AUTHORIZATION, self.authorization(saved)?)
            .send()
            .await
            .map_err(|_| EnrollmentError::Unavailable)?;
        if response.status() == StatusCode::NO_CONTENT
            || (response.status() == StatusCode::UNAUTHORIZED
                && response
                    .headers()
                    .get("x-error-code")
                    .is_some_and(|h| h.as_bytes() == b"unauthorized"))
        {
            Ok(())
        } else {
            Err(EnrollmentError::Rejected)
        }
    }

    pub(crate) async fn sharing(&self, saved: &SavedBinding) -> Result<Vec<String>> {
        let response = self
            .http
            .get(self.server.endpoint(SHARING_PATH))
            .header(AUTHORIZATION, self.authorization(saved)?)
            .send()
            .await
            .map_err(|_| EnrollmentError::Unavailable)?;
        Ok(decode::<Sharing>(response).await?.users)
    }

    pub(crate) async fn set_sharing(
        &self,
        saved: &SavedBinding,
        username: &str,
        allowed: bool,
    ) -> Result<()> {
        if !valid_email(username) {
            return Err(EnrollmentError::Configuration);
        }
        let mut endpoint = self.server.endpoint(SHARING_PATH);
        endpoint
            .path_segments_mut()
            .expect("invariant: validated management origin has path segments")
            .push(username);
        let response = self
            .http
            .put(endpoint)
            .header(AUTHORIZATION, self.authorization(saved)?)
            .json(&serde_json::json!({ "allowed": allowed }))
            .send()
            .await
            .map_err(|_| EnrollmentError::Unavailable)?;
        check_status(&response)?;
        if response.status() != StatusCode::NO_CONTENT {
            return Err(EnrollmentError::Protocol);
        }
        Ok(())
    }

    fn authorization(&self, saved: &SavedBinding) -> Result<HeaderValue> {
        if saved.server() != &self.server {
            return Err(EnrollmentError::BindingMismatch);
        }
        let raw = Zeroizing::new(format!("Bearer {}", saved.credential()));
        let mut header =
            HeaderValue::from_str(raw.as_str()).map_err(|_| EnrollmentError::Configuration)?;
        header.set_sensitive(true);
        Ok(header)
    }

    async fn load<S: BindingStore>(&self, store: &S) -> Result<SavedBinding> {
        let saved = store
            .load(&self.server)
            .await?
            .ok_or(EnrollmentError::MissingBinding)?;
        if saved.server != self.server {
            return Err(EnrollmentError::BindingMismatch);
        }
        Ok(saved)
    }

    async fn pairing(&self, code: &str) -> Result<PairingResponse> {
        let response = self
            .http
            .post(self.server.endpoint(protocol::PAIRING_PATH))
            .json(&PairingRequest {
                authorization_code: Cow::Borrowed(code),
            })
            .send()
            .await
            .map_err(|_| EnrollmentError::Unavailable)?;
        let pairing: PairingResponse = decode(response).await?;
        self.identity.verify(&pairing)?;
        Ok(pairing)
    }

    async fn identity(&self, saved: &SavedBinding) -> Result<Binding> {
        decode(self.identity_response(saved).await?).await
    }

    async fn identity_response(&self, saved: &SavedBinding) -> Result<Response> {
        self.http
            .get(self.server.endpoint(protocol::IDENTITY_PATH))
            .header(AUTHORIZATION, self.authorization(saved)?)
            .send()
            .await
            .map_err(|_| EnrollmentError::Unavailable)
    }

    async fn submit<S: BindingStore>(
        &self,
        store: &S,
        saved: &SavedBinding,
        code: &str,
    ) -> Result<Binding> {
        let response = self
            .http
            .post(self.server.endpoint(protocol::ENROLL_PATH))
            .json(&EnrollmentRequest {
                device_id: saved.binding.device_id,
                installation_id: saved.binding.installation_id,
                token: Cow::Borrowed(code),
                credential: Cow::Borrowed(saved.credential()),
            })
            .send()
            .await
            .map_err(|_| EnrollmentError::Unavailable)?;
        let binding: Binding = decode(response).await?;
        verify_binding(&saved.binding, &binding)?;
        store.mark_enrolled(saved).await?;
        Ok(binding)
    }
}

fn verify_binding(expected: &Binding, actual: &Binding) -> Result<()> {
    if expected == actual {
        Ok(())
    } else {
        Err(EnrollmentError::BindingMismatch)
    }
}

fn advertised_compact_policy(headers: &HeaderMap) -> Result<bool> {
    let values = headers.get_all(MANAGEMENT_SUBPROTOCOL_HEADER);
    let mut values = values.iter();
    let Some(value) = values.next() else {
        return Ok(false);
    };
    if value.as_bytes() != COMPACT_WEBSOCKET_SUBPROTOCOL.as_bytes() || values.next().is_some() {
        return Err(EnrollmentError::Protocol);
    }
    Ok(true)
}

fn check_status(response: &Response) -> Result<()> {
    if response.status() == StatusCode::UNAUTHORIZED
        && response
            .headers()
            .get("x-error-code")
            .is_some_and(|v| v.as_bytes() == b"unauthorized")
    {
        return Err(EnrollmentError::Unauthorized);
    }
    if response.status().is_server_error()
        || response.status() == StatusCode::TOO_MANY_REQUESTS
        || response.status() == StatusCode::REQUEST_TIMEOUT
    {
        return Err(EnrollmentError::Unavailable);
    }
    if !response.status().is_success() {
        return Err(EnrollmentError::Rejected);
    }
    Ok(())
}

async fn decode<T: DeserializeOwned>(mut response: Response) -> Result<T> {
    check_status(&response)?;
    // Do not expose server error bodies, URLs or request objects in errors/logs.
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| EnrollmentError::Unavailable)?
    {
        if bytes.len().saturating_add(chunk.len()) > protocol::MAX_MESSAGE_BYTES {
            return Err(EnrollmentError::Protocol);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| EnrollmentError::Protocol)
}

#[cfg(test)]
mod tests {
    use super::*;
    const TEST_IDENTITY: ApplicationIdentity = ApplicationIdentity {
        backend: protocol::Backend::Rustdesk,
        role: protocol::InstanceRole::Controlled,
    };

    #[tokio::test]
    async fn device_sharing_uses_the_saved_bearer_and_current_origin() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin =
            ServerOrigin::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let binding = Binding {
            manager_id: Uuid::new_v4(),
            device_id: Uuid::new_v4(),
            installation_id: Uuid::new_v4(),
        };
        let saved =
            SavedBinding::restore(origin.clone(), binding, Zeroizing::new("b".repeat(64))).unwrap();
        let other = EnrollmentClient::new(
            ServerOrigin::parse("https://other.example").unwrap(),
            TEST_IDENTITY,
        )
        .unwrap();
        assert_eq!(
            other.sharing(&saved).await,
            Err(EnrollmentError::BindingMismatch)
        );

        let server = tokio::spawn(async move {
            let bearer = format!("Bearer {}", "b".repeat(64));
            let listing = r#"{"users":["viewer@example.test"]}"#;
            for (path, body, status, response) in [
                (
                    format!("GET {SHARING_PATH} HTTP/1.1"),
                    "",
                    "200 OK",
                    listing,
                ),
                (
                    format!("PUT {SHARING_PATH}/viewer@example.test HTTP/1.1"),
                    r#"{"allowed":false}"#,
                    "204 No Content",
                    "",
                ),
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(line.trim_end(), path);
                let mut authenticated = false;
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    if name.eq_ignore_ascii_case("authorization") {
                        authenticated = value.trim() == bearer;
                    }
                }
                assert!(authenticated);
                let mut received = vec![0; body.len()];
                stream.read_exact(&mut received).await.unwrap();
                assert_eq!(received, body.as_bytes());
                stream
                    .write_all(format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    ).as_bytes())
                    .await
                    .unwrap();
            }
        });
        let client = EnrollmentClient::new(origin, TEST_IDENTITY).unwrap();
        assert_eq!(
            client.sharing(&saved).await.unwrap(),
            ["viewer@example.test"]
        );
        client
            .set_sharing(&saved, "viewer@example.test", false)
            .await
            .unwrap();
        server.await.unwrap();
    }

    struct RefusingStore(bool);

    #[async_trait::async_trait]
    impl BindingStore for RefusingStore {
        async fn load(&self, server: &ServerOrigin) -> Result<Option<SavedBinding>> {
            if self.0 {
                return Err(EnrollmentError::Storage);
            }
            SavedBinding::restore(
                server.clone(),
                Binding {
                    manager_id: Uuid::new_v4(),
                    device_id: Uuid::new_v4(),
                    installation_id: Uuid::new_v4(),
                },
                Zeroizing::new("a".repeat(64)),
            )
            .map(Some)
        }
        async fn create(&self, _: &SavedBinding) -> Result<()> {
            panic!("an unreadable or existing binding must never be replaced")
        }
        async fn mark_enrolled(&self, _: &SavedBinding) -> Result<()> {
            panic!("no enrollment should have been attempted")
        }
    }

    #[tokio::test]
    async fn existing_or_unreadable_binding_prevents_network_and_identity_rotation() {
        let client = EnrollmentClient::new(
            ServerOrigin::parse("https://example.invalid").unwrap(),
            TEST_IDENTITY,
        )
        .unwrap();
        for (store, expected) in [
            (RefusingStore(true), EnrollmentError::Storage),
            (RefusingStore(false), EnrollmentError::ExistingBinding),
        ] {
            assert_eq!(
                client
                    .enroll_new(&store, Uuid::new_v4(), &"a".repeat(36))
                    .await,
                Err(expected)
            );
        }
    }

    #[tokio::test]
    async fn temporary_http_failures_remain_recoverable() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        for status in [408, 429, 500, 502, 503, 504] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                assert!(stream.read(&mut [0; 4096]).unwrap() > 0);
                write!(stream, "HTTP/1.1 {status} Temporary failure\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            });
            let response = Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("http://{address}"))
                .send()
                .await
                .unwrap();
            assert_eq!(
                decode::<Binding>(response).await,
                Err(EnrollmentError::Unavailable)
            );
            server.join().unwrap();
        }
    }

    #[test]
    fn server_origin_limits_cleartext_to_loopback_and_private_ip_literals() {
        for value in [
            "http://example.com",
            "http://8.8.8.8:18104",
            "http://0.0.0.0:18104",
            "http://9.255.255.255:18104",
            "http://11.0.0.0:18104",
            "http://172.15.255.255:18104",
            "http://172.32.0.0:18104",
            "http://192.167.255.255:18104",
            "http://192.169.0.0:18104",
            "http://169.254.1.1:18104",
            "http://100.64.0.1:18104",
            "http://[2001:db8::1]:18104",
            "http://[fe80::1]:18104",
            "http://[::ffff:192.168.31.245]:18104",
            "http://192.168.31.245.example.com:18104",
            "http://user:secret@192.168.31.245:18104",
            "http://192.168.31.245:18104/path",
            "http://192.168.31.245:18104/?token=x",
            "http://192.168.31.245:18104/#fragment",
            "http://localhost.example.com:18104",
            "http://user:secret@localhost:18104",
            "http://localhost:18104/path",
            "http://localhost:18104/?token=x",
            "https://user:secret@example.com",
            "https://example.com/path",
            "https://example.com/?token=x",
            "https://example.com/#fragment",
        ] {
            assert_eq!(
                ServerOrigin::parse(value),
                Err(EnrollmentError::Configuration)
            );
            assert!(serde_json::from_value::<ServerOrigin>(serde_json::json!(value)).is_err());
        }
        for host in [
            "localhost",
            "127.0.0.1",
            "[::1]",
            "10.0.0.1",
            "10.255.255.254",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.31.245",
            "[fc00::1]",
            "[fdff::1]",
        ] {
            let server = ServerOrigin::parse(&format!("http://{host}:18104")).unwrap();
            assert_eq!(
                server.connection_url().as_str(),
                format!("ws://{host}:18104/device-management/v4/connect")
            );
        }
        let server = ServerOrigin::parse("https://EXAMPLE.com:443").unwrap();
        assert_eq!(server.as_str(), "https://example.com/");
        let encoded = serde_json::to_value(&server).unwrap();
        assert_eq!(encoded, serde_json::json!("https://example.com/"));
        assert_eq!(
            serde_json::from_value::<ServerOrigin>(encoded).unwrap(),
            server
        );
        assert_eq!(
            server.connection_url().as_str(),
            "wss://example.com/device-management/v4/connect"
        );
    }

    #[tokio::test]
    async fn private_lan_origin_keeps_enrollment_namespace_and_websocket_address() {
        let server = ServerOrigin::parse("http://192.168.31.245:18104").unwrap();
        assert_eq!(server.as_str(), "http://192.168.31.245:18104/");
        assert_eq!(
            server.connection_url().as_str(),
            "ws://192.168.31.245:18104/device-management/v4/connect"
        );
        // Build the real enrollment client/request without depending on a
        // particular LAN interface being present on the test runner.
        let client = EnrollmentClient::new(server.clone(), TEST_IDENTITY).unwrap();
        let request = client
            .http
            .post(client.server.endpoint(protocol::PAIRING_PATH))
            .json(&PairingRequest {
                authorization_code: Cow::Owned("a".repeat(36)),
            })
            .build()
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            format!("http://192.168.31.245:18104{}", protocol::PAIRING_PATH)
        );
        let saved = SavedBinding::restore(
            server,
            Binding {
                manager_id: Uuid::new_v4(),
                device_id: Uuid::new_v4(),
                installation_id: Uuid::new_v4(),
            },
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap();
        assert_eq!(saved.server().as_str(), "http://192.168.31.245:18104/");
        assert!(saved.connection().is_ok());
    }

    #[tokio::test]
    async fn loopback_http_enrollment_reaches_the_local_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let manager_id = Uuid::new_v4();
        let device_id = Uuid::new_v4();
        let server = tokio::spawn(async move {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut request = [0; 4096];
            let length = stream.read(&mut request).await.unwrap();
            assert!(
                String::from_utf8_lossy(&request[..length])
                    .starts_with(&format!("POST {} ", protocol::PAIRING_PATH))
            );
            let body =
                serde_json::json!({"manager_id": manager_id, "device_id": device_id, "role": "controlled", "backend": "rustdesk"}).to_string();
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let client = EnrollmentClient::new(
            ServerOrigin::parse(&format!("http://{address}")).unwrap(),
            TEST_IDENTITY,
        )
        .unwrap();
        let pairing = client.pairing(&"a".repeat(36)).await.unwrap();
        assert_eq!(pairing.manager_id, manager_id);
        assert_eq!(pairing.device_id, device_id);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn account_sign_in_reuses_the_role_scoped_device_credential() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin =
            ServerOrigin::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let binding = Binding {
            manager_id: Uuid::new_v4(),
            device_id: Uuid::new_v4(),
            installation_id: Uuid::new_v4(),
        };
        let expected = binding.clone();
        let previous = SavedBinding::restore(
            origin.clone(),
            binding.clone(),
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("POST /device-management/v4/account/enroll "));
            let mut length = 0;
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                serde_json::json!({
                    "username": "tester1@example.test",
                    "password": "First!9$<>@{}",
                    "installation_id": expected.installation_id,
                    "credential": "a".repeat(64),
                    "name": "Workshop",
                    "role": "controlled"
                })
            );
            let body = serde_json::to_string(&expected).unwrap();
            stream
                .get_mut()
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let saved = EnrollmentClient::new(origin, TEST_IDENTITY)
            .unwrap()
            .sign_in(
                binding.installation_id,
                "tester1@example.test",
                "First!9$<>@{}",
                "Workshop",
                Some(&previous),
            )
            .await
            .unwrap();
        assert_eq!(saved.binding(), &binding);
        assert_eq!(saved.credential(), previous.credential());
        server.await.unwrap();
    }

    async fn serve_identity_once(
        listener: tokio::net::TcpListener,
        status: &'static str,
        headers: String,
        response: Vec<u8>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut request = Vec::new();
        while !request.windows(4).any(|part| part == b"\r\n\r\n") {
            let mut chunk = [0; 512];
            let count = stream.read(&mut chunk).await.unwrap();
            assert!(count > 0 && request.len() + count <= 4096);
            request.extend_from_slice(&chunk[..count]);
        }
        let request = String::from_utf8(request).unwrap();
        assert!(request.starts_with(&format!("GET {} ", protocol::IDENTITY_PATH)));
        assert!(
            request
                .to_ascii_lowercase()
                .contains(&format!("authorization: bearer {}", "a".repeat(64)))
        );
        stream
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                    response.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        stream.write_all(&response).await.unwrap();
    }

    #[tokio::test]
    async fn recovery_returns_the_saved_credential_verified_by_the_server() {
        use crate::{binding_store::FileBindingStore, private_fs::PrivateDirectory};
        let temporary = tempfile::tempdir().unwrap();
        let root = PrivateDirectory::create(temporary.path(), "native").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin =
            ServerOrigin::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let binding = Binding {
            manager_id: Uuid::new_v4(),
            device_id: Uuid::new_v4(),
            installation_id: Uuid::new_v4(),
        };
        let saved = SavedBinding::restore(
            origin.clone(),
            binding.clone(),
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap();
        let store = FileBindingStore::open(root.path(), binding.installation_id).unwrap();
        store.create(&saved).await.unwrap();
        let response = serde_json::to_vec(&binding).unwrap();
        let server = tokio::spawn(serve_identity_once(
            listener,
            "200 OK",
            String::new(),
            response,
        ));
        let (recovered, identity) = EnrollmentClient::new(origin.clone(), TEST_IDENTITY)
            .unwrap()
            .recover(&store)
            .await
            .unwrap();
        assert_eq!(identity, binding);
        assert_eq!(recovered.binding(), &binding);
        assert_eq!(recovered.server(), &origin);
        assert_eq!(recovered.credential(), saved.credential());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn compact_policy_selection_requires_checked_identity_and_exact_advertisement() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct RecoveryStore {
            saved: SavedBinding,
            checked: AtomicBool,
        }

        #[async_trait::async_trait]
        impl BindingStore for RecoveryStore {
            async fn load(&self, _: &ServerOrigin) -> Result<Option<SavedBinding>> {
                Ok(Some(self.saved.clone()))
            }

            async fn create(&self, _: &SavedBinding) -> Result<()> {
                panic!("recovery must not create a new binding");
            }

            async fn mark_enrolled(&self, _: &SavedBinding) -> Result<()> {
                self.checked.store(true, Ordering::Relaxed);
                Ok(())
            }
        }

        let header = |value: &str| format!("{MANAGEMENT_SUBPROTOCOL_HEADER}: {value}\r\n");
        let supported = header(COMPACT_WEBSOCKET_SUBPROTOCOL);
        let unsupported = header("other");
        for (status, headers, matching_binding, backend, expected) in [
            (
                "200 OK",
                String::new(),
                true,
                protocol::Backend::Rustdesk,
                Ok(false),
            ),
            (
                "200 OK",
                supported.clone(),
                true,
                protocol::Backend::Rustdesk,
                Ok(true),
            ),
            (
                "200 OK",
                supported.clone(),
                true,
                protocol::Backend::OneKvm,
                Ok(false),
            ),
            (
                "200 OK",
                unsupported.clone(),
                true,
                protocol::Backend::Rustdesk,
                Err(EnrollmentError::Protocol),
            ),
            (
                "200 OK",
                format!("{supported}{supported}"),
                true,
                protocol::Backend::Rustdesk,
                Err(EnrollmentError::Protocol),
            ),
            (
                "200 OK",
                header(&format!(
                    "{COMPACT_WEBSOCKET_SUBPROTOCOL}, {COMPACT_WEBSOCKET_SUBPROTOCOL}"
                )),
                true,
                protocol::Backend::Rustdesk,
                Err(EnrollmentError::Protocol),
            ),
            (
                "200 OK",
                supported.clone(),
                false,
                protocol::Backend::Rustdesk,
                Err(EnrollmentError::BindingMismatch),
            ),
            (
                "401 Unauthorized",
                format!("{supported}x-error-code: unauthorized\r\n"),
                true,
                protocol::Backend::Rustdesk,
                Err(EnrollmentError::Unauthorized),
            ),
            (
                "401 Unauthorized",
                supported,
                true,
                protocol::Backend::Rustdesk,
                Err(EnrollmentError::Rejected),
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin =
                ServerOrigin::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let binding = Binding {
                manager_id: Uuid::new_v4(),
                device_id: Uuid::new_v4(),
                installation_id: Uuid::new_v4(),
            };
            let mut response_binding = binding.clone();
            if !matching_binding {
                response_binding.installation_id = Uuid::new_v4();
            }
            let store = RecoveryStore {
                saved: SavedBinding::restore(
                    origin.clone(),
                    binding,
                    Zeroizing::new("a".repeat(64)),
                )
                .unwrap(),
                checked: AtomicBool::new(false),
            };
            let response = serde_json::to_vec(&response_binding).unwrap();
            let server = tokio::spawn(serve_identity_once(listener, status, headers, response));
            let application = ApplicationIdentity {
                backend,
                ..TEST_IDENTITY
            };
            let actual = EnrollmentClient::new(origin, application)
                .unwrap()
                .recover_with_policy_mode(&store)
                .await
                .map(|(_, _, compact)| compact);
            assert_eq!(actual, expected);
            assert_eq!(store.checked.load(Ordering::Relaxed), expected.is_ok());
            server.await.unwrap();
        }
    }

    #[test]
    fn saved_identity_rejects_invalid_credentials_and_cross_binding_response() {
        let binding = Binding {
            manager_id: Uuid::new_v4(),
            device_id: Uuid::new_v4(),
            installation_id: Uuid::new_v4(),
        };
        let server = ServerOrigin::parse("https://example.com").unwrap();
        for value in ["a".repeat(63), "A".repeat(64), "g".repeat(64)] {
            assert!(
                SavedBinding::restore(server.clone(), binding.clone(), Zeroizing::new(value))
                    .is_err()
            );
        }
        let saved =
            SavedBinding::restore(server, binding.clone(), Zeroizing::new("a".repeat(64))).unwrap();
        let connection = saved.connection().unwrap();
        let access = connection.access_policy();
        assert!(access.borrow().is_none());
        let mut other = binding.clone();
        other.installation_id = Uuid::new_v4();
        assert_eq!(
            verify_binding(&binding, &other),
            Err(EnrollmentError::BindingMismatch)
        );
    }
}

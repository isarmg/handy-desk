use crate::{
    account::{EMAIL_MAX_BYTES, valid_email, valid_password},
    binding_store::FileBindingStore,
    enrollment::{
        BindingStore, EnrollmentClient, EnrollmentError, SavedBinding, ServerOrigin, new_credential,
    },
    identity::ApplicationIdentity,
    journal::FileJournal,
    private_fs::PrivateDirectory,
    session::{self, SessionPermit, Transcript},
};
use async_trait::async_trait;
use device_management::{
    engine::Executor,
    host::{HostError, RustDeskHost},
    protocol::{
        self, AccessPolicy, Binding, Capabilities, ClientOs, DiagnosticSnapshot, ExecutionMode,
        HostActivation, HostActivationRequest, HostAddress, InstanceRole, SessionKey,
    },
    transport::{AccessObservation, HealthObservation, TransportError},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::{
    sync::{Mutex, watch},
    task::JoinHandle,
    time::Instant,
};
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("protected management storage unavailable")]
    Storage,
    #[error("invalid management input")]
    Invalid,
    #[error("management authorization unavailable")]
    Unavailable,
    #[error("management authorization denied")]
    Denied,
    #[error(transparent)]
    Enrollment(#[from] EnrollmentError),
}
type Result<T> = std::result::Result<T, Error>;

pub const ACCOUNT_EMAIL_REQUIRED: &str = "account_email_required";
#[async_trait]
pub trait NativeHost: RustDeskHost {
    fn identity(&self) -> ApplicationIdentity;
    async fn addresses(&self, configured: &[HostAddress]) -> Vec<HostAddress>;
}
struct Host(Arc<dyn NativeHost>);
#[async_trait]
impl RustDeskHost for Host {
    async fn diagnostics(&self) -> std::result::Result<DiagnosticSnapshot, HostError> {
        self.0.diagnostics().await
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    version: u8,
    server: ServerOrigin,
    #[serde(default)]
    account: Option<String>,
    addresses: Vec<HostAddress>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerView {
    pub binding: Binding,
    pub name: String,
    pub role: InstanceRole,
    pub online: bool,
    pub addresses: Vec<HostAddress>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub configured: bool,
    pub server: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    pub phase: String,
    pub binding: Option<Binding>,
    pub role: Option<InstanceRole>,
    pub addresses: Vec<HostAddress>,
    pub peers: Vec<PeerView>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Target {
    pub permit: SessionPermit,
    pub addresses: Vec<HostAddress>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetAvailability {
    Available,
    ManagementUnavailable,
    Denied,
    Offline,
}

fn peer_availability(
    peer: Option<(bool, &[HostAddress])>,
    require_address: bool,
) -> TargetAvailability {
    match peer {
        Some((true, addresses)) if !require_address || !addresses.is_empty() => {
            TargetAvailability::Available
        }
        Some(_) => TargetAvailability::Offline,
        None => TargetAvailability::Denied,
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Status {},
    SignIn {
        server: String,
        username: String,
        password: String,
        name: String,
        addresses: Vec<HostAddress>,
    },
    Resume {},
    Unbind {},
    SetAddresses {
        addresses: Vec<HostAddress>,
    },
    PrepareHostActivation {
        server: String,
        binding: Binding,
    },
    IssueHostActivation {
        target: HostActivationRequest,
    },
    CompleteHostActivation {
        server: String,
        account: String,
        activation: HostActivation,
        addresses: Vec<HostAddress>,
    },
    HostListenPort {},
    SetHostListenPort {
        port: u16,
    },
    Target {
        device_id: uuid::Uuid,
        direct: bool,
    },
    Prove {
        transcript: Transcript,
        host_proof: String,
    },
    Check {
        permit: SessionPermit,
    },
}
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ManagementRequest(<redacted>)")
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    pub value: Option<serde_json::Value>,
    pub error: Option<String>,
}
impl Reply {
    pub fn error(value: impl ToString) -> Self {
        Self {
            value: None,
            error: Some(value.to_string()),
        }
    }
}
struct Owner {
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}
#[derive(Clone, Copy)]
enum Phase {
    Offline,
    Connecting,
    Revoked,
    Error,
    Unbound,
    AccountEmailRequired,
}

struct RuntimeState {
    settings: Option<Settings>,
    phase: Phase,
    binding: Option<Binding>,
    access: Option<watch::Receiver<Option<AccessObservation>>>,
    owner: Option<Owner>,
}

impl RuntimeState {
    fn phase(&self, online: bool) -> &'static str {
        if online {
            return "online";
        }
        match self.phase {
            Phase::Offline => "offline",
            Phase::Connecting => "connecting",
            Phase::Revoked => "revoked",
            Phase::Error => "error",
            Phase::Unbound => "unbound",
            Phase::AccountEmailRequired => ACCOUNT_EMAIL_REQUIRED,
        }
    }

    fn disconnect(&mut self, phase: Phase) {
        self.access = None;
        self.phase = phase;
    }
}

pub struct NativeManager {
    root: PrivateDirectory,
    store: FileBindingStore,
    installation_id: uuid::Uuid,
    host: Arc<dyn NativeHost>,
    identity: ApplicationIdentity,
    state: RwLock<RuntimeState>,
    gate: Mutex<()>,
    _lock: File,
}
impl NativeManager {
    /// Protected storage for credentials owned by this application installation.
    pub fn private_directory(&self) -> &PrivateDirectory {
        &self.root
    }

    pub fn open(root: PrivateDirectory, host: Arc<dyn NativeHost>) -> Result<Arc<Self>> {
        let identity = host.identity();
        if cfg!(any(target_os = "android", target_os = "ios"))
            && identity.role != InstanceRole::Controller
        {
            return Err(Error::Denied);
        }
        let lock = root.lock(".owner.lock").map_err(storage)?;
        let installation_id = match root.read("installation.uuid", 37).map_err(storage)? {
            Some(bytes) => {
                let text = std::str::from_utf8(&bytes).map_err(storage)?;
                let id = uuid::Uuid::parse_str(text).map_err(storage)?;
                if id.get_version_num() != 4 || id.to_string() != text {
                    return Err(Error::Storage);
                }
                id
            }
            None => {
                let id = uuid::Uuid::new_v4();
                root.write("installation.uuid", id.to_string().as_bytes(), true)
                    .map_err(storage)?;
                id
            }
        };
        let settings: Option<Settings> = root
            .read("active.json", 4096)
            .map_err(storage)?
            .map(|b| serde_json::from_slice(&b).map_err(storage))
            .transpose()?;
        if let Some(s) = &settings {
            if s.version != 1 {
                return Err(Error::Storage);
            }
            protocol::validate_addresses(&s.addresses).map_err(storage)?;
            // A stored account label identifies the binding to sign out of; it is not a login.
            if let Some(label) = &s.account
                && (label.is_empty()
                    || label.len() > EMAIL_MAX_BYTES
                    || !label.bytes().all(|byte| byte.is_ascii_graphic()))
            {
                return Err(Error::Storage);
            }
        }
        let store = FileBindingStore::open(root.path(), installation_id)?;
        Ok(Arc::new(Self {
            root,
            store,
            installation_id,
            host,
            identity,
            state: RwLock::new(RuntimeState {
                settings,
                phase: Phase::Offline,
                binding: None,
                access: None,
                owner: None,
            }),
            gate: Mutex::new(()),
            _lock: lock,
        }))
    }
    pub fn configured(&self) -> bool {
        self.state.read().unwrap().settings.is_some()
    }

    pub fn connection_phase(&self) -> String {
        let state = self.state.read().unwrap();
        let online = state.access.as_ref().is_some_and(|receiver| {
            receiver
                .borrow()
                .as_ref()
                .and_then(AccessObservation::policy)
                .is_some()
        });
        state.phase(online).to_owned()
    }

    pub fn status(&self) -> Status {
        let state = self.state.read().unwrap();
        let (server, account, addresses) = match &state.settings {
            Some(settings) => (
                Some(settings.server.as_str().to_owned()),
                settings.account.clone(),
                settings.addresses.clone(),
            ),
            None => (None, None, Vec::new()),
        };
        let observation = state.access.as_ref().map(|receiver| receiver.borrow());
        let observation = observation.as_ref().and_then(|slot| slot.as_ref());
        let policy = observation.and_then(AccessObservation::policy);
        Status {
            configured: server.is_some(),
            server,
            account,
            phase: state.phase(policy.is_some()).to_owned(),
            binding: state.binding.clone(),
            role: policy.map(|policy| policy.role),
            addresses,
            peers: observation
                .zip(policy)
                .map(|(observation, policy)| {
                    policy
                        .peers
                        .iter()
                        .map(|peer| {
                            let (online, addresses) = observation.peer_status(peer);
                            PeerView {
                                binding: peer.binding.clone(),
                                name: peer.name.clone(),
                                role: peer.role,
                                online,
                                addresses: addresses.to_vec(),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    pub fn target_availability(&self, id: uuid::Uuid) -> TargetAvailability {
        self.availability(id, true)
    }

    /// Check peer reachability within the current policy for an in-progress session.
    pub fn session_availability(&self, id: uuid::Uuid) -> TargetAvailability {
        self.availability(id, false)
    }

    fn availability(&self, id: uuid::Uuid, require_address: bool) -> TargetAvailability {
        match self.with_policy(InstanceRole::Controller, |observation, policy| {
            Ok(peer_availability(
                policy
                    .peers
                    .iter()
                    .find(|peer| peer.binding.device_id == id)
                    .map(|peer| observation.peer_status(peer)),
                require_address,
            ))
        }) {
            Ok(availability) => availability,
            Err(Error::Unavailable) => TargetAvailability::ManagementUnavailable,
            Err(_) => TargetAvailability::Denied,
        }
    }

    pub fn target(&self, id: uuid::Uuid, require_address: bool) -> Result<Target> {
        self.with_policy(InstanceRole::Controller, |observation, policy| {
            let peer = policy
                .peers
                .iter()
                .find(|peer| peer.binding.device_id == id)
                .ok_or(Error::Denied)?;
            let status = observation.peer_status(peer);
            if peer_availability(Some(status), require_address) != TargetAvailability::Available {
                return Err(Error::Denied);
            }
            Ok(Target {
                permit: SessionPermit {
                    controller: policy.binding.clone(),
                    controlled: peer.binding.clone(),
                    epoch: session::epoch(&peer.session_key),
                },
                addresses: status.1.to_vec(),
            })
        })
    }

    pub fn permit_to(&self, binding: &Binding) -> Result<SessionPermit> {
        self.with_policy(InstanceRole::Controller, |observation, policy| {
            let peer = policy
                .peers
                .iter()
                .find(|peer| peer.binding == *binding && observation.peer_status(peer).0)
                .ok_or(Error::Denied)?;
            Ok(SessionPermit {
                controller: policy.binding.clone(),
                controlled: peer.binding.clone(),
                epoch: session::epoch(&peer.session_key),
            })
        })
    }

    pub fn grant(&self, permit: &SessionPermit, role: InstanceRole) -> Result<SessionKey> {
        self.with_grant(permit, role, SessionKey::clone)
    }

    pub fn permits(&self, permit: &SessionPermit, role: InstanceRole) -> bool {
        self.with_grant(permit, role, |_| ()).is_ok()
    }

    fn with_grant<T>(
        &self,
        permit: &SessionPermit,
        role: InstanceRole,
        use_key: impl FnOnce(&SessionKey) -> T,
    ) -> Result<T> {
        if cfg!(any(target_os = "android", target_os = "ios")) && role != InstanceRole::Controller {
            return Err(Error::Denied);
        }
        self.with_policy(role, |observation, policy| {
            let (own, other) = if role == InstanceRole::Controller {
                (&permit.controller, &permit.controlled)
            } else {
                (&permit.controlled, &permit.controller)
            };
            if policy.binding != *own {
                return Err(Error::Denied);
            }
            let peer = policy
                .peers
                .iter()
                .find(|peer| peer.binding == *other && observation.peer_status(peer).0)
                .ok_or(Error::Denied)?;
            if !session::matches_epoch(&peer.session_key, &permit.epoch) {
                return Err(Error::Denied);
            }
            Ok(use_key(&peer.session_key))
        })
    }

    fn with_policy<T>(
        &self,
        role: InstanceRole,
        use_policy: impl FnOnce(&AccessObservation, &AccessPolicy) -> Result<T>,
    ) -> Result<T> {
        let state = self.state.read().unwrap();
        let observation = state.access.as_ref().ok_or(Error::Unavailable)?.borrow();
        let observation = observation.as_ref().ok_or(Error::Unavailable)?;
        let policy = observation.policy().ok_or(Error::Unavailable)?;
        if role != self.identity.role || policy.role != role {
            return Err(Error::Denied);
        }
        use_policy(observation, policy)
    }

    pub async fn handle(self: &Arc<Self>, request: Request) -> Reply {
        let result: Result<serde_json::Value> = async {
            Ok(match request {
                Request::Status {} => serde_json::to_value(self.status()).map_err(storage)?,
                Request::Target { device_id, direct } => {
                    serde_json::to_value(self.target(device_id, !direct)?).map_err(storage)?
                }
                Request::Check { permit } => {
                    serde_json::json!(self.permits(&permit, InstanceRole::Controller))
                }
                Request::Prove {
                    transcript,
                    host_proof,
                } => {
                    let key = self.grant(&transcript.permit, InstanceRole::Controller)?;
                    transcript
                        .verify(&key, true, &host_proof)
                        .map_err(|_| Error::Denied)?;
                    serde_json::json!(transcript.proof(&key, false).map_err(|_| Error::Denied)?)
                }
                Request::SignIn {
                    server,
                    username,
                    password,
                    name,
                    addresses,
                } => {
                    self.sign_in(&server, &username, password, &name, addresses)
                        .await?;
                    serde_json::to_value(self.status()).map_err(storage)?
                }
                Request::Resume {} => {
                    self.resume().await?;
                    serde_json::to_value(self.status()).map_err(storage)?
                }
                Request::SetAddresses { addresses } => {
                    self.set_addresses(addresses).await?;
                    serde_json::to_value(self.status()).map_err(storage)?
                }
                Request::PrepareHostActivation { server, binding } => {
                    serde_json::to_value(self.prepare_host_activation(&server, binding).await?)
                        .map_err(storage)?
                }
                Request::IssueHostActivation { target } => {
                    serde_json::to_value(self.issue_host_activation(target).await?)
                        .map_err(storage)?
                }
                Request::CompleteHostActivation {
                    server,
                    account,
                    activation,
                    addresses,
                } => {
                    self.complete_host_activation(&server, account, activation, addresses)
                        .await?;
                    serde_json::to_value(self.status()).map_err(storage)?
                }
                Request::HostListenPort {} | Request::SetHostListenPort { .. } => {
                    return Err(Error::Denied);
                }
                Request::Unbind {} => {
                    self.unbind().await?;
                    serde_json::to_value(self.status()).map_err(storage)?
                }
            })
        }
        .await;
        match result {
            Ok(value) => Reply {
                value: Some(value),
                error: None,
            },
            Err(error) => Reply::error(error),
        }
    }
    async fn persist_settings(&self, settings: Option<&Settings>) -> Result<()> {
        let root = self.root.clone();
        let data = settings
            .map(serde_json::to_vec)
            .transpose()
            .map_err(storage)?;
        tokio::task::spawn_blocking(move || match data {
            Some(bytes) => root.write("active.json", &bytes, false),
            None => root.remove("active.json"),
        })
        .await
        .map_err(storage)?
        .map_err(storage)
    }

    async fn stop_owner(&self) -> Result<()> {
        let owner = {
            let mut state = self.state.write().unwrap();
            let owner = state.owner.take();
            if let Some(owner) = &owner {
                owner.shutdown.send_replace(true);
            }
            state.disconnect(Phase::Offline);
            owner
        };
        if let Some(owner) = owner {
            owner.task.await.map_err(storage)?;
        }
        Ok(())
    }

    pub async fn shutdown(&self) -> Result<()> {
        let _guard = self.gate.lock().await;
        self.stop_owner().await
    }
    pub async fn sign_in(
        self: &Arc<Self>,
        server: &str,
        username: &str,
        password: String,
        name: &str,
        addresses: Vec<HostAddress>,
    ) -> Result<()> {
        let password = zeroize::Zeroizing::new(password);
        if self.identity.role != InstanceRole::Controller {
            return Err(Error::Denied);
        }
        let origin = ServerOrigin::parse(server)?;
        let name = name.trim();
        protocol::validate_addresses(&addresses).map_err(|_| Error::Invalid)?;
        if !valid_email(username)
            || !valid_password(&password)
            || !(1..=32).contains(&name.chars().count())
            || name.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let _guard = self.gate.lock().await;
        if self
            .state
            .read()
            .unwrap()
            .settings
            .as_ref()
            .is_some_and(|s| s.server != origin || s.account.as_deref() != Some(username))
        {
            return Err(Error::Denied);
        }
        let previous = self.store.load(&origin).await?;
        let client = EnrollmentClient::new(origin.clone(), self.identity)?;
        let saved = client
            .sign_in(
                self.installation_id,
                username,
                &password,
                name,
                previous.as_ref(),
            )
            .await?;
        if previous.is_none() {
            self.store.create(&saved).await?;
        }
        self.store.mark_enrolled(&saved).await?;
        let settings = Settings {
            version: 1,
            server: origin,
            account: Some(username.to_owned()),
            addresses,
        };
        self.stop_owner().await?;
        self.persist_settings(Some(&settings)).await?;
        self.start_owner(Some((settings, saved.binding().clone())));
        Ok(())
    }

    async fn prepare_host_activation(
        &self,
        server: &str,
        binding: Binding,
    ) -> Result<HostActivationRequest> {
        if self.identity.role != InstanceRole::Controlled {
            return Err(Error::Denied);
        }
        let origin = ServerOrigin::parse(server)?;
        let _guard = self.gate.lock().await;
        if self
            .state
            .read()
            .unwrap()
            .settings
            .as_ref()
            .is_some_and(|s| s.server != origin)
        {
            return Err(Error::Denied);
        }
        let saved = if let Some(saved) = self.store.load(&origin).await? {
            saved
        } else {
            let saved = SavedBinding::restore(origin, binding, new_credential()?)?;
            self.store.create_host_scope(&saved).await?;
            saved
        };
        Ok(HostActivationRequest {
            installation_id: self.installation_id,
            credential_sha256: hex::encode(Sha256::digest(saved.credential().as_bytes())),
        })
    }

    async fn issue_host_activation(&self, target: HostActivationRequest) -> Result<HostActivation> {
        if self.identity.role != InstanceRole::Controller {
            return Err(Error::Denied);
        }
        let _guard = self.gate.lock().await;
        let origin = self
            .state
            .read()
            .unwrap()
            .settings
            .as_ref()
            .filter(|s| s.account.is_some())
            .map(|s| s.server.clone())
            .ok_or(Error::Denied)?;
        let saved = self.store.load(&origin).await?.ok_or(Error::Denied)?;
        let client = EnrollmentClient::new(origin, self.identity)?;
        Ok(client.issue_host_activation(&saved, &target).await?)
    }

    async fn complete_host_activation(
        self: &Arc<Self>,
        server: &str,
        account: String,
        activation: HostActivation,
        addresses: Vec<HostAddress>,
    ) -> Result<()> {
        if self.identity.role != InstanceRole::Controlled || !valid_email(&account) {
            return Err(Error::Denied);
        }
        protocol::validate_addresses(&addresses).map_err(|_| Error::Invalid)?;
        let origin = ServerOrigin::parse(server)?;
        let _guard = self.gate.lock().await;
        if self
            .state
            .read()
            .unwrap()
            .settings
            .as_ref()
            .is_some_and(|s| s.server != origin || s.account.as_deref() != Some(account.as_str()))
        {
            return Err(Error::Denied);
        }
        let previous = self.store.load(&origin).await?.ok_or(Error::Denied)?;
        let saved = SavedBinding::restore(
            origin.clone(),
            activation.binding,
            Zeroizing::new(previous.credential().to_owned()),
        )?;
        let client = EnrollmentClient::new(origin.clone(), self.identity)?;
        client
            .redeem_host_activation(&saved, self.installation_id, activation.ticket)
            .await?;
        let settings = Settings {
            version: 1,
            server: origin,
            account: Some(account),
            addresses,
        };
        self.store.mark_host_enrolled(&previous, &saved).await?;
        self.stop_owner().await?;
        self.persist_settings(Some(&settings)).await?;
        self.start_owner(Some((settings, saved.binding().clone())));
        Ok(())
    }
    pub async fn enroll(
        self: &Arc<Self>,
        server: &str,
        code: &str,
        addresses: Vec<HostAddress>,
    ) -> Result<()> {
        let origin = ServerOrigin::parse(server)?;
        protocol::validate_addresses(&addresses).map_err(|_| Error::Invalid)?;
        if !protocol::is_valid_authorization_code(code) {
            return Err(Error::Invalid);
        }
        let _guard = self.gate.lock().await;
        if self
            .state
            .read()
            .unwrap()
            .settings
            .as_ref()
            .is_some_and(|s| s.server != origin || s.account.is_some())
        {
            return Err(Error::Denied);
        }
        self.stop_owner().await?;
        let settings = Settings {
            version: 1,
            server: origin.clone(),
            account: None,
            addresses,
        };
        self.persist_settings(Some(&settings)).await?;
        // A failed enrollment still needs the origin to retry its pending credential.
        self.state.write().unwrap().settings = Some(settings);
        let client = EnrollmentClient::new(origin.clone(), self.identity)?;
        let binding = if self.store.load(&origin).await?.is_some() {
            client.retry_enrollment(&self.store, code).await?
        } else {
            client
                .enroll_new(&self.store, self.installation_id, code)
                .await?
        };
        self.state.write().unwrap().binding = Some(binding);
        self.start_owner(None);
        Ok(())
    }
    pub async fn resume(self: &Arc<Self>) -> Result<()> {
        let _guard = self.gate.lock().await;
        self.stop_owner().await?;
        if self
            .state
            .read()
            .unwrap()
            .settings
            .as_ref()
            .and_then(|settings| settings.account.as_deref())
            .is_some_and(|label| !valid_email(label))
        {
            self.state.write().unwrap().phase = Phase::AccountEmailRequired;
        } else if self.configured() {
            self.start_owner(None);
        }
        Ok(())
    }
    pub async fn set_addresses(&self, addresses: Vec<HostAddress>) -> Result<()> {
        protocol::validate_addresses(&addresses).map_err(|_| Error::Invalid)?;
        let _guard = self.gate.lock().await;
        let mut settings = self
            .state
            .read()
            .unwrap()
            .settings
            .clone()
            .ok_or(Error::Denied)?;
        settings.addresses = addresses;
        self.persist_settings(Some(&settings)).await?;
        self.state.write().unwrap().settings = Some(settings);
        Ok(())
    }
    pub async fn sharing(&self) -> Result<Vec<String>> {
        let (client, saved) = self.sharing_binding().await?;
        let users = client.sharing(&saved).await?;
        self.check_sharing_binding(&saved)?;
        Ok(users)
    }

    pub async fn set_sharing(&self, username: &str, allowed: bool) -> Result<Vec<String>> {
        let (client, saved) = self.sharing_binding().await?;
        client.set_sharing(&saved, username, allowed).await?;
        self.check_sharing_binding(&saved)?;
        let users = client.sharing(&saved).await?;
        self.check_sharing_binding(&saved)?;
        Ok(users)
    }

    async fn sharing_binding(&self) -> Result<(EnrollmentClient, SavedBinding)> {
        if self.identity.role != InstanceRole::Controlled {
            return Err(Error::Denied);
        }
        let origin = self
            .state
            .read()
            .unwrap()
            .settings
            .as_ref()
            .map(|settings| settings.server.clone())
            .ok_or(Error::Denied)?;
        let saved = self.store.load(&origin).await?.ok_or(Error::Denied)?;
        self.check_sharing_binding(&saved)?;
        let client = EnrollmentClient::new(origin, self.identity)?;
        Ok((client, saved))
    }

    fn check_sharing_binding(&self, saved: &SavedBinding) -> Result<()> {
        let state = self.state.read().unwrap();
        if state
            .settings
            .as_ref()
            .is_some_and(|settings| &settings.server == saved.server())
            && state.binding.as_ref() == Some(saved.binding())
        {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }

    pub async fn unbind(&self) -> Result<()> {
        self.clear_binding(true).await
    }

    pub async fn forget_local_binding(&self) -> Result<()> {
        self.clear_binding(false).await
    }

    async fn clear_binding(&self, revoke_on_server: bool) -> Result<()> {
        let _guard = self.gate.lock().await;
        self.stop_owner().await?;
        let origin = self
            .state
            .read()
            .unwrap()
            .settings
            .as_ref()
            .map(|settings| settings.server.clone());
        if let Some(origin) = origin {
            if revoke_on_server && let Some(saved) = self.store.load(&origin).await? {
                EnrollmentClient::new(origin.clone(), self.identity)?
                    .unbind(&saved)
                    .await?;
            }
            self.store.forget(&origin).await?;
        } else if revoke_on_server {
            return Ok(());
        }
        self.persist_settings(None).await?;
        let mut state = self.state.write().unwrap();
        state.settings = None;
        state.binding = None;
        state.phase = Phase::Unbound;
        Ok(())
    }

    fn start_owner(self: &Arc<Self>, binding: Option<(Settings, Binding)>) {
        let mut state = self.state.write().unwrap();
        if let Some((settings, binding)) = binding {
            state.settings = Some(settings);
            state.binding = Some(binding);
        }
        state.phase = Phase::Connecting;
        let (shutdown, receiver) = watch::channel(false);
        let this = self.clone();
        let task = tokio::spawn(async move {
            this.run_owner(receiver).await;
        });
        state.owner = Some(Owner { shutdown, task });
    }

    async fn run_owner(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        let result = self.run(&mut shutdown).await;
        let mut state = self.state.write().unwrap();
        let phase = if *shutdown.borrow() {
            Phase::Offline
        } else {
            match result {
                Ok(()) => Phase::Offline,
                Err(Error::Enrollment(EnrollmentError::Unauthorized)) => Phase::Revoked,
                Err(_) => Phase::Error,
            }
        };
        state.disconnect(phase);
    }
    async fn run(self: &Arc<Self>, shutdown: &mut watch::Receiver<bool>) -> Result<()> {
        let origin = self
            .state
            .read()
            .unwrap()
            .settings
            .as_ref()
            .map(|s| s.server.clone())
            .ok_or(Error::Denied)?;
        let client = EnrollmentClient::new(origin, self.identity)?;
        let (saved, binding, compact) = loop {
            let recovered = tokio::select! {
                _=shutdown.changed()=>return Ok(()),
                value=client.recover_with_policy_mode(&self.store)=>value
            };
            match recovered {
                Ok(value) => break value,
                Err(EnrollmentError::Unavailable) => {}
                Err(e) => return Err(e.into()),
            }
            tokio::select! {_=shutdown.changed()=>return Ok(()),_=tokio::time::sleep(Duration::from_secs(5))=>{}}
        };
        let connection = saved.connection()?;
        let connection = if compact {
            connection.with_compact_policy()
        } else {
            connection
        };
        {
            let mut state = self.state.write().unwrap();
            if *shutdown.borrow() {
                return Ok(());
            }
            state.binding = Some(binding);
            state.access = Some(connection.access_policy());
        }
        let root = self.root.clone();
        let binding = saved.binding().clone();
        let journal = tokio::task::spawn_blocking(move || FileJournal::open(&root, &binding))
            .await
            .map_err(storage)?
            .map_err(storage)?;
        let caps = capabilities(self.identity)?;
        let executor = Arc::new(Executor::new_with_capabilities(
            saved.binding().clone(),
            caps.clone(),
            Host(self.host.clone()),
            journal,
        ));
        let (sender, health) = watch::channel(HealthObservation::default());
        let sampler = async {
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            loop {
                tick.tick().await;
                let configured = self
                    .state
                    .read()
                    .unwrap()
                    .settings
                    .as_ref()
                    .map(|s| s.addresses.clone())
                    .unwrap_or_default();
                let diagnostics = self.host.diagnostics().await.ok();
                let addresses = self.host.addresses(&configured).await;
                sender.send_replace(HealthObservation {
                    diagnostics,
                    addresses,
                    observed_at: Some(Instant::now()),
                });
            }
        };
        tokio::select! {result=connection.run(saved.binding().clone(),caps,executor,health,shutdown.clone())=>match result{Ok(())=>Ok(()),Err(TransportError::Revoked)=>Err(EnrollmentError::Unauthorized.into()),Err(_)=>Err(Error::Unavailable)},_=sampler=>Err(Error::Unavailable)}
    }
}
fn capabilities(identity: ApplicationIdentity) -> Result<Capabilities> {
    let os = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        ClientOs::LinuxX86_64
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        ClientOs::LinuxAarch64
    } else if cfg!(all(target_os = "linux", target_arch = "arm")) {
        ClientOs::LinuxArmv7
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        ClientOs::WindowsX86_64
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        ClientOs::MacosAarch64
    } else if cfg!(all(target_os = "ios", target_arch = "aarch64")) {
        ClientOs::IosAarch64
    } else if cfg!(all(target_os = "android", target_arch = "aarch64")) {
        ClientOs::AndroidAarch64
    } else {
        return Err(Error::Unavailable);
    };
    Ok(Capabilities {
        protocol: protocol::PROTOCOL.into(),
        client_version: env!("CARGO_PKG_VERSION").into(),
        os,
        backend: identity.backend,
        role: identity.role,
        execution_mode: ExecutionMode::Embedded,
        diagnostics: true,
    })
}
fn storage<T>(_: T) -> Error {
    Error::Storage
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrollment::SavedBinding;
    use device_management::protocol::Backend;

    struct UnavailableHost(InstanceRole);

    impl UnavailableHost {
        const CONTROLLER: Self = Self(InstanceRole::Controller);
    }

    #[async_trait]
    impl RustDeskHost for UnavailableHost {
        async fn diagnostics(&self) -> std::result::Result<DiagnosticSnapshot, HostError> {
            Err(HostError)
        }
    }
    #[async_trait]
    impl NativeHost for UnavailableHost {
        fn identity(&self) -> ApplicationIdentity {
            ApplicationIdentity {
                backend: Backend::Rustdesk,
                role: self.0,
            }
        }
        async fn addresses(&self, _: &[HostAddress]) -> Vec<HostAddress> {
            Vec::new()
        }
    }

    #[test]
    fn a_withdrawn_address_only_blocks_a_new_connection() {
        assert_eq!(
            peer_availability(Some((true, &[])), true),
            TargetAvailability::Offline
        );
        assert_eq!(
            peer_availability(Some((true, &[])), false),
            TargetAvailability::Available
        );
        assert_eq!(
            peer_availability(Some((false, &[])), false),
            TargetAvailability::Offline
        );
        assert_eq!(peer_availability(None, false), TargetAvailability::Denied);
    }

    #[test]
    fn stored_server_strings_are_parsed_before_use() {
        let temporary = tempfile::tempdir().unwrap();
        let root = PrivateDirectory::create(temporary.path(), "native").unwrap();
        for (server, valid) in [
            ("https://EXAMPLE.com:443", true),
            ("http://example.com", false),
            ("https://example.com/path", false),
        ] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "version": 1, "server": server, "account": "local.account",
                "addresses": [{"host": "device.example", "port": 21118}]
            }))
            .unwrap();
            root.write("active.json", &bytes, false).unwrap();
            let result = NativeManager::open(root.clone(), Arc::new(UnavailableHost::CONTROLLER));
            if valid {
                let status = serde_json::to_value(result.unwrap().status()).unwrap();
                assert_eq!(status["server"], "https://example.com/");
                assert_eq!(status["account"], "local.account");
                assert_eq!(
                    status["addresses"],
                    serde_json::json!([
                        {"host": "device.example", "port": 21118}
                    ])
                );
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[tokio::test]
    async fn host_reactivation_preserves_its_credential_until_the_server_confirms_the_binding() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let temporary = tempfile::tempdir().unwrap();
        let root = PrivateDirectory::create(temporary.path(), "native").unwrap();
        let manager = NativeManager::open(
            root.clone(),
            Arc::new(UnavailableHost(InstanceRole::Controlled)),
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin =
            ServerOrigin::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let old_binding = Binding {
            manager_id: uuid::Uuid::new_v4(),
            device_id: uuid::Uuid::new_v4(),
            installation_id: uuid::Uuid::new_v4(),
        };
        let binding = Binding {
            device_id: uuid::Uuid::new_v4(),
            ..old_binding.clone()
        };
        let credential = "a".repeat(64);
        let previous = SavedBinding::restore(
            origin.clone(),
            old_binding.clone(),
            Zeroizing::new(credential.clone()),
        )
        .unwrap();
        manager.store.create_host_scope(&previous).await.unwrap();
        manager.store.mark_enrolled(&previous).await.unwrap();

        let reply = manager
            .handle(Request::PrepareHostActivation {
                server: origin.as_str().into(),
                binding: binding.clone(),
            })
            .await;
        assert!(reply.error.is_none(), "{:?}", reply.error);
        let target: HostActivationRequest = serde_json::from_value(reply.value.unwrap()).unwrap();
        assert_eq!(target.installation_id, manager.installation_id);
        assert_eq!(
            target.credential_sha256,
            hex::encode(Sha256::digest(&credential))
        );

        let server = tokio::spawn({
            let confirmed = serde_json::to_string(&binding).unwrap();
            let unexpected = serde_json::to_string(&old_binding).unwrap();
            let credential = credential.clone();
            async move {
                for (status, body) in [
                    ("409 Conflict", ""),
                    ("200 OK", unexpected.as_str()),
                    ("200 OK", confirmed.as_str()),
                ] {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut stream = BufReader::new(stream);
                    let mut request = String::new();
                    stream.read_line(&mut request).await.unwrap();
                    assert!(
                        request.starts_with(&format!(
                            "POST {} ",
                            protocol::REDEEM_HOST_ACTIVATION_PATH
                        ))
                    );
                    let mut length = None;
                    loop {
                        request.clear();
                        assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
                        if request == "\r\n" {
                            break;
                        }
                        let (name, value) = request.split_once(':').unwrap();
                        if name.eq_ignore_ascii_case("content-length") {
                            length = Some(value.trim().parse().unwrap());
                        }
                    }
                    let mut received = vec![0; length.unwrap()];
                    stream.read_exact(&mut received).await.unwrap();
                    let received: protocol::RedeemHostActivationRequest =
                        serde_json::from_slice(&received).unwrap();
                    assert_eq!(received.credential, credential);
                    assert_eq!(received.installation_id, target.installation_id);
                    assert_eq!(received.ticket, "activation-ticket");
                    stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                }
            }
        });
        for error in [
            Some(EnrollmentError::Rejected),
            Some(EnrollmentError::BindingMismatch),
            None,
        ] {
            let reply = manager
                .handle(Request::CompleteHostActivation {
                    server: origin.as_str().into(),
                    account: "owner@example.test".into(),
                    activation: HostActivation {
                        ticket: "activation-ticket".into(),
                        binding: binding.clone(),
                    },
                    addresses: Vec::new(),
                })
                .await;
            assert_eq!(reply.error, error.map(|err| err.to_string()));
            assert_eq!(reply.value.is_some(), error.is_none());
            let retained = manager.store.load(&origin).await.unwrap().unwrap();
            assert_eq!(retained.credential(), credential);
            assert_eq!(
                retained.binding(),
                if error.is_some() {
                    &old_binding
                } else {
                    &binding
                }
            );
            assert_eq!(manager.configured(), error.is_none());
        }
        server.await.unwrap();
        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn owner_is_exclusive_and_recovers_pending_identity_without_exposing_secrets() {
        let temporary = tempfile::tempdir().unwrap();
        let root = PrivateDirectory::create(temporary.path(), "native").unwrap();
        let manager =
            NativeManager::open(root.clone(), Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        assert!(NativeManager::open(root.clone(), Arc::new(UnavailableHost::CONTROLLER)).is_err());
        assert!(!manager.status().configured);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin =
            ServerOrigin::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let binding = Binding {
            manager_id: uuid::Uuid::new_v4(),
            device_id: uuid::Uuid::new_v4(),
            installation_id: manager.installation_id,
        };
        let saved = SavedBinding::restore(
            origin.clone(),
            binding.clone(),
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap();
        manager.store.create(&saved).await.unwrap();
        manager
            .persist_settings(Some(&Settings {
                version: 1,
                server: origin.clone(),
                account: None,
                addresses: Vec::new(),
            }))
            .await
            .unwrap();
        drop(manager);
        let manager =
            NativeManager::open(root.clone(), Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        assert_eq!(manager.installation_id, binding.installation_id);
        assert_eq!(
            manager
                .store
                .load(&origin)
                .await
                .unwrap()
                .unwrap()
                .binding(),
            &binding
        );
        let status = serde_json::to_string(&manager.status()).unwrap();
        assert!(manager.status().configured && manager.status().peers.is_empty());
        assert_eq!(
            manager.target_availability(binding.device_id),
            TargetAvailability::ManagementUnavailable
        );
        assert!(manager.target(binding.device_id, true).is_err());
        assert!(!status.contains(&"a".repeat(64)) && !status.contains("session_key"));
        assert_eq!(
            format!(
                "{:?}",
                Request::SignIn {
                    server: origin.as_str().into(),
                    username: "name@example.test".into(),
                    password: "secret".into(),
                    name: "Device".into(),
                    addresses: Vec::new(),
                }
            ),
            "ManagementRequest(<redacted>)"
        );
        manager.resume().await.unwrap();
        let (pending, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .expect("identity check must start")
            .unwrap();
        assert_eq!(manager.status().phase, "connecting");
        tokio::time::timeout(Duration::from_secs(5), manager.shutdown())
            .await
            .expect("shutdown must cancel a pending identity check")
            .unwrap();
        drop(pending);
        assert_eq!(manager.status().phase, "offline");
        drop(manager);
        root.write("active.json", b"corrupt", false).unwrap();
        assert!(NativeManager::open(root, Arc::new(UnavailableHost::CONTROLLER)).is_err());
    }

    #[test]
    fn management_ipc_rejects_requests_outside_its_account_and_session_scope() {
        for request in [
            serde_json::json!({
                "type": "enroll",
                "server": "https://manager.example",
                "authorization_code": "a".repeat(36),
                "addresses": [],
            }),
            serde_json::json!({"type": "check"}),
            serde_json::json!({"type": "check", "permit": null}),
            serde_json::json!({
                "type": "virtual_displays", "operation": "configure", "configuration": null
            }),
        ] {
            assert!(serde_json::from_value::<Request>(request).is_err());
        }
    }

    #[tokio::test]
    async fn non_email_binding_can_be_inspected_and_signed_out_but_never_resumes() {
        let temporary = tempfile::tempdir().unwrap();
        let root = PrivateDirectory::create(temporary.path(), "native").unwrap();
        let manager =
            NativeManager::open(root.clone(), Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        let id = manager.installation_id;
        let label = "old.user";
        let origin = ServerOrigin::parse("https://example.invalid").unwrap();
        let binding = Binding {
            manager_id: uuid::Uuid::new_v4(),
            device_id: uuid::Uuid::new_v4(),
            installation_id: id,
        };
        let saved = SavedBinding::restore(
            origin.clone(),
            binding.clone(),
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap();
        manager.store.create(&saved).await.unwrap();
        manager
            .persist_settings(Some(&Settings {
                version: 1,
                server: origin.clone(),
                account: Some(label.into()),
                addresses: vec![],
            }))
            .await
            .unwrap();
        drop(manager);

        let manager = NativeManager::open(root, Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        manager.resume().await.unwrap();
        let status = manager.status();
        assert_eq!(status.account.as_deref(), Some(label));
        assert_eq!(status.phase, ACCOUNT_EMAIL_REQUIRED);
        assert!(status.configured && status.peers.is_empty());
        let retained = manager.store.load(&origin).await.unwrap().unwrap();
        assert_eq!(retained.binding(), &binding);
        assert_eq!(retained.credential(), saved.credential());
        assert!(matches!(
            manager
                .sign_in(
                    origin.as_str(),
                    label,
                    "password1234".into(),
                    "本机",
                    vec![]
                )
                .await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            manager
                .sign_in(
                    origin.as_str(),
                    "new@example.test",
                    "password1234".into(),
                    "本机",
                    vec![]
                )
                .await,
            Err(Error::Denied)
        ));
        manager.forget_local_binding().await.unwrap();
        assert!(!manager.configured());
        assert_eq!(manager.installation_id, id);
    }

    #[tokio::test]
    async fn local_forget_removes_only_current_binding_and_preserves_installation() {
        let temporary = tempfile::tempdir().unwrap();
        let root = PrivateDirectory::create(temporary.path(), "native").unwrap();
        let manager =
            NativeManager::open(root.clone(), Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        let installation = manager.installation_id;
        let current = ServerOrigin::parse("https://offline.invalid").unwrap();
        let other = ServerOrigin::parse("https://other.invalid").unwrap();
        for (origin, credential) in [(&current, "a"), (&other, "b")] {
            let saved = SavedBinding::restore(
                origin.clone(),
                Binding {
                    manager_id: uuid::Uuid::new_v4(),
                    device_id: uuid::Uuid::new_v4(),
                    installation_id: installation,
                },
                Zeroizing::new(credential.repeat(64)),
            )
            .unwrap();
            manager.store.create(&saved).await.unwrap();
        }
        manager
            .persist_settings(Some(&Settings {
                version: 1,
                server: current.clone(),
                account: None,
                addresses: Vec::new(),
            }))
            .await
            .unwrap();
        drop(manager);
        let manager =
            NativeManager::open(root.clone(), Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        assert!(manager.configured());
        tokio::time::timeout(Duration::from_secs(5), manager.forget_local_binding())
            .await
            .unwrap()
            .unwrap();
        let status = manager.status();
        assert!(!status.configured && status.binding.is_none() && status.peers.is_empty());
        assert_eq!(status.phase, "unbound");
        assert!(manager.store.load(&current).await.unwrap().is_none());
        let retained = manager.store.load(&other).await.unwrap().unwrap();
        assert_eq!(retained.credential(), "b".repeat(64));
        manager.forget_local_binding().await.unwrap();
        drop(manager);
        let reopened = NativeManager::open(root, Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        assert_eq!(reopened.installation_id, installation);
        assert!(!reopened.configured());
        assert_eq!(
            reopened.target_availability(retained.binding().device_id),
            TargetAvailability::ManagementUnavailable
        );
        assert!(reopened.target(retained.binding().device_id, true).is_err());
        assert_eq!(
            reopened
                .store
                .load(&other)
                .await
                .unwrap()
                .unwrap()
                .binding(),
            retained.binding()
        );
    }
    #[tokio::test]
    async fn failed_remote_sign_out_preserves_credentials_for_a_retry() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let temporary = tempfile::tempdir().unwrap();
        let root = PrivateDirectory::create(temporary.path(), "native").unwrap();
        let manager =
            NativeManager::open(root.clone(), Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin =
            ServerOrigin::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let saved = SavedBinding::restore(
            origin.clone(),
            Binding {
                manager_id: uuid::Uuid::new_v4(),
                device_id: uuid::Uuid::new_v4(),
                installation_id: manager.installation_id,
            },
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap();
        manager.store.create(&saved).await.unwrap();
        let account = "owner@example.test";
        manager
            .persist_settings(Some(&Settings {
                version: 1,
                server: origin.clone(),
                account: Some(account.into()),
                addresses: Vec::new(),
            }))
            .await
            .unwrap();
        drop(manager);

        let server = tokio::spawn(async move {
            let (client, _) = listener.accept().await.unwrap();
            let mut client = BufReader::new(client);
            let mut request = String::new();
            client.read_line(&mut request).await.unwrap();
            assert!(request.starts_with(&format!("POST {} ", protocol::UNBIND_PATH)));
            client
                .get_mut()
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });
        let manager =
            NativeManager::open(root.clone(), Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        assert!(matches!(
            manager.unbind().await,
            Err(Error::Enrollment(EnrollmentError::Rejected))
        ));
        server.await.unwrap();

        assert_eq!(manager.status().account.as_deref(), Some(account));
        assert_eq!(
            manager
                .store
                .load(&origin)
                .await
                .unwrap()
                .unwrap()
                .binding(),
            saved.binding()
        );
        manager.forget_local_binding().await.unwrap();
        drop(manager);
        let reopened = NativeManager::open(root, Arc::new(UnavailableHost::CONTROLLER)).unwrap();
        assert!(!reopened.configured());
        assert!(reopened.store.load(&origin).await.unwrap().is_none());
    }
}

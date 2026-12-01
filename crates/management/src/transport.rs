//! Product management transport with loopback/private-IP WS testing support.
use crate::{
    engine::{ExecutionDeadline, Executor, Journal},
    host::RustDeskHost,
};
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::watch,
    time::{Instant, MissedTickBehavior, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{
        self, Message,
        client::IntoClientRequest,
        http::{StatusCode, header},
        protocol::WebSocketConfig,
    },
};
use url::Url;

use device_management_protocol::{
    AccessPeer, AccessPolicy, Binding, Capabilities, ClientMessage, DiagnosticSnapshot,
    HostAddress, InstanceRole, MAX_MESSAGE_BYTES, ManagerMessage, Report, WEBSOCKET_SUBPROTOCOL,
    compact_access::{
        COMPACT_WEBSOCKET_SUBPROTOCOL, KnownSnapshot, MIN_PROOF_INTERVAL, PendingRenewal,
        RenewalDeadlines, RenewalMessage,
    },
    decode_manager_message,
};
use zeroize::Zeroizing;

fn session_log(binding: &Binding, event: &str, code: Option<&str>) {
    log::debug!(
        "xscc session: device={} event={} code={}",
        binding.device_id,
        event,
        code.unwrap_or("none")
    );
}

#[derive(Default)]
struct RetryBackoff {
    attempt: u32,
}
impl RetryBackoff {
    fn reset(&mut self) {
        self.attempt = 0;
    }
    fn next_delay(&mut self) -> Duration {
        let delay = Duration::from_secs(1u64 << self.attempt.min(6)).min(Duration::from_secs(60));
        self.attempt = self.attempt.saturating_add(1);
        delay
    }
}

pub use device_management_protocol::CONNECT_PATH;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const PEER_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    #[error("invalid Client WSS configuration")]
    Configuration,
    #[error("Client credential rejected or revoked")]
    Revoked,
    #[error("Manager WSS unavailable")]
    Disconnected,
    #[error("invalid Manager protocol message")]
    Protocol,
    #[error("Client shutdown left an execution outcome uncertain")]
    ShutdownIncomplete,
}

#[derive(Clone, Default)]
pub struct HealthObservation {
    pub diagnostics: Option<DiagnosticSnapshot>,
    pub addresses: Vec<HostAddress>,
    pub observed_at: Option<Instant>,
}
impl HealthObservation {
    fn is_fresh(&self) -> bool {
        self.observed_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
    }
}

/// A connection-local permission lease. Every use must check freshness.
#[derive(Clone)]
pub struct AccessObservation {
    policy: AccessPolicy,
    received_at: Instant,
    compact_deadlines: Option<RenewalDeadlines>,
    current: Arc<AtomicBool>,
}
impl AccessObservation {
    pub fn policy(&self) -> Option<&AccessPolicy> {
        let live = self.compact_deadlines.as_ref().map_or_else(
            || self.received_at.elapsed() < Duration::from_millis(self.policy.valid_for_ms),
            |proof| std::time::Instant::now() < proof.valid_until,
        );
        (self.current.load(Ordering::Acquire) && live).then_some(&self.policy)
    }

    /// Use for a peer selected from this observation's current policy.
    pub fn peer_status<'a>(&self, peer: &'a AccessPeer) -> (bool, &'a [HostAddress]) {
        self.peer_status_at(peer, std::time::Instant::now())
    }

    fn peer_status_at<'a>(
        &self,
        peer: &'a AccessPeer,
        now: std::time::Instant,
    ) -> (bool, &'a [HostAddress]) {
        let Some(proof) = &self.compact_deadlines else {
            return (peer.online, &peer.addresses);
        };
        let Some(deadlines) = proof
            .peers
            .iter()
            .find(|p| p.device_id == peer.binding.device_id)
        else {
            return (false, &[]);
        };
        let online = self.current.load(Ordering::Acquire)
            && peer.online
            && now < proof.valid_until
            && now < deadlines.online_until;
        let addresses = if online && now < deadlines.addresses_until {
            peer.addresses.as_slice()
        } else {
            &[]
        };
        (online, addresses)
    }

    /// `peer` must come from authenticated RustDesk peer identity, never its source IP.
    pub fn permits(&self, peer: &Binding) -> bool {
        self.policy().is_some_and(|policy| {
            policy.peers.iter().any(|p| {
                &p.binding == peer && (self.compact_deadlines.is_none() || self.peer_status(p).0)
            })
        })
    }

    fn restrict_to(&self, snapshot: &AccessPolicy) -> Option<Self> {
        // Only the new mode applies reductions between positive confirmations.
        let deadlines = self.compact_deadlines.as_ref()?;
        let mut policy = self.policy()?.clone();
        policy.peers.retain_mut(|old| {
            let Some(peer) = snapshot.peers.iter().find(|peer| {
                peer.binding == old.binding
                    && peer.role == old.role
                    && peer.session_key == old.session_key
            }) else {
                return false;
            };
            old.online &= peer.online;
            if !old.online || old.addresses != peer.addresses {
                old.addresses.clear();
            }
            true
        });
        (policy != self.policy).then(|| Self {
            policy,
            received_at: self.received_at,
            compact_deadlines: Some(deadlines.clone()),
            current: Arc::new(AtomicBool::new(true)),
        })
    }
}
struct PolicySession<'a>(&'a watch::Sender<Option<AccessObservation>>);
fn publish_policy(
    sender: &watch::Sender<Option<AccessObservation>>,
    next: Option<AccessObservation>,
) {
    sender.send_modify(|slot| {
        // A reader of the current policy must observe either side of a renewal.
        if let Some(previous) = std::mem::replace(slot, next) {
            previous.current.store(false, Ordering::Release);
        }
    });
}
impl Drop for PolicySession<'_> {
    fn drop(&mut self) {
        publish_policy(self.0, None);
    }
}

/// The endpoint must come from protected local provisioning, never from an inbound task.
/// Credentials have no Debug/Serialize implementation and are never put into the URL.
pub struct ManagerConnection {
    endpoint: Url,
    credential: Zeroizing<String>,
    access: watch::Sender<Option<AccessObservation>>,
    compact_policy: bool,
}

impl ManagerConnection {
    pub fn new(endpoint: &str, credential: Zeroizing<String>) -> Result<Self, TransportError> {
        let endpoint = Url::parse(endpoint).map_err(|_| TransportError::Configuration)?;
        validate_manager_endpoint(&endpoint)?;
        // Enrollment provisions one independent 256-bit random credential, encoded as lowercase hex.
        if credential.len() != 64
            || !credential
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(TransportError::Configuration);
        }
        Ok(Self {
            endpoint,
            credential,
            access: watch::channel(None).0,
            compact_policy: false,
        })
    }

    /// Opt in only with a manager that supports compact policy confirmation.
    pub fn with_compact_policy(mut self) -> Self {
        self.compact_policy = true;
        self
    }

    /// Subscribe before run(). Disconnect, revocation and shutdown clear this value.
    /// A retained observation expires even when the receiver is no longer polled.
    pub fn access_policy(&self) -> watch::Receiver<Option<AccessObservation>> {
        self.access.subscribe()
    }

    async fn connect(&self) -> Result<Socket, TransportError> {
        let subprotocol = if self.compact_policy {
            COMPACT_WEBSOCKET_SUBPROTOCOL
        } else {
            WEBSOCKET_SUBPROTOCOL
        };
        let mut request = self
            .endpoint
            .as_str()
            .into_client_request()
            .map_err(|_| TransportError::Configuration)?;
        let raw = Zeroizing::new(format!("Bearer {}", self.credential.as_str()));
        let mut value = header::HeaderValue::from_str(raw.as_str())
            .map_err(|_| TransportError::Configuration)?;
        value.set_sensitive(true);
        request.headers_mut().insert(header::AUTHORIZATION, value);
        request.headers_mut().insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            header::HeaderValue::from_static(subprotocol),
        );
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(MAX_MESSAGE_BYTES);
        config.max_frame_size = Some(MAX_MESSAGE_BYTES);
        config.write_buffer_size = 0;
        config.max_write_buffer_size = MAX_MESSAGE_BYTES * 2;
        let (socket, response) = timeout(
            IO_TIMEOUT,
            connect_async_with_config(request, Some(config), false),
        )
        .await
        .map_err(|_| TransportError::Disconnected)?
        .map_err(classify_handshake)?;
        if response
            .headers()
            .get(header::SEC_WEBSOCKET_PROTOCOL)
            .and_then(|value| value.to_str().ok())
            != Some(subprotocol)
        {
            return Err(TransportError::Protocol);
        }
        Ok(socket)
    }

    /// Terminal authentication failure stops reconnecting. Other reconnects use bounded backoff.
    /// The caller owns protected credential/revocation state and retains the Executor across sessions.
    pub async fn run<A: RustDeskHost + 'static, J: Journal + 'static>(
        &self,
        binding: Binding,
        capabilities: Capabilities,
        executor: Arc<Executor<A, J>>,
        health: watch::Receiver<HealthObservation>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), TransportError> {
        if capabilities.validate().is_err() {
            return Err(TransportError::Configuration);
        }
        let mut execution = ExecutionState::default();
        for (id, record) in executor
            .pending_results()
            .await
            .map_err(|_| TransportError::Configuration)?
        {
            if let Some(report) = record.report {
                execution.completed.insert(id, (record.fingerprint, report));
            }
        }
        let mut backoff = RetryBackoff::default();
        loop {
            if *shutdown.borrow() {
                return execution.shutdown().await;
            }
            let started = Instant::now();
            let result = tokio::select! {
                biased;
                _ = shutdown.changed() => return execution.shutdown().await,
                result = self.session(&binding, &capabilities, executor.clone(), &health, &mut execution) => result,
            };
            let (event, code) = match result {
                Err(TransportError::Revoked) => (
                    "management.session.authorization_failed",
                    "credential_rejected",
                ),
                Err(TransportError::Protocol) => {
                    ("management.session.protocol_failed", "protocol_invalid")
                }
                Err(TransportError::Configuration) => {
                    ("management.session.state_failed", "state_invalid")
                }
                _ => ("management.session.disconnected", "connection_failed"),
            };
            session_log(&binding, event, Some(code));
            if matches!(
                result,
                Err(TransportError::Revoked
                    | TransportError::Configuration
                    | TransportError::Protocol)
            ) {
                execution.shutdown().await?;
                return result;
            }
            if started.elapsed() >= Duration::from_secs(60) {
                backoff.reset();
            }
            let delay = backoff.next_delay();
            tokio::select! {
                _ = shutdown.changed() => return execution.shutdown().await,
                _ = tokio::time::sleep(delay) => {},
            }
        }
    }

    async fn session<A: RustDeskHost + 'static, J: Journal + 'static>(
        &self,
        binding: &Binding,
        capabilities: &Capabilities,
        executor: Arc<Executor<A, J>>,
        health: &watch::Receiver<HealthObservation>,
        execution: &mut ExecutionState,
    ) -> Result<(), TransportError> {
        let socket = self.connect().await?;
        self.session_connected(socket, binding, capabilities, executor, health, execution)
            .await
    }

    // Keep the authenticated socket loop independently testable with a private
    // trusted TLS fixture; production always obtains its socket via connect().
    async fn session_connected<A: RustDeskHost + 'static, J: Journal + 'static>(
        &self,
        mut socket: Socket,
        binding: &Binding,
        capabilities: &Capabilities,
        executor: Arc<Executor<A, J>>,
        health: &watch::Receiver<HealthObservation>,
        execution: &mut ExecutionState,
    ) -> Result<(), TransportError> {
        publish_policy(&self.access, None);
        let _policy_session = PolicySession(&self.access);
        send(
            &mut socket,
            ClientMessage::Hello {
                binding: binding.clone(),
                capabilities: capabilities.clone(),
                active_operation: execution.active.as_ref().map(|active| {
                    device_management_protocol::ActiveOperation {
                        operation_id: active.id.clone(),
                        fingerprint: active.fingerprint.clone(),
                    }
                }),
            },
        )
        .await?;
        session_log(binding, "management.session.connected", None);
        let mut tick = tokio::time::interval(HEARTBEAT_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut health = health.clone();
        let mut health_open = true;
        let mut advertised_addresses = Vec::new();
        let mut last_peer = Instant::now();
        // JoinHandle is retained by run() across sessions; dropping a socket cannot cancel effects.
        for (operation_id, (_, report)) in &execution.completed {
            send(
                &mut socket,
                ClientMessage::Result {
                    operation_id: operation_id.clone(),
                    report: report.clone(),
                },
            )
            .await?;
        }
        let mut last_snapshot = None;
        let mut compact_snapshot: Option<KnownSnapshot> = None;
        let mut pending_renewal: Option<PendingRenewal> = None;
        let mut last_proof_sent = None;
        // One inspection per operation per session can supersede an earlier Unknown.
        // Keep only that sent report's identity until the new report is acknowledged.
        let mut superseded = BTreeMap::<String, (String, String)>::new();
        loop {
            tokio::select! {
                // Credential revocation/connection close wins over publishing another result.
                biased;
                incoming = socket.next() => {
                    let frame = incoming.ok_or(TransportError::Disconnected)?.map_err(|_| TransportError::Disconnected)?;
                    last_peer = Instant::now();
                    if self.compact_policy
                        && let Message::Text(text) = &frame
                        && let Ok(message) = RenewalMessage::decode(text.as_bytes())
                    {
                        match message {
                            RenewalMessage::PolicySnapshot { snapshot, policy } => {
                                let known = KnownSnapshot::new(snapshot, *policy, binding, capabilities.role)
                                    .map_err(|_| TransportError::Protocol)?;
                                if let Some(previous) = &compact_snapshot {
                                    if previous.id() > known.id()
                                        || (previous.id() == known.id() && previous.policy() != known.policy())
                                    {
                                        return Err(TransportError::Protocol);
                                    }
                                    if previous.id() != known.id() {
                                        pending_renewal = None;
                                    }
                                }
                                let changed = compact_snapshot.as_ref().is_none_or(|old| old.id() != known.id());
                                if changed {
                                    let narrower = self.access.borrow().as_ref()
                                        .and_then(|active| active.restrict_to(known.policy()));
                                    if let Some(narrower) = narrower {
                                        publish_policy(&self.access, Some(narrower));
                                    }
                                    let now = Instant::now();
                                    let pending = PendingRenewal::start(&known, now.into_std());
                                    send(&mut socket, RenewalMessage::ProvePolicy { request: pending.request() }).await?;
                                    pending_renewal = Some(pending);
                                    last_proof_sent = Some(now);
                                }
                                compact_snapshot = Some(known);
                            }
                            response @ RenewalMessage::PolicyRenewed { request, .. } => {
                                if let (Some(pending), Some(snapshot)) = (pending_renewal.take(), &compact_snapshot) {
                                    if pending.request() == request {
                                        let now = Instant::now();
                                        if let Ok(deadlines) = pending.accept(response, snapshot, now.into_std()) {
                                            publish_policy(&self.access, Some(AccessObservation {
                                                policy: snapshot.policy().clone(),
                                                received_at: now,
                                                compact_deadlines: Some(deadlines),
                                                current: Arc::new(AtomicBool::new(true)),
                                            }));
                                            if self.advertisable_addresses(&health.borrow()) != advertised_addresses.as_slice() {
                                                tick.reset_immediately();
                                            }
                                            log::trace!("management.session.compact_confirmation_verified");
                                        }
                                    } else {
                                        pending_renewal = Some(pending);
                                    }
                                }
                            }
                            _ => return Err(TransportError::Protocol),
                        }
                        continue;
                    }
                    match frame {
                        Message::Text(text) => match decode_manager_message(text.as_bytes()).map_err(|_| TransportError::Protocol)? {
                            ManagerMessage::Revoked {} => return Err(TransportError::Revoked),
                            ManagerMessage::AccessPolicy { policy } => {
                                if self.compact_policy { return Err(TransportError::Protocol); }
                                policy.validate(binding).map_err(|_| TransportError::Protocol)?;
                                if policy.role != capabilities.role { return Err(TransportError::Protocol); }
                                publish_policy(&self.access, Some(AccessObservation { policy: *policy, received_at: Instant::now(), compact_deadlines: None, current: Arc::new(AtomicBool::new(true)) }));
                                if self.advertisable_addresses(&health.borrow()) != advertised_addresses.as_slice() {
                                    tick.reset_immediately();
                                }
                            }
                            ManagerMessage::ResultAccepted { operation_id, fingerprint, report_digest, finalized } => {
                                if receipt_requires_commit(execution.completed.get(&operation_id), superseded.get(&operation_id), &fingerprint, &report_digest, finalized)? {
                                    let executor = executor.clone();
                                    execution.acknowledging.push(tokio::spawn(async move {
                                        let result = executor.acknowledge_final(&operation_id, &fingerprint, &report_digest, finalized).await;
                                        (operation_id, report_digest, result)
                                    }));
                                }
                            }
                            ManagerMessage::Task { mode, task, expires_at_unix_ms, remaining_ms } => {
                                execution.deliver_task(&mut socket, executor.clone(), mode, task,
                                    (expires_at_unix_ms, remaining_ms), &mut superseded).await?;
                            }
                        },
                        Message::Ping(bytes) => send_frame(&mut socket, Message::Pong(bytes)).await?,
                        Message::Pong(_) => {},
                        Message::Close(Some(frame)) if matches!(frame.code, tungstenite::protocol::frame::coding::CloseCode::Protocol | tungstenite::protocol::frame::coding::CloseCode::Unsupported | tungstenite::protocol::frame::coding::CloseCode::Policy) => return Err(TransportError::Protocol),
                        Message::Close(_) => return Err(TransportError::Disconnected),
                        _ => return Err(TransportError::Protocol),
                    }
                },
                result = async { (&mut execution.active.as_mut().expect("guarded execution").handle).await }, if execution.active.is_some() => {
                    let active = execution.active.take().expect("completed execution");
                    let report = result.map_err(|_| TransportError::Configuration)?;
                    execution.completed.insert(active.id.clone(), (active.fingerprint, report.clone()));
                    send(&mut socket, ClientMessage::Result { operation_id: active.id, report }).await?;
                },
                Some(result) = execution.acknowledging.next(), if !execution.acknowledging.is_empty() => {
                    let (id, digest, result) = result.map_err(|_| TransportError::Configuration)?;
                    result.map_err(|_| TransportError::Configuration)?;
                    if execution.completed.get(&id).is_some_and(|(_, report)| device_management_protocol::report_digest(report).ok().as_deref() == Some(&digest)) {
                        execution.completed.remove(&id);
                        superseded.remove(&id);
                    }
                },
                changed = health.changed(), if health_open => {
                    health_open = changed.is_ok();
                    if health_open && self.advertisable_addresses(&health.borrow()) != advertised_addresses.as_slice() {
                        tick.reset_immediately();
                    }
                },
                _ = tick.tick() => {
                    if last_peer.elapsed() >= PEER_TIMEOUT { return Err(TransportError::Disconnected); }
                    if execution.active.is_none() {
                        // Fetch final receipts after a human resolution, preserving uncertain intent
                        // until the Manager confirms that xscs has a terminal outcome.
                        for (id, record) in executor.pending_results().await.map_err(|_| TransportError::Configuration)? {
                            if let Some(report) = record.report {
                                execution.completed.entry(id.clone()).or_insert((record.fingerprint, report.clone()));
                                send(&mut socket, ClientMessage::Result { operation_id: id, report }).await?;
                            }
                        }
                    }
                    let (diagnostics, addresses) = {
                        let observation = health.borrow();
                        let diagnostics = observation
                            .diagnostics
                            .as_ref()
                            .filter(|snapshot| {
                                observation.is_fresh() && last_snapshot.as_ref() != Some(*snapshot)
                            })
                            .cloned();
                        (diagnostics, self.advertisable_addresses(&observation).to_vec())
                    };
                    if let Some(active) = &execution.active {
                        send(&mut socket, ClientMessage::Progress { operation_id: active.id.clone(), fingerprint: active.fingerprint.clone() }).await?;
                    }
                    if let Some(snapshot) = &diagnostics { last_snapshot = Some(snapshot.clone()); }
                    device_management_protocol::validate_addresses(&addresses).map_err(|_| TransportError::Configuration)?;
                    advertised_addresses.clone_from(&addresses);
                    send(&mut socket, ClientMessage::Heartbeat { diagnostics, addresses }).await?;
                    if let Some(snapshot) = &compact_snapshot
                        && last_proof_sent.is_none_or(|last| last.elapsed() >= MIN_PROOF_INTERVAL)
                    {
                        let now = Instant::now();
                        let pending = PendingRenewal::start(snapshot, now.into_std());
                        send(&mut socket, RenewalMessage::ProvePolicy { request: pending.request() }).await?;
                        pending_renewal = Some(pending);
                        last_proof_sent = Some(now);
                    }
                    send_frame(&mut socket, Message::Ping(Vec::new().into())).await?;
                },
            }
        }
    }

    fn advertisable_addresses<'a>(&self, observation: &'a HealthObservation) -> &'a [HostAddress] {
        let access = self.access.borrow();
        let controlled = access
            .as_ref()
            .and_then(AccessObservation::policy)
            .is_some_and(|p| p.role == InstanceRole::Controlled);
        if controlled && observation.is_fresh() {
            &observation.addresses
        } else {
            &[]
        }
    }
}

// Validate against the current observation or the one this session superseded.
// Unknown receipts cannot compact intent until the Manager supplies a final outcome.
fn receipt_requires_commit(
    current: Option<&(String, Report)>,
    superseded: Option<&(String, String)>,
    fingerprint: &str,
    digest: &str,
    finalized: bool,
) -> Result<bool, TransportError> {
    let current_digest =
        current.and_then(|(_, report)| device_management_protocol::report_digest(report).ok());
    if superseded.is_some_and(|(previous, sent)| previous == fingerprint && sent == digest)
        && current_digest.as_deref() != Some(digest)
    {
        // A delayed old receipt must neither acknowledge nor reject the new report.
        return Ok(false);
    }
    let Some((expected, report)) = current else {
        return Ok(false);
    };
    if expected != fingerprint || current_digest.as_deref() != Some(digest) {
        return Err(TransportError::Protocol);
    }
    // Unknown remains in the journal and is polled regardless of accepted_digest.
    // Avoid racing a redundant receipt write against fresh inspection persistence.
    Ok(finalized || !matches!(report, Report::Unknown { .. }))
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type ReceiptCompletion = (String, String, Result<(), crate::engine::JournalError>);
#[derive(Default)]
struct ExecutionState {
    active: Option<ActiveExecution>,
    completed: BTreeMap<String, (String, Report)>,
    acknowledging: FuturesUnordered<tokio::task::JoinHandle<ReceiptCompletion>>,
}
impl ExecutionState {
    // This is the production Task branch. Socket order is established before
    // changing the outbox or spawning work; a failed send leaves both intact.
    async fn deliver_task<A: RustDeskHost + 'static, J: Journal + 'static>(
        &mut self,
        socket: &mut Socket,
        executor: Arc<Executor<A, J>>,
        mode: device_management_protocol::DeliveryMode,
        task: Box<device_management_protocol::Task>,
        budget: (u64, u64),
        superseded: &mut BTreeMap<String, (String, String)>,
    ) -> Result<(), TransportError> {
        let fingerprint = task.fingerprint().map_err(|_| TransportError::Protocol)?;
        if let Some(active) = &self.active {
            // A retry can arrive before the first execution finishes. Keep
            // the original execution and its eventual result, never run twice.
            if active.id == task.operation_id && active.fingerprint == fingerprint {
                send(
                    socket,
                    ClientMessage::Progress {
                        operation_id: active.id.clone(),
                        fingerprint: active.fingerprint.clone(),
                    },
                )
                .await?;
                return Ok(());
            }
            return Err(TransportError::Protocol);
        }
        // Do not confirm a task that conflicts with a retained result.
        if self
            .completed
            .get(&task.operation_id)
            .is_some_and(|(previous, _)| previous != &fingerprint)
        {
            return Err(TransportError::Protocol);
        }
        if mode == device_management_protocol::DeliveryMode::InspectOnly {
            // On this ordered socket, Progress separates earlier replayed
            // results from the result of this inspection, including cache hits.
            send(
                socket,
                ClientMessage::Progress {
                    operation_id: task.operation_id.clone(),
                    fingerprint: fingerprint.clone(),
                },
            )
            .await?;
        }
        if let Some((_, report)) = self.completed.get(&task.operation_id) {
            if mode != device_management_protocol::DeliveryMode::InspectOnly
                || !matches!(report, Report::Unknown { .. })
            {
                send(
                    socket,
                    ClientMessage::Result {
                        operation_id: task.operation_id.clone(),
                        report: report.clone(),
                    },
                )
                .await?;
                return Ok(());
            }
            superseded.insert(
                task.operation_id.clone(),
                (
                    fingerprint.clone(),
                    device_management_protocol::report_digest(report)
                        .map_err(|_| TransportError::Protocol)?,
                ),
            );
            // An inspect request must collect fresh evidence.
            self.completed.remove(&task.operation_id);
        }
        let id = task.operation_id.clone();
        let deadline = (mode == device_management_protocol::DeliveryMode::Execute)
            .then(|| ExecutionDeadline::received(budget.0, budget.1));
        let handle =
            tokio::spawn(async move { executor.deliver_before(&task, mode, deadline).await });
        self.active = Some(ActiveExecution {
            id,
            fingerprint,
            handle,
        });

        Ok(())
    }

    async fn shutdown(&mut self) -> Result<(), TransportError> {
        // Stop receiving tasks first, then let the already-owned execution and
        // receipts reach their existing journal commits. Never replay an effect.
        let completed = timeout(Duration::from_secs(30), async {
            if let Some(active) = self.active.as_mut() {
                let result = (&mut active.handle).await;
                self.active = None;
                let report = result.map_err(|_| TransportError::ShutdownIncomplete)?;
                if matches!(
                    report,
                    Report::Unknown {
                        reason: device_management_protocol::Uncertainty::PersistenceFailure
                    }
                ) {
                    return Err(TransportError::ShutdownIncomplete);
                }
            }
            while let Some(receipt) = self.acknowledging.next().await {
                receipt
                    .map_err(|_| TransportError::ShutdownIncomplete)?
                    .2
                    .map_err(|_| TransportError::ShutdownIncomplete)?;
            }
            Ok(())
        })
        .await
        .unwrap_or(Err(TransportError::ShutdownIncomplete));
        if completed.is_err() {
            // Intent already saved by the executor remains available for later
            // inspection. Cancellation must not be reported as clean shutdown.
            if let Some(active) = self.active.take() {
                active.handle.abort();
                let _ = active.handle.await;
            }
            for receipt in self.acknowledging.iter() {
                receipt.abort();
            }
            while self.acknowledging.next().await.is_some() {}
        }
        completed
    }
}

struct ActiveExecution {
    id: String,
    fingerprint: String,
    handle: tokio::task::JoinHandle<Report>,
}

async fn send(socket: &mut Socket, message: impl serde::Serialize) -> Result<(), TransportError> {
    let bytes = serde_json::to_string(&message).map_err(|_| TransportError::Protocol)?;
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(TransportError::Protocol);
    }
    send_frame(socket, Message::Text(bytes.into())).await
}

async fn send_frame(socket: &mut Socket, message: Message) -> Result<(), TransportError> {
    timeout(IO_TIMEOUT, socket.send(message))
        .await
        .map_err(|_| TransportError::Disconnected)?
        .map_err(|_| TransportError::Disconnected)
}

/// Cleartext management is limited to loopback and private IP literals.
pub fn is_local_manager_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain("localhost")) => true,
        Some(url::Host::Ipv4(address)) => address.is_loopback() || address.is_private(),
        Some(url::Host::Ipv6(address)) => address.is_loopback() || address.is_unique_local(),
        _ => false,
    }
}

pub fn validate_manager_endpoint(url: &Url) -> Result<(), TransportError> {
    let local_ws = url.scheme() == "ws" && is_local_manager_host(url);
    if (url.scheme() != "wss" && !local_ws)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != CONNECT_PATH
    {
        return Err(TransportError::Configuration);
    }
    Ok(())
}

fn classify_handshake(error: tungstenite::Error) -> TransportError {
    match error {
        // Only the Manager's own authentication response proves the device
        // credential is invalid. A proxy can generate unrelated 401 or 403.
        tungstenite::Error::Http(response)
            if response.status() == StatusCode::UNAUTHORIZED
                && response
                    .headers()
                    .get("x-error-code")
                    .is_some_and(|value| value.as_bytes() == b"unauthorized") =>
        {
            TransportError::Revoked
        }
        _ => TransportError::Disconnected,
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;

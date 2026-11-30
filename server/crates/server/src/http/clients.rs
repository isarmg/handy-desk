//! Device-only HTTP and authenticated management session lifecycle.
use super::WorkerState;
use crate::{AppError, AppResult, access::PolicyShape, db};
use axum::{
    Json,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use device_management_protocol::{
    Backend, Binding, ClientMessage, DeliveryMode, EnrollmentRequest, HostAddress,
    MAX_MESSAGE_BYTES, ManagerMessage, PairingRequest, WEBSOCKET_SUBPROTOCOL,
    compact_access::{
        COMPACT_WEBSOCKET_SUBPROTOCOL, MANAGEMENT_SUBPROTOCOL_HEADER, MIN_PROOF_INTERVAL,
        RenewalMessage, RenewalRequest,
    },
};
use std::{collections::HashSet, num::NonZeroU64, time::Duration};
use tokio::time::{Instant, timeout};
use xcss::server_cli::ContractJson;

pub(super) async fn client_access(
    State(state): State<WorkerState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    require_client_channel(&headers)?;
    let credential = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let device = db::authenticate_device(&state.pool, credential).await?;
    Ok((
        [("cache-control", "no-store")],
        Json(crate::access::policy(&state.pool, &state.secrets, &device, None).await?),
    )
        .into_response())
}
pub(super) async fn client_unbind(
    State(state): State<WorkerState>,
    headers: HeaderMap,
) -> AppResult<StatusCode> {
    require_client_channel(&headers)?;
    let credential = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let device = db::authenticate_device(&state.pool, credential).await?;
    let affected = db::unbind_affected(&state.pool, &device, state.compact_policy).await?;
    state.compact_wakes.notify(&affected);
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn require_client_channel(headers: &HeaderMap) -> AppResult<()> {
    if headers.contains_key("origin") || headers.contains_key("cookie") {
        return Err(AppError::Forbidden(
            "Client channel does not accept browser Origin or cookies".into(),
        ));
    }
    Ok(())
}
pub(super) async fn resolve_pairing(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    ContractJson(value): ContractJson<PairingRequest<'static>>,
) -> AppResult<Response> {
    require_client_channel(&headers)?;
    Ok((
        [("cache-control", "no-store")],
        Json(db::resolve_pairing(&state.pool, &value.authorization_code).await?),
    )
        .into_response())
}
pub(super) async fn enroll(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    ContractJson(value): ContractJson<EnrollmentRequest<'static>>,
) -> AppResult<Response> {
    require_client_channel(&headers)?;
    let binding = db::enroll(
        &state.pool,
        &value.device_id.to_string(),
        value.installation_id,
        &value.token,
        &value.credential,
    )
    .await?;
    Ok(([("cache-control", "no-store")], Json(binding)).into_response())
}
pub(super) async fn client_identity(
    State(state): State<WorkerState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    require_client_channel(&headers)?;
    let credential = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let device = db::authenticate_device(&state.pool, credential).await?;
    let mut response = (
        [("cache-control", "no-store")],
        Json(db::binding(&state.pool, &device).await?),
    )
        .into_response();
    if state.compact_policy && device.backend()? == Backend::Rustdesk {
        response.headers_mut().insert(
            MANAGEMENT_SUBPROTOCOL_HEADER,
            HeaderValue::from_static(COMPACT_WEBSOCKET_SUBPROTOCOL),
        );
    }
    Ok(response)
}
pub(super) async fn client_connect(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> AppResult<Response> {
    require_client_channel(&headers)?;
    let credential = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let device = db::authenticate_device(&state.pool, credential).await?;
    let authenticated_credential_hash = device
        .credential_hash
        .clone()
        .ok_or(AppError::Unauthorized)?;
    let binding = db::binding(&state.pool, &device).await?;
    let backend = device.backend()?;
    let (subprotocol, compact) = match headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
    {
        Some(WEBSOCKET_SUBPROTOCOL) => (WEBSOCKET_SUBPROTOCOL, false),
        Some(COMPACT_WEBSOCKET_SUBPROTOCOL)
            if state.compact_policy && backend == Backend::Rustdesk =>
        {
            (COMPACT_WEBSOCKET_SUBPROTOCOL, true)
        }
        _ => return Err(AppError::BadRequest("Client 子协议不支持".into())),
    };
    let permit = state.client_slots.acquire(&binding.device_id.to_string())?;
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    Ok(upgrade
        .protocols([subprotocol])
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            let mut pending = None;
            let session = uuid::Uuid::new_v4().to_string();
            tracing::info!(event = "management.instance.connected", instance_id = %binding.device_id, instance_type = backend.as_str(), task_id = session.as_str(), request_id = request_id.as_str());
            if let Err(error) = serve_client(&state, socket, device, &binding, &authenticated_credential_hash, SocketSession { id: &session, compact }, &mut pending).await {
                tracing::warn!(event = "management.instance.connection_failed", instance_id = %binding.device_id, instance_type = backend.as_str(), task_id = session.as_str(), request_id = request_id.as_str(), error = ?error, "client session ended with an error");
            }
            if let Some(operation) = pending
                && let Err(error) = state.operations.disconnected(&operation).await {
                tracing::warn!(event = "management.instance.cleanup_failed", phase = "operation_disconnect",
                    instance_id = %binding.device_id, task_id = session.as_str(),
                    request_id = request_id.as_str(), error = ?error,
                    "pending operation cleanup failed");
            }
            let id = binding.device_id.to_string();
            match sqlx::query(
                "UPDATE devices SET session_id=NULL WHERE device_id=? AND session_id=?",
            )
            .bind(&id)
            .bind(&session)
            .execute(&state.pool)
            .await {
                Ok(result) if state.compact_policy && result.rows_affected() == 1 => {
                    wake_presence_peers(&state, &id).await;
                }
                Err(error) => {
                    tracing::warn!(event = "management.instance.cleanup_failed", phase = "session_clear",
                        instance_id = %binding.device_id, task_id = session.as_str(),
                        request_id = request_id.as_str(), error = ?error,
                        "session presence cleanup failed");
                }
                _ => {}
            }
            tracing::info!(event = "management.instance.disconnected", instance_id = %binding.device_id, instance_type = backend.as_str(), task_id = session.as_str(), request_id = request_id.as_str());
        }))
}
async fn receive(socket: &mut WebSocket) -> AppResult<ClientMessage> {
    let frame = timeout(Duration::from_secs(10), socket.recv())
        .await
        .map_err(|error| {
            AppError::Internal(anyhow::Error::new(error).context("Client Hello timed out"))
        })?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Client socket closed before Hello")))?
        .map_err(|error| {
            AppError::Internal(anyhow::Error::new(error).context("Client Hello receive failed"))
        })?;
    let Message::Text(text) = frame else {
        return Err(AppError::Unauthorized);
    };
    serde_json::from_str(&text).map_err(|_| AppError::BadRequest("Client 消息无效".into()))
}
async fn send(socket: &mut WebSocket, message: impl serde::Serialize) -> AppResult<()> {
    let text = serde_json::to_string(&message).map_err(|error| {
        AppError::Internal(
            anyhow::Error::new(error).context("Manager message serialization failed"),
        )
    })?;
    timeout(
        Duration::from_secs(10),
        socket.send(Message::Text(text.into())),
    )
    .await
    .map_err(|error| {
        AppError::Internal(anyhow::Error::new(error).context("Client send timed out"))
    })?
    .map_err(|error| AppError::Internal(anyhow::Error::new(error).context("Client send failed")))
}
pub(super) fn result_completes_pending(
    pending_operation: Option<&str>,
    awaiting_inspection_start: bool,
    result_operation: &str,
) -> bool {
    !awaiting_inspection_start && pending_operation == Some(result_operation)
}

struct SocketSession<'a> {
    id: &'a str,
    compact: bool,
}

const FULL_POLICY_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct CompactPolicy {
    revision: u64,
    shape: Option<PolicyShape>,
    last_full: Option<Instant>,
    last_proof: Option<Instant>,
}

impl CompactPolicy {
    fn shape_changed(&self, shape: &PolicyShape) -> bool {
        self.shape.as_ref() != Some(shape)
    }

    fn full_due(&self, now: Instant) -> bool {
        self.last_full
            .is_none_or(|last| now.saturating_duration_since(last) >= FULL_POLICY_INTERVAL)
    }

    fn install(&mut self, shape: PolicyShape, now: Instant) -> AppResult<NonZeroU64> {
        if self.shape_changed(&shape) {
            self.revision = self.revision.checked_add(1).ok_or_else(|| {
                AppError::Internal(anyhow::anyhow!("compact policy revision exhausted"))
            })?;
            self.shape = Some(shape);
            self.last_proof = None;
        }
        self.last_full = Some(now);
        NonZeroU64::new(self.revision)
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("compact policy shape missing")))
    }
}

async fn read_compact_policy(
    state: &WorkerState,
    socket: &mut WebSocket,
    identity: &db::Device,
    session: &str,
) -> AppResult<crate::access::PolicyProjection> {
    match crate::access::policy_projection(&state.pool, identity, session).await {
        Err(AppError::Unauthorized) => {
            let _ = send(socket, ManagerMessage::Revoked {}).await;
            Err(AppError::Unauthorized)
        }
        result => result,
    }
}

async fn send_compact_snapshot(
    state: &WorkerState,
    socket: &mut WebSocket,
    identity: &db::Device,
    compact: &mut CompactPolicy,
    shape: PolicyShape,
) -> AppResult<()> {
    let policy = shape.clone().materialize(&state.secrets, identity)?;
    let snapshot = compact.install(shape, Instant::now())?;
    send(
        socket,
        RenewalMessage::PolicySnapshot {
            snapshot,
            policy: Box::new(policy),
        },
    )
    .await
}

async fn confirm_policy(
    state: &WorkerState,
    socket: &mut WebSocket,
    identity: &db::Device,
    session: &str,
    compact: &mut CompactPolicy,
    request: RenewalRequest,
) -> AppResult<()> {
    let now = Instant::now();
    if request.snapshot.get() != compact.revision
        || compact
            .last_proof
            .is_some_and(|last| now.saturating_duration_since(last) < MIN_PROOF_INTERVAL)
    {
        return Ok(());
    }
    let projection = read_compact_policy(state, socket, identity, session).await?;
    if compact.shape_changed(&projection.shape) {
        return send_compact_snapshot(state, socket, identity, compact, projection.shape).await;
    }
    if compact.full_due(now) {
        send_compact_snapshot(state, socket, identity, compact, projection.shape).await?;
    }
    compact.last_proof = Some(now);
    send(
        socket,
        RenewalMessage::PolicyRenewed {
            request,
            peers: projection.freshness,
        },
    )
    .await
}

struct ReportedPresence {
    seen_at: i64,
    addresses_at: Option<i64>,
    addresses: Vec<HostAddress>,
}

impl ReportedPresence {
    fn new(seen_at: i64) -> Self {
        Self {
            seen_at,
            addresses_at: None,
            addresses: Vec::new(),
        }
    }

    fn touch(&mut self, now: i64) -> bool {
        let previous = std::mem::replace(&mut self.seen_at, now);
        now.saturating_sub(previous) >= db::SESSION_FRESH_WINDOW_MICROS
    }

    fn heartbeat(&mut self, now: i64, addresses: Vec<HostAddress>) -> bool {
        let came_online = self.touch(now);
        let addresses_were_stale = self
            .addresses_at
            .is_none_or(|at| now < at || now.saturating_sub(at) >= db::SESSION_FRESH_WINDOW_MICROS);
        let addresses_changed =
            self.addresses != addresses || (!addresses.is_empty() && addresses_were_stale);
        self.addresses_at = Some(now);
        self.addresses = addresses;
        came_online || addresses_changed
    }
}

async fn wake_presence_peers(state: &WorkerState, device: &str) {
    // Liveness was already committed. A failed optional wake must not rewrite it or imply revoke.
    if let Err(error) = state.wake_compact_presence_peers(device).await {
        tracing::warn!(device_id = device, error = ?error, "compact presence wake failed");
    }
}

async fn serve_client(
    state: &WorkerState,
    mut socket: WebSocket,
    policy_identity: db::Device,
    binding: &Binding,
    authenticated_credential_hash: &[u8],
    socket_session: SocketSession<'_>,
    pending: &mut Option<xcss::operations::StoredOperation>,
) -> AppResult<()> {
    let session = socket_session.id;
    let mut compact = socket_session.compact.then(CompactPolicy::default);
    let ClientMessage::Hello {
        binding: hello,
        capabilities,
        active_operation,
    } = receive(&mut socket).await?
    else {
        return Err(AppError::Unauthorized);
    };
    if &hello != binding || capabilities.validate().is_err() {
        return Err(AppError::Unauthorized);
    }
    let id = binding.device_id.to_string();
    if capabilities.backend != policy_identity.backend()? {
        return Err(AppError::Unauthorized);
    }
    let instance_role = crate::access::role(&policy_identity)?;
    if capabilities.role != instance_role {
        return Err(AppError::Unauthorized);
    }
    let capabilities_json =
        serde_json::to_string(&capabilities).map_err(|error| AppError::Internal(error.into()))?;
    let wake = state.operations.wake_for_device(&id);
    let hello_at = db::now_micros()?;
    let changed=sqlx::query("UPDATE devices SET session_id=?,last_seen_at_micros=?,capabilities_json=?,addresses_json=NULL,addresses_at_micros=NULL WHERE device_id=? AND installation_id=? AND revoked_at_micros IS NULL AND credential_hash=?")
        .bind(session).bind(hello_at).bind(capabilities_json).bind(&id).bind(binding.installation_id.to_string()).bind(authenticated_credential_hash).execute(&state.pool).await?.rows_affected();
    if changed != 1 {
        return Err(AppError::Unauthorized);
    }
    let _registration = socket_session
        .compact
        .then(|| state.compact_wakes.register(&id, &wake));
    let mut reported = state
        .compact_policy
        .then(|| ReportedPresence::new(hello_at));
    let (initial_policy, compact_revision) = if let Some(compact) = compact.as_mut() {
        let initial = read_compact_policy(state, &mut socket, &policy_identity, session).await?;
        let policy = initial
            .shape
            .clone()
            .materialize(&state.secrets, &policy_identity)?;
        let revision = compact.install(initial.shape, Instant::now())?;
        (policy, Some(revision))
    } else {
        (
            crate::access::policy(&state.pool, &state.secrets, &policy_identity, Some(session))
                .await?,
            None,
        )
    };
    for peer in initial_policy.peers.iter().filter(|peer| peer.online) {
        state
            .operations
            .wake_for_device(&peer.binding.device_id.to_string())
            .notify_one();
    }
    if let Some(snapshot) = compact_revision {
        send(
            &mut socket,
            RenewalMessage::PolicySnapshot {
                snapshot,
                policy: Box::new(initial_policy),
            },
        )
        .await?;
    } else {
        send(
            &mut socket,
            ManagerMessage::AccessPolicy {
                policy: Box::new(initial_policy),
            },
        )
        .await?;
    }
    if let Some(active) = active_operation {
        let operation = state
            .operations
            .receipt_operation(&active.operation_id, binding)
            .await?;
        if state
            .operations
            .task(&operation)?
            .fingerprint()
            .map_err(|_| AppError::Unauthorized)?
            != active.fingerprint
        {
            return Err(AppError::Unauthorized);
        }
        // Fence the old connection before adopting its evidence-only continuation.
        if operation.operation.state == xcss::operations::OperationState::Running
            && operation.operation.lease_owner.as_deref() != Some(session)
        {
            state.operations.disconnected(&operation).await?;
        }
        *pending = Some(
            state
                .operations
                .receipt_operation(&active.operation_id, binding)
                .await?,
        );
    }
    let mut poll = tokio::time::interval(Duration::from_secs(5));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_seen = Instant::now();
    let mut dispatched = Instant::now();
    let mut inspected = HashSet::new();
    // Hello-adopted work is already active. A newly dispatched inspection must
    // first cross its Progress boundary on the ordered Client socket.
    let mut awaiting_inspection_start = false;
    loop {
        tokio::select! {
            message=socket.recv()=>{
                let frame = message.ok_or_else(|| AppError::Internal(anyhow::anyhow!("Client socket closed")))?
                    .map_err(|error| AppError::Internal(anyhow::Error::new(error).context("Client receive failed")))?;
                if let (Some(trial), Message::Text(text)) = (compact.as_mut(), &frame)
                    && let Ok(proof) = RenewalMessage::decode(text.as_bytes())
                {
                    let RenewalMessage::ProvePolicy { request } = proof else {
                        return Err(AppError::BadRequest("Client compact message invalid".into()));
                    };
                    // This request does not touch the independent heartbeat or presence clocks.
                    confirm_policy(state, &mut socket, &policy_identity, session, trial, request).await?;
                    continue;
                }
                let message = match &frame {
                    Message::Text(text) => Some(serde_json::from_str::<ClientMessage>(text)
                        .map_err(|_| AppError::BadRequest("Client 消息无效".into()))?),
                    _ => None,
                };
                let mut presence_changed = false;
                // Application heartbeats maintain liveness; control frames still fence revocation.
                let revoked = if matches!(&frame, Message::Ping(_) | Message::Pong(_)) {
                    !db::current_session(&state.pool, binding, session).await?
                } else if matches!(&message, Some(ClientMessage::Heartbeat { .. })) {
                    false
                } else if let Some(reported) = reported.as_mut() {
                    let now = db::now_micros()?;
                    let touched = db::touch_session_at(&state.pool, binding, session, now).await?;
                    if touched {
                        presence_changed = reported.touch(now);
                    }
                    !touched
                } else {
                    !db::touch_session(&state.pool, binding, session).await?
                };
                if revoked {
                    let _ = send(&mut socket, ManagerMessage::Revoked {}).await;
                    return Err(AppError::Unauthorized);
                }
                last_seen=Instant::now();
                match frame{
                    Message::Ping(bytes)=>{
                        timeout(Duration::from_secs(10),socket.send(Message::Pong(bytes))).await
                            .map_err(|error| AppError::Internal(anyhow::Error::new(error).context("Client pong timed out")))?
                            .map_err(|error| AppError::Internal(anyhow::Error::new(error).context("Client pong failed")))?;
                    }
                    Message::Pong(_)=>{}
                    Message::Text(_)=>{
                        match message.expect("invariant: text frame was parsed above"){
                            ClientMessage::Heartbeat{diagnostics,addresses}=>{
                                let now = match crate::access::record_heartbeat(
                                    &state.pool, binding, session, instance_role,
                                    capabilities.backend, diagnostics.as_ref(), &addresses,
                                ).await {
                                    Err(AppError::Unauthorized) => {
                                        let _ = send(&mut socket, ManagerMessage::Revoked {}).await;
                                        return Err(AppError::Unauthorized);
                                    }
                                    result => result?,
                                };
                                if let Some(reported) = reported.as_mut() {
                                    presence_changed = reported.heartbeat(now, addresses);
                                }
                            }
                            ClientMessage::Progress{operation_id,fingerprint}=>{
                                let operation=state.operations.receipt_operation(&operation_id,binding).await?;
                                if state.operations.task(&operation)?.fingerprint().map_err(|_|AppError::Unauthorized)?.as_str()!=fingerprint{return Err(AppError::Unauthorized);}
                                if pending.as_ref().is_none_or(|op|op.operation.operation_id==operation_id){
                                    if pending.is_none(){dispatched=Instant::now();*pending=Some(operation);}
                                    awaiting_inspection_start=false;
                                }else{return Err(AppError::BadRequest("执行进度不匹配".into()));}
                                // Liveness evidence does not extend the fixed 90s execution budget/120s lease.
                            }
                            ClientMessage::Result{operation_id,report}=>{
                                if let device_management_protocol::Report::DiagnosticsRead { snapshot } = &report
                                    && snapshot.backend != capabilities.backend {
                                    return Err(AppError::BadRequest("Client 诊断类型与实例不匹配".into()));
                                }
                                let operation = if let Some(operation)=pending.as_ref().filter(|op|op.operation.operation_id==operation_id){operation.clone()}else{state.operations.receipt_operation(&operation_id,binding).await?};
                                let fingerprint=state.operations.task(&operation)?.fingerprint().map_err(|_|AppError::Unauthorized)?;
                                let report_digest=device_management_protocol::report_digest(&report).map_err(|_|AppError::Unauthorized)?;
                                state.operations.accept_replayed_result(&operation,session,report).await?;
                                if result_completes_pending(pending.as_ref().map(|op|op.operation.operation_id.as_str()), awaiting_inspection_start, &operation_id){*pending=None;wake.notify_one();}
                                // Only acknowledge after the transaction has durably committed.
                                let accepted=state.operations.receipt_operation(&operation_id,binding).await?;
                                let finalized=!matches!(accepted.operation.state,xcss::operations::OperationState::Pending|xcss::operations::OperationState::Running|xcss::operations::OperationState::Unknown);
                                send(&mut socket,ManagerMessage::ResultAccepted{operation_id,fingerprint,report_digest,finalized}).await?;
                            }
                            _=>return Err(AppError::BadRequest("重复 Client Hello".into())),
                        }
                    }
                    _=>return Err(AppError::Unauthorized),
                }
                if presence_changed {
                    wake_presence_peers(state, &id).await;
                }
            }
            notified=async {tokio::select!{_=poll.tick()=>false,_=wake.notified()=>true}}=>{
                if last_seen.elapsed()>Duration::from_micros(db::SESSION_FRESH_WINDOW_MICROS as u64)||(pending.is_some()&&dispatched.elapsed()>Duration::from_secs(110)){return Err(AppError::Unauthorized);}
                if let Some(compact) = compact.as_mut() {
                    if notified {
                        let projection = read_compact_policy(state, &mut socket, &policy_identity, session).await?;
                        if compact.shape_changed(&projection.shape) {
                            send_compact_snapshot(state, &mut socket, &policy_identity, compact, projection.shape).await?;
                        }
                    } else if !db::current_session(&state.pool, binding, session).await? {
                        let _ = send(&mut socket, ManagerMessage::Revoked {}).await;
                        return Err(AppError::Unauthorized);
                    }
                } else {
                    let policy = match crate::access::policy(
                        &state.pool, &state.secrets, &policy_identity, Some(session),
                    ).await {
                        Err(AppError::Unauthorized) => {
                            let _ = send(&mut socket, ManagerMessage::Revoked {}).await;
                            return Err(AppError::Unauthorized);
                        }
                        result => result?,
                    };
                    send(&mut socket, ManagerMessage::AccessPolicy { policy: Box::new(policy) }).await?;
                }
                if pending.is_none(){
                    let (operation,mode)=if let Some(unknown)=state.operations.uncertain(&id, &binding.installation_id).await?{
                        if inspected.insert(unknown.operation.operation_id.clone()) {
                            (Some(unknown),DeliveryMode::InspectOnly)
                        } else {
                            (state.operations.next(&id,session).await?,DeliveryMode::Execute)
                        }
                    }else{(state.operations.next(&id,session).await?,DeliveryMode::Execute)};
                    if let Some(operation)=operation{
                        let task=state.operations.task(&operation)?;
                        *pending=Some(operation);dispatched=Instant::now();
                        awaiting_inspection_start=mode==DeliveryMode::InspectOnly;
                        let (expires_at_unix_ms,remaining_ms)=state.operations.execution_budget(pending.as_ref().expect("stored dispatch"))?;
                        send(&mut socket,ManagerMessage::Task{mode,task:Box::new(task),expires_at_unix_ms,remaining_ms}).await?;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod compact_schedule_tests {
    use super::*;

    #[test]
    fn presence_event_distinguishes_stable_and_restored_observations() {
        let window = db::SESSION_FRESH_WINDOW_MICROS;
        let mut report = ReportedPresence::new(1);
        let address = HostAddress {
            host: "synthetic.invalid".into(),
            port: 21118,
        };
        assert!(!report.heartbeat(2, Vec::new()));
        assert!(report.heartbeat(3, vec![address.clone()]));
        assert!(!report.heartbeat(4, vec![address.clone()]));
        assert!(!report.touch(window - 1));
        assert!(report.heartbeat(window + 4, vec![address.clone()]));
        assert!(!report.heartbeat(window + 5, vec![address]));
        assert!(report.touch(2 * window + 5));
        assert!(!report.touch(2 * window + 6));
        assert!(report.heartbeat(2 * window + 7, Vec::new()));
        assert!(!report.heartbeat(2 * window + 8, Vec::new()));
    }

    #[test]
    fn regular_full_refresh_is_not_due_on_short_proof_cadence() {
        let start = Instant::now();
        let policy = CompactPolicy {
            last_full: Some(start),
            ..CompactPolicy::default()
        };
        for elapsed in [0, 5, 15, 30, 45, 59] {
            assert!(!policy.full_due(start + Duration::from_secs(elapsed)));
        }
        assert!(policy.full_due(start + Duration::from_secs(60)));
        assert!(policy.full_due(start + Duration::from_secs(75)));
    }
}

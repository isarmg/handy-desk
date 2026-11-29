//! Device-only HTTP and authenticated management session lifecycle.
use super::WorkerState;
use crate::{AppError, AppResult, db};
use axum::{
    Json,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use std::{collections::HashSet, time::Duration};
use tokio::time::{Instant, timeout};
use xcss::server_cli::ContractJson;
use xscs_protocol::{
    Binding, ClientMessage, DeliveryMode, EnrollmentRequest, MAX_MESSAGE_BYTES, ManagerMessage,
    PairingRequest, WEBSOCKET_SUBPROTOCOL,
};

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
    db::unbind(&state.pool, &device).await?;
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
    Ok((
        [("cache-control", "no-store")],
        Json(db::binding(&state.pool, &device).await?),
    )
        .into_response())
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
    if headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        != Some(WEBSOCKET_SUBPROTOCOL)
    {
        return Err(AppError::BadRequest("Client 子协议不支持".into()));
    }
    let permit = state.client_slots.acquire(&binding.device_id.to_string())?;
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    Ok(upgrade
        .protocols([WEBSOCKET_SUBPROTOCOL])
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            let mut pending = None;
            let session = uuid::Uuid::new_v4().to_string();
            tracing::info!(event = "xscs.instance.connected", instance_id = %binding.device_id, instance_type = backend.as_str(), task_id = session.as_str(), request_id = request_id.as_str());
            if let Err(error) = serve_client(&state, socket, device, &binding, &authenticated_credential_hash, &session, &mut pending).await {
                tracing::warn!(event = "xscs.instance.connection_failed", instance_id = %binding.device_id, instance_type = backend.as_str(), task_id = session.as_str(), request_id = request_id.as_str(), error = ?error, "client session ended with an error");
            }
            if let Some(operation) = pending
                && let Err(error) = state.operations.disconnected(&operation).await {
                tracing::warn!(event = "xscs.instance.cleanup_failed", phase = "operation_disconnect",
                    instance_id = %binding.device_id, task_id = session.as_str(),
                    request_id = request_id.as_str(), error = ?error,
                    "pending operation cleanup failed");
            }
            if let Err(error) = sqlx::query(
                "UPDATE devices SET session_id=NULL WHERE device_id=? AND session_id=?",
            )
            .bind(binding.device_id.to_string())
            .bind(&session)
            .execute(&state.pool)
            .await {
                tracing::warn!(event = "xscs.instance.cleanup_failed", phase = "session_clear",
                    instance_id = %binding.device_id, task_id = session.as_str(),
                    request_id = request_id.as_str(), error = ?error,
                    "session presence cleanup failed");
            }
            tracing::info!(event = "xscs.instance.disconnected", instance_id = %binding.device_id, instance_type = backend.as_str(), task_id = session.as_str(), request_id = request_id.as_str());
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
async fn send(socket: &mut WebSocket, message: ManagerMessage) -> AppResult<()> {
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

async fn serve_client(
    state: &WorkerState,
    mut socket: WebSocket,
    policy_identity: db::Device,
    binding: &Binding,
    authenticated_credential_hash: &[u8],
    session: &str,
    pending: &mut Option<xcss::operations::StoredOperation>,
) -> AppResult<()> {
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
    let changed=sqlx::query("UPDATE devices SET session_id=?,last_seen_at_micros=?,capabilities_json=?,addresses_json=NULL,addresses_at_micros=NULL WHERE device_id=? AND installation_id=? AND revoked_at_micros IS NULL AND credential_hash=?")
        .bind(session).bind(db::now_micros()?).bind(capabilities_json).bind(&id).bind(binding.installation_id.to_string()).bind(authenticated_credential_hash).execute(&state.pool).await?.rows_affected();
    if changed != 1 {
        return Err(AppError::Unauthorized);
    }
    let initial_policy =
        crate::access::policy(&state.pool, &state.secrets, &policy_identity, Some(session)).await?;
    for peer in initial_policy.peers.iter().filter(|peer| peer.online) {
        state
            .operations
            .wake_for_device(&peer.binding.device_id.to_string())
            .notify_one();
    }
    send(
        &mut socket,
        ManagerMessage::AccessPolicy {
            policy: Box::new(initial_policy),
        },
    )
    .await?;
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
                let message = match &frame {
                    Message::Text(text) => Some(serde_json::from_str::<ClientMessage>(text)
                        .map_err(|_| AppError::BadRequest("Client 消息无效".into()))?),
                    _ => None,
                };
                // Application heartbeats maintain liveness; control frames still fence revocation.
                let revoked = if matches!(&frame, Message::Ping(_) | Message::Pong(_)) {
                    !db::current_session(&state.pool, binding, session).await?
                } else {
                    !matches!(&message, Some(ClientMessage::Heartbeat { .. }))
                        && !db::touch_session(&state.pool, binding, session).await?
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
                                match crate::access::record_heartbeat(
                                    &state.pool, binding, session, instance_role,
                                    capabilities.backend, diagnostics.as_ref(), &addresses,
                                ).await {
                                    Err(AppError::Unauthorized) => {
                                        let _ = send(&mut socket, ManagerMessage::Revoked {}).await;
                                        return Err(AppError::Unauthorized);
                                    }
                                    result => result?,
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
                                if let xscs_protocol::Report::DiagnosticsRead { snapshot } = &report
                                    && snapshot.backend != capabilities.backend {
                                    return Err(AppError::BadRequest("Client 诊断类型与实例不匹配".into()));
                                }
                                let operation = if let Some(operation)=pending.as_ref().filter(|op|op.operation.operation_id==operation_id){operation.clone()}else{state.operations.receipt_operation(&operation_id,binding).await?};
                                let fingerprint=state.operations.task(&operation)?.fingerprint().map_err(|_|AppError::Unauthorized)?;
                                let report_digest=xscs_protocol::report_digest(&report).map_err(|_|AppError::Unauthorized)?;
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
            }
            _=async {tokio::select!{_=poll.tick()=>{},_=wake.notified()=>{}}}=>{
                if last_seen.elapsed()>Duration::from_micros(db::SESSION_FRESH_WINDOW_MICROS as u64)||(pending.is_some()&&dispatched.elapsed()>Duration::from_secs(110)){return Err(AppError::Unauthorized);}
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

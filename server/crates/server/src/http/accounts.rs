use super::{InternalIdentity, WorkerState, bearer_token, clients::require_client_channel};
use crate::{
    AppError, AppResult,
    db::{self, accounts},
    model::validate_instance_name,
};
use axum::{
    Json, Router,
    extract::{Extension, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, put},
};
use device_management_protocol::{
    HostActivationRequest, InstanceRole, RedeemHostActivationRequest,
};
use serde::{Deserialize, Serialize};
use server_foundation::{
    admin_auth,
    admin_core::AuthenticationStateError,
    server_cli::{ContractJson, ContractPath},
};
use uuid::Uuid;

pub(super) fn admin_router() -> Router<WorkerState> {
    Router::new()
        .route("/users", get(list_users).post(create_user))
        .route("/users/{id}", delete(delete_user))
        .route("/users/{id}/password", put(reset_user_password))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    username: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PasswordReset {
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EnrollmentRequest {
    username: String,
    password: String,
    installation_id: Uuid,
    credential: String,
    name: String,
    role: InstanceRole,
}

#[derive(Serialize)]
struct SharedUsers {
    users: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeviceGrantRequest {
    allowed: bool,
}

fn json_response(status: StatusCode, body: impl Serialize) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn token_digest(headers: &HeaderMap) -> AppResult<[u8; 32]> {
    let token = bearer_token(headers)?;
    db::validate_token(token).map_err(|_| AppError::Unauthorized)?;
    Ok(db::token_hash(token))
}

fn admit_attempt(state: &WorkerState) -> AppResult<()> {
    state
        .account_attempts
        .admit_login_attempt()
        .map_err(|error| match error {
            AuthenticationStateError::LoginAttemptsExceeded {
                retry_after_seconds,
            } => AppError::TooManyRequests {
                retry_after: retry_after_seconds,
            },
            AuthenticationStateError::Unavailable => AppError::Internal(error.into()),
        })
}

async fn password_work<T: Send + 'static>(
    state: &WorkerState,
    operation: impl FnOnce() -> AppResult<T> + Send + 'static,
) -> AppResult<T> {
    let permit = state
        .account_password_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::TooManyRequests { retry_after: 1 })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    })
    .await
    .map_err(|error| AppError::Internal(error.into()))?
}

async fn verify_credentials(
    state: &WorkerState,
    username: &str,
    password: String,
) -> AppResult<accounts::PasswordRecord> {
    admit_attempt(state)?;
    let username = admin_auth::normalize_administrator_username(username)
        .map_err(|_| AppError::Unauthorized)?;
    let record = accounts::password_record(&state.pool, &username).await?;
    password_work(state, move || {
        const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$MDEyMzQ1Njc4OWFiY2RlZg$5ZQ3RjSgS3eazD2qv8ZO2Cm50ONQ2RplT/MMLbScSMU";
        let hash = record.as_ref().map_or(DUMMY_PASSWORD_HASH, |r| &r.password_hash);
        let verified = admin_auth::verify_password(&password, hash);
        record.filter(|_| verified).ok_or(AppError::Unauthorized)
    })
    .await
}

async fn list_users(State(state): State<WorkerState>) -> AppResult<Response> {
    Ok(json_response(
        StatusCode::OK,
        accounts::list_users(&state.pool).await?,
    ))
}

async fn hash_password(state: &WorkerState, password: String) -> AppResult<String> {
    admin_auth::validate_password(&password)
        .map_err(|error| AppError::BadRequest(error.to_string()))?;
    password_work(state, move || {
        admin_auth::hash_password(&password).map_err(|error| AppError::Internal(error.into()))
    })
    .await
}

async fn create_user(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractJson(credentials): ContractJson<Credentials>,
) -> AppResult<Response> {
    let username = admin_auth::normalize_administrator_username(&credentials.username)
        .map_err(|error| AppError::BadRequest(error.to_string()))?;
    let encoded = hash_password(&state, credentials.password).await?;
    let user = accounts::create_user(&state.pool, username, &encoded, &actor.subject).await?;
    Ok(json_response(StatusCode::CREATED, user))
}

async fn reset_user_password(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<Uuid>,
    ContractJson(reset): ContractJson<PasswordReset>,
) -> AppResult<StatusCode> {
    let encoded = hash_password(&state, reset.password).await?;
    accounts::reset_user_password(&state.pool, id, &encoded, &actor.subject).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_user(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<Uuid>,
) -> AppResult<StatusCode> {
    let affected = accounts::delete_user(&state.pool, id, &actor.subject).await?;
    for device in affected {
        state.operations.wake_for_device(&device).notify_one();
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn enroll(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    ContractJson(value): ContractJson<EnrollmentRequest>,
) -> AppResult<Response> {
    require_client_channel(&headers)?;
    validate_instance_name(&value.name)?;
    db::validate_token(&value.credential)?;
    if value.installation_id.is_nil() {
        return Err(AppError::BadRequest("安装身份无效".into()));
    }
    if value.role != InstanceRole::Controller {
        return Err(AppError::BadRequest("被控服务使用设备激活".into()));
    }
    let account = verify_credentials(&state, &value.username, value.password).await?;
    let (binding, affected) = accounts::enroll_affected(
        &state.pool,
        &state.secrets,
        &account,
        accounts::Enrollment {
            installation_id: value.installation_id,
            credential: &value.credential,
            name: &value.name,
            role: value.role,
        },
        state.compact_policy,
    )
    .await?;
    state.compact_wakes.notify(&affected);
    Ok(json_response(StatusCode::OK, binding))
}

pub(super) async fn issue_host_activation(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    ContractJson(value): ContractJson<HostActivationRequest>,
) -> AppResult<Response> {
    require_client_channel(&headers)?;
    if value.installation_id.is_nil() {
        return Err(AppError::BadRequest("安装身份无效".into()));
    }
    db::validate_token(&value.credential_sha256)?;
    let mut digest = [0; 32];
    hex::decode_to_slice(&value.credential_sha256, &mut digest)
        .expect("validated 32-byte hex digest");
    let activation = accounts::issue_host_activation(
        &state.pool,
        &token_digest(&headers)?,
        value.installation_id,
        &digest,
    )
    .await?;
    Ok(json_response(StatusCode::OK, activation))
}

pub(super) async fn redeem_host_activation(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    ContractJson(value): ContractJson<RedeemHostActivationRequest>,
) -> AppResult<Response> {
    require_client_channel(&headers)?;
    db::validate_token(&value.ticket)?;
    db::validate_token(&value.credential)?;
    let (binding, affected) = accounts::redeem_host_activation(
        &state.pool,
        &state.secrets,
        &value.ticket,
        value.installation_id,
        &value.credential,
    )
    .await?;
    for endpoint in affected {
        state.operations.wake_for_device(&endpoint).notify_one();
    }
    Ok(json_response(StatusCode::OK, binding))
}

pub(super) async fn device_grants(
    State(state): State<WorkerState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    require_client_channel(&headers)?;
    let token = token_digest(&headers)?;
    let users = accounts::host_grants(&state.pool, &token).await?;
    Ok(json_response(StatusCode::OK, SharedUsers { users }))
}

pub(super) async fn set_device_grant(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    ContractPath(username): ContractPath<String>,
    ContractJson(value): ContractJson<DeviceGrantRequest>,
) -> AppResult<StatusCode> {
    require_client_channel(&headers)?;
    let token = token_digest(&headers)?;
    let username = admin_auth::normalize_administrator_username(&username)
        .map_err(|error| AppError::BadRequest(error.to_string()))?;
    let affected = accounts::set_host_grant(&state.pool, &token, &username, value.allowed).await?;
    for device in affected {
        state.operations.wake_for_device(&device).notify_one();
    }
    Ok(StatusCode::NO_CONTENT)
}

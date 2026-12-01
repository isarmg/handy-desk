use super::{InternalIdentity, WorkerState, bearer_token, clients::require_client_channel};
use crate::{
    AppError, AppResult,
    db::{self, accounts},
    model::validate_instance_name,
};
use axum::{
    Json, Router,
    extract::{Extension, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use device_management_protocol::{InstanceRole, MAX_ACCESS_PEERS};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use xcss::{
    admin_auth::{self, AdministratorOriginMode},
    admin_core::AuthenticationStateError,
    server_cli::{ContractJson, ContractPath},
};

pub(super) fn web_router() -> Router<WorkerState> {
    Router::new()
        .route("/account/register", post(register))
        .route("/account/login", post(login))
        .route("/account/logout", post(logout))
        .route("/account", get(current))
        .route("/account/devices", get(devices))
        .route("/account/grants", get(grants))
        .route("/account/grants/{username}", put(replace_grants))
        .layer(middleware::from_fn(check_browser_origin))
}

pub(super) fn admin_router() -> Router<WorkerState> {
    Router::new()
        .route("/users", get(list_users).post(create_user))
        .route("/users/{id}", delete(delete_user))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    username: String,
    password: String,
}

#[derive(Serialize)]
struct AccountName {
    username: String,
}

#[derive(Serialize)]
struct LoginSession {
    username: String,
    token: String,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantsRequest {
    device_ids: Vec<Uuid>,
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

async fn check_browser_origin(request: Request, next: Next) -> AppResult<Response> {
    let headers = request.headers();
    if headers.contains_key(header::ORIGIN) {
        let values = |name| {
            headers
                .get_all(name)
                .iter()
                .map(axum::http::HeaderValue::as_bytes)
                .collect::<Vec<_>>()
        };
        let invalid = || AppError::Forbidden("请求来源不匹配".into());
        let mut hosts = values("host");
        if let Some(authority) = request.uri().authority() {
            if !hosts.is_empty() {
                return Err(invalid());
            }
            hosts.push(authority.as_str().as_bytes());
        }
        admin_auth::require_administrator_same_origin(
            AdministratorOriginMode::SameOrigin,
            &values("origin"),
            &hosts,
            &values("sec-fetch-site"),
        )
        .map_err(|_| invalid())?;
    }
    Ok(next.run(request).await)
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
) -> AppResult<(String, String)> {
    admit_attempt(state)?;
    let username = admin_auth::normalize_administrator_username(username)
        .map_err(|_| AppError::Unauthorized)?;
    let record = accounts::password_record(&state.pool, &username).await?;
    let account_id = password_work(state, move || {
        const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$MDEyMzQ1Njc4OWFiY2RlZg$5ZQ3RjSgS3eazD2qv8ZO2Cm50ONQ2RplT/MMLbScSMU";
        let hash = record.as_ref().map_or(DUMMY_PASSWORD_HASH, |r| &r.password_hash);
        let verified = admin_auth::verify_password(&password, hash);
        record.filter(|_| verified).map(|r| r.account_id).ok_or(AppError::Unauthorized)
    }).await?;
    Ok((username, account_id))
}

async fn add_account(
    state: &WorkerState,
    credentials: Credentials,
    administrator: Option<&str>,
) -> AppResult<accounts::User> {
    let username = admin_auth::normalize_administrator_username(&credentials.username)
        .map_err(|error| AppError::BadRequest(error.to_string()))?;
    admin_auth::validate_password(&credentials.password)
        .map_err(|error| AppError::BadRequest(error.to_string()))?;
    if administrator.is_none() {
        admit_attempt(state)?;
    }
    let encoded = password_work(state, move || {
        admin_auth::hash_password(&credentials.password)
            .map_err(|error| AppError::Internal(error.into()))
    })
    .await?;
    accounts::register(&state.pool, username, &encoded, administrator).await
}

async fn register(
    State(state): State<WorkerState>,
    ContractJson(credentials): ContractJson<Credentials>,
) -> AppResult<Response> {
    let user = add_account(&state, credentials, None).await?;
    Ok(json_response(
        StatusCode::CREATED,
        AccountName {
            username: user.username,
        },
    ))
}

async fn list_users(State(state): State<WorkerState>) -> AppResult<Response> {
    Ok(json_response(
        StatusCode::OK,
        accounts::list_users(&state.pool).await?,
    ))
}

async fn create_user(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractJson(credentials): ContractJson<Credentials>,
) -> AppResult<Response> {
    let user = add_account(&state, credentials, Some(&actor.subject)).await?;
    Ok(json_response(StatusCode::CREATED, user))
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

async fn login(
    State(state): State<WorkerState>,
    ContractJson(value): ContractJson<Credentials>,
) -> AppResult<Response> {
    let (username, account_id) =
        verify_credentials(&state, &value.username, value.password).await?;
    let token = accounts::start_session(&state.pool, &account_id).await?;
    Ok(json_response(
        StatusCode::OK,
        LoginSession { username, token },
    ))
}

async fn logout(State(state): State<WorkerState>, headers: HeaderMap) -> AppResult<StatusCode> {
    let token = token_digest(&headers)?;
    accounts::end_session(&state.pool, &token).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn current(State(state): State<WorkerState>, headers: HeaderMap) -> AppResult<Response> {
    let token = token_digest(&headers)?;
    let mut tx = state.pool.begin().await?;
    let account = accounts::session(&mut tx, &token).await?;
    tx.commit().await?;
    Ok(json_response(StatusCode::OK, account))
}

async fn devices(State(state): State<WorkerState>, headers: HeaderMap) -> AppResult<Response> {
    let token = token_digest(&headers)?;
    let mut tx = state.pool.begin().await?;
    let account = accounts::session(&mut tx, &token).await?;
    let devices = accounts::list_devices(&mut tx, &account.account_id).await?;
    tx.commit().await?;
    Ok(json_response(StatusCode::OK, devices))
}

async fn grants(State(state): State<WorkerState>, headers: HeaderMap) -> AppResult<Response> {
    let token = token_digest(&headers)?;
    let mut tx = state.pool.begin().await?;
    let account = accounts::session(&mut tx, &token).await?;
    let grants = accounts::list_grants(&mut tx, &account.account_id).await?;
    tx.commit().await?;
    Ok(json_response(StatusCode::OK, grants))
}

async fn replace_grants(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    ContractPath(recipient): ContractPath<String>,
    ContractJson(mut value): ContractJson<GrantsRequest>,
) -> AppResult<StatusCode> {
    let token = token_digest(&headers)?;
    let recipient = admin_auth::normalize_administrator_username(&recipient)
        .map_err(|error| AppError::BadRequest(error.to_string()))?;
    if value.device_ids.len() > MAX_ACCESS_PEERS {
        return Err(AppError::BadRequest(format!(
            "每次最多可共享 {MAX_ACCESS_PEERS} 个设备"
        )));
    }
    value.device_ids.sort_unstable();
    if value.device_ids.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(AppError::BadRequest("共享的设备不能重复".into()));
    }
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let account = accounts::session(&mut tx, &token).await?;
    let affected = accounts::replace_grants(
        &mut tx,
        &account.account_id,
        &recipient,
        value.device_ids,
        state.compact_policy,
    )
    .await?;
    tx.commit().await?;
    state
        .compact_wakes
        .notify(&affected.into_iter().collect::<Vec<_>>());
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
    let (_, account_id) = verify_credentials(&state, &value.username, value.password).await?;
    let (binding, affected) = accounts::enroll_affected(
        &state.pool,
        &state.secrets,
        &account_id,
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

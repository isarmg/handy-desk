use super::{InternalIdentity, WorkerState};
use crate::{
    AppResult, db,
    model::{
        ClientAuthorization, CreateDeviceRequest, DeviceName, DeviceView, UpdateClientAuthorization,
    },
};
use axum::{
    Json, Router,
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use xcss::server_cli::{ContractJson, ContractPath};

pub(super) fn routes() -> Router<WorkerState> {
    Router::new()
        .route("/rustdesk/devices", get(devices).post(create_device))
        .route(
            "/rustdesk/devices/{id}",
            patch(rename_device).delete(delete_device),
        )
        .route(
            "/rustdesk/devices/{id}/authorization",
            get(device_authorization).put(update_device_authorization),
        )
        .route(
            "/rustdesk/devices/{id}/pairing",
            axum::routing::delete(cancel_pairing),
        )
        .route("/rustdesk/devices/{id}/revoke", post(revoke_device))
        .route(
            "/rustdesk/devices/{id}/access",
            get(device_access).put(update_device_access),
        )
}

async fn devices(State(state): State<WorkerState>) -> AppResult<Json<Vec<DeviceView>>> {
    Ok(Json(db::list_devices(&state.pool).await?))
}
async fn create_device(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractJson(value): ContractJson<CreateDeviceRequest>,
) -> AppResult<Response> {
    let name = value.name.as_deref().unwrap_or("新实例");
    let ticket = db::create_device_with_backend(
        &state.pool,
        &state.secrets,
        name,
        value.role,
        value.backend,
        &actor.subject,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        [("cache-control", "no-store")],
        Json(ticket),
    )
        .into_response())
}
async fn device_authorization(
    State(state): State<WorkerState>,
    ContractPath(id): ContractPath<String>,
) -> AppResult<Response> {
    Ok((
        [("cache-control", "no-store")],
        Json(ClientAuthorization {
            manager_id: db::manager_id(&state.pool).await?.to_string(),
            device_id: id.clone(),
            authorization_code: db::get_authorization(&state.pool, &state.secrets, &id).await?,
        }),
    )
        .into_response())
}
async fn device_access(
    State(state): State<WorkerState>,
    ContractPath(id): ContractPath<String>,
) -> AppResult<Response> {
    Ok((
        [("cache-control", "no-store")],
        Json(crate::access::rules(&state.pool, &id).await?),
    )
        .into_response())
}
async fn update_device_access(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
    ContractJson(value): ContractJson<crate::access::UpdateAccessRules>,
) -> AppResult<Response> {
    Ok((
        [("cache-control", "no-store")],
        Json(crate::access::replace_rules(&state.pool, &id, value, &actor.subject).await?),
    )
        .into_response())
}
async fn update_device_authorization(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
    ContractJson(value): ContractJson<UpdateClientAuthorization>,
) -> AppResult<Response> {
    Ok((
        [("cache-control", "no-store")],
        Json(ClientAuthorization {
            manager_id: db::manager_id(&state.pool).await?.to_string(),
            device_id: id.clone(),
            authorization_code: db::rotate_authorization(
                &state.pool,
                &state.secrets,
                &id,
                &value.authorization_code,
                &actor.subject,
            )
            .await?,
        }),
    )
        .into_response())
}
async fn cancel_pairing(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
) -> AppResult<StatusCode> {
    db::cancel_pairing(&state.pool, &id, &actor.subject).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn rename_device(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
    ContractJson(value): ContractJson<DeviceName>,
) -> AppResult<Json<DeviceView>> {
    Ok(Json(
        db::rename(&state.pool, &id, &value.name, &actor.subject).await?,
    ))
}
async fn revoke_device(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
) -> AppResult<StatusCode> {
    db::revoke(&state.pool, &id, &actor.subject).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn delete_device(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
) -> AppResult<StatusCode> {
    db::delete_device(&state.pool, &id, &actor.subject).await?;
    Ok(StatusCode::NO_CONTENT)
}

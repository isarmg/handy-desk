use super::{HistoryReadPermit, InternalIdentity, WorkerState};
use crate::{
    AppError, AppResult,
    model::OperationResolutionRequest,
    operations::{OperationSummary, OperationView},
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Extension, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use device_management_protocol::Command;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::timeout;
use xcss::server_cli::{ContractJson, ContractPath};

pub(super) fn routes() -> Router<WorkerState> {
    Router::new()
        .route(
            "/rustdesk/devices/{id}/tasks",
            get(device_tasks).post(submit_task),
        )
        .route(
            "/rustdesk/devices/{id}/tasks/summary",
            get(device_task_summary),
        )
        .route(
            "/rustdesk/devices/{id}/tasks/calendar",
            get(device_task_calendar),
        )
        .route("/rustdesk/operations/{id}", get(operation_get))
        .route("/rustdesk/operations/{id}/resolve", post(operation_resolve))
}

struct TaskPageOwner {
    bytes: Vec<u8>,
    _permit: HistoryReadPermit,
}
impl AsRef<[u8]> for TaskPageOwner {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
pub(super) fn task_page_response(bytes: Vec<u8>, permit: HistoryReadPermit) -> Response {
    let bytes = Bytes::from_owner(TaskPageOwner {
        bytes,
        _permit: permit,
    });
    let stream = futures_util::stream::unfold((bytes, 0usize), |(bytes, offset)| async move {
        if offset == bytes.len() {
            return None;
        }
        let end = (offset + 16 * 1024).min(bytes.len());
        let chunk = bytes.slice(offset..end);
        Some((Ok::<_, std::convert::Infallible>(chunk), (bytes, end)))
    });
    let mut response = Body::from_stream(stream).into_response();
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store, private, max-age=0"),
    );
    response
}
async fn device_tasks(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
    xcss::server_cli::ContractQuery(query): xcss::server_cli::ContractQuery<TaskListQuery>,
) -> AppResult<Response> {
    query.validate()?;
    let permit = state.history_reads.acquire(&id)?;
    let task = tokio::spawn(async move {
        let bytes = if query.recent.is_some() {
            serde_json::to_vec(
                &state
                    .operations
                    .recent_for_actor(&actor.subject, &id)
                    .await?,
            )
        } else if let (Some(start), Some(end)) = (&query.start_date, &query.end_date) {
            serde_json::to_vec(
                &state
                    .operations
                    .history_range_for_actor(
                        &actor.subject,
                        &id,
                        start,
                        end,
                        query.cursor.as_deref(),
                    )
                    .await?,
            )
        } else {
            serde_json::to_vec(
                &state
                    .operations
                    .history_for_actor(
                        &actor.subject,
                        &id,
                        query.date.as_deref(),
                        query.cursor.as_deref(),
                    )
                    .await?,
            )
        }
        .map_err(|error| AppError::Internal(error.into()))?;
        if bytes.len() > 8 * 1024 * 1024 {
            return Err(AppError::Internal(anyhow::anyhow!(
                "stored task page exceeds response limit"
            )));
        }
        Ok::<_, AppError>(task_page_response(bytes, permit))
    });
    timeout(Duration::from_secs(5), task)
        .await
        .map_err(|_| AppError::TooManyRequests { retry_after: 1 })?
        .map_err(|error| AppError::Internal(error.into()))?
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskListQuery {
    recent: Option<u16>,
    date: Option<String>,
    start_date: Option<String>,
    end_date: Option<String>,
    cursor: Option<String>,
}
impl TaskListQuery {
    pub(super) fn validate(&self) -> AppResult<()> {
        match (
            &self.recent,
            &self.date,
            &self.start_date,
            &self.end_date,
            &self.cursor,
        ) {
            (Some(50), None, None, None, None) => {}
            (None, Some(date), None, None, _) => {
                crate::operations::server_date_bounds(date)?;
            }
            (None, None, Some(start), Some(end), _) => {
                crate::operations::server_date_range_bounds(start, end)?;
            }
            _ => return Err(AppError::BadRequest("无效的任务日志查询参数".into())),
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct TaskCalendar {
    today: String,
}
async fn device_task_calendar() -> Json<TaskCalendar> {
    Json(TaskCalendar {
        today: Utc::now().format("%Y-%m-%d").to_string(),
    })
}
async fn device_task_summary(
    State(state): State<WorkerState>,
    ContractPath(id): ContractPath<String>,
) -> AppResult<Json<OperationSummary>> {
    Ok(Json(state.operations.summary_for_device(&id).await?))
}
async fn submit_task(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
    headers: HeaderMap,
    ContractJson(command): ContractJson<Command>,
) -> AppResult<(StatusCode, Json<OperationView>)> {
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::BadRequest("缺少 Idempotency-Key".into()))?;
    crate::operations::validate_idempotency_key(key)?;
    let key = key.to_owned();
    let admission = state.task_writes.acquire(&id)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(
            run_admitted_task_write(admission, async move {
                state
                    .operations
                    .enqueue(&actor.subject, &id, &key, command)
                    .await
            })
            .await?,
        ),
    ))
}
pub(super) async fn run_admitted_task_write<T: Send + 'static>(
    admission: HistoryReadPermit,
    write: impl std::future::Future<Output = AppResult<T>> + Send + 'static,
) -> AppResult<T> {
    // HTTP cancellation cannot release a write slot while its SQLite worker is
    // still executing or closing. A retry uses the same durable idempotency key.
    let task = tokio::spawn(async move {
        let _admission = admission;
        write.await
    });
    timeout(Duration::from_secs(6), task)
        .await
        .map_err(|_| AppError::TooManyRequests { retry_after: 1 })?
        .map_err(|error| AppError::Internal(error.into()))?
}
async fn operation_get(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
) -> AppResult<Json<OperationView>> {
    Ok(Json(
        state.operations.get_for_actor(&actor.subject, &id).await?,
    ))
}
async fn operation_resolve(
    State(state): State<WorkerState>,
    Extension(actor): Extension<InternalIdentity>,
    ContractPath(id): ContractPath<String>,
    ContractJson(value): ContractJson<OperationResolutionRequest>,
) -> AppResult<Json<OperationView>> {
    Ok(Json(
        state
            .operations
            .resolve_for_actor(&actor.subject, &id, value.resolution)
            .await?,
    ))
}

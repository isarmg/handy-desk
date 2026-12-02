mod accounts;
mod clients;
mod devices;
mod tasks;

use clients::{
    client_access, client_connect, client_identity, client_unbind, enroll, resolve_pairing,
};

use crate::{
    AppError, AppResult,
    crypto::SecretBox,
    operations::OperationManager,
    release_contract::{API_NAMESPACE, API_VERSION_PREFIX},
};
use axum::{
    Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use device_management_protocol::MAX_MESSAGE_BYTES;
use server_foundation::{
    admin_auth::AdministratorOriginMode, admin_core::AdministratorService,
    admin_sqlite::SqliteAdministratorStore,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

fn bearer_token(headers: &HeaderMap) -> AppResult<&str> {
    let authorization = headers.get_all(header::AUTHORIZATION);
    let mut values = authorization.iter();
    let token = values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    if values.next().is_some() {
        return Err(AppError::Unauthorized);
    }
    Ok(token)
}

#[derive(Clone)]
pub struct WorkerState {
    pub pool: sqlx::SqlitePool,
    pub secrets: SecretBox,
    administrator_service: Arc<AdministratorService<SqliteAdministratorStore>>,
    administrator_origin_mode: AdministratorOriginMode,
    account_attempts: Arc<server_foundation::admin_core::AuthenticationState>,
    account_password_slots: Arc<Semaphore>,
    operations: OperationManager,
    compact_policy: bool,
    compact_wakes: CompactWakes,
    web_directory: Option<Arc<server_foundation::web_assets::DirectoryAssets>>,
    client_slots: HistoryReads,
    history_reads: HistoryReads,
    task_writes: HistoryReads,
}
#[derive(Clone, Debug, Eq, PartialEq)]
struct InternalIdentity {
    subject: String,
}
impl WorkerState {
    pub fn new(
        pool: sqlx::SqlitePool,
        secrets: SecretBox,
        _production: bool,
        static_dir: impl Into<Option<PathBuf>>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            administrator_service: Arc::new(AdministratorService::new(
                SqliteAdministratorStore::new(pool.clone()),
            )),
            administrator_origin_mode: AdministratorOriginMode::SameOrigin,
            account_attempts: Arc::new(server_foundation::admin_core::AuthenticationState::new()),
            account_password_slots: Arc::new(Semaphore::new(2)),
            operations: OperationManager::new(pool.clone(), secrets.clone()),
            compact_policy: false,
            compact_wakes: CompactWakes::default(),
            pool,
            secrets,
            web_directory: static_dir
                .into()
                .map(server_foundation::web_assets::DirectoryAssets::new)
                .transpose()?
                .map(Arc::new),
            client_slots: HistoryReads::with_capacity(256),
            history_reads: HistoryReads::new(),
            task_writes: HistoryReads::new(),
        })
    }
    /// Explicit opt-in for current compact policy confirmations with a 30-second lease.
    pub fn with_compact_policy(mut self) -> Self {
        self.compact_policy = true;
        self
    }

    async fn wake_compact_presence_peers(&self, source: &str) -> AppResult<()> {
        let mut tx = self.pool.begin().await?;
        let mut affected = crate::db::policy_consumers(&mut tx, source, true).await?;
        tx.commit().await?;
        affected.retain(|device| device != source);
        self.compact_wakes.notify(&affected);
        Ok(())
    }

    pub fn operation_manager(&self) -> &OperationManager {
        &self.operations
    }
}
#[derive(Clone, Default)]
struct CompactWakes(Arc<Mutex<HashMap<String, Weak<Notify>>>>);

struct CompactRegistration<'a> {
    registry: &'a CompactWakes,
    device: &'a str,
}

impl CompactWakes {
    fn register<'a>(&'a self, device: &'a str, wake: &Arc<Notify>) -> CompactRegistration<'a> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(device.to_owned(), Arc::downgrade(wake));
        CompactRegistration {
            registry: self,
            device,
        }
    }

    fn notify(&self, devices: &[String]) {
        if devices.is_empty() {
            return;
        }
        // Complete the wake before the registration can be retired and a v4 successor admitted.
        let watching = self.0.lock().unwrap_or_else(|error| error.into_inner());
        for device in devices {
            if let Some(wake) = watching.get(device).and_then(Weak::upgrade) {
                wake.notify_one();
            }
        }
    }
}

impl Drop for CompactRegistration<'_> {
    fn drop(&mut self) {
        self.registry
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(self.device);
    }
}

const ADMIN_SESSION_NAMESPACE: &str = "management";

pub fn router(
    state: WorkerState,
    runtime: server_foundation::server_runtime::RuntimeHandle,
) -> anyhow::Result<Router> {
    let protected = devices::routes()
        .merge(tasks::routes())
        .merge(accounts::admin_router())
        .layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), authenticate));
    let api = Router::new()
        .nest(API_VERSION_PREFIX, protected)
        .fallback(|| async { AppError::NotFound("Not Found".into()) });
    let platform = server_foundation::server_runtime::platform_router(
        runtime,
        ADMIN_SESSION_NAMESPACE,
        state.administrator_origin_mode,
        Arc::clone(&state.administrator_service),
    )?;
    let client = Router::new()
        .route(
            "/device-management/v4/account/enroll",
            post(accounts::enroll),
        )
        .route(
            device_management_protocol::HOST_ACTIVATION_PATH,
            post(accounts::issue_host_activation),
        )
        .route(
            device_management_protocol::REDEEM_HOST_ACTIVATION_PATH,
            post(accounts::redeem_host_activation),
        )
        .route(
            "/device-management/v4/sharing",
            get(accounts::device_grants),
        )
        .route(
            "/device-management/v4/sharing/{username}",
            put(accounts::set_device_grant),
        )
        .route(device_management_protocol::ENROLL_PATH, post(enroll))
        .route(
            device_management_protocol::PAIRING_PATH,
            post(resolve_pairing),
        )
        .route(
            device_management_protocol::IDENTITY_PATH,
            get(client_identity),
        )
        .route(device_management_protocol::ACCESS_PATH, get(client_access))
        .route(device_management_protocol::UNBIND_PATH, post(client_unbind))
        .route(
            device_management_protocol::CONNECT_PATH,
            get(client_connect),
        );
    Ok(Router::new()
        .nest(API_NAMESPACE, api)
        .merge(client)
        .layer(DefaultBodyLimit::max(16 * 1024))
        .fallback(
            |State(state): State<WorkerState>, request: Request| async move {
                let path = request.uri().path();
                if path == device_management_protocol::CLIENT_NAMESPACE
                    || path
                        .strip_prefix(device_management_protocol::CLIENT_NAMESPACE)
                        .is_some_and(|suffix| suffix.starts_with('/'))
                {
                    return AppError::NotFound("Not Found".into()).into_response();
                }
                crate::web_assets::response(
                    state.web_directory.as_deref(),
                    request.uri().path(),
                    request.method(),
                    request.headers(),
                )
            },
        )
        .with_state(state)
        .merge(platform)
        .method_not_allowed_fallback(|| async { AppError::MethodNotAllowed })
        .layer(axum::middleware::from_fn(log_request))
        .layer(axum::middleware::from_fn(
            server_foundation::server_cli::request_context_middleware,
        )))
}
async fn authenticate(
    State(state): State<WorkerState>,
    mut request: Request,
    next: Next,
) -> Response {
    let identity = match server_foundation::admin_axum::authenticate_request(
        &state.administrator_service,
        request.headers(),
        request.uri(),
        request.method(),
        ADMIN_SESSION_NAMESPACE,
        state.administrator_origin_mode,
    )
    .await
    {
        Ok(identity) => identity,
        Err(response) => return *response,
    };
    request.extensions_mut().insert(InternalIdentity {
        subject: identity.administrator_id.to_string(),
    });
    next.run(request).await
}

// Do not queue readers behind a busy device. The permits follow the database task and
// response body, so a timed-out query or a slow reader cannot allocate another page.
#[derive(Clone)]
struct HistoryReads {
    global: Arc<Semaphore>,
    devices: Arc<Mutex<HashMap<String, Weak<Semaphore>>>>,
}
struct HistoryReadPermit {
    _global: OwnedSemaphorePermit,
    _device: OwnedSemaphorePermit,
}
impl HistoryReads {
    fn new() -> Self {
        Self::with_capacity(4)
    }
    fn with_capacity(capacity: usize) -> Self {
        Self {
            global: Arc::new(Semaphore::new(capacity)),
            devices: Arc::new(Mutex::new(HashMap::new())),
        }
    }
    fn acquire(&self, device: &str) -> AppResult<HistoryReadPermit> {
        let busy = || AppError::TooManyRequests { retry_after: 1 };
        let global = self
            .global
            .clone()
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let semaphore = {
            let mut devices = self
                .devices
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            devices.retain(|_, value| value.strong_count() > 0);
            if let Some(value) = devices.get(device).and_then(Weak::upgrade) {
                value
            } else {
                let value = Arc::new(Semaphore::new(1));
                devices.insert(device.to_owned(), Arc::downgrade(&value));
                value
            }
        };
        let device = semaphore.try_acquire_owned().map_err(|_| busy())?;
        Ok(HistoryReadPermit {
            _global: global,
            _device: device,
        })
    }
}

// TLS is provided by the deployment entry point. Device requests use their own
// credentials and do not share the browser session channel.
async fn log_request(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use tracing::Instrument;
    let request_id = request
        .extensions()
        .get::<server_foundation::contracts::RequestId>()
        .map(|value| value.as_str().to_owned())
        .unwrap_or_default();
    let span = tracing::info_span!("http.request", request_id = request_id.as_str());
    async move {
        let started = std::time::Instant::now();
        let response = next.run(request).await;
        tracing::info!(
            event = "management.http.completed",
            component = "http",
            status = response.status().as_u16() as u64,
            duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
        );
        response
    }
    .instrument(span)
    .await
}

#[cfg(test)]
mod tests;

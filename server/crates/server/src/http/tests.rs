use super::{
    ADMIN_SESSION_NAMESPACE, HistoryReads, WorkerState,
    clients::{require_client_channel, result_completes_pending},
    router,
    tasks::{TaskListQuery, run_admitted_task_write, task_page_response},
};
use crate::{AppError, crypto::SecretBox, db};
use axum::{
    Router,
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
};
use chrono::Utc;
use device_management_protocol::{ClientMessage, ManagerMessage, WEBSOCKET_SUBPROTOCOL};
use http_body_util::BodyExt;
use serde_json::Value;
use server_foundation::{
    admin_core::AdministratorService, admin_sqlite::SqliteAdministratorStore, error::ErrorEnvelope,
};
use sqlx::sqlite::SqlitePoolOptions;
use std::{path::PathBuf, time::Duration};
use tokio::time::timeout;
use tower::ServiceExt;

#[test]
fn old_result_cannot_release_a_newly_dispatched_inspection() {
    assert!(!result_completes_pending(Some("inspect"), true, "inspect"));
    assert!(!result_completes_pending(Some("inspect"), true, "other"));
    assert!(result_completes_pending(Some("inspect"), false, "inspect"));
    assert!(!result_completes_pending(Some("inspect"), false, "other"));
    assert!(!result_completes_pending(None, false, "inspect"));
}

#[test]
fn hello_adopted_execution_can_complete_without_a_new_inspection_start() {
    assert!(result_completes_pending(Some("adopted"), false, "adopted"));
}

#[test]
fn log_range_query_validates_before_history_admission() {
    use serde_json::json;
    for value in [
        json!({}),
        json!({"start_date":"2022-02-01"}),
        json!({"end_date":"2023-02-02"}),
        json!({"date":"2022-02-01","start_date":"2022-02-01","end_date":"2023-02-02"}),
        json!({"recent":50,"start_date":"2022-02-01","end_date":"2023-02-02"}),
        json!({"start_date":"2023-02-02","end_date":"2022-02-01"}),
        json!({"start_date":"2022-02-29","end_date":"2023-02-02"}),
        json!({"start_date":"0000-01-01","end_date":"2023-02-02"}),
    ] {
        let query: TaskListQuery = serde_json::from_value(value).unwrap();
        assert!(query.parse().is_err());
    }
    for value in [
        json!({"date":"2024-02-29"}),
        json!({"start_date":"2022-02-01","end_date":"2023-02-02"}),
        json!({"recent":50}),
    ] {
        let query: TaskListQuery = serde_json::from_value(value).unwrap();
        assert!(query.parse().is_ok());
    }
}

#[tokio::test]
async fn cancelled_http_write_retains_its_instance_slot_until_the_worker_finishes() {
    let writes = HistoryReads::new();
    let (started, running) = tokio::sync::oneshot::channel();
    let (complete, done) = tokio::sync::oneshot::channel();
    let caller = tokio::spawn(run_admitted_task_write(
        writes.acquire("cancelled-device").unwrap(),
        async move {
            started.send(()).unwrap();
            done.await.unwrap();
            Ok(())
        },
    ));
    running.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert!(matches!(
        writes.acquire("cancelled-device"),
        Err(AppError::TooManyRequests { .. })
    ));
    let unaffected = writes.acquire("unaffected-device").unwrap();
    complete.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if writes.acquire("cancelled-device").is_ok() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(unaffected);
}

#[tokio::test]
async fn historical_read_admission_is_per_device_global_and_held_by_the_response_body() {
    let reads = HistoryReads::new();
    let response = task_page_response(
        vec![b' '; 32 * 1024],
        reads.acquire("noisy-device").unwrap(),
    );
    assert!(matches!(
        reads.acquire("noisy-device"),
        Err(AppError::TooManyRequests { .. })
    ));
    let second = reads.acquire("second-device").unwrap();
    let third = reads.acquire("third-device").unwrap();
    let fourth = reads.acquire("fourth-device").unwrap();
    assert!(matches!(
        reads.acquire("fifth-device"),
        Err(AppError::TooManyRequests { .. })
    ));
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .len(),
        32 * 1024
    );
    let resumed = reads.acquire("noisy-device").unwrap();
    drop((second, third, fourth, resumed));
    let permit = reads.acquire("different-device").unwrap();
    assert_eq!(reads.devices.lock().unwrap().len(), 1);
    let response = task_page_response(vec![0; 32 * 1024], permit);
    drop(response);
    assert!(reads.acquire("different-device").is_ok());
}

#[tokio::test]
async fn historical_read_permit_follows_a_retained_chunk_after_body_drop() {
    let reads = HistoryReads::new();
    let mut body =
        task_page_response(vec![0; 32 * 1024], reads.acquire("held-chunk").unwrap()).into_body();
    let chunk = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(chunk.len(), 16 * 1024);
    drop(body);
    assert!(matches!(
        reads.acquire("held-chunk"),
        Err(AppError::TooManyRequests { .. })
    ));
    drop(chunk);
    assert!(reads.acquire("held-chunk").is_ok());
}

#[test]
fn websocket_admission_rejects_duplicate_devices_without_using_another_instances_slot() {
    let slots = HistoryReads::with_capacity(256);
    let first = slots.acquire("first-device").unwrap();
    assert!(matches!(
        slots.acquire("first-device"),
        Err(AppError::TooManyRequests { .. })
    ));
    let other = slots.acquire("other-device").unwrap();
    assert_eq!(slots.global.available_permits(), 254);
    drop(first);
    assert!(slots.acquire("first-device").is_ok());
    drop(other);
}

fn test_static_dir() -> Option<PathBuf> {
    None
}

fn test_runtime() -> server_foundation::server_runtime::RuntimeHandle {
    server_foundation::server_runtime::platform_handle(
        server_foundation::server_runtime::ProductDescriptor {
            id: "handy-desk-server".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            common_revision: env!("HANDY_DESK_SERVER_SOURCE_REVISION").to_owned(),
            profile: "server-control-plane".to_owned(),
            capabilities: vec!["embedded-web".into(), "server-runtime".to_owned()],
        },
    )
    .unwrap()
}

async fn test_state() -> WorkerState {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db::initialize_empty(&pool).await.unwrap();
    WorkerState::new(
        pool,
        SecretBox::new("test", [2; 32]).unwrap(),
        false,
        test_static_dir(),
    )
    .unwrap()
}

async fn test_router() -> Router {
    router(test_state().await, test_runtime()).unwrap()
}

#[tokio::test]
async fn legacy_web_account_and_administrator_registration_routes_are_unavailable() {
    let app = test_router().await;
    for (method, path) in [
        (Method::POST, "/api/v1/account/register"),
        (Method::POST, "/api/v1/account/login"),
        (Method::POST, "/api/v1/account/logout"),
        (Method::GET, "/api/v1/account"),
        (Method::GET, "/api/v1/account/devices"),
        (Method::GET, "/api/v1/account/grants"),
        (Method::PUT, "/api/v1/account/grants/user%40example.test"),
        (Method::POST, "/api/v1/auth/register"),
        (Method::POST, "/api/v1/platform/administrators"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"username":"new@example.test","password":"fixture-password-2026"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(
            !response.headers().contains_key(header::SET_COOKIE),
            "{path}"
        );
    }
}

async fn request(
    app: &Router,
    method: Method,
    path: &str,
    authorization: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = authorization {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        },
    )
}

async fn policy(app: &Router, token: &str) -> device_management_protocol::AccessPolicy {
    let (status, payload) = request(
        app,
        Method::GET,
        device_management_protocol::ACCESS_PATH,
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    serde_json::from_value(payload).unwrap()
}

async fn issue_activation(
    app: &Router,
    controller: &str,
    installation_id: uuid::Uuid,
    credential: &str,
) -> Value {
    let (status, body) = request(
        app,
        Method::POST,
        device_management_protocol::HOST_ACTIVATION_PATH,
        Some(controller),
        Some(serde_json::json!({"installation_id": installation_id,
            "credential_sha256": hex::encode(db::token_hash(credential))})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn redeem_activation(
    app: &Router,
    activation: &Value,
    installation_id: uuid::Uuid,
    credential: &str,
) -> (StatusCode, Value) {
    request(
        app,
        Method::POST,
        device_management_protocol::REDEEM_HOST_ACTIVATION_PATH,
        None,
        Some(
            serde_json::json!({"ticket":activation["ticket"], "installation_id":installation_id,
            "credential":credential}),
        ),
    )
    .await
}

#[tokio::test]
async fn native_account_enrollment_exposes_one_binding_with_separate_role_scopes() {
    use crate::db::accounts;
    use device_management_protocol::{IDENTITY_PATH, UNBIND_PATH};
    use serde_json::json;

    let state = test_state().await;
    let app = router(state.clone(), test_runtime()).unwrap();
    let password = "Long-account-password!";
    let encoded = server_foundation::admin_auth::hash_password(password).unwrap();
    for username in ["alice@example.test", "bob@example.test"] {
        accounts::create_user(&state.pool, username.into(), &encoded, "fixture-admin")
            .await
            .unwrap();
    }
    let enrollment = |username: &str, password: &str, role: &str, credential: &str| {
        request(
            &app,
            Method::POST,
            "/device-management/v4/account/enroll",
            None,
            Some(
                json!({"username":username,"password":password,"role":role,"name":role,
                "installation_id":uuid::Uuid::new_v4(),"credential":credential}),
            ),
        )
    };
    let primary = db::random_token();
    assert_eq!(
        enrollment(
            "alice@example.test",
            "Incorrect-password!",
            "controller",
            &primary
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        enrollment("alice@example.test", password, "controlled", &primary)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, binding) =
        enrollment("alice@example.test", password, "controller", &primary).await;
    assert_eq!(status, StatusCode::OK);
    let host = db::random_token();
    let installation = uuid::Uuid::new_v4();
    let activation = issue_activation(&app, &primary, installation, &host).await;
    assert_eq!(activation["binding"], binding);
    assert_eq!(
        redeem_activation(&app, &activation, installation, &db::random_token())
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        redeem_activation(&app, &activation, uuid::Uuid::new_v4(), &host)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    for _ in 0..2 {
        assert_eq!(
            redeem_activation(&app, &activation, installation, &host).await,
            (StatusCode::OK, binding.clone())
        );
    }
    for token in [&primary, &host] {
        assert_eq!(
            request(&app, Method::GET, IDENTITY_PATH, Some(token), None).await,
            (StatusCode::OK, binding.clone())
        );
        assert!(policy(&app, token).await.peers.is_empty());
    }

    let alice = db::random_token();
    let bob = db::random_token();
    for (username, token) in [("alice@example.test", &alice), ("bob@example.test", &bob)] {
        assert_eq!(
            enrollment(username, password, "controller", token).await.0,
            StatusCode::OK
        );
    }
    let host_policy = policy(&app, &host).await;
    let own = policy(&app, &alice).await;
    assert_eq!(own.peers.len(), 1);
    assert_eq!(host_policy.peers.len(), 1);
    assert_eq!(own.peers[0].binding, host_policy.binding);
    assert_eq!(host_policy.peers[0].binding, own.binding);
    assert_eq!(own.peers[0].session_key, host_policy.peers[0].session_key);
    assert!(policy(&app, &bob).await.peers.is_empty());
    assert_eq!(db::list_devices(&state.pool).await.unwrap().len(), 3);

    let recipient = "/device-management/v4/sharing/bob@example.test";
    assert_eq!(
        request(
            &app,
            Method::PUT,
            recipient,
            Some(&host),
            Some(json!({"allowed":true}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        policy(&app, &bob).await.peers[0].binding,
        host_policy.binding
    );
    assert_eq!(
        request(&app, Method::POST, UNBIND_PATH, Some(&host), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        redeem_activation(&app, &activation, installation, &host)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&app, Method::GET, IDENTITY_PATH, Some(&primary), None)
            .await
            .0,
        StatusCode::OK
    );

    let successor = db::random_token();
    let reattach = issue_activation(&app, &primary, installation, &successor).await;
    assert_eq!(
        redeem_activation(&app, &reattach, installation, &successor).await,
        (StatusCode::OK, binding)
    );
    assert_eq!(
        policy(&app, &bob).await.peers[0].binding,
        host_policy.binding
    );
    assert_eq!(
        request(&app, Method::POST, UNBIND_PATH, Some(&primary), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    for token in [&primary, &successor] {
        assert_eq!(
            request(&app, Method::GET, IDENTITY_PATH, Some(token), None)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        redeem_activation(&app, &reattach, installation, &successor)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert!(policy(&app, &bob).await.peers.is_empty());
}

#[tokio::test]
async fn desktop_role_scopes_can_connect_concurrently_with_the_same_binding() {
    use crate::db::accounts;
    use device_management_protocol::{
        Backend, Binding, CONNECT_PATH, Capabilities, ClientOs, ExecutionMode, InstanceRole,
        PROTOCOL,
    };
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message, client::IntoClientRequest},
    };

    let state = test_state().await;
    let app = router(state.clone(), test_runtime()).unwrap();
    let password = server_foundation::admin_auth::hash_password("fixture-password-2026").unwrap();
    let user = accounts::create_user(
        &state.pool,
        "desktop@example.test".into(),
        &password,
        "fixture",
    )
    .await
    .unwrap();
    let token = db::random_token();
    let binding = accounts::enroll(
        &state.pool,
        &state.secrets,
        &user.account_id.to_string(),
        accounts::Enrollment {
            installation_id: uuid::Uuid::new_v4(),
            name: "Desktop",
            role: InstanceRole::Controller,
            credential: &token,
        },
    )
    .await
    .unwrap();
    let host_token = db::random_token();
    let host_installation = uuid::Uuid::new_v4();
    let activation = issue_activation(&app, &token, host_installation, &host_token).await;
    let host = redeem_activation(&app, &activation, host_installation, &host_token).await;
    assert_eq!(host.0, StatusCode::OK);
    assert_eq!(serde_json::from_value::<Binding>(host.1).unwrap(), binding);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}{}", listener.local_addr().unwrap(), CONNECT_PATH);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut sockets = Vec::new();
    for (token, role) in [
        (&token, InstanceRole::Controller),
        (&host_token, InstanceRole::Controlled),
    ] {
        let mut request = url.as_str().into_client_request().unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        request.headers_mut().insert(
            "sec-websocket-protocol",
            WEBSOCKET_SUBPROTOCOL.parse().unwrap(),
        );
        let (mut socket, _) = connect_async(request).await.unwrap();
        let hello = ClientMessage::Hello {
            binding: binding.clone(),
            capabilities: Capabilities {
                protocol: PROTOCOL.into(),
                client_version: "fixture".into(),
                os: ClientOs::LinuxX86_64,
                backend: Backend::Rustdesk,
                role,
                execution_mode: ExecutionMode::Embedded,
                diagnostics: true,
            },
            active_operation: None,
        };
        socket
            .send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
            .await
            .unwrap();
        let frame = timeout(Duration::from_secs(3), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let response =
            device_management_protocol::decode_manager_message(frame.to_text().unwrap().as_bytes())
                .unwrap();
        let ManagerMessage::AccessPolicy { policy } = response else {
            panic!("expected authenticated policy");
        };
        assert_eq!(policy.binding, binding);
        assert_eq!(policy.role, role);
        assert!(policy.peers.is_empty());
        sockets.push(socket);
    }

    let session_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT session_id) FROM devices WHERE device_id=? OR desktop_controller_id=?",
    ).bind(binding.device_id.to_string()).bind(binding.device_id.to_string())
        .fetch_one(&state.pool).await.unwrap();
    assert_eq!(session_count, 2);
    drop(sockets);
    server.abort();
}

async fn test_device_administrator(
    state: &WorkerState,
    app: &Router,
) -> impl Fn(Method, &str) -> axum::http::request::Builder {
    crate::test_support::seed_administrator(
        &state.administrator_service,
        "admin@example.test",
        "Correct-horse-battery-staple!",
        u64::try_from(db::now_micros().unwrap()).unwrap(),
    )
    .await
    .unwrap();
    let login = app
        .clone()
        .oneshot(
            Request::post("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://localhost")
                .header(server_foundation::admin_auth::SEC_FETCH_SITE_HEADER, "same-origin")
                .body(Body::from(
                    r#"{"username":"admin@example.test","password":"Correct-horse-battery-staple!"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body: Value =
        serde_json::from_slice(&login.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let csrf = body["csrf_token"].as_str().unwrap().to_owned();
    move |method, path| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, cookie.as_str())
            .header(header::HOST, "localhost")
            .header(header::ORIGIN, "http://localhost")
            .header(
                server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
                "same-origin",
            )
            .header(server_foundation::admin_auth::CSRF_HEADER, csrf.as_str())
    }
}

#[tokio::test]
async fn grant_capacity_preserves_first_controller_sign_in() {
    use crate::db::accounts;
    use device_management_protocol::{InstanceRole, MAX_ACCESS_PEERS};
    use serde_json::json;
    use std::collections::HashSet;

    async fn add_host(state: &WorkerState, owner: &str, credential: &str) -> uuid::Uuid {
        accounts::enroll(
            &state.pool,
            &state.secrets,
            owner,
            accounts::Enrollment {
                installation_id: uuid::Uuid::new_v4(),
                name: "Fixture host",
                role: InstanceRole::Controlled,
                credential,
            },
        )
        .await
        .unwrap()
        .device_id
    }

    let state = test_state().await;
    let app = router(state.clone(), test_runtime()).unwrap();
    let password = "Long-account-password!";
    let encoded = server_foundation::admin_auth::hash_password(password).unwrap();
    let alice = accounts::create_user(
        &state.pool,
        "alice@example.test".into(),
        &encoded,
        "fixture-admin",
    )
    .await
    .unwrap()
    .account_id
    .to_string();
    let bob = accounts::create_user(
        &state.pool,
        "bob@example.test".into(),
        &encoded,
        "fixture-admin",
    )
    .await
    .unwrap()
    .account_id
    .to_string();
    let bob_host = add_host(&state, &bob, &db::random_token()).await;
    let mut expected = HashSet::from([bob_host]);
    for index in 0..MAX_ACCESS_PEERS {
        let token = db::random_token();
        let host = add_host(&state, &alice, &token).await;
        let (status, response) = request(
            &app,
            Method::PUT,
            "/device-management/v4/sharing/bob%40example.test",
            Some(&token),
            Some(json!({"allowed":true})),
        )
        .await;
        if index < MAX_ACCESS_PEERS - 1 {
            assert_eq!(status, StatusCode::NO_CONTENT, "{response}");
            expected.insert(host);
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{response}");
        }
    }

    let token = db::random_token();
    let (status, response) = request(
        &app,
        Method::POST,
        "/device-management/v4/account/enroll",
        None,
        Some(json!({
            "username":"bob@example.test",
            "password":password,
            "role":"controller",
            "name":"Bob's first controller",
            "installation_id":uuid::Uuid::new_v4(),
            "credential":token,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let actual: HashSet<_> = policy(&app, &token)
        .await
        .peers
        .into_iter()
        .map(|peer| peer.binding.device_id)
        .collect();
    assert_eq!(expected, actual);
}

#[tokio::test]
async fn browser_login_supports_http_and_proxy_https_in_all_runtime_modes() {
    for production in [false, true] {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db::initialize_empty(&pool).await.unwrap();
        crate::test_support::seed_administrator(
            &AdministratorService::new(SqliteAdministratorStore::new(pool.clone())),
            "admin@example.test",
            "Correct-horse-battery-staple!",
            u64::try_from(db::now_micros().unwrap()).unwrap(),
        )
        .await
        .unwrap();
        let application = router(
            WorkerState::new(
                pool,
                SecretBox::new("test", [2; 32]).unwrap(),
                production,
                None,
            )
            .unwrap(),
            test_runtime(),
        )
        .unwrap();
        for (origin, host, password, expected, secure) in [
            (
                "http://192.168.31.244:18104",
                "192.168.31.244:18104",
                "Correct-horse-battery-staple!",
                StatusCode::OK,
                false,
            ),
            (
                "http://localhost",
                "localhost",
                "Correct-horse-battery-staple!",
                StatusCode::OK,
                false,
            ),
            (
                "https://console.example.test",
                "console.example.test",
                "Correct-horse-battery-staple!",
                StatusCode::OK,
                true,
            ),
            (
                "http://other.example.test",
                "192.168.31.244:18104",
                "Correct-horse-battery-staple!",
                StatusCode::FORBIDDEN,
                false,
            ),
            (
                "http://192.168.31.244:18104",
                "192.168.31.244:18104",
                "Incorrect-password!",
                StatusCode::UNAUTHORIZED,
                false,
            ),
        ] {
            let response = application
                .clone()
                .oneshot(
                    Request::post("/api/v1/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::HOST, host)
                        .header(header::ORIGIN, origin)
                        .body(Body::from(
                            serde_json::json!({"username":"admin@example.test","password":password}).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                expected,
                "{origin}, production={production}"
            );
            if expected == StatusCode::OK {
                let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
                assert!(cookie.starts_with("management-admin-session="));
                assert!(cookie.contains("; HttpOnly; SameSite=Strict"));
                assert_eq!(cookie.contains("; Secure"), secure);
            } else {
                assert!(!response.headers().contains_key(header::SET_COOKIE));
            }
        }
    }
}

#[tokio::test]
async fn browser_routes_serve_the_compiled_react_client() {
    crate::web_assets::verify().unwrap();
    let app = test_router().await;
    for path in [
        "index.html",
        crate::web_assets::ASSETS
            .iter()
            .find(|asset| asset.path.ends_with(".css"))
            .unwrap()
            .path,
        crate::web_assets::ASSETS
            .iter()
            .find(|asset| asset.path.ends_with(".js"))
            .expect("Vite client bundle must be embedded")
            .path,
    ] {
        let expected = crate::web_assets::ASSETS
            .iter()
            .find(|asset| asset.path == path)
            .unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/{path}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            expected.content_type
        );
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        assert_eq!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .as_ref(),
            expected.bytes
        );
    }
    let missing = app
        .oneshot(
            Request::get("/assets/not-an-asset.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn health_is_public() {
    let live = test_router()
        .await
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(live.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn private_route_requires_a_session_cookie() {
    for path in [
        "/api/v1/rustdesk/devices",
        "/api/v1/rustdesk/devices/unknown/access",
        "/api/v1/rustdesk/devices/unknown/tasks/calendar",
        "/api/v1/rustdesk/devices/unknown/tasks/summary",
    ] {
        let private = test_router()
            .await
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(private.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[test]
fn device_channel_keeps_browser_requests_separate() {
    assert!(require_client_channel(&HeaderMap::new()).is_ok());
    for (name, value) in [
        (header::ORIGIN, "https://rustdesk.example.com"),
        (header::COOKIE, "browser-session=fixture"),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(name, HeaderValue::from_static(value));
        assert!(require_client_channel(&headers).is_err());
    }
}

#[tokio::test]
async fn websocket_publishes_permissions_and_reported_addresses_without_reconnect() {
    use device_management_protocol::{
        Backend, Capabilities, ClientOs, ExecutionMode, HostAddress, InstanceRole,
    };
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as Frame, client::IntoClientRequest},
    };
    timeout(Duration::from_secs(30), async {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap();
            db::initialize_empty(&pool).await.unwrap();
            let secrets = SecretBox::new("test", [2; 32]).unwrap();
            let controller = db::create_device(
                &pool,
                &secrets,
                "Controller",
                InstanceRole::Controller,
                "admin",
            )
            .await
            .unwrap();
            let host = db::create_device_with_backend(
                &pool, &secrets, "Host", InstanceRole::Controlled, Backend::OneKvm, "admin",
            ).await.unwrap();
            let controller_token = db::random_token();
            let host_token = db::random_token();
            let controller_binding = db::enroll(
                &pool,
                &controller.device.id,
                uuid::Uuid::new_v4(),
                &controller.token,
                &controller_token,
            )
            .await
            .unwrap();
            let host_binding = db::enroll(
                &pool,
                &host.device.id,
                uuid::Uuid::new_v4(),
                &host.token,
                &host_token,
            )
            .await
            .unwrap();
            let state = WorkerState::new(pool.clone(), secrets, false, None).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(
                axum::serve(listener, router(state, test_runtime()).unwrap()).into_future(),
            );
            let caps = Capabilities {
                role: device_management_protocol::InstanceRole::Controlled,
                protocol: device_management_protocol::PROTOCOL.into(),
                client_version: "test".into(),
                os: ClientOs::LinuxX86_64,
                backend: Backend::Rustdesk,
                execution_mode: ExecutionMode::Embedded,
                diagnostics: true,
            };
            let mut sockets = Vec::new();
            for (binding, token, os, backend, allowed) in [
                (&host_binding, &host_token, ClientOs::AndroidAarch64, Backend::OneKvm, false),
                (&host_binding, &host_token, ClientOs::LinuxX86_64, Backend::Rustdesk, false),
                (&controller_binding, &controller_token, ClientOs::IosAarch64, Backend::Rustdesk, true),
                (&host_binding, &host_token, ClientOs::LinuxAarch64, Backend::OneKvm, true),
            ] {
                let mut caps = caps.clone();
                caps.os = os;
                caps.backend = backend;
                caps.role = if binding == &controller_binding { device_management_protocol::InstanceRole::Controller } else { device_management_protocol::InstanceRole::Controlled };
                let mut request = format!("ws://{address}{}", device_management_protocol::CONNECT_PATH)
                    .into_client_request()
                    .unwrap();
                request.headers_mut().insert(
                    header::AUTHORIZATION,
                    format!("Bearer {token}").parse().unwrap(),
                );
                request.headers_mut().insert(
                    "sec-websocket-protocol",
                    WEBSOCKET_SUBPROTOCOL.parse().unwrap(),
                );
                let (mut socket, _) = connect_async(request).await.unwrap();
                socket
                    .send(Frame::Text(
                        serde_json::to_string(&ClientMessage::Hello {
                            binding: binding.clone(),
                            capabilities: caps.clone(),
                            active_operation: None,
                        })
                        .unwrap()
                        .into(),
                    ))
                    .await
                    .unwrap();
                let frame = socket.next().await;
                if !allowed {
                    if let Some(Ok(frame)) = frame {
                        assert!(frame.is_close());
                    }
                    assert!(
                        db::get_device(&pool, &host.device.id)
                            .await
                            .unwrap()
                            .session_id
                            .is_none()
                    );
                    continue;
                }
                let frame = frame.unwrap().unwrap();
                let ManagerMessage::AccessPolicy { policy } =
                    serde_json::from_str(frame.to_text().unwrap()).unwrap()
                else {
                    panic!("expected initial policy")
                };
                assert!(policy.peers.is_empty());
                sockets.push(socket);
            }
            let rules = crate::access::rules(&pool, &controller.device.id)
                .await
                .unwrap();
            crate::access::replace_rules(
                &pool,
                &controller.device.id,
                crate::access::UpdateAccessRules {
                    peer_ids: vec![host.device.id.clone()],
                    expected_revision: rules.revision,
                },
                "admin",
            )
            .await
            .unwrap();
            let addresses = vec![HostAddress {
                host: "host.example.com".into(),
                port: 21118,
            }];
            sqlx::query("CREATE TEMP TABLE heartbeat_updates(device_id TEXT NOT NULL)")
                .execute(&pool).await.unwrap();
            sqlx::query("CREATE TEMP TRIGGER record_heartbeat_update AFTER UPDATE ON devices BEGIN INSERT INTO heartbeat_updates(device_id) VALUES(NEW.device_id); END")
                .execute(&pool).await.unwrap();
            sockets[1]
                .send(Frame::Text(
                    serde_json::to_string(&ClientMessage::Heartbeat {
                        diagnostics: None,
                        addresses: addresses.clone(),
                    })
                    .unwrap()
                    .into(),
                ))
                .await
                .unwrap();
            loop {
                let heartbeat = db::get_device(&pool, &host.device.id).await.unwrap();
                if heartbeat.addresses_json.is_some() {
                    assert_eq!(heartbeat.last_seen_at_micros, heartbeat.health_at_micros);
                    assert_eq!(heartbeat.last_seen_at_micros, heartbeat.addresses_at_micros);
                    break;
                }
                tokio::task::yield_now().await;
            }
            let heartbeat_updates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM heartbeat_updates WHERE device_id=?")
                .bind(&host.device.id).fetch_one(&pool).await.unwrap();
            assert_eq!(heartbeat_updates, 1, "one heartbeat is one atomic device update");
            sockets[1].send(Frame::Pong(b"read-only".to_vec().into())).await.unwrap();
            sockets[1].send(Frame::Ping(b"control-fence".to_vec().into())).await.unwrap();
            loop {
                if let Frame::Pong(bytes) = sockets[1].next().await.unwrap().unwrap()
                    && bytes.as_ref() == b"control-fence" {
                    break;
                }
            }
            let control_updates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM heartbeat_updates WHERE device_id=?")
                .bind(&host.device.id).fetch_one(&pool).await.unwrap();
            assert_eq!(control_updates, 1, "Ping/Pong must not add a liveness write");
            sqlx::query("UPDATE devices SET diagnostics_json=?,capabilities_json='invalid' WHERE device_id=?")
                .bind(r#"{"backend":"one_kvm","execution_mode":"embedded","integration_state":"ready","rustdesk_version":null,"one_kvm_version":null}"#)
                .bind(&host.device.id)
                .execute(&pool)
                .await
                .unwrap();
            assert!(matches!(
                db::list_devices(&pool).await,
                Err(AppError::Internal(_))
            ));
            loop {
                let frame = sockets[0].next().await.unwrap().unwrap();
                if let Frame::Text(text) = frame {
                    let ManagerMessage::AccessPolicy { policy } =
                        serde_json::from_str(&text).unwrap()
                    else {
                        continue;
                    };
                    policy.validate(&controller_binding).unwrap();
                    if policy
                        .peers
                        .first()
                        .is_some_and(|p| p.addresses == addresses)
                    {
                        assert_eq!(policy.peers[0].binding, host_binding);
                        break;
                    }
                }
            }
            loop {
                let frame = sockets[1].next().await.unwrap().unwrap();
                if let Frame::Text(text) = frame {
                    let ManagerMessage::AccessPolicy { policy } =
                        serde_json::from_str(&text).unwrap()
                    else {
                        continue;
                    };
                    if let Some(peer) = policy.peers.first() {
                        assert_eq!(peer.binding, controller_binding);
                        assert!(peer.addresses.is_empty());
                        break;
                    }
                }
            }
            sockets[0].close(None).await.unwrap();
            timeout(Duration::from_secs(6), async {
                loop {
                    if let Frame::Text(text) = sockets[1].next().await.unwrap().unwrap()
                        && let ManagerMessage::AccessPolicy { policy } = serde_json::from_str(&text).unwrap()
                        && policy.peers.iter().any(|peer| peer.binding == controller_binding && !peer.online)
                    { break; }
                }
            }).await.expect("host must observe the controller disconnect");
            let mut request = format!("ws://{address}{}", device_management_protocol::CONNECT_PATH)
                .into_client_request().unwrap();
            request.headers_mut().insert(header::AUTHORIZATION,
                format!("Bearer {controller_token}").parse().unwrap());
            request.headers_mut().insert("sec-websocket-protocol", WEBSOCKET_SUBPROTOCOL.parse().unwrap());
            let (mut reconnected, _) = connect_async(request).await.unwrap();
            reconnected.send(Frame::Text(serde_json::to_string(&ClientMessage::Hello {
                binding: controller_binding.clone(), capabilities: Capabilities { role: device_management_protocol::InstanceRole::Controller, ..caps.clone() }, active_operation: None,
            }).unwrap().into())).await.unwrap();
            timeout(Duration::from_secs(1), async {
                loop {
                    if let Frame::Text(text) = sockets[1].next().await.unwrap().unwrap()
                        && let ManagerMessage::AccessPolicy { policy } = serde_json::from_str(&text).unwrap()
                        && policy.peers.iter().any(|peer| peer.binding == controller_binding && peer.online)
                    { break; }
                }
            }).await.expect("reconnected controller must be authorized before the next five-second poll");
            sockets[0] = reconnected;
            let rules = crate::access::rules(&pool, &host.device.id).await.unwrap();
            crate::access::replace_rules(
                &pool,
                &host.device.id,
                crate::access::UpdateAccessRules {
                    peer_ids: vec![],
                    expected_revision: rules.revision,
                },
                "admin",
            )
            .await
            .unwrap();
            loop {
                let frame = sockets[0].next().await.unwrap().unwrap();
                if let Frame::Text(text) = frame {
                    let ManagerMessage::AccessPolicy { policy } =
                        serde_json::from_str(&text).unwrap()
                    else {
                        continue;
                    };
                    if policy.peers.is_empty() {
                        break;
                    }
                }
            }
            db::revoke(&pool, &controller.device.id, "admin").await.unwrap();
            sockets[0].send(Frame::Ping(b"revoked".to_vec().into())).await.unwrap();
            db::revoke(&pool, &host.device.id, "admin").await.unwrap();
            timeout(Duration::from_secs(6), async {
                for socket in &mut sockets {
                    loop {
                        if let Frame::Text(text) = socket.next().await.unwrap().unwrap()
                            && matches!(serde_json::from_str::<ManagerMessage>(&text).unwrap(), ManagerMessage::Revoked {}) {
                            break;
                        }
                    }
                }
            }).await.expect("an idle revoked host must be notified on the next refresh");
            server.abort();
            let _ = server.await;
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn device_lifecycle_accepts_a_remote_backend_peer_without_proxy_headers() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db::initialize_empty(&pool).await.unwrap();
    let secrets = SecretBox::new("test", [2; 32]).unwrap();
    let ticket = db::create_device(
        &pool,
        &secrets,
        "remote backend",
        device_management_protocol::InstanceRole::Controlled,
        "admin",
    )
    .await
    .unwrap();
    let state = WorkerState::new(pool, secrets, true, None).unwrap();
    let application = router(state, test_runtime()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, application).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let pairing = client
        .post(format!(
            "{base}{}",
            device_management_protocol::PAIRING_PATH
        ))
        .json(&serde_json::json!({"authorization_code": ticket.token}))
        .send()
        .await
        .unwrap();
    assert_eq!(pairing.status(), StatusCode::OK);
    let pairing = pairing.json::<Value>().await.unwrap();
    assert_eq!(pairing["device_id"], ticket.device.id);
    assert_eq!(pairing["role"], "controlled");

    let installation = uuid::Uuid::new_v4();
    let credential = db::random_token();
    let enrollment = client
        .post(format!("{base}{}", device_management_protocol::ENROLL_PATH))
        .json(&serde_json::json!({
            "device_id": ticket.device.id,
            "installation_id": installation,
            "token": ticket.token,
            "credential": credential,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(enrollment.status(), StatusCode::OK);
    let binding = enrollment.json::<Value>().await.unwrap();
    assert_eq!(binding["device_id"], ticket.device.id);
    assert_eq!(binding["installation_id"], installation.to_string());

    let identity = client
        .get(format!(
            "{base}{}",
            device_management_protocol::IDENTITY_PATH
        ))
        .bearer_auth(&credential)
        .send()
        .await
        .unwrap();
    assert_eq!(identity.status(), StatusCode::OK);
    assert_eq!(identity.json::<Value>().await.unwrap(), binding);

    let access = client
        .get(format!("{base}{}", device_management_protocol::ACCESS_PATH))
        .bearer_auth(&credential)
        .send()
        .await
        .unwrap();
    assert_eq!(access.status(), StatusCode::OK);
    assert_eq!(access.headers()[header::CACHE_CONTROL], "no-store");
    let policy: device_management_protocol::AccessPolicy = access.json().await.unwrap();
    assert_eq!(
        policy.role,
        device_management_protocol::InstanceRole::Controlled
    );
    assert!(policy.peers.is_empty());

    let duplicate_authorization = client
        .get(format!("{base}{}", device_management_protocol::ACCESS_PATH))
        .bearer_auth(&credential)
        .bearer_auth(&credential)
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate_authorization.status(), StatusCode::UNAUTHORIZED);
    assert!(
        !duplicate_authorization
            .headers()
            .contains_key("x-error-code")
    );

    for (browser, expected) in [
        (true, StatusCode::FORBIDDEN),
        (false, StatusCode::UNAUTHORIZED),
    ] {
        let mut request = client.get(format!("{base}{}", device_management_protocol::ACCESS_PATH));
        if browser {
            request = request
                .bearer_auth(&credential)
                .header(header::ORIGIN, "https://browser.example");
        }
        assert_eq!(request.send().await.unwrap().status(), expected);
    }

    let connection = client
        .get(format!(
            "{base}{}",
            device_management_protocol::CONNECT_PATH
        ))
        .bearer_auth(&credential)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("sec-websocket-protocol", WEBSOCKET_SUBPROTOCOL)
        .send()
        .await
        .unwrap();
    assert_eq!(connection.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(
        connection.headers()["sec-websocket-protocol"],
        WEBSOCKET_SUBPROTOCOL
    );
    drop(connection);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn client_websocket_authentication_has_a_distinct_manager_marker() {
    let application = test_router().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, application).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let unknown_credential = format!("Bearer {}", "a".repeat(64));
    for (authorization, forwarded, expected, terminal) in [
        (None, Some("https"), StatusCode::UNAUTHORIZED, false),
        (
            Some("Bearer malformed"),
            Some("https"),
            StatusCode::UNAUTHORIZED,
            false,
        ),
        (
            Some(unknown_credential.as_str()),
            Some("https"),
            StatusCode::UNAUTHORIZED,
            true,
        ),
        (None, None, StatusCode::UNAUTHORIZED, false),
    ] {
        let mut request = client
            .get(format!(
                "http://{address}{}",
                device_management_protocol::CONNECT_PATH
            ))
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .header("sec-websocket-protocol", WEBSOCKET_SUBPROTOCOL);
        if let Some(value) = forwarded {
            request = request.header("x-forwarded-proto", value);
        }
        if let Some(value) = authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers().contains_key("x-error-code"), terminal);
        if terminal {
            assert_eq!(response.headers()["x-error-code"], "unauthorized");
        }
        if expected == StatusCode::UNAUTHORIZED {
            let bytes = response.bytes().await.unwrap();
            let envelope: ErrorEnvelope = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(envelope.code.as_str(), "unauthorized");
        }
    }
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn auth_route_is_public() {
    let response = test_router()
        .await
        .oneshot(
            Request::post("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://localhost")
                .header(
                    server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
                    "same-origin",
                )
                .body(Body::from(
                    r#"{"username":"admin@example.test","password":"bad-password"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn login_uses_one_unambiguous_host_or_uri_authority() {
    let application = test_router().await;
    let body = r#"{"username":"admin@example.test","password":"bad-password"}"#;

    let authority_only = Request::post("http://localhost/api/v1/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://localhost")
        .header(
            server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
            "same-origin",
        )
        .body(Body::from(body))
        .unwrap();
    assert_eq!(
        application
            .clone()
            .oneshot(authority_only)
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let ambiguous = Request::post("http://localhost/api/v1/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(
            server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
            "same-origin",
        )
        .body(Body::from(body))
        .unwrap();
    assert_eq!(
        application.oneshot(ambiguous).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn login_policy_violations_share_the_credentials_failure() {
    let state = test_state().await;
    crate::test_support::seed_administrator(
        &state.administrator_service,
        "admin@example.test",
        "Correct-horse-battery-staple!",
        u64::try_from(db::now_micros().unwrap()).unwrap(),
    )
    .await
    .unwrap();
    let application = router(state, test_runtime()).unwrap();
    for body in [
        r#"{"username":"admin","password":"Correct-horse-battery-staple!"}"#,
        r#"{"username":"Admin@example.test","password":"Correct-horse-battery-staple!"}"#,
        r#"{"username":"admin@example.test","password":"too-short"}"#,
        r#"{"username":"admin@example.test","password":"Legacy password with spaces"}"#,
    ] {
        let response = application
            .clone()
            .oneshot(
                Request::post("/api/v1/auth/login")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::HOST, "localhost")
                    .header(header::ORIGIN, "http://localhost")
                    .header(
                        server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
                        "same-origin",
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn email_field_is_rejected_instead_of_becoming_a_login_alias() {
    let response = test_router()
        .await
        .oneshot(
            Request::post("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://localhost")
                .header(
                    server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
                    "same-origin",
                )
                .body(Body::from(
                    r#"{"email":"admin@example.test","password":"correct-password"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn old_and_unversioned_api_paths_are_not_routes() {
    // Legacy product names enter only the regular Web fallback; deprecated
    // device paths under the current namespace are explicitly not routed.
    for (method, path, expected_status) in [
        (Method::POST, "/api/v0/auth/login", StatusCode::NOT_FOUND),
        (
            Method::POST,
            "/xscc/v4/account/enroll",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (Method::GET, "/xscc/v4/identity", StatusCode::NOT_FOUND),
        (
            Method::POST,
            "/device-management/v0/pairing",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/device-management/v2/enroll",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/device-management/v2/pairing",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/device-management/v2/identity",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/device-management/v2/connect",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/device-management/v2/access",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/device-management/v2/unbind",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/device-management/v0/connect",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/device-management/v3/enroll",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/device-management/v3/pairing",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/device-management/v3/identity",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/device-management/v3/connect",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/api/v1/rustdesk/operations/removed/retry",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/api/services/rustdesk/hosts",
            StatusCode::NOT_FOUND,
        ),
        (Method::GET, "/api/rustdesk/hosts", StatusCode::NOT_FOUND),
    ] {
        let response = test_router()
            .await
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"username":"admin@example.test","password":"password"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected_status, "{path}");
    }
}

#[tokio::test]
async fn login_body_is_bounded_before_password_work() {
    let oversized = serde_json::json!({
        "username": "admin@example.test",
        "password": "x".repeat(20 * 1024)
    })
    .to_string();
    let response = test_router()
        .await
        .oneshot(
            Request::post("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://localhost")
                .header(
                    server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
                    "same-origin",
                )
                .body(Body::from(oversized))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn database_session_requires_csrf_and_logout_revokes_it() {
    // Exercise the same file-backed history connection lifecycle as production.
    let directory = tempfile::tempdir().unwrap();
    let pool = db::open_or_initialize(&format!(
        "sqlite://{}",
        directory.path().join("state.db").display()
    ))
    .await
    .unwrap();
    crate::test_support::seed_administrator(
        &AdministratorService::new(SqliteAdministratorStore::new(pool.clone())),
        "admin@example.test",
        "Correct-horse-battery-staple!",
        u64::try_from(db::now_micros().unwrap()).unwrap(),
    )
    .await
    .unwrap();
    let state = WorkerState::new(
        pool.clone(),
        SecretBox::new("test", [2; 32]).unwrap(),
        false,
        test_static_dir(),
    )
    .unwrap();
    let application = router(state, test_runtime()).unwrap();

    let login = application
        .clone()
        .oneshot(
            Request::post("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://localhost")
                .header(server_foundation::admin_auth::SEC_FETCH_SITE_HEADER, "same-origin")
                .body(Body::from(
                    r#"{"username":"admin@example.test","password":"Correct-horse-battery-staple!"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    assert_eq!(
        login.headers()[header::CACHE_CONTROL],
        "no-store, private, max-age=0"
    );
    let cookie = login
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap().split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ");
    assert!(cookie.contains("management-admin-session="));
    assert!(!cookie.contains("rustdesk_csrf="));
    let login_body: Value =
        serde_json::from_slice(&login.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let mut session_keys = login_body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    session_keys.sort_unstable();
    assert_eq!(
        session_keys,
        ["authenticated", "csrf_token", "role", "user_id", "username"]
    );
    assert_eq!(login_body["authenticated"], true);
    assert_eq!(login_body["username"], "admin@example.test");
    assert_eq!(login_body["role"], "admin");
    let csrf = login_body["csrf_token"].as_str().unwrap().to_string();
    assert!(!csrf.is_empty());
    let stored_hash: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM _common_admin_sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    let session_token = cookie
        .split("; ")
        .find_map(|value| value.strip_prefix("management-admin-session="))
        .unwrap();
    assert_eq!(stored_hash.len(), 32);
    assert_eq!(
        server_foundation::admin_auth::token_hash(session_token).as_slice(),
        stored_hash
    );
    assert_ne!(session_token.as_bytes(), stored_hash);

    for (name, value) in [
        (
            server_foundation::admin_auth::ORIGIN_HEADER,
            "http://localhost",
        ),
        (server_foundation::admin_auth::HOST_HEADER, "localhost"),
        (
            server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
            "same-origin",
        ),
        (server_foundation::admin_auth::CSRF_HEADER, csrf.as_str()),
    ] {
        let mut request = Request::post("/api/v1/auth/logout")
            .header(header::COOKIE, &cookie)
            .header(server_foundation::admin_auth::CSRF_HEADER, &csrf)
            .header(header::HOST, "localhost")
            .header(header::ORIGIN, "http://localhost")
            .header(
                server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
                "same-origin",
            )
            .body(Body::empty())
            .unwrap();
        request.headers_mut().append(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
        let response = application.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name}");
    }

    let current = application
        .clone()
        .oneshot(
            Request::get("/api/v1/auth/session")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(current.status(), StatusCode::OK);
    let current_body: Value =
        serde_json::from_slice(&current.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let refreshed_csrf = current_body["csrf_token"].as_str().unwrap().to_string();
    assert_eq!(refreshed_csrf, csrf);

    let before_calendar = Utc::now().format("%Y-%m-%d").to_string();
    let calendar = application
        .clone()
        .oneshot(
            Request::get("/api/v1/rustdesk/devices/unknown/tasks/calendar")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(calendar.status(), StatusCode::OK);
    let calendar: Value =
        serde_json::from_slice(&calendar.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let today = calendar["today"].as_str().unwrap();
    let after_calendar = Utc::now().format("%Y-%m-%d").to_string();
    assert!(today == before_calendar || today == after_calendar);
    for (query, expected) in [
        (format!("?date={today}"), StatusCode::OK),
        ("?recent=50".to_string(), StatusCode::OK),
        ("".to_string(), StatusCode::BAD_REQUEST),
        ("?date=2027-02-30".to_string(), StatusCode::BAD_REQUEST),
        (
            "?date=2027-01-15&recent=50".to_string(),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let response = application
            .clone()
            .oneshot(
                Request::get(format!("/api/v1/rustdesk/devices/unknown/tasks{query}"))
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{query}");
    }
    let summary = application
        .clone()
        .oneshot(
            Request::get("/api/v1/rustdesk/devices/unknown/tasks/summary")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(summary.status(), StatusCode::OK);
    let summary: Value =
        serde_json::from_slice(&summary.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(summary["blocking_count"], 0);

    let missing_csrf = application
        .clone()
        .oneshot(
            Request::post("/api/v1/auth/logout")
                .header(header::COOKIE, &cookie)
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://localhost")
                .header(
                    server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
                    "same-origin",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);
    let request_id = missing_csrf
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let envelope: ErrorEnvelope =
        serde_json::from_slice(&missing_csrf.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(envelope.code.as_str(), "auth.csrf_rejected");
    assert!(!envelope.retryable);
    if let Some(request_id) = request_id {
        assert_eq!(
            envelope.request_id.as_ref().map(|value| value.as_str()),
            Some(request_id.as_str())
        );
    }
    assert!(envelope.details.is_empty());

    let missing_origin = application
        .clone()
        .oneshot(
            Request::post("/api/v1/auth/logout")
                .header(header::COOKIE, &cookie)
                .header("x-csrf-token", &refreshed_csrf)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_origin.status(), StatusCode::FORBIDDEN);

    let logout = application
        .clone()
        .oneshot(
            Request::post("/api/v1/auth/logout")
                .header(header::COOKIE, &cookie)
                .header("x-csrf-token", &refreshed_csrf)
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://localhost")
                .header(
                    server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
                    "same-origin",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);

    let revoked = application
        .oneshot(
            Request::get("/api/v1/auth/session")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
    let envelope: ErrorEnvelope =
        serde_json::from_slice(&revoked.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(envelope.code.as_str(), "auth.session_required");
    assert!(!envelope.retryable);
}

#[tokio::test]
async fn compact_rule_changes_and_revoke_notify_without_waking_legacy() {
    use device_management_protocol::InstanceRole;
    use futures_util::FutureExt;

    let state = test_state().await.with_compact_policy();
    let app = router(state.clone(), test_runtime()).unwrap();
    let admin = test_device_administrator(&state, &app).await;
    let mut devices = Vec::new();
    for role in [InstanceRole::Controller, InstanceRole::Controlled] {
        let ticket = db::create_device(&state.pool, &state.secrets, role.as_str(), role, "admin")
            .await
            .unwrap();
        let token = db::random_token();
        let binding = db::enroll(
            &state.pool,
            &ticket.device.id,
            uuid::Uuid::new_v4(),
            &ticket.token,
            &token,
        )
        .await
        .unwrap();
        devices.push((binding.device_id.to_string(), token));
    }
    let [(controller, token), (legacy, _)] = devices.as_slice() else {
        unreachable!()
    };
    let compact_wake = state.operations.wake_for_device(controller);
    let legacy_wake = state.operations.wake_for_device(legacy);
    let _registration = state.compact_wakes.register(controller, &compact_wake);
    let rules = format!("/api/v1/rustdesk/devices/{controller}/access");
    let set_rule = |revision: &str| {
        app.clone().oneshot(
            admin(Method::PUT, &rules)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"peer_ids":[legacy],"expected_revision":revision})
                        .to_string(),
                ))
                .unwrap(),
        )
    };
    let before = crate::access::rules(&state.pool, controller).await.unwrap();
    let update = set_rule(&before.revision).await.unwrap();
    assert_eq!(update.status(), StatusCode::OK);
    let after: crate::access::AccessRules =
        serde_json::from_slice(&update.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(compact_wake.notified().now_or_never().is_some());
    assert!(legacy_wake.notified().now_or_never().is_none());
    assert_eq!(policy(&app, token).await.peers.len(), 1);

    let identical = set_rule(&after.revision).await.unwrap();
    assert_eq!(identical.status(), StatusCode::OK);
    assert!(compact_wake.notified().now_or_never().is_none());
    let invalid = set_rule(&before.revision).await.unwrap();
    assert_eq!(invalid.status(), StatusCode::CONFLICT);
    assert!(compact_wake.notified().now_or_never().is_none());

    let revoke = format!("/api/v1/rustdesk/devices/{legacy}/revoke");
    let response = app
        .clone()
        .oneshot(admin(Method::POST, &revoke).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(compact_wake.notified().now_or_never().is_some());
    assert!(legacy_wake.notified().now_or_never().is_none());
    assert!(policy(&app, token).await.peers.is_empty());
}

#[tokio::test]
async fn compact_subprotocol_is_advertised_only_for_authenticated_devices() {
    use device_management_protocol::{
        Backend, Binding, IDENTITY_PATH, InstanceRole,
        compact_access::{COMPACT_WEBSOCKET_SUBPROTOCOL, MANAGEMENT_SUBPROTOCOL_HEADER},
    };

    let state = test_state().await;
    let mut devices = Vec::new();
    for backend in [Backend::Rustdesk, Backend::OneKvm] {
        let ticket = db::create_device_with_backend(
            &state.pool,
            &state.secrets,
            backend.as_str(),
            InstanceRole::Controlled,
            backend,
            "admin",
        )
        .await
        .unwrap();
        let token = db::random_token();
        let binding = db::enroll(
            &state.pool,
            &ticket.device.id,
            uuid::Uuid::new_v4(),
            &ticket.token,
            &token,
        )
        .await
        .unwrap();
        devices.push((backend, binding, token));
    }
    for (app, enabled) in [
        (router(state.clone(), test_runtime()).unwrap(), false),
        (
            router(state.with_compact_policy(), test_runtime()).unwrap(),
            true,
        ),
    ] {
        let identity = |token: &str| {
            app.clone().oneshot(
                Request::get(IDENTITY_PATH)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        for (backend, binding, token) in &devices {
            let response = identity(token).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let advertised = response
                .headers()
                .get(MANAGEMENT_SUBPROTOCOL_HEADER)
                .map(|header| header.as_bytes());
            let expected = (enabled && *backend == Backend::Rustdesk)
                .then_some(COMPACT_WEBSOCKET_SUBPROTOCOL.as_bytes());
            assert_eq!(advertised, expected);
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(serde_json::from_slice::<Binding>(&body).unwrap(), *binding);
        }
        let response = identity(&db::random_token()).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()["x-error-code"], "unauthorized");
        assert!(
            !response
                .headers()
                .contains_key(MANAGEMENT_SUBPROTOCOL_HEADER)
        );
    }
}

#[tokio::test]
async fn compact_credential_commits_wake_only_registered_policy_consumers() {
    use device_management_protocol::InstanceRole;
    use futures_util::FutureExt;

    let state = test_state().await.with_compact_policy();
    let app = router(state.clone(), test_runtime()).unwrap();
    let admin = test_device_administrator(&state, &app).await;
    let mut ids = Vec::new();
    for (name, role) in [
        ("Controller", InstanceRole::Controller),
        ("Rotated host", InstanceRole::Controlled),
        ("Deleted host", InstanceRole::Controlled),
        ("Unbound host", InstanceRole::Controlled),
        ("Unrelated controller", InstanceRole::Controller),
    ] {
        let ticket = db::create_device(&state.pool, &state.secrets, name, role, "admin")
            .await
            .unwrap();
        let token = db::random_token();
        db::enroll(
            &state.pool,
            &ticket.device.id,
            uuid::Uuid::new_v4(),
            &ticket.token,
            &token,
        )
        .await
        .unwrap();
        ids.push((ticket.device.id, token));
    }
    let [
        (controller, _),
        (rotate, _),
        (deleted, _),
        (unbind, token),
        (other, _),
    ] = ids.as_slice()
    else {
        unreachable!()
    };
    crate::access::replace_rules(
        &state.pool,
        controller,
        crate::access::UpdateAccessRules {
            expected_revision: crate::access::rules(&state.pool, controller)
                .await
                .unwrap()
                .revision,
            peer_ids: vec![rotate.clone(), deleted.clone(), unbind.clone()],
        },
        "admin",
    )
    .await
    .unwrap();

    let controller_wake = state.operations.wake_for_device(controller);
    let registration = state.compact_wakes.register(controller, &controller_wake);
    let unrelated_wake = state.operations.wake_for_device(other);
    let _unrelated = state.compact_wakes.register(other, &unrelated_wake);
    let legacy = [rotate, deleted, unbind].map(|id| state.operations.wake_for_device(id));
    let check_wakes = |changed| {
        assert_eq!(controller_wake.notified().now_or_never().is_some(), changed);
        assert!(unrelated_wake.notified().now_or_never().is_none());
        assert!(
            legacy
                .iter()
                .all(|wake| wake.notified().now_or_never().is_none())
        );
    };
    let rotate_request = || {
        let path = format!("/api/v1/rustdesk/devices/{rotate}/authorization");
        admin(Method::PUT, &path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({
                    "authorization_code": db::random_authorization_code()
                })
                .to_string(),
            ))
            .unwrap()
    };
    sqlx::query(
        "CREATE TEMP TRIGGER reject_rotation_audit BEFORE INSERT ON audit_logs \
         WHEN NEW.action='device.authorization.rotate' BEGIN SELECT RAISE(ABORT,'fixture rollback'); END",
    ).execute(&state.pool).await.unwrap();
    let rolled_back = app.clone().oneshot(rotate_request()).await.unwrap();
    assert_eq!(rolled_back.status(), StatusCode::SERVICE_UNAVAILABLE);
    check_wakes(false);
    sqlx::query("DROP TRIGGER reject_rotation_audit")
        .execute(&state.pool)
        .await
        .unwrap();

    let rotated = app.clone().oneshot(rotate_request()).await.unwrap();
    assert_eq!(rotated.status(), StatusCode::OK);
    check_wakes(true);

    let deleted = app
        .clone()
        .oneshot(
            admin(
                Method::DELETE,
                &format!("/api/v1/rustdesk/devices/{deleted}"),
            )
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    check_wakes(true);

    let detached = request(
        &app,
        Method::POST,
        device_management_protocol::UNBIND_PATH,
        Some(token),
        None,
    )
    .await;
    assert_eq!(detached.0, StatusCode::NO_CONTENT);
    check_wakes(true);
    assert!(policy(&app, &ids[0].1).await.peers.is_empty());

    drop(registration);
    state.compact_wakes.notify(std::slice::from_ref(controller));
    check_wakes(false);
}

#[tokio::test]
async fn compact_account_replacement_wakes_current_peers_but_retry_does_not() {
    use crate::db::accounts;
    use device_management_protocol::InstanceRole;
    use futures_util::FutureExt;

    let state = test_state().await.with_compact_policy();
    let app = router(state.clone(), test_runtime()).unwrap();
    let username = "paired@example.test";
    let password = "Long-account-password!";
    let encoded = server_foundation::admin_auth::hash_password(password).unwrap();
    let account_id = accounts::create_user(&state.pool, username.into(), &encoded, "fixture-admin")
        .await
        .unwrap()
        .account_id
        .to_string();
    let host = {
        let token = db::random_token();
        let binding = accounts::enroll(
            &state.pool,
            &state.secrets,
            &account_id,
            accounts::Enrollment {
                installation_id: uuid::Uuid::new_v4(),
                name: "Account host",
                role: InstanceRole::Controlled,
                credential: &token,
            },
        )
        .await
        .unwrap();
        binding.device_id.to_string()
    };
    let installation_id = uuid::Uuid::new_v4();
    let enrollment = |credential: &str| {
        let payload = serde_json::json!({
            "username": username, "password": password, "role": "controller",
            "name": "Account controller", "installation_id": installation_id, "credential": credential,
        });
        request(
            &app,
            Method::POST,
            "/device-management/v4/account/enroll",
            None,
            Some(payload),
        )
    };
    let old = db::random_token();
    assert_eq!(enrollment(&old).await.0, StatusCode::OK);
    let wake = state.operations.wake_for_device(&host);
    let _guard = state.compact_wakes.register(&host, &wake);
    assert_eq!(enrollment(&old).await.0, StatusCode::OK);
    assert!(wake.notified().now_or_never().is_none());

    let new = db::random_token();
    assert_eq!(enrollment(&new).await.0, StatusCode::OK);
    assert!(wake.notified().now_or_never().is_some());
    assert!(db::authenticate_device(&state.pool, &old).await.is_err());
    assert_eq!(enrollment(&new).await.0, StatusCode::OK);
    assert!(wake.notified().now_or_never().is_none());
}

#[tokio::test]
async fn compact_mode_confirms_current_policy_without_heartbeat_write() {
    use device_management_protocol::{
        Backend, Capabilities, ClientOs, ExecutionMode, HostAddress, InstanceRole, PROTOCOL,
        compact_access::{
            COMPACT_WEBSOCKET_SUBPROTOCOL, KnownSnapshot, PendingRenewal, RenewalMessage,
        },
    };
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as Frame, client::IntoClientRequest},
    };

    timeout(Duration::from_secs(10), async {
        let state = test_state().await.with_compact_policy();
        let mut devices = Vec::new();
        for role in [InstanceRole::Controller, InstanceRole::Controlled] {
            let ticket =
                db::create_device(&state.pool, &state.secrets, role.as_str(), role, "admin")
                    .await
                    .unwrap();
            let token = db::random_token();
            let binding = db::enroll(
                &state.pool,
                &ticket.device.id,
                uuid::Uuid::new_v4(),
                &ticket.token,
                &token,
            )
            .await
            .unwrap();
            devices.push((binding, token));
        }
        let [(controller, token), (host, host_token)] = devices.as_slice() else {
            unreachable!()
        };
        let controller_id = controller.device_id.to_string();
        let revision = crate::access::rules(&state.pool, &controller_id)
            .await
            .unwrap()
            .revision;
        crate::access::replace_rules(
            &state.pool,
            &controller_id,
            crate::access::UpdateAccessRules {
                peer_ids: vec![host.device_id.to_string()],
                expected_revision: revision,
            },
            "admin",
        )
        .await
        .unwrap();
        let pool = state.pool.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(
            axum::serve(listener, router(state, test_runtime()).unwrap()).into_future(),
        );
        let connect = |token: &str, subprotocol: &str| {
            let mut request = format!("ws://{address}{}", device_management_protocol::CONNECT_PATH)
                .into_client_request()
                .unwrap();
            request.headers_mut().insert(
                header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            );
            request
                .headers_mut()
                .insert("sec-websocket-protocol", subprotocol.parse().unwrap());
            connect_async(request)
        };
        let hello = |binding: &device_management_protocol::Binding, role| {
            Frame::Text(
                serde_json::to_string(&ClientMessage::Hello {
                    binding: binding.clone(),
                    capabilities: Capabilities {
                        role,
                        protocol: PROTOCOL.into(),
                        client_version: "test".into(),
                        os: ClientOs::LinuxX86_64,
                        backend: Backend::Rustdesk,
                        execution_mode: ExecutionMode::Embedded,
                        diagnostics: true,
                    },
                    active_operation: None,
                })
                .unwrap()
                .into(),
            )
        };
        let (mut legacy, response) = connect(host_token, WEBSOCKET_SUBPROTOCOL).await.unwrap();
        assert_eq!(
            response.headers()["sec-websocket-protocol"],
            WEBSOCKET_SUBPROTOCOL
        );
        legacy
            .send(hello(host, InstanceRole::Controlled))
            .await
            .unwrap();
        let frame = legacy.next().await.unwrap().unwrap();
        assert!(matches!(
            device_management_protocol::decode_manager_message(frame.to_text().unwrap().as_bytes())
                .unwrap(),
            ManagerMessage::AccessPolicy { .. }
        ));
        legacy
            .send(Frame::Text(
                serde_json::to_string(&ClientMessage::Heartbeat {
                    diagnostics: None,
                    addresses: vec![HostAddress {
                        host: "synthetic.invalid".into(),
                        port: 21118,
                    }],
                })
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();
        while db::get_device(&pool, &host.device_id.to_string())
            .await
            .unwrap()
            .addresses_json
            .is_none()
        {
            tokio::task::yield_now().await;
        }

        let (mut socket, response) = connect(token, COMPACT_WEBSOCKET_SUBPROTOCOL).await.unwrap();
        assert_eq!(
            response.headers()["sec-websocket-protocol"],
            COMPACT_WEBSOCKET_SUBPROTOCOL
        );
        socket
            .send(hello(controller, InstanceRole::Controller))
            .await
            .unwrap();

        let first = socket.next().await.unwrap().unwrap();
        let RenewalMessage::PolicySnapshot { snapshot, policy } =
            RenewalMessage::decode(first.to_text().unwrap().as_bytes()).unwrap()
        else {
            panic!("expected compact-mode full policy");
        };
        let current =
            KnownSnapshot::new(snapshot, *policy, controller, InstanceRole::Controller).unwrap();
        assert_eq!(current.policy().peers[0].binding, *host);
        let seen_before = db::get_device(&pool, &controller_id)
            .await
            .unwrap()
            .last_seen_at_micros;
        let pending = PendingRenewal::start(&current, std::time::Instant::now());
        socket
            .send(Frame::Text(
                serde_json::to_string(&RenewalMessage::ProvePolicy {
                    request: pending.request(),
                })
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();

        let frame = socket.next().await.unwrap().unwrap();
        let reply = RenewalMessage::decode(frame.to_text().unwrap().as_bytes()).unwrap();
        assert!(matches!(reply, RenewalMessage::PolicyRenewed { .. }));

        let now = std::time::Instant::now();
        let verified = pending.accept(reply, &current, now).unwrap();
        assert_eq!(verified.peers[0].device_id, host.device_id);
        assert!(now < verified.peers[0].addresses_until);
        let seen_after = db::get_device(&pool, &controller_id)
            .await
            .unwrap()
            .last_seen_at_micros;
        assert_eq!(seen_before, seen_after, "proof is not a device heartbeat");

        let replacement_address = HostAddress {
            host: "changed.invalid".into(),
            port: 21118,
        };
        legacy
            .send(Frame::Text(
                serde_json::to_string(&ClientMessage::Heartbeat {
                    diagnostics: None,
                    addresses: vec![replacement_address.clone()],
                })
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();
        let frame = socket.next().await.unwrap().unwrap();
        let RenewalMessage::PolicySnapshot {
            snapshot: changed,
            policy,
        } = RenewalMessage::decode(frame.to_text().unwrap().as_bytes()).unwrap()
        else {
            panic!("committed address update must be visible without another proof");
        };
        assert!(changed > snapshot);
        assert_eq!(policy.peers[0].addresses, [replacement_address]);

        legacy.close(None).await.unwrap();
        let frame = socket.next().await.unwrap().unwrap();
        let RenewalMessage::PolicySnapshot {
            snapshot: closed,
            policy,
        } = RenewalMessage::decode(frame.to_text().unwrap().as_bytes()).unwrap()
        else {
            panic!("confirmed close must update presence, not revoke the peer");
        };
        assert!(closed > changed);
        assert_eq!(policy.peers[0].binding, *host);
        assert!(!policy.peers[0].online && policy.peers[0].addresses.is_empty());
        drop(socket);
        server.abort();
        let _ = server.await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn administrator_user_management_deletes_sessions_and_owned_devices() {
    use serde_json::json;

    let state = test_state().await;
    let app = router(state.clone(), test_runtime()).unwrap();
    let administrator = test_device_administrator(&state, &app).await;
    let credentials = json!({"username":"user@example.test","password":"user-password-2026"});
    let create = || {
        administrator(Method::POST, "/api/v1/users")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(credentials.to_string()))
            .unwrap()
    };
    let mut missing_csrf = create();
    missing_csrf
        .headers_mut()
        .remove(server_foundation::admin_auth::CSRF_HEADER);
    assert_eq!(
        app.clone().oneshot(missing_csrf).await.unwrap().status(),
        StatusCode::FORBIDDEN,
    );
    let created = app.clone().oneshot(create()).await.unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let user: Value =
        serde_json::from_slice(&created.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(user.as_object().unwrap().len(), 3);
    assert_eq!(user["username"], "user@example.test");
    let account_id = user["account_id"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(account_id).is_ok());
    assert!(chrono::DateTime::parse_from_rfc3339(user["created_at"].as_str().unwrap()).is_ok());

    let listed = app
        .clone()
        .oneshot(
            administrator(Method::GET, "/api/v1/users")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    assert_eq!(listed.headers()[header::CACHE_CONTROL], "no-store");
    let users: Value =
        serde_json::from_slice(&listed.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(users, json!([user]));

    let login = app
        .clone()
        .oneshot(
            Request::post("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::HOST, "localhost")
                .header(header::ORIGIN, "http://localhost")
                .header(
                    server_foundation::admin_auth::SEC_FETCH_SITE_HEADER,
                    "same-origin",
                )
                .body(Body::from(credentials.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::UNAUTHORIZED);
    assert!(!login.headers().contains_key(header::SET_COOKIE));

    let legacy_token = db::random_token();
    let now = db::now_micros().unwrap();
    sqlx::query("INSERT INTO account_sessions VALUES(?,?,?,?)")
        .bind(db::token_hash(&legacy_token).as_slice())
        .bind(account_id)
        .bind(now)
        .bind(now + 60_000_000)
        .execute(&state.pool)
        .await
        .unwrap();

    let (status, _) = request(
        &app,
        Method::GET,
        "/api/v1/users",
        Some(&legacy_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let admin_cookie = server_foundation::admin_core::session_cookie_name(
        ADMIN_SESSION_NAMESPACE,
        state.administrator_origin_mode,
    )
    .unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/v1/users")
                .header(header::COOKIE, format!("{admin_cookie}={legacy_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let token = db::random_token();
    let (status, binding) = request(
        &app, Method::POST, "/device-management/v4/account/enroll", None,
        Some(json!({"username":credentials["username"],"password":credentials["password"],
            "role":"controller","name":"controller","installation_id":uuid::Uuid::new_v4(),"credential":token})),
    ).await;
    assert_eq!(status, StatusCode::OK, "{binding}");
    let device_id = binding["device_id"].as_str().unwrap();
    let wake = state.operations.wake_for_device(device_id);

    let path = format!("/api/v1/users/{account_id}");
    let delete = || {
        administrator(Method::DELETE, &path)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(delete()).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    timeout(Duration::from_millis(100), wake.notified())
        .await
        .unwrap();
    assert_eq!(
        app.clone().oneshot(delete()).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let legacy_sessions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM account_sessions WHERE account_id=?")
            .bind(account_id)
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(legacy_sessions, 0);
    let (status, _) = request(
        &app,
        Method::GET,
        device_management_protocol::IDENTITY_PATH,
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let devices: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices WHERE device_id=?")
        .bind(device_id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(devices, 0);
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_logs WHERE target=? ORDER BY audit_id")
            .bind(account_id)
            .fetch_all(&state.pool)
            .await
            .unwrap();
    assert_eq!(actions, ["account.register", "account.delete"]);
}

#[tokio::test]
async fn administrator_password_reset_updates_native_login_and_preserves_devices() {
    use crate::db::accounts;
    use serde_json::json;

    let state = test_state().await;
    let app = router(state.clone(), test_runtime()).unwrap();
    let administrator = test_device_administrator(&state, &app).await;
    let username = "host@example.test";
    let old_password = "original-password-2026";
    let new_password = "replacement-password-2026";
    let original_hash = server_foundation::admin_auth::hash_password(old_password).unwrap();
    let user = accounts::create_user(
        &state.pool,
        username.into(),
        &original_hash,
        "fixture-admin",
    )
    .await
    .unwrap();
    let recipient = "recipient@example.test";
    accounts::create_user(
        &state.pool,
        recipient.into(),
        &original_hash,
        "fixture-admin",
    )
    .await
    .unwrap();

    let token = db::random_token();
    let installation = uuid::Uuid::new_v4();
    let enroll = |password: &str| {
        request(
            &app,
            Method::POST,
            "/device-management/v4/account/enroll",
            None,
            Some(
                json!({"username":username, "password":password, "name":"Fixture host",
            "role":"controller", "installation_id":installation, "credential":token}),
            ),
        )
    };
    let binding = enroll(old_password).await;
    assert_eq!(binding.0, StatusCode::OK);
    let host = db::random_token();
    let host_installation = uuid::Uuid::new_v4();
    let activation = issue_activation(&app, &token, host_installation, &host).await;
    assert_eq!(
        redeem_activation(&app, &activation, host_installation, &host).await,
        binding
    );
    let sharing_path = "/device-management/v4/sharing";
    let grant_path = format!("{sharing_path}/{recipient}");
    assert_eq!(
        request(
            &app,
            Method::PUT,
            &grant_path,
            Some(&host),
            Some(json!({"allowed":true}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );

    let path = format!("/api/v1/users/{}/password", user.account_id);
    let valid_body = json!({"password":new_password});
    let reset = |path: &str, body: &Value| {
        administrator(Method::PUT, path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    assert_eq!(
        request(
            &app,
            Method::PUT,
            &path,
            Some(&token),
            Some(valid_body.clone())
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let mut missing_csrf = reset(&path, &valid_body);
    missing_csrf
        .headers_mut()
        .remove(server_foundation::admin_auth::CSRF_HEADER);
    assert_eq!(
        app.clone().oneshot(missing_csrf).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    for body in [
        json!({"password":"a password with spaces"}),
        json!({"password":new_password,"username":username}),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(reset(&path, &body))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    let unknown = format!("/api/v1/users/{}/password", uuid::Uuid::new_v4());
    assert_eq!(
        app.clone()
            .oneshot(reset(&unknown, &valid_body))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    sqlx::query(
        "CREATE TEMP TRIGGER reject_password_reset BEFORE INSERT ON audit_logs \
         WHEN NEW.action='account.password.reset' BEGIN SELECT RAISE(ABORT,'fixture rollback'); END",
    )
    .execute(&state.pool).await.unwrap();
    assert_eq!(
        app.clone()
            .oneshot(reset(&path, &valid_body))
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let stale_account = accounts::password_record(&state.pool, username)
        .await
        .unwrap()
        .unwrap();
    assert!(stale_account.password_hash == original_hash);
    sqlx::query("DROP TRIGGER reject_password_reset")
        .execute(&state.pool)
        .await
        .unwrap();

    let response = app
        .clone()
        .oneshot(reset(&path, &valid_body))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty()
    );
    let stale = accounts::enroll_affected(
        &state.pool,
        &state.secrets,
        &stale_account,
        accounts::Enrollment {
            installation_id: installation,
            name: "Fixture host",
            role: device_management_protocol::InstanceRole::Controller,
            credential: &db::random_token(),
        },
        false,
    )
    .await;
    assert!(matches!(stale, Err(AppError::Unauthorized)));
    assert_eq!(
        request(
            &app,
            Method::GET,
            device_management_protocol::IDENTITY_PATH,
            Some(&token),
            None
        )
        .await,
        binding
    );
    assert_eq!(
        request(&app, Method::GET, sharing_path, Some(&host), None).await,
        (StatusCode::OK, json!({"users":[recipient]}))
    );

    assert_eq!(enroll(old_password).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(enroll(new_password).await, binding);

    let audit: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT action,detail FROM audit_logs WHERE target=? ORDER BY audit_id")
            .bind(user.account_id.to_string())
            .fetch_all(&state.pool)
            .await
            .unwrap();
    assert_eq!(
        audit,
        [
            ("account.register".into(), None),
            ("account.password.reset".into(), None)
        ]
    );
}

#[tokio::test]
async fn authenticated_hosts_share_only_their_own_device_and_wake_affected_peers() {
    use crate::db::accounts::{self, Enrollment};
    use device_management_protocol::InstanceRole;
    use serde_json::json;

    let state = test_state().await;
    let app = router(state.clone(), test_runtime()).unwrap();
    let password = server_foundation::admin_auth::hash_password("fixture-password-2026").unwrap();
    let owner = accounts::create_user(
        &state.pool,
        "owner@example.test".into(),
        &password,
        "fixture-admin",
    )
    .await
    .unwrap()
    .account_id
    .to_string();
    let recipient = accounts::create_user(
        &state.pool,
        "reader@example.test".into(),
        &password,
        "fixture-admin",
    )
    .await
    .unwrap()
    .account_id
    .to_string();

    async fn enroll(
        state: &WorkerState,
        account: &str,
        role: InstanceRole,
    ) -> (device_management_protocol::Binding, String) {
        let token = db::random_token();
        let binding = accounts::enroll(
            &state.pool,
            &state.secrets,
            account,
            Enrollment {
                installation_id: uuid::Uuid::new_v4(),
                name: "fixture",
                role,
                credential: &token,
            },
        )
        .await
        .unwrap();
        (binding, token)
    }

    let (first, first_token) = enroll(&state, &owner, InstanceRole::Controlled).await;
    let (second, second_token) = enroll(&state, &owner, InstanceRole::Controlled).await;
    let (controller, controller_token) = enroll(&state, &recipient, InstanceRole::Controller).await;
    let path = "/device-management/v4/sharing";
    let reader_path = format!("{path}/reader%40example.test");
    for token in [&first_token, &second_token] {
        let (status, _) = request(
            &app,
            Method::PUT,
            &reader_path,
            Some(token),
            Some(json!({"allowed":true})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, shared) = request(&app, Method::GET, path, Some(token), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(shared, json!({"users":["reader@example.test"]}));
    }
    assert_eq!(policy(&app, &controller_token).await.peers.len(), 2);

    let first_wake = state
        .operations
        .wake_for_device(&first.device_id.to_string());
    let controller_wake = state
        .operations
        .wake_for_device(&controller.device_id.to_string());
    let (status, _) = request(
        &app,
        Method::PUT,
        &reader_path,
        Some(&first_token),
        Some(json!({"allowed":false})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    for wake in [first_wake, controller_wake] {
        timeout(Duration::from_millis(100), wake.notified())
            .await
            .unwrap();
    }
    let (status, shared) = request(&app, Method::GET, path, Some(&first_token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shared, json!({"users":[]}));
    let peers = policy(&app, &controller_token).await.peers;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].binding, second);

    let (status, _) = request(
        &app,
        Method::PUT,
        &reader_path,
        Some(&controller_token),
        Some(json!({"allowed":true})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = request(
        &app,
        Method::POST,
        device_management_protocol::UNBIND_PATH,
        Some(&first_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = request(
        &app,
        Method::PUT,
        &reader_path,
        Some(&first_token),
        Some(json!({"allowed":true})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

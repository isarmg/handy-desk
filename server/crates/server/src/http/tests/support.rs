use crate::{
    crypto::SecretBox,
    db,
    http::{WorkerState, router},
};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::Value;
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

pub(super) fn test_runtime() -> server_foundation::server_runtime::RuntimeHandle {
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

pub(super) async fn test_state() -> WorkerState {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db::initialize_empty(&pool).await.unwrap();
    WorkerState::new(pool, SecretBox::new("test", [2; 32]).unwrap(), false, None).unwrap()
}

pub(super) async fn test_router() -> Router {
    router(test_state().await, test_runtime()).unwrap()
}

pub(super) async fn request(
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

pub(super) async fn policy(app: &Router, token: &str) -> device_management_protocol::AccessPolicy {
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

pub(super) async fn issue_activation(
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

pub(super) async fn redeem_activation(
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

pub(super) async fn test_device_administrator(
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

pub(super) async fn test_server() -> (WorkerState, Router) {
    let state = test_state().await;
    let app = router(state.clone(), test_runtime()).unwrap();
    (state, app)
}

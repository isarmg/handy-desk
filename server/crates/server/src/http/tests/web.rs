use super::support::{test_router, test_runtime, test_state};
use crate::{
    crypto::SecretBox,
    db,
    http::{WorkerState, router},
};
use axum::{
    body::Body,
    http::{HeaderValue, Method, Request, StatusCode, header},
};
use chrono::Utc;
use http_body_util::BodyExt;
use serde_json::Value;
use server_foundation::{
    admin_core::AdministratorService, admin_sqlite::SqliteAdministratorStore, error::ErrorEnvelope,
};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;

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
        None,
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

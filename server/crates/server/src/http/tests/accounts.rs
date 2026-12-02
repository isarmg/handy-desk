use super::support::{
    issue_activation, policy, redeem_activation, request, test_device_administrator, test_server,
};
use crate::{
    AppError, db,
    http::{ADMIN_SESSION_NAMESPACE, WorkerState},
};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use device_management_protocol::{ClientMessage, ManagerMessage, WEBSOCKET_SUBPROTOCOL};
use http_body_util::BodyExt;
use serde_json::Value;
use std::time::Duration;
use tokio::time::timeout;
use tower::ServiceExt;

#[tokio::test]
async fn native_account_enrollment_exposes_one_binding_with_separate_role_scopes() {
    use crate::db::accounts;
    use device_management_protocol::{IDENTITY_PATH, UNBIND_PATH};
    use serde_json::json;

    let (state, app) = test_server().await;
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

    let (state, app) = test_server().await;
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

    let (state, app) = test_server().await;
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
async fn administrator_user_management_deletes_sessions_and_owned_devices() {
    use serde_json::json;

    let (state, app) = test_server().await;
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

    let (state, app) = test_server().await;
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

    let (state, app) = test_server().await;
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

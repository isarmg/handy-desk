use super::support::{
    policy, request, test_device_administrator, test_router, test_runtime, test_server, test_state,
};
use crate::{
    AppError,
    crypto::SecretBox,
    db,
    http::{WorkerState, clients::require_client_channel, router},
};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
};
use device_management_protocol::{ClientMessage, ManagerMessage, WEBSOCKET_SUBPROTOCOL};
use http_body_util::BodyExt;
use serde_json::Value;
use server_foundation::error::ErrorEnvelope;
use sqlx::sqlite::SqlitePoolOptions;
use std::time::Duration;
use tokio::time::timeout;
use tower::ServiceExt;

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
async fn device_identity_keeps_corrupt_storage_distinct_from_unknown_credentials() {
    let (state, app) = test_server().await;
    let ticket = db::create_device(
        &state.pool,
        &state.secrets,
        "Device",
        device_management_protocol::InstanceRole::Controlled,
        "fixture",
    )
    .await
    .unwrap();
    let credential = db::random_token();
    let binding = db::enroll(
        &state.pool,
        &ticket.device.id,
        uuid::Uuid::new_v4(),
        &ticket.token,
        &credential,
    )
    .await
    .unwrap();
    let identity = |token| {
        request(
            &app,
            Method::GET,
            device_management_protocol::IDENTITY_PATH,
            Some(token),
            None,
        )
    };
    let (status, response) = identity(&credential).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response, serde_json::to_value(binding).unwrap());
    let unknown = db::random_token();
    assert_eq!(identity(&unknown).await.0, StatusCode::UNAUTHORIZED);

    sqlx::query("UPDATE devices SET installation_id=? WHERE device_id=?")
        .bind("g".repeat(36))
        .bind(&ticket.device.id)
        .execute(&state.pool)
        .await
        .unwrap();
    assert_eq!(
        identity(&credential).await.0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
}

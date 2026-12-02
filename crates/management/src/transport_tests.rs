use super::*;
use crate::{
    engine::{ExecutionRecord, JournalError, MAX_PENDING_RESULTS},
    host::HostError,
};
use async_trait::async_trait;
use device_management_protocol::*;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{net::TcpListener, sync::Notify};
use tokio_tungstenite::{accept_async, connect_async};
#[test]
fn cleartext_management_connections_are_limited_to_loopback_and_private_ip_literals() {
    for endpoint in [
        "wss://manager.example/device-management/v4/connect",
        "ws://localhost:18104/device-management/v4/connect",
        "ws://127.0.0.1:18104/device-management/v4/connect",
        "ws://[::1]:18104/device-management/v4/connect",
        "ws://10.0.0.1:18104/device-management/v4/connect",
        "ws://172.16.0.1:18104/device-management/v4/connect",
        "ws://172.31.255.254:18104/device-management/v4/connect",
        "ws://192.168.31.245:18104/device-management/v4/connect",
        "ws://[fc00::1]:18104/device-management/v4/connect",
        "ws://[fdff::1]:18104/device-management/v4/connect",
    ] {
        assert!(ManagerConnection::new(endpoint, Zeroizing::new("a".repeat(64))).is_ok());
    }
    for endpoint in [
        "ws://manager.example/device-management/v4/connect",
        "ws://8.8.8.8:18104/device-management/v4/connect",
        "ws://0.0.0.0:18104/device-management/v4/connect",
        "ws://172.15.255.255:18104/device-management/v4/connect",
        "ws://172.32.0.0:18104/device-management/v4/connect",
        "ws://192.169.0.0:18104/device-management/v4/connect",
        "ws://169.254.1.1:18104/device-management/v4/connect",
        "ws://100.64.0.1:18104/device-management/v4/connect",
        "ws://[2001:db8::1]:18104/device-management/v4/connect",
        "ws://[fe80::1]:18104/device-management/v4/connect",
        "ws://[::ffff:192.168.31.245]:18104/device-management/v4/connect",
        "ws://192.168.31.245.example.com:18104/device-management/v4/connect",
        "ws://user:secret@192.168.31.245:18104/device-management/v4/connect",
        "ws://192.168.31.245:18104/device-management/v4/connect?token=x",
        "ws://192.168.31.245:18104/device-management/v4/connect#fragment",
        "ws://192.168.31.245:18104/other",
        "ws://localhost.example.com:18104/device-management/v4/connect",
        "ws://user:secret@localhost:18104/device-management/v4/connect",
        "ws://localhost:18104/device-management/v4/connect?token=x",
        "ws://localhost:18104/other",
    ] {
        assert!(ManagerConnection::new(endpoint, Zeroizing::new("a".repeat(64))).is_err());
    }
}

#[derive(Clone, Default)]
struct Facts(Arc<Mutex<BTreeMap<String, ExecutionRecord>>>);
#[async_trait]
impl Journal for Facts {
    async fn pending_results(&self) -> Result<Vec<(String, ExecutionRecord)>, JournalError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, v)| !v.acknowledged)
            .map(|(id, v)| (id.clone(), v.clone()))
            .collect())
    }
    async fn load(&self, id: &str) -> Result<Option<ExecutionRecord>, JournalError> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    async fn create(&self, id: &str, r: &ExecutionRecord) -> Result<(), JournalError> {
        let mut facts = self.0.lock().unwrap();
        if facts.values().filter(|record| !record.acknowledged).count() >= MAX_PENDING_RESULTS {
            return Err(JournalError::Full);
        }
        assert!(facts.insert(id.into(), r.clone()).is_none());
        Ok(())
    }
    async fn replace(&self, id: &str, r: &ExecutionRecord) -> Result<(), JournalError> {
        self.0.lock().unwrap().insert(id.into(), r.clone());
        Ok(())
    }
}
struct Host {
    started: Arc<Notify>,
    release: Arc<Notify>,
    calls: Arc<AtomicUsize>,
}
#[async_trait]
impl RustDeskHost for Host {
    async fn diagnostics(&self) -> Result<DiagnosticSnapshot, HostError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        self.release.notified().await;
        Ok(DiagnosticSnapshot::awaiting_integration())
    }
}
type Peer = WebSocketStream<TcpStream>;
async fn sockets() -> (Socket, Peer) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (client, server) = tokio::join!(connect_async(format!("ws://{address}")), async {
        let (stream, _) = listener.accept().await.unwrap();
        accept_async(stream).await.unwrap()
    });
    (client.unwrap().0, server)
}
async fn receive(peer: &mut Peer) -> ClientMessage {
    loop {
        let frame = peer.next().await.unwrap().unwrap();
        if let Message::Text(text) = frame {
            let message = serde_json::from_str(&text).unwrap();
            if !matches!(message, ClientMessage::Heartbeat { .. }) {
                return message;
            }
        }
    }
}
async fn transmit(peer: &mut Peer, message: ManagerMessage) {
    peer.send(Message::Text(
        serde_json::to_string(&message).unwrap().into(),
    ))
    .await
    .unwrap()
}

#[tokio::test]
async fn compact_snapshot_only_grants_after_confirmation_and_revoke_clears() {
    use std::num::NonZeroU64;

    timeout(Duration::from_secs(10), async {
        let binding = Binding {
            manager_id: uuid::Uuid::new_v4(),
            device_id: uuid::Uuid::new_v4(),
            installation_id: uuid::Uuid::new_v4(),
        };
        let caps = Capabilities {
            role: InstanceRole::Controller,
            protocol: PROTOCOL.into(),
            client_version: "test".into(),
            os: ClientOs::LinuxX86_64,
            backend: Backend::Rustdesk,
            execution_mode: ExecutionMode::Embedded,
            diagnostics: true,
        };
        let executor = Arc::new(Executor::new_with_capabilities(
            binding.clone(),
            caps.clone(),
            Host {
                started: Arc::new(Notify::new()),
                release: Arc::new(Notify::new()),
                calls: Arc::new(AtomicUsize::new(0)),
            },
            Facts::default(),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connection = ManagerConnection::new(
            &format!("ws://{}{CONNECT_PATH}", listener.local_addr().unwrap()),
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap()
        .with_compact_policy();
        let mut observed = connection.access_policy();
        let policy = AccessPolicy {
            binding: binding.clone(),
            role: caps.role,
            valid_for_ms: ACCESS_LEASE_MS,
            peers: vec![],
        };
        let (_health, receiver) = watch::channel(HealthObservation::default());
        let (_shutdown, shutdown) = watch::channel(false);
        let running = tokio::spawn(async move {
            connection
                .run(binding, caps, executor, receiver, shutdown)
                .await
        });
        let (stream, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)] // Tungstenite fixes the handshake callback's error type.
        let mut peer = tokio_tungstenite::accept_hdr_async(
            stream,
            |request: &tungstenite::handshake::server::Request,
             mut response: tungstenite::handshake::server::Response| {
                assert_eq!(
                    request.headers()[header::SEC_WEBSOCKET_PROTOCOL],
                    COMPACT_WEBSOCKET_SUBPROTOCOL
                );
                response.headers_mut().insert(
                    header::SEC_WEBSOCKET_PROTOCOL,
                    header::HeaderValue::from_static(COMPACT_WEBSOCKET_SUBPROTOCOL),
                );
                Ok(response)
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            receive(&mut peer).await,
            ClientMessage::Hello { .. }
        ));
        peer.send(Message::Text(
            serde_json::to_string(&RenewalMessage::PolicySnapshot {
                snapshot: NonZeroU64::MIN,
                policy: Box::new(policy),
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
        let request = loop {
            let frame = peer.next().await.unwrap().unwrap();
            if let Message::Text(text) = frame
                && let Ok(RenewalMessage::ProvePolicy { request }) =
                    RenewalMessage::decode(text.as_bytes())
            {
                break request;
            }
        };
        assert!(
            observed.borrow().is_none(),
            "a snapshot alone is not a lease"
        );
        peer.send(Message::Text(
            serde_json::to_string(&RenewalMessage::PolicyRenewed {
                request,
                peers: vec![],
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
        // Matching Pong synchronizes receipt after the compact frame without a timing sleep.
        peer.send(Message::Ping(b"after-proof".to_vec().into()))
            .await
            .unwrap();
        loop {
            if let Message::Pong(bytes) = peer.next().await.unwrap().unwrap()
                && bytes.as_ref() == b"after-proof"
            {
                break;
            }
        }
        observed.changed().await.unwrap();
        let before = observed.borrow().as_ref().unwrap().clone();
        assert!(before.compact_deadlines.is_some());
        assert!(before.policy().is_some());
        transmit(&mut peer, ManagerMessage::Revoked {}).await;
        assert_eq!(running.await.unwrap(), Err(TransportError::Revoked));
        assert!(before.policy().is_none());
        assert!(observed.borrow().is_none());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn revoked_session_finishes_owned_execution_before_returning() {
    timeout(Duration::from_secs(5), async {
        let binding = Binding {
            manager_id: uuid::Uuid::new_v4(),
            device_id: uuid::Uuid::new_v4(),
            installation_id: uuid::Uuid::new_v4(),
        };
        let caps = Capabilities {
            role: device_management_protocol::InstanceRole::Controlled,
            protocol: PROTOCOL.into(),
            client_version: "test".into(),
            os: ClientOs::LinuxX86_64,
            backend: Backend::Rustdesk,
            execution_mode: ExecutionMode::Embedded,
            diagnostics: true,
        };
        let task = Task {
            protocol: TASK_PROTOCOL.into(),
            operation_id: format!("op_{}", uuid::Uuid::new_v4()),
            binding: binding.clone(),
            permission: Permission::ReadDiagnostics,
            command: Command::ReadDiagnostics {},
        };
        let facts = Facts::default();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let executor = Arc::new(Executor::new_with_capabilities(
            binding.clone(),
            caps.clone(),
            Host {
                started: started.clone(),
                release: release.clone(),
                calls: Arc::new(AtomicUsize::new(0)),
            },
            facts.clone(),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connection = ManagerConnection::new(
            &format!("ws://{}{CONNECT_PATH}", listener.local_addr().unwrap()),
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap();
        let (_health, receiver) = watch::channel(HealthObservation::default());
        let (_shutdown, shutdown) = watch::channel(false);
        let running = tokio::spawn(async move {
            connection
                .run(binding, caps, executor, receiver, shutdown)
                .await
        });
        let (stream, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)] // Tungstenite fixes the handshake callback's error type.
        let mut peer = tokio_tungstenite::accept_hdr_async(
            stream,
            |_: &tungstenite::handshake::server::Request,
             mut response: tungstenite::handshake::server::Response| {
                response.headers_mut().insert(
                    header::SEC_WEBSOCKET_PROTOCOL,
                    header::HeaderValue::from_static(WEBSOCKET_SUBPROTOCOL),
                );
                Ok(response)
            },
        )
        .await
        .unwrap();
        receive(&mut peer).await;
        let expires = (std::time::SystemTime::now() + Duration::from_secs(10))
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        transmit(
            &mut peer,
            ManagerMessage::Task {
                mode: DeliveryMode::Execute,
                task: Box::new(task.clone()),
                expires_at_unix_ms: expires,
                remaining_ms: 10_000,
            },
        )
        .await;
        started.notified().await;
        transmit(&mut peer, ManagerMessage::Revoked {}).await;
        // Socket closure confirms revocation was processed before checking the owner.
        while peer.next().await.is_some() {}
        assert!(
            !running.is_finished(),
            "revocation must not leave owned work running after its owner returns"
        );
        release.notify_one();
        assert_eq!(running.await.unwrap(), Err(TransportError::Revoked));
        let record = facts.load(&task.operation_id).await.unwrap().unwrap();
        assert!(matches!(
            record.report,
            Some(Report::DiagnosticsRead { .. })
        ));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn embedded_execution_survives_socket_replacement_and_commits_the_receipt() {
    timeout(Duration::from_secs(15), async {
        let binding = Binding {
            manager_id: uuid::Uuid::new_v4(),
            device_id: uuid::Uuid::new_v4(),
            installation_id: uuid::Uuid::new_v4(),
        };
        let caps = Capabilities {
            role: device_management_protocol::InstanceRole::Controller,
            protocol: PROTOCOL.into(),
            client_version: "test".into(),
            os: ClientOs::LinuxX86_64,
            backend: Backend::Rustdesk,
            execution_mode: ExecutionMode::Embedded,
            diagnostics: true,
        };
        let task = Task {
            protocol: TASK_PROTOCOL.into(),
            operation_id: format!("op_{}", uuid::Uuid::new_v4()),
            binding: binding.clone(),
            permission: Permission::ReadDiagnostics,
            command: Command::ReadDiagnostics {},
        };
        let facts = Facts::default();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let executor = Arc::new(Executor::new_with_capabilities(
            binding.clone(),
            caps.clone(),
            Host {
                started: started.clone(),
                release: release.clone(),
                calls: calls.clone(),
            },
            facts.clone(),
        ));
        let connection = ManagerConnection::new(
            "wss://manager.example/device-management/v4/connect",
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap();
        let (_health, receiver) = watch::channel(HealthObservation::default());
        let mut access_receiver = connection.access_policy();
        let policy = AccessPolicy {
            binding: binding.clone(),
            role: InstanceRole::Controller,
            valid_for_ms: ACCESS_LEASE_MS,
            peers: vec![],
        };
        let (client, mut peer) = sockets().await;
        let first = tokio::spawn(async move {
            let mut state = ExecutionState::default();
            let outcome = connection
                .session_connected(
                    client,
                    &binding,
                    &caps,
                    executor.clone(),
                    &receiver,
                    &mut state,
                )
                .await;
            assert!(outcome.is_err());
            (state, connection, binding, caps, executor, receiver)
        });
        assert!(matches!(
            receive(&mut peer).await,
            ClientMessage::Hello { .. }
        ));
        transmit(
            &mut peer,
            ManagerMessage::AccessPolicy {
                policy: Box::new(policy),
            },
        )
        .await;
        timeout(Duration::from_secs(1), async {
            loop {
                access_receiver.changed().await.unwrap();
                if access_receiver.borrow().is_some() {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let retained = access_receiver.borrow().clone().unwrap();
        assert!(retained.policy().is_some());
        let expires = (std::time::SystemTime::now() + Duration::from_secs(10))
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        transmit(
            &mut peer,
            ManagerMessage::Task {
                mode: DeliveryMode::Execute,
                task: Box::new(task.clone()),
                expires_at_unix_ms: expires,
                remaining_ms: 10_000,
            },
        )
        .await;
        // Execute may arrive after the first heartbeat; observe actual host entry
        // instead of requiring a periodic Progress frame before its 10s budget.
        started.notified().await;
        drop(peer);
        let (mut state, connection, binding, caps, executor, receiver) = first.await.unwrap();
        assert!(state.active.is_some());
        assert!(access_receiver.borrow().is_none());
        assert!(retained.policy().is_none());
        release.notify_one();
        let (client, mut peer) = sockets().await;
        let second = tokio::spawn(async move {
            let result = connection
                .session_connected(client, &binding, &caps, executor, &receiver, &mut state)
                .await;
            state.shutdown().await.unwrap();
            result
        });
        assert!(matches!(
            receive(&mut peer).await,
            ClientMessage::Hello {
                active_operation: Some(_),
                ..
            }
        ));
        let ClientMessage::Result {
            operation_id,
            report,
        } = receive(&mut peer).await
        else {
            panic!("expected persisted result")
        };
        assert_eq!(operation_id, task.operation_id);
        assert_eq!(
            report,
            Report::DiagnosticsRead {
                snapshot: DiagnosticSnapshot::awaiting_integration()
            }
        );
        transmit(
            &mut peer,
            ManagerMessage::ResultAccepted {
                operation_id: operation_id.clone(),
                fingerprint: task.fingerprint().unwrap(),
                report_digest: device_management_protocol::report_digest(&report).unwrap(),
                finalized: true,
            },
        )
        .await;
        transmit(&mut peer, ManagerMessage::Revoked {}).await;
        assert!(matches!(
            second.await.unwrap(),
            Err(TransportError::Revoked)
        ));
        assert!(
            facts
                .load(&operation_id)
                .await
                .unwrap()
                .unwrap()
                .acknowledged
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    })
    .await
    .unwrap();
}

#[test]
fn compact_peer_presence_and_addresses_expire_independently_at_use() {
    use device_management_protocol::compact_access::PeerDeadlines;
    let start = std::time::Instant::now();
    let manager_id = uuid::Uuid::new_v4();
    let peer = AccessPeer {
        binding: Binding {
            manager_id,
            device_id: uuid::Uuid::new_v4(),
            installation_id: uuid::Uuid::new_v4(),
        },
        name: "Fixture".into(),
        role: InstanceRole::Controlled,
        online: true,
        addresses: vec![HostAddress {
            host: "synthetic.invalid".into(),
            port: 21118,
        }],
        session_key: SessionKey::from_bytes([7; 32]),
    };
    let valid_until = start + Duration::from_secs(30);
    let mut policy = AccessPolicy {
        binding: Binding {
            manager_id,
            device_id: uuid::Uuid::new_v4(),
            installation_id: uuid::Uuid::new_v4(),
        },
        role: InstanceRole::Controller,
        valid_for_ms: ACCESS_LEASE_MS,
        peers: vec![peer.clone()],
    };
    let observation = AccessObservation {
        policy: policy.clone(),
        received_at: Instant::now(),
        compact_deadlines: Some(RenewalDeadlines {
            valid_until,
            peers: vec![PeerDeadlines {
                device_id: peer.binding.device_id,
                online_until: start + Duration::from_secs(10),
                addresses_until: start + Duration::from_secs(3),
            }],
        }),
        current: Arc::new(AtomicBool::new(true)),
    };
    assert_eq!(
        observation.peer_status_at(&peer, start),
        (true, peer.addresses.as_slice())
    );
    assert_eq!(
        observation.peer_status_at(&peer, start + Duration::from_secs(3)),
        (true, &[][..])
    );
    assert_eq!(
        observation.peer_status_at(&peer, start + Duration::from_secs(10)),
        (false, &[][..])
    );
    assert_eq!(
        observation.peer_status_at(&peer, valid_until),
        (false, &[][..])
    );

    policy.peers.clear();
    let narrowed = observation.restrict_to(&policy).unwrap();
    assert!(!narrowed.permits(&peer.binding));
    assert_eq!(narrowed.compact_deadlines.unwrap().valid_until, valid_until);
}

#[test]
fn permission_observations_expire_and_replacements_invalidate_copies() {
    let binding = Binding {
        manager_id: uuid::Uuid::new_v4(),
        device_id: uuid::Uuid::new_v4(),
        installation_id: uuid::Uuid::new_v4(),
    };
    let peer = Binding {
        manager_id: binding.manager_id,
        device_id: uuid::Uuid::new_v4(),
        installation_id: uuid::Uuid::new_v4(),
    };
    let policy = AccessPolicy {
        binding,
        role: InstanceRole::Controlled,
        valid_for_ms: ACCESS_LEASE_MS,
        peers: vec![AccessPeer {
            binding: peer.clone(),
            name: "Controller".into(),
            session_key: SessionKey::from_bytes([7; 32]),
            role: InstanceRole::Controller,
            online: true,
            addresses: vec![],
        }],
    };
    let observation = AccessObservation {
        policy,
        received_at: Instant::now(),
        compact_deadlines: None,
        current: Arc::new(AtomicBool::new(true)),
    };
    assert!(observation.permits(&peer));
    let wrong = Binding {
        installation_id: uuid::Uuid::new_v4(),
        ..peer.clone()
    };
    assert!(!observation.permits(&wrong));
    let expired = AccessObservation {
        received_at: Instant::now() - Duration::from_millis(ACCESS_LEASE_MS),
        ..observation.clone()
    };
    assert!(!expired.permits(&peer));
    let (sender, receiver) = watch::channel(Some(observation.clone()));
    let renewed = AccessObservation {
        compact_deadlines: None,
        current: Arc::new(AtomicBool::new(true)),
        received_at: Instant::now(),
        ..observation.clone()
    };
    let view = receiver.borrow();
    let starting = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let sender = &sender;
        let starting = &starting;
        scope.spawn(move || {
            starting.wait();
            publish_policy(sender, Some(renewed));
        });
        starting.wait();
        let deadline = Instant::now() + Duration::from_millis(100);
        let still_authorized = loop {
            if !view.as_ref().unwrap().permits(&peer) {
                break false;
            }
            if Instant::now() >= deadline {
                break true;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        drop(view);
        assert!(
            still_authorized,
            "renewing a valid lease must not interrupt its reader"
        );
    });
    assert!(!observation.permits(&peer));
    let current = receiver.borrow().as_ref().unwrap().clone();
    assert!(current.permits(&peer));
    publish_policy(&sender, None);
    assert!(!current.permits(&peer));
}

#[tokio::test]
async fn address_heartbeats_follow_role_and_observation_freshness() {
    async fn scenario(role: InstanceRole, fresh: bool, observe_after_policy: bool) {
        let binding = Binding {
            manager_id: uuid::Uuid::new_v4(),
            device_id: uuid::Uuid::new_v4(),
            installation_id: uuid::Uuid::new_v4(),
        };
        let caps = Capabilities {
            role,
            protocol: PROTOCOL.into(),
            client_version: "test".into(),
            os: ClientOs::LinuxX86_64,
            backend: Backend::Rustdesk,
            execution_mode: ExecutionMode::Embedded,
            diagnostics: true,
        };
        let executor = Arc::new(Executor::new_with_capabilities(
            binding.clone(),
            caps.clone(),
            Host {
                started: Arc::new(Notify::new()),
                release: Arc::new(Notify::new()),
                calls: Arc::new(AtomicUsize::new(0)),
            },
            Facts::default(),
        ));
        let connection = ManagerConnection::new(
            "wss://manager.example/device-management/v4/connect",
            Zeroizing::new("a".repeat(64)),
        )
        .unwrap();
        let mut access = connection.access_policy();
        let addresses = vec![HostAddress {
            host: "host.example.com".into(),
            port: 21118,
        }];
        let observation = HealthObservation {
            diagnostics: None,
            addresses: addresses.clone(),
            observed_at: Some(
                Instant::now()
                    - if fresh {
                        Duration::ZERO
                    } else {
                        Duration::from_secs(31)
                    },
            ),
        };
        let (health, receiver) = watch::channel(if observe_after_policy {
            HealthObservation::default()
        } else {
            observation.clone()
        });
        let (client, mut peer) = sockets().await;
        let policy = AccessPolicy {
            binding: binding.clone(),
            role,
            valid_for_ms: ACCESS_LEASE_MS,
            peers: vec![],
        };
        let running = tokio::spawn(async move {
            connection
                .session_connected(
                    client,
                    &binding,
                    &caps,
                    executor,
                    &receiver,
                    &mut ExecutionState::default(),
                )
                .await
        });
        // Drain the initial heartbeat, which precedes the server's role assignment.
        loop {
            let frame = peer.next().await.unwrap().unwrap();
            if let Message::Text(text) = frame
                && matches!(
                    serde_json::from_str::<ClientMessage>(&text).unwrap(),
                    ClientMessage::Heartbeat { .. }
                )
            {
                break;
            }
        }
        transmit(
            &mut peer,
            ManagerMessage::AccessPolicy {
                policy: Box::new(policy),
            },
        )
        .await;
        if observe_after_policy {
            let authorized = access.wait_for(Option::is_some).await.unwrap();
            assert!(authorized.is_some());
            drop(authorized);
            health.send_replace(observation);
        }
        let expected = if fresh && role == InstanceRole::Controlled {
            addresses
        } else {
            vec![]
        };
        let limit = if expected.is_empty() {
            HEARTBEAT_INTERVAL + Duration::from_secs(2)
        } else {
            Duration::from_secs(2)
        };
        let actual = timeout(limit, async {
            loop {
                match peer.next().await.unwrap().unwrap() {
                    Message::Text(text) => {
                        if let ClientMessage::Heartbeat {
                            addresses: actual, ..
                        } = serde_json::from_str(&text).unwrap()
                        {
                            break actual;
                        }
                    }
                    Message::Ping(bytes) => {
                        peer.send(Message::Pong(bytes)).await.unwrap();
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("expected the address advertisement within its readiness deadline");
        assert_eq!(actual, expected);
        transmit(&mut peer, ManagerMessage::Revoked {}).await;
        assert_eq!(running.await.unwrap(), Err(TransportError::Revoked));
        assert!(access.borrow().is_none());
    }
    timeout(Duration::from_secs(25), async {
        tokio::join!(
            scenario(InstanceRole::Controlled, true, false),
            scenario(InstanceRole::Controlled, true, true),
            scenario(InstanceRole::Controller, true, false),
            scenario(InstanceRole::Controlled, false, false)
        );
    })
    .await
    .unwrap();
}

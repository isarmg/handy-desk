use rcgen::{CertifiedKey, generate_simple_self_signed};
use reqwest::StatusCode;
use rustls::{
    ServerConfig,
    crypto::ring,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use sunshine_host::{Admin, Error, SUNSHINE_VERSION};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;
use zeroize::Zeroizing;

const TOKEN: &str = "0123456789ABCDEFabcdef!%&()=-xyz";
const ID: Uuid = Uuid::from_u128(0xd56d60d2_450d_4b7b_a50a_f8eabdc98dbe);
const OTHER_ID: Uuid = Uuid::from_u128(0x75f5ec28_6b4d_426c_a156_ea05b15f8991);
const PAIRING_ID: &str = "4012abcdefabcdefabcdefabcdefabcd";
const OTHER_PAIRING_ID: &str = "40ababcdefabcdefabcdefabcdefabcd";
const CERTIFICATE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_CERTIFICATE: &str = "fe23456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PIN: &str = "0123";
const CLIENT_NAME: &str = "Fixture controller";

#[tokio::test]
async fn verifies_and_disables_only_the_selected_pairing() {
    let list = json!({"status": true, "named_certs": [{"name": "fixture-device", "uuid": ID, "enabled": true}]});
    let fixture = Fixture::start(vec![
        Exchange::get("/api/config", configuration()),
        Exchange::get("/api/clients/list", list),
        Exchange::get("/api/csrf-token", json!({"csrf_token": TOKEN})),
        Exchange::disable(true),
    ])
    .await;
    let mut admin = connect(fixture.address, fixture.certificate.clone())
        .await
        .unwrap();
    let clients = admin.clients().await.unwrap();
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].uuid, ID);
    assert_eq!(clients[0].name, "fixture-device");
    assert!(clients[0].enabled);
    assert_eq!(clients[0].certificate_sha256, None);
    admin.disable_client(ID).await.unwrap();
    fixture.finish().await;
}

#[tokio::test]
async fn mismatched_pin_fails_the_handshake_before_http() {
    let (listener, acceptor, _) = tls_listener().await;
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        assert!(acceptor.accept(socket).await.is_err());
    });
    let different = fixture_key().cert.der().clone();
    assert!(
        matches!(connect(address, different).await, Err(Error::Request(error)) if error.is_connect())
    );
    finish(server).await;
}

#[tokio::test]
async fn rejects_nonlocal_addresses_and_unqualified_servers() {
    let certificate = fixture_key().cert.der().clone();
    for address in ["192.0.2.1:47990", "127.0.0.1:0"] {
        assert!(matches!(
            connect(address.parse().unwrap(), certificate.clone()).await,
            Err(Error::Address)
        ));
    }
    let mut login_required = Exchange::get("/api/config", Value::Null);
    login_required.response =
        "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into();
    let fixture = Fixture::start(vec![login_required]).await;
    assert!(matches!(
        connect(fixture.address, fixture.certificate.clone()).await,
        Err(Error::AccessDenied)
    ));
    fixture.finish().await;

    for config in [
        json!({"status": true, "version": SUNSHINE_VERSION}),
        json!({"status": true, "version": SUNSHINE_VERSION, "origin_web_ui_allowed": "lan"}),
    ] {
        let fixture = Fixture::start(vec![Exchange::get("/api/config", config)]).await;
        assert!(matches!(
            connect(fixture.address, fixture.certificate.clone()).await,
            Err(Error::WebUiPolicy)
        ));
        fixture.finish().await;
    }

    let config = json!({"status": true, "version": "0.23.0", "origin_web_ui_allowed": "pc"});
    let fixture = Fixture::start(vec![Exchange::get("/api/config", config)]).await;
    assert!(matches!(
        connect(fixture.address, fixture.certificate.clone()).await,
        Err(Error::Version)
    ));
    fixture.finish().await;
}

#[tokio::test]
async fn requires_explicit_encryption_and_disabled_upnp() {
    for (key, unsafe_value, wrong_type) in [
        ("lan_encryption_mode", "0", json!(2)),
        ("wan_encryption_mode", "1", json!(2)),
        ("upnp", "enabled", json!(false)),
    ] {
        for value in [None, Some(json!(unsafe_value)), Some(wrong_type)] {
            let is_wrong_type = value.as_ref().is_some_and(|value| !value.is_string());
            let mut config = configuration();
            let fields = config.as_object_mut().unwrap();
            if let Some(value) = value {
                fields.insert(key.into(), value);
            } else {
                fields.remove(key);
            }
            let fixture = Fixture::start(vec![Exchange::get("/api/config", config)]).await;
            let result = connect(fixture.address, fixture.certificate.clone()).await;
            assert!(
                match (key, is_wrong_type) {
                    (_, true) => matches!(result, Err(Error::Json(_))),
                    ("upnp", false) => matches!(result, Err(Error::UpnpPolicy)),
                    (_, false) => matches!(result, Err(Error::EncryptionPolicy)),
                },
                "unexpected result for {key}"
            );
            fixture.finish().await;
        }
    }
}

#[tokio::test]
async fn unsuccessful_updates_are_reported_and_malformed_tokens_prevent_requests() {
    let fixture = Fixture::start(vec![
        Exchange::get("/api/config", configuration()),
        Exchange::get("/api/csrf-token", json!({"csrf_token": TOKEN})),
        Exchange::disable(false),
        Exchange::get("/api/csrf-token", json!({"csrf_token": "malformed"})),
    ])
    .await;
    let mut admin = connect(fixture.address, fixture.certificate.clone())
        .await
        .unwrap();
    assert!(matches!(
        admin.disable_client(ID).await,
        Err(Error::Rejected)
    ));
    assert!(matches!(admin.disable_client(ID).await, Err(Error::Csrf)));
    fixture.finish().await;
}

#[tokio::test]
async fn validates_sets_and_revokes_admission_leases() {
    let fixture = Fixture::start(vec![
        Exchange::get("/api/config", configuration()),
        Exchange::get("/api/csrf-token", json!({"csrf_token": TOKEN})),
        Exchange::post(
            "/api/xscc/lease",
            json!({"uuid": ID, "lease_ms": 5000}),
            true,
        ),
        Exchange::get("/api/csrf-token", json!({"csrf_token": TOKEN})),
        Exchange::post("/api/xscc/lease", json!({"uuid": ID, "lease_ms": 0}), true),
        Exchange::get("/api/csrf-token", json!({"csrf_token": TOKEN})),
        Exchange::post("/api/xscc/lease", json!({"uuid": ID, "lease_ms": 1}), false),
    ])
    .await;
    let mut admin = connect(fixture.address, fixture.certificate.clone())
        .await
        .unwrap();
    assert!(matches!(
        admin.set_lease(ID, 5001).await,
        Err(Error::LeaseDuration)
    ));
    admin.set_lease(ID, 5000).await.unwrap();
    admin.set_lease(ID, 0).await.unwrap();
    assert!(matches!(admin.set_lease(ID, 1).await, Err(Error::Rejected)));
    fixture.finish().await;
}

#[tokio::test]
async fn approves_and_returns_only_the_exact_certificate_match() {
    let fixture = Fixture::start(vec![
        Exchange::get("/api/config", configuration()),
        Exchange::pending(&[
            (OTHER_PAIRING_ID, OTHER_CERTIFICATE),
            (PAIRING_ID, CERTIFICATE),
        ]),
        Exchange::get("/api/csrf-token", json!({"csrf_token": TOKEN})),
        Exchange::approve(true),
        Exchange::clients(&[
            paired_client(OTHER_ID, OTHER_CERTIFICATE),
            paired_client(ID, CERTIFICATE),
        ]),
    ])
    .await;
    let mut admin = connect(fixture.address, fixture.certificate.clone())
        .await
        .unwrap();
    assert_eq!(
        admin
            .approve_pairing(CERTIFICATE, PIN, CLIENT_NAME)
            .await
            .unwrap(),
        ID
    );
    fixture.finish().await;
}

#[tokio::test]
async fn rejects_invalid_input_and_nonunique_pending_matches_without_approval() {
    let fixture = Fixture::start(vec![
        Exchange::get("/api/config", configuration()),
        Exchange::pending(&[(OTHER_PAIRING_ID, OTHER_CERTIFICATE)]),
        Exchange::pending(&[(PAIRING_ID, CERTIFICATE), (OTHER_PAIRING_ID, CERTIFICATE)]),
    ])
    .await;
    let mut admin = connect(fixture.address, fixture.certificate.clone())
        .await
        .unwrap();
    for (fingerprint, pin, name) in [
        (CERTIFICATE.to_uppercase().as_str(), PIN, CLIENT_NAME),
        (CERTIFICATE, "012x", CLIENT_NAME),
        (CERTIFICATE, PIN, ""),
    ] {
        assert!(matches!(
            admin.approve_pairing(fingerprint, pin, name).await,
            Err(Error::PairingInput)
        ));
    }
    for _ in 0..2 {
        assert!(matches!(
            admin.approve_pairing(CERTIFICATE, PIN, CLIENT_NAME).await,
            Err(Error::PendingPairing)
        ));
    }
    fixture.finish().await;
}

#[tokio::test]
async fn requires_successful_approval_and_a_unique_paired_certificate() {
    let fixture = Fixture::start(vec![
        Exchange::get("/api/config", configuration()),
        Exchange::pending(&[(PAIRING_ID, CERTIFICATE)]),
        Exchange::get("/api/csrf-token", json!({"csrf_token": TOKEN})),
        Exchange::approve(false),
        Exchange::pending(&[(PAIRING_ID, CERTIFICATE)]),
        Exchange::get("/api/csrf-token", json!({"csrf_token": TOKEN})),
        Exchange::approve(true),
        Exchange::clients(&[
            paired_client(ID, CERTIFICATE),
            paired_client(OTHER_ID, CERTIFICATE),
        ]),
    ])
    .await;
    let mut admin = connect(fixture.address, fixture.certificate.clone())
        .await
        .unwrap();
    assert!(matches!(
        admin.approve_pairing(CERTIFICATE, PIN, CLIENT_NAME).await,
        Err(Error::Rejected)
    ));
    assert!(matches!(
        admin.approve_pairing(CERTIFICATE, PIN, CLIENT_NAME).await,
        Err(Error::PairedCertificate)
    ));
    fixture.finish().await;
}

#[tokio::test]
async fn redirects_and_oversized_responses_are_rejected() {
    let mut redirect = Exchange::get("/api/config", Value::Null);
    redirect.response = "HTTP/1.1 302 Found\r\nLocation: /welcome\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into();
    let fixture = Fixture::start(vec![redirect]).await;
    assert!(matches!(
        connect(fixture.address, fixture.certificate.clone()).await,
        Err(Error::HttpStatus(StatusCode::FOUND))
    ));
    fixture.finish().await;

    let huge = Exchange::get("/api/config", json!("x".repeat(256 * 1024)));
    let fixture = Fixture::start(vec![huge]).await;
    assert!(matches!(
        connect(fixture.address, fixture.certificate.clone()).await,
        Err(Error::ResponseSize)
    ));
    fixture.finish().await;
}

fn configuration() -> Value {
    json!({
        "status": true,
        "version": SUNSHINE_VERSION,
        "origin_web_ui_allowed": "pc",
        "lan_encryption_mode": "2",
        "wan_encryption_mode": "2",
        "upnp": "disabled",
    })
}

fn paired_client(uuid: Uuid, certificate_sha256: &str) -> Value {
    json!({"name": CLIENT_NAME, "uuid": uuid, "enabled": true, "certificate_sha256": certificate_sha256})
}

async fn connect(
    address: SocketAddr,
    certificate: CertificateDer<'static>,
) -> Result<Admin, Error> {
    Admin::connect(
        address,
        certificate,
        "fixture-admin".into(),
        Zeroizing::new("fixture-password".into()),
    )
    .await
}

struct Exchange {
    path: &'static str,
    request: Option<Value>,
    response: String,
}

impl Exchange {
    fn get(path: &'static str, response: Value) -> Self {
        Self {
            path,
            request: None,
            response: Self::response(response),
        }
    }

    fn disable(status: bool) -> Self {
        Self::post(
            "/api/clients/update",
            json!({ "uuid": ID, "enabled": false }),
            status,
        )
    }

    fn pending(entries: &[(&str, &str)]) -> Self {
        let pairings: Vec<_> = entries.iter().map(|(id, digest)| json!({
            "id": id, "name": CLIENT_NAME, "address": "192.0.2.1", "certificate_sha256": digest,
        })).collect();
        Self::get("/api/pin", json!({"pairings": pairings}))
    }

    fn approve(status: bool) -> Self {
        Self::post(
            "/api/pin",
            json!({
                "pairing_id": PAIRING_ID, "pin": PIN, "name": CLIENT_NAME, "certificate_sha256": CERTIFICATE,
            }),
            status,
        )
    }

    fn clients(clients: &[Value]) -> Self {
        Self::get(
            "/api/clients/list",
            json!({ "named_certs": clients, "status": true }),
        )
    }

    fn post(path: &'static str, request: Value, status: bool) -> Self {
        Self {
            path,
            request: Some(request),
            response: Self::response(json!({ "status": status })),
        }
    }

    fn response(body: Value) -> String {
        let body = body.to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }
}

struct Fixture {
    address: SocketAddr,
    certificate: CertificateDer<'static>,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn start(exchanges: Vec<Exchange>) -> Self {
        let (listener, acceptor, certificate) = tls_listener().await;
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for exchange in exchanges {
                let (socket, _) = listener.accept().await.unwrap();
                let stream = acceptor.accept(socket).await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let method = if exchange.request.is_some() {
                    "POST"
                } else {
                    "GET"
                };
                assert_eq!(line, format!("{method} {} HTTP/1.1\r\n", exchange.path));
                let mut authorized = false;
                let mut has_csrf = false;
                let mut has_json_content_type = false;
                let mut content_length = 0;
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.trim_end().split_once(':').unwrap();
                    match name.to_ascii_lowercase().as_str() {
                        "authorization" => {
                            authorized =
                                value.trim() == "Basic Zml4dHVyZS1hZG1pbjpmaXh0dXJlLXBhc3N3b3Jk"
                        }
                        "x-csrf-token" => has_csrf = value.trim() == TOKEN,
                        "content-type" => {
                            has_json_content_type = value.trim() == "application/json"
                        }
                        "content-length" => content_length = value.trim().parse().unwrap(),
                        _ => {}
                    }
                }
                assert!(authorized, "fixture did not receive its Basic credentials");
                if let Some(expected) = exchange.request {
                    assert!(has_csrf, "mutation did not receive a Sunshine CSRF token");
                    assert!(has_json_content_type, "mutation did not declare JSON");
                    let mut body = vec![0; content_length];
                    stream.read_exact(&mut body).await.unwrap();
                    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);
                }
                // The bounded-response test can close before receiving the body.
                let mut stream = stream.into_inner();
                let _ = stream.write_all(exchange.response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        Self {
            address,
            certificate,
            server,
        }
    }

    async fn finish(self) {
        finish(self.server).await;
    }
}

async fn finish(server: JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("fixture did not receive its expected request")
        .unwrap();
}

fn fixture_key() -> CertifiedKey {
    generate_simple_self_signed(vec!["sunshine.fixture.invalid".into()]).unwrap()
}

async fn tls_listener() -> (TcpListener, TlsAcceptor, CertificateDer<'static>) {
    let CertifiedKey { cert, key_pair } = fixture_key();
    let certificate = cert.der().clone();
    let key = PrivatePkcs8KeyDer::from(key_pair.serialize_der()).into();
    let configuration = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key)
        .unwrap();
    (
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TlsAcceptor::from(Arc::new(configuration)),
        certificate,
    )
}

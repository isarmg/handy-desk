mod admission;

use super::{
    permits_host,
    sunshine_host::{self, Host},
    transport, SessionPermit,
};
use admission::Admission;
use hbb_common::{
    anyhow::Context,
    bail,
    config::{Config, CONNECT_TIMEOUT},
    tokio, ResultType, Stream,
};
use native_management::session::{is_valid_sunshine_output, WireMessage};
use rustls_pki_types::{pem::PemObject, CertificateDer};
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, time::Duration};

const MAX_HANDSHAKE_PACKET: usize = 4096;
const MAX_CONTROL_PACKET: usize = 32 * 1024;
const MAX_CERTIFICATE_PEM: usize = 16 * 1024;
const HEARTBEAT_TIMEOUT: Duration = Duration::from_millis(2500);
const LEASE_REQUEST_TIMEOUT: Duration = Duration::from_millis(1800);
static ADMISSION: Admission = Admission::new();

pub(crate) fn active_session_count() -> usize {
    sunshine_host::active_session_count()
}

pub(crate) async fn serve(mut stream: Stream, peer: SocketAddr) -> ResultType<()> {
    let address = hbb_common::try_into_v4(peer);
    let pending = ADMISSION
        .admit(address.ip())
        .context("Too many unauthenticated connections")?;
    stream.set_max_packet_length(MAX_HANDSHAKE_PACKET);
    stream.set_send_timeout(CONNECT_TIMEOUT);
    let (secret, public) = Config::get_key_pair();
    let device_id = Config::get_id();
    tokio::select! {
        result = base::direct_transport::host::accept_handshake(&mut stream, &secret, &public, &device_id) => result?,
        _ = pending.evicted() => bail!("Unauthenticated connection evicted"),
    }
    if !stream.is_secured() {
        bail!("Encrypted direct handshake is required");
    }
    let permit = tokio::select! {
        result = transport::accept(&mut stream, &public) => result?,
        _ = pending.evicted() => bail!("Unauthenticated connection evicted"),
    };
    stream.set_max_packet_length(MAX_CONTROL_PACKET);
    let request = tokio::select! {
        result = transport::receive(&mut stream) => result?,
        _ = pending.evicted() => bail!("Unauthenticated connection evicted"),
    };
    drop(pending);
    let (certificate_pem, output) = match request {
        WireMessage::SunshineOutputsRequest {} => {
            require_permission(&permit)?;
            let host = sunshine_host::ready().await?;
            require_permission(&permit)?;
            return transport::send(
                &mut stream,
                &WireMessage::SunshineOutputs {
                    names: host.outputs.clone(),
                },
            )
            .await;
        }
        WireMessage::SunshineClient {
            certificate_pem,
            output,
        } => (certificate_pem, output),
        _ => bail!("Expected the controller's Sunshine request"),
    };
    if output
        .as_deref()
        .is_some_and(|name| !is_valid_sunshine_output(name))
    {
        bail!("Invalid remote display name");
    }
    if certificate_pem.len() > MAX_CERTIFICATE_PEM {
        bail!("Controller certificate is too large");
    }
    let certificate = CertificateDer::from_pem_slice(certificate_pem.as_bytes())
        .context("Invalid controller certificate")?;
    let fingerprint = hex::encode(Sha256::digest(certificate.as_ref()));
    require_permission(&permit)?;
    let (host, _session) = sunshine_host::reserve_output(output.clone()).await?;
    require_permission(&permit)?;
    let device = host
        .admin
        .lock()
        .await
        .register_client(
            &fingerprint,
            &certificate_pem,
            &permit.controller.device_id.to_string(),
        )
        .await?;

    // Keep the slot through revocation so a delayed cleanup cannot stop a replacement session.
    let result = run_session(&mut stream, &host, &permit, device, output).await;
    let revoked = update_lease(&host, device, 0).await;
    if let Err(error) = &revoked {
        hbb_common::throttled_log!(
            Duration::from_secs(60),
            warn,
            "Sunshine lease revocation failed; the short lease will expire: {error}"
        );
    }
    result.and(revoked)
}

async fn run_session(
    stream: &mut Stream,
    host: &Host,
    permit: &SessionPermit,
    device: uuid::Uuid,
    output: Option<String>,
) -> ResultType<()> {
    require_permission(permit)?;
    update_lease(host, device, ::sunshine_host::MAX_LEASE_MS).await?;
    stream
        .send_raw(serde_json::to_vec(&WireMessage::SunshineReady {
            certificate_pem: host.certificate_pem.clone(),
            https_port: host.https_port,
            rtsp_port: host.rtsp_port,
            output,
        })?)
        .await?;

    while let Some(packet) = tokio::time::timeout(HEARTBEAT_TIMEOUT, stream.next())
        .await
        .context("Sunshine controller heartbeat timed out")?
    {
        let WireMessage::SunshineHeartbeat {} = serde_json::from_slice(&packet?)? else {
            bail!("Expected a Sunshine heartbeat");
        };
        require_permission(permit)?;
        update_lease(host, device, ::sunshine_host::MAX_LEASE_MS).await?;
    }
    Ok(())
}

fn require_permission(permit: &SessionPermit) -> ResultType<()> {
    if crate::direct_server::host_listening_disabled() || !permits_host(Some(permit)) {
        bail!("Management authorization expired");
    }
    Ok(())
}

async fn update_lease(host: &Host, device: uuid::Uuid, lease_ms: u32) -> ResultType<()> {
    tokio::time::timeout(LEASE_REQUEST_TIMEOUT, async {
        host.admin.lock().await.set_lease(device, lease_ms).await
    })
    .await
    .context("Sunshine lease request timed out")??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        admission::{ADDRESS_LIMIT, TOTAL_LIMIT},
        serve, ADMISSION, MAX_HANDSHAKE_PACKET,
    };
    use hbb_common::{
        tokio::{
            self,
            io::AsyncWriteExt,
            net::{TcpListener, TcpStream},
            sync::Mutex,
            time::timeout,
        },
        Stream,
    };
    use std::{net::SocketAddr, time::Duration};

    static TESTS: Mutex<()> = Mutex::const_new(());
    const DEADLINE: Duration = Duration::from_secs(4);

    async fn incoming(listener: &TcpListener) -> (Stream, TcpStream, SocketAddr) {
        let controller = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (accepted, address) = listener.accept().await.unwrap();
        let local = accepted.local_addr().unwrap();
        (Stream::from(accepted, local), controller, address)
    }

    async fn wait_for_pending(count: usize) {
        timeout(DEADLINE, async {
            while ADMISSION.count() != count {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("expected number of pending Sunshine handshakes");
    }

    #[tokio::test]
    async fn admission_caps_pending_connections_and_evicts_only_the_oldest() {
        let _serial = TESTS.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut controllers = Vec::new();
        let mut handshakes = Vec::new();
        for index in 0..TOTAL_LIMIT {
            let (stream, controller, observed) = incoming(&listener).await;
            let address = if index < ADDRESS_LIMIT {
                observed
            } else {
                // Exercise the global budget over loopback using distinct observed peer labels.
                SocketAddr::from(([192, 0, 2, index as u8], observed.port()))
            };
            controllers.push(controller);
            handshakes.push(tokio::spawn(serve(stream, address)));
            wait_for_pending(index + 1).await;

            if index + 1 == ADDRESS_LIMIT {
                let (stream, _controller, address) = incoming(&listener).await;
                let error = timeout(DEADLINE, serve(stream, address))
                    .await
                    .unwrap()
                    .unwrap_err();
                assert_eq!(error.to_string(), "Too many unauthenticated connections");
                assert_eq!(ADMISSION.count(), ADDRESS_LIMIT);
                assert!(handshakes.iter().all(|task| !task.is_finished()));
            }
        }
        let (stream, _controller, observed) = incoming(&listener).await;
        let address = SocketAddr::from(([192, 0, 2, 200], observed.port()));
        let error = timeout(DEADLINE, serve(stream, address))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.to_string(), "Too many unauthenticated connections");
        let error = timeout(DEADLINE, handshakes.remove(0))
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.to_string(), "Unauthenticated connection evicted");
        assert_eq!(ADMISSION.count(), TOTAL_LIMIT - 1);
        assert!(handshakes.iter().all(|task| !task.is_finished()));

        drop(controllers);
        for task in handshakes {
            assert!(timeout(DEADLINE, task).await.unwrap().unwrap().is_err());
        }
        assert_eq!(ADMISSION.count(), 0);
    }

    #[tokio::test]
    async fn oversized_handshake_is_refused_from_its_header() {
        let _serial = TESTS.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (stream, mut controller, address) = incoming(&listener).await;
        let handshake = tokio::spawn(serve(stream, address));
        let oversized = MAX_HANDSHAKE_PACKET as u16 + 1;
        controller
            .write_all(&((oversized << 2) | 1).to_le_bytes())
            .await
            .unwrap();
        let error = timeout(DEADLINE, handshake)
            .await
            .expect("handshake should refuse the packet before reading its payload")
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("Too big packet"), "{error}");
        assert_eq!(ADMISSION.count(), 0);
    }
}

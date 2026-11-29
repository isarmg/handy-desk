use super::{
    permits_host,
    sunshine_host::{self, Host},
    SessionPermit,
};
use hbb_common::{
    anyhow::Context,
    bail,
    config::{Config, CONNECT_TIMEOUT},
    tokio, ResultType, Stream,
};
use rustls_pki_types::{pem::PemObject, CertificateDer};
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicI32, Ordering},
    time::Duration,
};
use xscc_native_management::session::WireMessage;

const MAX_HANDSHAKE_PACKET: usize = 4096;
const MAX_CONTROL_PACKET: usize = 32 * 1024;
const MAX_CERTIFICATE_PEM: usize = 16 * 1024;
const HEARTBEAT_TIMEOUT: Duration = Duration::from_millis(2500);
const LEASE_REQUEST_TIMEOUT: Duration = Duration::from_millis(1800);
static SESSION: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
static ADMISSION_ID: AtomicI32 = AtomicI32::new(i32::MIN);

pub(crate) async fn serve(mut stream: Stream, peer: SocketAddr) -> ResultType<()> {
    let address = hbb_common::try_into_v4(peer);
    let id = ADMISSION_ID.fetch_add(1, Ordering::Relaxed);
    let pending = crate::server::admit_unauthorized(id, address.ip())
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
        result = super::accept(&mut stream, &public) => result?.context("Managed controller identity required")?,
        _ = pending.evicted() => bail!("Unauthenticated connection evicted"),
    };
    drop(pending);

    let _active = SESSION
        .try_acquire()
        .context("A desktop stream is already active")?;
    stream.set_max_packet_length(MAX_CONTROL_PACKET);
    let packet = tokio::time::timeout(Duration::from_millis(CONNECT_TIMEOUT), stream.next())
        .await
        .context("Controller certificate timed out")?
        .context("Controller closed before submitting its certificate")??;
    let WireMessage::SunshineClient { certificate_pem } = serde_json::from_slice(&packet)? else {
        bail!("Expected the controller's Sunshine certificate");
    };
    if certificate_pem.len() > MAX_CERTIFICATE_PEM {
        bail!("Controller certificate is too large");
    }
    let certificate = CertificateDer::from_pem_slice(certificate_pem.as_bytes())
        .context("Invalid controller certificate")?;
    let fingerprint = hex::encode(Sha256::digest(certificate.as_ref()));
    require_permission(&permit)?;
    let host = sunshine_host::ready().await?;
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
    let result = run_session(&mut stream, &host, &permit, device).await;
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
) -> ResultType<()> {
    require_permission(permit)?;
    update_lease(host, device, ::sunshine_host::MAX_LEASE_MS).await?;
    stream
        .send_raw(serde_json::to_vec(&WireMessage::SunshineReady {
            certificate_pem: host.certificate_pem.clone(),
            https_port: host.https_port,
            rtsp_port: host.rtsp_port,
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

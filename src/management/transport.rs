#[cfg(not(any(target_os = "android", target_os = "ios")))]
use super::{MANAGER, owner};
use super::{Request, SessionPermit, rpc};
use crate::client::Interface;
use device_management::protocol::HostAddress;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use device_management::protocol::InstanceRole;
use hbb_common::{
    ResultType,
    anyhow::{Context, Error},
    bail,
    config::{self, CONNECT_TIMEOUT},
    rendezvous_proto::ConnType,
    stream::Stream,
    tcp::FramedStream,
    tokio,
};
use std::{future::Future, time::Duration};
use xscc_native_management::{
    manager::Target,
    session::{Transcript, WireMessage, nonce},
};

async fn send(stream: &mut Stream, message: &WireMessage) -> ResultType<()> {
    stream.send_raw(serde_json::to_vec(message)?).await
}
async fn receive(stream: &mut Stream) -> ResultType<WireMessage> {
    let packet = hbb_common::timeout(CONNECT_TIMEOUT, stream.next())
        .await
        .context("Management handshake timed out")?
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "Management peer closed during handshake",
            )
        })??;
    if packet.len() > 4096 {
        bail!("Management handshake is too large");
    }
    Ok(serde_json::from_slice(&packet)?)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) async fn accept(
    stream: &mut Stream,
    host_key: &[u8],
) -> ResultType<Option<SessionPermit>> {
    // Startup initializes the owner before opening the native listener. Unit tests and an
    // application built without a configured binding retain the direct transport path.
    if MANAGER.get().is_none() {
        #[cfg(feature = "gpui-host")]
        bail!("Host management owner is unavailable");
        #[cfg(not(feature = "gpui-host"))]
        return Ok(None);
    }
    let manager = owner()?;
    if !manager.configured() {
        #[cfg(feature = "gpui-host")]
        bail!("Bind XSCC Host before accepting connections");
        #[cfg(not(feature = "gpui-host"))]
        return Ok(None);
    }
    stream.set_max_packet_length(4096);
    let WireMessage::Hello {
        permit,
        client_nonce,
    } = receive(stream).await?
    else {
        bail!("Managed controller identity required");
    };
    let key = manager.grant(&permit, InstanceRole::Controlled)?;
    let transcript = Transcript {
        permit,
        client_nonce,
        host_nonce: nonce()?,
        transport_host_key: hex::encode(host_key),
    };
    send(
        stream,
        &WireMessage::Challenge {
            host_nonce: transcript.host_nonce.clone(),
            proof: transcript.proof(&key, true)?,
        },
    )
    .await?;
    let WireMessage::Proof { proof } = receive(stream).await? else {
        bail!("Managed controller proof required");
    };
    transcript.verify(&key, false, &proof)?;
    if !manager.permits(&transcript.permit, InstanceRole::Controlled) {
        bail!("Management authorization expired");
    }
    send(stream, &WireMessage::Accepted {}).await?;
    Ok(Some(transcript.permit))
}

pub(crate) async fn connect(
    peer: &str,
    direct_address: Option<HostAddress>,
    conn_type: ConnType,
    interface: impl Interface,
) -> ResultType<(Stream, Vec<u8>, &'static str, Option<SessionPermit>)> {
    #[cfg(all(
        feature = "test-lan-direct",
        any(
            feature = "gpui-mobile-session",
            not(any(target_os = "android", target_os = "ios"))
        )
    ))]
    if peer.starts_with(crate::test_lan::PREFIX) {
        if conn_type != ConnType::DEFAULT_CONN {
            bail!("Only desktop sessions are available in LAN test mode");
        }
        let (stream, key, kind) = crate::test_lan::connect(peer).await?;
        return Ok((stream, key, kind, None));
    }
    if conn_type != ConnType::DEFAULT_CONN || config::is_incoming_only() {
        bail!("Unsupported managed session type");
    }
    let id = peer
        .strip_prefix("managed:")
        .context("Select a host from the managed host list")?
        .parse()?;
    interface.update_direct(None);
    interface.update_received(false);
    let (stream, key, permit, _) = connect_authenticated_target(id, direct_address).await?;
    interface.update_direct(Some(true));
    Ok((stream, key, "TCP", Some(permit)))
}

/// Keep the proven address candidate with the connection. A separate connection
/// to a service at that address still needs to authenticate its peer.
pub(crate) async fn connect_authenticated_target(
    id: uuid::Uuid,
    direct_address: Option<HostAddress>,
) -> ResultType<(Stream, Vec<u8>, SessionPermit, HostAddress)> {
    retry_closed_handshake(|| {
        let direct_address = direct_address.clone();
        async move {
            let Target { permit, addresses } = serde_json::from_value(
                rpc(Request::Target {
                    device_id: id,
                    direct: direct_address.is_some(),
                })
                .await?,
            )?;
            // A manual address changes the destination while keeping the authorized peer identity.
            let addresses = direct_address.map_or(addresses, |address| vec![address]);
            let attempt_timeout = CONNECT_TIMEOUT / addresses.len().max(1) as u64;
            let (address, (stream, key)) =
                first_authorized_candidate(attempt_timeout, addresses, |address| {
                    connect_target(address.to_string(), permit.clone())
                })
                .await?;
            Ok((stream, key, permit, address))
        }
    })
    .await
}

async fn retry_closed_handshake<T, F, A>(mut connect: F) -> ResultType<T>
where
    F: FnMut() -> A,
    A: Future<Output = ResultType<T>>,
{
    let mut retries = 0;
    loop {
        match connect().await {
            Err(error) if retries < 3 && handshake_closed(&error) => {
                retries += 1;
                tokio::time::sleep(Duration::from_secs(retries)).await;
            }
            result => return result,
        }
    }
}

fn handshake_closed(error: &Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::UnexpectedEof)
}

async fn first_authorized_candidate<T, A, F>(
    attempt_timeout: u64,
    addresses: impl IntoIterator<Item = A>,
    mut connect: impl FnMut(&A) -> F,
) -> ResultType<(A, T)>
where
    F: Future<Output = ResultType<T>>,
{
    let mut last_error = None;
    for address in addresses {
        let result = hbb_common::timeout(attempt_timeout, connect(&address))
            .await
            .context("Managed host address timed out")
            .and_then(|result| result);
        match result {
            Ok(authorized) => return Ok((address, authorized)),
            Err(error) => {
                // A failed fallback must not hide an address awaiting the next policy refresh.
                if handshake_closed(&error) || !last_error.as_ref().is_some_and(handshake_closed) {
                    last_error = Some(error);
                }
            }
        }
    }
    Err(last_error
        .unwrap_or_else(|| hbb_common::anyhow::anyhow!("No authorized host address is available")))
}

async fn connect_target(endpoint: String, permit: SessionPermit) -> ResultType<(Stream, Vec<u8>)> {
    let mut stream = Stream::Tcp(FramedStream::new(endpoint, None, CONNECT_TIMEOUT).await?);
    stream.set_send_timeout(CONNECT_TIMEOUT);
    stream.set_max_packet_length(4096);
    let key = base::direct_transport::client::connect_handshake(&mut stream, &[]).await?;
    if !stream.is_secured() {
        bail!("Encrypted direct transport required");
    }
    let client_nonce = nonce()?;
    send(
        &mut stream,
        &WireMessage::Hello {
            permit: permit.clone(),
            client_nonce: client_nonce.clone(),
        },
    )
    .await?;
    let WireMessage::Challenge { host_nonce, proof } = receive(&mut stream).await? else {
        bail!("Managed host proof required");
    };
    let transcript = Transcript {
        permit: permit.clone(),
        client_nonce,
        host_nonce,
        transport_host_key: hex::encode(&key),
    };
    let value = rpc(Request::Prove {
        transcript,
        host_proof: proof,
    })
    .await?;
    let proof = value
        .as_str()
        .context("Invalid managed proof response")?
        .to_owned();
    send(&mut stream, &WireMessage::Proof { proof }).await?;
    if !matches!(receive(&mut stream).await?, WireMessage::Accepted {})
        || !check_controller(Some(&permit)).await
    {
        bail!("Management authorization expired");
    }
    Ok((stream, key))
}

pub(crate) async fn check_controller(permit: Option<&SessionPermit>) -> bool {
    let Some(permit) = permit.cloned() else {
        return false;
    };
    rpc(Request::Check { permit })
        .await
        .is_ok_and(|v| v == serde_json::Value::Bool(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use device_management::protocol::{Binding, SessionKey};
    use hbb_common::{sodiumoxide::crypto::sign, tcp, uuid};

    #[tokio::test]
    async fn candidates_are_tried_in_order_after_timeout_and_rejection() {
        use std::cell::Cell;

        struct Attempt<'a>(&'a Cell<bool>);
        impl Drop for Attempt<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }

        let addresses = [
            "[2001:db8::1]:21118",
            "192.0.2.1:21118",
            "host.example.test:21119",
        ]
        .map(|endpoint| HostAddress::parse(endpoint, 21118).unwrap());
        let connecting = Cell::new(false);
        let attempts = Cell::new(0);
        let connect = |address: &HostAddress| {
            let connecting = &connecting;
            let attempts = &attempts;
            let index = addresses.iter().position(|item| item == address).unwrap();
            async move {
                assert_eq!(attempts.replace(index + 1), index);
                assert!(
                    !connecting.replace(true),
                    "previous address is still in progress"
                );
                let _attempt = Attempt(connecting);
                match index {
                    0 => std::future::pending().await,
                    1 => bail!("Managed host proof required"),
                    _ => Ok("authorized host"),
                }
            }
        };
        let (address, authorized) = tokio::time::timeout(
            Duration::from_secs(2),
            first_authorized_candidate(30, addresses.iter().cloned(), connect),
        )
        .await
        .expect("an unreachable first address must not delay a valid later host")
        .unwrap();
        assert_eq!(address, addresses[2]);
        assert_eq!(authorized, "authorized host");
    }

    #[tokio::test]
    async fn immediately_rejected_address_does_not_delay_the_next_authorized_host() {
        let connect = |&index: &i32| async move {
            if index == 0 {
                bail!("Managed host proof required");
            }
            Ok("authorized host")
        };
        let authorized = tokio::time::timeout(
            Duration::from_millis(100),
            first_authorized_candidate(500, 0..2, connect),
        )
        .await
        .expect("an immediate refusal must advance without waiting for the timeout")
        .unwrap();
        assert_eq!(authorized, (1, "authorized host"));
    }

    #[tokio::test]
    async fn rejected_candidates_cannot_become_a_managed_connection() {
        let connect = |_: &i32| async {
            ResultType::<()>::Err(hbb_common::anyhow::anyhow!("Managed host proof required"))
        };
        assert_eq!(
            first_authorized_candidate(500, 0..2, connect)
                .await
                .unwrap_err()
                .to_string(),
            "Managed host proof required"
        );
    }

    #[tokio::test]
    async fn rejected_backup_does_not_mask_primary_handshake_retry() {
        let mut rounds = 0;
        let connected = retry_closed_handshake(|| {
            rounds += 1;
            let round = rounds;
            first_authorized_candidate(500, [0, 1], move |&index| async move {
                match (index, round) {
                    (0, 1) => Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "Primary address closed before its policy refresh",
                    )
                    .into()),
                    (0, _) => Ok("primary address"),
                    _ => bail!("Backup address refused the connection"),
                }
            })
        })
        .await
        .unwrap();
        assert_eq!(connected, (0, "primary address"));
        assert_eq!(rounds, 2);
    }

    async fn encrypted_pair() -> (Stream, Stream, Vec<u8>) {
        let listener = tcp::new_listener("127.0.0.1:0", false).await.unwrap();
        let address = listener.local_addr().unwrap();
        let (controller, accepted) = tokio::join!(
            FramedStream::new(address, None, CONNECT_TIMEOUT),
            listener.accept()
        );
        let (socket, _) = accepted.unwrap();
        let mut controller = Stream::Tcp(controller.unwrap());
        let mut host = Stream::from(socket, address);
        let (public, secret) = sign::gen_keypair();
        let (accepted, connected) = tokio::join!(
            base::direct_transport::host::accept_handshake(
                &mut host,
                &secret.0,
                &public.0,
                "managed-test-host"
            ),
            base::direct_transport::client::connect_handshake(&mut controller, &public.0)
        );
        accepted.unwrap();
        let identity = connected.unwrap();
        assert_eq!(identity, public.0);
        assert!(controller.is_secured() && host.is_secured());
        controller.set_max_packet_length(4096);
        host.set_max_packet_length(4096);
        (controller, host, identity)
    }

    #[tokio::test]
    async fn encrypted_management_handshake_completes_both_direction_proofs() {
        let (mut controller, mut host, identity) = encrypted_pair().await;
        let manager_id = uuid::Uuid::new_v4();
        let binding = || Binding {
            manager_id,
            device_id: uuid::Uuid::new_v4(),
            installation_id: uuid::Uuid::new_v4(),
        };
        let key = SessionKey::from_bytes([7; 32]);
        let permit = SessionPermit {
            controller: binding(),
            controlled: binding(),
            epoch: xscc_native_management::session::epoch(&key),
        };
        let client_nonce = nonce().unwrap();
        send(
            &mut controller,
            &WireMessage::Hello {
                permit: permit.clone(),
                client_nonce: client_nonce.clone(),
            },
        )
        .await
        .unwrap();
        let WireMessage::Hello {
            permit: received_permit,
            client_nonce: received_nonce,
        } = receive(&mut host).await.unwrap()
        else {
            panic!("host did not receive the encrypted management Hello");
        };
        assert_eq!(received_permit, permit);
        let host_transcript = Transcript {
            permit: received_permit,
            client_nonce: received_nonce,
            host_nonce: nonce().unwrap(),
            transport_host_key: hex::encode(&identity),
        };
        send(
            &mut host,
            &WireMessage::Challenge {
                host_nonce: host_transcript.host_nonce.clone(),
                proof: host_transcript.proof(&key, true).unwrap(),
            },
        )
        .await
        .unwrap();
        let WireMessage::Challenge { host_nonce, proof } = receive(&mut controller).await.unwrap()
        else {
            panic!("controller did not receive the encrypted host proof");
        };
        let controller_transcript = Transcript {
            permit,
            client_nonce,
            host_nonce,
            transport_host_key: hex::encode(identity),
        };
        controller_transcript.verify(&key, true, &proof).unwrap();
        send(
            &mut controller,
            &WireMessage::Proof {
                proof: controller_transcript.proof(&key, false).unwrap(),
            },
        )
        .await
        .unwrap();
        let WireMessage::Proof { proof } = receive(&mut host).await.unwrap() else {
            panic!("host did not receive the encrypted controller proof");
        };
        host_transcript.verify(&key, false, &proof).unwrap();
        send(&mut host, &WireMessage::Accepted {}).await.unwrap();
        assert!(matches!(
            receive(&mut controller).await.unwrap(),
            WireMessage::Accepted {}
        ));
    }

    #[tokio::test]
    async fn plaintext_management_frames_are_rejected_after_key_exchange() {
        let (mut controller, mut host, _) = encrypted_pair().await;
        // send_bytes is intentionally unsealed; this was the broken management
        // send path. Application JSON must instead pass through send_raw.
        controller
            .send_bytes(
                serde_json::to_vec(&WireMessage::Accepted {})
                    .unwrap()
                    .into(),
            )
            .await
            .unwrap();
        assert!(receive(&mut host).await.is_err());
    }

    #[tokio::test]
    async fn encrypted_management_peer_close_can_reconnect_without_leaving_the_session() {
        let mut attempts = 0;
        let reply = retry_closed_handshake(|| {
            attempts += 1;
            let attempt = attempts;
            async move {
                let (mut controller, mut host, _) = encrypted_pair().await;
                if attempt == 1 {
                    drop(host);
                } else {
                    send(&mut host, &WireMessage::Accepted {}).await?;
                }
                receive(&mut controller).await
            }
        })
        .await
        .unwrap();
        assert!(matches!(reply, WireMessage::Accepted {}));
    }

    #[tokio::test]
    async fn managed_first_connection_waits_for_the_peer_policy_refresh_window() {
        let mut attempts = 0;
        let connected = retry_closed_handshake(|| {
            attempts += 1;
            let attempt = attempts;
            async move {
                if attempt < 4 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "Management peer closed during handshake",
                    )
                    .into());
                }
                Ok("authorized session")
            }
        })
        .await
        .unwrap();
        assert_eq!(connected, "authorized session");
    }

    #[tokio::test]
    async fn management_authorization_failure_is_not_retried() {
        let mut attempts = 0;
        let error = retry_closed_handshake(|| {
            attempts += 1;
            async {
                ResultType::<()>::Err(hbb_common::anyhow::anyhow!(
                    "Management authorization expired"
                ))
            }
        })
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "Management authorization expired");
        assert_eq!(attempts, 1);
    }

    #[tokio::test]
    async fn management_peer_close_and_handshake_timeout_are_distinct() {
        let (controller, mut host, _) = encrypted_pair().await;
        drop(controller);
        assert_eq!(
            receive(&mut host).await.unwrap_err().to_string(),
            "Management peer closed during handshake"
        );
        let (_controller, mut waiting_host, _) = encrypted_pair().await;
        assert_eq!(
            receive(&mut waiting_host).await.unwrap_err().to_string(),
            "Management handshake timed out"
        );
    }
}

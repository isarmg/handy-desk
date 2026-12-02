use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

use base::{config::keys, direct_transport::client::DIRECT_PORT};

#[cfg(feature = "gpui-host")]
use hbb_common::{allow_err, config, sleep, tokio};
use hbb_common::{config::Config, log};

static RESTART_REQUESTED: AtomicBool = AtomicBool::new(false);
static LISTENING_PORT: AtomicU16 = AtomicU16::new(0);

pub struct DirectServer;

impl DirectServer {
    pub fn restart() {
        RESTART_REQUESTED.store(true, Ordering::SeqCst);
        log::info!("Direct server restart requested");
    }

    #[cfg(feature = "gpui-host")]
    pub async fn start_all() {
        if config::is_outgoing_only() {
            std::future::pending::<()>().await;
            return;
        }
        direct_server().await;
    }
}

pub(crate) fn get_direct_port() -> u16 {
    Config::get_option(keys::OPTION_DIRECT_ACCESS_PORT)
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .unwrap_or(DIRECT_PORT)
}

pub fn direct_server_running() -> bool {
    listening_port().is_some()
}

pub(crate) fn listening_port() -> Option<u16> {
    let port = LISTENING_PORT.load(Ordering::Acquire);
    (port != 0).then_some(port)
}

#[cfg(feature = "gpui-host")]
pub(crate) async fn set_listen_port(port: u16) -> hbb_common::ResultType<u16> {
    if port == 0 {
        hbb_common::bail!("监听端口须为 1–65535");
    }
    if get_direct_port() != port {
        // An occupied port must not replace the current working configuration.
        let probe = hbb_common::tcp::listen_any_exclusive(port)
            .await
            .map_err(|error| hbb_common::anyhow::anyhow!("无法监听 TCP {port}：{error}"))?;
        Config::set_option(keys::OPTION_DIRECT_ACCESS_PORT.into(), port.to_string());
        if get_direct_port() != port {
            hbb_common::bail!("系统配置限制了监听端口");
        }
        drop(probe);
    }
    Ok(port)
}

#[cfg(all(test, feature = "gpui-host"))]
mod listen_port_tests {
    use super::*;

    #[tokio::test]
    async fn an_invalid_or_occupied_port_keeps_the_current_setting() {
        let saved = get_direct_port();
        let occupied = hbb_common::tcp::listen_any(0).await.unwrap();
        assert!(set_listen_port(0).await.is_err());
        assert!(set_listen_port(occupied.local_addr().unwrap().port())
            .await
            .is_err());
        assert_eq!(get_direct_port(), saved);
    }
}

#[cfg(feature = "gpui-host")]
pub(crate) fn host_listening_disabled() -> bool {
    config::is_outgoing_only()
        || config::is_disable_tcp_listen()
        || Config::get_bool_option("stop-service")
        || crate::platform::installing_service()
}

#[cfg(feature = "gpui-host")]
async fn direct_server() {
    let mut listener = None;
    let mut port = 0;
    loop {
        let disabled = host_listening_disabled();
        let requested_port = get_direct_port();
        let restarted = RESTART_REQUESTED.swap(false, Ordering::SeqCst);
        if disabled || port != requested_port || restarted {
            listener = None;
            LISTENING_PORT.store(0, Ordering::Release);
        }
        if disabled {
            crate::management::sunshine_host::stop().await;
            sleep(1.).await;
            continue;
        }
        if listener.is_none() {
            port = requested_port;
            match hbb_common::tcp::listen_any_exclusive(port).await {
                Ok(bound) => {
                    if let Err(error) = crate::management::sunshine_host::ready().await {
                        hbb_common::throttled_log!(
                            std::time::Duration::from_secs(60),
                            error,
                            "Unable to start Sunshine media host: {error:#}"
                        );
                        drop(bound);
                        sleep(1.).await;
                        continue;
                    }
                    log::info!("Direct server listening on port {}", port);
                    listener = Some(bound);
                    LISTENING_PORT.store(port, Ordering::Release);
                }
                Err(err) => {
                    hbb_common::throttled_log!(
                        std::time::Duration::from_secs(60),
                        error,
                        "Failed to start direct server on port {}: {}",
                        port,
                        err
                    );
                    sleep(1.).await;
                    continue;
                }
            }
        }
        let Some(bound) = listener.as_mut() else {
            continue;
        };
        match hbb_common::timeout(1000, bound.accept()).await {
            Ok(Ok((stream, addr))) => {
                allow_err!(stream.set_nodelay(true));
                let local_addr = match stream.local_addr() {
                    Ok(addr) => addr,
                    Err(err) => {
                        log::trace!("Failed to get direct connection's local address: {}", err);
                        continue;
                    }
                };
                tokio::spawn(async move {
                    let stream = hbb_common::Stream::from(stream, local_addr);
                    if let Err(err) = crate::management::sunshine_session::serve(stream, addr).await
                    {
                        hbb_common::throttled_log!(
                            std::time::Duration::from_secs(60),
                            warn,
                            "Direct connection from {} failed: {}",
                            addr,
                            err
                        );
                    }
                });
            }
            Ok(Err(err)) => {
                hbb_common::throttled_log!(
                    std::time::Duration::from_secs(60),
                    warn,
                    "Direct server accept failed: {}",
                    err
                );
                sleep(0.1).await;
            }
            Err(_) => {}
        }
    }
}

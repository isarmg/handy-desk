use std::sync::atomic::{AtomicBool, Ordering};

use base::config::keys;

#[cfg(feature = "gpui-host")]
use hbb_common::{allow_err, config, sleep, tokio};
use hbb_common::{config::Config, log};

static RESTART_REQUESTED: AtomicBool = AtomicBool::new(false);
static DIRECT_SERVER_RUNNING: AtomicBool = AtomicBool::new(false);
const DEFAULT_DIRECT_PORT: u16 = 21118;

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
        .unwrap_or(DEFAULT_DIRECT_PORT)
}

pub fn direct_server_running() -> bool {
    DIRECT_SERVER_RUNNING.load(Ordering::Acquire)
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
            DIRECT_SERVER_RUNNING.store(false, Ordering::Release);
        }
        if disabled {
            crate::management::sunshine_host::stop().await;
            sleep(1.).await;
            continue;
        }
        if listener.is_none() {
            port = requested_port;
            match hbb_common::tcp::listen_any(port).await {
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
                    DIRECT_SERVER_RUNNING.store(true, Ordering::Release);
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
                    if let Err(err) = crate::management::sunshine_session::serve(stream, addr).await {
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

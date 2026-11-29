use std::sync::atomic::{AtomicBool, Ordering};

use base::config::keys;

use hbb_common::{
    allow_err,
    config::{self, Config},
    log, sleep, tokio,
};

#[cfg(not(feature = "gpui-host"))]
use crate::server::{check_zombie, new as new_server, ConnectionMeta, ServerPtr};

static RESTART_REQUESTED: AtomicBool = AtomicBool::new(false);
static DIRECT_SERVER_RUNNING: AtomicBool = AtomicBool::new(false);
const DEFAULT_DIRECT_PORT: u16 = 21118;

pub struct DirectServer;

impl DirectServer {
    pub fn restart() {
        RESTART_REQUESTED.store(true, Ordering::SeqCst);
        log::info!("Direct server restart requested");
    }

    pub async fn start_all() {
        if config::is_outgoing_only() {
            std::future::pending::<()>().await;
            return;
        }
        #[cfg(all(target_os = "windows", not(feature = "gpui-host")))]
        if crate::platform::is_installed() && crate::is_server() {
            crate::updater::start_auto_update();
        }
        #[cfg(feature = "gpui-host")]
        direct_server().await;
        #[cfg(not(feature = "gpui-host"))]
        {
            check_zombie();
            let server = new_server();
            std::thread::spawn(move || {
                allow_err!(super::lan::start_listening());
            });
            scrap::codec::test_av1();
            direct_server(server).await;
        }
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

pub(crate) fn host_listening_disabled() -> bool {
    config::is_outgoing_only()
        || config::is_disable_tcp_listen()
        || Config::get_bool_option("stop-service")
        || crate::platform::installing_service()
}

async fn direct_server(#[cfg(not(feature = "gpui-host"))] server: ServerPtr) {
    let mut listener = None;
    #[cfg(all(not(feature = "gpui-host"), feature = "udp-media"))]
    let mut udp_listener = None;
    let mut port = 0;
    loop {
        #[cfg(all(not(feature = "gpui-host"), feature = "udp-media"))]
        if udp_listener
            .as_ref()
            .is_some_and(xscc_session_transport::host::HostListener::is_finished)
        {
            log::warn!("Restarting direct listener after UDP media receive task stopped");
            listener = None;
            udp_listener = None;
            DIRECT_SERVER_RUNNING.store(false, Ordering::Release);
        }
        let disabled = host_listening_disabled();
        let requested_port = get_direct_port();
        let restarted = RESTART_REQUESTED.swap(false, Ordering::SeqCst);
        if disabled || port != requested_port || restarted {
            listener = None;
            #[cfg(all(not(feature = "gpui-host"), feature = "udp-media"))]
            {
                udp_listener = None;
            }
            DIRECT_SERVER_RUNNING.store(false, Ordering::Release);
        }
        if disabled {
            #[cfg(feature = "gpui-host")]
            crate::management::sunshine_host::stop().await;
            #[cfg(not(feature = "gpui-host"))]
            server.write().unwrap().close_connections();
            sleep(1.).await;
            continue;
        }
        if listener.is_none() {
            port = requested_port;
            match hbb_common::tcp::listen_any(port).await {
                Ok(bound) => {
                    #[cfg(feature = "gpui-host")]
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
                    #[cfg(all(not(feature = "gpui-host"), feature = "udp-media"))]
                    match xscc_session_transport::host::bind(port) {
                        Ok(udp) => {
                            match udp.local_addr() {
                                Ok(address) => {
                                    log::info!("Encrypted UDP media listening on {address}")
                                }
                                Err(error) => {
                                    log::warn!("Unable to inspect UDP listener address: {error}")
                                }
                            }
                            udp_listener = Some(udp);
                        }
                        Err(error) => {
                            hbb_common::throttled_log!(
                                std::time::Duration::from_secs(60),
                                error,
                                "Unable to bind authenticated UDP media on port {port}: {error}"
                            );
                            drop(bound);
                            sleep(1.).await;
                            continue;
                        }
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
                #[cfg(not(feature = "gpui-host"))]
                let server = server.clone();
                #[cfg(all(not(feature = "gpui-host"), feature = "udp-media"))]
                let media_registration = udp_listener
                    .as_ref()
                    .map(|listener| listener.registration());
                tokio::spawn(async move {
                    let stream = hbb_common::Stream::from(stream, local_addr);
                    #[cfg(feature = "gpui-host")]
                    let result = crate::management::sunshine_session::serve(stream, addr).await;
                    #[cfg(not(feature = "gpui-host"))]
                    let result = crate::server::create_tcp_connection(
                        server,
                        stream,
                        addr,
                        ConnectionMeta {
                            #[cfg(feature = "udp-media")]
                            media_registration,
                            ..Default::default()
                        },
                    )
                    .await;
                    if let Err(err) = result {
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

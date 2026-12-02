use super::HOST_APP_NAME;
use crate::{
    ipc,
    management::{self, OwnerRequest, Request},
};
use hbb_common::{anyhow::Context, bail, config::Config, libc, log, tokio, ResultType};
use std::{
    io,
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub(super) const PARENT_OWNER_ARGUMENT: &str = "--parent-stdin";
const CONNECT_TIMEOUT_MS: u64 = 1500;

enum HostState {
    Missing,
    Starting,
    Ready,
}

pub(crate) struct HostConnection {
    path: String,
    closed: AtomicBool,
    // Closing this pipe stops only the host this connection started.
    _lifetime: Option<tokio::process::ChildStdin>,
}

impl HostConnection {
    pub(crate) async fn open() -> ResultType<Self> {
        let uid = unsafe { libc::geteuid() };
        let path = Config::ipc_path_for_app_uid(HOST_APP_NAME, uid, "");
        let (mut child, lifetime) = match host_state(&path).await? {
            HostState::Ready => {
                return Ok(Self {
                    path,
                    closed: AtomicBool::new(false),
                    _lifetime: None,
                })
            }
            HostState::Starting => (None, None),
            HostState::Missing => {
                let mut child = tokio::process::Command::new(std::env::current_exe()?)
                    .args(["--server", PARENT_OWNER_ARGUMENT])
                    .stdin(Stdio::piped())
                    .spawn()
                    .context("Could not start the background Handy Desk Host")?;
                let lifetime = child
                    .stdin
                    .take()
                    .context("Missing Handy Desk Host lifetime pipe")?;
                (Some(child), Some(lifetime))
            }
        };
        // The host socket is available before configuration sync and the codec probe are done.
        tokio::time::timeout(Duration::from_secs(40), async {
            loop {
                match (host_state(&path).await?, &mut child) {
                    (HostState::Ready, _) => return Ok(()),
                    (HostState::Missing, Some(child)) => {
                        if let Some(status) = child.try_wait()? {
                            bail!("Background Handy Desk Host exited with {status}");
                        }
                    }
                    _ => (),
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("Timed out waiting for the background Handy Desk Host")??;

        if let Some(mut child) = child {
            tokio::spawn(async move {
                match child.wait().await {
                    Ok(status) if status.success() => (),
                    Ok(status) => log::debug!("Background Handy Desk Host exited with {status}"),
                    Err(error) => {
                        log::warn!("Could not wait for background Handy Desk Host: {error}")
                    }
                }
            });
        }
        Ok(Self {
            path,
            closed: AtomicBool::new(false),
            _lifetime: lifetime,
        })
    }

    pub(crate) async fn request(&self, request: OwnerRequest) -> ResultType<serde_json::Value> {
        let connection = ipc::connect_with_path(CONNECT_TIMEOUT_MS, &self.path).await;
        self.closed.store(connection.is_err(), Ordering::Relaxed);
        management::request_on(connection?, request).await
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

async fn host_state(path: &str) -> ResultType<HostState> {
    let connection = match ipc::connect_with_path(CONNECT_TIMEOUT_MS, path).await {
        Ok(connection) => connection,
        Err(error)
            if error.downcast_ref::<io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                )
            }) =>
        {
            return Ok(HostState::Missing);
        }
        Err(error) => return Err(error),
    };
    match management::request_on(connection, OwnerRequest::Management(Request::Status {})).await {
        Ok(_) => Ok(HostState::Ready),
        Err(error) if error.to_string() == management::OWNER_NOT_INITIALIZED => {
            Ok(HostState::Starting)
        }
        Err(error) => Err(error),
    }
}

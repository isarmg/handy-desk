//! Bridge one controller window to the installed SYSTEM host through a UAC-approved helper.
use super::windows_host;
use crate::{
    ipc::{self, Connection, ConnectionTmpl, Data},
    management::{self, DisplayRequest, OwnerRequest, Reply, Request, SharingRequest},
    platform::windows as platform,
};
use hbb_common::{
    anyhow::{anyhow, Context as _},
    bail,
    tokio::{
        self,
        io::{AsyncRead, AsyncWrite},
        sync::{mpsc, oneshot},
        task::JoinHandle,
    },
    ResultType,
};
use parity_tokio_ipc::{Endpoint, SecurityAttributes};
use serde_json::Value;
use std::{num::NonZeroU32, os::windows::io::AsRawHandle, time::Duration};
use uuid::Uuid;
use windows::Win32::{
    Foundation::HANDLE,
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
        Threading::GetProcessId,
    },
};

pub(super) const ARGUMENT: &str = "--host-settings-bridge";
const START_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(55);
const MAX_PACKET_LENGTH: usize = 1024 * 1024;

type PendingRequest = (OwnerRequest, oneshot::Sender<ResultType<Value>>);

pub(crate) struct HostConnection {
    requests: mpsc::Sender<PendingRequest>,
    task: JoinHandle<()>,
}

impl HostConnection {
    pub(crate) async fn open() -> ResultType<Self> {
        let executable = windows_host::installed_executable()?;
        let id = Uuid::new_v4();
        let mut endpoint = Endpoint::new(pipe_name(id));
        // The administrator approving UAC may have a different account from the controller.
        let sid = platform::current_process_user_sid_string()?;
        endpoint.set_security_attributes(SecurityAttributes::from_sddl(&format!(
            "D:P(A;;GA;;;{sid})(A;;GA;;;BA)"
        ))?);
        let mut listener = endpoint.incoming()?;
        let parameters = format!("{ARGUMENT} {} {}", id.simple(), std::process::id());
        let child = tokio::task::spawn_blocking(move || {
            platform::launch_elevated(&executable, &parameters, false)
        })
        .await??;
        let child_pid = unsafe { GetProcessId(HANDLE(child.as_raw_handle())) };
        if child_pid == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let pipe = tokio::time::timeout(START_TIMEOUT, listener.next())
            .await
            .context("The host settings helper did not connect")?
            .context("The host settings bridge closed while opening")??;
        drop(listener);
        let mut peer_pid = 0;
        unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut peer_pid) }?;
        if peer_pid != child_pid {
            bail!("The host settings connection did not come from the approved helper");
        }
        let mut connection = Connection::new(pipe);
        connection.set_max_packet_length(MAX_PACKET_LENGTH);
        let startup = tokio::time::timeout(START_TIMEOUT, read_reply(&mut connection))
            .await
            .context("The host settings helper did not finish starting")??;
        decode_reply(startup)?;
        let (requests, receiver) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            // Keep this process object alive so the checked PID cannot be reassigned.
            let _child = child;
            forward(connection, receiver).await;
        });
        Ok(Self { requests, task })
    }

    pub(crate) async fn request(&self, request: OwnerRequest) -> ResultType<Value> {
        let (send, receive) = oneshot::channel();
        self.requests
            .send((request, send))
            .await
            .map_err(|_| anyhow!("The host settings helper has disconnected"))?;
        receive
            .await
            .context("The host settings helper has disconnected")?
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.requests.is_closed()
    }
}

impl Drop for HostConnection {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn pipe_name(id: Uuid) -> String {
    format!(r"\\.\pipe\Handy Desk Host Settings-{}", id.simple())
}

async fn forward(mut connection: Connection, mut receiver: mpsc::Receiver<PendingRequest>) {
    while let Some((request, response)) = receiver.recv().await {
        if response.is_closed() {
            continue;
        }
        let exchange = tokio::time::timeout(REQUEST_TIMEOUT, async {
            connection.send(&Data::Managed(request)).await?;
            read_reply(&mut connection).await
        })
        .await
        .context("The host settings helper did not reply")
        .and_then(|result| result);
        match exchange {
            Ok(reply) => {
                let _ = response.send(decode_reply(reply));
            }
            Err(error) => {
                receiver.close();
                let _ = response.send(Err(error));
                break;
            }
        }
    }
}

async fn read_reply<T: AsyncRead + AsyncWrite + Unpin>(
    connection: &mut ConnectionTmpl<T>,
) -> ResultType<Reply> {
    match connection
        .next()
        .await
        .context("The host settings helper connection ended while reading its reply")?
    {
        Some(Data::ManagedReply(reply)) => Ok(reply),
        Some(_) => bail!("Unexpected host settings response"),
        None => bail!("Malformed host settings response"),
    }
}

fn decode_reply(reply: Reply) -> ResultType<Value> {
    match (reply.value, reply.error) {
        (Some(value), None) => Ok(value),
        (None, Some(error)) => bail!("{error}"),
        _ => bail!("Malformed host settings response"),
    }
}

fn supported(request: &OwnerRequest) -> bool {
    matches!(
        request,
        OwnerRequest::Management(
            Request::Status {}
                | Request::Resume {}
                | Request::Unbind {}
                | Request::SetAddresses { .. }
                | Request::PrepareHostActivation { .. }
                | Request::CompleteHostActivation { .. }
                | Request::HostListenPort {}
                | Request::SetHostListenPort { .. }
        ) | OwnerRequest::Sharing(SharingRequest::List | SharingRequest::Set { .. })
            | OwnerRequest::Display(
                DisplayRequest::Query | DisplayRequest::Prepare | DisplayRequest::Configure { .. }
            )
    )
}

pub(super) fn run() -> ResultType<()> {
    let arguments: Vec<_> = std::env::args().skip(2).collect();
    let [id, controller_pid] = arguments.as_slice() else {
        bail!("Invalid host settings helper arguments");
    };
    let id = Uuid::parse_str(id)?;
    let controller_pid = controller_pid.parse::<NonZeroU32>()?.get();
    windows_host::installed_executable()?;
    if !platform::is_elevated(None)? {
        bail!("Managing the host requires Windows administrator approval");
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(serve(id, controller_pid))
}

async fn serve(id: Uuid, controller_pid: u32) -> ResultType<()> {
    // The Windows client uses identification-only SQOS and cannot be impersonated by the pipe server.
    let pipe = tokio::time::timeout(START_TIMEOUT, Endpoint::connect(pipe_name(id))).await??;
    let mut peer_pid = 0;
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut peer_pid) }?;
    let same_session = platform::get_current_process_session_id().is_some_and(|session| {
        session != 0 && platform::get_session_id_of_process(peer_pid) == Some(session)
    });
    if peer_pid != controller_pid || !same_session {
        bail!("The host settings controller identity did not match");
    }
    ipc::ensure_peer_executable_matches_current_by_pid_opt(Some(peer_pid), "")?;
    let mut connection = ConnectionTmpl::new(pipe);
    connection.set_max_packet_length(MAX_PACKET_LENGTH);
    let startup = super::initialize(true);
    let ready = startup.is_ok();
    connection
        .send(&Data::ManagedReply(startup_reply(startup)))
        .await?;
    if !ready {
        return Ok(());
    }
    while let Ok(Some(Data::Managed(request))) = connection.next().await {
        if !supported(&request) {
            bail!("Invalid host settings operation");
        }
        let reply = make_reply(management::rpc_owner(request).await);
        connection.send(&Data::ManagedReply(reply)).await?;
    }
    Ok(())
}

fn startup_reply(initialized: Result<(), String>) -> Reply {
    // A JSON null would deserialize as None in Reply.value.
    make_reply(
        initialized
            .map(|()| Value::Bool(true))
            .map_err(hbb_common::anyhow::Error::msg),
    )
}

fn make_reply(result: ResultType<Value>) -> Reply {
    match result {
        Ok(value) => Reply {
            value: Some(value),
            error: None,
        },
        Err(error) => Reply::error(format!("{error:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bridge_startup_ack_survives_framed_ipc() -> ResultType<()> {
        let (controller, helper) = tokio::io::duplex(1024);
        let mut controller = ConnectionTmpl::new(controller);
        let mut helper = ConnectionTmpl::new(helper);

        helper
            .send(&Data::ManagedReply(startup_reply(Ok(()))))
            .await?;
        assert_eq!(
            decode_reply(read_reply(&mut controller).await?)?,
            Value::Bool(true)
        );

        helper
            .send(&Data::ManagedReply(startup_reply(Err(
                "Host service is unavailable".into(),
            ))))
            .await?;
        assert_eq!(
            decode_reply(read_reply(&mut controller).await?)
                .unwrap_err()
                .to_string(),
            "Host service is unavailable"
        );
        Ok(())
    }

    #[test]
    fn bridge_accepts_settings_and_rejects_controller_session_requests() {
        for request in [
            OwnerRequest::Management(Request::Status {}),
            OwnerRequest::Management(Request::SetAddresses { addresses: vec![] }),
            OwnerRequest::Management(Request::HostListenPort {}),
            OwnerRequest::Management(Request::SetHostListenPort { port: 21118 }),
            OwnerRequest::Sharing(SharingRequest::List),
            OwnerRequest::Display(DisplayRequest::Query),
        ] {
            assert!(supported(&request));
        }
        for request in [
            Request::SignIn {
                server: String::new(),
                username: String::new(),
                password: String::new(),
                name: String::new(),
                addresses: vec![],
            },
            Request::Target {
                device_id: Uuid::new_v4(),
                direct: false,
            },
        ] {
            assert!(!supported(&OwnerRequest::Management(request)));
        }
    }
}

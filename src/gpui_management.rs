//! Typed management operations for native UI callers; authorization stays with the owner.
pub use crate::management::SharingRequest;
use crate::management::{DisplayRequest, OwnerRequest};
use device_management::protocol::HostAddress;
use hbb_common::ResultType;
use native_management::manager::Request;
pub use native_management::manager::Status;
use serde::de::DeserializeOwned;

pub fn log_client_error(operation: &dyn std::fmt::Debug, error: &dyn std::fmt::Display) {
    hbb_common::throttled_log!(
        std::time::Duration::from_secs(5),
        warn,
        "Desktop operation failed ({operation:?}): {error}"
    );
}

#[cfg(all(feature = "gpui-host", unix))]
use crate::gpui_host::unix_management as host_management;
#[cfg(all(feature = "gpui-host", windows))]
use crate::gpui_host::windows_management as host_management;

#[derive(Clone)]
pub struct HostManagement {
    #[cfg(feature = "gpui-host")]
    connection: std::sync::Arc<host_management::HostConnection>,
    #[cfg(not(feature = "gpui-host"))]
    unavailable: std::convert::Infallible,
}

pub async fn open_host_management() -> ResultType<HostManagement> {
    #[cfg(feature = "gpui-host")]
    return Ok(HostManagement {
        connection: std::sync::Arc::new(host_management::HostConnection::open().await?),
    });
    #[cfg(not(feature = "gpui-host"))]
    hbb_common::bail!("This build only supports controlling other devices");
}

impl HostManagement {
    pub fn is_closed(&self) -> bool {
        #[cfg(feature = "gpui-host")]
        return self.connection.is_closed();
        #[cfg(not(feature = "gpui-host"))]
        match self.unavailable {}
    }

    async fn request<T: DeserializeOwned>(&self, request: OwnerRequest) -> ResultType<T> {
        #[cfg(feature = "gpui-host")]
        return Ok(serde_json::from_value(
            self.connection.request(request).await?,
        )?);
        #[cfg(not(feature = "gpui-host"))]
        {
            let _ = request;
            match self.unavailable {}
        }
    }

    pub async fn status(&self) -> ResultType<Status> {
        self.request(OwnerRequest::Management(Request::Status {}))
            .await
    }

    pub async fn execute(&self, command: Command) -> ResultType<Status> {
        self.request(OwnerRequest::Management(command.into_request()))
            .await
    }

    pub async fn activate(&self, addresses: Vec<HostAddress>) -> ResultType<Status> {
        let Status {
            server: Some(server),
            account: Some(account),
            binding: Some(binding),
            configured: true,
            ..
        } = status().await?
        else {
            hbb_common::bail!("请先在控制端登录账号");
        };
        let target = self
            .request(OwnerRequest::Management(Request::PrepareHostActivation {
                server: server.clone(),
                binding: binding.clone(),
            }))
            .await?;
        let activation: device_management::protocol::HostActivation =
            request_owner(OwnerRequest::Management(Request::IssueHostActivation {
                target,
            }))
            .await?;
        if activation.binding != binding {
            hbb_common::bail!("控制端账号已更改，请重新启用被控");
        }
        self.request(OwnerRequest::Management(Request::CompleteHostActivation {
            server,
            account,
            activation,
            addresses,
        }))
        .await
    }

    pub async fn listen_port(&self) -> ResultType<u16> {
        self.request(OwnerRequest::Management(Request::HostListenPort {}))
            .await
    }

    pub async fn set_listen_port(&self, port: u16) -> ResultType<u16> {
        self.request(OwnerRequest::Management(Request::SetHostListenPort {
            port,
        }))
        .await
    }

    pub async fn sharing(&self, request: SharingRequest) -> ResultType<Vec<String>> {
        self.request(OwnerRequest::Sharing(request)).await
    }

    pub async fn virtual_display_status(&self) -> ResultType<VirtualDisplayState> {
        self.request(OwnerRequest::Display(DisplayRequest::Query))
            .await
    }

    pub async fn configure_virtual_displays(
        &self,
        configuration: VirtualDisplayConfiguration,
    ) -> ResultType<VirtualDisplayState> {
        configuration.validate()?;
        self.request(OwnerRequest::Display(DisplayRequest::Configure {
            configuration,
        }))
        .await
    }
}

async fn request_owner<T: DeserializeOwned>(request: OwnerRequest) -> ResultType<T> {
    Ok(serde_json::from_value(
        crate::management::rpc_owner(request).await?,
    )?)
}

pub enum Command {
    SignIn {
        server: String,
        username: String,
        password: String,
        name: String,
        addresses: Vec<HostAddress>,
    },
    Resume,
    Unbind,
    SetAddresses {
        addresses: Vec<HostAddress>,
    },
}

impl Command {
    fn into_request(self) -> Request {
        match self {
            Self::SignIn {
                server,
                username,
                password,
                name,
                addresses,
            } => Request::SignIn {
                server,
                username,
                password,
                name,
                addresses,
            },
            Self::Resume => Request::Resume {},
            Self::Unbind => Request::Unbind {},
            Self::SetAddresses { addresses } => Request::SetAddresses { addresses },
        }
    }
}

pub async fn status() -> ResultType<Status> {
    request_status(Request::Status {}).await
}

pub async fn execute(command: Command) -> ResultType<Status> {
    request_status(command.into_request()).await
}

async fn request_status(request: Request) -> ResultType<Status> {
    request_owner(OwnerRequest::Management(request)).await
}

pub use base::session_protocol::virtual_display::{
    VirtualDisplayConfiguration, VirtualDisplayState,
};

pub fn local_virtual_display_supported() -> bool {
    #[cfg(all(target_os = "macos", feature = "gpui-host"))]
    return crate::platform::macos_virtual_display::available();
    #[cfg(not(all(target_os = "macos", feature = "gpui-host")))]
    cfg!(all(windows, feature = "gpui-host"))
}

pub async fn local_virtual_display_status() -> ResultType<VirtualDisplayState> {
    #[cfg(all(windows, feature = "gpui-host"))]
    return Ok(hbb_common::tokio::task::spawn_blocking(
        crate::virtual_display_manager::configuration_state,
    )
    .await?);
    #[cfg(not(all(windows, feature = "gpui-host")))]
    virtual_display_status().await
}

pub async fn virtual_display_status() -> ResultType<VirtualDisplayState> {
    request_owner(OwnerRequest::Display(DisplayRequest::Query)).await
}

pub async fn configure_virtual_displays(
    config: VirtualDisplayConfiguration,
) -> ResultType<VirtualDisplayState> {
    config.validate()?;
    request_owner(OwnerRequest::Display(DisplayRequest::Configure {
        configuration: config,
    }))
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_forwards_account_and_device_registration_to_the_owner() {
        let request = Command::SignIn {
            server: "https://example.invalid".into(),
            username: "name@example.test".into(),
            password: "account-password".into(),
            name: "Workshop".into(),
            addresses: vec![HostAddress {
                host: "host.example.invalid".into(),
                port: 21118,
            }],
        }
        .into_request();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "type": "sign_in", "server": "https://example.invalid",
                "username": "name@example.test", "password": "account-password", "name": "Workshop",
                "addresses": [{"host": "host.example.invalid", "port": 21118}]
            })
        );
    }

    #[test]
    fn management_commands_preserve_owner_request_contract() {
        for (command, expected) in [
            (Command::Resume, serde_json::json!({"type": "resume"})),
            (Command::Unbind, serde_json::json!({"type": "unbind"})),
            (
                Command::SetAddresses { addresses: vec![] },
                serde_json::json!({"type": "set_addresses", "addresses": []}),
            ),
        ] {
            assert_eq!(
                serde_json::to_value(command.into_request()).unwrap(),
                expected
            );
        }
    }
}

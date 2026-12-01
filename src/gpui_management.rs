//! Typed management operations for native UI callers; authorization stays with the owner.
use device_management::protocol::HostAddress;
use hbb_common::ResultType;
use native_management::manager::Request;
pub use native_management::manager::Status;
pub use crate::management::SharingRequest;

pub async fn sharing(request: SharingRequest) -> ResultType<Vec<String>> {
    Ok(serde_json::from_value(
        crate::management::rpc_owner(crate::management::OwnerRequest::Sharing(request)).await?,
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
    Ok(serde_json::from_value(
        crate::management::rpc(request).await?,
    )?)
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

pub async fn virtual_display_status() -> ResultType<VirtualDisplayState> {
    virtual_display_rpc(crate::management::DisplayRequest::Query).await
}

pub async fn prepare_virtual_displays() -> ResultType<VirtualDisplayState> {
    virtual_display_rpc(crate::management::DisplayRequest::Prepare).await
}

pub async fn configure_virtual_displays(
    config: VirtualDisplayConfiguration,
) -> ResultType<VirtualDisplayState> {
    config.validate()?;
    virtual_display_rpc(crate::management::DisplayRequest::Configure {
        configuration: config,
    })
    .await
}

async fn virtual_display_rpc(
    request: crate::management::DisplayRequest,
) -> ResultType<VirtualDisplayState> {
    Ok(serde_json::from_value(
        crate::management::rpc_owner(crate::management::OwnerRequest::Display(request)).await?,
    )?)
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

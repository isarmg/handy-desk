//! Typed local owner operations. Hardware commands never enter the manager client.
use base::session_protocol::virtual_display::VirtualDisplayConfiguration;
use native_management::manager::Request;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "scope",
    content = "request",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum OwnerRequest {
    Management(Request),
    Display(DisplayRequest),
    Sharing(SharingRequest),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum SharingRequest {
    List,
    Set { username: String, allowed: bool },
}

pub(crate) async fn sharing(request: SharingRequest) -> super::Reply {
    let result = async {
        let manager = super::owner()?;
        let users = match request {
            SharingRequest::List => manager.sharing().await?,
            SharingRequest::Set { username, allowed } => {
                manager.set_sharing(&username, allowed).await?
            }
        };
        Ok::<_, hbb_common::anyhow::Error>(serde_json::to_value(users)?)
    }
    .await;
    match result {
        Ok(value) => super::Reply {
            value: Some(value),
            error: None,
        },
        Err(error) => super::Reply::error(format!("{error:#}")),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum DisplayRequest {
    Query,
    Prepare,
    Configure {
        configuration: VirtualDisplayConfiguration,
    },
}

pub(crate) async fn display(request: DisplayRequest) -> super::Reply {
    #[cfg(all(any(windows, target_os = "macos"), feature = "gpui-host"))]
    {
        if !crate::gpui_host::is_host() {
            return super::Reply::error("Local virtual display configuration requires host mode");
        }
        let result = hbb_common::tokio::task::spawn_blocking(
            move || -> hbb_common::ResultType<serde_json::Value> {
                let state = match request {
                    DisplayRequest::Query => crate::virtual_display_manager::configuration_state(),
                    DisplayRequest::Prepare => {
                        crate::virtual_display_manager::prepare_configuration()?
                    }
                    DisplayRequest::Configure { configuration } => {
                        configuration.validate()?;
                        crate::virtual_display_manager::configure_displays(&configuration)?
                    }
                };
                Ok(serde_json::to_value(state)?)
            },
        )
        .await;
        match result {
            Ok(Ok(value)) => super::Reply {
                value: Some(value),
                error: None,
            },
            Ok(Err(error)) => super::Reply::error(format!("{error:#}")),
            Err(error) => super::Reply::error(error),
        }
    }
    #[cfg(not(all(any(windows, target_os = "macos"), feature = "gpui-host")))]
    {
        let _ = request;
        super::Reply::error("Local virtual display configuration requires a supported desktop host")
    }
}

pub(super) use native_ui::virtual_display_controls as form;

use super::{ManagementPanel, Reply, toolbar_controls::ToolbarMenu};
use crate::theme;
use base::session_protocol::virtual_display::PROTOCOL_VERSION;
use gpui::{Context, Window, div};
use librustdesk::{
    gpui_management,
    gpui_session::{MediaControls, VirtualDisplayConfiguration, VirtualDisplayState},
};

pub(super) fn project(state: &VirtualDisplayState) -> form::State {
    form::State {
        protocol_version: state.protocol_version,
        status: state.status.clone(),
        message: state.message.clone(),
        configured_count: state.configured_count,
        persistent: state.persistent,
        maximum_count: state.maximum_count,
    }
}

enum LocalRequest {
    Query,
    Configure(VirtualDisplayConfiguration),
}

fn remote_configuration(controls: &MediaControls) -> Option<&VirtualDisplayState> {
    controls
        .virtual_display_configuration
        .as_ref()
        .filter(|state| state.protocol_version == PROTOCOL_VERSION)
}

fn remote_virtual_display_menu_enabled(connected: bool, controls: &MediaControls) -> bool {
    connected && (remote_configuration(controls).is_some() || controls.virtual_display_supported)
}

impl ManagementPanel {
    pub(super) fn virtual_display_menu_enabled(&self) -> bool {
        if self.host.is_some() {
            self.initialized()
        } else {
            remote_virtual_display_menu_enabled(
                self.video_state.connected,
                &self.video_state.media_controls,
            )
        }
    }

    fn virtual_display_state(&self) -> Option<form::State> {
        if self.host.is_some() {
            self.local_virtual_display.clone()
        } else {
            remote_configuration(&self.video_state.media_controls).map(project)
        }
    }

    fn virtual_display_idle(&self) -> bool {
        if self.host.is_some() {
            self.initialized() && !self.local_virtual_pending && !self.action_pending
        } else {
            self.video_state.connected
                && !self.video_state.switching_monitor
                && self.video_state.pending_media.is_none()
                && !self.video_state.virtual_display_pending
        }
    }

    fn request_local_virtual_displays(&mut self, request: LocalRequest) {
        let Some(host) = self.host_management() else {
            return;
        };
        if !self.virtual_display_idle() || !gpui_management::local_virtual_display_supported() {
            return;
        }
        self.local_virtual_pending = true;
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let operation = async move {
                match request {
                    LocalRequest::Query => host.virtual_display_status().await,
                    LocalRequest::Configure(configuration) => {
                        host.configure_virtual_displays(configuration).await
                    }
                }
            };
            let result =
                match tokio::time::timeout(std::time::Duration::from_secs(25), operation).await {
                    Ok(result) => result
                        .map(|state| project(&state))
                        .map_err(|error| error.to_string()),
                    Err(_) => {
                        Err("尚未确认操作结果，请重新打开菜单查询。操作可能仍在主机执行。".into())
                    }
                };
            let _ = sender.send(Reply::VirtualDisplay(result));
            wake.notify_one();
        });
    }

    pub(super) fn query_local_virtual_displays(&mut self) {
        self.request_local_virtual_displays(LocalRequest::Query);
    }

    pub(super) fn query_virtual_displays(&mut self, cx: &mut Context<Self>) {
        if !self.virtual_display_idle() {
            return;
        }
        if self.host.is_some() {
            self.query_local_virtual_displays();
        } else if remote_configuration(&self.video_state.media_controls).is_some() {
            self.video
                .update(cx, |video, cx| video.query_virtual_displays(cx));
        }
    }

    fn step_virtual_displays(&mut self, increase: bool, cx: &mut Context<Self>) {
        if !self.virtual_display_idle() {
            return;
        }
        let Some(configuration) = self
            .virtual_display_state()
            .and_then(|state| state.configuration_step(increase, self.host.is_some()))
        else {
            return;
        };
        let configuration = VirtualDisplayConfiguration {
            count: configuration.count,
            persistent: configuration.persistent,
            modes: Vec::new(),
        };
        if self.host.is_some() {
            self.request_local_virtual_displays(LocalRequest::Configure(configuration));
        } else {
            self.video.update(cx, |video, cx| {
                video.configure_virtual_displays(configuration, cx)
            });
        }
        cx.notify();
    }

    pub(super) fn render_virtual_display_dropdown(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        if self.toolbar_menu != Some(ToolbarMenu::VirtualDisplays) {
            return self.render_toolbar_dropdown(ToolbarMenu::VirtualDisplays, div(), window, cx);
        }
        let control_height = if window.is_fullscreen() {
            theme::CONTROL_HEIGHT
        } else {
            28.
        };
        let state = self
            .virtual_display_state()
            .filter(|state| state.protocol_version >= 1);
        let body = if let Some(state) = state {
            let idle = self.virtual_display_idle();
            form::count_controls(
                Some(state.configured_count),
                idle && state
                    .configuration_step(false, self.host.is_some())
                    .is_some(),
                idle && state
                    .configuration_step(true, self.host.is_some())
                    .is_some(),
                control_height,
                theme::palette(window.appearance()),
                cx.listener(|view, increase: &bool, _, cx| {
                    view.step_virtual_displays(*increase, cx);
                    cx.stop_propagation();
                }),
            )
        } else if self.host.is_some() {
            form::count_controls(
                None,
                false,
                false,
                control_height,
                theme::palette(window.appearance()),
                |_, _, _| {},
            )
        } else {
            self.render_legacy_virtual_display_controls(window, cx)
        };
        self.render_toolbar_dropdown(ToolbarMenu::VirtualDisplays, body, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modern_host_can_expose_virtual_display_controls_without_windows_legacy_support() {
        let controls = MediaControls {
            virtual_display_configuration: Some(VirtualDisplayState {
                protocol_version: PROTOCOL_VERSION,
                status: "disabled".into(),
                maximum_count: Some(1),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(remote_virtual_display_menu_enabled(true, &controls));
        assert!(!remote_virtual_display_menu_enabled(false, &controls));
        assert_eq!(
            remote_configuration(&controls)
                .map(project)
                .and_then(|state| state.configuration_step(true, false)),
            Some(form::Configuration {
                count: 1,
                persistent: false,
            })
        );
    }

    #[test]
    fn unsupported_protocol_keeps_existing_windows_legacy_controls() {
        let mut controls = MediaControls {
            virtual_display_configuration: Some(VirtualDisplayState {
                protocol_version: PROTOCOL_VERSION + 1,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(remote_configuration(&controls).is_none());
        assert!(!remote_virtual_display_menu_enabled(true, &controls));
        controls.virtual_display_supported = true;
        assert!(remote_virtual_display_menu_enabled(true, &controls));
    }
}

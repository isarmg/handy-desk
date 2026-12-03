pub(super) use native_ui::virtual_display_controls as form;

use super::{
    CONTENT_ROW_GAP, ManagementPanel, Reply, ViewerToolbar, compact_form_row, content_button,
    error_text, toolbar_controls::ToolbarMenu,
};
use crate::theme;
use base::session_protocol::virtual_display::PROTOCOL_VERSION;
use gpui::{Context, Window, div, prelude::*, px, rgb};
use librustdesk::{
    gpui_management,
    gpui_session::{MediaControls, VirtualDisplayConfiguration, VirtualDisplayState},
};

fn project(state: &VirtualDisplayState) -> form::State {
    form::State {
        protocol_version: state.protocol_version,
        status: state.status.clone(),
        message: state.message.clone(),
        configured_count: state.configured_count,
        persistent: state.persistent,
        maximum_count: state.maximum_count,
    }
}

pub(super) fn project_response(state: &VirtualDisplayState) -> form::State {
    let mut projected = project(state);
    projected.message =
        error_text::virtual_display_message(&state.status, &state.driver, &state.message);
    projected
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

fn local_configuration(state: &form::State, increase: bool) -> Option<VirtualDisplayConfiguration> {
    let configuration = state.configuration_step(increase, true)?;
    Some(VirtualDisplayConfiguration {
        count: configuration.count,
        persistent: configuration.persistent || (cfg!(windows) && increase),
        modes: Vec::new(),
    })
}

impl ViewerToolbar {
    pub(super) fn virtual_display_menu_enabled(&self) -> bool {
        remote_virtual_display_menu_enabled(
            self.video_state.connected,
            &self.video_state.media_controls,
        )
    }

    fn remote_virtual_display_idle(&self) -> bool {
        self.video_state.connected
            && !self.video_state.switching_monitor
            && self.video_state.pending_media.is_none()
            && !self.video_state.virtual_display_pending
    }
}

impl ManagementPanel {
    fn can_query_local_virtual_displays(&self) -> bool {
        self.host.is_some()
            && gpui_management::local_virtual_display_supported()
            && !self.local_virtual_pending
            && !self.action_pending
            && (cfg!(windows) || self.initialized())
    }

    fn can_change_local_virtual_displays(&self) -> bool {
        self.can_query_local_virtual_displays() && (self.initialized() || !self.status_pending)
    }

    fn request_local_virtual_displays(&mut self, request: LocalRequest) {
        let available = match &request {
            LocalRequest::Query => self.can_query_local_virtual_displays(),
            LocalRequest::Configure(_) => self.can_change_local_virtual_displays(),
        };
        if !available {
            return;
        }
        let host = self.host_management().filter(|host| !host.is_closed());
        self.local_virtual_pending = true;
        let sender = self.sender.clone();
        self.spawn_reply(async move {
            let operation = async {
                #[cfg(windows)]
                if matches!(&request, LocalRequest::Query) {
                    return gpui_management::local_virtual_display_status()
                        .await
                        .map_err(|error| error.to_string());
                }
                let host = match host {
                    Some(host) => host,
                    None => {
                        let host = gpui_management::open_host_management()
                            .await
                            .map_err(|error| error.to_string())?;
                        let _ = sender.send(Reply::HostOpened(Ok(host.clone())));
                        host
                    }
                };
                match request {
                    LocalRequest::Query => host.virtual_display_status().await,
                    LocalRequest::Configure(configuration) => {
                        host.configure_virtual_displays(configuration).await
                    }
                }
                .map_err(|error| error.to_string())
            };
            let result = if cfg!(windows) {
                operation.await
            } else {
                match tokio::time::timeout(std::time::Duration::from_secs(25), operation).await {
                    Ok(result) => result,
                    Err(_) => Err("尚未确认操作结果，请刷新虚拟显示器状态。".into()),
                }
            };
            Reply::VirtualDisplay(result.map(|state| project_response(&state)))
        });
    }

    pub(super) fn query_local_virtual_displays(&mut self) {
        self.request_local_virtual_displays(LocalRequest::Query);
    }

    pub(super) fn render_host_virtual_display_controls(
        &self,
        palette: theme::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let state = self.local_virtual_display.as_ref();
        let can_change = self.can_change_local_virtual_displays();
        let count = state.filter(|state| state.configurable()).map_or_else(
            || "—".into(),
            |state| format!("{} 个", state.configured_count),
        );
        let status = if self.local_virtual_pending {
            Some("处理中…".into())
        } else {
            state
                .filter(|state| {
                    matches!(
                        state.status.as_str(),
                        "unsupported" | "external_owned" | "reboot_required" | "error"
                    )
                })
                .map(|state| state.message.clone())
        };
        let button = |increase| {
            let (id, label, description) = if increase {
                ("host-virtual-display-add", "添加", "添加虚拟显示器")
            } else {
                ("host-virtual-display-remove", "移除", "移除虚拟显示器")
            };
            content_button(
                id,
                label,
                increase,
                can_change
                    && state
                        .and_then(|state| local_configuration(state, increase))
                        .is_some(),
                palette,
            )
            .role(gpui::Role::Button)
            .aria_label(description)
            .accessibility_id(id)
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(configuration) = view
                    .local_virtual_display
                    .as_ref()
                    .and_then(|state| local_configuration(state, increase))
                {
                    view.request_local_virtual_displays(LocalRequest::Configure(configuration));
                    cx.notify();
                }
            }))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(CONTENT_ROW_GAP))
            .child(
                compact_form_row("虚拟显示器")
                    .child(
                        div()
                            .min_w(px(32.))
                            .text_color(rgb(palette.muted))
                            .child(count),
                    )
                    .child(button(true))
                    .child(button(false))
                    .child(
                        content_button(
                            "host-virtual-display-refresh",
                            "刷新",
                            false,
                            self.can_query_local_virtual_displays(),
                            palette,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.query_local_virtual_displays();
                            cx.notify();
                        })),
                    ),
            )
            .when_some(status, |controls, status| {
                controls.child(div().text_color(rgb(palette.muted)).child(status))
            })
    }
}

impl ViewerToolbar {
    pub(super) fn query_virtual_displays(&mut self, cx: &mut Context<Self>) {
        if self.remote_virtual_display_idle()
            && remote_configuration(&self.video_state.media_controls).is_some()
        {
            self.video
                .update(cx, |video, cx| video.query_virtual_displays(cx));
        }
    }

    fn step_session_virtual_displays(&mut self, increase: bool, cx: &mut Context<Self>) {
        if !self.remote_virtual_display_idle() {
            return;
        }
        let Some(configuration) = remote_configuration(&self.video_state.media_controls)
            .map(project)
            .and_then(|state| state.configuration_step(increase, false))
        else {
            return;
        };
        let configuration = VirtualDisplayConfiguration {
            count: configuration.count,
            persistent: configuration.persistent,
            modes: Vec::new(),
        };
        self.video.update(cx, |video, cx| {
            video.configure_virtual_displays(configuration, cx)
        });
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
        let state = remote_configuration(&self.video_state.media_controls).map(project);
        let body = if let Some(state) = state {
            let idle = self.remote_virtual_display_idle();
            form::count_controls(
                Some(state.configured_count),
                idle && state.configuration_step(false, false).is_some(),
                idle && state.configuration_step(true, false).is_some(),
                control_height,
                theme::palette(window.appearance()),
                cx.listener(|view, increase: &bool, _, cx| {
                    view.step_session_virtual_displays(*increase, cx);
                    cx.stop_propagation();
                }),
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
    fn local_add_installs_and_owned_displays_can_be_removed() {
        let mut state = form::State {
            protocol_version: PROTOCOL_VERSION,
            status: "not_installed".into(),
            ..Default::default()
        };
        let added = local_configuration(&state, true).unwrap();
        assert_eq!(added.count, 1);
        assert_eq!(added.persistent, cfg!(windows));
        assert!(local_configuration(&state, false).is_none());
        state.status = "ready".into();
        state.configured_count = 1;
        state.persistent = added.persistent;
        let removed = local_configuration(&state, false).unwrap();
        assert_eq!(removed.count, 0);
        assert_eq!(removed.persistent, added.persistent);
        state.status = "external_owned".into();
        assert!(local_configuration(&state, true).is_none());
        assert!(local_configuration(&state, false).is_none());
    }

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

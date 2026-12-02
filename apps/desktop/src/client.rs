mod bitrate_controls;
mod media_controls;
mod resolution_controls;
mod session_window;
mod sharing;
mod toolbar_controls;
mod virtual_display_controls;
mod window_chrome;

use crate::{
    dashboard as ui,
    options::ViewerOptions,
    remote_video::{RemoteVideo, VideoState},
    text_field::{self, TextField},
    theme,
};
use device_management::protocol::InstanceRole;
use gpui::{
    App, AppContext, Bounds, Context, Entity, EntityInputHandler, Focusable, IntoElement,
    KeyDownEvent, MouseButton, Render, StyleRefinement, Subscription, TitlebarOptions, Window,
    WindowBounds, WindowControlArea, WindowOptions, div, point, prelude::*, px, rgb, size,
};
use librustdesk::{
    gpui_host,
    gpui_management::{self, Command, Status},
    gpui_session,
};
use native_management::{
    account::{valid_email, valid_password},
    manager::ACCOUNT_EMAIL_REQUIRED,
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

#[derive(Clone, Copy)]
enum ConnectionRequest {
    DefaultOutput,
    AllOutputs,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManagementAction {
    SignIn,
    Resume,
    Unbind,
    SetAddresses,
}

impl ManagementAction {
    fn replaces_address_draft(self) -> bool {
        matches!(self, Self::SignIn | Self::Unbind | Self::SetAddresses)
    }
}

enum Reply {
    ViewerClosed(session_window::ViewerKey, Result<(), String>),
    Outputs {
        device_id: String,
        endpoint: Option<String>,
        low_bandwidth: bool,
        result: Result<Vec<String>, String>,
    },
    Status(u64, Result<Status, String>),
    Action(ManagementAction, Result<Status, String>),
    VirtualDisplay(Result<virtual_display_controls::form::State, String>),
    Sharing(
        device_management::protocol::Binding,
        Result<Vec<String>, String>,
    ),
}

struct ManagementPanel {
    runtime: tokio::runtime::Handle,
    sender: mpsc::Sender<Reply>,
    receiver: mpsc::Receiver<Reply>,
    wake: Arc<tokio::sync::Notify>,
    server: Entity<TextField>,
    username: Entity<TextField>,
    password: Entity<TextField>,
    device_name: Entity<TextField>,
    addresses: Entity<TextField>,
    direct_address: Entity<TextField>,
    host: bool,
    host_settings_pending: bool,
    viewer: bool,
    initialized: bool,
    status: Option<Status>,
    status_pending: bool,
    manual_refresh_pending: bool,
    action_revision: u64,
    sidebar_visible: bool,
    toolbar_menu: Option<toolbar_controls::ToolbarMenu>,
    statistics: Statistics,
    status_error: Option<String>,
    action_pending: bool,
    enrollment_failed: bool,
    confirm_unbind: bool,
    show_login: bool,
    notice: String,
    video: Entity<RemoteVideo>,
    video_state: VideoState,
    viewers: HashSet<session_window::ViewerKey>,
    output_query: Option<String>,
    low_bandwidth: bool,
    bitrate: bitrate_controls::BitrateEditor,
    resolution: resolution_controls::ResolutionEditor,
    local_virtual_display: Option<virtual_display_controls::form::State>,
    local_virtual_pending: bool,
    sharing: sharing::SharingEditor,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<gpui::Task<()>>,
}

impl ManagementPanel {
    #[cfg(all(windows, feature = "native-host"))]
    fn launch_host_settings(&mut self, cx: &mut Context<Self>) {
        if self.host_settings_pending {
            return;
        }
        self.host_settings_pending = true;
        self.notice.clear();
        // UAC can dispatch native messages while it waits for approval.
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async { gpui_host::open_host_settings() })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.host_settings_pending = false;
                if let Err(error) = result {
                    view.notice = format!("无法打开被控设置：{error}");
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh(&mut self, manual: bool) {
        if !self.initialized || self.action_pending {
            return;
        }
        self.manual_refresh_pending |= manual;
        if self.status_pending {
            return;
        }
        self.status_pending = true;
        let revision = self.action_revision;
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let result = gpui_management::status()
                .await
                .map_err(|error| error.to_string());
            let _ = sender.send(Reply::Status(revision, result));
            wake.notify_one();
        });
    }

    fn can_act(&self) -> bool {
        management_actions_enabled(self.initialized, self.action_pending)
    }

    fn action(&mut self, request: Command) {
        if !self.can_act() {
            return;
        }
        self.action_pending = true;
        self.action_revision = self.action_revision.wrapping_add(1);
        let (action, notice) = match &request {
            Command::SignIn { .. } => (ManagementAction::SignIn, "正在登录…"),
            Command::Resume => (ManagementAction::Resume, "正在重新连接服务端…"),
            Command::Unbind => (ManagementAction::Unbind, "正在退出登录…"),
            Command::SetAddresses { .. } => (ManagementAction::SetAddresses, "正在保存访问地址…"),
        };
        self.confirm_unbind = false;
        self.notice = notice.into();
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let result = gpui_management::execute(request)
                .await
                .map_err(|error| error.to_string());
            let _ = sender.send(Reply::Action(action, result));
            wake.notify_one();
        });
    }

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_act() || self.status.is_none() {
            return;
        }
        let server = self.server.read(cx).value().trim().to_owned();
        let username = self.username.read(cx).value().to_owned();
        let password = self.password.read(cx).value().to_owned();
        let name = self.device_name.read(cx).value().trim().to_owned();
        if server.is_empty() || username.is_empty() || password.is_empty() || name.is_empty() {
            self.notice = "请填写服务端地址、账号、密码和设备名称。".into();
            cx.notify();
            return;
        }
        if !valid_email(&username) {
            self.notice = "账号须为小写邮箱，如 name@example.com，最多 64 个字符，仅可用小写字母、数字、@ 和点。".into();
            cx.notify();
            return;
        }
        if !valid_password(&password) {
            self.notice =
                "密码须为 12–1024 个字符，仅可用英文字母、数字和半角标点，不能有空格。".into();
            cx.notify();
            return;
        }
        let addresses = if self.host {
            match crate::host_address::parse(self.addresses.read(cx).value()) {
                Ok(addresses) => addresses,
                Err(error) => {
                    self.notice = error;
                    cx.notify();
                    return;
                }
            }
        } else {
            Vec::new()
        };
        self.password
            .update(cx, |field, cx| field.clear(window, cx));
        self.action(Command::SignIn {
            server,
            username,
            password,
            name,
            addresses,
        });
        cx.notify();
    }

    fn save_address(&mut self, cx: &mut Context<Self>) {
        if !self.host || !self.can_act() {
            return;
        }
        match crate::host_address::parse(self.addresses.read(cx).value()) {
            Ok(addresses) => self.action(Command::SetAddresses { addresses }),
            Err(error) => self.notice = error,
        }
        cx.notify();
    }

    fn current_peer_status(&self) -> Option<&Status> {
        self.status
            .as_ref()
            .filter(|status| self.status_error.is_none() && status.phase == "online")
    }

    fn connectable_status(&self) -> Option<&Status> {
        if self.host || self.viewer || self.action_pending {
            return None;
        }
        self.current_peer_status()
            .filter(|status| status.role == Some(InstanceRole::Controller))
    }

    fn connect(
        &mut self,
        device_id: String,
        endpoint: Option<String>,
        request: ConnectionRequest,
    ) -> bool {
        if self.connectable_status().is_none()
            || self.output_query.as_deref() == Some(device_id.as_str())
        {
            return false;
        }
        match request {
            ConnectionRequest::DefaultOutput if !self.has_viewer(&device_id) => {
                self.open_viewer(device_id, endpoint);
            }
            ConnectionRequest::AllOutputs if self.output_query.is_none() => {
                self.request_outputs(device_id, endpoint);
            }
            _ => return false,
        }
        true
    }

    fn connect_direct(
        &mut self,
        device_id: Option<String>,
        request: ConnectionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(status) = self.connectable_status() else {
            return;
        };
        let field = self.direct_address.read(cx);
        if field.is_composing() {
            return;
        }
        let address = field.value().trim();
        let device = match device_id {
            Some(id) => gpui_session::parse_direct_address(address).map(|_| id),
            None => gpui_session::direct_device(status, address).map(|id| id.to_string()),
        };
        match device {
            Ok(id) => {
                let address = address.to_owned();
                if self.connect(id, Some(address), request) {
                    self.notice.clear();
                    self.direct_address
                        .update(cx, |field, cx| field.clear(window, cx));
                }
            }
            Err(error) => {
                self.notice = format!("地址直连未开始：{error}");
            }
        }
        cx.notify();
    }

    fn connect_card(
        &mut self,
        id: String,
        request: ConnectionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.direct_address.read(cx).value().trim().is_empty() {
            if self.connect(id, None, request) {
                self.notice.clear();
            }
            cx.notify();
        } else {
            self.connect_direct(Some(id), request, window, cx);
        }
    }

    fn form_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.key != "enter"
            || key.modifiers.shift
            || key.modifiers.control
            || key.modifiers.alt
            || key.modifiers.platform
        {
            return;
        }
        let configured = (!self.enrollment_failed || !self.show_login)
            && self.status.as_ref().is_some_and(|status| status.configured);
        let mut fields = Vec::new();
        if self.host {
            fields.push(&self.addresses);
        } else if configured {
            fields.push(&self.direct_address);
        }
        if !configured && self.show_login {
            fields.extend([
                &self.server,
                &self.username,
                &self.password,
                &self.device_name,
            ]);
        }
        if !fields.into_iter().any(|field| {
            let field = field.read(cx);
            field.focus_handle(cx).is_focused(window) && !field.is_composing()
        }) {
            return;
        }
        if configured && self.host {
            self.save_address(cx);
        } else if configured {
            self.connect_direct(None, ConnectionRequest::DefaultOutput, window, cx);
        } else if self.show_login {
            self.sign_in(window, cx);
        }
        cx.stop_propagation();
    }

    fn populate_address_fields(
        &self,
        status: &Status,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.host {
            return;
        }
        let value = status
            .addresses
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        self.addresses.update(cx, |field, cx| {
            let range = 0..field.value().encode_utf16().count();
            field.replace_text_in_range(Some(range), &value, window, cx);
        });
    }

    fn consume_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        while let Ok(reply) = self.receiver.try_recv() {
            match reply {
                Reply::ViewerClosed(key, result) => {
                    self.viewers.remove(&key);
                    if let Err(error) = result {
                        self.notice = error;
                    }
                    changed = true;
                }
                Reply::Outputs {
                    device_id,
                    endpoint,
                    low_bandwidth,
                    result,
                } => {
                    self.output_query = None;
                    match result {
                        Ok(outputs) => {
                            self.open_outputs(device_id, endpoint, low_bandwidth, outputs)
                        }
                        Err(error) => self.notice = format!("无法读取远程屏幕。{error}"),
                    }
                    changed = true;
                }
                Reply::Sharing(binding, result) => {
                    changed |= self.finish_sharing(&binding, result);
                }
                Reply::VirtualDisplay(result) => {
                    changed = true;
                    self.local_virtual_pending = false;
                    match result {
                        Ok(state) => {
                            self.notice = state.message.clone();
                            self.local_virtual_display = Some(state);
                        }
                        Err(error) => self.notice = error,
                    }
                }
                Reply::Status(revision, result) => {
                    self.status_pending = false;
                    let manual = self.manual_refresh_pending;
                    changed |= manual;
                    self.manual_refresh_pending = false;
                    if revision != self.action_revision {
                        if manual && !self.action_pending {
                            self.refresh(true);
                        }
                        continue;
                    }
                    match result {
                        Ok(status) => {
                            if !status.configured || status.binding.is_some() {
                                self.enrollment_failed = false;
                            }
                            if self.status.is_none()
                                && self.addresses.read(cx).value().is_empty()
                                && !self.addresses.read(cx).focus_handle(cx).is_focused(window)
                            {
                                self.populate_address_fields(&status, window, cx);
                            }
                            changed |= self.status.as_ref() != Some(&status)
                                || self.status_error.is_some();
                            self.show_login = binding_panel_open(
                                self.show_login,
                                self.status.as_ref().map(|status| status.configured),
                                status.configured,
                                self.enrollment_failed,
                            );
                            self.status = Some(status);
                            self.status_error = None;
                        }
                        Err(error) => {
                            changed |= self.status_error.as_ref() != Some(&error);
                            self.status_error = Some(error);
                        }
                    }
                }
                Reply::Action(action, result) => {
                    changed = true;
                    self.action_pending = false;
                    let enrollment = action == ManagementAction::SignIn;
                    match result {
                        Ok(status) => {
                            if enrollment || !status.configured || status.binding.is_some() {
                                self.enrollment_failed = false;
                            }
                            if action.replaces_address_draft() {
                                self.populate_address_fields(&status, window, cx);
                            }
                            if enrollment {
                                self.show_login = false;
                            }
                            self.notice = if status.configured {
                                "设置已更新。"
                            } else {
                                "已退出登录。"
                            }
                            .into();
                            self.show_login = binding_panel_open(
                                self.show_login,
                                self.status.as_ref().map(|status| status.configured),
                                status.configured,
                                self.enrollment_failed,
                            );
                            self.status = Some(status);
                            self.status_error = None;
                        }
                        Err(error) => {
                            if enrollment {
                                self.enrollment_failed = true;
                                self.show_login = true;
                            }
                            self.notice = format!("操作未完成：{error}。请检查设置后重试。")
                        }
                    }
                }
            }
        }
        self.sync_sharing() || changed
    }
}

impl ManagementPanel {
    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let palette = theme::palette(window.appearance());
        let header_button = |id: &'static str, label: &str, primary, enabled| {
            let button = div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(if primary {
                    palette.accent
                } else {
                    palette.text
                }))
                .opacity(if enabled { 1. } else { 0.45 })
                .child(label.to_owned())
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .hover(|style| style.opacity(0.85))
                        .active(|style| style.opacity(0.65))
                        .focusable()
                        .tab_index(0)
                        .focus(|style| style.opacity(0.75))
                });
            button
                .min_h(px(24.))
                .h(px(24.))
                .py_0()
                .px_3()
                .text_size(px(12.))
                .line_height(px(18.))
        };
        let configured = self.status.as_ref().is_some_and(|status| status.configured);
        let idle = self.can_act();
        let online = self.current_peer_status().is_some();
        let status_text = if self.status_error.is_some() {
            "状态待同步"
        } else {
            self.status
                .as_ref()
                .map(|status| management_status(status.configured, &status.phase))
                .unwrap_or(if self.initialized {
                    "正在读取状态"
                } else {
                    "本机服务不可用"
                })
        };
        let connection_text = if configured {
            format!("管理连接 {}", if online { "已连接" } else { status_text })
        } else {
            status_text.into()
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .h(px(32.))
            .px_3()
            .line_height(px(18.))
            .child(window_chrome::traffic_lights(window.is_fullscreen()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(16.))
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .when(!cfg!(target_os = "windows"), |region| {
                        region.on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.start_window_move();
                            cx.stop_propagation();
                        })
                    }),
            )
            .child(
                div()
                    .id("window-titlebar-actions")
                    .flex()
                    .items_center()
                    .min_w_0()
                    .overflow_x_scroll()
                    .whitespace_nowrap()
                    .occlude()
                    .gap_2()
                    .when(cfg!(feature = "native-host") && !self.host, |actions| {
                        actions.child(
                            header_button(
                                "host-settings",
                                if self.host_settings_pending {
                                    "正在打开…"
                                } else {
                                    "被控设置"
                                },
                                false,
                                !self.host_settings_pending,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                #[cfg(all(windows, feature = "native-host"))]
                                view.launch_host_settings(cx);
                                #[cfg(all(not(windows), feature = "native-host"))]
                                if let Err(error) = gpui_host::open_host_settings() {
                                    view.notice = format!("无法打开被控设置：{error}");
                                    cx.notify();
                                }
                                #[cfg(not(feature = "native-host"))]
                                let _ = (view, cx);
                            })),
                        )
                    })
                    .when_some(
                        self.status
                            .as_ref()
                            .filter(|_| !self.host)
                            .and_then(|status| status.server.clone()),
                        |actions, server| {
                            actions.child(
                                header_button("access-settings", "访问设置", false, true)
                                    .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&server))),
                            )
                        },
                    )
                    .when(configured, |actions| {
                        let peers = self
                            .status
                            .as_ref()
                            .map(|status| status.peers.as_slice())
                            .unwrap_or_default();
                        let online_count = if online {
                            peers.iter().filter(|peer| peer.online).count().to_string()
                        } else {
                            "—".into()
                        };
                        actions.child(
                            div()
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .gap_4()
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .children(
                                    [
                                        (
                                            if self.host {
                                                "授权控制端"
                                            } else {
                                                "授权设备"
                                            },
                                            peers.len().to_string(),
                                        ),
                                        ("当前在线", online_count),
                                    ]
                                    .into_iter()
                                    .map(|(label, value)| {
                                        div()
                                            .flex()
                                            .items_center()
                                            .flex_shrink_0()
                                            .gap_1()
                                            .child(
                                                div().text_color(rgb(palette.muted)).child(label),
                                            )
                                            .child(
                                                div()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .child(value),
                                            )
                                    }),
                                ),
                        )
                    })
                    .child(
                        ui::badge(
                            &connection_text,
                            if online {
                                palette.success
                            } else {
                                palette.muted
                            },
                            palette.panel,
                        )
                        .h(px(24.))
                        .py_0()
                        .bg(gpui::rgba(0)),
                    )
                    .child(
                        header_button(
                            "login-menu",
                            if configured && !self.enrollment_failed {
                                if self.show_login {
                                    "收起账号信息"
                                } else {
                                    "账号信息"
                                }
                            } else if self.show_login {
                                "收起登录"
                            } else {
                                "登录"
                            },
                            true,
                            self.initialized,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            if view.initialized {
                                view.show_login = !view.show_login;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        header_button(
                            "refresh",
                            if self.manual_refresh_pending {
                                "刷新中…"
                            } else {
                                "刷新"
                            },
                            false,
                            idle && !self.manual_refresh_pending,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.refresh(true);
                            cx.notify();
                        })),
                    )
                    .when(
                        configured
                            && self.status.as_ref().is_some_and(|status| {
                                !matches!(
                                    status.phase.as_str(),
                                    "online" | "connecting" | ACCOUNT_EMAIL_REQUIRED
                                )
                            }),
                        |row| {
                            row.child(header_button("resume", "重新连接", true, idle).on_click(
                                cx.listener(|view, _, _, cx| {
                                    view.action(Command::Resume);
                                    cx.notify();
                                }),
                            ))
                        },
                    )
                    .when(configured, |row| {
                        row.child(
                            header_button(
                                "unbind",
                                if self.confirm_unbind {
                                    "确认退出并断开"
                                } else {
                                    "退出登录"
                                },
                                false,
                                idle,
                            )
                            .text_color(rgb(palette.danger))
                            .on_click(cx.listener(|view, _, _, cx| {
                                if !view.can_act() {
                                    return;
                                }
                                if view.confirm_unbind {
                                    view.action(Command::Unbind);
                                } else {
                                    view.confirm_unbind = true;
                                }
                                cx.notify();
                            })),
                        )
                    })
                    .when(
                        self.host && gpui_management::local_virtual_display_supported(),
                        |row| row.child(self.render_virtual_display_dropdown(window, cx)),
                    )
                    .when(self.confirm_unbind, |row| {
                        row.child(
                            header_button("cancel-unbind", "取消", false, true).on_click(
                                cx.listener(|view, _, _, cx| {
                                    view.confirm_unbind = false;
                                    cx.notify();
                                }),
                            ),
                        )
                    }),
            )
    }

    fn render_binding(&self, palette: theme::Palette, cx: &mut Context<Self>) -> gpui::Div {
        ui::card(palette)
            .child(ui::heading(
                if self.host {
                    "登录被控端"
                } else {
                    "登录控制端"
                },
                if self.host {
                    "使用访问此设备的账号登录，或在共享设置中授权其他账号。"
                } else {
                    "登录后可访问同账号及已共享的被控设备。"
                },
                palette,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_color(rgb(palette.muted)).child("服务端地址"))
                    .child(self.server.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_color(rgb(palette.muted)).child("邮箱"))
                    .child(self.username.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_color(rgb(palette.muted)).child("密码"))
                    .child(self.password.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_color(rgb(palette.muted)).child("设备名称"))
                    .child(self.device_name.clone()),
            )
            .child(
                div().flex().items_center().flex_wrap().gap_3().child(
                    ui::button(
                        "sign-in",
                        if self.action_pending {
                            "正在登录…"
                        } else {
                            "登录"
                        },
                        true,
                        self.can_act(),
                        palette,
                    )
                    .on_click(cx.listener(|view, _, window, cx| view.sign_in(window, cx))),
                ),
            )
    }

    fn render_addresses(&self, palette: theme::Palette, cx: &mut Context<Self>) -> gpui::Div {
        let configured = self.status.as_ref().is_some_and(|status| status.configured);
        ui::card(palette)
            .p_3()
            .w_full()
            .child(ui::heading(
                "被控地址",
                "使用逗号分隔地址，控制端按顺序尝试。留空自动上报。",
                palette,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.addresses.clone()))
                    .when(configured, |row| {
                        row.child(
                            ui::button(
                                "save-address",
                                if self.action_pending {
                                    "正在保存…"
                                } else {
                                    "保存地址"
                                },
                                false,
                                self.can_act(),
                                palette,
                            )
                            .flex_shrink_0()
                            .px_3()
                            .on_click(cx.listener(|view, _, _, cx| view.save_address(cx))),
                        )
                    }),
            )
    }

    fn render_direct_address(
        &self,
        enabled: bool,
        palette: theme::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        ui::card(palette)
            .p_3()
            .child(ui::heading(
                "IP / 域名直连",
                "输入已授权设备的地址。使用其他地址时，输入后点击对应设备的「用此地址连接」。",
                palette,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.direct_address.clone()))
                    .child(
                        ui::button("connect-direct", "直连", true, enabled, palette)
                            .flex_shrink_0()
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if enabled {
                                    view.connect_direct(
                                        None,
                                        ConnectionRequest::DefaultOutput,
                                        window,
                                        cx,
                                    );
                                }
                            })),
                    ),
            )
    }
}

impl Render for ManagementPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(window.appearance());
        let configured = self.status.as_ref().is_some_and(|status| status.configured);
        let peers = self
            .status
            .as_ref()
            .map(|status| status.peers.as_slice())
            .unwrap_or_default();
        let role_matches = self
            .status
            .as_ref()
            .and_then(|status| status.role)
            .map(|role| {
                matches!(
                    (role, self.host),
                    (InstanceRole::Controlled, true) | (InstanceRole::Controller, false)
                )
            });
        let current_peers = self.current_peer_status().is_some();
        let panel_width = f32::from(window.viewport_size().width) - 48.;
        let content_width = (panel_width - 32.).max(1.);
        let can_connect = self.connectable_status().is_some();
        let manual_address = !self.direct_address.read(cx).value().trim().is_empty();
        div()
            .id("management-panel")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_5()
            .p_4()
            .bg(rgb(palette.page))
            .text_color(rgb(palette.text))
            .text_size(px(theme::BODY_SIZE))
            .line_height(px(theme::LINE_HEIGHT))
            .on_key_down(cx.listener(Self::form_key_down))
            .when(!self.notice.is_empty(), |root| {
                root.child(
                    div()
                        .p_3()
                        .rounded_lg()
                        .bg(rgb(palette.accent_soft))
                        .child(self.notice.clone()),
                )
            })
            .when_some(self.status_error.clone(), |root, error| {
                root.child(
                    ui::card(palette)
                        .gap_2()
                        .text_color(rgb(palette.danger))
                        .child("设备状态暂不可用")
                        .child(
                            div()
                                .text_size(px(13.))
                                .child(format!("列表可能已过期，请刷新或检查本机服务。{error}")),
                        ),
                )
            })
            .when(configured && role_matches == Some(false), |root| {
                root.child(
                    ui::card(palette)
                        .text_color(rgb(palette.danger))
                        .child("当前设备的角色与登录方式不匹配。请退出后重新登录。"),
                )
            })
            .when(configured && self.show_login, |root| {
                let status = self.status.as_ref();
                root.child(
                    ui::card(palette).p_4().gap_2().child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_3()
                            .text_size(px(12.))
                            .text_color(rgb(palette.muted))
                            .child("当前账号")
                            .when_some(
                                status.and_then(|status| status.account.as_ref()),
                                |row, account| row.child(div().child(account.clone())),
                            )
                            .when_some(
                                status.and_then(|status| status.server.as_ref()),
                                |row, server| row.child(div().child(server.clone())),
                            )
                            .when_some(
                                status.and_then(|status| status.binding.as_ref()),
                                |row, binding| {
                                    row.child(
                                        div().child(format!("实例编号：{}", binding.device_id)),
                                    )
                                },
                            ),
                    ),
                )
            })
            .when(
                (!configured || self.enrollment_failed)
                    && self.show_login
                    && self.initialized
                    && self.status.is_some(),
                |root| root.child(self.render_binding(palette, cx)),
            )
            .when(
                self.host && self.initialized && self.status.is_some(),
                |root| root.child(self.render_addresses(palette, cx)),
            )
            .when(self.sharing.binding.is_some(), |root| {
                root.child(self.render_sharing(palette, cx))
            })
            .when(configured && !self.host, |root| {
                root.child(self.render_direct_address(can_connect, palette, cx))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(if self.host {
                                "允许访问的控制端"
                            } else {
                                "我的设备"
                            }),
                    )
                    .when(configured && !self.host, |row| {
                        row.flex_wrap()
                            .child(self.render_stream_profile(palette, cx))
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(palette.muted))
                            .child(format!("{} 台设备", peers.len())),
                    ),
            )
            .when(peers.is_empty(), |root| {
                let (title, description) =
                    empty_device_list_message(configured, role_matches, current_peers);
                root.child(
                    ui::card(palette)
                        .items_center()
                        .justify_center()
                        .py_8()
                        .gap_3()
                        .child(ui::monitor(palette))
                        .child(
                            div()
                                .text_size(px(17.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(div().text_color(rgb(palette.muted)).child(description))
                        .when(!configured && !self.show_login, |empty| {
                            empty.child(
                                ui::button("empty-bind", "登录", true, self.initialized, palette)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if view.initialized {
                                            view.show_login = true;
                                            cx.notify();
                                        }
                                    })),
                            )
                        }),
                )
            })
            .child(
                div()
                    .id("peers")
                    .flex_shrink_0()
                    .grid()
                    .grid_cols(ui::card_columns(content_width))
                    .gap_4()
                    .children(peers.iter().map(|peer| {
                        let id = peer.binding.device_id.to_string();
                        let opened = self.has_viewer(&id);
                        let eligible = can_connect
                            && peer.online
                            && matches!(peer.role, InstanceRole::Controlled)
                            && (manual_address || !peer.addresses.is_empty());
                        let reading_outputs = self.output_query.as_deref() == Some(id.as_str());
                        let available = eligible && !opened && !reading_outputs;
                        let address = if peer.addresses.is_empty() {
                            "等待设备上报地址".into()
                        } else {
                            peer.addresses
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join("，")
                        };
                        ui::card(palette)
                            .id(gpui::SharedString::from(id.clone()))
                            .aspect_ratio(3. / 2.)
                            .min_h(px(0.))
                            .p_3()
                            .gap_2()
                            .child(
                                div()
                                    .h(px(20.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .line_height(px(20.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_size(px(16.))
                                            .child(peer.name.clone()),
                                    )
                                    .child(
                                        ui::badge(
                                            ui::peer_status(current_peers.then_some(peer.online)),
                                            if current_peers && peer.online {
                                                palette.success
                                            } else {
                                                palette.muted
                                            },
                                            palette.page,
                                        )
                                        .h(px(20.))
                                        .py_0()
                                        .text_size(px(11.))
                                        .line_height(px(16.)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h(px(0.))
                                    .overflow_hidden()
                                    .rounded_lg()
                                    .bg(rgb(palette.page))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(ui::monitor(palette)),
                            )
                            .child(
                                div()
                                    .h(px(16.))
                                    .flex_shrink_0()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(rgb(palette.muted))
                                    .truncate()
                                    .child(address),
                            )
                            .when(!self.host, |card| {
                                card.child(
                                    div()
                                        .relative()
                                        .h(px(28.))
                                        .min_h(px(28.))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .px_3()
                                        .py_0()
                                        .text_size(px(12.))
                                        .line_height(px(18.))
                                        .child(theme::surface(
                                            rgb(if available {
                                                palette.accent_soft
                                            } else {
                                                palette.page
                                            }),
                                            None,
                                            theme::CONTROL_EXTENT,
                                        ))
                                        .text_color(rgb(if available {
                                            palette.accent
                                        } else {
                                            palette.muted
                                        }))
                                        .child(if available && manual_address {
                                            "用此地址连接"
                                        } else if available {
                                            "连接设备"
                                        } else if reading_outputs {
                                            "正在读取远程屏幕…"
                                        } else if opened {
                                            "已在窗口中打开"
                                        } else if !current_peers {
                                            "等待状态同步"
                                        } else {
                                            "暂不可连接"
                                        })
                                        .child(if available { "→" } else { "" }),
                                )
                            })
                            .when(eligible, |card| {
                                let id = id.clone();
                                card.child(
                                    ui::button(
                                        "peer-all-displays",
                                        "展开屏幕",
                                        false,
                                        self.output_query.is_none(),
                                        palette,
                                    )
                                    .min_h(px(24.))
                                    .py_0()
                                    .px_2()
                                    .text_size(px(12.))
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.connect_card(
                                                id.clone(),
                                                ConnectionRequest::AllOutputs,
                                                window,
                                                cx,
                                            );
                                            cx.stop_propagation();
                                        },
                                    )),
                                )
                            })
                            .when(available, |card| {
                                card.cursor_pointer()
                                    .focusable()
                                    .tab_index(0)
                                    .hover(|style| style.opacity(0.9))
                                    .focus(|style| style.opacity(0.75))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.connect_card(
                                            id.clone(),
                                            ConnectionRequest::DefaultOutput,
                                            window,
                                            cx,
                                        );
                                    }))
                            })
                    })),
            )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Statistics {
    Off,
    Compact,
    Detailed,
}

impl Statistics {
    fn label(self) -> &'static str {
        match self {
            Self::Off => "统计：关闭",
            Self::Compact => "统计：简洁",
            Self::Detailed => "统计：详细",
        }
    }
    fn next(self) -> Self {
        match self {
            Self::Off => Self::Compact,
            Self::Compact => Self::Detailed,
            Self::Detailed => Self::Off,
        }
    }
}

fn session_statistics(state: &VideoState, mode: Statistics) -> String {
    if mode == Statistics::Off {
        return String::new();
    }
    let quality = &state.quality;
    let mut details = Vec::new();
    if let Some(protocol) = &state.transport {
        details.push(protocol.clone());
    }
    if mode == Statistics::Detailed {
        details.push(format!(
            "屏幕 {} · 目标 {} FPS",
            state.current_monitor + 1,
            state.target_fps.value()
        ));
    }
    if let Some(fps) = quality.received_fps {
        details.push(format!("接收 {fps} FPS"));
    }
    if let Some(fps) = quality.submitted_fps {
        details.push(format!("提交 {fps} FPS"));
    }
    if mode == Statistics::Detailed {
        if let Some(fps) = quality.decoded_fps {
            details.push(format!("解码 {fps} FPS"));
        }
        if let (Some(p50), Some(p95)) = (quality.decode_p50_ms, quality.decode_p95_ms) {
            details.push(format!("解码 p50/p95 {p50:.1}/{p95:.1} ms"));
        }
        if let Some(p95) = quality.ui_queue_p95_ms {
            details.push(format!("UI排队 p95 {p95:.1} ms"));
        }
        if let Some(dropped) = quality.mailbox_dropped {
            details.push(format!("丢弃 {dropped} 帧"));
        }
        if let Some(codec) = &quality.codec {
            details.push(format!("编码 {codec}"));
        }
    }
    if let Some(rate) = &quality.receive_rate {
        let mbps = rate
            .trim()
            .strip_suffix("kB/s")
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 0.);
        details.push(
            mbps.map(|value| format!("接收 {:.2} Mbps", value * 1024. * 8. / 1_000_000.))
                .unwrap_or_else(|| format!("接收吞吐 {rate}")),
        );
    }
    if let Some(kbps) = quality.target_bitrate_kbps {
        details.push(format!("编码目标 {kbps} kbps"));
    }
    if let Some(delay) = quality.round_trip_ms {
        details.push(format!("网络往返 {delay} ms"));
    }
    details.join(" · ")
}

struct ManagementMenu {
    management: Entity<ManagementPanel>,
    _subscription: Subscription,
}

impl Render for ManagementMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (remote_visible, expanded) = {
            let management = self.management.read(cx);
            (management.viewer, management.sidebar_visible)
        };
        let content = self.management.update(cx, |view, cx| {
            if remote_visible {
                view.render_session_toolbar(window, cx)
            } else {
                view.render_menu(window, cx)
            }
        });
        let palette = theme::palette(window.appearance());
        let fullscreen = window.is_fullscreen();
        div()
            .id("management-menu")
            .w_full()
            .flex_shrink_0()
            .when(remote_visible, |menu| {
                menu.relative()
                    .occlude()
                    .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                    .when(fullscreen && expanded, |menu| {
                        menu.p_3()
                            .max_h(px((f32::from(window.viewport_size().height) - 24.).max(1.)))
                            .overflow_y_scroll()
                            .child(theme::surface(
                                rgb(palette.panel),
                                Some(rgb(palette.border)),
                                theme::PANEL_EXTENT,
                            ))
                    })
            })
            .child(content)
    }
}

impl ManagementPanel {
    fn render_session_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let palette = theme::palette(window.appearance());
        let fullscreen = window.is_fullscreen();
        let compact = |button: gpui::Stateful<gpui::Div>| {
            button.when(!fullscreen, |button| {
                button
                    .min_h(px(28.))
                    .h(px(28.))
                    .py_0()
                    .px_2()
                    .text_size(px(12.))
                    .line_height(px(18.))
            })
        };
        let toggle = ui::button(
            "session-toolbar-toggle",
            if self.sidebar_visible { "⌃" } else { "⋯" },
            !self.sidebar_visible,
            true,
            palette,
        )
        .map(compact)
        .flex_shrink_0()
        .when(fullscreen, |button| button.w_full())
        .on_click(cx.listener(|view, _, _, cx| {
            view.sidebar_visible = !view.sidebar_visible;
            view.toolbar_menu = None;
            cx.stop_propagation();
            cx.notify();
        }));
        let toolbar = div()
            .flex()
            .flex_col()
            .gap_3()
            .when(!fullscreen, |toolbar| {
                toolbar.flex_row().items_center().gap_2()
            })
            .when(fullscreen, |toolbar| toolbar.child(toggle));
        if fullscreen && !self.sidebar_visible {
            return toolbar;
        }
        let state = &self.video_state;
        let summary = session_statistics(state, self.statistics);
        let status = if state.notice.is_empty() {
            summary
        } else if summary.is_empty() {
            state.notice.clone()
        } else {
            format!("{} · {summary}", state.notice)
        };
        toolbar
            .when(fullscreen, |toolbar| {
                toolbar.child(
                    div()
                        .flex()
                        .h(px(28.))
                        .child(window_chrome::traffic_lights(window.is_fullscreen()))
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .window_control_area(WindowControlArea::Drag)
                                .when(!cfg!(target_os = "windows"), |region| {
                                    region.on_mouse_down(MouseButton::Left, |_, window, cx| {
                                        window.start_window_move();
                                        cx.stop_propagation();
                                    })
                                }),
                        ),
                )
            })
            .child(self.render_display_dropdown(window, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .when(fullscreen, |row| row.flex_wrap())
                    .gap_2()
                    .child(self.render_resolution_dropdown(window, cx))
                    .child(self.render_fps_dropdown(window, cx))
                    .child(self.render_bitrate_dropdown(window, cx))
                    .child(self.render_virtual_display_dropdown(window, cx))
                    .child(
                        ui::button(
                            "session-statistics",
                            self.statistics.label(),
                            false,
                            true,
                            palette,
                        )
                        .map(compact)
                        .flex_shrink_0()
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.statistics = view.statistics.next();
                            cx.notify();
                        })),
                    )
                    .child(
                        ui::button(
                            "session-fullscreen",
                            if window.is_fullscreen() {
                                "退出全屏"
                            } else {
                                "全屏"
                            },
                            false,
                            state.connected,
                            palette,
                        )
                        .map(compact)
                        .flex_shrink_0()
                        .on_click(cx.listener(|view, _, window, cx| {
                            if view.video_state.connected {
                                view.video.read(cx).focus_handle(cx).focus(window, cx);
                                window.toggle_fullscreen();
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        ui::button(
                            "session-disconnect",
                            if state.connecting {
                                "取消连接"
                            } else {
                                "断开连接"
                            },
                            false,
                            true,
                            palette,
                        )
                        .text_color(rgb(palette.danger))
                        .map(compact)
                        .flex_shrink_0()
                        .on_click(|_, window, _| window.remove_window()),
                    ),
            )
            .map(|toolbar| {
                let statistics = div()
                    .id("session-statistics-text")
                    .text_size(px(12.))
                    .text_color(rgb(palette.muted))
                    .when(!fullscreen, |text| text.line_height(px(16.)).truncate())
                    .child(status);
                if fullscreen {
                    toolbar.child(statistics)
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .h(px(32.))
                                .px_3()
                                .child(window_chrome::traffic_lights(false))
                                .child(
                                    div()
                                        .w(px(32.))
                                        .h_full()
                                        .flex_shrink_0()
                                        .window_control_area(WindowControlArea::Drag)
                                        .when(!cfg!(target_os = "windows"), |region| {
                                            region.on_mouse_down(
                                                MouseButton::Left,
                                                |_, window, cx| {
                                                    window.start_window_move();
                                                    cx.stop_propagation();
                                                },
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .id("session-menu-actions")
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_x_scroll()
                                        .whitespace_nowrap()
                                        .child(toolbar),
                                ),
                        )
                        .child(div().px_3().child(statistics))
                }
            })
    }
}

struct Client {
    management: Entity<ManagementPanel>,
    menu: Entity<ManagementMenu>,
    video: Entity<RemoteVideo>,
    _subscription: Subscription,
}

impl Client {
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let viewer = self.management.read(cx).viewer;
        if viewer && self.video.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        let key = &event.keystroke;
        if key.key == "tab"
            && !key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.platform
        {
            if key.modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            cx.stop_propagation();
        } else if key.key.eq_ignore_ascii_case("r")
            && key.modifiers.control
            && !key.modifiers.shift
            && !key.modifiers.alt
            && !key.modifiers.platform
            && !viewer
        {
            self.management.update(cx, |view, cx| {
                view.refresh(true);
                cx.notify();
            });
            cx.stop_propagation();
        }
    }
}

impl Render for Client {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(window.appearance());
        // Cached views require a definite viewport; panel content scrolls within it.
        let settings_width = if self.management.read(cx).sidebar_visible {
            (f32::from(window.viewport_size().width) - 24.).clamp(1., 680.)
        } else {
            44.
        };
        let settings_left =
            ((f32::from(window.viewport_size().width) - settings_width) / 2.).max(0.);
        let remote_visible = self.management.read(cx).viewer;
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(palette.page))
            .text_color(rgb(palette.text))
            .font_family(theme::FONT_FAMILY)
            .on_key_down(cx.listener(Self::key_down))
            .text_size(px(theme::BODY_SIZE))
            .line_height(px(theme::LINE_HEIGHT))
            .when(!remote_visible || !window.is_fullscreen(), |root| {
                root.child(self.menu.clone())
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .when(!remote_visible, |row| row.px_6().pt_1().pb_1())
                    .when(!remote_visible, |row| {
                        row.child(
                            div().h_full().flex_shrink_0().w_full().child(
                                self.management
                                    .clone()
                                    .cached(StyleRefinement::default().size_full()),
                            ),
                        )
                    })
                    .when(remote_visible, |root| {
                        root.child(
                            div()
                                .flex_1()
                                .h_full()
                                .min_w(px(0.0))
                                .child(self.video.clone()),
                        )
                        .when(window.is_fullscreen(), |root| {
                            root.child(
                                div()
                                    .absolute()
                                    .top_3()
                                    .left(px(settings_left))
                                    .w(px(settings_width))
                                    .child(self.menu.clone()),
                            )
                        })
                    }),
            )
            .when(
                cfg!(target_os = "linux")
                    && window.is_resizable()
                    && !window.is_fullscreen()
                    && !window.is_maximized()
                    && matches!(
                        window.window_decorations(),
                        gpui::Decorations::Client { .. }
                    ),
                |root| root.child(window_chrome::resize_handles()),
            )
    }
}

pub fn run(
    runtime: &tokio::runtime::Runtime,
    host: bool,
    viewer: Option<ViewerOptions>,
) -> Result<(), Box<dyn std::error::Error>> {
    let viewer_mode = viewer.is_some();
    let initialization = if viewer_mode {
        runtime
            .block_on(gpui_host::initialize_viewer())
            .map_err(std::io::Error::other)?;
        Ok(())
    } else {
        gpui_host::initialize(host)
    };
    let initialized = initialization.is_ok();
    let initial_notice = initialization.err().unwrap_or_default();
    let startup_error = Arc::new(Mutex::new(None::<String>));
    let app_error = startup_error.clone();
    let handle = runtime.handle().clone();
    gpui::application().run(move |cx: &mut App| {
        #[cfg(not(target_os = "android"))]
        if let Err(error) = cx.text_system().add_fonts(theme::embedded_fonts()) {
            *app_error.lock().unwrap() =
                Some(format!("Could not load Maple client fonts: {error}"));
            cx.quit();
            return;
        }
        text_field::init(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let title = if host {
            "Handy Desk · 被控设置".into()
        } else if let Some(viewer) = &viewer {
            viewer.output.as_ref().map_or_else(
                || "Handy Desk · 远程会话".into(),
                |output| format!("Handy Desk · {output}"),
            )
        } else {
            "Handy Desk".into()
        };
        let (window_bounds, window_min_size) = if viewer_mode {
            (None, size(px(360.), px(320.)))
        } else {
            let work_area = cx
                .primary_display()
                .map(|display| display.visible_bounds())
                .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), size(px(1024.), px(768.))));
            let (initial, minimum) = crate::window_layout::window_sizes(
                [
                    f32::from(work_area.size.width),
                    f32::from(work_area.size.height),
                ],
                host,
            );
            let bounds = Bounds::new(
                point(
                    work_area.center().x - px(initial[0] / 2.),
                    work_area.center().y - px(initial[1] / 2.),
                ),
                size(px(initial[0]), px(initial[1])),
            );
            (
                Some(WindowBounds::Windowed(bounds)),
                size(px(minimum[0]), px(minimum[1])),
            )
        };
        let result = cx.open_window(
            WindowOptions {
                window_bounds,
                window_min_size: Some(window_min_size),
                is_resizable: true,
                app_owns_titlebar_drag: cfg!(target_os = "macos"),
                window_decorations: cfg!(target_os = "linux")
                    .then_some(gpui::WindowDecorations::Client),
                titlebar: Some(TitlebarOptions {
                    appears_transparent: true,
                    traffic_light_position: cfg!(target_os = "macos")
                        .then_some(point(px(16.), px(9.))),
                    title: Some(title.into()),
                }),
                ..Default::default()
            },
            |window, cx| {
                window
                    .observe_window_appearance(|window, _| window.refresh())
                    .detach();
                let video = cx.new(|cx| RemoteVideo::new(handle.clone(), window, cx));
                let video_state = video.read(cx).state();
                let management = cx.new(|cx| {
                    let (sender, receiver) = mpsc::channel();
                    let direct_address =
                        cx.new(|cx| TextField::new("IP 或域名，可带端口", false, cx));
                    let video_observer = cx.subscribe_in(
                        &video,
                        window,
                        |view: &mut ManagementPanel, _, state: &VideoState, window, cx| {
                            if view.video_state.connected
                                && !state.connected
                                && window.is_fullscreen()
                            {
                                window.toggle_fullscreen();
                            }
                            view.sync_bitrate_editor(state, cx);
                            view.video_state = state.clone();
                            cx.notify();
                        },
                    );
                    let address_observer = cx.observe(&direct_address, |_, _, cx| cx.notify());
                    let wake = Arc::new(tokio::sync::Notify::new());
                    let ui_wake = wake.clone();
                    let mut tasks = Vec::new();
                    if !viewer_mode {
                        tasks.push(cx.spawn_in(window, async move |view, cx| {
                            loop {
                                ui_wake.notified().await;
                                if view
                                    .update_in(cx, |view: &mut ManagementPanel, window, cx| {
                                        if view.consume_updates(window, cx) {
                                            cx.notify();
                                        }
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }));
                        tasks.push(cx.spawn(async move |view, cx| {
                            loop {
                                if view
                                    .update(cx, |view: &mut ManagementPanel, _| {
                                        view.refresh(false);
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                                cx.background_executor().timer(Duration::from_secs(2)).await;
                            }
                        }));
                    }
                    ManagementPanel {
                        runtime: handle,
                        sender,
                        receiver,
                        wake,
                        server: cx
                            .new(|cx| TextField::new("服务端地址（本机可用 HTTP）", false, cx)),
                        username: cx.new(|cx| TextField::credential("邮箱", false, cx)),
                        password: cx.new(|cx| TextField::credential("密码", true, cx)),
                        device_name: cx.new(|cx| TextField::new("这个设备显示的名称", false, cx)),
                        addresses: cx.new(|cx| {
                            TextField::new("192.168.1.10, host.example.com:21118", false, cx)
                        }),
                        direct_address,
                        host,
                        host_settings_pending: false,
                        viewer: viewer_mode,
                        initialized,
                        status: None,
                        status_pending: false,
                        manual_refresh_pending: false,
                        action_revision: 0,
                        sidebar_visible: false,
                        toolbar_menu: None,
                        statistics: Statistics::Compact,
                        status_error: None,
                        action_pending: false,
                        enrollment_failed: false,
                        confirm_unbind: false,
                        show_login: true,
                        notice: initial_notice,
                        video: video.clone(),
                        video_state,
                        viewers: HashSet::new(),
                        output_query: None,
                        low_bandwidth: false,
                        bitrate: bitrate_controls::BitrateEditor::new(cx),
                        resolution: resolution_controls::ResolutionEditor::new(cx),
                        local_virtual_display: None,
                        local_virtual_pending: false,
                        sharing: sharing::SharingEditor::new(cx),
                        _subscriptions: vec![video_observer, address_observer],
                        _tasks: tasks,
                    }
                });
                let menu = cx.new(|cx| ManagementMenu {
                    _subscription: cx.observe(&management, |_, _, cx| cx.notify()),
                    management: management.clone(),
                });
                if let Some(viewer) = viewer {
                    video.update(cx, |video, cx| {
                        video.connect(viewer, window, cx);
                    });
                }
                cx.new(|cx| Client {
                    menu,
                    _subscription: cx.observe(&management, |_, _, cx| cx.notify()),
                    management,
                    video,
                })
            },
        );
        if let Err(error) = result {
            *app_error.lock().unwrap() = Some(format!("GPUI window failed: {error}"));
            cx.quit();
        }
        cx.activate(true);
    });
    if let Some(error) = startup_error.lock().unwrap().take() {
        #[cfg(all(windows, feature = "native-host"))]
        if host {
            gpui_host::log_host_settings_startup_error(&error);
        }
        return Err(error.into());
    }
    Ok(())
}

fn binding_panel_open(
    current: bool,
    previous: Option<bool>,
    configured: bool,
    enrollment_failed: bool,
) -> bool {
    if enrollment_failed || previous == Some(configured) {
        current
    } else {
        !configured
    }
}

fn management_actions_enabled(initialized: bool, action_pending: bool) -> bool {
    initialized && !action_pending
}

fn empty_device_list_message(
    configured: bool,
    role_matches: Option<bool>,
    current_peers: bool,
) -> (&'static str, &'static str) {
    if !configured {
        ("登录后查看设备", "获准连接的设备会显示在这里。")
    } else if role_matches == Some(false) {
        ("需要检查设备角色", "请确认当前设备以正确的角色登录。")
    } else if !current_peers {
        ("等待设备状态同步", "连接管理端后即可获取最新授权列表。")
    } else {
        (
            "暂无授权设备",
            "同账号在线设备及其他账号共享的设备会显示在这里。",
        )
    }
}

fn management_status(configured: bool, phase: &str) -> &'static str {
    if !configured {
        return "尚未登录";
    }
    match phase {
        "online" => "已连接服务端",
        "connecting" => "正在连接服务端…",
        ACCOUNT_EMAIL_REQUIRED => "请退出旧账号，再用邮箱登录。",
        "revoked" => "设备授权已撤销，请联系管理员或重新登录。",
        "error" => "服务端连接失败，请检查网络并重新连接。",
        _ => "服务端未连接，可尝试重新连接。",
    }
}

#[cfg(test)]
mod tests {
    use super::{ACCOUNT_EMAIL_REQUIRED, management_actions_enabled, management_status};

    #[test]
    fn compact_and_detailed_statistics_preserve_metric_meanings() {
        let mut state = crate::remote_video::VideoState {
            connecting: false,
            connected: true,
            target_fps: librustdesk::gpui_session::TargetFps::FPS_60,
            monitors: vec![],
            current_monitor: 0,
            switching_monitor: false,
            media_controls: Default::default(),
            pending_media: None,
            virtual_display_pending: false,
            notice: String::new(),
            transport: Some("TCP+UDP".into()),
            quality: librustdesk::gpui_session::SessionQuality {
                received_fps: Some(60),
                submitted_fps: Some(58),
                decoded_fps: Some(59),
                decode_p50_ms: Some(1.0),
                decode_p95_ms: Some(2.0),
                ui_queue_p95_ms: Some(3.0),
                mailbox_dropped: Some(4),
                codec: Some("VP9".into()),
                receive_rate: Some("1250.00kB/s".into()),
                round_trip_ms: Some(12),
                target_bitrate_kbps: Some(8000),
            },
        };
        let compact = super::session_statistics(&state, super::Statistics::Compact);
        assert!(compact.starts_with("TCP+UDP · "));
        assert!(compact.contains("接收 60 FPS") && compact.contains("提交 58 FPS"));
        assert!(compact.contains("10.24 Mbps") && compact.contains("12 ms"));
        let detailed = super::session_statistics(&state, super::Statistics::Detailed);
        for label in [
            "解码 59 FPS",
            "p50/p95 1.0/2.0 ms",
            "UI排队 p95 3.0 ms",
            "丢弃 4 帧",
            "VP9",
        ] {
            assert!(detailed.contains(label), "{label}");
        }
        assert!(super::session_statistics(&state, super::Statistics::Off).is_empty());

        state.transport = Some("Sunshine / Moonlight".into());
        state.quality = librustdesk::gpui_session::SessionQuality {
            target_bitrate_kbps: Some(6000),
            receive_rate: Some("125.00kB/s".into()),
            ..Default::default()
        };
        assert_eq!(
            super::session_statistics(&state, super::Statistics::Compact),
            "Sunshine / Moonlight · 接收 1.02 Mbps · 编码目标 6000 kbps"
        );
    }
    #[test]
    fn binding_panel_collapses_after_binding_and_preserves_manual_expansion() {
        assert!(!super::binding_panel_open(true, None, true, false));
        assert!(!super::binding_panel_open(true, Some(false), true, false));
        assert!(super::binding_panel_open(true, Some(true), true, false));
        assert!(!super::binding_panel_open(false, Some(true), true, false));
        assert!(super::binding_panel_open(false, Some(true), false, false));
        assert!(super::binding_panel_open(true, Some(false), false, false));
        assert!(super::binding_panel_open(true, Some(false), true, true));
        assert!(!super::binding_panel_open(false, Some(true), true, true));
    }

    #[test]
    fn reconnect_preserves_the_host_address_draft() {
        use super::ManagementAction::{Resume, SetAddresses, SignIn, Unbind};

        assert!(!Resume.replaces_address_draft());
        for action in [SignIn, SetAddresses, Unbind] {
            assert!(action.replaces_address_draft());
        }
    }

    #[test]
    fn only_user_actions_block_management_buttons() {
        assert!(management_actions_enabled(true, false));
        assert!(!management_actions_enabled(true, true));
        assert!(!management_actions_enabled(false, false));
    }

    #[test]
    fn fresh_login_waits_for_role_before_reporting_a_mismatch() {
        for (configured, role_matches, current_peers, title) in [
            (false, None, false, "登录后查看设备"),
            (true, None, false, "等待设备状态同步"),
            (true, Some(false), true, "需要检查设备角色"),
            (true, Some(true), true, "暂无授权设备"),
        ] {
            assert_eq!(
                super::empty_device_list_message(configured, role_matches, current_peers).0,
                title,
            );
        }
    }

    #[test]
    fn binding_status_offers_recovery_instead_of_internal_phase_names() {
        assert_eq!(management_status(false, "offline"), "尚未登录");
        assert!(management_status(true, "revoked").contains("授权已撤销"));
        assert!(management_status(true, "error").contains("重新连接"));
        assert!(management_status(true, ACCOUNT_EMAIL_REQUIRED).contains("邮箱"));
        assert!(management_status(true, "unexpected").contains("重新连接"));
    }
}

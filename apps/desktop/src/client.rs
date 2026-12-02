mod bitrate_controls;
mod host_settings;
mod media_controls;
mod remote_virtual_display;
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
    App, AppContext, Bounds, Context, Entity, EventEmitter, Focusable, IntoElement, KeyDownEvent,
    MouseButton, Render, StyleRefinement, Subscription, TitlebarOptions, Window, WindowBounds,
    WindowControlArea, WindowOptions, div, point, prelude::*, px, rgb, size,
};
use librustdesk::{
    gpui_host,
    gpui_management::{self, Command, HostManagement, Status},
    gpui_session,
};
use native_management::{
    account::{valid_email, valid_password},
    manager::ACCOUNT_EMAIL_REQUIRED,
};
use std::{
    collections::HashSet,
    future::Future,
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
    EnableHost,
    Resume,
    Unbind,
    SetAddresses,
}

impl ManagementAction {
    fn replaces_address_draft(self) -> bool {
        matches!(self, Self::EnableHost | Self::SetAddresses)
    }
}

enum Reply {
    HostOpened(Result<HostManagement, String>),
    ListenPort {
        saved: bool,
        result: Result<u16, String>,
    },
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
    RemoteVirtualDisplay(Result<virtual_display_controls::form::State, String>),
    Sharing(
        device_management::protocol::Binding,
        Result<Vec<String>, String>,
    ),
}

#[derive(Clone)]
enum ManagementConnection {
    Controller,
    Host(HostManagement),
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
    direct_address: Entity<TextField>,
    host: Option<host_settings::HostSettings>,
    management_connection: Option<ManagementConnection>,
    viewer: bool,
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
    remote_virtual_display: Option<remote_virtual_display::Editor>,
    sharing: sharing::SharingEditor,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<gpui::Task<()>>,
}

#[derive(Clone, Copy)]
enum ManagementPage {
    Controller,
    Host,
}

impl EventEmitter<ManagementPage> for ManagementPanel {}

impl ManagementPanel {
    fn open_host_management(&mut self) {
        if !self.needs_host_management() || self.status_pending || self.action_pending {
            return;
        }
        self.management_connection = None;
        self.status_pending = true;
        self.manual_refresh_pending = true;
        self.status_error = None;
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let result = gpui_management::open_host_management().await;
            let _ = sender.send(Reply::HostOpened(result.map_err(|error| error.to_string())));
            wake.notify_one();
        });
    }

    fn refresh(&mut self, manual: bool) {
        if self.action_pending {
            return;
        }
        if refresh_can_open_host_management(manual, self.status_pending)
            && self.needs_host_management()
        {
            self.open_host_management();
            return;
        }
        if self.host_settings_locked() {
            return;
        }
        let Some(connection) = self.management_connection.clone() else {
            return;
        };
        self.manual_refresh_pending |= manual;
        if self.status_pending {
            return;
        }
        self.status_pending = true;
        let revision = self.action_revision;
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let result = match connection {
                ManagementConnection::Host(host) => host.status().await,
                ManagementConnection::Controller => gpui_management::status().await,
            };
            let _ = sender.send(Reply::Status(
                revision,
                result.map_err(|error| error.to_string()),
            ));
            wake.notify_one();
        });
    }

    fn initialized(&self) -> bool {
        self.management_connection.is_some() && !self.host_settings_locked()
    }

    fn host_settings_locked(&self) -> bool {
        cfg!(windows) && self.needs_host_management()
    }

    fn needs_host_management(&self) -> bool {
        self.host.is_some()
            && match &self.management_connection {
                Some(ManagementConnection::Host(host)) => host.is_closed(),
                _ => true,
            }
    }

    fn host_management(&self) -> Option<HostManagement> {
        match &self.management_connection {
            Some(ManagementConnection::Host(host)) => Some(host.clone()),
            _ => None,
        }
    }

    fn can_act(&self) -> bool {
        management_actions_enabled(self.initialized(), self.action_pending)
    }

    fn action(&mut self, request: Command) {
        let Some(connection) = self.management_connection.clone() else {
            return;
        };
        let action = match &request {
            Command::SignIn { .. } => ManagementAction::SignIn,
            Command::Resume => ManagementAction::Resume,
            Command::Unbind => ManagementAction::Unbind,
            Command::SetAddresses { .. } => ManagementAction::SetAddresses,
        };
        self.run_management_action(action, async move {
            match connection {
                ManagementConnection::Host(host) => host.execute(request).await,
                ManagementConnection::Controller => gpui_management::execute(request).await,
            }
            .map_err(|error| error.to_string())
        });
    }

    fn run_management_action(
        &mut self,
        action: ManagementAction,
        request: impl Future<Output = Result<Status, String>> + Send + 'static,
    ) {
        if self.action_pending {
            return;
        }
        self.action_pending = true;
        self.action_revision = self.action_revision.wrapping_add(1);
        self.confirm_unbind = false;
        self.notice = match action {
            ManagementAction::SignIn => "正在登录…",
            ManagementAction::EnableHost => "正在启用被控…",
            ManagementAction::Resume => "正在重新连接服务端…",
            ManagementAction::Unbind if self.host.is_some() => "正在停用被控…",
            ManagementAction::Unbind => "正在退出登录…",
            ManagementAction::SetAddresses => "正在保存访问地址…",
        }
        .into();
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let _ = sender.send(Reply::Action(action, request.await));
            wake.notify_one();
        });
    }

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.is_some() || !self.can_act() || self.status.is_none() {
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
        self.password
            .update(cx, |field, cx| field.clear(window, cx));
        self.action(Command::SignIn {
            server,
            username,
            password,
            name,
            addresses: Vec::new(),
        });
        cx.notify();
    }

    fn current_peer_status(&self) -> Option<&Status> {
        self.status
            .as_ref()
            .filter(|status| self.status_error.is_none() && status.phase == "online")
    }

    fn connectable_status(&self) -> Option<&Status> {
        if self.host.is_some() || self.viewer || self.action_pending {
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
            || self.remote_virtual_display_pending(&device_id)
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
        let focused = |field: &Entity<TextField>| {
            let field = field.read(cx);
            field.focus_handle(cx).is_focused(window) && !field.is_composing()
        };
        if let Some(host) = &self.host {
            if focused(&host.port) {
                self.save_host_port(cx);
            } else if focused(&host.addresses) {
                self.apply_host_addresses(cx);
            } else {
                return;
            }
            cx.stop_propagation();
            return;
        }
        let mut fields = Vec::new();
        if configured {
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
        if !fields.into_iter().any(focused) {
            return;
        }
        if configured {
            self.connect_direct(None, ConnectionRequest::DefaultOutput, window, cx);
        } else if self.show_login {
            self.sign_in(window, cx);
        }
        cx.stop_propagation();
    }

    fn consume_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        while let Ok(reply) = self.receiver.try_recv() {
            match reply {
                Reply::HostOpened(result) => {
                    self.status_pending = false;
                    self.manual_refresh_pending = false;
                    match result {
                        Ok(host) => {
                            self.management_connection = Some(ManagementConnection::Host(host));
                            self.refresh(true);
                            self.request_host_port(None);
                        }
                        Err(error) => {
                            self.status_error = Some(error);
                        }
                    }
                    changed = true;
                }
                Reply::ListenPort { saved, result } => {
                    self.finish_host_port(saved, result, window, cx);
                    changed = true;
                }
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
                Reply::RemoteVirtualDisplay(result) => {
                    self.finish_remote_virtual_display(result);
                    changed = true;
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
                                && let Some(host) = &self.host
                            {
                                let field = host.addresses.read(cx);
                                if field.value().is_empty()
                                    && !field.focus_handle(cx).is_focused(window)
                                {
                                    host.populate_addresses(&status, window, cx);
                                }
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
                            if action.replaces_address_draft()
                                && let Some(host) = &self.host
                            {
                                host.populate_addresses(&status, window, cx);
                            }
                            if enrollment {
                                self.show_login = false;
                            }
                            self.notice = match action {
                                ManagementAction::EnableHost => "已启用被控。",
                                ManagementAction::Unbind if self.host.is_some() => "已停用被控。",
                                ManagementAction::Unbind => "已退出登录。",
                                _ => "设置已更新。",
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
        let host_locked = self.host_settings_locked();
        let configured =
            !host_locked && self.status.as_ref().is_some_and(|status| status.configured);
        let idle = self.can_act();
        let online = !host_locked && self.current_peer_status().is_some();
        let opening_host = self.host.is_some() && !self.initialized() && self.status_pending;
        let status_text = if opening_host && host_locked {
            "等待管理员确认"
        } else if opening_host {
            "正在打开被控设置"
        } else if self.status_error.is_some() {
            "状态待同步"
        } else if host_locked {
            "需管理员确认"
        } else if self.host.is_some()
            && self
                .status
                .as_ref()
                .is_some_and(|status| !status.configured)
        {
            "被控未启用"
        } else {
            self.status
                .as_ref()
                .map(|status| management_status(status.configured, &status.phase))
                .unwrap_or(if self.initialized() {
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
                    .when(cfg!(feature = "native-host"), |actions| {
                        let (id, label, page) = if self.host.is_some() {
                            (
                                "controller-settings",
                                "返回控制端",
                                ManagementPage::Controller,
                            )
                        } else {
                            ("host-settings", "被控设置", ManagementPage::Host)
                        };
                        actions.child(
                            header_button(id, label, false, true)
                                .on_click(cx.listener(move |_, _, _, cx| cx.emit(page))),
                        )
                    })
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
                                            if self.host.is_some() {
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
                    .when(self.host.is_none() || configured, |row| {
                        row.child(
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
                                self.initialized(),
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                if view.initialized() {
                                    view.show_login = !view.show_login;
                                    cx.notify();
                                }
                            })),
                        )
                    })
                    .when(!host_locked, |row| {
                        row.child(
                            header_button(
                                "refresh",
                                if opening_host {
                                    "正在打开…"
                                } else if self.manual_refresh_pending {
                                    "刷新中…"
                                } else if self.host.is_some() && !self.initialized() {
                                    "重试"
                                } else {
                                    "刷新"
                                },
                                false,
                                (idle || self.host.is_some())
                                    && !self.manual_refresh_pending
                                    && !self.action_pending,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh(true);
                                cx.notify();
                            })),
                        )
                    })
                    .when(
                        configured
                            && self.status.as_ref().is_some_and(|status| {
                                (self.host.is_none() || !host_settings::needs_activation(status))
                                    && !matches!(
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
                                match (self.host.is_some(), self.confirm_unbind) {
                                    (true, true) => "确认停用被控",
                                    (true, false) => "停用被控",
                                    (false, true) => "确认退出并断开",
                                    (false, false) => "退出登录",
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
                        self.host.is_some() && gpui_management::local_virtual_display_supported(),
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
        compact_form_card(palette)
            .child(
                div()
                    .text_size(px(theme::BODY_SIZE))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("登录"),
            )
            .children(
                [
                    ("服务端地址", &self.server),
                    ("邮箱", &self.username),
                    ("密码", &self.password),
                    ("设备名称", &self.device_name),
                ]
                .into_iter()
                .map(|(label, field)| {
                    compact_form_row(label).child(div().flex_1().min_w_0().child(field.clone()))
                }),
            )
            .child(
                div().flex().justify_end().child(
                    compact_form_button(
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
                    (role, self.host.is_some()),
                    (InstanceRole::Controlled, true) | (InstanceRole::Controller, false)
                )
            });
        let current_peers = self.current_peer_status().is_some();
        let panel_width = f32::from(window.viewport_size().width) - 48.;
        let content_width = (panel_width - 32.).max(1.);
        let can_connect = self.connectable_status().is_some();
        let manual_address = !self.direct_address.read(cx).value().trim().is_empty();
        let mut panel = div()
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
                let (title, detail) = if self.host.is_some() {
                    ("被控服务暂不可用", error)
                } else {
                    (
                        "设备状态暂不可用",
                        format!("列表可能已过期，请刷新或检查本机服务。{error}"),
                    )
                };
                root.child(
                    ui::card(palette)
                        .gap_2()
                        .text_color(rgb(palette.danger))
                        .child(title)
                        .child(div().text_size(px(13.)).child(detail)),
                )
            });
        let show_sign_in = self.show_login && self.initialized() && self.status.is_some();
        if let Some(host) = &self.host {
            if self.host_settings_locked() {
                return panel.child(self.render_locked_host_settings(palette, cx));
            }
            if !self.initialized() {
                return panel;
            }
            panel = panel.child(self.render_host_settings(host, configured, palette, cx));
            if !configured {
                return panel;
            }
        } else if !configured && show_sign_in {
            return panel.child(self.render_binding(palette, cx));
        }
        panel
            .when(configured && role_matches == Some(false), |root| {
                root.child(ui::card(palette).text_color(rgb(palette.danger)).child(
                    if self.host.is_some() {
                        "被控端的角色与绑定不匹配。请停用被控后重新启用。"
                    } else {
                        "当前设备的角色与登录方式不匹配。请退出后重新登录。"
                    },
                ))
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
                self.host.is_none() && self.enrollment_failed && show_sign_in,
                |root| root.child(self.render_binding(palette, cx)),
            )
            .when(self.sharing.binding.is_some(), |root| {
                root.child(self.render_sharing(palette, cx))
            })
            .when(configured && self.host.is_none(), |root| {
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
                            .child(if self.host.is_some() {
                                "允许访问的控制端"
                            } else {
                                "我的设备"
                            }),
                    )
                    .when(configured && self.host.is_none(), |row| {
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
                                ui::button("empty-bind", "登录", true, self.initialized(), palette)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if view.initialized() {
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
                        let setting_displays = self.remote_virtual_display_pending(&id);
                        let available =
                            eligible && !opened && !reading_outputs && !setting_displays;
                        let virtual_display = eligible
                            .then(|| self.render_remote_virtual_display(&id, palette, cx))
                            .flatten();
                        let editing_displays = virtual_display.is_some();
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
                            .when(!editing_displays, |card| card.aspect_ratio(3. / 2.))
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
                            .when(!editing_displays, |card| {
                                card.child(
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
                            })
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
                            .when(self.host.is_none(), |card| {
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
                                let virtual_display_action =
                                    self.render_remote_virtual_display_action(&id, palette, cx);
                                let can_open_outputs =
                                    self.output_query.is_none() && !setting_displays;
                                card.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            ui::button(
                                                "peer-all-displays",
                                                "展开屏幕",
                                                false,
                                                can_open_outputs,
                                                palette,
                                            )
                                            .flex_1()
                                            .min_h(px(24.))
                                            .py_0()
                                            .px_2()
                                            .text_size(px(12.))
                                            .on_click(
                                                cx.listener(move |view, _, window, cx| {
                                                    view.connect_card(
                                                        id.clone(),
                                                        ConnectionRequest::AllOutputs,
                                                        window,
                                                        cx,
                                                    );
                                                    cx.stop_propagation();
                                                }),
                                            ),
                                        )
                                        .child(virtual_display_action.flex_1()),
                                )
                            })
                            .when_some(virtual_display, |card, editor| card.child(editor))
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

struct ManagementView {
    management: Entity<ManagementPanel>,
    menu: Entity<ManagementMenu>,
    _subscriptions: [Subscription; 2],
}

impl ManagementView {
    fn new(
        runtime: tokio::runtime::Handle,
        video: &Entity<RemoteVideo>,
        host_controller: Option<Entity<ManagementPanel>>,
        viewer_mode: bool,
        initialization: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Client>,
    ) -> Self {
        let video_state = video.read(cx).state();
        let initialized = initialization.is_ok() && host_controller.is_none();
        let initial_notice = initialization.err().unwrap_or_default();
        let management = cx.new(|cx| {
            let (sender, receiver) = mpsc::channel();
            let direct_address = cx.new(|cx| TextField::new("IP 或域名，可带端口", false, cx));
            let video_observer = cx.subscribe_in(
                video,
                window,
                |view: &mut ManagementPanel, _, state: &VideoState, window, cx| {
                    if view.video_state.connected && !state.connected && window.is_fullscreen() {
                        window.toggle_fullscreen();
                    }
                    view.sync_bitrate_editor(state, cx);
                    view.video_state = state.clone();
                    cx.notify();
                },
            );
            let address_observer = cx.observe(&direct_address, |_, _, cx| cx.notify());
            let mut subscriptions = vec![video_observer, address_observer];
            let host = host_controller.map(|controller| {
                subscriptions.push(cx.observe(&controller, |_, _, cx| cx.notify()));
                host_settings::HostSettings::new(controller, cx)
            });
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
                runtime,
                sender,
                receiver,
                wake,
                server: cx.new(|cx| {
                    TextField::new("https://server.example.com", false, cx).with_compact_size()
                }),
                username: cx.new(|cx| {
                    TextField::credential("name@example.com", false, cx).with_compact_size()
                }),
                password: cx.new(|cx| TextField::credential("", true, cx).with_compact_size()),
                device_name: cx.new(|cx| TextField::new("", false, cx).with_compact_size()),
                direct_address,
                host,
                viewer: viewer_mode,
                management_connection: initialized.then_some(ManagementConnection::Controller),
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
                remote_virtual_display: None,
                sharing: sharing::SharingEditor::new(cx),
                _subscriptions: subscriptions,
                _tasks: tasks,
            }
        });
        let menu = cx.new(|cx| ManagementMenu {
            _subscription: cx.observe(&management, |_, _, cx| cx.notify()),
            management: management.clone(),
        });
        let subscription = cx.observe(&management, |client, management, cx| {
            if client.active_view().management == management {
                cx.notify();
            }
        });
        let navigation = cx.subscribe_in(&management, window, |client, _, page, window, cx| {
            client.show_page(*page, window, cx);
        });
        Self {
            management,
            menu,
            _subscriptions: [subscription, navigation],
        }
    }
}

struct Client {
    controller: ManagementView,
    host: Option<ManagementView>,
    page: ManagementPage,
    video: Entity<RemoteVideo>,
}

impl Client {
    fn active_view(&self) -> &ManagementView {
        match (self.page, &self.host) {
            (ManagementPage::Host, Some(host)) => host,
            _ => &self.controller,
        }
    }

    fn show_page(&mut self, page: ManagementPage, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(page, ManagementPage::Host) && self.host.is_none() {
            let runtime = self.controller.management.read(cx).runtime.clone();
            let host = ManagementView::new(
                runtime,
                &self.video,
                Some(self.controller.management.clone()),
                false,
                Ok(()),
                window,
                cx,
            );
            host.management.update(cx, |view, _| view.refresh(true));
            self.host = Some(host);
        }
        self.page = page;
        window.blur(cx);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let management = &self.active_view().management;
        let viewer = management.read(cx).viewer;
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
            management.update(cx, |view, cx| {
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
        let view = self.active_view();
        // Cached views require a definite viewport; panel content scrolls within it.
        let settings_width = if view.management.read(cx).sidebar_visible {
            (f32::from(window.viewport_size().width) - 24.).clamp(1., 680.)
        } else {
            44.
        };
        let settings_left =
            ((f32::from(window.viewport_size().width) - settings_width) / 2.).max(0.);
        let remote_visible = view.management.read(cx).viewer;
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
                root.child(view.menu.clone())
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
                                view.management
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
                                    .child(view.menu.clone()),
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
    start_on_host_page: bool,
    viewer: Option<ViewerOptions>,
) -> Result<(), Box<dyn std::error::Error>> {
    let viewer_mode = viewer.is_some();
    let initialization = if viewer_mode {
        runtime
            .block_on(gpui_host::initialize_viewer())
            .map_err(std::io::Error::other)?;
        Ok(())
    } else {
        gpui_host::initialize(false)
    };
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
        let title = if let Some(viewer) = &viewer {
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
            let (initial, minimum) = crate::window_layout::window_sizes([
                f32::from(work_area.size.width),
                f32::from(work_area.size.height),
            ]);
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
                let client = cx.new(|cx| {
                    let controller = ManagementView::new(
                        handle,
                        &video,
                        None,
                        viewer_mode,
                        initialization,
                        window,
                        cx,
                    );
                    let mut client = Client {
                        controller,
                        host: None,
                        page: ManagementPage::Controller,
                        video: video.clone(),
                    };
                    if start_on_host_page {
                        client.show_page(ManagementPage::Host, window, cx);
                    }
                    client
                });
                if let Some(viewer) = viewer {
                    video.update(cx, |video, cx| {
                        video.connect(viewer, window, cx);
                    });
                }
                client
            },
        );
        if let Err(error) = result {
            *app_error.lock().unwrap() = Some(format!("GPUI window failed: {error}"));
            cx.quit();
        }
        cx.activate(true);
    });
    if let Some(error) = startup_error.lock().unwrap().take() {
        return Err(error.into());
    }
    Ok(())
}

fn compact_form_card(palette: theme::Palette) -> gpui::Div {
    ui::card(palette)
        .max_w(px(460.))
        .p_3()
        .gap_2()
        .text_size(px(theme::COMPACT_BODY_SIZE))
        .line_height(px(theme::COMPACT_LINE_HEIGHT))
}

fn compact_form_row(label: &'static str) -> gpui::Div {
    div().flex().items_center().gap_2().child(
        div()
            .w(px(80.))
            .flex_shrink_0()
            .whitespace_nowrap()
            .child(label),
    )
}

fn compact_form_button(
    id: &'static str,
    label: &str,
    primary: bool,
    enabled: bool,
    palette: theme::Palette,
) -> gpui::Stateful<gpui::Div> {
    ui::button(id, label, primary, enabled, palette)
        .min_h(px(theme::COMPACT_CONTROL_HEIGHT))
        .px_2()
        .py_0()
        .text_size(px(theme::COMPACT_BODY_SIZE))
        .whitespace_nowrap()
        .flex_shrink_0()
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

fn refresh_can_open_host_management(manual: bool, status_pending: bool) -> bool {
    !cfg!(windows) && manual && !status_pending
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
    fn only_enabling_host_or_saving_addresses_replaces_the_host_draft() {
        use super::ManagementAction::{EnableHost, Resume, SetAddresses, SignIn, Unbind};

        for action in [EnableHost, SetAddresses] {
            assert!(action.replaces_address_draft());
        }
        for action in [SignIn, Resume, Unbind] {
            assert!(!action.replaces_address_draft());
        }
    }

    #[test]
    fn only_user_actions_block_management_buttons() {
        assert!(management_actions_enabled(true, false));
        assert!(!management_actions_enabled(true, true));
        assert!(!management_actions_enabled(false, false));
    }

    #[test]
    fn host_page_entry_and_refresh_only_start_background_management_on_unix() {
        assert_eq!(
            super::refresh_can_open_host_management(true, false),
            !cfg!(windows)
        );
        assert!(!super::refresh_can_open_host_management(false, false));
        assert!(!super::refresh_can_open_host_management(true, true));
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

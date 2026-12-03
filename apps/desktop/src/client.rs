mod bitrate_controls;
mod device_list;
pub(crate) mod error_text;
mod host_settings;
mod media_controls;
mod remote_virtual_display;
mod resolution_controls;
mod session_window;
mod sharing;
mod toolbar_controls;
mod viewer_toolbar;
mod virtual_display_controls;
mod window_chrome;

use crate::{
    dashboard as ui,
    options::ViewerOptions,
    remote_video::RemoteVideo,
    text_field::{self, TextField},
    theme,
};
use device_management::protocol::InstanceRole;
use error_text::Operation;
use gpui::{
    AnyView, App, AppContext, Bounds, Context, Entity, Focusable, IntoElement, KeyDownEvent,
    MouseButton, Render, Subscription, TitlebarOptions, Window, WindowBounds, WindowControlArea,
    WindowOptions, div, point, prelude::*, px, rgb, size,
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
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;
use viewer_toolbar::ViewerToolbar;

const CONTENT_ROW_GAP: f32 = 8.;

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
    sender: mpsc::UnboundedSender<Reply>,
    server: Entity<TextField>,
    username: Entity<TextField>,
    password: Entity<TextField>,
    device_name: Entity<TextField>,
    direct_address: Entity<TextField>,
    host: Option<host_settings::HostSettings>,
    local_device: Option<Entity<ManagementPanel>>,
    management_connection: Option<ManagementConnection>,
    status: Option<Status>,
    status_pending: bool,
    manual_refresh_pending: bool,
    action_revision: u64,
    status_error: Option<String>,
    action_pending: bool,
    enrollment_failed: bool,
    confirm_unbind: bool,
    show_login: bool,
    notice: String,
    viewers: HashSet<session_window::ViewerKey>,
    output_query: Option<String>,
    local_virtual_display: Option<virtual_display_controls::form::State>,
    local_virtual_pending: bool,
    remote_virtual_display: Option<remote_virtual_display::Editor>,
    sharing: sharing::SharingEditor,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<gpui::Task<()>>,
}

impl ManagementPanel {
    fn spawn_reply(&self, request: impl Future<Output = Reply> + Send + 'static) {
        let sender = self.sender.clone();
        self.runtime.spawn(async move {
            let _ = sender.send(request.await);
        });
    }

    fn open_host_management(&mut self) {
        if !self.needs_host_management()
            || self.status_pending
            || self.action_pending
            || self.local_virtual_pending
        {
            return;
        }
        self.management_connection = None;
        self.status_pending = true;
        self.manual_refresh_pending = true;
        self.status_error = None;
        self.spawn_reply(async {
            let result = gpui_management::open_host_management().await;
            Reply::HostOpened(result.map_err(|error| error.to_string()))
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
        self.spawn_reply(async move {
            let result = match connection {
                ManagementConnection::Host(host) => host.status().await,
                ManagementConnection::Controller => gpui_management::status().await,
            };
            Reply::Status(revision, result.map_err(|error| error.to_string()))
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
        self.initialized() && !self.action_pending
    }

    fn confirm_or_unbind(&mut self, cx: &mut Context<Self>) {
        if !self.can_act() {
            return;
        }
        if self.confirm_unbind {
            self.action(Command::Unbind);
        } else {
            self.confirm_unbind = true;
        }
        cx.notify();
    }

    fn cancel_unbind(&mut self, cx: &mut Context<Self>) {
        self.confirm_unbind = false;
        cx.notify();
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
        self.spawn_reply(async move { Reply::Action(action, request.await) });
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
        if self.host.is_some() || self.action_pending {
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
                self.notice = error_text::text(Operation::Connect, error);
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
        if configured && focused(&self.direct_address) {
            self.connect_direct(None, ConnectionRequest::DefaultOutput, window, cx);
        } else if !configured
            && self.show_login
            && [
                &self.server,
                &self.username,
                &self.password,
                &self.device_name,
            ]
            .into_iter()
            .any(focused)
        {
            self.sign_in(window, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn accept_status(
        &mut self,
        status: Status,
        action: Option<ManagementAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let signed_in = action == Some(ManagementAction::SignIn);
        if signed_in || !status.configured || status.binding.is_some() {
            self.enrollment_failed = false;
        }
        if let Some(host) = &self.host {
            let update_addresses = if let Some(action) = action {
                action.replaces_address_draft()
            } else {
                let field = host.addresses.read(cx);
                self.status.is_none()
                    && field.value().is_empty()
                    && !field.focus_handle(cx).is_focused(window)
            };
            if update_addresses {
                host.populate_addresses(&status, window, cx);
            }
        }
        let changed = self.status.as_ref() != Some(&status) || self.status_error.is_some();
        self.show_login = binding_panel_open(
            self.show_login && !signed_in,
            self.status.as_ref().map(|status| status.configured),
            status.configured,
            self.enrollment_failed,
        );
        self.status = Some(status);
        self.status_error = None;
        changed
    }

    fn consume_updates(
        &mut self,
        replies: impl IntoIterator<Item = Reply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut changed = false;
        for reply in replies {
            match reply {
                Reply::HostOpened(result) => {
                    self.status_pending = false;
                    self.manual_refresh_pending = false;
                    match result {
                        Ok(host) => {
                            self.management_connection = Some(ManagementConnection::Host(host));
                            self.refresh(true);
                            self.request_host_port(None);
                            self.query_local_virtual_displays();
                        }
                        Err(error) => {
                            self.status_error = Some(error_text::text(Operation::OpenHost, error));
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
                        self.notice = error_text::text(Operation::OpenViewer, error);
                    }
                    changed = true;
                }
                Reply::Outputs {
                    device_id,
                    endpoint,
                    result,
                } => {
                    self.output_query = None;
                    match result {
                        Ok(outputs) => self.open_outputs(device_id, endpoint, outputs),
                        Err(error) => self.notice = error_text::text(Operation::ReadOutputs, error),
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
                            self.local_virtual_display = Some(state);
                        }
                        Err(error) => {
                            self.notice = error_text::text(Operation::VirtualDisplay, error)
                        }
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
                            changed |= self.accept_status(status, None, window, cx);
                        }
                        Err(error) => {
                            let error = error_text::text(Operation::Refresh, error);
                            changed |= self.status_error.as_ref() != Some(&error);
                            self.status_error = Some(error);
                        }
                    }
                }
                Reply::Action(action, result) => {
                    changed = true;
                    self.action_pending = false;
                    match result {
                        Ok(status) => {
                            self.accept_status(status, Some(action), window, cx);
                            self.notice = match action {
                                ManagementAction::EnableHost => "已启用被控。",
                                ManagementAction::Unbind if self.host.is_some() => "已停用被控。",
                                ManagementAction::Unbind => "已退出登录。",
                                _ => "设置已更新。",
                            }
                            .into();
                        }
                        Err(error) => {
                            if action == ManagementAction::SignIn {
                                self.enrollment_failed = true;
                                self.show_login = true;
                            }
                            let operation = match action {
                                ManagementAction::SignIn => Operation::SignIn,
                                ManagementAction::EnableHost => Operation::ActivateHost,
                                ManagementAction::Resume => Operation::Reconnect,
                                ManagementAction::Unbind if self.host.is_some() => {
                                    Operation::DisableHost
                                }
                                ManagementAction::Unbind => Operation::SignOut,
                                ManagementAction::SetAddresses => Operation::SaveAddress,
                            };
                            self.notice = error_text::text(operation, error);
                        }
                    }
                }
            }
        }
        self.sync_sharing() || changed
    }
}

impl ManagementPanel {
    fn render_menu(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let palette = theme::palette(window.appearance());
        div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(36.))
            .px_3()
            .child(window_chrome::traffic_lights(window.is_fullscreen()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .px_1()
                    .window_control_area(WindowControlArea::Drag)
                    .when(!cfg!(target_os = "windows"), |region| {
                        region.on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.start_window_move();
                            cx.stop_propagation();
                        })
                    })
                    .child(
                        div()
                            .truncate()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Handy Desk"),
                    ),
            )
            .child(
                compact_form_button("login-menu", "账号", false, self.initialized(), palette)
                    .on_click(cx.listener(|view, _, _, cx| {
                        if view.initialized() {
                            view.show_login = !view.show_login;
                            cx.notify();
                        }
                    })),
            )
            .child(
                compact_form_button(
                    "refresh",
                    "刷新",
                    false,
                    self.can_act() && !self.manual_refresh_pending,
                    palette,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.refresh(true);
                    cx.notify();
                })),
            )
    }

    fn render_account_status(&self, palette: theme::Palette) -> gpui::Div {
        let text = match &self.status {
            _ if self.manual_refresh_pending => "正在刷新设备",
            _ if self.status_error.is_some() => "设备状态待同步",
            Some(status) => management_status(status.configured, &status.phase),
            None if self.initialized() => "正在读取账号",
            None => "本机服务不可用",
        };
        div()
            .flex()
            .items_center()
            .gap(px(CONTENT_ROW_GAP))
            .flex_wrap()
            .child(ui::badge(
                text,
                if self.current_peer_status().is_some() {
                    palette.success
                } else {
                    palette.muted
                },
                palette.panel,
            ))
            .when_some(
                self.status
                    .as_ref()
                    .and_then(|status| status.account.as_ref()),
                |row, account| {
                    row.child(div().text_color(rgb(palette.muted)).child(account.clone()))
                },
            )
    }

    fn render_account_details(
        &self,
        status: &Status,
        palette: theme::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let idle = self.can_act();
        content_form(palette)
            .when_some(status.server.as_ref(), |card, server| {
                card.child(div().text_color(rgb(palette.muted)).child(server.clone()))
            })
            .when_some(status.binding.as_ref(), |card, binding| {
                card.child(
                    div()
                        .text_color(rgb(palette.muted))
                        .child(format!("设备 ID {}", binding.device_id)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(CONTENT_ROW_GAP))
                    .when(
                        !matches!(
                            status.phase.as_str(),
                            "online" | "connecting" | ACCOUNT_EMAIL_REQUIRED
                        ),
                        |row| {
                            row.child(
                                content_button("resume", "重连", true, idle, palette).on_click(
                                    cx.listener(|view, _, _, cx| {
                                        view.action(Command::Resume);
                                        cx.notify();
                                    }),
                                ),
                            )
                        },
                    )
                    .child(
                        content_button(
                            "sign-out",
                            if self.confirm_unbind {
                                "确认退出"
                            } else {
                                "退出登录"
                            },
                            false,
                            idle,
                            palette,
                        )
                        .text_color(rgb(palette.danger))
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.confirm_or_unbind(cx);
                        })),
                    )
                    .when(self.confirm_unbind, |row| {
                        row.child(
                            content_button("cancel-sign-out", "取消", false, true, palette)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.cancel_unbind(cx);
                                })),
                        )
                    }),
            )
    }

    fn render_binding(&self, palette: theme::Palette, cx: &mut Context<Self>) -> gpui::Div {
        content_form(palette)
            .max_w(px(460.))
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
                    content_button(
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
        content_form(palette).max_w(px(460.)).child(
            compact_form_row("IP / 域名")
                .child(div().flex_1().min_w_0().child(self.direct_address.clone()))
                .child(
                    content_button("connect-direct", "直连", true, enabled, palette).on_click(
                        cx.listener(move |view, _, window, cx| {
                            if enabled {
                                view.connect_direct(
                                    None,
                                    ConnectionRequest::DefaultOutput,
                                    window,
                                    cx,
                                );
                            }
                        }),
                    ),
                ),
        )
    }
}

impl Render for ManagementPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(window.appearance());
        if let Some(host) = &self.host {
            return self.render_local_host(host, palette, cx);
        }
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
            .map(|role| role == InstanceRole::Controller);
        let current_peers = self.current_peer_status().is_some();
        let can_connect = self.connectable_status().is_some();
        let manual_address = !self.direct_address.read(cx).value().trim().is_empty();
        let mut panel = div()
            .id("management-panel")
            .role(gpui::Role::Group)
            .aria_label("设备")
            .accessibility_id("dashboard-devices")
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(CONTENT_ROW_GAP))
            .bg(rgb(palette.page))
            .text_color(rgb(palette.text))
            .text_size(px(theme::BODY_SIZE))
            .line_height(px(theme::LINE_HEIGHT))
            .on_key_down(cx.listener(Self::form_key_down))
            .child(self.render_account_status(palette))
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
                        .p_3()
                        .gap(px(CONTENT_ROW_GAP))
                        .text_color(rgb(palette.danger))
                        .child("设备列表暂不可用")
                        .child(div().text_size(px(13.)).child(error)),
                )
            });
        let show_sign_in = self.show_login && self.initialized() && self.status.is_some();
        if !configured && show_sign_in {
            panel = panel.child(self.render_binding(palette, cx));
        }
        panel
            .when(configured && role_matches == Some(false), |root| {
                root.child(
                    ui::card(palette)
                        .text_color(rgb(palette.danger))
                        .child("当前账号绑定无法用于连接设备。请退出后重新登录。"),
                )
            })
            .when_some(
                self.status
                    .as_ref()
                    .filter(|status| status.configured && self.show_login),
                |root, status| root.child(self.render_account_details(status, palette, cx)),
            )
            .when(
                configured && self.enrollment_failed && show_sign_in,
                |root| root.child(self.render_binding(palette, cx)),
            )
            .when(configured, |root| {
                root.child(self.render_direct_address(can_connect, palette, cx))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(CONTENT_ROW_GAP))
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("设备"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(palette.muted))
                            .child(format!(
                                "{} 台",
                                peers.len() + usize::from(self.local_device.is_some())
                            )),
                    ),
            )
            .when_some(self.local_device.clone(), |root, host| root.child(host))
            .when(peers.is_empty() && (configured || !show_sign_in), |root| {
                let (title, description) =
                    empty_device_list_message(configured, role_matches, current_peers);
                root.child(
                    ui::card(palette)
                        .p_3()
                        .gap(px(CONTENT_ROW_GAP))
                        .child(
                            div()
                                .text_size(px(17.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(div().text_color(rgb(palette.muted)).child(description))
                        .when(!configured && !show_sign_in, |empty| {
                            empty.child(
                                content_button(
                                    "empty-bind",
                                    "登录",
                                    true,
                                    self.initialized(),
                                    palette,
                                )
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        if view.initialized() {
                                            view.show_login = true;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                        }),
                )
            })
            .children(peers.iter().map(|peer| {
                self.render_remote_device(
                    peer,
                    current_peers,
                    can_connect,
                    manual_address,
                    palette,
                    cx,
                )
            }))
    }
}

struct ManagementMenu {
    management: Entity<ManagementPanel>,
    _subscription: Subscription,
}

impl Render for ManagementMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("management-menu")
            .role(gpui::Role::Group)
            .aria_label("工具栏")
            .accessibility_id("desktop-toolbar")
            .w_full()
            .flex_shrink_0()
            .child(
                self.management
                    .update(cx, |view, cx| view.render_menu(window, cx)),
            )
    }
}

fn new_management_panel(
    runtime: tokio::runtime::Handle,
    host_controller: Option<Entity<ManagementPanel>>,
    initialization: Result<(), String>,
    window: &mut Window,
    cx: &mut Context<Client>,
) -> Entity<ManagementPanel> {
    let initialized = initialization.is_ok() && host_controller.is_none();
    let initial_notice = initialization.err().map_or_else(String::new, |error| {
        error_text::text(Operation::Refresh, error)
    });
    cx.new(|cx| {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let direct_address =
            cx.new(|cx| TextField::new("IP 或域名，可带端口", false, cx).with_compact_size());
        let address_observer = cx.observe(&direct_address, |_, _, cx| cx.notify());
        let mut subscriptions = vec![address_observer];
        let host = host_controller.map(|controller| {
            subscriptions.push(cx.observe(&controller, |_, _, cx| cx.notify()));
            host_settings::HostSettings::new(controller.downgrade(), cx)
        });
        let tasks = vec![
            cx.spawn_in(window, async move |view, cx| {
                while let Some(reply) = receiver.recv().await {
                    if view
                        .update_in(cx, |view: &mut ManagementPanel, window, cx| {
                            let replies = std::iter::once(reply)
                                .chain(std::iter::from_fn(|| receiver.try_recv().ok()));
                            if view.consume_updates(replies, window, cx) {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }),
            cx.spawn(async move |view, cx| {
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
            }),
        ];
        ManagementPanel {
            runtime,
            sender,
            server: cx.new(|cx| {
                TextField::new("https://server.example.com", false, cx).with_compact_size()
            }),
            username: cx
                .new(|cx| TextField::credential("name@example.com", false, cx).with_compact_size()),
            password: cx.new(|cx| TextField::credential("", true, cx).with_compact_size()),
            device_name: cx.new(|cx| TextField::new("", false, cx).with_compact_size()),
            direct_address,
            host,
            local_device: None,
            management_connection: initialized.then_some(ManagementConnection::Controller),
            status: None,
            status_pending: false,
            manual_refresh_pending: false,
            action_revision: 0,
            status_error: None,
            action_pending: false,
            enrollment_failed: false,
            confirm_unbind: false,
            show_login: true,
            notice: initial_notice,
            viewers: HashSet::new(),
            output_query: None,
            local_virtual_display: None,
            local_virtual_pending: false,
            remote_virtual_display: None,
            sharing: sharing::SharingEditor::new(cx),
            _subscriptions: subscriptions,
            _tasks: tasks,
        }
    })
}

enum WindowBody {
    Dashboard {
        management: Entity<ManagementPanel>,
    },
    Viewer {
        video: Entity<RemoteVideo>,
        toolbar: Entity<ViewerToolbar>,
        _subscription: Subscription,
    },
}

struct Client {
    body: WindowBody,
    menu: AnyView,
}

impl Client {
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let WindowBody::Viewer { video, .. } = &self.body
            && video.read(cx).focus_handle(cx).is_focused(window)
        {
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
            && let WindowBody::Dashboard { management, .. } = &self.body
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
        let remote_visible = matches!(self.body, WindowBody::Viewer { .. });
        let viewport_width = f32::from(window.viewport_size().width);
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
            .child(div().relative().flex().flex_1().min_h(px(0.0)).map(|row| {
                match &self.body {
                    WindowBody::Dashboard { management } => row.child(
                        div()
                            .id("desktop-dashboard")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .overflow_y_scroll()
                            .px_4()
                            .pt_2()
                            .pb_4()
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(960.))
                                    .flex_shrink_0()
                                    .child(management.clone()),
                            ),
                    ),
                    WindowBody::Viewer { video, toolbar, .. } => {
                        let settings_width = if toolbar.read(cx).sidebar_visible {
                            (viewport_width - 24.).clamp(1., 680.)
                        } else {
                            44.
                        };
                        let settings_left = ((viewport_width - settings_width) / 2.).max(0.);
                        row.child(div().flex_1().h_full().min_w(px(0.0)).child(video.clone()))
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
                    }
                }
            }))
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
                let video = viewer
                    .as_ref()
                    .map(|_| cx.new(|cx| RemoteVideo::new(handle.clone(), window, cx)));
                let client = cx.new(|cx| {
                    if let Some(video) = &video {
                        let toolbar = cx.new(|cx| ViewerToolbar::new(video.clone(), window, cx));
                        let subscription = cx.observe(&toolbar, |_, _, cx| cx.notify());
                        return Client {
                            menu: toolbar.clone().into(),
                            body: WindowBody::Viewer {
                                video: video.clone(),
                                toolbar,
                                _subscription: subscription,
                            },
                        };
                    }
                    let management =
                        new_management_panel(handle.clone(), None, initialization, window, cx);
                    if cfg!(feature = "native-host") {
                        let host = new_management_panel(
                            handle,
                            Some(management.clone()),
                            Ok(()),
                            window,
                            cx,
                        );
                        host.update(cx, |view, _| {
                            if !cfg!(windows) {
                                view.refresh(true);
                            }
                            view.query_local_virtual_displays();
                        });
                        management.update(cx, |view, _| view.local_device = Some(host));
                    }
                    let menu = cx.new(|cx| ManagementMenu {
                        _subscription: cx.observe(&management, |_, _, cx| cx.notify()),
                        management: management.clone(),
                    });
                    Client {
                        body: WindowBody::Dashboard { management },
                        menu: menu.into(),
                    }
                });
                if let Some((viewer, video)) = viewer.zip(video) {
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

fn content_form(palette: theme::Palette) -> gpui::Div {
    ui::card(palette)
        .p_3()
        .gap(px(CONTENT_ROW_GAP))
        .text_size(px(theme::COMPACT_BODY_SIZE))
        .line_height(px(theme::COMPACT_LINE_HEIGHT))
}

fn compact_form_row(label: &'static str) -> gpui::Div {
    div().flex().items_center().gap(px(CONTENT_ROW_GAP)).child(
        div()
            .w(px(80.))
            .flex_shrink_0()
            .whitespace_nowrap()
            .child(label),
    )
}

fn compact_form_button(
    id: impl Into<gpui::ElementId>,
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

fn content_button(
    id: impl Into<gpui::ElementId>,
    label: &str,
    primary: bool,
    enabled: bool,
    palette: theme::Palette,
) -> gpui::Stateful<gpui::Div> {
    compact_form_button(id, label, primary, enabled, palette)
        .h(px(theme::COMPACT_CONTROL_HEIGHT))
        .line_height(px(theme::COMPACT_LINE_HEIGHT))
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
    use super::{ACCOUNT_EMAIL_REQUIRED, management_status};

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

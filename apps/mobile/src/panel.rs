use xscc_native_ui::dashboard as ui;

use crate::{
    management::{self, Command, Event},
    text_field::TextField,
    theme,
};
use device_management::protocol::InstanceRole;
use gpui::{
    AppContext, AppLifecyclePhase, Context, Entity, IntoElement, Render, Subscription, Window, div,
    prelude::*, px, rgb,
};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
};
use xscc_native_management::{
    account::{valid_email, valid_password},
    enrollment::ServerOrigin,
    manager::{ACCOUNT_EMAIL_REQUIRED, Status},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnbindConfirmation {
    Remote,
    Local,
}

pub struct Panel {
    commands: tokio::sync::mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    lifecycle: tokio::sync::watch::Sender<bool>,
    server: Entity<TextField>,
    username: Entity<TextField>,
    password: Entity<TextField>,
    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "mobile-session"
    ))]
    direct_address: Entity<TextField>,
    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "mobile-session"
    ))]
    _direct_updates: Subscription,
    status: Option<Status>,
    initialized: bool,
    active: bool,
    busy: bool,
    sign_in_failed: bool,
    confirm_unbind: Option<UnbindConfirmation>,
    binding_expanded: bool,
    session_visible: bool,
    notice: String,
    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "mobile-session"
    ))]
    session: Entity<crate::session_view::SessionView>,
    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "mobile-session"
    ))]
    _session_events: Subscription,
    _updates: gpui::Task<()>,
    _lifecycle: Subscription,
}

impl Panel {
    pub fn new(
        directory: Result<PathBuf, String>,
        runtime: tokio::runtime::Handle,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(target_os = "android")]
        let active =
            _window.is_window_active() && _window.visibility() == gpui::WindowVisibility::Visible;
        #[cfg(not(target_os = "android"))]
        let active = true;
        let (commands, receiver) = tokio::sync::mpsc::channel(1);
        let (lifecycle_sender, lifecycle_receiver) = tokio::sync::watch::channel(active);
        let (events, incoming) = mpsc::channel();
        let wake = Arc::new(tokio::sync::Notify::new());
        runtime.spawn(management::run(
            directory,
            receiver,
            lifecycle_receiver,
            events,
            wake.clone(),
        ));
        let updates = cx.spawn_in(_window, async move |view, cx| {
            loop {
                wake.notified().await;
                if view
                    .update_in(cx, |view: &mut Self, window, cx| {
                        view.consume(window, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let view = cx.entity().downgrade();
        let lifecycle = cx.on_app_lifecycle(move |phase, cx| {
            // The observer is owned by the view; a disappearing view needs no update.
            let _ = view.update(cx, |view, cx| {
                match phase {
                    AppLifecyclePhase::Background | AppLifecyclePhase::Disconnected => {
                        view.active = false;
                        view.confirm_unbind = None;
                        view.session_visible = false;
                        if let Some(status) = &mut view.status {
                            status.peers.clear();
                        }
                        view.lifecycle.send_replace(false);
                    }
                    AppLifecyclePhase::Active => {
                        view.active = true;
                        view.lifecycle.send_replace(true);
                    }
                    _ => {}
                }
                cx.notify();
            });
        });
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "mobile-session"
        ))]
        let session =
            cx.new(|cx| crate::session_view::SessionView::new(runtime.clone(), _window, cx));
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "mobile-session"
        ))]
        let session_events = cx.subscribe_in(&session, _window, |view, _, event, _, cx| {
            match event {
                crate::session_view::SessionUiEvent::BackToDevices => view.session_visible = false,
            }
            cx.notify();
        });
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "mobile-session"
        ))]
        let direct_address = cx.new(|cx| TextField::new("IP 或域名（端口可选）", false, cx));
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "mobile-session"
        ))]
        let direct_updates = cx.observe(&direct_address, |_, _, cx| cx.notify());
        Self {
            commands,
            events: incoming,
            lifecycle: lifecycle_sender,
            server: cx.new(|cx| TextField::new("服务端地址", false, cx)),
            username: cx.new(|cx| TextField::credential("邮箱", false, cx)),
            password: cx.new(|cx| TextField::credential("密码", true, cx)),
            #[cfg(all(
                any(target_os = "ios", target_os = "android"),
                feature = "mobile-session"
            ))]
            direct_address,
            #[cfg(all(
                any(target_os = "ios", target_os = "android"),
                feature = "mobile-session"
            ))]
            _direct_updates: direct_updates,
            status: None,
            initialized: false,
            active,
            busy: false,
            sign_in_failed: false,
            confirm_unbind: None,
            binding_expanded: true,
            session_visible: false,
            notice: "正在读取登录状态…".into(),
            #[cfg(all(
                any(target_os = "ios", target_os = "android"),
                feature = "mobile-session"
            ))]
            session,
            #[cfg(all(
                any(target_os = "ios", target_os = "android"),
                feature = "mobile-session"
            ))]
            _session_events: session_events,
            _updates: updates,
            _lifecycle: lifecycle,
        }
    }

    fn consume(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                #[cfg(all(
                    any(target_os = "ios", target_os = "android"),
                    feature = "mobile-session"
                ))]
                Event::SessionReady(manager) => {
                    self.session.update(_cx, |view, _| view.attach(manager))
                }
                Event::Opened(status) => {
                    self.initialized = true;
                    self.sign_in_failed = false;
                    self.binding_expanded = !status.configured;
                    self.status = Some(status);
                    self.notice.clear();
                }
                Event::Status(mut status) => {
                    if !status.configured || status.binding.is_some() {
                        self.sign_in_failed = false;
                    }
                    if !status.configured
                        && self
                            .status
                            .as_ref()
                            .is_some_and(|previous| previous.configured)
                    {
                        self.binding_expanded = true;
                        self.confirm_unbind = None;
                        #[cfg(all(
                            any(target_os = "ios", target_os = "android"),
                            feature = "mobile-session"
                        ))]
                        self.direct_address
                            .update(_cx, |field, cx| field.clear(window, cx));
                    }
                    if !self.active {
                        status.peers.clear();
                    }
                    self.status = Some(status);
                    #[cfg(all(
                        any(target_os = "ios", target_os = "android"),
                        feature = "mobile-session"
                    ))]
                    self.session
                        .update(_cx, |view, cx| view.check_authorization(cx));
                }
                Event::SignedIn(result) => {
                    self.busy = false;
                    self.sign_in_failed = result.is_err();
                    self.binding_expanded = self.sign_in_failed;
                    if result.is_ok() {
                        self.password
                            .update(_cx, |field, cx| field.clear(window, cx));
                        window.dismiss_virtual_keyboard();
                    }
                    self.notice = result.err().unwrap_or_default();
                }
                Event::Action(result) => {
                    self.busy = false;
                    self.notice = result.err().unwrap_or_else(|| "操作完成。".into());
                }
                Event::Lifecycle(result) => {
                    if let Err(error) = result {
                        self.notice = error;
                    }
                }
                Event::Failed(error) => {
                    self.initialized = false;
                    self.busy = false;
                    self.status = None;
                    self.notice = error;
                }
            }
        }
    }

    fn enabled(&self) -> bool {
        self.initialized && self.active && !self.busy
    }

    fn action(&mut self, command: Command, _cx: &mut Context<Self>) {
        if !self.enabled() {
            return;
        }
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "mobile-session"
        ))]
        if !matches!(&command, Command::Refresh) {
            self.session.update(_cx, |view, cx| {
                view.stop();
                cx.notify();
            });
        }
        let pending = match &command {
            Command::SignIn { .. } => "正在登录…",
            Command::Resume => "正在重新连接…",
            Command::Refresh => "正在刷新设备状态…",
            Command::Unbind => "正在退出登录…",
            Command::ForgetLocal => "正在清除此机登录信息…",
        };
        match self.commands.try_send(command) {
            Ok(()) => {
                self.busy = true;
                self.confirm_unbind = None;
                self.notice = pending.into();
            }
            Err(error) => self.notice = format!("管理操作未提交：{error}"),
        }
    }

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled()
            || self.username.read(cx).is_composing()
            || self.password.read(cx).is_composing()
            || self.server.read(cx).is_composing()
        {
            return;
        }
        let server = self.server.read(cx).value().trim().to_owned();
        if server.is_empty() {
            self.notice = "请填写服务端地址。".into();
        } else if ServerOrigin::parse(&server).is_err() {
            self.notice = "服务端地址无效：HTTP 仅支持本机或私网地址；公网请使用 HTTPS，地址不能包含路径或账号。".into();
        } else {
            let username = self.username.read(cx).value();
            if !valid_email(username) {
                self.notice = "账号须为小写邮箱，如 name@example.com，最多 64 个字符，仅可用小写字母、数字、@ 和点。".into();
                cx.notify();
                return;
            }
            let password = self.password.read(cx).value();
            if !valid_password(password) {
                self.notice =
                    "密码须为 12–1024 个字符，仅可用英文字母、数字和半角标点，不能有空格。".into();
                cx.notify();
                return;
            }
            let username = username.to_owned();
            let password = password.to_owned();
            window.dismiss_virtual_keyboard();
            self.action(
                Command::SignIn {
                    server,
                    username,
                    password,
                },
                cx,
            );
        }
        cx.notify();
    }

    #[cfg(all(
        any(target_os = "ios", target_os = "android"),
        feature = "mobile-session"
    ))]
    fn connect_direct(
        &mut self,
        peer: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = self.direct_address.read(cx);
        if !self.enabled() || field.is_composing() || field.value().trim().is_empty() {
            return;
        }
        let Some(status) = self
            .status
            .as_ref()
            .filter(|status| status.phase == "online")
        else {
            return;
        };
        let endpoint = field.value().trim().to_owned();
        let id = if let Some(peer) = peer {
            peer
        } else {
            match librustdesk::gpui_session::direct_device(status, &endpoint) {
                Ok(id) => id.to_string(),
                Err(error) => {
                    self.notice = error.to_string();
                    cx.notify();
                    return;
                }
            }
        };
        window.dismiss_virtual_keyboard();
        self.notice.clear();
        self.session.update(cx, |session, cx| {
            session.connect(id, Some(endpoint), window, cx)
        });
        self.session_visible = true;
        cx.notify();
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(window.appearance());
        let visible = window.fully_visible_bounds();
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "mobile-session"
        ))]
        if self.session_visible {
            let visible = crate::session_view::visible_bounds(window);
            let root = div().size_full().font_family(theme::FONT_FAMILY);
            #[cfg(not(target_os = "android"))]
            let root = root.bg(rgb(0x000000));
            return root.text_color(rgb(palette.text)).child(
                div()
                    .absolute()
                    .left(visible.origin.x)
                    .top(visible.origin.y)
                    .w(visible.size.width)
                    .h(visible.size.height)
                    .child(self.session.clone()),
            );
        }
        let enabled = self.enabled();
        let configured = self.status.as_ref().is_some_and(|status| status.configured);
        let current_peers = self.active
            && self
                .status
                .as_ref()
                .is_some_and(|status| status.phase == "online");
        let correct_role = self
            .status
            .as_ref()
            .is_some_and(|status| status.role == Some(InstanceRole::Controller));
        let role_mismatch = self
            .status
            .as_ref()
            .is_some_and(|status| has_role_mismatch(status.role));
        let peers: Vec<_> = self
            .status
            .as_ref()
            .into_iter()
            .flat_map(|status| &status.peers)
            .filter(|peer| peer.role == InstanceRole::Controlled)
            .collect();
        let state = if !self.initialized {
            "正在读取状态"
        } else if !configured {
            "尚未登录"
        } else {
            match self.status.as_ref().map(|status| status.phase.as_str()) {
                Some("online") => "管理连接 已连接",
                Some("connecting") => "管理连接 连接中…",
                Some("revoked") => "管理连接 授权已撤销",
                Some(ACCOUNT_EMAIL_REQUIRED) => "请退出旧账号，再用邮箱登录。",
                Some("error") => "管理连接 连接失败",
                _ => "管理连接 未连接",
            }
        };
        let button = |id: &'static str, label: &str, primary: bool| {
            ui::button(id, label, primary, enabled, palette)
        };
        let header_button = |id: &'static str, label: &str, primary: bool, available: bool| {
            header_button(id, label, primary, available, palette)
        };
        let mut header = div()
            .id("mobile-titlebar-actions")
            .w_full()
            .min_h(px(32.))
            .flex()
            .items_center()
            .gap_2()
            .overflow_x_scroll()
            .whitespace_nowrap();
        if configured {
            header = header.child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .gap_3()
                    .text_size(px(12.))
                    .children(
                        [
                            ("授权设备", peers.len().to_string()),
                            (
                                "当前在线",
                                if current_peers {
                                    peers.iter().filter(|peer| peer.online).count().to_string()
                                } else {
                                    "—".into()
                                },
                            ),
                        ]
                        .into_iter()
                        .map(|(label, value)| {
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(div().text_color(rgb(palette.muted)).child(label))
                                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(value))
                        }),
                    ),
            );
        }
        header = header
            .child(
                ui::badge(
                    state,
                    if current_peers {
                        palette.success
                    } else {
                        palette.muted
                    },
                    palette.panel,
                )
                .flex_shrink_0(),
            )
            .child(
                header_button(
                    "toggle-server-binding",
                    if configured && !self.sign_in_failed {
                        if self.binding_expanded {
                            "收起账号信息"
                        } else {
                            "账号信息"
                        }
                    } else if self.binding_expanded {
                        "收起登录"
                    } else {
                        "登录"
                    },
                    true,
                    self.initialized && self.active,
                )
                .flex_shrink_0()
                .on_click(cx.listener(|view, _, window, cx| {
                    if !view.initialized || !view.active {
                        return;
                    }
                    view.binding_expanded = !view.binding_expanded;
                    view.confirm_unbind = None;
                    window.dismiss_virtual_keyboard();
                    cx.notify();
                })),
            )
            .child(
                header_button("refresh", "刷新", false, enabled)
                    .flex_shrink_0()
                    .on_click(cx.listener(|view, _, window, cx| {
                        window.dismiss_virtual_keyboard();
                        view.action(Command::Refresh, cx);
                        cx.notify();
                    })),
            );
        if configured {
            if self.status.as_ref().is_some_and(|status| {
                !matches!(
                    status.phase.as_str(),
                    "online" | "connecting" | ACCOUNT_EMAIL_REQUIRED
                )
            }) {
                header = header.child(
                    header_button("resume", "重新连接", false, enabled)
                        .flex_shrink_0()
                        .on_click(cx.listener(|view, _, window, cx| {
                            window.dismiss_virtual_keyboard();
                            view.action(Command::Resume, cx);
                            cx.notify();
                        })),
                );
            }
            header = header.child(
                header_button("unbind", "退出登录", false, enabled)
                    .flex_shrink_0()
                    .text_color(rgb(palette.danger))
                    .on_click(cx.listener(|view, _, window, cx| {
                        if !view.enabled() {
                            return;
                        }
                        window.dismiss_virtual_keyboard();
                        view.confirm_unbind = Some(UnbindConfirmation::Remote);
                        cx.notify();
                    })),
            );
        }
        let content_width = (f32::from(visible.size.width) - 32.).clamp(1., 1200.);
        let mut content = div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .max_w(px(1200.))
            .child(header);
        // Keep action feedback beside the menu instead of below the device list.
        if !self.notice.is_empty() {
            content = content.child(
                div()
                    .id("management-action-notice")
                    .text_color(rgb(palette.muted))
                    .child(self.notice.clone()),
            );
        }
        if let Some(confirmation) = self.confirm_unbind {
            content = content.child(
                ui::card(palette)
                    .id("unbind-confirmation")
                    .p_3()
                    .gap_2()
                    .child(match confirmation {
                        UnbindConfirmation::Remote => "退出后，此设备需重新登录才能访问其他设备。",
                        UnbindConfirmation::Local => {
                            "仅清除此机的登录信息。服务器上的设备记录可在网页管理。"
                        }
                    })
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                header_button("confirm-unbind", "确认", false, enabled)
                                    .debug_selector(|| "confirm-unbind".into())
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        let Some(confirmation) = view.confirm_unbind else {
                                            return;
                                        };
                                        window.dismiss_virtual_keyboard();
                                        view.action(
                                            match confirmation {
                                                UnbindConfirmation::Remote => Command::Unbind,
                                                UnbindConfirmation::Local => Command::ForgetLocal,
                                            },
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            )
                            .child(
                                header_button("cancel-unbind", "取消", false, enabled).on_click(
                                    cx.listener(|view, _, _, cx| {
                                        view.confirm_unbind = None;
                                        cx.notify();
                                    }),
                                ),
                            ),
                    ),
            );
        }
        if self.binding_expanded {
            if configured {
                let status = self.status.as_ref();
                content = content.child(
                    ui::card(palette)
                        .p_4()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .text_size(px(12.))
                                .text_color(rgb(palette.muted))
                                .when_some(
                                    status.and_then(|status| status.account.as_ref()),
                                    |row, account| row.child(format!("当前账号：{account}")),
                                )
                                .when_some(
                                    status.and_then(|status| status.server.as_ref()),
                                    |row, server| row.child(server.clone()),
                                )
                                .when_some(
                                    status.and_then(|status| status.binding.as_ref()),
                                    |row, binding| {
                                        row.child(format!("设备编号：{}", binding.device_id))
                                    },
                                ),
                        )
                        .child(
                            button("forget-local", "仅清除此机登录信息", false).on_click(
                                cx.listener(|view, _, window, cx| {
                                    if !view.enabled() {
                                        return;
                                    }
                                    window.dismiss_virtual_keyboard();
                                    view.confirm_unbind = Some(UnbindConfirmation::Local);
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            }
            if !configured || self.sign_in_failed {
                content = content.child(
                    ui::card(palette)
                        .p_4()
                        .child(ui::heading("登录账号", "", palette))
                        .child(self.server.clone())
                        .child(self.username.clone())
                        .child(self.password.clone())
                        .child(
                            button("sign-in", "登录", true)
                                .debug_selector(|| "sign-in".into())
                                .on_click(
                                    cx.listener(|view, _, window, cx| view.sign_in(window, cx)),
                                ),
                        ),
                );
            }
        }
        if configured && role_mismatch {
            content = content.child(
                div()
                    .text_color(rgb(palette.danger))
                    .child("此设备的登记角色不匹配，请退出后重新登录。"),
            );
        }
        #[cfg(all(
            any(target_os = "ios", target_os = "android"),
            feature = "mobile-session"
        ))]
        if current_peers && correct_role {
            let has_address = !self.direct_address.read(cx).value().trim().is_empty();
            let mut direct = ui::card(palette)
                .p_4()
                .gap_3()
                .child(ui::heading("直连", "", palette))
                .child(self.direct_address.clone())
                .child(
                    ui::button(
                        "connect-address",
                        "连接地址",
                        true,
                        enabled && has_address,
                        palette,
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.connect_direct(None, window, cx);
                    })),
                );
            if has_address {
                for peer in peers.iter().filter(|peer| peer.online) {
                    let id = peer.binding.device_id.to_string();
                    direct = direct.child(
                        ui::button(
                            gpui::SharedString::from(format!("direct-{id}")),
                            &format!("用此地址连接 {}", peer.name),
                            false,
                            enabled,
                            palette,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.connect_direct(Some(id.clone()), window, cx);
                            },
                        )),
                    );
                }
            }
            content = content.child(direct);
        }
        content = content.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("可访问设备"),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette.muted))
                        .child(format!("{} 台设备", peers.len())),
                ),
        );
        if peers.is_empty() {
            content = content.child(
                ui::card(palette)
                    .items_center()
                    .justify_center()
                    .py_8()
                    .child(ui::monitor(palette))
                    .child(if !self.initialized {
                        "正在读取状态"
                    } else if !configured {
                        "登录后即可查看设备"
                    } else if role_mismatch {
                        "需要检查实例角色"
                    } else if !current_peers || !correct_role {
                        connection_wait_message(
                            self.status.as_ref().map(|status| status.phase.as_str()),
                        )
                    } else {
                        "暂无授权设备"
                    }),
            );
        }
        let mut devices = div()
            .id("peers")
            .flex_shrink_0()
            .grid()
            .grid_cols(card_columns(content_width))
            .gap_4();
        for peer in peers {
            let id = peer.binding.device_id.to_string();
            let connectable = enabled
                && current_peers
                && correct_role
                && peer.online
                && !peer.addresses.is_empty();
            let addresses = peer
                .addresses
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("，");
            let card = ui::card(palette)
                .id(gpui::SharedString::from(format!("host-{id}")))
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
                                if !current_peers {
                                    "状态未知"
                                } else if peer.online {
                                    "在线"
                                } else {
                                    "离线"
                                },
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
                        .child(if addresses.is_empty() {
                            "等待设备上报地址".to_owned()
                        } else {
                            addresses
                        }),
                )
                .child(
                    div()
                        .relative()
                        .h(px(28.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .child(theme::surface(
                            rgb(if connectable {
                                palette.accent_soft
                            } else {
                                palette.page
                            }),
                            None,
                            theme::CONTROL_EXTENT,
                        ))
                        .text_color(rgb(if connectable {
                            palette.accent
                        } else {
                            palette.muted
                        }))
                        .child(if connectable {
                            "连接设备"
                        } else if !current_peers {
                            "等待状态同步"
                        } else {
                            "暂不可连接"
                        })
                        .child(if connectable { "→" } else { "" }),
                );
            #[cfg(all(
                any(target_os = "ios", target_os = "android"),
                feature = "mobile-session"
            ))]
            let card = card.on_click(cx.listener(move |view, _, window, cx| {
                if !view.enabled() || !connectable {
                    return;
                }
                window.dismiss_virtual_keyboard();
                view.session.update(cx, |session, cx| {
                    session.connect(id.clone(), None, window, cx)
                });
                view.session_visible = true;
                cx.notify();
            }));
            devices = devices.child(card);
        }
        content = content.child(devices);
        div()
            .size_full()
            .font_family(theme::FONT_FAMILY)
            .bg(rgb(palette.page))
            .text_color(rgb(palette.text))
            .text_size(px(theme::BODY_SIZE))
            .line_height(px(theme::LINE_HEIGHT))
            .child(
                div()
                    .absolute()
                    .left(visible.origin.x)
                    .top(visible.origin.y)
                    .w(visible.size.width)
                    .h(visible.size.height)
                    .id("mobile-management-scroll")
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(content),
            )
    }
}

// The rounded surface and its hit box share the same compact bounds.
fn header_button(
    id: &'static str,
    label: &str,
    primary: bool,
    enabled: bool,
    palette: theme::Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(|| id.into())
        .relative()
        .h(px(32.))
        .min_h(px(32.))
        .px_3()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(13.))
        .line_height(px(20.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(if primary {
            palette.on_accent
        } else {
            palette.text
        }))
        .opacity(if enabled { 1. } else { 0.45 })
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right_0()
                .child(theme::surface(
                    rgb(if primary {
                        palette.accent
                    } else {
                        palette.panel
                    }),
                    (!primary).then_some(rgb(palette.border)),
                    theme::CONTROL_EXTENT,
                )),
        )
        .child(label.to_owned())
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.opacity(0.85))
                .active(|style| style.opacity(0.65))
        })
}

fn card_columns(width: f32) -> u16 {
    ((width + 16.) / 252.).floor().clamp(1., 4.) as u16
}

fn has_role_mismatch(role: Option<InstanceRole>) -> bool {
    role.is_some_and(|role| role != InstanceRole::Controller)
}

fn connection_wait_message(phase: Option<&str>) -> &'static str {
    match phase {
        Some("offline") => "尚未连接管理服务器",
        Some("error") => "管理连接失败，请重试",
        Some("revoked") => "管理授权已撤销",
        Some(ACCOUNT_EMAIL_REQUIRED) => "请退出旧账号，再用邮箱登录。",
        _ => "等待设备状态同步",
    }
}

#[cfg(test)]
mod tests {
    use super::{InstanceRole, card_columns, connection_wait_message, has_role_mismatch};

    #[test]
    fn unavailable_role_is_not_a_confirmed_role_mismatch() {
        assert!(!has_role_mismatch(None));
        assert!(!has_role_mismatch(Some(InstanceRole::Controller)));
        assert!(has_role_mismatch(Some(InstanceRole::Controlled)));
    }

    #[test]
    fn unavailable_connection_uses_the_observed_phase() {
        assert_eq!(
            connection_wait_message(Some("offline")),
            "尚未连接管理服务器"
        );
        assert_eq!(
            connection_wait_message(Some("error")),
            "管理连接失败，请重试"
        );
        assert_eq!(connection_wait_message(Some("revoked")), "管理授权已撤销");
        assert_eq!(
            connection_wait_message(Some("connecting")),
            "等待设备状态同步"
        );
        assert_eq!(connection_wait_message(None), "等待设备状态同步");
    }

    #[test]
    fn device_cards_follow_desktop_columns_on_phone_and_tablet() {
        assert_eq!(card_columns(328.), 1);
        assert_eq!(card_columns(608.), 2);
        assert_eq!(card_columns(992.), 4);
        assert_eq!(card_columns(2400.), 4);
    }
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod interaction_tests {
    use super::*;
    use gpui::EntityInputHandler;
    use gpui_test_support::{TestAppContext, TouchEvent, TouchId, TouchPhase, point, size};

    fn tap(cx: &mut gpui_test_support::VisualTestContext, position: gpui::Point<gpui::Pixels>) {
        for phase in [TouchPhase::Started, TouchPhase::Ended] {
            cx.simulate_event(TouchEvent {
                id: TouchId(1),
                phase,
                position,
                force: None,
                predicted_position: None,
            });
        }
    }

    #[gpui_test_support::test]
    fn failed_sign_in_keeps_retry_form_after_configuration_is_saved(cx: &mut TestAppContext) {
        let (commands, mut pending) = tokio::sync::mpsc::channel(1);
        let (events, incoming) = mpsc::channel();
        let (lifecycle, _) = tokio::sync::watch::channel(true);
        let status = Status {
            configured: true,
            server: Some("http://127.0.0.1:8080/".into()),
            account: Some("tester1@example.test".into()),
            phase: "offline".into(),
            binding: None,
            role: None,
            addresses: vec![],
            peers: vec![],
        };
        let (panel, cx) = cx.add_window_view(|_, cx| Panel {
            commands,
            events: incoming,
            lifecycle,
            server: cx.new(|cx| TextField::new("服务端地址", false, cx)),
            username: cx.new(|cx| TextField::credential("邮箱", false, cx)),
            password: cx.new(|cx| TextField::credential("密码", true, cx)),
            status: Some(status.clone()),
            initialized: true,
            active: true,
            busy: false,
            sign_in_failed: false,
            confirm_unbind: None,
            binding_expanded: true,
            session_visible: false,
            notice: String::new(),
            _updates: gpui::Task::ready(()),
            _lifecycle: cx.on_app_lifecycle(|_, _| {}),
        });
        cx.simulate_resize(size(px(1000.), px(900.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("sign-in").is_none(),
            "offline startup is not a failed login"
        );
        let wrong_password = "incorrect-password";
        cx.update(|window, cx| {
            panel.read(cx).password.clone().update(cx, |field, cx| {
                field.replace_text_in_range(None, wrong_password, window, cx)
            });
        });
        events
            .send(Event::SignedIn(Err("incorrect account password".into())))
            .unwrap();
        events.send(Event::Status(status)).unwrap();
        let password = "First!9$<>@{}";
        cx.update(|window, cx| {
            panel.update(cx, |view, cx| {
                view.consume(window, cx);
                assert_eq!(view.notice, "incorrect account password");
                assert_eq!(view.password.read(cx).value(), wrong_password);
                view.server.update(cx, |field, cx| {
                    field.replace_text_in_range(None, "http://127.0.0.1:8080", window, cx)
                });
                view.username.update(cx, |field, cx| {
                    field.replace_text_in_range(None, " tester1@example.test", window, cx)
                });
                view.password.update(cx, |field, cx| {
                    field.replace_text_in_range(Some(0..wrong_password.len()), password, window, cx)
                });
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        assert!(
            pending.try_recv().is_err(),
            "a failure must not retry automatically"
        );
        let retry = cx
            .debug_bounds("sign-in")
            .expect("the retry form must survive the configured status");
        tap(cx, retry.center());
        assert!(
            pending.try_recv().is_err(),
            "an email with a space must not be sent"
        );
        cx.update(|window, cx| {
            panel.update(cx, |view, cx| {
                view.username.update(cx, |field, cx| {
                    field.replace_text_in_range(Some(0..1), "", window, cx);
                });
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        tap(cx, retry.center());
        assert!(matches!(
            pending.try_recv(),
            Ok(Command::SignIn { server, username, password: sent })
                if server == "http://127.0.0.1:8080" && username == "tester1@example.test" && sent == password
        ));
        tap(cx, retry.center());
        assert!(
            pending.try_recv().is_err(),
            "busy taps must not send a second request"
        );
        events.send(Event::SignedIn(Ok(()))).unwrap();
        cx.update(|window, cx| {
            panel.update(cx, |view, cx| {
                view.consume(window, cx);
                assert!(view.password.read(cx).value().is_empty());
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("sign-in").is_none(),
            "successful login closes the form"
        );
    }

    #[gpui_test_support::test]
    fn unbind_confirms_once_and_busy_actions_keep_local_menu_responsive(cx: &mut TestAppContext) {
        let (commands, mut pending) = tokio::sync::mpsc::channel(1);
        let (events, incoming) = mpsc::channel();
        let (lifecycle, _) = tokio::sync::watch::channel(true);
        let (panel, cx) = cx.add_window_view(|_, cx| Panel {
            commands,
            events: incoming,
            lifecycle,
            server: cx.new(|cx| TextField::new("服务端地址", false, cx)),
            username: cx.new(|cx| TextField::credential("邮箱", false, cx)),
            password: cx.new(|cx| TextField::credential("密码", true, cx)),
            status: Some(Status {
                configured: true,
                server: None,
                account: Some("tester1@example.test".into()),
                phase: "online".into(),
                binding: None,
                role: Some(InstanceRole::Controller),
                addresses: vec![],
                peers: vec![],
            }),
            initialized: true,
            active: true,
            busy: false,
            sign_in_failed: false,
            confirm_unbind: None,
            binding_expanded: false,
            session_visible: false,
            notice: String::new(),
            _updates: gpui::Task::ready(()),
            _lifecycle: cx.on_app_lifecycle(|_, _| {}),
        });
        cx.simulate_resize(size(px(1000.), px(720.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let toggle = cx.debug_bounds("toggle-server-binding").unwrap();
        assert_eq!(toggle.size.height, px(32.));
        tap(cx, point(toggle.center().x, toggle.top() - px(2.)));
        cx.update(|_, cx| {
            assert!(
                !panel.read(cx).binding_expanded,
                "outside the visible button must not toggle it"
            )
        });
        let edge = point(toggle.center().x, toggle.top() + px(2.));
        tap(cx, edge);
        cx.update(|_, cx| assert!(panel.read(cx).binding_expanded));
        tap(cx, edge);
        cx.update(|_, cx| assert!(!panel.read(cx).binding_expanded));
        let unbind = cx.debug_bounds("unbind").unwrap();
        tap(cx, unbind.center());
        cx.update(|_, cx| {
            assert!(panel.read(cx).confirm_unbind == Some(UnbindConfirmation::Remote))
        });
        assert!(pending.try_recv().is_err(), "the first tap must not unbind");
        assert_eq!(
            cx.debug_bounds("unbind").unwrap(),
            unbind,
            "confirmation must not move the menu target"
        );
        let confirm = cx.debug_bounds("confirm-unbind").unwrap();
        let cancel = cx.debug_bounds("cancel-unbind").unwrap();
        assert_eq!(confirm.size.height, toggle.size.height);
        assert_eq!(cancel.size.height, toggle.size.height);
        tap(cx, confirm.center());
        assert!(matches!(pending.try_recv(), Ok(Command::Unbind)));
        cx.update(|_, cx| {
            let view = panel.read(cx);
            assert!(view.busy);
            assert!(view.confirm_unbind.is_none());
            assert_eq!(view.notice, "正在退出登录…");
        });
        tap(cx, unbind.center());
        assert!(
            pending.try_recv().is_err(),
            "busy repeats must not enqueue another unbind"
        );
        let toggle = cx.debug_bounds("toggle-server-binding").unwrap();
        tap(cx, toggle.center());
        cx.update(|_, cx| {
            assert!(
                panel.read(cx).binding_expanded,
                "local menu must remain usable while a network action runs"
            )
        });
        events
            .send(Event::Action(Err("management authorization denied".into())))
            .unwrap();
        cx.update(|window, cx| panel.update(cx, |view, cx| view.consume(window, cx)));
        cx.update(|_, cx| {
            let view = panel.read(cx);
            assert!(!view.busy);
            assert_eq!(view.notice, "management authorization denied");
        });
    }
}

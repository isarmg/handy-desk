use super::{ConnectionRequest, ManagementPanel, compact_form_button, host_settings};
use crate::{dashboard as ui, theme};
use device_management::protocol::InstanceRole;
use gpui::{Context, Div, SharedString, Stateful, div, prelude::*, px, rgb};
use librustdesk::gpui_management::Command;
use native_management::manager::PeerView;

fn device_row(palette: theme::Palette) -> Div {
    ui::card(palette).px_3().py_2().gap_2()
}

fn identity(name: impl Into<SharedString>, address: String, palette: theme::Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(
            div()
                .truncate()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(name.into()),
        )
        .when(!address.is_empty(), |label| {
            label.child(
                div()
                    .truncate()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(rgb(palette.muted))
                    .child(address),
            )
        })
}

fn status(label: &str, available: bool, palette: theme::Palette) -> Div {
    ui::badge(
        label,
        if available {
            palette.success
        } else {
            palette.muted
        },
        palette.page,
    )
    .flex_shrink_0()
    .py_0()
    .px_2()
    .whitespace_nowrap()
}

impl ManagementPanel {
    pub(super) fn render_local_host(
        &self,
        host: &host_settings::HostSettings,
        palette: theme::Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let online = self.initialized() && self.current_peer_status().is_some();
        let state = if self.status_error.is_some() {
            "设置暂不可用"
        } else if !self.initialized() {
            "设置未解锁"
        } else if self
            .status
            .as_ref()
            .is_some_and(host_settings::needs_activation)
        {
            "未启用被控"
        } else if online {
            "可连接"
        } else {
            "正在同步"
        };
        device_row(palette)
            .id("local-device")
            .role(gpui::Role::Group)
            .aria_label("本机")
            .accessibility_id("dashboard-host")
            .on_key_down(cx.listener(Self::form_key_down))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(identity("本机", String::new(), palette))
                    .child(status(state, online, palette))
                    .child(
                        compact_form_button(
                            "local-device-settings",
                            if host.expanded { "收起" } else { "设置" },
                            false,
                            true,
                            palette,
                        )
                        .role(gpui::Role::Button)
                        .accessibility_id("local-device-settings")
                        .aria_label(if host.expanded {
                            "收起本机设置"
                        } else {
                            "本机设置"
                        })
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(host) = &mut view.host {
                                host.expanded = !host.expanded;
                                view.confirm_unbind = false;
                                cx.notify();
                            }
                        })),
                    ),
            )
            .when(host.expanded, |row| {
                row.child(self.render_local_settings(host, palette, cx))
            })
    }

    fn render_local_settings(
        &self,
        host: &host_settings::HostSettings,
        palette: theme::Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let configured = self.status.as_ref().is_some_and(|status| status.configured);
        div()
            .border_t_1()
            .border_color(rgb(palette.border))
            .pt_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(if self.initialized() {
                self.render_host_settings(host, configured, palette, cx)
            } else {
                self.render_locked_host_settings(palette, cx)
            })
            .when_some(self.status_error.as_ref(), |settings, error| {
                settings.child(div().text_color(rgb(palette.danger)).child(error.clone()))
            })
            .when(!self.notice.is_empty(), |settings| {
                settings.child(
                    div()
                        .text_color(rgb(palette.muted))
                        .child(self.notice.clone()),
                )
            })
            .when(
                self.initialized() && self.sharing.binding.is_some(),
                |settings| settings.child(self.render_sharing(palette, cx)),
            )
            .when(configured && self.initialized(), |settings| {
                settings.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(
                            self.status.as_ref().is_some_and(|status| {
                                !host_settings::needs_activation(status)
                                    && !matches!(status.phase.as_str(), "online" | "connecting")
                            }),
                            |actions| {
                                actions.child(
                                    compact_form_button(
                                        "resume-host",
                                        "重连被控",
                                        false,
                                        self.can_act(),
                                        palette,
                                    )
                                    .on_click(cx.listener(
                                        |view, _, _, cx| {
                                            view.action(Command::Resume);
                                            cx.notify();
                                        },
                                    )),
                                )
                            },
                        )
                        .child(
                            compact_form_button(
                                "disable-host",
                                if self.confirm_unbind {
                                    "确认停用"
                                } else {
                                    "停用被控"
                                },
                                false,
                                self.can_act(),
                                palette,
                            )
                            .on_click(cx.listener(|view, _, _, cx| view.confirm_or_unbind(cx))),
                        )
                        .when(self.confirm_unbind, |actions| {
                            actions.child(
                                compact_form_button(
                                    "cancel-disable-host",
                                    "取消",
                                    false,
                                    true,
                                    palette,
                                )
                                .on_click(cx.listener(|view, _, _, cx| view.cancel_unbind(cx))),
                            )
                        }),
                )
            })
    }

    pub(super) fn render_remote_device(
        &self,
        peer: &PeerView,
        current: bool,
        can_connect: bool,
        manual_address: bool,
        palette: theme::Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = peer.binding.device_id.to_string();
        let eligible = can_connect
            && peer.online
            && peer.role == InstanceRole::Controlled
            && (manual_address || !peer.addresses.is_empty());
        let opened = self.has_viewer(&id);
        let reading_outputs = self.output_query.as_deref() == Some(id.as_str());
        let editing = self.remote_virtual_display_pending(&id);
        let available = eligible && !opened && !reading_outputs && !editing;
        let address = if peer.addresses.is_empty() {
            "地址未上报".into()
        } else {
            peer.addresses
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("，")
        };
        let editor = eligible
            .then(|| self.render_remote_virtual_display(&id, palette, cx))
            .flatten();
        device_row(palette)
            .id(SharedString::from(id.clone()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_1()
                            .min_w(px(144.))
                            .gap_2()
                            .child(identity(peer.name.clone(), address, palette))
                            .child(status(
                                ui::peer_status(current.then_some(peer.online)),
                                current && peer.online,
                                palette,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .when(eligible, |actions| {
                                let output_id = id.clone();
                                let can_open_outputs = self.output_query.is_none() && !editing;
                                actions
                                    .child(
                                        compact_form_button(
                                            "peer-all-displays",
                                            "全部屏幕",
                                            false,
                                            can_open_outputs,
                                            palette,
                                        )
                                        .on_click(
                                            cx.listener(move |view, _, window, cx| {
                                                cx.stop_propagation();
                                                if can_open_outputs {
                                                    view.connect_card(
                                                        output_id.clone(),
                                                        ConnectionRequest::AllOutputs,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            }),
                                        ),
                                    )
                                    .child(
                                        self.render_remote_virtual_display_action(&id, palette, cx),
                                    )
                            })
                            .child(
                                compact_form_button(
                                    "peer-connect",
                                    if opened {
                                        "已打开"
                                    } else if reading_outputs {
                                        "读取屏幕…"
                                    } else if available && manual_address {
                                        "直连"
                                    } else {
                                        "连接"
                                    },
                                    available,
                                    available,
                                    palette,
                                )
                                .on_click(cx.listener({
                                    let id = id.clone();
                                    move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        if available {
                                            view.connect_card(
                                                id.clone(),
                                                ConnectionRequest::DefaultOutput,
                                                window,
                                                cx,
                                            );
                                        }
                                    }
                                })),
                            ),
                    ),
            )
            .when_some(editor, |row, editor| row.child(editor))
            .when(available, |row| {
                row.cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.connect_card(id.clone(), ConnectionRequest::DefaultOutput, window, cx);
                    }))
            })
    }
}

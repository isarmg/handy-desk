use super::{
    CONTENT_ROW_GAP, ManagementAction, ManagementPanel, Reply, compact_form_row, content_button,
    error_text::{self, Operation},
};
use crate::{
    host_address,
    text_field::TextField,
    theme::{self, Palette},
};
use base::direct_transport::client::DIRECT_PORT;
use gpui::{
    App, AppContext, Context, Entity, EntityInputHandler, WeakEntity, Window, div, prelude::*, px,
    rgb,
};
use librustdesk::gpui_management::{self, Command, Status};

pub(super) struct HostSettings {
    controller: WeakEntity<ManagementPanel>,
    pub(super) expanded: bool,
    pub(super) addresses: Entity<TextField>,
    pub(super) port: Entity<TextField>,
    listen_port: Option<u16>,
    port_pending: bool,
}

impl HostSettings {
    pub(super) fn new(
        controller: WeakEntity<ManagementPanel>,
        cx: &mut Context<ManagementPanel>,
    ) -> Self {
        Self {
            controller,
            expanded: false,
            addresses: cx
                .new(|cx| TextField::new("IP 或域名，留空自动上报", false, cx).with_compact_size()),
            port: cx
                .new(|cx| TextField::new(&DIRECT_PORT.to_string(), false, cx).with_compact_size()),
            listen_port: None,
            port_pending: false,
        }
    }

    fn controller_online(&self, cx: &App) -> bool {
        self.controller
            .upgrade()
            .and_then(|controller| controller.read(cx).connectable_status())
            .is_some_and(|status| status.binding.is_some() && status.account.is_some())
    }

    fn uses_old_binding(&self, host: &Status, cx: &App) -> bool {
        host.configured
            && self
                .controller
                .upgrade()
                .and_then(|controller| controller.read(cx).status.as_ref())
                .is_some_and(|controller| {
                    controller.configured
                        && (host.server != controller.server
                            || host.account != controller.account
                            || controller
                                .binding
                                .as_ref()
                                .zip(host.binding.as_ref())
                                .is_some_and(|(controller, host)| controller != host))
                })
    }

    pub(super) fn populate_addresses(
        &self,
        status: &Status,
        window: &mut Window,
        cx: &mut Context<ManagementPanel>,
    ) {
        let addresses = status
            .addresses
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        update_field(&self.addresses, &addresses, window, cx);
    }
}

impl ManagementPanel {
    pub(super) fn render_locked_host_settings(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let placeholder = |text: &str| {
            div()
                .relative()
                .h(px(theme::COMPACT_CONTROL_HEIGHT))
                .px_2()
                .flex()
                .items_center()
                .text_color(rgb(palette.muted))
                .child(theme::surface(
                    rgb(palette.panel),
                    Some(rgb(palette.border)),
                    theme::CONTROL_EXTENT,
                ))
                .child(div().truncate().child(text.to_owned()))
        };
        host_form()
            .child(
                compact_form_row("监听端口")
                    .child(placeholder("—").w(px(72.)).flex_shrink_0())
                    .child(
                        content_button(
                            "manage-host",
                            if self.status_pending {
                                "等待确认…"
                            } else {
                                "管理被控"
                            },
                            true,
                            !self.status_pending && !self.local_virtual_pending,
                            palette,
                        )
                        .role(gpui::Role::Button)
                        .accessibility_id("host-manage")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.open_host_management();
                            cx.notify();
                        })),
                    ),
            )
            .child(compact_form_row("被控地址").child(placeholder("IP 或域名").flex_1().min_w_0()))
            .when(gpui_management::local_virtual_display_supported(), |card| {
                card.child(self.render_host_virtual_display_controls(palette, cx))
            })
    }

    pub(super) fn request_host_port(&mut self, requested: Option<u16>) {
        let (Some(connection), Some(host)) = (self.host_management(), &mut self.host) else {
            return;
        };
        if host.port_pending {
            return;
        }
        host.port_pending = true;
        self.spawn_reply(async move {
            let result = match requested {
                Some(port) => connection.set_listen_port(port).await,
                None => connection.listen_port().await,
            };
            let operation = if requested.is_some() {
                Operation::SavePort
            } else {
                Operation::ReadPort
            };
            Reply::ListenPort {
                saved: requested.is_some(),
                result: result.map_err(|error| error_text::text(operation, error)),
            }
        });
    }

    pub(super) fn finish_host_port(
        &mut self,
        saved: bool,
        result: Result<u16, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = &mut self.host else {
            return;
        };
        host.port_pending = false;
        match result {
            Ok(port) => {
                let changed = host.listen_port.is_some_and(|previous| previous != port);
                host.listen_port = Some(port);
                update_field(&host.port, &port.to_string(), window, cx);
                if saved {
                    self.notice = format!("监听端口已设置为 {port}。");
                    if changed
                        && self
                            .status
                            .as_ref()
                            .is_some_and(|status| !status.addresses.is_empty())
                    {
                        self.notice
                            .push_str("请检查已保存地址的端口。留空可自动上报。");
                    }
                }
            }
            Err(error) => self.notice = error,
        }
    }

    pub(super) fn save_host_port(&mut self, cx: &mut Context<Self>) {
        let Some(host) = &self.host else {
            return;
        };
        if !self.can_act() || host.port_pending {
            return;
        }
        if host.listen_port.is_none() {
            self.request_host_port(None);
        } else {
            match host_address::parse_listen_port(host.port.read(cx).value()) {
                Ok(port) => self.request_host_port(Some(port)),
                Err(error) => self.notice = error,
            }
        }
        cx.notify();
    }

    pub(super) fn apply_host_addresses(&mut self, cx: &mut Context<Self>) {
        let (Some(status), Some(host)) = (&self.status, &self.host) else {
            return;
        };
        let Some(port) = host.listen_port else {
            return;
        };
        let activate = needs_activation(status);
        if !self.can_act()
            || host.port_pending
            || (activate && (!host.controller_online(cx) || host.uses_old_binding(status, cx)))
        {
            return;
        }
        match host_address::parse(host.addresses.read(cx).value(), port) {
            Ok(addresses) if !activate => self.action(Command::SetAddresses { addresses }),
            Ok(addresses) => {
                if let Some(connection) = self.host_management() {
                    self.run_management_action(ManagementAction::EnableHost, async move {
                        connection
                            .activate(addresses)
                            .await
                            .map_err(|error| error.to_string())
                    });
                }
            }
            Err(error) => self.notice = error,
        }
        cx.notify();
    }

    pub(super) fn render_host_settings(
        &self,
        host: &HostSettings,
        configured: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let controller_online = host.controller_online(cx);
        let old_binding = self
            .status
            .as_ref()
            .is_some_and(|status| host.uses_old_binding(status, cx));
        let activate = self.status.as_ref().is_none_or(needs_activation);
        let enabled = self.can_act() && !host.port_pending;
        let hint = if old_binding {
            Some("请先停用旧绑定，再启用被控。")
        } else if activate && !controller_online {
            Some("请先登录并连接服务器。")
        } else {
            None
        };
        host_form()
            .child(
                compact_form_row("监听端口")
                    .child(div().w(px(72.)).flex_shrink_0().child(host.port.clone()))
                    .child(
                        content_button(
                            "save-host-port",
                            if host.port_pending {
                                "处理中…"
                            } else if host.listen_port.is_some() {
                                "保存端口"
                            } else {
                                "读取端口"
                            },
                            false,
                            enabled,
                            palette,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.save_host_port(cx))),
                    ),
            )
            .child(
                compact_form_row("被控地址")
                    .child(div().flex_1().min_w_0().child(host.addresses.clone()))
                    .child(
                        content_button(
                            "apply-host-addresses",
                            match (activate, configured) {
                                (false, _) => "保存地址",
                                (true, true) => "重新启用",
                                (true, false) => "启用被控",
                            },
                            activate,
                            enabled
                                && host.listen_port.is_some()
                                && self.status.is_some()
                                && (!activate || (controller_online && !old_binding)),
                            palette,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.apply_host_addresses(cx))),
                    ),
            )
            .when_some(hint, |card, hint| {
                card.child(div().text_color(rgb(palette.muted)).child(hint))
            })
            .when(gpui_management::local_virtual_display_supported(), |card| {
                card.child(self.render_host_virtual_display_controls(palette, cx))
            })
    }
}

fn host_form() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(CONTENT_ROW_GAP))
        .text_size(px(theme::COMPACT_BODY_SIZE))
        .line_height(px(theme::COMPACT_LINE_HEIGHT))
}

pub(super) fn needs_activation(status: &Status) -> bool {
    !status.configured
        || status.phase == "revoked"
        || (status.binding.is_none() && status.phase != "connecting")
}

fn update_field(
    field: &Entity<TextField>,
    value: &str,
    window: &mut Window,
    cx: &mut Context<ManagementPanel>,
) {
    field.update(cx, |field, cx| {
        let range = 0..field.value().encode_utf16().count();
        field.replace_text_in_range(Some(range), value, window, cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use device_management::protocol::Binding;

    #[test]
    fn only_missing_or_revoked_host_credentials_need_activation() {
        let mut status = Status {
            configured: true,
            server: Some("https://example.test".into()),
            account: Some("account@example.test".into()),
            phase: "connecting".into(),
            binding: None,
            role: None,
            addresses: Vec::new(),
            peers: Vec::new(),
        };
        assert!(!needs_activation(&status));
        status.phase = "error".into();
        assert!(needs_activation(&status));
        status.binding = Some(Binding {
            manager_id: uuid::Uuid::from_u128(1),
            device_id: uuid::Uuid::from_u128(2),
            installation_id: uuid::Uuid::from_u128(3),
        });
        assert!(!needs_activation(&status));
        status.phase = "revoked".into();
        assert!(needs_activation(&status));
    }
}

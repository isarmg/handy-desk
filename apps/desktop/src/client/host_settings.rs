use super::{ManagementAction, ManagementPanel, Reply};
use crate::{dashboard as ui, host_address, text_field::TextField, theme::Palette};
use base::direct_transport::client::DIRECT_PORT;
use gpui::{App, AppContext, Context, Entity, EntityInputHandler, Window, div, prelude::*, rgb};
use librustdesk::gpui_management::{Command, Status};

pub(super) struct HostSettings {
    controller: Entity<ManagementPanel>,
    pub(super) addresses: Entity<TextField>,
    pub(super) port: Entity<TextField>,
    listen_port: Option<u16>,
    port_pending: bool,
}

impl HostSettings {
    pub(super) fn new(
        controller: Entity<ManagementPanel>,
        cx: &mut Context<ManagementPanel>,
    ) -> Self {
        Self {
            controller,
            addresses: cx.new(|cx| TextField::new("192.168.1.10, host.example.com", false, cx)),
            port: cx.new(|cx| TextField::new(&DIRECT_PORT.to_string(), false, cx)),
            listen_port: None,
            port_pending: false,
        }
    }

    fn controller_online(&self, cx: &App) -> bool {
        self.controller
            .read(cx)
            .connectable_status()
            .is_some_and(|status| status.binding.is_some() && status.account.is_some())
    }

    fn uses_old_binding(&self, host: &Status, cx: &App) -> bool {
        host.configured
            && self
                .controller
                .read(cx)
                .status
                .as_ref()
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
    pub(super) fn request_host_port(&mut self, requested: Option<u16>) {
        let (Some(connection), Some(host)) = (self.host_management(), &mut self.host) else {
            return;
        };
        if host.port_pending {
            return;
        }
        host.port_pending = true;
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let result = match requested {
                Some(port) => connection.set_listen_port(port).await,
                None => connection.listen_port().await,
            };
            let _ = sender.send(Reply::ListenPort {
                saved: requested.is_some(),
                result: result.map_err(|error| error.to_string()),
            });
            wake.notify_one();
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
            Err(error) => {
                let operation = if saved { "保存" } else { "读取" };
                self.notice = format!("无法{operation}监听端口。{error}");
            }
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
        ui::card(palette)
            .child(ui::heading(
                "监听端口",
                "控制端直连本机时使用此端口。",
                palette,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(gpui::px(120.)).min_w_0().child(host.port.clone()))
                    .child(
                        ui::button(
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
            .child(ui::heading(
                "被控地址",
                "用逗号分隔。未填端口的地址在保存时使用当前监听端口。已保存的地址保留各自端口，可指定路由器转发端口。留空可自动上报。",
                palette,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(host.addresses.clone()))
                    .child(
                        ui::button(
                            "apply-host-addresses",
                            match (activate, configured) {
                                (false, _) => "保存地址",
                                (true, true) => "重新启用被控",
                                (true, false) => "启用被控",
                            },
                            activate,
                            enabled
                                && host.listen_port.is_some()
                                && self.status.is_some()
                                && (!activate || (controller_online && !old_binding)),
                            palette,
                        )
                        .flex_shrink_0()
                        .on_click(cx.listener(|view, _, _, cx| view.apply_host_addresses(cx))),
                    ),
            )
            .when(activate && !controller_online, |card| {
                card.child(
                    div()
                        .text_color(rgb(palette.muted))
                        .child("请先在控制端登录并连接服务器。"),
                )
            })
            .when(old_binding, |card| {
                card.child(div().text_color(rgb(palette.muted)).child(
                    "此被控设置与当前控制端的绑定不同。停用并重新启用后，两者会共用设备编号。",
                ))
            })
    }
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

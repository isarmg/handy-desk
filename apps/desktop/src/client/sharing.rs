use super::{
    CONTENT_ROW_GAP, ManagementPanel, Reply, content_button, content_form,
    error_text::{self, Operation},
};
use crate::{dashboard as ui, text_field::TextField, theme::Palette};
use device_management::protocol::Binding;
use gpui::{AppContext, Context, Entity, div, prelude::*, px, rgb};
use librustdesk::gpui_management::SharingRequest;
use native_management::account::valid_email;

pub(super) struct SharingEditor {
    email: Entity<TextField>,
    pub(super) binding: Option<Binding>,
    users: Vec<String>,
    pending: bool,
    error: Option<String>,
}

impl SharingEditor {
    pub(super) fn new(cx: &mut Context<ManagementPanel>) -> Self {
        Self {
            email: cx
                .new(|cx| TextField::credential("控制端账号邮箱", false, cx).with_compact_size()),
            binding: None,
            users: Vec::new(),
            pending: false,
            error: None,
        }
    }
}

impl ManagementPanel {
    pub(super) fn sync_sharing(&mut self) -> bool {
        let binding = self.status.as_ref().and_then(|status| {
            if self.host.is_some() && status.account.is_some() {
                status.binding.clone()
            } else {
                None
            }
        });
        if self.sharing.binding == binding {
            return false;
        }
        self.sharing.binding = binding;
        self.sharing.users.clear();
        self.sharing.pending = false;
        self.sharing.error = None;
        self.request_sharing(SharingRequest::List);
        true
    }

    fn request_sharing(&mut self, request: SharingRequest) {
        let (Some(binding), Some(host)) = (self.sharing.binding.clone(), self.host_management())
        else {
            return;
        };
        if !self.can_act() || self.sharing.pending {
            return;
        }
        self.sharing.pending = true;
        self.sharing.error = None;
        self.spawn_reply(async move {
            let result = host
                .sharing(request)
                .await
                .map_err(|error| error_text::text(Operation::Sharing, error));
            Reply::Sharing(binding, result)
        });
    }

    pub(super) fn finish_sharing(
        &mut self,
        binding: &Binding,
        result: Result<Vec<String>, String>,
    ) -> bool {
        if self.sharing.binding.as_ref() != Some(binding) {
            return false;
        }
        self.sharing.pending = false;
        match result {
            Ok(users) => self.sharing.users = users,
            Err(error) => self.sharing.error = Some(error),
        }
        true
    }

    pub(super) fn render_sharing(&self, palette: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let enabled = self.can_act() && !self.sharing.pending;
        content_form(palette)
            .child(ui::heading(
                "谁可以连接这台设备",
                "同一账号下的控制端已有权限。可额外允许其他已注册账号访问。",
                palette,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(CONTENT_ROW_GAP))
                    .child(div().flex_1().min_w_0().child(self.sharing.email.clone()))
                    .child(
                        content_button("allow-host-user", "允许访问", true, enabled, palette)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if !enabled {
                                    return;
                                }
                                let username = view.sharing.email.read(cx).value().to_owned();
                                if valid_email(&username) {
                                    view.request_sharing(SharingRequest::Set {
                                        username,
                                        allowed: true,
                                    });
                                } else {
                                    view.sharing.error = Some("请输入已注册的邮箱账号。".into());
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        content_button("refresh-host-users", "刷新", false, enabled, palette)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.request_sharing(SharingRequest::List);
                                cx.notify();
                            })),
                    ),
            )
            .when(self.sharing.pending, |card| card.child("正在更新访问权限…"))
            .when_some(self.sharing.error.clone(), |card, error| {
                card.child(div().text_color(rgb(palette.danger)).child(error))
            })
            .children(
                self.sharing
                    .users
                    .iter()
                    .enumerate()
                    .map(|(index, username)| {
                        let username = username.clone();
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(CONTENT_ROW_GAP))
                            .child(div().min_w_0().truncate().child(username.clone()))
                            .child(
                                content_button(
                                    ("revoke-host-user", index),
                                    "撤销访问",
                                    false,
                                    enabled,
                                    palette,
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        view.request_sharing(SharingRequest::Set {
                                            username: username.clone(),
                                            allowed: false,
                                        });
                                        cx.notify();
                                    },
                                )),
                            )
                    }),
            )
    }
}

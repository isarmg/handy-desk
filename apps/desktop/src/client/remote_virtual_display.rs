use super::{
    ManagementPanel, Reply,
    virtual_display_controls::{form, project},
};
use crate::{dashboard as ui, theme::Palette};
use gpui::{Context, Div, div, prelude::*, px, rgb};
use librustdesk::gpui_session;

pub(super) struct Editor {
    device_id: String,
    endpoint: Option<String>,
    result: Option<Result<form::State, String>>,
}

impl ManagementPanel {
    fn remote_virtual_editor(&self, device_id: &str) -> Option<&Editor> {
        self.remote_virtual_display
            .as_ref()
            .filter(|editor| editor.device_id == device_id)
    }

    pub(super) fn remote_virtual_display_pending(&self, device_id: &str) -> bool {
        self.remote_virtual_editor(device_id)
            .is_some_and(|editor| editor.result.is_none())
    }

    fn can_manage_remote_virtual_displays(&self, device_id: &str) -> bool {
        self.connectable_status().is_some()
            && !self.has_viewer(device_id)
            && self.output_query.as_deref() != Some(device_id)
    }

    fn toggle_remote_virtual_display(&mut self, device_id: &str, cx: &mut Context<Self>) {
        if self
            .remote_virtual_display
            .as_ref()
            .is_some_and(|editor| editor.result.is_none())
        {
            return;
        }
        if self.remote_virtual_editor(device_id).is_some() {
            self.remote_virtual_display = None;
        } else if self.can_manage_remote_virtual_displays(device_id) {
            let field = self.direct_address.read(cx);
            if field.is_composing() {
                return;
            }
            let address = field.value().trim();
            self.remote_virtual_display = Some(Editor {
                device_id: device_id.to_owned(),
                endpoint: (!address.is_empty()).then(|| address.to_owned()),
                result: None,
            });
            self.request_remote_virtual_display(None);
        }
        cx.notify();
    }

    fn request_remote_virtual_display(&mut self, count: Option<u32>) {
        let Some(editor) = &mut self.remote_virtual_display else {
            return;
        };
        editor.result = None;
        let device_id = editor.device_id.clone();
        let endpoint = editor.endpoint.clone();
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        self.runtime.spawn(async move {
            let result =
                gpui_session::remote_virtual_displays(&device_id, endpoint.as_deref(), count)
                    .await
                    .map(|state| project(&state))
                    .map_err(|error| format!("{error:#}"));
            let _ = sender.send(Reply::RemoteVirtualDisplay(result));
            wake.notify_one();
        });
    }

    pub(super) fn finish_remote_virtual_display(&mut self, result: Result<form::State, String>) {
        if let Some(editor) = &mut self.remote_virtual_display {
            editor.result = Some(result);
        }
    }

    fn step_remote_virtual_displays(
        &mut self,
        device_id: &str,
        increase: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage_remote_virtual_displays(device_id) {
            return;
        }
        let Some(next) = self
            .remote_virtual_editor(device_id)
            .and_then(|editor| editor.result.as_ref())
            .and_then(|result| result.as_ref().ok())
            .and_then(|state| state.configuration_step(increase, false))
        else {
            return;
        };
        self.request_remote_virtual_display(Some(next.count));
        cx.notify();
    }

    pub(super) fn render_remote_virtual_display_action(
        &self,
        device_id: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let expanded = self.remote_virtual_editor(device_id).is_some();
        let pending = self
            .remote_virtual_display
            .as_ref()
            .is_some_and(|editor| editor.result.is_none());
        let enabled = !pending && (expanded || self.can_manage_remote_virtual_displays(device_id));
        let device_id = device_id.to_owned();
        ui::button(
            "peer-virtual-display",
            if expanded {
                "收起虚拟屏"
            } else {
                "虚拟屏设置"
            },
            false,
            enabled,
            palette,
        )
        .min_h(px(24.))
        .py_0()
        .px_2()
        .text_size(px(12.))
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            if enabled {
                view.toggle_remote_virtual_display(&device_id, cx);
            }
        }))
    }

    pub(super) fn render_remote_virtual_display(
        &self,
        device_id: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let editor = self.remote_virtual_editor(device_id)?;
        let panel = div()
            .id("remote-virtual-display-editor")
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_lg()
            .bg(rgb(palette.page))
            .p_2()
            .text_size(px(12.))
            .on_click(|_, _, cx| cx.stop_propagation());
        Some(match &editor.result {
            None => panel
                .text_color(rgb(palette.muted))
                .child("正在处理虚拟屏设置…"),
            Some(Err(error)) => panel.text_color(rgb(palette.danger)).child(error.clone()),
            Some(Ok(state)) => {
                let enabled = self.can_manage_remote_virtual_displays(device_id);
                let device_id = device_id.to_owned();
                panel
                    .child(form::count_controls(
                        Some(state.configured_count),
                        enabled && state.configuration_step(false, false).is_some(),
                        enabled && state.configuration_step(true, false).is_some(),
                        28.,
                        palette,
                        cx.listener(move |view, increase: &bool, _, cx| {
                            cx.stop_propagation();
                            view.step_remote_virtual_displays(&device_id, *increase, cx);
                        }),
                    ))
                    .when(
                        !state.message.is_empty() && state.status != "ready",
                        |panel| {
                            panel.child(
                                div()
                                    .text_color(rgb(palette.muted))
                                    .child(state.message.clone()),
                            )
                        },
                    )
            }
        })
    }
}

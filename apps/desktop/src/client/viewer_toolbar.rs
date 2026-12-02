use super::{
    bitrate_controls::BitrateEditor, resolution_controls::ResolutionEditor,
    toolbar_controls::ToolbarMenu, window_chrome,
};
use crate::{
    dashboard as ui,
    remote_video::{RemoteVideo, VideoState},
    theme,
};
use gpui::{
    Context, Entity, Focusable, IntoElement, MouseButton, Render, Subscription, Window,
    WindowControlArea, div, prelude::*, px, rgb,
};

pub(super) struct ViewerToolbar {
    pub(super) video: Entity<RemoteVideo>,
    pub(super) video_state: VideoState,
    pub(super) sidebar_visible: bool,
    pub(super) toolbar_menu: Option<ToolbarMenu>,
    pub(super) bitrate: BitrateEditor,
    pub(super) resolution: ResolutionEditor,
    statistics: Statistics,
    _subscription: Subscription,
}

impl ViewerToolbar {
    pub(super) fn new(
        video: Entity<RemoteVideo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let video_state = video.read(cx).state();
        let subscription = cx.subscribe_in(
            &video,
            window,
            |view: &mut Self, _, state: &VideoState, window, cx| {
                if view.video_state.connected && !state.connected && window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
                view.sync_bitrate_editor(state);
                view.video_state = state.clone();
                cx.notify();
            },
        );
        Self {
            video,
            video_state,
            sidebar_visible: false,
            toolbar_menu: None,
            bitrate: BitrateEditor::new(cx),
            resolution: ResolutionEditor::new(cx),
            statistics: Statistics::Compact,
            _subscription: subscription,
        }
    }
}

impl Render for ViewerToolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(window.appearance());
        let expanded = window.is_fullscreen() && self.sidebar_visible;
        div()
            .id("management-menu")
            .w_full()
            .flex_shrink_0()
            .relative()
            .occlude()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .when(expanded, |menu| {
                menu.p_3().child(theme::surface(
                    rgb(palette.panel),
                    Some(rgb(palette.border)),
                    theme::PANEL_EXTENT,
                ))
            })
            .child(self.render_session_toolbar(window, cx))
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

impl ViewerToolbar {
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
            .min_w_0()
            .gap_1()
            .when(!fullscreen, |toolbar| toolbar.px_3().pb_1())
            .when(fullscreen, |toolbar| toolbar.child(toggle));
        if fullscreen && !self.sidebar_visible {
            return toolbar;
        }
        let state = &self.video_state;
        let summary = session_statistics(state, self.statistics);
        toolbar
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(if fullscreen {
                        theme::CONTROL_HEIGHT
                    } else {
                        32.
                    }))
                    .gap_2()
                    .child(window_chrome::traffic_lights(fullscreen))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(24.))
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
                        ui::button(
                            "session-fullscreen",
                            if fullscreen { "退出全屏" } else { "全屏" },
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
            .child(
                div()
                    .id("session-menu-actions")
                    .flex()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(self.render_display_dropdown(window, cx))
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
                    ),
            )
            .when(!state.notice.is_empty(), |toolbar| {
                toolbar.child(
                    div()
                        .id("session-notice")
                        .min_w_0()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(rgb(palette.muted))
                        .whitespace_normal()
                        .child(state.notice.clone()),
                )
            })
            .when(!summary.is_empty(), |toolbar| {
                toolbar.child(
                    div()
                        .id("session-statistics-text")
                        .min_w_0()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(rgb(palette.muted))
                        .whitespace_normal()
                        .child(summary),
                )
            })
    }
}

#[cfg(test)]
mod tests {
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
}

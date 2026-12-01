use crate::theme::{self, Palette};
use gpui::{Div, FontWeight, Stateful, div, prelude::*, px, rgb};

pub fn card_columns(width: f32) -> u16 {
    ((width + 16.) / 252.).floor().clamp(1., 4.) as u16
}

pub fn peer_status(online: Option<bool>) -> &'static str {
    match online {
        Some(true) => "在线",
        Some(false) => "离线",
        None => "状态未知",
    }
}

pub fn card(palette: Palette) -> Div {
    div()
        .relative()
        .min_w_0()
        .flex_shrink_0()
        .p_5()
        .flex()
        .flex_col()
        .gap_4()
        .child(theme::surface(
            rgb(palette.panel),
            Some(rgb(palette.border)),
            theme::PANEL_EXTENT,
        ))
}

pub fn button(
    id: impl Into<gpui::ElementId>,
    label: &str,
    primary: bool,
    enabled: bool,
    palette: Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .min_h(px(theme::CONTROL_HEIGHT))
        .px_4()
        .py_2()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(if primary {
            palette.on_accent
        } else {
            palette.text
        }))
        .opacity(if enabled { 1. } else { 0.45 })
        .child(theme::surface(
            rgb(if primary {
                palette.accent
            } else {
                palette.panel
            }),
            (!primary).then_some(rgb(palette.border)),
            theme::CONTROL_EXTENT,
        ))
        .child(label.to_owned())
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.opacity(0.85))
                .active(|style| style.opacity(0.65))
                .when(
                    !cfg!(any(target_os = "android", target_os = "ios")),
                    |button| {
                        button
                            .focusable()
                            .tab_index(0)
                            .focus(|style| style.opacity(0.75))
                    },
                )
        })
}

pub fn badge(label: &str, color: u32, background: u32) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_1()
        .rounded_full()
        .bg(rgb(background))
        .text_size(px(12.))
        .text_color(rgb(color))
        .child(div().size(px(6.)).rounded_full().bg(rgb(color)))
        .child(label.to_owned())
}

pub fn heading(title: &str, subtitle: &str, palette: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_owned()),
        )
        .when(!subtitle.is_empty(), |heading| {
            heading.child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(palette.muted))
                    .child(subtitle.to_owned()),
            )
        })
}

pub fn monitor(palette: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .w(px(54.))
                .h(px(34.))
                .rounded_md()
                .border_2()
                .border_color(rgb(palette.muted))
                .p_1()
                .child(div().size_full().rounded_sm().bg(rgb(palette.accent_soft))),
        )
        .child(div().w(px(2.)).h(px(6.)).bg(rgb(palette.muted)))
        .child(
            div()
                .w(px(22.))
                .h(px(2.))
                .rounded_full()
                .bg(rgb(palette.muted)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_cards_reflow_and_unknown_status_stays_distinct() {
        assert_eq!(card_columns(328.), 1);
        assert_eq!(card_columns(608.), 2);
        assert_eq!(card_columns(992.), 4);
        assert_eq!(card_columns(2400.), 4);
        assert_eq!(peer_status(None), "状态未知");
        assert_eq!(peer_status(Some(false)), "离线");
        assert_eq!(peer_status(Some(true)), "在线");
    }
}

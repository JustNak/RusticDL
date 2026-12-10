//! Shared chrome for fixed-size browser capture popups.
//! `gpui-component::TitleBar` always draws min/max/close on Windows. These
//! popups only need a drag bar and close control; on macOS the native red
//! traffic light owns close and the title clears the traffic-light inset.

#[cfg(not(target_os = "macos"))]
use std::rc::Rc;

#[cfg(not(target_os = "macos"))]
use gpui::StatefulInteractiveElement;
use gpui::{
    div, px, App, ClickEvent, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled,
    Window, WindowControlArea,
};
use gpui_component::{h_flex, ActiveTheme, StyledExt};
#[cfg(not(target_os = "macos"))]
use gpui_component::{Icon, IconName, Sizable};

pub const POPUP_TITLE_BAR_H: f32 = 34.0;
/// Left padding on macOS so the popup title never collides with native traffic lights.
#[cfg(any(target_os = "macos", test))]
pub const MACOS_POPUP_TITLE_LEFT_PAD: f32 = 76.0;

/// Close-only title bar with drag region (no minimize / maximize).
pub fn themed_popup_title_bar(
    title: impl Into<String>,
    #[cfg_attr(target_os = "macos", allow(unused_variables))] on_close: impl Fn(&ClickEvent, &mut Window, &mut App)
        + 'static,
    cx: &App,
) -> impl IntoElement {
    let title = title.into();
    let theme = cx.theme().clone();

    let bar = h_flex()
        .id("popup-title-bar")
        .w_full()
        .h(px(POPUP_TITLE_BAR_H))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(theme.title_bar_border)
        .bg(theme.title_bar);

    #[cfg(target_os = "macos")]
    let bar = bar.pl(px(MACOS_POPUP_TITLE_LEFT_PAD)).pr_3();
    #[cfg(not(target_os = "macos"))]
    let bar = bar.pl_3();

    let bar = bar.child(
        div()
            .id("popup-title-drag")
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(MouseButton::Left, |_, window, _| {
                window.start_window_move();
            })
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child(title),
            ),
    );

    #[cfg(not(target_os = "macos"))]
    let bar = {
        let on_close: Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)> = Rc::new(on_close);
        let danger = theme.danger;
        let danger_fg = theme.danger_foreground;
        let danger_active = theme.danger_active;
        bar.child(
            div()
                .id("popup-close")
                .flex()
                .w(px(POPUP_TITLE_BAR_H))
                .h_full()
                .flex_shrink_0()
                .justify_center()
                .items_center()
                .text_color(theme.foreground)
                .window_control_area(WindowControlArea::Close)
                .cursor_pointer()
                .hover(move |s| s.bg(danger).text_color(danger_fg))
                .active(move |s| s.bg(danger_active).text_color(danger_fg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |ev, window, cx| {
                    cx.stop_propagation();
                    (on_close)(ev, window, cx);
                })
                .child(Icon::new(IconName::WindowClose).small()),
        )
    };

    bar
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_popup_title_inset_clears_traffic_lights() {
        assert!(MACOS_POPUP_TITLE_LEFT_PAD >= 72.0);
    }
}

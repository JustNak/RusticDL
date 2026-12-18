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

/// Height of the AppKit standard window button frame (close/miniaturize/zoom).
/// GPUI 0.2.2 reads it from the close button frame at runtime.
pub const MACOS_TRAFFIC_LIGHT_FRAME_H: f32 = 14.0;

/// Left inset of the traffic lights, unchanged from gpui-component's default.
pub const MACOS_TRAFFIC_LIGHT_X: f32 = 9.0;

/// traffic_light_position.y that vertically centers the macOS traffic lights
/// in a custom title bar of height title_bar_h.
///
/// GPUI 0.2.2 (platform/mac/window.rs, move_traffic_light) places each button
/// at AppKit origin y = titlebar_height - y - button_height inside the title
/// bar container, whose origin is bottom-left. So the button's top edge sits
/// y points below the top of the window, and its center sits at
/// y + button_height / 2. Centering means y = (title_bar_h - button_height) / 2.
pub fn macos_traffic_light_y(title_bar_h: f32) -> f32 {
    ((title_bar_h - MACOS_TRAFFIC_LIGHT_FRAME_H) / 2.0).max(0.0)
}

/// Centered traffic light position for a custom title bar of height title_bar_h.
pub fn macos_traffic_light_position(title_bar_h: f32) -> gpui::Point<gpui::Pixels> {
    gpui::point(
        gpui::px(MACOS_TRAFFIC_LIGHT_X),
        gpui::px(macos_traffic_light_y(title_bar_h)),
    )
}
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

    #[test]
    fn macos_traffic_lights_are_vertically_centered_in_each_title_bar() {
        // Popup title bar: 34 pt tall, 14 pt button frame -> y = 10.
        assert_eq!(
            macos_traffic_light_y(POPUP_TITLE_BAR_H),
            (POPUP_TITLE_BAR_H - MACOS_TRAFFIC_LIGHT_FRAME_H) / 2.0
        );
        assert_eq!(macos_traffic_light_y(POPUP_TITLE_BAR_H), 10.0);
        // Main window title bar: 48 pt tall -> y = 17.
        let main = crate::app::title_bar::MAIN_TITLE_BAR_H;
        assert_eq!(main, 48.0);
        assert_eq!(
            macos_traffic_light_y(main),
            (main - MACOS_TRAFFIC_LIGHT_FRAME_H) / 2.0
        );
        assert_eq!(macos_traffic_light_y(main), 17.0);

        // GPUI puts the button's top edge y pt below the window top, so the
        // button center is at y + frame/2 and must equal half the bar height.
        for bar_h in [POPUP_TITLE_BAR_H, main] {
            let position = macos_traffic_light_position(bar_h);
            assert_eq!(position.x, gpui::px(MACOS_TRAFFIC_LIGHT_X));
            assert_eq!(position.y, gpui::px(macos_traffic_light_y(bar_h)));
            let center = macos_traffic_light_y(bar_h) + MACOS_TRAFFIC_LIGHT_FRAME_H / 2.0;
            assert_eq!(
                center,
                bar_h / 2.0,
                "traffic lights centered in {bar_h} pt bar"
            );
        }
        // The old gpui-component default left the center at 9 + 7 = 16 pt.
        assert_eq!(9.0 + MACOS_TRAFFIC_LIGHT_FRAME_H / 2.0, 16.0);
    }

    #[test]
    fn macos_windows_use_centered_traffic_light_positions() {
        let main = include_str!("main.rs").replace("\r\n", "\n");
        assert!(
            main.contains(
                "opts.traffic_light_position = Some(\n                                    crate::browser_popup_chrome::macos_traffic_light_position(\n                                        app::title_bar::MAIN_TITLE_BAR_H,\n                                    ),\n                                );"
            ),
            "main.rs must set traffic_light_position from macos_traffic_light_position(MAIN_TITLE_BAR_H)"
        );
        let popup = include_str!("prompt_window/open.rs").replace("\r\n", "\n");
        assert!(
            popup.contains(
                "traffic_light_position: Some(\n                    crate::browser_popup_chrome::macos_traffic_light_position(\n                        crate::browser_popup_chrome::POPUP_TITLE_BAR_H,\n                    ),\n                ),"
            ),
            "prompt_window/open.rs must set traffic_light_position from macos_traffic_light_position(POPUP_TITLE_BAR_H)"
        );
        assert!(
            !popup.contains("traffic_light_position: Some(gpui::point(px(9.0), px(9.0)))"),
            "capture popups must not keep the (9, 9) traffic light position"
        );
    }
}

use gpui::{
    anchored, deferred, div, hsla, point, prelude::FluentBuilder, px, rgb, Bounds, BoxShadow,
    Corner, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled,
};
use gpui_component::{h_flex, v_flex, Icon, Sizable, StyledExt, Theme};

use crate::settings::ThemePreset;

/// Popover chrome. Stock Default Dark paints `theme.accent == theme.secondary`
/// (`#171717`), so using accent as the row hover would be invisible on the
/// fill. Default / Customize (and any theme where accent equals fill) use the
/// Default hover token instead; named presets keep `theme.accent`.
#[derive(Clone, Copy)]
pub(crate) struct LogoMenuPalette {
    pub fill: Hsla,
    pub hover: Hsla,
    pub border: Hsla,
    pub separator: Hsla,
}

pub(crate) fn logo_menu_palette(theme: &Theme, preset: ThemePreset) -> LogoMenuPalette {
    let is_dark = theme.is_dark();
    let fill = if is_dark {
        theme.secondary
    } else {
        theme.background
    };
    let default_hover: Hsla = rgb(if is_dark { 0x262626 } else { 0xeaeaea }).into();
    let hover =
        if matches!(preset, ThemePreset::Default | ThemePreset::Custom) || theme.accent == fill {
            default_hover
        } else {
            theme.accent
        };
    let default_chrome = preset == ThemePreset::Default;
    LogoMenuPalette {
        fill,
        hover,
        border: if default_chrome {
            rgb(if is_dark { 0x2e2e2e } else { 0xe5e5e5 }).into()
        } else {
            theme.border
        },
        separator: if default_chrome {
            rgb(if is_dark { 0x2a2a2a } else { 0xeeeeee }).into()
        } else {
            theme.border
        },
    }
}

pub(crate) fn logo_menu_separator(color: Hsla) -> impl IntoElement {
    div().h(px(1.)).mx(px(4.)).my(px(5.)).w_full().bg(color)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn logo_menu_row(
    id: &'static str,
    icon: Icon,
    icon_color: Hsla,
    label: SharedString,
    label_color: Hsla,
    medium: bool,
    hover: Hsla,
    disabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let (icon_color, label_color) = if disabled {
        (icon_color.opacity(0.45), label_color.opacity(0.45))
    } else {
        (icon_color, label_color)
    };
    h_flex()
        .id(id)
        .h(px(32.))
        .px(px(10.))
        .rounded(px(6.))
        .w_full()
        .items_center()
        .gap(px(10.))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(on_click)
        })
        .child(
            div()
                .size(px(16.))
                .flex_shrink_0()
                .child(icon.with_size(px(16.)).text_color(icon_color)),
        )
        .child(
            div()
                .text_sm()
                .when(medium, |el| el.font_medium())
                .when(!medium, |el| el.font_normal())
                .text_color(label_color)
                .child(label),
        )
}

/// Shared popover chrome: 10px radius, 6px pad, subtle border, dual shadow.
pub(crate) fn popover_menu_panel(
    id: &'static str,
    width: Pixels,
    palette: LogoMenuPalette,
    is_dark: bool,
) -> gpui::Stateful<gpui::Div> {
    v_flex()
        .id(id)
        .w(width)
        .min_w(width)
        .p(px(6.))
        .rounded(px(10.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.fill)
        .shadow(vec![
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, if is_dark { 0.70 } else { 0.16 }),
                offset: point(px(0.), px(12.)),
                blur_radius: px(32.),
                spread_radius: px(-8.),
            },
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, if is_dark { 0.40 } else { 0.06 }),
                offset: point(px(0.), px(2.)),
                blur_radius: px(6.),
                spread_radius: px(0.),
            },
        ])
        .occlude()
}

/// Attach ~5px below a trigger corner. `anchored()` names the popover's own
/// corner, so BottomLeft maps to TopLeft (hangs below, left-aligned).
pub(crate) fn popover_menu_overlay(
    trigger_bounds: Option<Bounds<Pixels>>,
    trigger_anchor: Corner,
    child: impl IntoElement,
) -> impl IntoElement {
    let popover_anchor = match trigger_anchor {
        Corner::BottomRight | Corner::TopRight => Corner::TopRight,
        _ => Corner::TopLeft,
    };
    let position = trigger_bounds.map(|bounds| {
        let origin = match trigger_anchor {
            Corner::BottomRight | Corner::TopRight => point(
                bounds.origin.x + bounds.size.width,
                bounds.origin.y + bounds.size.height,
            ),
            _ => point(bounds.origin.x, bounds.origin.y + bounds.size.height),
        };
        origin + point(px(0.), px(5.))
    });
    deferred(
        anchored()
            .anchor(popover_anchor)
            .when_some(position, |el, pos| el.position(pos))
            .snap_to_window_with_margin(px(8.))
            .child(child),
    )
    .with_priority(1)
}

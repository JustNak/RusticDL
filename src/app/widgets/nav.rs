use gpui::{
    div, prelude::FluentBuilder, px, App, Context, FontWeight, Hsla, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled,
};
use gpui_component::{h_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt};

use super::super::filter::FilterKind;
use super::super::settings_category::SettingsCategory;
use super::super::DownloadApp;
use crate::appearance::{connected_chrome, preset_chrome};
use crate::download::FileTypeKind;

/// Nav item fills. A preset (not Default or Customize) paints the active item
/// with its `navsel` token and an accent marker; otherwise today's fills.
struct NavFill {
    bg: Hsla,
    hover: Hsla,
    marker: Option<Hsla>,
}

impl NavFill {
    fn new(active: bool, cx: &App) -> Self {
        Self::build(active, false, cx)
    }

    fn queue(active: bool, cx: &App) -> Self {
        Self::build(active, true, cx)
    }

    fn build(active: bool, connected: bool, cx: &App) -> Self {
        let theme = cx.theme();
        if connected {
            let chrome = connected_chrome(cx);
            if !active {
                return Self {
                    bg: theme.transparent,
                    hover: chrome.nav_hover,
                    marker: None,
                };
            }
            return Self {
                bg: chrome.nav_active,
                hover: chrome.nav_active,
                marker: preset_chrome(cx).map(|c| c.accent),
            };
        }
        let idle_hover = theme.secondary.opacity(0.45);
        if !active {
            return Self {
                bg: theme.transparent,
                hover: idle_hover,
                marker: None,
            };
        }
        match preset_chrome(cx) {
            Some(chrome) => Self {
                bg: chrome.nav_active,
                hover: chrome.nav_active,
                marker: Some(chrome.accent),
            },
            None => {
                let dark = theme.is_dark();
                Self {
                    bg: theme.secondary.opacity(if dark { 0.55 } else { 0.85 }),
                    hover: theme.secondary.opacity(if dark { 0.65 } else { 0.95 }),
                    marker: None,
                }
            }
        }
    }
}

/// 2 px accent bar in the sidebar gutter, left of the active nav item.
fn active_marker(accent: Hsla) -> impl IntoElement {
    div()
        .absolute()
        .left(px(-8.))
        .top(px(6.))
        .bottom(px(6.))
        .w(px(2.))
        .rounded(px(2.))
        .bg(accent)
}

pub(crate) fn format_nav_count(count: i32) -> SharedString {
    if count > 999 {
        "999+".into()
    } else {
        count.to_string().into()
    }
}

pub(crate) fn nav_item(
    label: &'static str,
    filter: FilterKind,
    count: i32,
    active: bool,
    cx: &mut Context<DownloadApp>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let fill = NavFill::queue(active, cx);
    let fg = if active {
        theme.sidebar_accent_foreground
    } else {
        theme.sidebar_foreground
    };
    let icon_color = if active {
        theme.sidebar_primary
    } else {
        theme.muted_foreground
    };
    let count_color = if active {
        theme.muted_foreground
    } else {
        theme.sidebar_foreground.opacity(0.9)
    };

    h_flex()
        .id(SharedString::from(format!("nav-{label}")))
        .h(px(36.))
        .px_2()
        .gap_2()
        .items_center()
        .rounded(theme.radius)
        .relative()
        .bg(fill.bg)
        .hover(|s| s.bg(fill.hover))
        .when_some(fill.marker, |el, accent| el.child(active_marker(accent)))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.select_filter(filter, window, cx);
        }))
        .child(
            Icon::new(filter.nav_icon())
                .with_size(px(15.))
                .text_color(icon_color),
        )
        .child(
            div()
                .flex_1()
                .text_sm()
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(fg)
                .child(label),
        )
        .when(count >= 0, |el| {
            el.child(
                div()
                    .text_xs()
                    .font_medium()
                    .text_color(count_color)
                    .child(format_nav_count(count)),
            )
        })
}

pub(crate) fn library_parent_nav(
    count: i32,
    active: bool,
    expanded: bool,
    cx: &mut Context<DownloadApp>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let fill = NavFill::queue(active, cx);
    let fg = if active {
        theme.sidebar_accent_foreground
    } else {
        theme.sidebar_foreground
    };
    let icon_color = if active {
        theme.sidebar_primary
    } else {
        theme.muted_foreground
    };
    let count_color = if active {
        theme.muted_foreground
    } else {
        theme.sidebar_foreground.opacity(0.9)
    };

    h_flex()
        .id("nav-All downloads")
        .h(px(36.))
        .px_2()
        .gap_1()
        .items_center()
        .rounded(theme.radius)
        .relative()
        .bg(fill.bg)
        .hover(|s| s.bg(fill.hover))
        .when_some(fill.marker, |el, accent| el.child(active_marker(accent)))
        .child(
            h_flex()
                .id("nav-library-toggle")
                .size(px(18.))
                .items_center()
                .justify_center()
                .rounded(theme.radius)
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary.opacity(0.55)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_sidebar_library(cx);
                }))
                .child(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .with_size(px(12.))
                    .text_color(theme.muted_foreground),
                ),
        )
        .child(
            h_flex()
                .id("nav-All downloads-select")
                .flex_1()
                .h_full()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.select_filter(FilterKind::All, window, cx);
                }))
                .child(
                    Icon::new(FilterKind::All.nav_icon())
                        .with_size(px(15.))
                        .text_color(icon_color),
                )
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(fg)
                        .child("All downloads"),
                )
                .when(count >= 0, |el| {
                    el.child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(count_color)
                            .child(format_nav_count(count)),
                    )
                }),
        )
}

pub(crate) fn type_nav_item(
    kind: FileTypeKind,
    count: i32,
    active: bool,
    cx: &mut Context<DownloadApp>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let fill = NavFill::queue(active, cx);
    let fg = if active {
        theme.sidebar_accent_foreground
    } else {
        theme.sidebar_foreground
    };
    let icon_color = if active {
        theme.sidebar_primary
    } else {
        theme.muted_foreground
    };
    let count_color = if active {
        theme.muted_foreground
    } else {
        theme.sidebar_foreground.opacity(0.9)
    };
    let label = kind.label();

    h_flex()
        .id(SharedString::from(format!("nav-type-{label}")))
        .h(px(32.))
        .pl(px(22.))
        .pr_2()
        .gap_2()
        .items_center()
        .rounded(theme.radius)
        .relative()
        .bg(fill.bg)
        .hover(|s| s.bg(fill.hover))
        .when_some(fill.marker, |el, accent| el.child(active_marker(accent)))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.select_filter(FilterKind::FileType(kind), window, cx);
        }))
        .child(
            Icon::empty()
                .path(kind.icon_path())
                .with_size(px(14.))
                .text_color(icon_color),
        )
        .child(
            div()
                .flex_1()
                .text_sm()
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(fg)
                .child(label),
        )
        .child(
            div()
                .text_xs()
                .font_medium()
                .text_color(count_color)
                .child(format_nav_count(count)),
        )
}

pub(crate) fn settings_nav_item(
    category: SettingsCategory,
    active: bool,
    cx: &mut Context<DownloadApp>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let label = category.label();
    let fill = NavFill::new(active, cx);
    let fg = if active {
        theme.sidebar_accent_foreground
    } else {
        theme.sidebar_foreground
    };
    let icon_color = if active {
        theme.sidebar_primary
    } else {
        theme.muted_foreground
    };

    h_flex()
        .id(SharedString::from(format!("settings-nav-{label}")))
        .h(px(36.))
        .px_2()
        .gap_2()
        .items_center()
        .rounded(theme.radius)
        .relative()
        .bg(fill.bg)
        .hover(|s| s.bg(fill.hover))
        .when_some(fill.marker, |el, accent| el.child(active_marker(accent)))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            if this.settings_category != category {
                this.settings_category = category;
                cx.notify();
            }
        }))
        .child(
            Icon::new(category.icon())
                .with_size(px(15.))
                .text_color(icon_color),
        )
        .child(
            div()
                .flex_1()
                .text_sm()
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(fg)
                .child(label),
        )
}

#[cfg(test)]
mod tests {
    use super::format_nav_count;

    #[test]
    fn nav_count_shows_exact_value_up_to_999() {
        assert_eq!(format_nav_count(0).as_ref(), "0");
        assert_eq!(format_nav_count(42).as_ref(), "42");
        assert_eq!(format_nav_count(999).as_ref(), "999");
    }

    #[test]
    fn nav_count_caps_above_999() {
        assert_eq!(format_nav_count(1000).as_ref(), "999+");
        assert_eq!(format_nav_count(12_345).as_ref(), "999+");
    }
}

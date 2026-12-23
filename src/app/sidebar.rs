use gpui::{
    anchored, canvas, deferred, div, hsla, img, point, prelude::FluentBuilder, px, rgb, BoxShadow,
    Context, Corner, Hsla, InteractiveElement, IntoElement, MouseButton, ObjectFit, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, StyledImage, Window, WindowControlArea,
};
use gpui_component::{
    button::{Button, ButtonCustomVariant, ButtonVariants},
    divider::Divider,
    h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, Sizable, StyledExt, Theme,
};

use super::filter::FilterKind;
use super::layout::sidebar_on_right;
use super::settings_category::SettingsCategory;
use super::widgets::{library_parent_nav, nav_item, settings_nav_item, type_nav_item};
use super::DownloadApp;
use crate::appearance::{connected_chrome, sidebar_brand_logo};
use crate::branding::{APP_LOGO_DARK, APP_LOGO_LIGHT, APP_NAME};
use crate::download::FileTypeKind;
use crate::format::{count_jobs, count_jobs_by_type};
use crate::settings::ThemePreset;

/// Matches the main-pane title bar so brand and toolbar share one horizontal band.
const SIDEBAR_BRAND_H: f32 = 48.0;

fn logo_menu_separator(color: Hsla) -> impl IntoElement {
    div().h(px(1.)).mx(px(4.)).my(px(5.)).w_full().bg(color)
}

#[allow(clippy::too_many_arguments)]
fn logo_menu_row(
    id: &'static str,
    icon: Icon,
    icon_color: Hsla,
    label: SharedString,
    label_color: Hsla,
    medium: bool,
    hover: Hsla,
    disabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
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
        .when(disabled, |el| el.opacity(0.55))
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

impl DownloadApp {
    fn sidebar_frame(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = cx.theme().clone();
        let sidebar_w = self.settings.ui_density.sidebar_w();
        let on_right = sidebar_on_right();
        let connected = self.filter != FilterKind::Settings;
        v_flex()
            .w(px(sidebar_w))
            .flex_shrink_0()
            .h_full()
            .bg(if connected {
                connected_chrome(cx).shell
            } else {
                theme.sidebar
            })
            .when(!connected && on_right, |el| el.border_l_1())
            .when(!connected && !on_right, |el| el.border_r_1())
            .when(!connected, |el| el.border_color(theme.sidebar_border))
            .child(self.render_sidebar_brand(window, cx))
    }

    fn render_sidebar_brand(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let logo_menu_open = self.logo_menu_open;
        let view = cx.entity();
        let is_dark = theme.is_dark();
        let logo_img = match sidebar_brand_logo(is_dark) {
            Some((image, evicted)) => {
                if let Some(old) = evicted {
                    let _ = window.drop_image(old);
                }
                img(image)
                    .w(px(32.))
                    .h(px(32.))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element()
            }
            None => img(if is_dark {
                APP_LOGO_DARK
            } else {
                APP_LOGO_LIGHT
            })
            .w(px(32.))
            .h(px(32.))
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        };
        let update_icon_color: Hsla = rgb(if is_dark { 0x60a5fa } else { 0x1d4ed8 }).into();
        let update_icon_fill_alpha = if is_dark { 0.18 } else { 0.12 };
        let update_icon_border_alpha = if is_dark { 0.45 } else { 0.40 };
        let update_icon_fill = update_icon_color.opacity(update_icon_fill_alpha);
        let update_icon_fill_hover = update_icon_color.opacity(update_icon_fill_alpha + 0.10);
        let update_icon_border = update_icon_color.opacity(update_icon_border_alpha);
        let update_icon_opacity = self.update_icon_pulse_opacity;

        h_flex()
            .id("sidebar-brand")
            .h(px(SIDEBAR_BRAND_H))
            .px_3()
            .gap(px(4.))
            .flex_shrink_0()
            .items_center()
            .w_full()
            .overflow_hidden()
            .window_control_area(WindowControlArea::Drag)
            .child(
                div()
                    .relative()
                    .child(
                        canvas(
                            {
                                let view = view.clone();
                                move |bounds, _, cx| {
                                    view.update(cx, |app, _| {
                                        app.logo_menu_trigger_bounds = Some(bounds);
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        Button::new("app-brand-menu")
                            .ghost()
                            .compact()
                            .when(!self.logo_menu_open, |el| el.tooltip("App menu"))
                            .on_mouse_down(MouseButton::Left, {
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.logo_menu_open = !logo_menu_open;
                                    cx.notify();
                                })
                            })
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div().w(px(32.)).h(px(32.)).flex_shrink_0().child(logo_img),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_semibold()
                                            .text_color(theme.sidebar_foreground)
                                            .overflow_hidden()
                                            .child(APP_NAME),
                                    ),
                            ),
                    )
                    .when(self.logo_menu_open, |el| {
                        el.child(self.render_logo_menu_overlay(cx))
                    }),
            )
            .when_some(self.available_update.as_ref(), |el, info| {
                let update_busy = self.update_busy;
                el.child(
                    Button::new("sidebar-update-available")
                        .custom(ButtonCustomVariant::new(cx))
                        .compact()
                        .w(px(24.))
                        .h(px(24.))
                        .p_0()
                        .flex_shrink_0()
                        .disabled(update_busy)
                        .tooltip(if update_busy {
                            "Updating…".to_string()
                        } else {
                            format!("Update to v{}", info.latest_version)
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.update_busy {
                                return;
                            }
                            if let Some(info) = this.available_update.clone() {
                                this.begin_apply_update(info, cx);
                                if this.update_status.as_ref().is_some_and(|s| s.is_error()) {
                                    this.open_settings_about(window, cx);
                                }
                            }
                        }))
                        .child(
                            div()
                                .id("sidebar-update-badge")
                                .w(px(22.))
                                .h(px(22.))
                                .rounded_full()
                                .border_1()
                                .border_color(update_icon_border)
                                .bg(update_icon_fill)
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(!update_busy, |el| {
                                    el.hover(move |s| s.bg(update_icon_fill_hover))
                                })
                                .opacity(if update_busy {
                                    0.55
                                } else {
                                    update_icon_opacity
                                })
                                .child(
                                    Icon::empty()
                                        .path("icons/download.svg")
                                        .with_size(px(13.))
                                        .text_color(update_icon_color),
                                ),
                        ),
                )
            })
    }

    pub(crate) fn render_sidebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (all, active, completed, failed) = count_jobs(&self.jobs);
        let type_counts = count_jobs_by_type(&self.jobs);
        let filter = self.filter;
        let library_expanded = self.settings.sidebar_library_expanded;
        let all_active = filter == FilterKind::All;

        self.sidebar_frame(window, cx).child(
            v_flex()
                .flex_1()
                .min_h_0()
                .p_3()
                .pt_1()
                .gap_0p5()
                .child(library_parent_nav(all, all_active, library_expanded, cx))
                .when(library_expanded, |el| {
                    el.children(FileTypeKind::ALL.into_iter().map(|kind| {
                        type_nav_item(
                            kind,
                            type_counts[kind.index()],
                            filter == FilterKind::FileType(kind),
                            cx,
                        )
                    }))
                })
                .child(nav_item(
                    "Active",
                    FilterKind::Active,
                    active,
                    filter == FilterKind::Active,
                    cx,
                ))
                .child(nav_item(
                    "Completed",
                    FilterKind::Completed,
                    completed,
                    filter == FilterKind::Completed,
                    cx,
                ))
                .child(nav_item(
                    "Failed",
                    FilterKind::Failed,
                    failed,
                    filter == FilterKind::Failed,
                    cx,
                )),
        )
    }

    pub(crate) fn render_settings_sidebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let category = self.settings_category;

        self.sidebar_frame(window, cx).id("settings-sidebar").child(
            v_flex()
                .flex_1()
                .min_h_0()
                .p_3()
                .pt_1()
                .gap_0p5()
                .child(
                    h_flex()
                        .id("settings-nav-back")
                        .h(px(36.))
                        .px_2()
                        .gap_2()
                        .items_center()
                        .rounded(theme.radius)
                        .hover(|s| s.bg(theme.secondary.opacity(0.55)))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.leave_settings(window, cx);
                        }))
                        .child(
                            Icon::new(IconName::ChevronLeft)
                                .with_size(px(15.))
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(theme.sidebar_foreground)
                                .child("Back"),
                        ),
                )
                .child(Divider::horizontal().my_2())
                .child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child("SETTINGS"),
                )
                .children(
                    SettingsCategory::ALL
                        .into_iter()
                        .map(|cat| settings_nav_item(cat, category == cat, cx)),
                ),
        )
    }

    fn render_logo_menu_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Attach ~5px below #app-brand-menu. DropdownMenu used the trigger
        // corner (BottomLeft / BottomRight); anchored() names the popover's
        // own corner, so BottomLeft maps to TopLeft (hangs below, left-aligned).
        let trigger_anchor = if sidebar_on_right() {
            Corner::BottomRight
        } else {
            Corner::BottomLeft
        };
        let popover_anchor = match trigger_anchor {
            Corner::BottomRight => Corner::TopRight,
            _ => Corner::TopLeft,
        };
        let position = self.logo_menu_trigger_bounds.map(|bounds| {
            let origin = match trigger_anchor {
                Corner::BottomRight => point(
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
                .child(self.render_app_brand_popover(cx)),
        )
        .with_priority(1)
    }

    fn render_app_brand_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let is_dark = theme.is_dark();
        let LogoMenuPalette {
            fill,
            hover,
            border,
            separator,
        } = logo_menu_palette(&theme, self.settings.active_preset());
        let muted = theme.muted_foreground;
        let foreground = theme.foreground;
        let update_accent: Hsla = rgb(if is_dark { 0x60a5fa } else { 0x1d4ed8 }).into();
        let update_busy = self.update_busy;
        v_flex()
            .id("app-brand-popover")
            .w(px(236.))
            .p(px(6.))
            .rounded(px(10.))
            .border_1()
            .border_color(border)
            .bg(fill)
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
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.logo_menu_open = false;
                cx.notify();
            }))
            .when(self.available_update.is_some(), |el| {
                el.child(logo_menu_row(
                    "brand-menu-update",
                    Icon::empty().path("icons/download.svg"),
                    update_accent,
                    if update_busy {
                        "Updating…".into()
                    } else {
                        "Update available".into()
                    },
                    update_accent,
                    true,
                    hover,
                    update_busy,
                    cx.listener(|this, _, window, cx| {
                        if this.update_busy {
                            return;
                        }
                        this.logo_menu_open = false;
                        this.open_settings_about(window, cx);
                    }),
                ))
                .child(logo_menu_separator(separator))
            })
            .child(logo_menu_row(
                "brand-menu-settings",
                Icon::new(IconName::Settings),
                muted,
                "Settings".into(),
                foreground,
                false,
                hover,
                false,
                cx.listener(|this, _, window, cx| {
                    this.logo_menu_open = false;
                    this.open_settings(None, window, cx);
                }),
            ))
            .child(logo_menu_row(
                "brand-menu-about",
                Icon::new(IconName::Info),
                muted,
                format!("About {APP_NAME}").into(),
                foreground,
                false,
                hover,
                false,
                cx.listener(|this, _, window, cx| {
                    this.logo_menu_open = false;
                    this.open_settings_about(window, cx);
                }),
            ))
            .child(logo_menu_separator(separator))
            .child(logo_menu_row(
                "brand-menu-exit",
                Icon::new(IconName::WindowClose),
                muted,
                "Exit".into(),
                foreground,
                false,
                hover,
                false,
                cx.listener(|this, _, _, cx| {
                    this.logo_menu_open = false;
                    this.force_quit_app(cx);
                }),
            ))
    }
}

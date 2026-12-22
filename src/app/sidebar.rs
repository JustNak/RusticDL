use gpui::{
    div, img, prelude::FluentBuilder, px, rgb, Context, Corner, Hsla, InteractiveElement,
    IntoElement, MouseButton, ObjectFit, ParentElement, StatefulInteractiveElement, Styled,
    StyledImage, Window, WindowControlArea,
};
use gpui_component::{
    button::{Button, ButtonCustomVariant, ButtonVariants},
    divider::Divider,
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
    v_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt,
};

use super::filter::FilterKind;
use super::layout::sidebar_on_right;
use super::settings_category::SettingsCategory;
use super::widgets::{library_parent_nav, nav_item, settings_nav_item, type_nav_item};
use super::DownloadApp;
use crate::appearance::{connected_chrome, sidebar_brand_logo};
use crate::branding::{APP_LOGO_DARK, APP_LOGO_LIGHT, APP_NAME, APP_VERSION};
use crate::download::FileTypeKind;
use crate::format::{count_jobs, count_jobs_by_type};
use crate::updater::{open_release_page, open_url};

/// Matches the main-pane title bar so brand and toolbar share one horizontal band.
const SIDEBAR_BRAND_H: f32 = 48.0;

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
        let update_busy = self.update_busy;
        let update_action_label = self.update_action_label();
        let release_page_url = self
            .available_update
            .as_ref()
            .map(|info| info.html_url.clone());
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
        let brand_menu = {
            let view = view.clone();
            move |menu: gpui_component::menu::PopupMenu,
                  _window: &mut gpui::Window,
                  _menu_cx: &mut gpui::Context<gpui_component::menu::PopupMenu>| {
                let view = view.clone();
                menu.min_w(px(200.))
                    .item(
                        PopupMenuItem::new(if update_busy {
                            "Updating…".to_string()
                        } else {
                            update_action_label.clone()
                        })
                        .icon(Icon::empty().path("icons/rotate-cw.svg"))
                        .disabled(update_busy)
                        .on_click({
                            let view = view.clone();
                            move |_, window, cx| {
                                view.update(cx, |app, cx| {
                                    app.open_settings_about(window, cx);
                                    if app.available_update.is_none() {
                                        app.begin_update_check(true, cx);
                                    }
                                });
                            }
                        }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new("Open releases on GitHub")
                            .icon(IconName::ExternalLink)
                            .on_click({
                                let release_page_url = release_page_url.clone();
                                move |_, _, _| {
                                    if let Some(url) = &release_page_url {
                                        let _ = open_url(url);
                                    } else {
                                        let _ = open_release_page();
                                    }
                                }
                            }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new("Settings…")
                            .icon(IconName::Settings)
                            .on_click({
                                let view = view.clone();
                                move |_, window, cx| {
                                    view.update(cx, |app, cx| {
                                        app.open_settings(None, window, cx);
                                    });
                                }
                            }),
                    )
                    .item(
                        PopupMenuItem::new(format!("About {APP_NAME}…  v{APP_VERSION}"))
                            .icon(IconName::Info)
                            .on_click({
                                let view = view.clone();
                                move |_, window, cx| {
                                    view.update(cx, |app, cx| {
                                        app.open_settings_about(window, cx);
                                    });
                                }
                            }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new("Exit")
                            .icon(IconName::WindowClose)
                            .on_click({
                                let view = view.clone();
                                move |_, _, cx| {
                                    view.update(cx, |app, cx| {
                                        app.force_quit_app(cx);
                                    });
                                }
                            }),
                    )
            }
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
                Button::new("app-brand-menu")
                    .ghost()
                    .compact()
                    .tooltip("App menu")
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(px(32.)).h(px(32.)).flex_shrink_0().child(logo_img))
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(theme.sidebar_foreground)
                                    .overflow_hidden()
                                    .child(APP_NAME),
                            ),
                    )
                    .dropdown_menu_with_anchor(
                        if sidebar_on_right() {
                            Corner::BottomRight
                        } else {
                            Corner::BottomLeft
                        },
                        brand_menu,
                    ),
            )
            .when_some(self.available_update.as_ref(), |el, info| {
                el.child(
                    Button::new("sidebar-update-available")
                        .custom(ButtonCustomVariant::new(cx))
                        .compact()
                        .w(px(24.))
                        .h(px(24.))
                        .p_0()
                        .flex_shrink_0()
                        .tooltip(format!("Update available: v{}", info.latest_version))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings_about(window, cx);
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
                                .hover(move |s| s.bg(update_icon_fill_hover))
                                .opacity(update_icon_opacity)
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
}

mod about;
mod appearance;
mod browser;
mod engine;

pub(crate) use engine::{parse_speed_limit_input, speed_limit_input_text, SPEED_LIMIT_UNLIMITED};
mod general;
mod system;

use gpui::{
    div, px, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt,
};

use super::queue_view::QUEUE_CARD_MARGIN_X;
use super::settings_category::SettingsCategory;
use super::DownloadApp;
use crate::appearance::connected_chrome;

impl DownloadApp {
    pub(super) fn render_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.ensure_settings_form(window, cx);
        let theme = cx.theme().clone();
        let chrome = connected_chrome(cx);
        let settings_pad = self.settings.ui_density.settings_pad();
        let category = self.settings_category;
        let panel_body = match category {
            SettingsCategory::General => self.render_settings_general(cx).into_any_element(),
            SettingsCategory::DownloadEngine => self.render_settings_engine(cx).into_any_element(),
            SettingsCategory::System => self.render_settings_system(cx).into_any_element(),
            SettingsCategory::Browser => self.render_settings_browser(cx).into_any_element(),
            SettingsCategory::Appearance => self.render_settings_appearance(cx).into_any_element(),
            SettingsCategory::About => self.render_settings_about(cx).into_any_element(),
        };

        v_flex()
            .id("settings-view")
            .size_full()
            .bg(chrome.shell)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .pt(px(8.))
                    .px(px(QUEUE_CARD_MARGIN_X))
                    .pb(px(4.))
                    .child(
                        v_flex()
                            .id("settings-floating-card")
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .w_full()
                            .rounded(px(10.))
                            .border_1()
                            .border_color(chrome.card_border)
                            .bg(chrome.card_fill)
                            .overflow_hidden()
                            .child(
                                div()
                                    // Key id by category so GPUI does not reuse scroll offset
                                    .id(SharedString::from(format!(
                                        "settings-content-scroll-{}",
                                        category.label()
                                    )))
                                    .flex_1()
                                    .min_h_0()
                                    .min_w_0()
                                    .w_full()
                                    .overflow_y_scroll()
                                    .p(px(settings_pad))
                                    .child(
                                        v_flex()
                                            .gap_5()
                                            .max_w(px(880.))
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        Icon::new(category.icon())
                                                            .with_size(px(16.))
                                                            .text_color(theme.muted_foreground),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_lg()
                                                            .font_bold()
                                                            .text_color(theme.foreground)
                                                            .child(category.panel_title()),
                                                    ),
                                            )
                                            .child(panel_body),
                                    ),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .id("settings-footer")
                    .flex_shrink_0()
                    .w_full()
                    .h(px(40.))
                    .px(px(QUEUE_CARD_MARGIN_X))
                    .gap_2()
                    .items_center()
                    .justify_end()
                    .bg(chrome.shell)
                    .child(
                        Button::new("reset-settings-defaults")
                            .outline()
                            .label("Reset defaults")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_reset_settings_defaults(window, cx);
                            })),
                    )
                    .child(
                        Button::new("save-settings")
                            .primary()
                            .icon(IconName::Check)
                            .label("Save settings")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_settings(window, cx);
                            })),
                    ),
            )
    }
}

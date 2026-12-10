use gpui::{div, px, Context, ParentElement, Styled, Window};
use gpui_component::{
    button::{Button, ButtonVariants},
    description_list::DescriptionList,
    h_flex, v_flex, ActiveTheme, Disableable, Sizable, WindowExt,
};

use super::dialog_layout::dialog_margin_top_in;
use super::DownloadApp;
use crate::branding::{APP_NAME, APP_VERSION};
use crate::updater::open_release_page;

impl DownloadApp {
    pub(crate) fn open_about_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let app_view = cx.entity().clone();
        let update_busy = self.update_busy;
        let update_action_label = self.update_action_label();
        let channel_label = self.settings.update_channel.label();
        let data_folder = self.paths.root.display().to_string();
        window.open_dialog(cx, move |dialog, window, cx| {
            let theme = cx.theme().clone();
            let muted = theme.muted_foreground;
            let app_view_check = app_view.clone();
            let data_folder = data_folder.clone();

            let margin_top = dialog_margin_top_in(window, 320.0);

            dialog
                .title(format!("About {APP_NAME}"))
                .alert()
                .overlay_closable(true)
                .keyboard(true)
                .w(px(420.))
                .margin_top(px(margin_top))
                .border_color(theme.border.opacity(0.32))
                .child(
                    v_flex()
                        .gap_3()
                        .child(div().text_sm().child(crate::branding::APP_TAGLINE))
                        .child(
                            DescriptionList::new()
                                .columns(1)
                                .bordered(false)
                                .label_width(px(96.))
                                .item("Version", APP_VERSION, 1)
                                .item("Channel", channel_label, 1)
                                .item("Engine", "Multi-segment + Range resume", 1)
                                .item("License", "MIT", 1)
                                .item("Updates", "GitHub Releases", 1),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("Data folder: {data_folder}")),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("about-check-update")
                                        .outline()
                                        .small()
                                        .label(if update_busy {
                                            "Updating…".to_string()
                                        } else {
                                            update_action_label.clone()
                                        })
                                        .disabled(update_busy)
                                        .on_click(move |_, window, cx| {
                                            app_view_check.update(cx, |app, cx| {
                                                app.begin_update_action(window, cx);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("about-open-releases")
                                        .ghost()
                                        .small()
                                        .label("Open releases")
                                        .on_click(|_, _, _| {
                                            let _ = open_release_page();
                                        }),
                                ),
                        ),
                )
        });
    }
}

use gpui::{div, Context, IntoElement, ParentElement, SharedString, Styled};
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex, v_flex, ActiveTheme, Disableable, Sizable,
};

use super::super::widgets::{field_hint, settings_bays, settings_control_row, SettingsBay};
use super::super::DownloadApp;
use crate::branding::{APP_TAGLINE, APP_VERSION};
use crate::updater::open_release_page;

impl DownloadApp {
    pub(super) fn render_settings_about(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let update_busy = self.update_busy;
        let has_update = self.available_update.is_some();
        let channel_label = self.settings.update_channel.label();
        let data_folder = self.paths.root.display().to_string();
        let value = |text: SharedString| div().text_xs().text_color(muted).child(text);
        let update_label = if update_busy {
            "Updating…".to_string()
        } else if let Some(info) = &self.available_update {
            format!("Update to v{}", info.latest_version)
        } else {
            "Check for updates".to_string()
        };
        let mut check_btn = Button::new("about-check-update")
            .small()
            .label(update_label)
            .disabled(update_busy)
            .on_click(cx.listener(|this, _, _window, cx| {
                if let Some(info) = this.available_update.clone() {
                    this.begin_apply_update(info, cx);
                } else {
                    this.begin_update_check(true, cx);
                }
            }));
        check_btn = if has_update && !update_busy {
            check_btn.primary()
        } else {
            check_btn.outline()
        };

        let mut bay = SettingsBay::untitled()
            .child(settings_control_row(
                "Version",
                None,
                value(APP_VERSION.into()),
                cx,
            ))
            .child(settings_control_row(
                "Channel",
                None,
                value(channel_label.into()),
                cx,
            ))
            .child(settings_control_row(
                "Engine",
                None,
                value("Multi-segment + Range resume".into()),
                cx,
            ))
            .child(settings_control_row(
                "License",
                None,
                value("MIT".into()),
                cx,
            ))
            .child(settings_control_row(
                "Updates",
                None,
                value("GitHub Releases".into()),
                cx,
            ))
            .child(field_hint(format!("Data folder: {data_folder}"), cx))
            .child(
                h_flex().gap_2().child(check_btn).child(
                    Button::new("about-open-releases")
                        .ghost()
                        .small()
                        .label("Open releases")
                        .on_click(|_, _, _| {
                            let _ = open_release_page();
                        }),
                ),
            );
        if let Some(status) = self.update_status.as_ref() {
            let color = if status.is_error() {
                theme.danger
            } else {
                muted
            };
            bay = bay.child(div().text_xs().text_color(color).child(status.message()));
        }

        v_flex()
            .w_full()
            .gap_4()
            .child(field_hint(APP_TAGLINE, cx))
            .child(settings_bays().child(bay))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn about_view_keeps_everything_the_about_dialog_showed() {
        // Normalize CRLF (Windows checkout) before splitting and matching.
        let src = include_str!("about.rs").replace("\r\n", "\n");
        let view = src
            .split("#[cfg(test)]")
            .next()
            .expect("production about.rs before tests")
            .to_string();
        for token in [
            "field_hint(APP_TAGLINE, cx)",
            "\"Version\"",
            "value(APP_VERSION.into())",
            "\"Channel\"",
            "self.settings.update_channel.label()",
            "\"Engine\"",
            "\"Multi-segment + Range resume\"",
            "\"License\"",
            "\"MIT\"",
            "\"Updates\"",
            "\"GitHub Releases\"",
            "format!(\"Data folder: {data_folder}\")",
            "Button::new(\"about-check-update\")",
            "\"Updating…\".to_string()",
            "format!(\"Update to v{}\", info.latest_version)",
            "\"Check for updates\".to_string()",
            ".disabled(update_busy)",
            "this.begin_apply_update(info, cx);",
            "this.begin_update_check(true, cx);",
            "Button::new(\"about-open-releases\")",
            "\"Open releases\"",
            "open_release_page()",
        ] {
            assert!(
                view.contains(token),
                "src/app/settings_panel/about.rs is missing {token}"
            );
        }
        assert!(
            !view.contains("begin_update_action"),
            "src/app/settings_panel/about.rs must not call begin_update_action"
        );
        assert!(
            view.contains("status.is_error()") && view.contains("theme.danger"),
            "src/app/settings_panel/about.rs must show updater errors in danger color"
        );
        assert!(
            view.contains("if let Some(status) = self.update_status.as_ref()"),
            "src/app/settings_panel/about.rs must show the status line only when there is something to say"
        );
    }
}

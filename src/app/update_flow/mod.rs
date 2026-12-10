mod changelog;

use std::time::Duration;

use gpui::{div, px, Context, ParentElement, Styled, Window};
use gpui_component::{
    button::{Button, ButtonVariants},
    dialog::DialogButtonProps,
    group_box::{GroupBox, GroupBoxVariants},
    h_flex,
    text::TextView,
    v_flex, ActiveTheme, Sizable, WindowExt,
};

use super::dialog_layout::dialog_margin_top_in;
use super::toast::{ToastActionKind, ToastKind};
use super::DownloadApp;
use crate::branding::{APP_VERSION, UPDATER_NAME};
use crate::persistence::{clear_pending_whats_new, save_pending_whats_new, PendingWhatsNew};
use crate::settings::UpdateChannel;
use crate::updater::{
    check_for_update, launch_updater, open_url, LaunchUpdaterOpts, UpdateCheck, UpdateInfo,
};

use changelog::{changelog_notes_height, changelog_text_style, format_changelog_notes};

impl DownloadApp {
    pub(crate) fn update_action_label(&self) -> String {
        if let Some(info) = &self.available_update {
            format!("Update available v{}", info.latest_version)
        } else {
            "Check for updates".into()
        }
    }

    pub(crate) fn begin_update_action(
        &mut self,
        _window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if self.update_busy {
            self.show_toast("An update is already in progress…", cx);
            return;
        }
        if let Some(info) = self.available_update.clone() {
            self.show_update_available_toast(&info, cx);
            return;
        }
        self.begin_update_check(true, cx);
    }

    pub(crate) fn begin_update_check(&mut self, interactive: bool, cx: &mut Context<Self>) {
        if self.update_busy {
            if interactive {
                self.show_toast("An update check is already running…", cx);
            }
            return;
        }
        self.update_check_gen = self.update_check_gen.wrapping_add(1);
        let check_gen = self.update_check_gen;
        self.update_busy = true;
        if interactive {
            self.replace_update_toast("Checking for update…", ToastKind::Info, None, cx);
        }
        cx.notify();
        let channel = self.settings.update_channel;
        spawn_update_check(interactive, channel, check_gen, cx);
    }

    pub(crate) fn on_update_check_finished(
        &mut self,
        interactive: bool,
        check_gen: u64,
        result: Result<UpdateCheck, String>,
        cx: &mut Context<Self>,
    ) {
        if check_gen != self.update_check_gen {
            return;
        }
        match result {
            Ok(UpdateCheck::UpToDate { .. }) => {
                self.available_update = None;
                self.update_busy = false;
                if interactive {
                    self.replace_update_toast("You're up to date", ToastKind::Info, None, cx);
                } else {
                    self.clear_update_toast(cx);
                }
            }
            Ok(UpdateCheck::Available(info)) => {
                self.available_update = Some(info.clone());
                self.update_busy = false;
                self.show_update_available_toast(&info, cx);
            }
            Err(message) => {
                self.update_busy = false;
                if interactive {
                    self.replace_update_toast(message, ToastKind::Error, None, cx);
                } else {
                    self.clear_update_toast(cx);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn show_update_available_toast(
        &mut self,
        info: &UpdateInfo,
        cx: &mut Context<Self>,
    ) {
        self.replace_update_toast(
            format!("Update available v{}", info.latest_version),
            ToastKind::Info,
            Some(("Update", ToastActionKind::ApplyUpdate)),
            cx,
        );
    }

    pub(crate) fn on_update_toast_action(&mut self, kind: ToastActionKind, cx: &mut Context<Self>) {
        match kind {
            ToastActionKind::ApplyUpdate => {
                let Some(info) = self.available_update.clone() else {
                    self.show_toast("No update is ready to install.", cx);
                    return;
                };
                self.begin_apply_update(info, cx);
            }
        }
    }

    pub(crate) fn apply_pending_whats_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pending_show_whats_new {
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(pending) = self.pending_whats_new.clone() else {
            self.pending_show_whats_new = false;
            return;
        };
        self.pending_show_whats_new = false;
        self.open_whats_new_dialog(pending, window, cx);
    }

    pub(crate) fn open_whats_new_dialog(
        &mut self,
        pending: PendingWhatsNew,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ack_whats_new(cx);

        let to = pending.to_version.clone();
        let from = pending.from_version.clone();
        let html_url = pending.html_url.clone();
        let notes_markdown = pending
            .notes
            .as_ref()
            .map(|n| format_changelog_notes(n))
            .filter(|n| !n.is_empty());
        let title = format!("Updated to v{to}");
        let has_url = !html_url.trim().is_empty();
        let notes_h = notes_markdown
            .as_ref()
            .map(|n| changelog_notes_height(n))
            .unwrap_or(0.0);

        window.open_dialog(cx, move |dialog, window, cx| {
            let theme = cx.theme().clone();
            let muted = theme.muted_foreground;
            let title = title.clone();
            let from = from.clone();
            let html_url = html_url.clone();
            let notes_markdown = notes_markdown.clone();

            let est_h = if notes_markdown.is_some() {
                220.0 + notes_h
            } else {
                200.0
            };
            let margin_top = dialog_margin_top_in(window, est_h);

            let mut body = v_flex().gap_2().child(
                div()
                    .text_sm()
                    .text_color(theme.foreground)
                    .child(format!("You were on v{from}. Here’s what changed.")),
            );

            if let Some(notes) = notes_markdown {
                body = body.child(
                    GroupBox::new().outline().child(
                        div().w_full().h(px(notes_h)).child(
                            TextView::markdown("whats-new-notes-md", notes, window, cx)
                                .selectable(true)
                                .scrollable(true)
                                .text_sm()
                                .style(changelog_text_style(&theme)),
                        ),
                    ),
                );
            } else {
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("No release notes were included for this version."),
                );
            }

            if has_url {
                let url = html_url.clone();
                body = body.child(
                    h_flex().child(
                        Button::new("whats-new-open-release")
                            .ghost()
                            .small()
                            .label("Open full notes")
                            .on_click(move |_, _, _| {
                                let _ = open_url(&url);
                            }),
                    ),
                );
            }

            dialog
                .title(title)
                .alert()
                .overlay_closable(true)
                .keyboard(true)
                .w(px(460.))
                .margin_top(px(margin_top))
                .border_color(theme.border.opacity(0.32))
                .button_props(DialogButtonProps::default().ok_text("Close"))
                .child(body)
        });
    }

    pub(crate) fn ack_whats_new(&mut self, _cx: &mut Context<Self>) {
        self.pending_whats_new = None;
        self.pending_show_whats_new = false;
        let _ = clear_pending_whats_new(&self.paths);
    }

    pub(crate) fn begin_apply_update(&mut self, info: UpdateInfo, cx: &mut Context<Self>) {
        if self.update_busy {
            self.show_toast("An update is already in progress…", cx);
            return;
        }
        self.update_check_gen = self.update_check_gen.wrapping_add(1);
        self.update_busy = true;
        self.begin_apply_update_inner(info, cx);
    }

    pub(crate) fn begin_apply_update_inner(&mut self, info: UpdateInfo, cx: &mut Context<Self>) {
        self.replace_update_toast(
            format!("Handing off to {UPDATER_NAME}…"),
            ToastKind::Info,
            None,
            cx,
        );
        cx.notify();

        self.flush_window_layout_now();

        let from_version = if info.current_version.trim().is_empty() {
            APP_VERSION.to_string()
        } else {
            info.current_version.clone()
        };

        let pending = PendingWhatsNew {
            from_version: from_version.clone(),
            to_version: info.latest_version.clone(),
            release_name: info.release_name.clone(),
            html_url: info.html_url.clone(),
            notes: info.notes.clone(),
        };
        let _ = save_pending_whats_new(&self.paths, &pending);

        let is_dark = cx.theme().is_dark();
        let theme_name = if is_dark { "dark" } else { "light" }.to_string();
        let accent_hex = crate::appearance::resolved_accent_hex(&self.settings, is_dark);

        let opts = LaunchUpdaterOpts {
            download_url: info.setup_download_url.clone(),
            from_version,
            to_version: info.latest_version.clone(),
            release_page: info.html_url.clone(),
            setup_size: info.setup_size,
            setup_sha256: info.setup_sha256.clone(),
            theme: Some(theme_name),
            accent: accent_hex,
        };

        if let Err(message) = launch_updater(&opts) {
            let _ = clear_pending_whats_new(&self.paths);
            self.update_busy = false;
            self.replace_update_toast(message, ToastKind::Error, None, cx);
            cx.notify();
            return;
        }

        self.force_quit_app(cx);
    }
}

pub(crate) fn spawn_update_check(
    interactive: bool,
    channel: UpdateChannel,
    check_gen: u64,
    cx: &mut Context<DownloadApp>,
) {
    let delay = if interactive {
        Duration::from_millis(0)
    } else {
        Duration::from_secs(4)
    };

    let (tx, rx) = async_channel::bounded(1);
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let result = check_for_update(channel).await;
            let _ = tx.send(result).await;
        });
    } else {
        std::thread::spawn(move || {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("Could not start update runtime: {e}"))
                .and_then(|rt| rt.block_on(check_for_update(channel)));
            let _ = tx.send_blocking(result);
        });
    }

    cx.spawn(async move |this, cx| {
        let result = rx
            .recv()
            .await
            .unwrap_or_else(|_| Err("Update check was cancelled unexpectedly.".into()));
        let _ = this.update(cx, |app, cx| {
            app.on_update_check_finished(interactive, check_gen, result, cx);
        });
    })
    .detach();
}

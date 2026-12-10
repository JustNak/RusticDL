use gpui::{div, prelude::FluentBuilder, px, Context, IntoElement, ParentElement, Styled};
use gpui_component::{h_flex, ActiveTheme};

use super::widgets::status_chip;
use super::DownloadApp;
use crate::appearance::{accent_text, preset_chrome, status_bar_bg};
use crate::download::JobState;
use crate::format::{
    count_jobs, format_bytes, format_speed, total_completed_bytes, total_download_speed,
};

impl DownloadApp {
    pub(crate) fn render_status_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (all, active, completed, failed) = count_jobs(&self.jobs);
        let speed = total_download_speed(&self.jobs);
        let completed_bytes = total_completed_bytes(&self.jobs);
        let downloading = self
            .jobs
            .iter()
            .filter(|j| matches!(j.state, JobState::Downloading | JobState::Starting))
            .count();
        let limit = self.settings.speed_limit_kib_per_second;
        let chrome = preset_chrome(cx);

        h_flex()
            .h(px(30.))
            .flex_shrink_0()
            .px_4()
            .gap_3()
            .items_center()
            .overflow_x_hidden()
            .border_t_1()
            .border_color(theme.border)
            .bg(status_bar_bg(&theme, chrome))
            .child(status_chip(format!("{all} total"), theme.muted_foreground))
            .child(status_chip(
                format!("{active} active"),
                if active > 0 {
                    accent_text(&theme, chrome)
                } else {
                    theme.muted_foreground
                },
            ))
            .child(status_chip(
                format!("{completed} done"),
                if completed > 0 {
                    chrome.map_or(theme.success, |c| c.status_ok)
                } else {
                    theme.muted_foreground
                },
            ))
            .when(failed > 0, |el| {
                el.child(status_chip(
                    format!("{failed} failed"),
                    chrome.map_or(theme.danger, |c| c.status_err),
                ))
            })
            .child(div().flex_1())
            .when(completed_bytes > 0, |el| {
                el.child(status_chip(
                    format!("{} saved", format_bytes(completed_bytes)),
                    theme.muted_foreground,
                ))
            })
            .when(limit > 0, |el| {
                el.child(status_chip(
                    format!("Limit {} KiB/s", limit),
                    chrome.map_or(theme.warning, |c| c.status_warn),
                ))
            })
            .child(status_chip(
                if downloading > 0 {
                    format!("↓ {}", format_speed(speed))
                } else {
                    "Idle".into()
                },
                if downloading > 0 {
                    theme.foreground
                } else {
                    theme.muted_foreground
                },
            ))
    }
}

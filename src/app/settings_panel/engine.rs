use gpui::{prelude::FluentBuilder, Context, IntoElement, ParentElement, Styled};
use gpui_component::{h_flex, v_flex};

use super::super::widgets::{
    field_hint, settings_bays, settings_field_label, settings_input_with_reset, SettingsBay,
    SettingsToggleRow,
};
use super::super::DownloadApp;
use crate::settings::Settings;

impl DownloadApp {
    pub(super) fn render_settings_engine(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = self
            .settings_form
            .as_ref()
            .expect("settings form initialized");
        let budget_hint = {
            let concurrent = form
                .concurrent_input
                .read(cx)
                .value()
                .parse::<u32>()
                .unwrap_or(self.settings.max_concurrent_downloads)
                .clamp(1, 64);
            let segs = form
                .multi_max_segments_input
                .read(cx)
                .value()
                .parse::<u32>()
                .unwrap_or(self.settings.multi_max_segments)
                .clamp(1, 16);
            let total = form
                .max_total_connections_input
                .read(cx)
                .value()
                .parse::<u32>()
                .unwrap_or(self.settings.max_total_connections)
                .clamp(1, 256);
            if concurrent.saturating_mul(segs) > total {
                Some(
                    "Max concurrent × multi segments exceeds total connections. Segments will queue on budget.",
                )
            } else {
                None
            }
        };
        let enabled = self.draft_multi_connection_enabled;
        let defaults = Settings::default();
        let app = cx.entity();
        let concurrent_val = form.concurrent_input.read(cx).value().to_string();
        let retry_val = form.retry_input.read(cx).value().to_string();
        let speed_val = form.speed_input.read(cx).value().to_string();
        let concurrent_def = defaults.max_concurrent_downloads.to_string();
        let retry_def = defaults.auto_retry_attempts.to_string();
        let speed_def = defaults.speed_limit_kib_per_second.to_string();
        let segs_val = form.multi_max_segments_input.read(cx).value().to_string();
        let mib_val = form.multi_min_mib_input.read(cx).value().to_string();
        let total_val = form
            .max_total_connections_input
            .read(cx)
            .value()
            .to_string();
        let host_val = form
            .max_connections_per_host_input
            .read(cx)
            .value()
            .to_string();
        let segs_def = defaults.multi_max_segments.to_string();
        let mib_def = (defaults.multi_min_bytes / (1024 * 1024))
            .max(1)
            .to_string();
        let total_def = defaults.max_total_connections.to_string();
        let host_def = defaults.max_connections_per_host.to_string();

        settings_bays()
            .child(
                SettingsBay::new("Limits")
                    .child(
                        h_flex()
                            .gap_4()
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1p5()
                                    .child(settings_field_label("Max concurrent", cx))
                                    .child(settings_input_with_reset(
                                        "reset-max-concurrent",
                                        &form.concurrent_input,
                                        &concurrent_val,
                                        &concurrent_def,
                                        concurrent_def.clone(),
                                        app.clone(),
                                        false,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1p5()
                                    .child(settings_field_label("Auto-retry attempts", cx))
                                    .child(settings_input_with_reset(
                                        "reset-auto-retry",
                                        &form.retry_input,
                                        &retry_val,
                                        &retry_def,
                                        retry_def.clone(),
                                        app.clone(),
                                        false,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1p5()
                                    .child(settings_field_label("Speed limit (KiB/s)", cx))
                                    .child(settings_input_with_reset(
                                        "reset-speed-limit",
                                        &form.speed_input,
                                        &speed_val,
                                        &speed_def,
                                        "0 = unlimited",
                                        app.clone(),
                                        false,
                                    )),
                            ),
                    )
                    .child(field_hint(
                        "Speed limit: 0 = unlimited, shared across all downloads. Brief bursts up to ~2× the rate (min 64 KiB) are normal after idle.",
                        cx,
                    )),
            )
            .child(
                SettingsBay::new("Connections")
                    .child(
                        h_flex()
                            .gap_4()
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1p5()
                                    .child(settings_field_label("Max segments", cx))
                                    .child(settings_input_with_reset(
                                        "reset-multi-max-segments",
                                        &form.multi_max_segments_input,
                                        &segs_val,
                                        &segs_def,
                                        segs_def.clone(),
                                        app.clone(),
                                        false,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1p5()
                                    .child(settings_field_label("Min size (MiB)", cx))
                                    .child(settings_input_with_reset(
                                        "reset-multi-min-mib",
                                        &form.multi_min_mib_input,
                                        &mib_val,
                                        &mib_def,
                                        mib_def.clone(),
                                        app.clone(),
                                        false,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1p5()
                                    .child(settings_field_label("Total connections", cx))
                                    .child(settings_input_with_reset(
                                        "reset-max-total-connections",
                                        &form.max_total_connections_input,
                                        &total_val,
                                        &total_def,
                                        total_def.clone(),
                                        app.clone(),
                                        false,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1p5()
                                    .child(settings_field_label("Per-host connections", cx))
                                    .child(settings_input_with_reset(
                                        "reset-max-conn-per-host",
                                        &form.max_connections_per_host_input,
                                        &host_val,
                                        &host_def,
                                        host_def.clone(),
                                        app.clone(),
                                        false,
                                    )),
                            ),
                    )
                    .child(
                        SettingsToggleRow::new(
                            "multi-conn",
                            "Multi-connection",
                            enabled,
                            {
                                let app = app.clone();
                                move |on, window, cx| {
                                    app.update(cx, |this, cx| {
                                        this.set_draft_multi_connection_enabled(on, window, cx);
                                    });
                                }
                            },
                        )
                        .hint("Use parallel Range requests for large files."),
                    )
                    .when_some(budget_hint, |el, text| el.child(field_hint(text, cx))),
            )
    }
}

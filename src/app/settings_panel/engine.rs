use gpui::{
    div, prelude::FluentBuilder, px, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled,
};
use gpui_component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt};

use super::super::widgets::{
    field_hint, settings_bays, settings_field_label, settings_input_with_reset, SettingsBay,
    SettingsToggleRow,
};
use super::super::DownloadApp;
use crate::settings::Settings;

pub(crate) const SPEED_LIMIT_UNLIMITED: &str = "Unlimited";

/// Speed limit field text for a stored speed_limit_kib_per_second (0 = unlimited).
pub(crate) fn speed_limit_input_text(kib_per_second: u32) -> String {
    if kib_per_second == 0 {
        SPEED_LIMIT_UNLIMITED.to_string()
    } else {
        kib_per_second.to_string()
    }
}

/// Parse the Speed limit field back to speed_limit_kib_per_second.
///
/// "Unlimited" (any case) and an empty field mean 0. Plain KiB/s numbers parse
/// exactly as before; anything else falls back to 0, as the old parser did.
pub(crate) fn parse_speed_limit_input(raw: &str) -> u32 {
    let text = raw.trim();
    if text.is_empty() || text.eq_ignore_ascii_case(SPEED_LIMIT_UNLIMITED) {
        return 0;
    }
    text.parse::<u32>().unwrap_or(0)
}

/// True when the Speed limit field holds the default (unlimited), written as
/// "Unlimited" (any case), "0", or left empty. Unparseable text such as "abc"
/// is not the default, so its reset button stays visible.
fn speed_limit_is_default(raw: &str) -> bool {
    let text = raw.trim();
    text.is_empty() || text == "0" || text.eq_ignore_ascii_case(SPEED_LIMIT_UNLIMITED)
}

pub(crate) const ENGINE_BUDGET_WARNING: &str =
    "Max concurrent × multi segments exceeds total connections. Segments will queue on budget.";

/// The budget warning depends on Advanced fields (Max segments, Total
/// connections), so it is shown whenever it applies, even while Advanced is
/// collapsed. Advanced fields holding invalid text stay hidden until Save,
/// which replaces them with defaults exactly as before.
pub(crate) fn engine_budget_warning(
    concurrent: u32,
    segments: u32,
    total_connections: u32,
) -> Option<&'static str> {
    (concurrent.saturating_mul(segments) > total_connections).then_some(ENGINE_BUDGET_WARNING)
}

impl DownloadApp {
    pub(super) fn toggle_engine_advanced(&mut self, cx: &mut Context<Self>) {
        self.engine_advanced_open = !self.engine_advanced_open;
        cx.notify();
    }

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
            engine_budget_warning(concurrent, segs, total)
        };
        let enabled = self.draft_multi_connection_enabled;
        let advanced_open = self.engine_advanced_open;
        let defaults = Settings::default();
        let app = cx.entity();
        let concurrent_val = form.concurrent_input.read(cx).value().to_string();
        let retry_val = form.retry_input.read(cx).value().to_string();
        let speed_val = form.speed_input.read(cx).value().to_string();
        let concurrent_def = defaults.max_concurrent_downloads.to_string();
        let retry_def = defaults.auto_retry_attempts.to_string();
        let speed_def = speed_limit_input_text(defaults.speed_limit_kib_per_second);
        let speed_dirty_val = if speed_limit_is_default(&speed_val) {
            speed_def.clone()
        } else {
            speed_val.trim().to_string()
        };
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
        let theme = cx.theme().clone();

        let advanced_header = h_flex()
            .id("engine-advanced-toggle")
            .w_full()
            .gap_2()
            .items_center()
            .cursor_pointer()
            .tab_index(0)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_engine_advanced(cx)))
            .child(
                Icon::new(if advanced_open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .with_size(px(14.))
                .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child("Advanced"),
            );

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
                                    .child(settings_field_label("Speed limit (KiB/s)", cx))
                                    .child(settings_input_with_reset(
                                        "reset-speed-limit",
                                        &form.speed_input,
                                        &speed_dirty_val,
                                        &speed_def,
                                        SPEED_LIMIT_UNLIMITED,
                                        app.clone(),
                                        false,
                                    )),
                            ),
                    )
                    .child(SettingsToggleRow::new(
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
                    )),
            )
            .child(
                SettingsBay::untitled()
                    .child(advanced_header)
                    .when_some(budget_hint, |el, text| el.child(field_hint(text, cx)))
                    .when(advanced_open, |bay| {
                        bay.child(
                            h_flex()
                                .gap_4()
                                .items_start()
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
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_4()
                                .items_start()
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
                                )
                                .child(div().flex_1()),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_limit_zero_displays_unlimited_and_numbers_stay_exact() {
        assert_eq!(speed_limit_input_text(0), "Unlimited");
        assert_eq!(speed_limit_input_text(0), SPEED_LIMIT_UNLIMITED);
        for kib in [1_u32, 64, 512, 1024, 1500, 1_048_576, u32::MAX] {
            assert_eq!(speed_limit_input_text(kib), kib.to_string());
        }
    }

    #[test]
    fn speed_limit_input_round_trips_every_stored_value() {
        for kib in [0_u32, 1, 64, 512, 1024, 1500, 1_048_576, u32::MAX] {
            assert_eq!(
                parse_speed_limit_input(&speed_limit_input_text(kib)),
                kib,
                "speed limit {kib} KiB/s must survive display and parse"
            );
        }
    }

    #[test]
    fn speed_limit_parser_accepts_unlimited_and_keeps_old_fallbacks() {
        assert_eq!(parse_speed_limit_input("Unlimited"), 0);
        assert_eq!(parse_speed_limit_input("unlimited"), 0);
        assert_eq!(parse_speed_limit_input("  UNLIMITED "), 0);
        assert_eq!(parse_speed_limit_input(""), 0);
        assert_eq!(parse_speed_limit_input("   "), 0);
        assert_eq!(parse_speed_limit_input("0"), 0);
        assert_eq!(parse_speed_limit_input(" 512 "), 512);
        assert_eq!(parse_speed_limit_input("4294967295"), u32::MAX);
        // Same fallbacks as the previous .parse::<u32>().unwrap_or(0).
        assert_eq!(parse_speed_limit_input("abc"), 0);
        assert_eq!(parse_speed_limit_input("-5"), 0);
        assert_eq!(parse_speed_limit_input("1.5"), 0);
        assert_eq!(parse_speed_limit_input("4294967296"), 0);
    }

    #[test]
    fn speed_limit_reset_button_hides_only_for_default_text() {
        for default in [
            "",
            "   ",
            "0",
            " 0 ",
            "Unlimited",
            "unlimited",
            " UNLIMITED ",
        ] {
            assert!(
                speed_limit_is_default(default),
                "{default:?} is the default speed limit"
            );
        }
        for custom in ["abc", "-5", "1.5", "4294967296", "500", "1"] {
            assert!(
                !speed_limit_is_default(custom),
                "{custom:?} is not the default speed limit"
            );
        }
    }

    #[test]
    fn budget_warning_matches_previous_condition() {
        assert_eq!(engine_budget_warning(3, 8, 32), None);
        assert_eq!(engine_budget_warning(4, 8, 32), None);
        assert_eq!(engine_budget_warning(5, 8, 32), Some(ENGINE_BUDGET_WARNING));
        assert_eq!(
            ENGINE_BUDGET_WARNING,
            "Max concurrent × multi segments exceeds total connections. Segments will queue on budget."
        );
        assert_eq!(
            engine_budget_warning(u32::MAX, 16, 256),
            Some(ENGINE_BUDGET_WARNING)
        );
    }

    fn production(src: &str) -> String {
        src.replace("\r\n", "\n")
            .split("\n#[cfg(test)]")
            .next()
            .expect("production code")
            .to_string()
    }

    #[test]
    fn engine_panel_shows_everyday_controls_and_collapsed_advanced() {
        let src = production(include_str!("engine.rs"));
        let limits = src
            .find("SettingsBay::new(\"Limits\")")
            .expect("Limits bay");
        let advanced = src
            .find("SettingsBay::untitled()")
            .expect("Advanced disclosure bay");
        assert!(limits < advanced, "Limits bay comes before Advanced");
        let everyday = &src[limits..advanced];
        for label in [
            "settings_field_label(\"Max concurrent\", cx)",
            "settings_field_label(\"Speed limit (KiB/s)\", cx)",
            "\"multi-conn\",\n                        \"Multi-connection\",",
        ] {
            assert!(
                everyday.contains(label),
                "everyday view must contain {label:?}"
            );
        }
        for label in [
            "\"Auto-retry attempts\"",
            "\"Max segments\"",
            "\"Min size (MiB)\"",
            "\"Total connections\"",
            "\"Per-host connections\"",
        ] {
            assert!(!everyday.contains(label), "{label} must move into Advanced");
            let at = src.find(label).unwrap_or_else(|| panic!("{label} present"));
            assert!(at > advanced, "{label} must be inside the Advanced bay");
        }
        let adv = &src[advanced..];
        assert!(src.contains(".id(\"engine-advanced-toggle\")"));
        assert!(adv.contains(".child(advanced_header)"));
        assert!(adv.contains(".when(advanced_open, |bay| {"));
        let warn = adv
            .find(".when_some(budget_hint, |el, text| el.child(field_hint(text, cx)))")
            .expect("budget warning rendered in the Advanced bay");
        let gate = adv.find(".when(advanced_open, |bay| {").unwrap();
        assert!(
            warn < gate,
            "budget warning must render outside the collapsed Advanced content"
        );
        let header_start = src
            .find("let advanced_header = h_flex()")
            .expect("advanced_header definition");
        assert!(
            header_start < advanced,
            "advanced_header is built before the Advanced bay"
        );
        let header = &src[header_start..advanced];
        assert!(header.contains(r#".id("engine-advanced-toggle")"#));
        assert!(header.contains("IconName::ChevronRight"));
        assert!(header.contains("IconName::ChevronDown"));
        assert!(
            header.contains(
                ".on_click(cx.listener(|this, _, _, cx| this.toggle_engine_advanced(cx)))"
            ),
            "clicking the Advanced header must toggle it"
        );
        assert!(
            header.contains(".tab_index(0)"),
            "the Advanced header must be keyboard-focusable"
        );
        assert!(
            !header.contains(".on_key_down("),
            "no key-down toggle: GPUI already turns Enter/Space on a focused, clickable \
             element into a keyboard click on key up, so a key-down handler would \
             toggle the header twice per keypress"
        );
        assert_eq!(
            header.matches("this.toggle_engine_advanced(cx)").count(),
            1,
            "the Advanced header must toggle exactly once per activation"
        );
    }

    #[test]
    fn engine_panel_drops_speed_hint_and_multi_connection_subtitle() {
        let src = production(include_str!("engine.rs"));
        assert!(!src.contains("Speed limit: 0 = unlimited"));
        assert!(!src.contains("Brief bursts"));
        assert!(!src.contains("Use parallel Range requests for large files."));
        assert!(!src.contains("SettingsBay::new(\"Connections\")"));
        assert!(
            !src.contains('\u{2014}'),
            "no em dashes in engine settings copy"
        );
    }

    #[test]
    fn engine_advanced_starts_collapsed_each_time_settings_opens() {
        let app = include_str!("../mod.rs").replace("\r\n", "\n");
        assert!(app.contains("    engine_advanced_open: bool,"));
        assert!(app.contains("        let engine_advanced_open = false;"));
        let open = app
            .find("self.settings_form = Some(SettingsForm::new(&self.settings, window, cx));\n            self.draft_multi_connection_enabled = self.settings.multi_connection_enabled;\n            self.engine_advanced_open = false;")
            .expect("opening Settings resets engine_advanced_open to false");
        assert!(open > 0);
        let src = production(include_str!("engine.rs"));
        assert!(src.contains("self.engine_advanced_open = !self.engine_advanced_open;"));
    }

    #[test]
    fn speed_limit_field_uses_friendly_text_everywhere_it_is_written() {
        let app = include_str!("../mod.rs").replace("\r\n", "\n");
        assert!(app.contains(".placeholder(settings_panel::SPEED_LIMIT_UNLIMITED)"));
        assert!(app.contains(
            ".default_value(settings_panel::speed_limit_input_text(\n                    settings.speed_limit_kib_per_second,\n                ))"
        ));
        assert!(app.contains(
            "settings_panel::speed_limit_input_text(self.settings.speed_limit_kib_per_second);"
        ));
        assert!(!app.contains(".placeholder(\"0 = unlimited\")"));
        let actions = include_str!("../settings_actions.rs").replace("\r\n", "\n");
        assert!(actions.contains(
            "super::settings_panel::parse_speed_limit_input(&form.speed_input.read(cx).value());"
        ));
        assert!(actions.contains(
            "let speed = super::settings_panel::speed_limit_input_text(\n                self.settings.speed_limit_kib_per_second,\n            );"
        ));
        // Reset defaults and Save settings stay wired in the settings footer.
        let panel = include_str!("mod.rs").replace("\r\n", "\n");
        assert!(panel.contains("Button::new(\"reset-settings-defaults\")"));
        assert!(panel.contains("this.confirm_reset_settings_defaults(window, cx);"));
        assert!(panel.contains("Button::new(\"save-settings\")"));
        assert!(panel.contains("this.save_settings(window, cx);"));
    }

    #[test]
    fn speed_limit_schema_is_unchanged() {
        let model = include_str!("../../settings/model.rs");
        assert!(model.contains("    pub speed_limit_kib_per_second: u32,"));
    }
}

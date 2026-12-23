//! Update icon, About apply path, pulse timer, and no-update-toast pins.
//! Windows CI checks sources out with CRLF, so every source is normalized to
//! LF once before any token or region lookup.

fn lf(src: &str) -> String {
    src.replace("\r\n", "\n")
}

fn production(src: &str) -> String {
    let src = lf(src);
    src.split("#[cfg(test)]")
        .next()
        .expect("source before #[cfg(test)]")
        .to_string()
}

fn between(src: &str, start: &str, end: &str) -> String {
    let from = src
        .find(start)
        .unwrap_or_else(|| panic!("missing start token: {start}"));
    let rest = &src[from..];
    let to = rest[start.len()..]
        .find(end)
        .map(|i| i + start.len())
        .unwrap_or_else(|| panic!("missing end token after {start}: {end}"));
    rest[..to].to_string()
}

fn sidebar() -> String {
    production(include_str!("sidebar.rs"))
}

fn about() -> String {
    production(include_str!("settings_panel/about.rs"))
}

fn update_flow() -> String {
    production(include_str!("update_flow/mod.rs"))
}

fn toast() -> String {
    production(include_str!("toast.rs"))
}

fn app_mod() -> String {
    production(include_str!("mod.rs"))
}

fn settings_actions() -> String {
    production(include_str!("settings_actions.rs"))
}

const TOAST_TOKENS: &[&str] = &[
    "replace_update_toast",
    "clear_update_toast",
    "show_update_available_toast",
    "update_toast_id",
    "ToastActionKind",
    "on_update_toast_action",
];

fn assert_no_update_toast_calls(path: &str, src: &str) {
    for token in TOAST_TOKENS {
        assert!(
            !src.contains(token),
            "{path} still contains update-toast token {token}"
        );
    }
}

fn assert_icon_hidden_when_no_update(sidebar: &str) {
    let brand = between(
        sidebar,
        "fn render_sidebar_brand(",
        "pub(crate) fn render_sidebar(",
    );
    let icon = between(
        sidebar,
        ".when_some(self.available_update.as_ref(), |el, info| {",
        "pub(crate) fn render_sidebar(",
    );
    assert!(
        icon.contains("Button::new(\"sidebar-update-available\")"),
        "src/app/sidebar.rs must render the update icon only inside when_some(available_update)"
    );
    assert!(
        icon.contains("icons/download.svg"),
        "src/app/sidebar.rs update icon must use icons/download.svg"
    );
    assert!(
        icon.contains("px(13.)"),
        "src/app/sidebar.rs update icon must be 13px"
    );
    assert!(
        !icon.contains("px(14.)"),
        "src/app/sidebar.rs update icon must not stay at 14px after the circular badge"
    );
    assert!(
        icon.contains("px(24.)"),
        "src/app/sidebar.rs update icon button must be 24x24"
    );
    assert!(
        icon.contains("px(22.)") && icon.contains(".rounded_full()"),
        "src/app/sidebar.rs update icon must draw a 22x22 fully rounded circle"
    );
    assert!(
        brand.contains("0.18")
            && brand.contains("0.12")
            && brand.contains("0.45")
            && brand.contains("0.40"),
        "src/app/sidebar.rs badge fill/border alphas must be 18%/45% dark and 12%/40% light"
    );
    assert!(
        brand.contains("update_icon_fill_alpha + 0.10"),
        "src/app/sidebar.rs badge hover must add 10 points of fill alpha"
    );
    assert!(
        icon.contains(".opacity(if update_busy {\n                                    0.55\n                                } else {\n                                    update_icon_opacity\n                                })"),
        "src/app/sidebar.rs pulse opacity must yield to 0.55 while update_busy"
    );
    assert!(
        icon.contains(".when(!update_busy, |el| {\n                                    el.hover(move |s| s.bg(update_icon_fill_hover))\n                                })"),
        "src/app/sidebar.rs badge hover must be gated off while update_busy"
    );
    assert!(
        !icon.contains(".justify_center()\n                                .hover(move |s| s.bg(update_icon_fill_hover))"),
        "src/app/sidebar.rs badge hover must not stay unconditional"
    );
    assert!(
        brand.contains(".gap(px(4.))"),
        "src/app/sidebar.rs brand row must gap 4px before the update icon"
    );
    assert!(
        brand.contains("0x60a5fa") && brand.contains("0x1d4ed8"),
        "src/app/sidebar.rs update icon must use #60a5fa dark / #1d4ed8 light"
    );
    let badge = between(
        &icon,
        "Button::new(\"sidebar-update-available\")",
        "id(\"sidebar-update-badge\")",
    );
    assert!(
        badge.contains("this.begin_apply_update(info, cx);"),
        "src/app/sidebar.rs update icon click must call this.begin_apply_update(info, cx)"
    );
    let apply = badge
        .find("this.begin_apply_update(info, cx);")
        .expect("sidebar-update-available on_click lost begin_apply_update");
    let error_gate = "if this.update_status.as_ref().is_some_and(|s| s.is_error()) {\n                                    this.open_settings_about(window, cx);\n                                }";
    assert!(
        badge.contains(error_gate),
        "src/app/sidebar.rs must open About only inside the update_status is_error gate"
    );
    assert!(
        apply < badge.find(error_gate).unwrap(),
        "src/app/sidebar.rs must apply first, then open About only if update_status is_error"
    );
    assert_eq!(
        badge.matches("open_settings_about").count(),
        1,
        "src/app/sidebar.rs update icon must not open About unconditionally"
    );
    assert!(
        badge.contains(".disabled(update_busy)"),
        "src/app/sidebar.rs update icon must disable while an update is in progress"
    );
    assert!(
        badge.contains("if this.update_busy {\n                                return;"),
        "src/app/sidebar.rs update icon click must return while update_busy"
    );
    assert!(
        badge.contains("\"Updating…\".to_string()")
            && badge.contains("format!(\"Update to v{}\", info.latest_version)"),
        "src/app/sidebar.rs update icon tooltip must match Settings > About"
    );
    assert!(
        !icon.contains("begin_update_check") && !icon.contains("begin_update_action"),
        "src/app/sidebar.rs update icon click must call begin_apply_update directly, not begin_update_check or begin_update_action"
    );
    assert!(
        icon.contains("cx.stop_propagation();"),
        "src/app/sidebar.rs update icon must stop mouse-down so it does not drag the window"
    );
    assert!(
        !icon.contains("brand-menu-update")
            && !icon.contains("app-brand-popover")
            && !icon.contains("render_app_brand_popover")
            && !icon.contains("render_logo_menu_overlay"),
        "src/app/sidebar.rs badge region must not span the logo popover"
    );
    let overlay = sidebar
        .find("fn render_logo_menu_overlay(")
        .expect("src/app/sidebar.rs lost render_logo_menu_overlay");
    let sidebar_fn = sidebar
        .find("pub(crate) fn render_sidebar(")
        .expect("src/app/sidebar.rs lost render_sidebar");
    assert!(
        overlay > sidebar_fn,
        "render_logo_menu_overlay must sit below render_sidebar so badge pins cannot match popover"
    );
}

fn assert_logo_menu_does_not_apply(sidebar: &str) {
    let menu = between(
        sidebar,
        "fn render_app_brand_popover(",
        "this.force_quit_app(cx);",
    );
    let update_item = between(
        &menu,
        ".when(self.available_update.is_some(), |el| {",
        "\"brand-menu-settings\"",
    );
    assert!(
        update_item.contains("\"Update available\""),
        "src/app/sidebar.rs brand menu must label the update row Update available"
    );
    assert!(
        update_item.contains("this.open_settings_about(window, cx);"),
        "src/app/sidebar.rs brand menu Update available must open Settings > About"
    );
    assert!(
        !update_item.contains("begin_apply_update"),
        "src/app/sidebar.rs brand menu must not call begin_apply_update"
    );
    assert!(
        !update_item.contains("begin_update_check"),
        "src/app/sidebar.rs brand menu must not call begin_update_check"
    );
    assert!(
        !menu.contains("Open releases on GitHub"),
        "src/app/sidebar.rs brand menu must not show Open releases on GitHub"
    );
}

fn assert_about_has_apply_path(about: &str) {
    assert!(
        about.contains("this.begin_apply_update(info, cx);"),
        "src/app/settings_panel/about.rs must call begin_apply_update when an update is available"
    );
    assert!(
        about.contains("this.begin_update_check(true, cx);"),
        "src/app/settings_panel/about.rs must call begin_update_check when no update is available"
    );
    assert!(
        about.contains("format!(\"Update to v{}\", info.latest_version)"),
        "src/app/settings_panel/about.rs must label the apply button Update to v{{latest}}"
    );
    assert!(
        about.contains("check_btn.primary()"),
        "src/app/settings_panel/about.rs must use a primary button for Update to v{{latest}}"
    );
    assert!(
        about.contains("if let Some(status) = self.update_status.as_ref()"),
        "src/app/settings_panel/about.rs must show the status line only when present"
    );
}

fn assert_pulse_does_not_run_hidden_or_reduce_motion(flow: &str) {
    let wanted = between(
        flow,
        "pub(crate) fn update_icon_pulse_wanted(",
        "pub(crate) fn update_icon_pulse_opacity(",
    );
    assert!(
        wanted.contains("has_update && !window_hidden_to_tray && !reduce_motion"),
        "update_icon_pulse_wanted must require an update, a visible window, and reduce_motion off"
    );
    assert!(
        !flow.contains("with_animation") && !flow.contains("request_animation_frame"),
        "src/app/update_flow/mod.rs must not pulse with with_animation or request_animation_frame"
    );
    let sidebar = sidebar();
    assert!(
        !sidebar.contains("with_animation") && !sidebar.contains("request_animation_frame"),
        "src/app/sidebar.rs must not pulse with with_animation or request_animation_frame"
    );
}

fn assert_at_most_one_pulse_task(flow: &str) {
    let spawn = between(
        flow,
        "fn spawn_update_icon_pulse(",
        "pub(crate) fn begin_update_action(",
    );
    assert!(
        spawn.contains("if self.update_icon_pulse_alive {\n            return;"),
        "spawn_update_icon_pulse must refuse to start when a pulse task is already alive"
    );
    assert!(
        spawn.contains("if self.update_icon_pulse_task.is_some() {\n            return;"),
        "spawn_update_icon_pulse must refuse to start when a pulse Task handle is already stored"
    );
    assert!(
        !spawn.contains(".detach()"),
        "spawn_update_icon_pulse must keep the Task handle so dropping it cancels timer wakeups"
    );
    let sync = between(
        flow,
        "pub(crate) fn sync_update_icon_pulse(",
        "fn spawn_update_icon_pulse(",
    );
    assert!(
        sync.contains("self.update_icon_pulse_task = None;"),
        "sync_update_icon_pulse must drop the pulse Task when the pulse should not run"
    );
}

fn assert_pulse_sync_runs_before_hidden_return(app_mod: &str) {
    let render = between(app_mod, "fn render(", "if self.window_hidden_to_tray {");
    assert!(
        render.contains("self.sync_update_icon_pulse(cx);"),
        "src/app/mod.rs render must sync the update icon pulse before the hidden-to-tray early return"
    );
    let hidden = between(
        app_mod,
        "self.sync_update_icon_pulse(cx);",
        "Skip laying out/shaping/painting the full UI tree",
    );
    assert!(
        hidden.contains("if self.window_hidden_to_tray {"),
        "src/app/mod.rs must keep the window_hidden_to_tray early return after pulse sync"
    );
}

fn assert_channel_switch_clears_status(actions: &str) {
    let set_channel = between(
        actions,
        "pub(crate) fn set_update_channel(",
        "pub(crate) fn register_browser_host(",
    );
    assert!(
        set_channel.contains("self.available_update = None;"),
        "set_update_channel must clear available_update"
    );
    assert!(
        set_channel.contains("self.update_status = None;"),
        "set_update_channel must clear the About status line"
    );
    assert!(
        set_channel.contains("self.sync_update_icon_pulse(cx);"),
        "set_update_channel must stop the update icon pulse"
    );
}

fn assert_background_checks_stay_quiet(flow: &str) {
    let finished = between(
        flow,
        "pub(crate) fn on_update_check_finished(",
        "pub(crate) fn apply_pending_whats_new(",
    );
    assert!(
        finished.contains("if interactive {\n                    self.update_status = Some(UpdateStatus::UpToDate);"),
        "background up-to-date checks must not set You're up to date"
    );
    assert!(
        finished.contains("if interactive {\n                    self.update_status = Some(UpdateStatus::Error(message));"),
        "background update checks must not show an error status"
    );
}

fn crlf(src: &str) -> String {
    lf(src).replace('\n', "\r\n")
}

#[test]
fn update_toast_calls_are_gone() {
    for (path, src) in [
        ("src/app/toast.rs", toast()),
        ("src/app/update_flow/mod.rs", update_flow()),
        ("src/app/mod.rs", app_mod()),
        ("src/app/settings_actions.rs", settings_actions()),
        ("src/app/sidebar.rs", sidebar()),
        ("src/app/settings_panel/about.rs", about()),
    ] {
        assert_no_update_toast_calls(path, &src);
    }
}

#[test]
fn update_icon_is_hidden_when_no_update() {
    assert_icon_hidden_when_no_update(&sidebar());
}

#[test]
fn icon_click_applies_update_and_logo_menu_does_not() {
    let sidebar = sidebar();
    assert_icon_hidden_when_no_update(&sidebar);
    assert_logo_menu_does_not_apply(&sidebar);
}

#[test]
fn about_has_the_apply_path() {
    assert_about_has_apply_path(&about());
}

#[test]
fn pulse_does_not_run_while_hidden_or_with_reduce_motion() {
    assert_pulse_does_not_run_hidden_or_reduce_motion(&update_flow());
}

#[test]
fn at_most_one_pulse_task_can_start() {
    assert_at_most_one_pulse_task(&update_flow());
}

#[test]
fn pulse_sync_does_not_undo_hidden_window_early_return() {
    assert_pulse_sync_runs_before_hidden_return(&app_mod());
}

#[test]
fn changing_update_channel_clears_update_status_and_icon() {
    assert_channel_switch_clears_status(&settings_actions());
}

#[test]
fn background_checks_never_show_error_or_up_to_date() {
    assert_background_checks_stay_quiet(&update_flow());
}

#[test]
fn update_icon_pins_pass_on_crlf_sources() {
    let sidebar = production(&crlf(include_str!("sidebar.rs")));
    let about = production(&crlf(include_str!("settings_panel/about.rs")));
    let flow = production(&crlf(include_str!("update_flow/mod.rs")));
    let toast = production(&crlf(include_str!("toast.rs")));
    let app_mod = production(&crlf(include_str!("mod.rs")));
    let actions = production(&crlf(include_str!("settings_actions.rs")));
    assert!(
        !sidebar.contains('\r') && !flow.contains('\r') && !about.contains('\r'),
        "production() must normalize CRLF sources to LF"
    );
    assert_no_update_toast_calls("src/app/toast.rs", &toast);
    assert_no_update_toast_calls("src/app/update_flow/mod.rs", &flow);
    assert_no_update_toast_calls("src/app/mod.rs", &app_mod);
    assert_icon_hidden_when_no_update(&sidebar);
    assert_logo_menu_does_not_apply(&sidebar);
    assert_about_has_apply_path(&about);
    assert_pulse_does_not_run_hidden_or_reduce_motion(&flow);
    assert_at_most_one_pulse_task(&flow);
    assert_pulse_sync_runs_before_hidden_return(&app_mod);
    assert_channel_switch_clears_status(&actions);
    assert_background_checks_stay_quiet(&flow);
}

//! Toolbar More (⋮) popover shares logo-menu chrome, actions, and dismissal.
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

fn crlf(src: &str) -> String {
    lf(src).replace('\n', "\r\n")
}

fn helpers() -> String {
    production(include_str!("popover_menu.rs"))
}

fn title_bar() -> String {
    production(include_str!("title_bar.rs"))
}

fn sidebar() -> String {
    production(include_str!("sidebar.rs"))
}

fn app_mod() -> String {
    production(include_str!("mod.rs"))
}

fn assert_shared_palette_and_disabled_styling(helpers: &str) {
    let palette = between(
        helpers,
        "pub(crate) fn logo_menu_palette(",
        "pub(crate) fn logo_menu_separator(",
    );
    assert!(
        palette.contains("0x262626") && palette.contains("0xeaeaea"),
        "shared logo_menu_palette must keep Default hover #262626 dark / #eaeaea light"
    );
    let row = between(
        helpers,
        "fn logo_menu_row(",
        "pub(crate) fn popover_menu_panel(",
    );
    assert!(
        row.contains(".h(px(32.))")
            && row.contains(".px(px(10.))")
            && row.contains(".size(px(16.))"),
        "shared logo_menu_row must keep 32px height, 10px pad, 16px icons"
    );
    assert!(
        row.contains("icon_color.opacity(0.45)") && row.contains("label_color.opacity(0.45)"),
        "disabled rows must mute icon and label with opacity(0.45)"
    );
    let enabled_at = row
        .find(".when(!disabled, |el| {")
        .expect("logo_menu_row must gate hover/click on !disabled");
    let enabled_region = &row[enabled_at..];
    let enabled_end = enabled_region
        .find("})")
        .expect("logo_menu_row !disabled when() must close");
    let enabled = &enabled_region[..=enabled_end];
    let after_enabled = &enabled_region[enabled_end + 2..];
    assert!(
        enabled.contains(".cursor_pointer()")
            && enabled.contains(".hover(move |s| s.bg(hover))")
            && enabled.contains(".on_click(on_click)"),
        "enabled rows must have pointer cursor, hover fill, and click handler"
    );
    assert!(
        !row.contains("el.opacity(0.55)"),
        "disabled rows must not use whole-row opacity(0.55)"
    );
    assert!(
        !after_enabled.contains(".cursor_pointer()")
            && !after_enabled.contains(".hover(move |s| s.bg(hover))")
            && !after_enabled.contains(".on_click(on_click)"),
        "disabled rows must not attach pointer, hover, or click"
    );
}

fn assert_title_bar_uses_shared_popover(title_bar: &str) {
    assert!(
        !title_bar.contains("dropdown_menu_with_anchor"),
        "src/app/title_bar.rs must not use dropdown_menu_with_anchor for queue-overflow"
    );
    assert!(
        !title_bar.contains("PopupMenuItem"),
        "src/app/title_bar.rs must not use PopupMenuItem for queue-overflow"
    );
    assert!(
        !title_bar.contains("queue_overflow_menu_builder"),
        "src/app/title_bar.rs must not keep queue_overflow_menu_builder"
    );
    let overflow = between(
        title_bar,
        "Button::new(\"queue-overflow\")",
        "Button::new(\"add-download\")",
    );
    assert!(
        overflow.contains(".when(!self.more_menu_open, |el| el.tooltip(\"More actions\"))"),
        "More actions tooltip must apply only when !self.more_menu_open"
    );
    assert!(
        !overflow.contains(".tooltip(\"More actions\")\n"),
        "src/app/title_bar.rs must not attach .tooltip(\"More actions\") unconditionally"
    );
    assert!(
        title_bar.contains("popover_menu_overlay("),
        "src/app/title_bar.rs more menu must render through popover_menu_overlay("
    );
    assert!(
        title_bar.contains("popover_menu_panel(")
            && title_bar.contains("\"queue-overflow-popover\"")
            && title_bar.contains("px(196.)"),
        "src/app/title_bar.rs more menu must use shared popover_menu_panel at 196px"
    );
    assert!(
        title_bar.contains("Corner::BottomRight")
            && title_bar.contains("logo_menu_palette(&theme, self.settings.active_preset())"),
        "src/app/title_bar.rs more menu must share logo_menu_palette and BottomRight anchor"
    );
}

fn assert_more_menu_actions(title_bar: &str) {
    let menu = between(
        title_bar,
        "fn render_more_menu_popover(",
        "this.confirm_clear_all(window, cx);",
    );
    assert!(
        menu.contains("\"Pause all\"")
            && menu.contains("IconName::Minus")
            && menu.contains("JobState::Queued | JobState::Starting | JobState::Downloading")
            && menu.contains("EngineCommand::PauseAll"),
        "Pause all must use Minus and PauseAll when any queued/starting/downloading job exists"
    );
    assert!(
        menu.contains("\"Resume all\"")
            && menu.contains("IconName::Redo2")
            && menu.contains("j.state == JobState::Paused")
            && menu.contains("EngineCommand::ResumeAll"),
        "Resume all must use Redo2 and ResumeAll when any paused job exists"
    );
    assert!(
        menu.contains("\"Retry all\"")
            && menu.contains("IconName::Redo")
            && menu.contains("JobState::Failed | JobState::Canceled")
            && menu.contains("EngineCommand::RetryAll"),
        "Retry all must use Redo and RetryAll when any failed/canceled job exists"
    );
    assert!(
        menu.contains("\"Clear all\"")
            && menu.contains("IconName::Delete")
            && menu.contains("j.state.is_terminal()"),
        "Clear all must use Delete and terminal jobs"
    );
    assert_eq!(
        menu.matches("logo_menu_separator(separator)").count(),
        2,
        "more menu must keep two inset separators (after Resume, after Retry)"
    );
    assert!(
        menu.contains("!can_pause")
            && menu.contains("!can_resume")
            && menu.contains("!can_retry")
            && menu.contains("!can_clear"),
        "more menu rows must pass disabled: !can_* into the shared row helper"
    );
}

fn assert_mutual_exclusivity(sidebar: &str, title_bar: &str, app_mod: &str) {
    let logo_toggle = between(
        sidebar,
        "this.logo_menu_open = !logo_menu_open;",
        "cx.notify();",
    );
    assert!(
        logo_toggle.contains("if this.logo_menu_open {")
            && logo_toggle.contains("this.more_menu_open = false;"),
        "opening the logo menu must set more_menu_open = false"
    );
    let more_toggle = between(
        title_bar,
        "this.more_menu_open = !more_menu_open;",
        "cx.notify();",
    );
    assert!(
        more_toggle.contains("if this.more_menu_open {")
            && more_toggle.contains("this.logo_menu_open = false;"),
        "opening the more menu must set logo_menu_open = false"
    );
    let settings = between(
        app_mod,
        "if filter == FilterKind::Settings {",
        "self.sync_extension_settings_from_bridge(true);",
    );
    assert!(
        settings.contains("self.more_menu_open = false;"),
        "switching filter to Settings must set more_menu_open = false"
    );
}

fn assert_escape_closes_more_menu(app_mod: &str) {
    let escape = between(
        app_mod,
        "pub(crate) fn handle_escape_keystroke(",
        "false\n    }\n}",
    );
    let logo = escape
        .find("if self.logo_menu_open {")
        .expect("Escape must still close logo_menu_open");
    let more = escape
        .find("if self.more_menu_open {")
        .expect("Escape must close more_menu_open");
    let settings = escape
        .find("if self.filter == FilterKind::Settings {")
        .expect("Escape must still leave Settings after menus");
    assert!(
        logo < more && more < settings,
        "Escape must close logo then more menus before leaving Settings"
    );
    let more_arm = between(
        &escape,
        "if self.more_menu_open {",
        "if self.filter == FilterKind::Settings {",
    );
    assert!(
        more_arm.contains("self.more_menu_open = false;"),
        "Escape more-menu arm must set more_menu_open = false"
    );
}

#[test]
fn shared_palette_and_disabled_row_styling() {
    assert_shared_palette_and_disabled_styling(&helpers());
}

#[test]
fn title_bar_queue_overflow_uses_shared_popover_not_popup_menu() {
    assert_title_bar_uses_shared_popover(&title_bar());
}

#[test]
fn more_menu_keeps_four_actions_icons_separators_and_disabled_rules() {
    assert_more_menu_actions(&title_bar());
}

#[test]
fn logo_and_more_menus_are_mutually_exclusive_and_settings_closes_more() {
    assert_mutual_exclusivity(&sidebar(), &title_bar(), &app_mod());
}

#[test]
fn escape_closes_more_menu_in_the_same_tier_as_logo_menu() {
    assert_escape_closes_more_menu(&app_mod());
}

#[test]
fn more_menu_pins_pass_on_crlf_sources() {
    let helpers = production(&crlf(include_str!("popover_menu.rs")));
    let title_bar = production(&crlf(include_str!("title_bar.rs")));
    let sidebar = production(&crlf(include_str!("sidebar.rs")));
    let app_mod = production(&crlf(include_str!("mod.rs")));
    assert!(
        !helpers.contains('\r')
            && !title_bar.contains('\r')
            && !sidebar.contains('\r')
            && !app_mod.contains('\r'),
        "production() must normalize CRLF sources to LF"
    );
    assert_shared_palette_and_disabled_styling(&helpers);
    assert_title_bar_uses_shared_popover(&title_bar);
    assert_more_menu_actions(&title_bar);
    assert_mutual_exclusivity(&sidebar, &title_bar, &app_mod);
    assert_escape_closes_more_menu(&app_mod);
}

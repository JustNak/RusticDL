//! Settings / About entry points. Each source is cut at its first
//! `#[cfg(test)]` so these assertions only see production code.
//!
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

/// Region from `start` up to (not including) the first `end` after it. Both
/// tokens must be present; a missing end token is a failure, never "rest of
/// file".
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

fn main_rs() -> String {
    production(include_str!("../main.rs"))
}

fn shortcuts() -> String {
    production(include_str!("shortcuts.rs"))
}

fn app_mod() -> String {
    production(include_str!("mod.rs"))
}

fn settings_panel() -> String {
    production(include_str!("settings_panel/mod.rs"))
}

fn assert_queue_sidebar_has_no_settings_or_about_rows(sidebar: &str) {
    let body = between(
        sidebar,
        "pub(crate) fn render_sidebar(",
        "pub(crate) fn render_settings_sidebar(",
    );
    for token in [
        "\"Settings\"",
        "FilterKind::Settings",
        "\"nav-about\"",
        "\"About\"",
        "icons/info.svg",
        ".child(div().flex_1())",
    ] {
        assert!(
            !body.contains(token),
            "src/app/sidebar.rs render_sidebar still contains {token}"
        );
    }
    assert!(
        body.contains("\"Failed\""),
        "src/app/sidebar.rs render_sidebar lost the Failed row"
    );
}

fn assert_brand_menu_settings_item_opens_settings(sidebar: &str) {
    let menu = between(
        sidebar,
        "fn render_app_brand_popover(",
        "pub(crate) fn render_sidebar(",
    );
    let item = menu
        .find("\"brand-menu-settings\"")
        .expect("src/app/sidebar.rs brand menu has no \"brand-menu-settings\"");
    let call = menu[item..]
        .find("this.open_settings(None, window, cx);")
        .expect("brand menu Settings must call this.open_settings(None, window, cx)");
    let about = menu
        .find("\"brand-menu-about\"")
        .expect("src/app/sidebar.rs brand menu lost the About item");
    assert!(
        item + call < about,
        "Settings handler must belong to the Settings item"
    );
}

fn assert_brand_menu_about_item_opens_settings_about(sidebar: &str) {
    let menu = between(sidebar, "\"brand-menu-about\"", "\"brand-menu-exit\"");
    assert!(
        menu.contains("this.open_settings_about(window, cx);"),
        "src/app/sidebar.rs brand menu About must call this.open_settings_about(window, cx)"
    );
    assert!(
        menu.contains("format!(\"About {APP_NAME}\")"),
        "src/app/sidebar.rs brand menu About must use format!(\"About {{APP_NAME}}\")"
    );
    assert!(
        !menu.contains("open_about_dialog"),
        "src/app/sidebar.rs brand menu About still calls open_about_dialog"
    );
}

fn assert_macos_about_menu_restores_window_then_opens_settings_about(main: &str) {
    assert!(
        main.contains("MenuItem::action(format!(\"About {APP_NAME}\"), OpenAbout)"),
        "src/main.rs lost MenuItem::action(format!(\"About {{APP_NAME}}\"), OpenAbout)"
    );
    let handler = between(
        main,
        "cx.on_action(move |_: &OpenAbout, cx| {",
        "cx.on_action(",
    );
    let restore = handler
        .find("app.restore_main_window_now(cx)")
        .expect("src/main.rs OpenAbout must restore a tray-hidden window");
    let open = handler
        .find("app.open_settings_about(window, cx)")
        .expect("src/main.rs OpenAbout must call app.open_settings_about(window, cx)");
    assert!(restore < open);
}

fn assert_macos_settings_menu_and_cmd_comma_open_settings(main: &str) {
    assert!(
        main.contains("MenuItem::action(\"Settings…\", OpenSettings)"),
        "src/main.rs lost MenuItem::action(\"Settings…\", OpenSettings)"
    );
    assert!(
        main.contains("KeyBinding::new(\"cmd-,\", OpenSettings, None)"),
        "src/main.rs lost KeyBinding::new(\"cmd-,\", OpenSettings, None)"
    );
    let handler = between(
        main,
        "cx.on_action(move |_: &OpenSettings, cx| {",
        "cx.on_action(",
    );
    let restore = handler
        .find("app.restore_main_window_now(cx)")
        .expect("src/main.rs OpenSettings must restore a tray-hidden window");
    let open = handler
        .find("app.open_settings(None, window, cx)")
        .expect("src/main.rs OpenSettings must call app.open_settings(None, window, cx)");
    assert!(restore < open);
}

fn assert_secondary_comma_shortcut_opens_settings(shortcuts: &str) {
    let arm = between(shortcuts, "if secondary_only && key == \",\" {", "return;");
    assert!(
        arm.contains("self.open_settings(None, window, cx);"),
        "src/app/shortcuts.rs Ctrl+, / Cmd+, must call self.open_settings(None, window, cx)"
    );
}

fn assert_settings_panel_renders_the_about_category(panel: &str) {
    assert!(
        panel.contains("mod about;"),
        "src/app/settings_panel/mod.rs is missing mod about;"
    );
    assert!(
        panel.contains("SettingsCategory::About => {"),
        "src/app/settings_panel/mod.rs is missing SettingsCategory::About => {{"
    );
    assert!(
        panel.contains("self.render_settings_about(cx)"),
        "src/app/settings_panel/mod.rs is missing self.render_settings_about(cx)"
    );
}

fn assert_about_popup_is_gone(app_mod: &str, sources: &[(&str, String)]) {
    assert!(
        !app_mod.contains("mod about_dialog;"),
        "src/app/mod.rs still declares mod about_dialog"
    );
    for (path, src) in sources {
        assert!(
            !src.contains("open_about_dialog"),
            "{path} still calls open_about_dialog"
        );
    }
}

fn popup_sources() -> Vec<(&'static str, String)> {
    vec![
        ("src/app/mod.rs", app_mod()),
        ("src/app/sidebar.rs", sidebar()),
        ("src/main.rs", main_rs()),
        ("src/app/shortcuts.rs", shortcuts()),
        (
            "src/app/tray_lifecycle.rs",
            production(include_str!("tray_lifecycle.rs")),
        ),
        (
            "src/app/update_flow/mod.rs",
            production(include_str!("update_flow/mod.rs")),
        ),
        ("src/app/toast.rs", production(include_str!("toast.rs"))),
        (
            "src/app/title_bar.rs",
            production(include_str!("title_bar.rs")),
        ),
    ]
}

#[test]
fn queue_sidebar_has_no_settings_or_about_rows() {
    assert_queue_sidebar_has_no_settings_or_about_rows(&sidebar());
}

#[test]
fn brand_menu_settings_item_opens_settings() {
    assert_brand_menu_settings_item_opens_settings(&sidebar());
}

#[test]
fn brand_menu_about_item_opens_settings_about() {
    assert_brand_menu_about_item_opens_settings_about(&sidebar());
}

#[test]
fn macos_about_menu_restores_window_then_opens_settings_about() {
    assert_macos_about_menu_restores_window_then_opens_settings_about(&main_rs());
}

#[test]
fn macos_settings_menu_and_cmd_comma_open_settings() {
    assert_macos_settings_menu_and_cmd_comma_open_settings(&main_rs());
}

#[test]
fn secondary_comma_shortcut_opens_settings() {
    assert_secondary_comma_shortcut_opens_settings(&shortcuts());
}

#[test]
fn settings_panel_renders_the_about_category() {
    assert_settings_panel_renders_the_about_category(&settings_panel());
}

#[test]
fn about_popup_is_gone() {
    assert_about_popup_is_gone(&app_mod(), &popup_sources());
}

/// CRLF copies of the same sources (what a Windows checkout feeds
/// `include_str!`) must pass every assertion above.
#[test]
fn entry_point_pins_pass_on_crlf_sources() {
    let crlf = |src: &str| lf(src).replace('\n', "\r\n");
    let sidebar = production(&crlf(include_str!("sidebar.rs")));
    let main = production(&crlf(include_str!("../main.rs")));
    let shortcuts = production(&crlf(include_str!("shortcuts.rs")));
    let app_mod = production(&crlf(include_str!("mod.rs")));
    let panel = production(&crlf(include_str!("settings_panel/mod.rs")));
    assert!(
        !sidebar.contains('\r') && !main.contains('\r') && !panel.contains('\r'),
        "production() must normalize CRLF sources to LF"
    );
    assert_queue_sidebar_has_no_settings_or_about_rows(&sidebar);
    assert_brand_menu_settings_item_opens_settings(&sidebar);
    assert_brand_menu_about_item_opens_settings_about(&sidebar);
    assert_macos_about_menu_restores_window_then_opens_settings_about(&main);
    assert_macos_settings_menu_and_cmd_comma_open_settings(&main);
    assert_secondary_comma_shortcut_opens_settings(&shortcuts);
    assert_settings_panel_renders_the_about_category(&panel);
    let sources: Vec<(&str, String)> = popup_sources()
        .into_iter()
        .map(|(path, _)| (path, production(&crlf_for(path))))
        .collect();
    assert_about_popup_is_gone(&app_mod, &sources);
}

fn crlf_for(path: &str) -> String {
    let src = match path {
        "src/app/mod.rs" => include_str!("mod.rs"),
        "src/app/sidebar.rs" => include_str!("sidebar.rs"),
        "src/main.rs" => include_str!("../main.rs"),
        "src/app/shortcuts.rs" => include_str!("shortcuts.rs"),
        "src/app/tray_lifecycle.rs" => include_str!("tray_lifecycle.rs"),
        "src/app/update_flow/mod.rs" => include_str!("update_flow/mod.rs"),
        "src/app/toast.rs" => include_str!("toast.rs"),
        "src/app/title_bar.rs" => include_str!("title_bar.rs"),
        other => panic!("no source for {other}"),
    };
    lf(src).replace('\n', "\r\n")
}

#[test]
fn between_fails_when_the_end_token_is_missing() {
    let src = "start-token\nbody\n";
    let err = std::panic::catch_unwind(|| between(src, "start-token", "end-token"))
        .expect_err("between must fail when end token end-token is missing");
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        msg.contains("missing end token after start-token: end-token"),
        "between panic must name the missing end token, got {msg:?}"
    );
}

#[test]
fn lf_normalizes_crlf_and_bare_cr_is_left_alone() {
    assert_eq!(lf("a\r\nb\r\n"), "a\nb\n");
    assert_eq!(lf("a\nb\n"), "a\nb\n");
}

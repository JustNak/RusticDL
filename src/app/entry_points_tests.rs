//! Settings / About entry points. Each source is cut at its first
//! `#[cfg(test)]` so these assertions only see production code.

fn production(src: &'static str) -> &'static str {
    src.split("#[cfg(test)]")
        .next()
        .expect("source before #[cfg(test)]")
}

fn between<'a>(src: &'a str, start: &str, end: &str) -> &'a str {
    let from = src
        .find(start)
        .unwrap_or_else(|| panic!("missing start token: {start}"));
    let rest = &src[from..];
    let to = rest[start.len()..]
        .find(end)
        .map(|i| i + start.len())
        .unwrap_or(rest.len());
    &rest[..to]
}

const SIDEBAR: &str = include_str!("sidebar.rs");
const MAIN: &str = include_str!("../main.rs");
const SHORTCUTS: &str = include_str!("shortcuts.rs");
const APP_MOD: &str = include_str!("mod.rs");
const SETTINGS_PANEL: &str = include_str!("settings_panel/mod.rs");

#[test]
fn queue_sidebar_has_no_settings_or_about_rows() {
    let body = between(
        production(SIDEBAR),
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

#[test]
fn brand_menu_settings_item_opens_settings() {
    let menu = between(
        production(SIDEBAR),
        "let brand_menu = {",
        "h_flex()\n            .id(\"sidebar-brand\")",
    );
    let item = menu
        .find("PopupMenuItem::new(\"Settings…\")")
        .expect("src/app/sidebar.rs brand menu has no PopupMenuItem::new(\"Settings…\")");
    let call = menu[item..]
        .find("app.open_settings(None, window, cx);")
        .expect("brand menu Settings… must call app.open_settings(None, window, cx)");
    let about = menu
        .find("PopupMenuItem::new(format!(\"About {APP_NAME}…  v{APP_VERSION}\"))")
        .expect("src/app/sidebar.rs brand menu lost the About item");
    assert!(
        item + call < about,
        "Settings… handler must belong to the Settings… item"
    );
}

#[test]
fn brand_menu_about_item_opens_settings_about() {
    let menu = between(
        production(SIDEBAR),
        "PopupMenuItem::new(format!(\"About {APP_NAME}…  v{APP_VERSION}\"))",
        "PopupMenuItem::new(\"Exit\")",
    );
    assert!(
        menu.contains("app.open_settings_about(window, cx);"),
        "src/app/sidebar.rs brand menu About must call app.open_settings_about(window, cx)"
    );
    assert!(!menu.contains("open_about_dialog"));
}

#[test]
fn macos_about_menu_restores_window_then_opens_settings_about() {
    let main = production(MAIN);
    assert!(main.contains("MenuItem::action(format!(\"About {APP_NAME}\"), OpenAbout)"));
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

#[test]
fn macos_settings_menu_and_cmd_comma_open_settings() {
    let main = production(MAIN);
    assert!(main.contains("MenuItem::action(\"Settings…\", OpenSettings)"));
    assert!(main.contains("KeyBinding::new(\"cmd-,\", OpenSettings, None)"));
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

#[test]
fn secondary_comma_shortcut_opens_settings() {
    let shortcuts = production(SHORTCUTS);
    let arm = between(shortcuts, "if secondary_only && key == \",\" {", "return;");
    assert!(
        arm.contains("self.open_settings(None, window, cx);"),
        "src/app/shortcuts.rs Ctrl+, / Cmd+, must call self.open_settings(None, window, cx)"
    );
}

#[test]
fn settings_panel_renders_the_about_category() {
    let panel = production(SETTINGS_PANEL);
    assert!(panel.contains("mod about;"));
    assert!(panel.contains(
        "SettingsCategory::About => {\n                                    self.render_settings_about(cx)"
    ));
}

#[test]
fn about_popup_is_gone() {
    assert!(
        !production(APP_MOD).contains("mod about_dialog;"),
        "src/app/mod.rs still declares mod about_dialog"
    );
    for (path, src) in [
        ("src/app/mod.rs", APP_MOD),
        ("src/app/sidebar.rs", SIDEBAR),
        ("src/main.rs", MAIN),
        ("src/app/shortcuts.rs", SHORTCUTS),
        (
            "src/app/tray_lifecycle.rs",
            include_str!("tray_lifecycle.rs"),
        ),
        (
            "src/app/update_flow/mod.rs",
            include_str!("update_flow/mod.rs"),
        ),
        ("src/app/toast.rs", include_str!("toast.rs")),
        ("src/app/title_bar.rs", include_str!("title_bar.rs")),
    ] {
        assert!(
            !production(src).contains("open_about_dialog"),
            "{path} still calls open_about_dialog"
        );
    }
}

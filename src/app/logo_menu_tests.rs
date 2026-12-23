//! Custom logo popover geometry, actions, tooltip, and Escape pins.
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

/// Overlay helpers live after `render_sidebar`, so the popover is the rest of
/// the file from `render_app_brand_popover`.
fn popover(src: &str) -> String {
    let start = "fn render_app_brand_popover(";
    let from = src
        .find(start)
        .unwrap_or_else(|| panic!("missing start token: {start}"));
    src[from..].to_string()
}

fn sidebar() -> String {
    production(include_str!("sidebar.rs"))
}

fn popover_menu() -> String {
    production(include_str!("popover_menu.rs"))
}

fn app_mod() -> String {
    production(include_str!("mod.rs"))
}

fn crlf(src: &str) -> String {
    lf(src).replace('\n', "\r\n")
}

fn assert_popover_geometry(sidebar: &str, helpers: &str) {
    let popover_fn = popover(sidebar);
    assert!(
        popover_fn.contains("logo_menu_palette(&theme, self.settings.active_preset())"),
        "src/app/sidebar.rs popover must take fill/hover/border/separator from logo_menu_palette"
    );
    assert!(
        !popover_fn.contains("let hover = theme.accent"),
        "src/app/sidebar.rs popover must not use theme.accent as hover (invisible on Default Dark)"
    );
    assert!(
        popover_fn.contains("popover_menu_panel(")
            && popover_fn.contains("\"app-brand-popover\"")
            && popover_fn.contains("px(236.)"),
        "src/app/sidebar.rs #app-brand-popover must use shared popover_menu_panel at 236px"
    );
    let panel = between(
        helpers,
        "pub(crate) fn popover_menu_panel(",
        "pub(crate) fn popover_menu_overlay(",
    );
    assert!(
        panel.contains(".w(width)"),
        "src/app/popover_menu.rs panel must set width"
    );
    assert!(
        panel.contains(".p(px(6.))"),
        "src/app/popover_menu.rs panel must pad 6px"
    );
    assert!(
        panel.contains(".rounded(px(10.))"),
        "src/app/popover_menu.rs panel must use 10px radius"
    );
    let row = between(
        helpers,
        "fn logo_menu_row(",
        "pub(crate) fn popover_menu_panel(",
    );
    assert!(
        row.contains(".h(px(32.))"),
        "src/app/popover_menu.rs logo menu rows must be 32px tall"
    );
    assert!(
        row.contains(".px(px(10.))"),
        "src/app/popover_menu.rs logo menu rows must pad 10px horizontally"
    );
    assert!(
        row.contains(".rounded(px(6.))"),
        "src/app/popover_menu.rs logo menu rows must use 6px radius"
    );
    assert!(
        row.contains(".size(px(16.))"),
        "src/app/popover_menu.rs logo menu icons must be size(px(16.))"
    );
}

fn assert_update_row_gated_and_opens_about(sidebar: &str) {
    let menu = popover(sidebar);
    let update = between(
        &menu,
        ".when(self.available_update.is_some(), |el| {",
        "\"brand-menu-settings\"",
    );
    assert!(
        update.contains("\"brand-menu-update\""),
        "src/app/sidebar.rs update row must use #brand-menu-update"
    );
    assert!(
        update.contains("\"Update available\""),
        "src/app/sidebar.rs update row must read Update available"
    );
    assert!(
        update.contains("this.open_settings_about(window, cx);"),
        "src/app/sidebar.rs Update available must call open_settings_about"
    );
    assert!(
        !update.contains("begin_apply_update"),
        "src/app/sidebar.rs Update available must never call begin_apply_update"
    );
    let settings = between(&menu, "\"brand-menu-settings\"", "\"brand-menu-about\"");
    assert!(
        !settings.contains("\"Update available\""),
        "src/app/sidebar.rs Update available must stay inside the available_update gate"
    );
}

fn assert_settings_about_exit_actions(sidebar: &str, helpers: &str) {
    let menu = popover(sidebar);
    let settings = between(&menu, "\"brand-menu-settings\"", "\"brand-menu-about\"");
    assert!(
        settings.contains("this.open_settings(None, window, cx);"),
        "src/app/sidebar.rs Settings must call open_settings(None, window, cx)"
    );
    assert!(
        settings.contains("\"Settings\""),
        "src/app/sidebar.rs Settings label must be Settings"
    );
    assert!(
        !menu.contains("\"Ctrl+,\""),
        "src/app/sidebar.rs render_app_brand_popover must not contain \"Ctrl+,\""
    );
    assert!(
        !menu.contains("\"⌘,\""),
        "src/app/sidebar.rs render_app_brand_popover must not contain \"⌘,\""
    );
    assert!(
        !menu.contains("APP_VERSION"),
        "src/app/sidebar.rs render_app_brand_popover must not contain APP_VERSION"
    );
    let row = between(
        helpers,
        "fn logo_menu_row(",
        "pub(crate) fn popover_menu_panel(",
    );
    assert!(
        !row.contains("hint:"),
        "src/app/popover_menu.rs logo_menu_row must not take a hint parameter"
    );
    assert!(
        !row.contains(".when_some(hint"),
        "src/app/popover_menu.rs logo_menu_row must not render a right-side hint"
    );
    let about = between(&menu, "\"brand-menu-about\"", "\"brand-menu-exit\"");
    assert!(
        about.contains("this.open_settings_about(window, cx);"),
        "src/app/sidebar.rs About must call open_settings_about(window, cx)"
    );
    assert!(
        about.contains("format!(\"About {APP_NAME}\")"),
        "src/app/sidebar.rs About label must be format!(\"About {{APP_NAME}}\")"
    );
    let exit = menu
        .find("\"brand-menu-exit\"")
        .expect("src/app/sidebar.rs brand menu has no \"brand-menu-exit\"");
    let quit = menu[exit..]
        .find("this.force_quit_app(cx);")
        .expect("src/app/sidebar.rs Exit must call force_quit_app(cx)");
    assert!(
        menu[exit..exit + quit].contains("\"Exit\""),
        "src/app/sidebar.rs Exit label must belong to the Exit row"
    );
}

fn assert_app_menu_tooltip_suppressed_when_open(sidebar: &str) {
    let brand = between(
        sidebar,
        "Button::new(\"app-brand-menu\")",
        ".on_mouse_down(MouseButton::Left, {",
    );
    assert!(
        brand.contains(".when(!self.logo_menu_open, |el| el.tooltip(\"App menu\"))"),
        "src/app/sidebar.rs App menu tooltip must apply only when !self.logo_menu_open"
    );
    assert!(
        !brand.contains(".tooltip(\"App menu\")\n"),
        "src/app/sidebar.rs must not attach .tooltip(\"App menu\") unconditionally"
    );
}

fn assert_escape_closes_logo_menu_before_settings_or_selection(app_mod: &str) {
    let escape = between(
        app_mod,
        "pub(crate) fn handle_escape_keystroke(",
        "false\n    }\n}",
    );
    let logo = escape
        .find("if self.logo_menu_open {")
        .expect("src/app/mod.rs handle_escape_keystroke must close logo_menu_open");
    let settings = escape
        .find("if self.filter == FilterKind::Settings {")
        .expect("src/app/mod.rs handle_escape_keystroke lost leave-Settings");
    let selection = escape
        .find("if !self.selected_ids.is_empty() {")
        .expect("src/app/mod.rs handle_escape_keystroke lost clear-selection");
    assert!(
        logo < settings,
        "Escape must close logo_menu_open before leaving Settings"
    );
    assert!(
        logo < selection,
        "Escape must close logo_menu_open before clearing selection"
    );
    let logo_arm = between(
        &escape,
        "if self.logo_menu_open {",
        "if self.filter == FilterKind::Settings {",
    );
    assert!(
        logo_arm.contains("self.logo_menu_open = false;"),
        "Escape logo-menu arm must set logo_menu_open = false"
    );
}

fn assert_no_stock_popup_menu(sidebar: &str, helpers: &str) {
    assert!(
        !sidebar.contains("PopupMenuItem"),
        "src/app/sidebar.rs must not use PopupMenuItem after the custom logo menu"
    );
    assert!(
        !sidebar.contains("dropdown_menu_with_anchor"),
        "src/app/sidebar.rs must not use dropdown_menu_with_anchor on the logo menu"
    );
    assert!(
        sidebar.contains("popover_menu_overlay("),
        "src/app/sidebar.rs logo menu must render through popover_menu_overlay("
    );
    assert!(
        helpers.contains("deferred("),
        "src/app/popover_menu.rs overlay must render through deferred("
    );
    assert!(
        helpers.contains("anchored()"),
        "src/app/popover_menu.rs overlay must render through anchored()"
    );
}

#[test]
fn popover_geometry_is_236_by_10_radius_with_6px_pad_and_32px_rows() {
    assert_popover_geometry(&sidebar(), &popover_menu());
}

#[test]
fn update_available_row_is_gated_and_opens_settings_about() {
    assert_update_row_gated_and_opens_about(&sidebar());
}

#[test]
fn settings_about_and_exit_call_the_right_entry_points() {
    assert_settings_about_exit_actions(&sidebar(), &popover_menu());
}

#[test]
fn app_menu_tooltip_is_suppressed_while_logo_menu_is_open() {
    assert_app_menu_tooltip_suppressed_when_open(&sidebar());
}

#[test]
fn escape_closes_logo_menu_before_leaving_settings_or_clearing_selection() {
    assert_escape_closes_logo_menu_before_settings_or_selection(&app_mod());
}

#[test]
fn stock_popup_menu_is_gone() {
    assert_no_stock_popup_menu(&sidebar(), &popover_menu());
}

#[test]
fn default_dark_and_light_row_hover_differs_from_fill() {
    use crate::appearance::{hsla_to_hex, stock_theme};
    use crate::settings::ThemePreset;

    for (dark, hover_hex) in [(true, "#262626"), (false, "#eaeaea")] {
        let theme = stock_theme(dark);
        let palette = super::sidebar::logo_menu_palette(&theme, ThemePreset::Default);
        let label = if dark { "Dark" } else { "Light" };
        assert_ne!(
            palette.hover, palette.fill,
            "Default {label} row hover must differ from popover fill"
        );
        assert_eq!(
            hsla_to_hex(palette.hover),
            hover_hex,
            "Default {label} row hover must be {hover_hex}"
        );
        let custom = super::sidebar::logo_menu_palette(&theme, ThemePreset::Custom);
        assert_ne!(
            custom.hover, custom.fill,
            "Customize {label} row hover must differ from popover fill"
        );
        assert_eq!(
            hsla_to_hex(custom.hover),
            hover_hex,
            "Customize {label} row hover must be {hover_hex}"
        );
    }
}

#[test]
fn logo_menu_pins_pass_on_crlf_sources() {
    let sidebar = production(&crlf(include_str!("sidebar.rs")));
    let helpers = production(&crlf(include_str!("popover_menu.rs")));
    let app_mod = production(&crlf(include_str!("mod.rs")));
    assert!(
        !sidebar.contains('\r') && !helpers.contains('\r') && !app_mod.contains('\r'),
        "production() must normalize CRLF sources to LF"
    );
    assert_popover_geometry(&sidebar, &helpers);
    assert_update_row_gated_and_opens_about(&sidebar);
    assert_settings_about_exit_actions(&sidebar, &helpers);
    assert_app_menu_tooltip_suppressed_when_open(&sidebar);
    assert_escape_closes_logo_menu_before_settings_or_selection(&app_mod);
    assert_no_stock_popup_menu(&sidebar, &helpers);
}

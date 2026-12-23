//! Source-level pins for connected-chrome queue and Settings layout.
//!
//! Windows CI checks sources out with CRLF, so every source is normalized to
//! LF once before any token or region lookup. Production code is cut at the
//! first `#[cfg(test)]` so these assertions never see test helpers.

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

fn title_bar() -> String {
    production(include_str!("title_bar.rs"))
}

fn status_bar() -> String {
    production(include_str!("status_bar.rs"))
}

fn queue_view() -> String {
    production(include_str!("queue_view.rs"))
}

fn app_mod() -> String {
    production(include_str!("mod.rs"))
}

fn settings_panel() -> String {
    production(include_str!("settings_panel/mod.rs"))
}

fn settings_widgets() -> String {
    production(include_str!("widgets/settings.rs"))
}

fn nav_widgets() -> String {
    production(include_str!("widgets/nav.rs"))
}

fn assert_sidebar_uses_connected_shell_without_outer_border(sidebar: &str) {
    let frame = between(sidebar, "fn sidebar_frame(", "fn render_sidebar_brand(");
    assert!(
        frame.contains("connected_chrome(cx).shell"),
        "sidebar_frame must paint the connected-chrome shell"
    );
    assert!(
        !frame.contains("border_l_1()"),
        "connected chrome must not keep the right-side vertical divider"
    );
    assert!(
        !frame.contains("border_r_1()"),
        "connected chrome must not keep the left-side vertical divider"
    );
    assert!(
        !frame.contains("theme.sidebar"),
        "sidebar_frame must not fall back to theme.sidebar"
    );
}

fn assert_settings_sidebar_keeps_internal_divider(sidebar: &str) {
    let settings = between(
        sidebar,
        "pub(crate) fn render_settings_sidebar(",
        "SettingsCategory::ALL",
    );
    assert!(
        settings.contains("self.sidebar_frame(window, cx)"),
        "settings sidebar must still go through sidebar_frame"
    );
    assert!(
        settings.contains("Divider::horizontal().my_2()"),
        "settings sidebar must keep the Back / SETTINGS horizontal divider"
    );
}

fn assert_title_bar_uses_connected_shell(title_bar: &str) {
    assert!(
        title_bar.contains("let show_queue_chrome = self.filter != FilterKind::Settings;"),
        "title bar must key queue chrome (search / add) off show_queue_chrome"
    );
    assert!(
        title_bar.contains("bar.border_b_0().bg(chrome.shell)"),
        "TitleBar::new must suppress gpui-component's bottom border"
    );
    assert!(
        !title_bar.contains("el.border_b_1().border_color(theme.title_bar_border)"),
        "title bar must not draw the 1px bottom border in Settings or queue"
    );
    assert!(
        title_bar.contains(".bg(chrome.search_fill)"),
        "queue search field must use the connected-chrome fill"
    );
    assert!(
        title_bar.contains(".border_color(chrome.search_border)"),
        "queue search field must use the connected-chrome border"
    );
    let hyprland = between(title_bar, "if on_hyprland {", ".into_any_element();");
    assert!(
        hyprland.contains(".border_b_0()"),
        "Hyprland title bar must drop the bottom border"
    );
    assert!(
        hyprland.contains(".bg(chrome.shell)"),
        "Hyprland title bar must paint the connected-chrome shell"
    );
    let left_controls = between(
        title_bar,
        "if chrome_on_left {",
        "linux_left_window_controls",
    );
    assert!(
        left_controls.contains(".border_b_0()"),
        "left-controls title bar must drop the bottom border"
    );
    assert!(
        left_controls.contains(".bg(chrome.shell)"),
        "left-controls title bar must paint the connected-chrome shell"
    );
}

fn assert_status_bar_connected_chrome(status_bar: &str) {
    assert!(
        status_bar.contains(".h(px(24.))"),
        "queue status bar height must be 24px"
    );
    assert!(
        !status_bar.contains(".border_t_1()"),
        "queue status bar must drop the top divider"
    );
    assert!(
        status_bar.contains(".bg(connected_chrome(cx).shell)"),
        "queue status bar must paint the connected-chrome shell"
    );
    assert!(
        status_bar.contains(".items_center()"),
        "status text must stay vertically centered in the 24px bar"
    );
}

fn assert_queue_card_inset(queue_view: &str) {
    let card = between(queue_view, ".id(\"queue-card\")", ".child(header)");
    assert!(
        card.contains(".mt(px(8.))"),
        "queue card top inset must be 8px"
    );
    assert!(
        card.contains(".mx(px(QUEUE_CARD_MARGIN_X))"),
        "queue card horizontal inset must use QUEUE_CARD_MARGIN_X"
    );
    assert!(
        card.contains(".mb(px(4.))"),
        "queue card bottom inset must be 4px"
    );
    assert!(
        card.contains(".rounded(px(10.))"),
        "queue card corner radius must be 10px"
    );
    assert!(
        card.contains(".border_1()"),
        "queue card must draw a 1px border"
    );
    assert!(
        card.contains(".overflow_hidden()"),
        "queue card must clip row hover to the rounded corners"
    );
    let header = between(
        queue_view,
        "let header = h_flex()",
        "let list = if show_true_empty",
    );
    assert!(
        header.contains(".h(px(32.))"),
        "column header height must be 32px"
    );
    assert!(
        !header.contains("list_head"),
        "column header must not paint list_head"
    );
    assert!(
        header.contains(".border_color(chrome.header_hairline)"),
        "column header must use the connected-chrome hairline"
    );
    assert!(
        queue_view.contains(
            ".when(!show_true_empty && multi_selected, |el| {\n                        el.child(self.render_batch_bar(cx))\n                    })"
        ),
        "true-empty queue must not mount the batch bar"
    );
    assert!(
        queue_view.contains(".when(!show_true_empty, |el| {\n                        el.when_some(detail, |el, job| {"),
        "true-empty queue must not mount the details panel"
    );
    assert!(
        queue_view.contains(
            "keep_more_open(\n            &mut self.detail_more_open,\n            detail\n                .as_ref()\n                .filter(|_| !show_true_empty)"
        ),
        "true-empty queue must pass None into keep_more_open"
    );
    assert_queue_card_width(queue_view);
}

fn assert_queue_card_width(queue_view: &str) {
    assert!(
        queue_view.contains(
            "pub(crate) const QUEUE_CARD_INSET_X: f32 = (QUEUE_CARD_MARGIN_X + QUEUE_CARD_BORDER_X) * 2.0;"
        ),
        "queue card inset must be (margin + border) * 2"
    );
    assert!(
        queue_view.contains("let card_w = (main_w - QUEUE_CARD_INSET_X).max(0.0);"),
        "card_w must subtract QUEUE_CARD_INSET_X from main_w"
    );
    assert!(
        queue_view.contains("QueueColumns::from_main_width(card_w)"),
        "column collapse must use card_w, not main_w"
    );
    assert!(
        !queue_view.contains("QueueColumns::from_main_width(main_w)"),
        "column collapse must not use un-inset main_w"
    );
    assert!(
        queue_view.contains("cols,\n                                            card_w,"),
        "render_job_row must receive card_w"
    );
    assert!(
        queue_view.contains("detail_max_h,\n                                card_w,"),
        "render_detail must receive card_w"
    );
}

fn assert_main_column_shell(app_mod: &str) {
    let main = between(
        app_mod,
        ".child(\n                        v_flex()\n                            .flex_1()\n                            .h_full()\n                            .min_w_0()",
        ".child(self.render_title_bar(window, cx))",
    );
    assert!(
        main.contains(".bg(connected_chrome(cx).shell)"),
        "main column must paint the connected-chrome shell in queue and Settings"
    );
}

fn assert_settings_floating_card(settings_panel: &str) {
    let view = between(
        settings_panel,
        ".id(\"settings-view\")",
        ".id(\"settings-footer\")",
    );
    assert!(
        view.contains(".bg(chrome.shell)"),
        "#settings-view must paint the connected-chrome shell"
    );
    assert!(
        view.contains(".pt(px(8.))"),
        "settings card inset top must be 8px"
    );
    assert!(
        view.contains(".px(px(QUEUE_CARD_MARGIN_X))"),
        "settings card horizontal inset must use QUEUE_CARD_MARGIN_X"
    );
    assert!(
        view.contains(".pb(px(4.))"),
        "settings card inset bottom must be 4px"
    );
    let card = between(
        settings_panel,
        ".id(\"settings-floating-card\")",
        "settings-content-scroll-",
    );
    assert!(
        card.contains(".flex_1()"),
        "#settings-floating-card must flex to fill the pane"
    );
    assert!(
        card.contains(".min_h_0()"),
        "#settings-floating-card must allow inner scroll"
    );
    assert!(
        card.contains(".min_w_0()"),
        "#settings-floating-card must shrink horizontally"
    );
    assert!(
        card.contains(".w_full()"),
        "#settings-floating-card must span the inset width"
    );
    assert!(
        card.contains(".rounded(px(10.))"),
        "#settings-floating-card corner radius must be 10px"
    );
    assert!(
        card.contains(".border_1()"),
        "#settings-floating-card must draw a 1px border"
    );
    assert!(
        card.contains(".border_color(chrome.card_border)"),
        "#settings-floating-card must use chrome.card_border"
    );
    assert!(
        card.contains(".bg(chrome.card_fill)"),
        "#settings-floating-card must use chrome.card_fill"
    );
    assert!(
        card.contains(".overflow_hidden()"),
        "#settings-floating-card must clip to the rounded corners"
    );
}

fn assert_settings_footer(settings_panel: &str) {
    let footer = between(
        settings_panel,
        ".id(\"settings-footer\")",
        "Button::new(\"reset-settings-defaults\")",
    );
    assert!(
        !footer.contains(".border_t_1()"),
        "#settings-footer must not draw a full-bleed top divider"
    );
    assert!(
        footer.contains(".bg(chrome.shell)"),
        "#settings-footer must paint the connected-chrome shell"
    );
    assert!(
        footer.contains(".justify_end()"),
        "#settings-footer must right-align Reset defaults and Save settings"
    );
    assert!(
        footer.contains(".gap_2()"),
        "#settings-footer buttons must use gap_2"
    );
    assert!(
        footer.contains(".h(px(40.))"),
        "#settings-footer strip height must be 40px"
    );
    assert!(
        footer.contains(".px(px(QUEUE_CARD_MARGIN_X))"),
        "#settings-footer padding must align with the floating card edge"
    );
    assert!(
        settings_panel.contains("Button::new(\"reset-settings-defaults\")"),
        "Reset defaults id must stay reset-settings-defaults"
    );
    assert!(
        settings_panel.contains(".label(\"Reset defaults\")"),
        "Reset defaults label must stay unchanged"
    );
    assert!(
        settings_panel.contains("Button::new(\"save-settings\")"),
        "Save settings id must stay save-settings"
    );
    assert!(
        settings_panel.contains(".label(\"Save settings\")"),
        "Save settings label must stay unchanged"
    );
    assert!(
        settings_panel.contains(".icon(IconName::Check)"),
        "Save settings must keep the check icon"
    );
}

fn assert_settings_nav_uses_connected_pills(nav: &str) {
    let item = between(nav, "pub(crate) fn settings_nav_item(", ".child(label)");
    assert!(
        item.contains("NavFill::queue(active, cx)"),
        "settings nav items must use connected-chrome active/hover pills"
    );
}

fn assert_settings_bay_contrasts_card(settings_widgets: &str) {
    let bay = between(
        settings_widgets,
        "impl RenderOnce for SettingsBay {",
        ".children(self.children)",
    );
    assert!(
        bay.contains("let chrome = connected_chrome(cx);"),
        "SettingsBay must read connected-chrome tokens"
    );
    assert!(
        bay.contains(".border_1()"),
        "inner section cards must draw a 1px border"
    );
    assert!(
        bay.contains(".border_color(chrome.section_border)"),
        "inner section cards must use chrome.section_border"
    );
    assert!(
        bay.contains(".bg(chrome.section_fill)"),
        "inner section cards must use chrome.section_fill"
    );
}

fn run_all(
    sidebar: &str,
    title_bar: &str,
    status_bar: &str,
    queue_view: &str,
    app_mod: &str,
    settings_panel: &str,
    settings_widgets: &str,
    nav: &str,
) {
    assert_sidebar_uses_connected_shell_without_outer_border(sidebar);
    assert_settings_sidebar_keeps_internal_divider(sidebar);
    assert_title_bar_uses_connected_shell(title_bar);
    assert_status_bar_connected_chrome(status_bar);
    assert_queue_card_inset(queue_view);
    assert_main_column_shell(app_mod);
    assert_settings_floating_card(settings_panel);
    assert_settings_footer(settings_panel);
    assert_settings_nav_uses_connected_pills(nav);
    assert_settings_bay_contrasts_card(settings_widgets);
}

#[test]
fn queue_card_inset_x_is_22px() {
    assert_eq!(super::queue_view::QUEUE_CARD_MARGIN_X, 10.0);
    assert_eq!(super::queue_view::QUEUE_CARD_BORDER_X, 1.0);
    assert_eq!(super::queue_view::QUEUE_CARD_INSET_X, 22.0);
}

#[test]
fn connected_chrome_layout_pins() {
    run_all(
        &sidebar(),
        &title_bar(),
        &status_bar(),
        &queue_view(),
        &app_mod(),
        &settings_panel(),
        &settings_widgets(),
        &nav_widgets(),
    );
}

#[test]
fn connected_chrome_layout_pins_pass_on_crlf_sources() {
    let crlf = |src: &str| lf(src).replace('\n', "\r\n");
    run_all(
        &production(&crlf(include_str!("sidebar.rs"))),
        &production(&crlf(include_str!("title_bar.rs"))),
        &production(&crlf(include_str!("status_bar.rs"))),
        &production(&crlf(include_str!("queue_view.rs"))),
        &production(&crlf(include_str!("mod.rs"))),
        &production(&crlf(include_str!("settings_panel/mod.rs"))),
        &production(&crlf(include_str!("widgets/settings.rs"))),
        &production(&crlf(include_str!("widgets/nav.rs"))),
    );
}

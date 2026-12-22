//! Source-level pins for connected-chrome queue layout.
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

fn assert_queue_sidebar_drops_divider(sidebar: &str) {
    let frame = between(sidebar, "fn sidebar_frame(", "fn render_sidebar_brand(");
    assert!(
        frame.contains("let connected = self.filter != FilterKind::Settings;"),
        "sidebar_frame must gate connected chrome on queue view"
    );
    assert!(
        frame.contains(".when(!connected && on_right, |el| el.border_l_1())"),
        "queue sidebar must not keep the right-side vertical divider"
    );
    assert!(
        frame.contains(".when(!connected && !on_right, |el| el.border_r_1())"),
        "queue sidebar must not keep the left-side vertical divider"
    );
    assert!(
        frame.contains("connected_chrome(cx).shell"),
        "queue sidebar must paint the connected-chrome shell"
    );
}

fn assert_settings_sidebar_keeps_divider(sidebar: &str) {
    let settings = between(
        sidebar,
        "pub(crate) fn render_settings_sidebar(",
        "SettingsCategory::ALL",
    );
    assert!(
        settings.contains("self.sidebar_frame(window, cx)"),
        "settings sidebar must still go through sidebar_frame"
    );
    let frame = between(sidebar, "fn sidebar_frame(", "fn render_sidebar_brand(");
    assert!(
        frame.contains(".when(!connected, |el| el.border_color(theme.sidebar_border))"),
        "settings chrome must keep the sidebar border color"
    );
}

fn assert_title_bar_drops_bottom_border_in_queue(title_bar: &str) {
    assert!(
        title_bar.contains("let show_queue_chrome = self.filter != FilterKind::Settings;"),
        "title bar must key connected chrome off show_queue_chrome"
    );
    assert!(
        title_bar.contains(".when(!show_queue_chrome, |el| {"),
        "Hyprland / left-controls title bar must gate border_b_1 on settings chrome"
    );
    assert!(
        title_bar.contains("bar.border_b_0().bg(chrome.shell)"),
        "TitleBar::new must suppress gpui-component's bottom border in queue view"
    );
    assert!(
        title_bar.contains(".bg(chrome.search_fill)"),
        "queue search field must use the connected-chrome fill"
    );
    assert!(
        title_bar.contains(".border_color(chrome.search_border)"),
        "queue search field must use the connected-chrome border"
    );
}

fn assert_settings_title_bar_keeps_bottom_border(title_bar: &str) {
    assert!(
        title_bar.contains("el.border_b_1().border_color(theme.title_bar_border)"),
        "settings title bar must still draw the 1px bottom border"
    );
    let title_bar_new = between(title_bar, "let bar = TitleBar::new()", "bar.child(content)");
    assert!(
        title_bar_new.contains("if show_queue_chrome"),
        "TitleBar::new border override must be queue-only"
    );
    assert!(
        title_bar_new.contains("} else {\n            bar\n        }"),
        "settings TitleBar::new must keep the library bottom border"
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
        card.contains(".mx(px(10.))"),
        "queue card horizontal inset must be 10px"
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
}

fn assert_main_column_shell_is_queue_only(app_mod: &str) {
    assert!(
        app_mod.contains(".when(self.filter != FilterKind::Settings, |el| {\n                                el.bg(connected_chrome(cx).shell)\n                            })"),
        "main column shell fill must apply only in queue view"
    );
}

fn run_all(sidebar: &str, title_bar: &str, status_bar: &str, queue_view: &str, app_mod: &str) {
    assert_queue_sidebar_drops_divider(sidebar);
    assert_settings_sidebar_keeps_divider(sidebar);
    assert_title_bar_drops_bottom_border_in_queue(title_bar);
    assert_settings_title_bar_keeps_bottom_border(title_bar);
    assert_status_bar_connected_chrome(status_bar);
    assert_queue_card_inset(queue_view);
    assert_main_column_shell_is_queue_only(app_mod);
}

#[test]
fn connected_chrome_layout_pins() {
    run_all(
        &sidebar(),
        &title_bar(),
        &status_bar(),
        &queue_view(),
        &app_mod(),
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
    );
}

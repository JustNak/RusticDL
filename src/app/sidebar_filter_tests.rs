//! Wiring pins for hiding empty Active / Failed sidebar rows and falling
//! back to All downloads. Windows CI checks sources out with CRLF, so every
//! source is normalized to LF once before any token or region lookup.
//! Production code is cut at the first `#[cfg(test)]` so these assertions
//! never see test helpers.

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

fn jobs_ui() -> String {
    production(include_str!("jobs_ui.rs"))
}

fn app_mod() -> String {
    production(include_str!("mod.rs"))
}

fn assert_render_sidebar_uses_show_helpers(sidebar: &str) {
    let body = between(
        sidebar,
        "pub(crate) fn render_sidebar(",
        "pub(crate) fn render_settings_sidebar(",
    );
    assert!(
        body.contains("show_sidebar_filter(FilterKind::Active, active as usize, failed as usize)"),
        "render_sidebar must gate Active with show_sidebar_filter"
    );
    assert!(
        body.contains("show_sidebar_filter(FilterKind::Failed, active as usize, failed as usize)"),
        "render_sidebar must gate Failed with show_sidebar_filter"
    );
    assert!(
        body.contains(
            "el.child(nav_item(\n                            \"Active\",\n                            FilterKind::Active,\n                            active,\n                            filter == FilterKind::Active,\n                            cx,\n                        ))"
        ),
        "Active nav_item call must stay at its original position and arguments"
    );
    assert!(
        body.contains(
            ".child(nav_item(\n                    \"Completed\",\n                    FilterKind::Completed,\n                    completed,\n                    filter == FilterKind::Completed,\n                    cx,\n                ))"
        ),
        "Completed nav_item must stay unconditional and unchanged"
    );
    assert!(
        body.contains(
            "el.child(nav_item(\n                            \"Failed\",\n                            FilterKind::Failed,\n                            failed,\n                            filter == FilterKind::Failed,\n                            cx,\n                        ))"
        ),
        "Failed nav_item call must stay at its original position and arguments"
    );
    let completed_at = body
        .find("\"Completed\"")
        .expect("render_sidebar lost Completed");
    let completed_region = &body[completed_at.saturating_sub(80)..completed_at];
    assert!(
        !completed_region.contains("show_sidebar_filter"),
        "Completed must not be wrapped in show_sidebar_filter"
    );
    assert!(
        body.contains("library_parent_nav(all, all_active, library_expanded, cx)"),
        "All downloads parent nav must stay unchanged"
    );
    assert!(
        body.contains("FileTypeKind::ALL.into_iter().map(|kind| {"),
        "FileTypeKind::ALL category rows must stay unchanged"
    );
}

fn assert_apply_jobs_reconciles_hidden_filters(jobs_ui: &str) {
    let apply = between(
        jobs_ui,
        "pub(crate) fn apply_jobs(",
        "pub(crate) fn should_skip_hidden_idle_tick(",
    );
    let assign = apply
        .find("self.jobs = jobs;")
        .expect("apply_jobs must assign self.jobs = jobs;");
    let counts = apply
        .find("let (_, active, _, failed) = count_jobs(&self.jobs);")
        .expect("apply_jobs must count jobs after assigning self.jobs");
    let filter = apply
        .find(
            "self.filter = resolve_visible_filter(self.filter, active as usize, failed as usize);",
        )
        .expect("apply_jobs must resolve self.filter after counting");
    let ret = apply
        .find("self.settings_return_filter = resolve_visible_filter(")
        .expect("apply_jobs must resolve self.settings_return_filter after counting");
    assert!(
        apply.contains(
            "resolve_visible_filter(\n            self.settings_return_filter,\n            active as usize,\n            failed as usize,"
        ),
        "apply_jobs must pass settings_return_filter and counts into resolve_visible_filter"
    );
    assert!(
        assign < counts && counts < filter && counts < ret,
        "apply_jobs must reconcile filters immediately after self.jobs = jobs;"
    );
}

fn assert_select_filter_resolves_hidden_filters(app_mod: &str) {
    let select = between(
        app_mod,
        "pub(crate) fn select_filter(",
        "pub(crate) fn leave_settings(",
    );
    assert!(
        select.contains("let (_, active, _, failed) = count_jobs(&self.jobs);"),
        "select_filter must count jobs before assigning the filter"
    );
    let resolve = select
        .find("let filter = resolve_visible_filter(filter, active as usize, failed as usize);")
        .expect("select_filter must resolve Active/Failed with a zero count to All");
    let assign = select
        .find("self.filter = filter;")
        .expect("select_filter must assign self.filter");
    assert!(
        resolve < assign,
        "select_filter must resolve before writing self.filter"
    );
}

fn assert_leave_settings_resolves_hidden_filters(app_mod: &str) {
    let leave = between(
        app_mod,
        "pub(crate) fn leave_settings(",
        "pub(crate) fn open_settings(",
    );
    assert!(
        leave.contains("let (_, active, _, failed) = count_jobs(&self.jobs);"),
        "leave_settings must count jobs before returning to the queue"
    );
    assert!(
        leave.contains("resolve_visible_filter(dest, active as usize, failed as usize)"),
        "leave_settings must resolve Active/Failed with a zero count to All"
    );
}

#[test]
fn render_sidebar_uses_show_sidebar_filter_helpers() {
    assert_render_sidebar_uses_show_helpers(&sidebar());
}

#[test]
fn apply_jobs_reconciles_hidden_filters() {
    assert_apply_jobs_reconciles_hidden_filters(&jobs_ui());
}

#[test]
fn select_filter_resolves_hidden_filters() {
    assert_select_filter_resolves_hidden_filters(&app_mod());
}

#[test]
fn leave_settings_resolves_hidden_filters() {
    assert_leave_settings_resolves_hidden_filters(&app_mod());
}

/// CRLF copies of the same sources (what a Windows checkout feeds
/// `include_str!`) must pass every assertion above.
#[test]
fn sidebar_filter_pins_pass_on_crlf_sources() {
    let crlf = |src: &str| lf(src).replace('\n', "\r\n");
    let sidebar = production(&crlf(include_str!("sidebar.rs")));
    let jobs_ui = production(&crlf(include_str!("jobs_ui.rs")));
    let app_mod = production(&crlf(include_str!("mod.rs")));
    assert!(
        !sidebar.contains('\r') && !jobs_ui.contains('\r') && !app_mod.contains('\r'),
        "production() must normalize CRLF sources to LF"
    );
    assert_render_sidebar_uses_show_helpers(&sidebar);
    assert_apply_jobs_reconciles_hidden_filters(&jobs_ui);
    assert_select_filter_resolves_hidden_filters(&app_mod);
    assert_leave_settings_resolves_hidden_filters(&app_mod);
}

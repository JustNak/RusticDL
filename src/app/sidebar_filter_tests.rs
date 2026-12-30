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

/// Collapse whitespace so Windows/indent differences cannot hide a missing
/// `.when(show_sidebar_filter(...), |el| el.child(nav_item(...)))` binding.
fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn matching_paren_end(src: &str, open_idx: usize) -> usize {
    let bytes = src.as_bytes();
    assert_eq!(
        bytes.get(open_idx).copied(),
        Some(b'('),
        "matching_paren_end must start on '('"
    );
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i = i.saturating_add(2);
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unclosed '(' at {open_idx}");
}

fn when_block_containing<'a>(src: &'a str, token: &str) -> (usize, usize, &'a str) {
    let mut search_from = 0usize;
    while let Some(rel) = src[search_from..].find(".when(") {
        let start = search_from + rel;
        let open = start + ".when".len();
        let end = matching_paren_end(src, open);
        let block = &src[start..end];
        if block.contains(token) {
            return (start, end, block);
        }
        search_from = end;
    }
    panic!("no .when(...) block contains {token}");
}

fn nav_item_span(src: &str, label: &str) -> (usize, usize) {
    let needle = format!("\"{label}\"");
    let mut search_from = 0usize;
    while let Some(rel) = src[search_from..].find("nav_item(") {
        let start = search_from + rel;
        let open = start + "nav_item".len();
        let end = matching_paren_end(src, open);
        if src[start..end].contains(&needle) {
            return (start, end);
        }
        search_from = end;
    }
    panic!("missing nav_item(\"{label}\")");
}

/// Production `.when(show_sidebar_filter(...), |el| el.child(nav_item(...)))`
/// for Active, after whitespace normalization (trailing rustfmt commas kept).
const ACTIVE_WHEN_NORM: &str = ".when( show_sidebar_filter(FilterKind::Active, active as usize, failed as usize), |el| { el.child(nav_item( \"Active\", FilterKind::Active, active, filter == FilterKind::Active, cx, )) }, )";

/// Same bound `.when(...)` for Failed.
const FAILED_WHEN_NORM: &str = ".when( show_sidebar_filter(FilterKind::Failed, active as usize, failed as usize), |el| { el.child(nav_item( \"Failed\", FilterKind::Failed, failed, filter == FilterKind::Failed, cx, )) }, )";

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
        body.contains("library_parent_nav(all, all_active, library_expanded, cx)"),
        "All downloads parent nav must stay unchanged"
    );
    assert!(
        body.contains("FileTypeKind::ALL.into_iter().map(|kind| {"),
        "FileTypeKind::ALL category rows must stay unchanged"
    );

    let library_pos = body
        .find("library_parent_nav(")
        .expect("render_sidebar lost library_parent_nav");
    let (active_pos, active_end, active_block) =
        when_block_containing(&body, "show_sidebar_filter(FilterKind::Active");
    let (failed_pos, _failed_end, failed_block) =
        when_block_containing(&body, "show_sidebar_filter(FilterKind::Failed");
    let (completed_pos, completed_end) = nav_item_span(&body, "Completed");

    assert_eq!(
        norm(active_block),
        ACTIVE_WHEN_NORM,
        "Active must be the contiguous .when(show_sidebar_filter(...), |el| el.child(nav_item(\"Active\", ...))) block"
    );
    assert_eq!(
        norm(failed_block),
        FAILED_WHEN_NORM,
        "Failed must be the contiguous .when(show_sidebar_filter(...), |el| el.child(nav_item(\"Failed\", ...))) block"
    );

    assert!(
        library_pos < active_pos,
        "Active/Failed/Completed rows must come after library_parent_nav"
    );
    assert!(
        active_pos < completed_pos && completed_pos < failed_pos,
        "sidebar sibling order must be Active, then Completed, then Failed (got active={active_pos} completed={completed_pos} failed={failed_pos})"
    );

    let completed_slice = &body[active_end..completed_end];
    assert!(
        norm(completed_slice).contains(".child(nav_item( \"Completed\""),
        "Completed must be a direct .child(nav_item(\"Completed\", ...)) after the Active .when(...) block"
    );
    assert!(
        !completed_slice.contains(".when(") && !completed_slice.contains("show_sidebar_filter"),
        "Completed must stay unconditional: the slice after Active .when(...) must not contain .when( or show_sidebar_filter"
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

const ACTIVE_WHEN: &str = r#".when(
                    show_sidebar_filter(FilterKind::Active, active as usize, failed as usize),
                    |el| {
                        el.child(nav_item(
                            "Active",
                            FilterKind::Active,
                            active,
                            filter == FilterKind::Active,
                            cx,
                        ))
                    },
                )"#;

const COMPLETED_CHILD: &str = r#".child(nav_item(
                    "Completed",
                    FilterKind::Completed,
                    completed,
                    filter == FilterKind::Completed,
                    cx,
                ))"#;

const FAILED_WHEN: &str = r#".when(
                    show_sidebar_filter(FilterKind::Failed, active as usize, failed as usize),
                    |el| {
                        el.child(nav_item(
                            "Failed",
                            FilterKind::Failed,
                            failed,
                            filter == FilterKind::Failed,
                            cx,
                        ))
                    },
                )"#;

fn sidebar_with_rows(active: &str, completed: &str, failed: &str) -> String {
    format!(
        r#"
pub(crate) fn render_sidebar(
        self.sidebar_frame(window, cx).child(
            v_flex()
                .child(library_parent_nav(all, all_active, library_expanded, cx))
                .when(library_expanded, |el| {{
                    el.children(FileTypeKind::ALL.into_iter().map(|kind| {{
                        type_nav_item(
                            kind,
                            type_counts[kind.index()],
                            filter == FilterKind::FileType(kind),
                            cx,
                        )
                    }}))
                }})
                {active}
                {completed}
                {failed},
        )
    }}

pub(crate) fn render_settings_sidebar(
"#
    )
}

fn helper_must_reject(mutant: &str, why: &str) {
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_render_sidebar_uses_show_helpers(mutant);
    }));
    assert!(
        panicked.is_err(),
        "assert_render_sidebar_uses_show_helpers must reject mutant: {why}"
    );
}

#[test]
fn render_sidebar_helper_rejects_order_wrap_and_unbound_when_mutants() {
    let good = sidebar_with_rows(ACTIVE_WHEN, COMPLETED_CHILD, FAILED_WHEN);
    assert_render_sidebar_uses_show_helpers(&good);

    helper_must_reject(
        &sidebar_with_rows(FAILED_WHEN, COMPLETED_CHILD, ACTIVE_WHEN),
        "swapped Active/Failed sibling order",
    );

    let wrapped_completed = r#".when(true, |el| {
                    el.child(nav_item(
                    "Completed",
                    FilterKind::Completed,
                    completed,
                    filter == FilterKind::Completed,
                    cx,
                ))
                })"#;
    helper_must_reject(
        &sidebar_with_rows(ACTIVE_WHEN, wrapped_completed, FAILED_WHEN),
        "Completed wrapped in .when(",
    );

    let unbound_active = r#".when(true, |el| {
                    let _ = show_sidebar_filter(FilterKind::Active, active as usize, failed as usize);
                    el.child(nav_item(
                            "Active",
                            FilterKind::Active,
                            active,
                            filter == FilterKind::Active,
                            cx,
                        ))
                    },
                )"#;
    helper_must_reject(
        &sidebar_with_rows(unbound_active, COMPLETED_CHILD, FAILED_WHEN),
        "show_sidebar_filter(Active) called inside .when but not bound as the predicate",
    );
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

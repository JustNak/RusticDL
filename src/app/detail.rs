use std::time::Duration;

use gpui::{
    div, prelude::FluentBuilder, px, relative, rgb, AnyElement, App, ClickEvent, ClipboardItem,
    Context, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement, Styled, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt, Theme,
};

use super::job_row::{can_open_file, progress_popup_icon, restart_icon};
use super::widgets::{detail_name_char_budget, ellipsize_name, soft_tooltip, FileTypeKind};
use super::DownloadApp;
use crate::appearance::{mix_hex, named_accent_color};
use crate::download::{fallback_reason_label, EngineCommand, Job, JobState};
use crate::format::{format_bytes, format_date, format_eta, format_speed};
use crate::settings::{AccentPreset, ThemePreset};
use crate::theme_presets::preset_tokens;

/// Below this main-area width the panel stacks its rows (narrow layout).
const NARROW_MAIN_W: f32 = 600.0;
/// An unparsable or host-less URL is shown raw, clamped to this many chars.
const DOMAIN_FALLBACK_CHARS: usize = 80;
const PATH_ELLIPSIS: &str = "...";

pub(crate) fn detail_is_narrow(main_w: f32) -> bool {
    main_w < NARROW_MAIN_W
}

/// Host of `url` for the subtitle. Anything without a host is shown as typed.
pub(crate) fn url_domain(url: &str) -> String {
    let raw = url.trim();
    match url::Url::parse(raw) {
        Ok(parsed) => match parsed.host_str() {
            Some(host) if !host.is_empty() => host.to_string(),
            _ => ellipsize_name(raw, DOMAIN_FALLBACK_CHARS).to_string(),
        },
        Err(_) => ellipsize_name(raw, DOMAIN_FALLBACK_CHARS).to_string(),
    }
}

fn is_path_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

/// Keeps the root plus the first folder and the last two segments, eliding the
/// middle: `C:\Users\...\Programs\setup.exe`. Paths with nothing worth eliding
/// come back unchanged.
pub(crate) fn shorten_path_middle(path: &str) -> String {
    let seps: Vec<(usize, char)> = path
        .char_indices()
        .filter(|(_, c)| is_path_sep(*c))
        .collect();
    if seps.len() < 2 {
        return path.to_string();
    }
    // A leading separator is the root segment; doubled separators (UNC) are not.
    let mut head_end = None;
    let mut segments = 0;
    let mut seg_start = 0;
    for &(i, _) in &seps {
        if i > seg_start || i == 0 {
            segments += 1;
            if segments == 2 {
                head_end = Some(i + 1);
                break;
            }
        }
        seg_start = i + 1;
    }
    let Some(head_end) = head_end else {
        return path.to_string();
    };
    let (tail_sep_at, tail_sep) = seps[seps.len() - 2];
    if tail_sep_at < head_end {
        return path.to_string();
    }
    let middle = &path[head_end..tail_sep_at];
    if middle.chars().count() <= PATH_ELLIPSIS.len() {
        return path.to_string();
    }
    format!(
        "{}{PATH_ELLIPSIS}{tail_sep}{}",
        &path[..head_end],
        &path[tail_sep_at + 1..]
    )
}

/// 12px path text. A little wide so a fitted path still clears its slot.
const PATH_CHAR_PX: f32 = 7.0;
/// Panel `px_5` on both sides.
const PANEL_PAD_X: f32 = 40.0;
const LOC_GAP: f32 = 12.0;

fn path_chars_for_width(px_w: f32) -> usize {
    ((px_w / PATH_CHAR_PX).floor() as usize)
        .saturating_sub(1)
        .max(8)
}

fn action_button_width(action: DetailAction) -> f32 {
    // Small button: 12px pad each side, 14px icon, 4px gap, label.
    24.0 + 14.0 + 4.0 + action.label().chars().count() as f32 * 7.2
}

fn actions_row_width(actions: &[DetailAction]) -> f32 {
    if actions.is_empty() {
        return 0.0;
    }
    let buttons: f32 = actions.iter().copied().map(action_button_width).sum();
    buttons + 8.0 * (actions.len() - 1) as f32
}

fn location_chrome(show_more: bool) -> f32 {
    // Folder, gaps, copy button. More is the chevron, label, and padding.
    let mut width = 14.0 + 6.0 + 20.0 + 6.0;
    if show_more {
        width += 4.0 + 58.0;
    }
    width
}

/// Wide layout puts the actions on the next row when the path and the buttons
/// cannot share one row. The narrow layout already stacks them.
pub(crate) fn detail_foot_wraps(
    main_w: f32,
    path: &str,
    show_more: bool,
    actions: &[DetailAction],
) -> bool {
    if detail_is_narrow(main_w) || actions.is_empty() {
        return false;
    }
    let content = (main_w - PANEL_PAD_X).max(0.0);
    let path_px = path.chars().count() as f32 * PATH_CHAR_PX;
    let needed = location_chrome(show_more) + path_px + LOC_GAP + actions_row_width(actions);
    needed > content
}

/// Characters the path may occupy. A wrapped or narrow foot gives the path the
/// full content width; otherwise the actions keep their place on the right.
pub(crate) fn detail_path_char_budget(
    main_w: f32,
    narrow: bool,
    show_more: bool,
    actions: &[DetailAction],
    path: &str,
) -> usize {
    let content = (main_w - PANEL_PAD_X).max(0.0);
    let mut slot = content - location_chrome(show_more);
    if !narrow && !detail_foot_wraps(main_w, path, show_more, actions) {
        slot -= LOC_GAP + actions_row_width(actions);
    }
    path_chars_for_width(slot.max(0.0))
}

/// Path text for the panel. A path that fits is unchanged. A longer path uses
/// the mockup middle form when that fits, otherwise a visible `...` with the
/// end of the file name kept. Never drops characters without the ellipsis.
pub(crate) fn fit_path(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    let n = chars.len();
    if n <= max_chars {
        return path.to_string();
    }
    let mockup = shorten_path_middle(path);
    if mockup != path && mockup.chars().count() <= max_chars {
        return mockup;
    }

    let ell = PATH_ELLIPSIS.chars().count();
    let filename: Vec<char> = chars
        .iter()
        .copied()
        .rev()
        .take_while(|c| !is_path_sep(*c))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let file_len = filename.len();

    if max_chars <= ell || file_len + ell >= max_chars {
        let tail_len = max_chars.saturating_sub(ell).max(1).min(file_len.max(1));
        let tail: String = filename
            .iter()
            .skip(file_len.saturating_sub(tail_len))
            .collect();
        return format!("{PATH_ELLIPSIS}{tail}");
    }

    let keep = max_chars - ell;
    let tail_len = file_len.max(keep / 2).min(keep.saturating_sub(1));
    let head_len = keep - tail_len;
    let head: String = chars.iter().take(head_len).collect();
    let tail: String = chars.iter().skip(n - tail_len).collect();
    format!("{head}{PATH_ELLIPSIS}{tail}")
}

/// One unlabeled fact in the subtitle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fact {
    /// `done` (the downloaded amount, painted blue) and/or the total size.
    Size {
        done: Option<String>,
        total: Option<String>,
    },
    Date(u64),
    Text(String),
}

impl Fact {
    #[cfg(test)]
    fn text(&self) -> String {
        match self {
            Fact::Size {
                done: Some(d),
                total: Some(t),
            } => format!("{d} / {t}"),
            Fact::Size {
                done: Some(d),
                total: None,
            } => d.clone(),
            Fact::Size {
                done: None,
                total: Some(t),
            } => t.clone(),
            Fact::Size {
                done: None,
                total: None,
            } => String::new(),
            Fact::Date(ts) => format_date(*ts),
            Fact::Text(s) => s.clone(),
        }
    }
}

fn size_fact(job: &Job) -> Option<Fact> {
    let completed = job.state == JobState::Completed;
    let done = (job.downloaded_bytes > 0 && !completed).then(|| format_bytes(job.downloaded_bytes));
    let total = if job.total_bytes > 0 {
        Some(format_bytes(job.total_bytes))
    } else if completed && job.downloaded_bytes > 0 {
        Some(format_bytes(job.downloaded_bytes))
    } else {
        None
    };
    (done.is_some() || total.is_some()).then_some(Fact::Size { done, total })
}

fn retries_label(n: u32) -> String {
    if n == 1 {
        "1 retry".into()
    } else {
        format!("{n} retries")
    }
}

/// Facts after the domain. Values the old panel showed as a placeholder
/// (unknown size, no speed yet) are left out instead.
pub(crate) fn detail_facts(job: &Job) -> Vec<Fact> {
    let mut facts: Vec<Fact> = size_fact(job).into_iter().collect();
    match job.state {
        JobState::Completed | JobState::Failed | JobState::Canceled => {
            facts.push(Fact::Date(job.display_date()));
            facts.push(Fact::Text(
                FileTypeKind::from_filename(&job.filename).label().into(),
            ));
            if job.state != JobState::Completed {
                facts.push(Fact::Text(retries_label(job.retry_attempts)));
            }
        }
        JobState::Queued | JobState::Starting | JobState::Downloading | JobState::Paused => {
            if matches!(job.state, JobState::Starting | JobState::Downloading) && job.speed > 0 {
                facts.push(Fact::Text(format_speed(job.speed)));
            }
            if job.state == JobState::Downloading && job.eta_secs > 0 {
                facts.push(Fact::Text(format!("{} left", format_eta(job.eta_secs))));
            }
            if job.retry_attempts > 0 {
                facts.push(Fact::Text(retries_label(job.retry_attempts)));
            }
        }
    }
    facts
}

/// The transfer fields behind "More" exist only while a download is live.
pub(crate) fn shows_more(state: JobState) -> bool {
    !state.is_terminal()
}

pub(crate) fn more_fields(job: &Job) -> Vec<(&'static str, String)> {
    let resume = if job.resume_supported {
        "Supported"
    } else {
        "Unavailable"
    };
    let mut fields = vec![("Resume", resume.to_string())];
    if let Some(mode) = job.transfer_mode {
        fields.push(("Mode", mode.label().to_string()));
    }
    fields.push(("Connections", job.active_connections.to_string()));
    fields.push(("Reconnects", job.reconnect_count.to_string()));
    if let Some(reason) = &job.fallback_reason {
        fields.push(("Fallback", fallback_reason_label(reason).to_string()));
    }
    fields
}

/// Drop the "More" expansion unless the panel still shows that same job.
pub(crate) fn keep_more_open(open: &mut Option<String>, shown: Option<&str>) {
    if open.as_deref() != shown {
        *open = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetailAction {
    ShowProgress,
    Pause,
    Resume,
    Restart,
    Retry,
    Cancel,
    Folder,
    Open,
}

impl DetailAction {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ShowProgress => "Show progress",
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::Restart => "Restart",
            Self::Retry => "Retry",
            Self::Cancel => "Cancel",
            Self::Folder => "Folder",
            Self::Open => "Open",
        }
    }

    fn element_id(self) -> &'static str {
        match self {
            Self::ShowProgress => "detail-show-progress",
            Self::Pause => "detail-pause",
            Self::Resume => "detail-resume",
            Self::Restart => "detail-restart",
            Self::Retry => "detail-retry",
            Self::Cancel => "detail-cancel",
            Self::Folder => "detail-folder",
            Self::Open => "detail-open",
        }
    }

    pub(crate) fn is_primary(self) -> bool {
        matches!(self, Self::Open | Self::Retry)
    }

    fn icon(self) -> Icon {
        match self {
            Self::ShowProgress => progress_popup_icon(),
            Self::Pause => Icon::new(IconName::Minus),
            Self::Resume => Icon::new(IconName::Redo2),
            Self::Restart => restart_icon(),
            Self::Retry => Icon::new(IconName::Redo),
            Self::Cancel => Icon::new(IconName::Close),
            Self::Folder => Icon::new(IconName::FolderOpen),
            Self::Open => Icon::new(IconName::ExternalLink),
        }
    }
}

/// Buttons for `job` in wide order. Completed gets the row menu's
/// "Show in folder" and, under the same rule as its "Open file", Open.
pub(crate) fn detail_actions(job: &Job) -> Vec<DetailAction> {
    use DetailAction::*;
    match job.state {
        JobState::Completed => {
            let mut actions = vec![Folder];
            if can_open_file(job) {
                actions.push(Open);
            }
            actions
        }
        JobState::Failed | JobState::Canceled => vec![Restart, Retry],
        JobState::Starting | JobState::Downloading => vec![ShowProgress, Pause, Cancel],
        JobState::Queued => vec![Pause, Cancel],
        JobState::Paused => vec![Resume],
    }
}

/// The narrow layout leads with the primary action.
pub(crate) fn narrow_action_order(mut actions: Vec<DetailAction>) -> Vec<DetailAction> {
    actions.sort_by_key(|a| !a.is_primary());
    actions
}

/// Panel text colors (`0xRRGGBB`) from the preset's tokens. Default and
/// Customize keep the stock theme, whose `muted_foreground` is under 4.5:1
/// here, so they read the Default preset tokens instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DetailInk {
    pub secondary: u32,
    pub fact: u32,
    pub ok: u32,
    pub warn: u32,
    pub err: u32,
}

pub(crate) fn detail_ink(preset: ThemePreset, is_dark: bool) -> DetailInk {
    let preset = match preset {
        ThemePreset::Custom => ThemePreset::Default,
        other => other,
    };
    let t = preset_tokens(preset, is_dark).expect("every preset but Customize has tokens");
    DetailInk {
        secondary: t.muted,
        fact: mix_hex(t.muted, t.text, 0.6),
        ok: t.ok,
        warn: t.warn,
        err: t.err,
    }
}

/// The Customize "Blue" swatch for the mode, whatever accent is chosen.
pub(crate) fn download_blue(is_dark: bool) -> Hsla {
    named_accent_color(AccentPreset::Blue, is_dark).expect("Blue is a named swatch")
}

/// Downloaded-amount text. Indigo light uses the next darker Blue step so the
/// amount clears 4.5:1 on that panel. Every other case keeps the swatch.
pub(crate) fn downloaded_amount_blue(preset: ThemePreset, is_dark: bool) -> Hsla {
    if preset == ThemePreset::Indigo && !is_dark {
        rgb(0x1d4ed8).into()
    } else {
        download_blue(is_dark)
    }
}

fn ink(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub(crate) fn detail_pair(
    label: &'static str,
    value: impl Into<SharedString>,
    label_color: Hsla,
    value_color: Hsla,
) -> impl IntoElement {
    h_flex()
        .gap_2()
        .items_baseline()
        .flex_shrink_0()
        .child(div().text_xs().text_color(label_color).child(label))
        .child(
            div()
                .text_xs()
                .font_medium()
                .text_color(value_color)
                .whitespace_nowrap()
                .child(value.into()),
        )
}

pub(crate) fn detail_meta_sep(theme: &Theme) -> impl IntoElement {
    div()
        .w(px(1.))
        .h(px(14.))
        .flex_shrink_0()
        .mx_0p5()
        .bg(theme.border.opacity(0.85))
}

/// Ghost copy button with a check mark for two seconds after copying.
#[derive(IntoElement)]
struct CopyButton {
    id: ElementId,
    value: SharedString,
    tip: &'static str,
    color: Hsla,
}

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let copied = window.use_keyed_state(self.id.clone(), cx, |_, _| false);
        let is_copied = *copied.read(cx);
        let value = self.value;
        Button::new(self.id)
            .ghost()
            .xsmall()
            .child(
                Icon::new(if is_copied {
                    IconName::Check
                } else {
                    IconName::Copy
                })
                .with_size(px(13.))
                .text_color(self.color),
            )
            .w(px(20.))
            .h(px(20.))
            .px_0()
            .ml(px(-2.))
            .rounded(px(4.))
            .tooltip(self.tip)
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
                copied.update(cx, |c, cx| {
                    *c = true;
                    cx.notify();
                });
                let copied = copied.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    _ = copied.update(cx, |c, cx| {
                        *c = false;
                        cx.notify();
                    });
                })
                .detach();
            })
    }
}

fn copy_button(id: String, value: String, tip: &'static str, color: Hsla) -> CopyButton {
    CopyButton {
        id: SharedString::from(id).into(),
        value: value.into(),
        tip,
        color,
    }
}

fn dot(color: Hsla) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .px(px(2.))
        .text_color(color)
        .child("·")
}

fn render_fact(fact: &Fact, fact_color: Hsla, blue: Hsla) -> AnyElement {
    match fact {
        Fact::Size { done, total } => h_flex()
            .flex_shrink_0()
            .whitespace_nowrap()
            .text_color(fact_color)
            .when_some(done.clone(), |el, done| {
                el.child(div().text_color(blue).child(done))
            })
            .when(done.is_some() && total.is_some(), |el| {
                el.child(div().whitespace_nowrap().child("\u{a0}/\u{a0}"))
            })
            .when_some(total.clone(), |el, total| el.child(total))
            .into_any_element(),
        Fact::Date(ts) => fact_text(format_date(*ts), fact_color),
        Fact::Text(text) => fact_text(text.clone(), fact_color),
    }
}

fn fact_text(text: String, color: Hsla) -> AnyElement {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .text_color(color)
        .child(text)
        .into_any_element()
}

fn subtitle_row() -> gpui::Div {
    h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .gap(px(6.))
        .items_center()
        .text_xs()
        .line_height(px(18.))
}

/// Characters the host may occupy in the identity column. Longer hosts get a
/// real `...` in the string; GPUI overflow ellipsis does not paint here. Copy
/// sits after the host and is not counted in this budget.
fn detail_domain_char_budget(main_w: f32, narrow: bool) -> usize {
    let tile = if narrow { 36.0 } else { 40.0 };
    let head_gap = if narrow { 10.0 } else { 12.0 };
    // Panel padding, tile, both head gaps, close, copy, host-copy gap.
    let used = PANEL_PAD_X + tile + head_gap * 2.0 + 28.0 + 20.0 + 6.0;
    path_chars_for_width((main_w - used).max(72.0))
}

/// Wide layout keeps `detail_name_char_budget`. Narrow 15px semibold is wider
/// than that 8px/char estimate, so a long name's `...` was clipped to one dot.
fn detail_filename_char_budget(main_w: f32, narrow: bool) -> usize {
    if !narrow {
        return detail_name_char_budget(main_w);
    }
    let tile = 36.0;
    let head_gap = 10.0;
    let used = PANEL_PAD_X + tile + head_gap * 2.0 + 28.0;
    let name_px = (main_w - used).max(72.0);
    ((name_px / 10.0).floor() as usize)
        .saturating_sub(1)
        .max(12)
}

fn with_facts(
    row: gpui::Div,
    facts: &[Fact],
    lead_dot: bool,
    dot_color: Hsla,
    fact_color: Hsla,
    blue: Hsla,
) -> gpui::Div {
    facts.iter().enumerate().fold(row, |row, (i, fact)| {
        row.when(lead_dot || i > 0, |row| row.child(dot(dot_color)))
            .child(render_fact(fact, fact_color, blue))
    })
}

fn tile_icon(state: JobState) -> Icon {
    match state {
        JobState::Completed => Icon::new(IconName::CircleCheck),
        JobState::Failed | JobState::Canceled => Icon::new(IconName::TriangleAlert),
        JobState::Downloading => Icon::empty().path("icons/download.svg"),
        JobState::Paused => Icon::new(IconName::Minus),
        JobState::Queued | JobState::Starting => Icon::new(IconName::File),
    }
}

impl DownloadApp {
    fn run_detail_action(&mut self, action: DetailAction, id: &str, cx: &mut Context<Self>) {
        let id_owned = || id.to_string();
        match action {
            DetailAction::ShowProgress => self.open_job_progress_popup(id, cx),
            DetailAction::Pause => self.engine.send(EngineCommand::Pause(id_owned())),
            DetailAction::Resume => self.engine.send(EngineCommand::Resume(id_owned())),
            DetailAction::Retry => self.engine.send(EngineCommand::Retry(id_owned())),
            DetailAction::Restart => self.engine.send(EngineCommand::Restart(id_owned())),
            DetailAction::Cancel => self.engine.send(EngineCommand::Cancel {
                id: id_owned(),
                delete_partial: true,
            }),
            DetailAction::Folder => self.reveal_job_in_folder(id, cx),
            DetailAction::Open => self.open_job_file(id, cx),
        }
    }
}

pub(crate) fn render_detail(
    job: &Job,
    max_h: f32,
    main_w: f32,
    more_open: bool,
    preset: ThemePreset,
    cx: &mut Context<DownloadApp>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let is_dark = theme.is_dark();
    let colors = detail_ink(preset, is_dark);
    let secondary = ink(colors.secondary);
    let fact_color = ink(colors.fact);
    let err = ink(colors.err);
    let blue = download_blue(is_dark);
    let amount_blue = downloaded_amount_blue(preset, is_dark);
    let narrow = detail_is_narrow(main_w);
    let state = job.state;
    let completed = state == JobState::Completed;

    let (tile_color, tile_bg) = match state {
        JobState::Completed => (ink(colors.ok), ink(colors.ok).opacity(0.10)),
        JobState::Failed => (err, err.opacity(0.10)),
        JobState::Starting | JobState::Downloading => (blue, blue.opacity(0.12)),
        JobState::Paused => (ink(colors.warn), ink(colors.warn).opacity(0.10)),
        JobState::Queued | JobState::Canceled => (secondary, theme.foreground.opacity(0.06)),
    };
    let bar_color = match state {
        JobState::Starting | JobState::Downloading => Some(blue),
        JobState::Paused => Some(ink(colors.warn)),
        JobState::Queued => Some(secondary),
        _ => None,
    };
    let tile_size = if narrow { 36. } else { 40. };
    let head_gap = if narrow { 10. } else { 12. };
    let indent = if narrow { 0. } else { tile_size + head_gap };

    let id = job.id.clone();
    let status: SharedString = state.label().into();
    let tip_color = theme.muted_foreground;
    let filename_tip: SharedString = if completed {
        format!("{}\nDouble-click to open", job.filename).into()
    } else {
        job.filename.clone().into()
    };
    let filename_label = ellipsize_name(&job.filename, detail_filename_char_budget(main_w, narrow));
    let domain = url_domain(&job.url);
    let facts = detail_facts(job);
    let path = job.target_path.to_string_lossy().to_string();
    let path_tip: SharedString = path.clone().into();
    let show_more = shows_more(state);
    let more_open = show_more && more_open;
    let actions = if narrow {
        narrow_action_order(detail_actions(job))
    } else {
        detail_actions(job)
    };

    let tile = div()
        .id("detail-state-tile")
        .flex_shrink_0()
        .size(px(tile_size))
        .rounded(px(8.))
        .bg(tile_bg)
        .flex()
        .items_center()
        .justify_center()
        .tooltip({
            let status = status.clone();
            move |window, cx| soft_tooltip(status.clone(), tip_color, window, cx)
        })
        .child(tile_icon(state).with_size(px(20.)).text_color(tile_color));

    let name = div()
        .id(SharedString::from(format!("detail-name-{}", job.id)))
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(px(15.))
        .line_height(px(20.))
        .font_semibold()
        .text_color(theme.foreground)
        .when(completed, |el| {
            let id = id.clone();
            el.cursor_pointer()
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.click_count() < 2 {
                        return;
                    }
                    if this
                        .jobs
                        .iter()
                        .any(|j| j.id == id && j.state == JobState::Completed)
                    {
                        this.open_job_file(&id, cx);
                    }
                }))
        })
        .child(filename_label)
        .tooltip(move |window, cx| soft_tooltip(filename_tip.clone(), tip_color, window, cx));

    // Host and copy are siblings of the wrapping facts row (as at 45def77).
    // A nested host+copy flex sized to the host alone and painted the copy on
    // the size text. Long hosts are ellipsized in the string; copy still writes
    // the full URL. Short hosts are unchanged.
    let domain_shown = ellipsize_name(&domain, detail_domain_char_budget(main_w, narrow));
    let domain_row = subtitle_row()
        .text_color(secondary)
        .child(
            div()
                .id(SharedString::from(format!("detail-host-{}", job.id)))
                .flex_shrink_0()
                .whitespace_nowrap()
                .child(domain_shown),
        )
        .child(copy_button(
            format!("copy-url-{}", job.id),
            job.url.clone(),
            "Copy full URL",
            secondary,
        ));
    let identity = v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(3.))
        .pt(px(1.))
        .child(name)
        .map(|el| {
            if narrow {
                el.child(domain_row).when(!facts.is_empty(), |el| {
                    el.child(with_facts(
                        subtitle_row(),
                        &facts,
                        false,
                        secondary,
                        fact_color,
                        amount_blue,
                    ))
                })
            } else {
                el.child(with_facts(
                    domain_row,
                    &facts,
                    true,
                    secondary,
                    fact_color,
                    amount_blue,
                ))
            }
        });

    let close = Button::new("detail-close")
        .ghost()
        .xsmall()
        .child(
            Icon::new(IconName::Close)
                .with_size(px(16.))
                .text_color(secondary),
        )
        .w(px(28.))
        .h(px(28.))
        .px_0()
        .mt(px(-2.))
        .mr(px(-6.))
        .flex_shrink_0()
        .tooltip("Hide details")
        .on_click(cx.listener(|this, _, _, cx| {
            this.clear_selection();
            cx.notify();
        }));

    let head = h_flex()
        .w_full()
        .min_w_0()
        .gap(px(head_gap))
        .items_start()
        .child(tile)
        .child(identity)
        .child(close);

    let progress = bar_color.map(|color| {
        let value = job.progress.clamp(0.0, 100.0) as f32;
        let tip: SharedString = format!("{:.1}%", job.progress).into();
        div().w_full().min_w_0().pl(px(indent)).child(
            div()
                .id("detail-progress")
                .w_full()
                .h(px(4.))
                .rounded(px(2.))
                .bg(theme.foreground.opacity(0.2))
                .relative()
                .overflow_hidden()
                .tooltip(move |window, cx| soft_tooltip(tip.clone(), tip_color, window, cx))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .h_full()
                        .w(relative(value / 100.0))
                        .rounded(px(2.))
                        .bg(color),
                ),
        )
    });

    let engine = more_open.then(|| {
        let fields = more_fields(job);
        let count = fields.len();
        fields.into_iter().enumerate().fold(
            h_flex()
                .w_full()
                .min_w_0()
                .pl(px(indent))
                .gap_3()
                .items_center()
                .flex_wrap()
                .pt(px(2.)),
            |row, (i, (label, value))| {
                row.child(detail_pair(label, value, secondary, theme.foreground))
                    .when(i + 1 < count, |row| row.child(detail_meta_sep(&theme)))
            },
        )
    });

    let error = job.error.clone().map(|message| {
        h_flex()
            .w_full()
            .min_w_0()
            .pl(px(indent))
            .gap_2()
            .items_center()
            .text_xs()
            .text_color(err)
            .child(
                Icon::new(IconName::TriangleAlert)
                    .with_size(px(14.))
                    .text_color(err)
                    .flex_shrink_0(),
            )
            .child(div().flex_1().min_w_0().child(message))
    });

    let wrap_foot = detail_foot_wraps(main_w, &path, show_more, &actions);
    let path_budget = detail_path_char_budget(main_w, narrow, show_more, &actions, &path);
    let path_shown = fit_path(&path, path_budget);
    let path_text = div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .child(path_shown)
        .into_any_element();

    let more_toggle = show_more.then(|| {
        let id = id.clone();
        h_flex()
            .id("detail-more")
            .flex_shrink_0()
            .h(px(24.))
            .pl(px(4.))
            .pr(px(6.))
            .ml(px(4.))
            .gap(px(2.))
            .items_center()
            .rounded(theme.radius)
            .cursor_pointer()
            .text_xs()
            .text_color(if more_open { fact_color } else { secondary })
            .hover(|s| s.bg(theme.secondary_hover))
            .tooltip(move |window, cx| soft_tooltip("More details".into(), tip_color, window, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.detail_more_open = if this.detail_more_open.as_deref() == Some(id.as_str()) {
                    None
                } else {
                    Some(id.clone())
                };
                cx.notify();
            }))
            .child(
                Icon::new(if more_open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .with_size(px(14.)),
            )
            .child("More")
    });

    let location = h_flex()
        .when(narrow || wrap_foot, |el| el.w_full())
        .when(!narrow && !wrap_foot, |el| el.flex_1().min_w(px(300.)))
        .min_w_0()
        .gap(px(6.))
        .items_center()
        .text_xs()
        .text_color(secondary)
        .child(
            Icon::new(IconName::Folder)
                .with_size(px(14.))
                .text_color(secondary)
                .flex_shrink_0(),
        )
        .child(
            div()
                .id(SharedString::from(format!("detail-path-{}", job.id)))
                .min_w_0()
                .overflow_hidden()
                .text_color(fact_color)
                .child(path_text)
                .tooltip(move |window, cx| soft_tooltip(path_tip.clone(), tip_color, window, cx)),
        )
        .child(copy_button(
            format!("detail-copy-path-{}", job.id),
            path.clone(),
            "Copy path",
            secondary,
        ))
        .children(more_toggle);

    let buttons = actions.into_iter().map(|action| {
        let id = id.clone();
        let button = Button::new(action.element_id())
            .small()
            .icon(action.icon())
            .label(action.label())
            .text_size(px(13.));
        // The label and icon take the text colour set on the button itself:
        // without it they inherit the window foreground, which is invisible
        // on the filled primary button in dark mode.
        let button = if action.is_primary() {
            button
                .primary()
                .font_medium()
                .text_color(theme.primary_foreground)
        } else {
            button.outline().text_color(theme.foreground)
        };
        button
            .when(action == DetailAction::Cancel, |b| b.text_color(err))
            .when(action == DetailAction::Restart, |b| {
                b.tooltip("Discard progress and download from the start")
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.run_detail_action(action, &id, cx);
            }))
    });
    let action_row = h_flex()
        .gap_2()
        .items_center()
        .flex_wrap()
        .when(!narrow, |el| el.ml_auto())
        .children(buttons);

    let foot = if narrow {
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(action_row)
            .child(location)
            .into_any_element()
    } else if wrap_foot {
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(location)
            .child(action_row.w_full().justify_end())
            .into_any_element()
    } else {
        h_flex()
            .w_full()
            .min_w_0()
            .gap_x_3()
            .items_center()
            .child(location)
            .child(action_row)
            .into_any_element()
    };

    // Stretch to the main column. A pixel width of `main_w` (viewport minus
    // sidebar) is larger than that column (sidebar border) and, with Taffy's
    // default min-size: auto, nowrap children grow the panel past the window.
    v_flex()
        .id("job-detail")
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .max_h(px(max_h))
        .min_h_0()
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.secondary.opacity(0.28))
        .child(
            div()
                .id("job-detail-scroll")
                .w_full()
                .min_w_0()
                .max_h(px(max_h))
                .min_h_0()
                .overflow_y_scroll()
                .px_5()
                .pt_3()
                .pb_3()
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_3()
                        .child(head)
                        .children(progress)
                        .children(engine)
                        .children(error)
                        .child(foot),
                ),
        )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::appearance::{contrast_ratio, hsla_to_hex, stock_theme};
    use crate::download::job::TransferMode;

    fn hex_of(c: Hsla) -> u32 {
        u32::from_str_radix(hsla_to_hex(c).trim_start_matches('#'), 16).unwrap()
    }

    fn job(state: JobState) -> Job {
        let mut job = Job::new(
            "https://release-assets.githubusercontent.com/github-production-release-asset/1274703665/6641d5fb?sp=r&sv=2018-11-09".into(),
            "Ardia-Setup-x64.exe".into(),
            PathBuf::from("/nonexistent/rusticdl-test/Ardia-Setup-x64.exe"),
            PathBuf::from("/nonexistent/rusticdl-test/Ardia-Setup-x64.exe.part"),
        );
        job.state = state;
        job
    }

    #[test]
    fn domain_is_the_host_only() {
        assert_eq!(
            url_domain("https://release-assets.githubusercontent.com/github-production-release-asset/1274703665/6641d5fb?sp=r&sv=2018-11-09"),
            "release-assets.githubusercontent.com"
        );
        assert_eq!(url_domain("http://localhost:8080/file.bin"), "localhost");
        assert_eq!(
            url_domain("https://user:secret@files.example.com/a.zip"),
            "files.example.com"
        );
        assert_eq!(
            url_domain("HTTPS://CDN.Example.COM/A.ZIP"),
            "cdn.example.com"
        );
        assert_eq!(url_domain("ftp://192.168.1.20/pub/x.iso"), "192.168.1.20");
        assert_eq!(url_domain("http://[::1]:9000/x"), "[::1]");
        assert_eq!(url_domain("  https://example.org/x  "), "example.org");
        assert_eq!(
            url_domain("https://bücher.de/katalog.pdf"),
            "xn--bcher-kva.de"
        );
    }

    #[test]
    fn domain_falls_back_to_the_raw_text_without_a_host() {
        assert_eq!(url_domain(""), "");
        assert_eq!(url_domain("not a url"), "not a url");
        assert_eq!(url_domain("example.com/file.zip"), "example.com/file.zip");
        assert_eq!(url_domain("http://"), "http://");
        assert_eq!(url_domain("data:text/plain,hello"), "data:text/plain,hello");
        assert_eq!(
            url_domain("file:///home/zeus/a.txt"),
            "file:///home/zeus/a.txt"
        );
        let long = format!("data:application/octet-stream;base64,{}", "A".repeat(200));
        let shown = url_domain(&long);
        assert_eq!(shown.chars().count(), DOMAIN_FALLBACK_CHARS);
        assert_eq!(
            shown,
            format!("data:application/octet-stream;base64,{}...", "A".repeat(40))
        );
    }

    #[test]
    fn long_host_is_ellipsized_short_host_is_not() {
        let host = "cdn-releases-very-long-product-hostname-assets.example.com";
        let wide = detail_domain_char_budget(960.0 - 220.0, false);
        let narrow = detail_domain_char_budget(420.0, true);
        let wide_shown = ellipsize_name(host, wide);
        let narrow_shown = ellipsize_name(host, narrow);
        assert_eq!(
            wide_shown.as_ref(),
            host,
            "this host fits the identity column at 960"
        );
        assert!(
            narrow_shown.contains("..."),
            "narrow host must ellipsize: {narrow_shown}"
        );
        assert!(narrow_shown.chars().count() <= narrow);
        let too_long = format!("{host}.{host}");
        let overflow = ellipsize_name(&too_long, wide);
        assert!(
            overflow.contains("..."),
            "a host longer than the identity column must ellipsize: {overflow}"
        );
        assert!(overflow.chars().count() <= wide);
        assert_eq!(ellipsize_name("example.com", wide).as_ref(), "example.com");
        assert_eq!(ellipsize_name("127.0.0.1", narrow).as_ref(), "127.0.0.1");
    }

    #[test]
    fn narrow_filename_budget_keeps_a_full_ellipsis() {
        let name = "Ardia-Setup-x64-very-long-release-name-dl.exe";
        let wide = detail_filename_char_budget(960.0 - 220.0, false);
        let narrow = detail_filename_char_budget(420.0, true);
        assert_eq!(wide, detail_name_char_budget(960.0 - 220.0));
        let shown = ellipsize_name(name, narrow);
        assert!(
            shown.as_ref().ends_with("..."),
            "narrow name must keep three dots: {shown}"
        );
        assert!(shown.chars().count() <= narrow);
        assert!(narrow < name.chars().count());
        assert_eq!(
            ellipsize_name("Ardia-Setup-x64.exe", narrow).as_ref(),
            "Ardia-Setup-x64.exe"
        );
    }

    #[test]
    fn narrow_path_is_middle_shortened() {
        assert_eq!(
            shorten_path_middle(r"C:\Users\ZeusVeilmon\Downloads\Programs\Ardia-Setup-x64.exe"),
            r"C:\Users\...\Programs\Ardia-Setup-x64.exe"
        );
        assert_eq!(
            shorten_path_middle("/home/zeus/Downloads/Programs/a.exe"),
            "/home/.../Programs/a.exe"
        );
        assert_eq!(
            shorten_path_middle(r"\\nas\share\media\films\2026\clip.mkv"),
            r"\\nas\...\2026\clip.mkv"
        );
        assert_eq!(
            shorten_path_middle("C:/Users/zeus/Downloads/Programs/a.exe"),
            "C:/Users/.../Programs/a.exe"
        );
    }

    #[test]
    fn short_paths_are_left_alone() {
        for p in [
            "",
            "a.exe",
            "/a.exe",
            r"C:\a.exe",
            r"C:\Users\a.exe",
            r"C:\Users\Programs\a.exe",
            "/home/abc/Programs/a.exe",
        ] {
            assert_eq!(shorten_path_middle(p), p, "{p:?}");
        }
    }

    #[test]
    fn non_ascii_paths_shorten_on_char_boundaries() {
        assert_eq!(
            shorten_path_middle("/home/Zoë/Téléchargements/文件夹/видео.mkv"),
            "/home/.../文件夹/видео.mkv"
        );
        assert_eq!(
            shorten_path_middle(r"C:\Пользователи\Зоя\Загрузки\🎬 Фильмы\ü.mkv"),
            r"C:\Пользователи\...\🎬 Фильмы\ü.mkv"
        );
        assert_eq!(
            shorten_path_middle("/ü/é/文/字"),
            "/ü/é/文/字",
            "a one-char middle is not worth eliding"
        );
    }

    #[test]
    fn path_that_fits_is_left_alone() {
        let path = "/tmp/rusticdl-verify-panel-dark/downPrograms/Ardia-Setup-x64-dl (7).exe";
        assert_eq!(fit_path(path, path.chars().count()), path);
        assert_eq!(fit_path("a.exe", 40), "a.exe");
    }

    #[test]
    fn path_that_does_not_fit_keeps_a_visible_ellipsis_and_the_filename_end() {
        let path = "/tmp/rusticdl-verify-panel-dark/downPrograms/Ardia-Setup-x64-dl (7).exe";
        assert_eq!(
            fit_path(path, 56),
            "/tmp/.../downPrograms/Ardia-Setup-x64-dl (7).exe"
        );
        let shown = fit_path(path, 40);
        assert_eq!(shown, "/tmp/rustic...Ardia-Setup-x64-dl (7).exe");
        assert!(shown.contains("..."));
        assert!(shown.ends_with("Ardia-Setup-x64-dl (7).exe"));
        assert!(shown.chars().count() <= 40);

        let tight = fit_path(path, 16);
        assert_eq!(tight, "...64-dl (7).exe");
        assert!(tight.starts_with("..."));
        assert!(tight.ends_with(".exe"));
    }

    #[test]
    fn fitted_non_ascii_path_stays_on_char_boundaries() {
        let path = "/home/Zoë/Téléchargements/文件夹/очень-длинное-имя-видео.mkv";
        assert_eq!(
            fit_path(path, 40),
            "/home/Zoë/...очень-длинное-имя-видео.mkv"
        );
        assert_eq!(
            shorten_path_middle(path),
            "/home/.../文件夹/очень-длинное-имя-видео.mkv"
        );
        let shown = fit_path(path, 28);
        assert_eq!(shown, "...ень-длинное-имя-видео.mkv");
        assert!(shown.contains("..."));
        assert!(shown.ends_with(".mkv"));
        let tight = fit_path(path, 12);
        assert_eq!(tight, "...видео.mkv");
    }

    #[test]
    fn long_path_at_960_wraps_actions_and_keeps_the_filename() {
        let main_w = 960.0 - 220.0;
        let path = "/tmp/rusticdl-verify-panel-dark/very/long/downPrograms/folder/Ardia-Setup-x64-dl (7).exe";
        for state in [
            JobState::Queued,
            JobState::Starting,
            JobState::Downloading,
            JobState::Paused,
            JobState::Completed,
            JobState::Failed,
            JobState::Canceled,
        ] {
            let actions = detail_actions(&job(state));
            let show_more = shows_more(state);
            assert!(
                detail_foot_wraps(main_w, path, show_more, &actions),
                "{state:?} should wrap a long path at 960px"
            );
            let budget = detail_path_char_budget(main_w, false, show_more, &actions, path);
            let shown = fit_path(path, budget);
            assert!(
                shown.ends_with("Ardia-Setup-x64-dl (7).exe"),
                "{state:?} {shown}"
            );
            assert!(
                shown == path || shown.contains("..."),
                "{state:?} lost characters without an ellipsis: {shown}"
            );
            assert!(shown.chars().count() <= budget, "{state:?} {shown}");
        }

        let short = r"C:\Users\ZeusVeilmon\Downloads\Programs\Ardia-Setup-x64.exe";
        let paused = detail_actions(&job(JobState::Paused));
        assert!(
            !detail_foot_wraps(1040.0, short, true, &paused),
            "a short path and one action stay on one row"
        );
    }

    #[test]
    fn narrow_path_budget_uses_the_full_row() {
        let path = r"C:\Users\ZeusVeilmon\Downloads\Programs\Ardia-Setup-x64.exe";
        let actions = detail_actions(&job(JobState::Completed));
        let budget = detail_path_char_budget(400.0, true, false, &actions, path);
        assert_eq!(
            fit_path(path, budget),
            r"C:\Users\...\Programs\Ardia-Setup-x64.exe"
        );
        assert!(!detail_foot_wraps(400.0, path, false, &actions));
    }

    #[test]
    fn completed_facts_are_size_date_type() {
        let mut j = job(JobState::Completed);
        j.total_bytes = 141 * 1024 * 1024;
        j.downloaded_bytes = j.total_bytes;
        j.completed_at = Some(1_765_929_600);
        let facts = detail_facts(&j);
        assert_eq!(
            facts,
            vec![
                Fact::Size {
                    done: None,
                    total: Some("141 MB".into())
                },
                Fact::Date(1_765_929_600),
                Fact::Text("Programs".into()),
            ]
        );
        assert_eq!(facts[0].text(), "141 MB");
    }

    #[test]
    fn downloading_facts_are_done_total_speed_and_time_left() {
        let mut j = job(JobState::Downloading);
        j.total_bytes = 141 * 1024 * 1024;
        j.downloaded_bytes = (62.4 * 1024.0 * 1024.0) as u64;
        j.speed = (8.6 * 1024.0 * 1024.0) as u64;
        j.eta_secs = 9;
        let facts = detail_facts(&j);
        assert_eq!(
            facts,
            vec![
                Fact::Size {
                    done: Some("62.4 MB".into()),
                    total: Some("141 MB".into())
                },
                Fact::Text("8.60 MB/s".into()),
                Fact::Text("9s left".into()),
            ]
        );
        assert_eq!(facts[0].text(), "62.4 MB / 141 MB");
    }

    #[test]
    fn failed_facts_end_with_retries() {
        let mut j = job(JobState::Failed);
        j.total_bytes = 141 * 1024 * 1024;
        j.downloaded_bytes = (62.4 * 1024.0 * 1024.0) as u64;
        j.retry_attempts = 3;
        j.completed_at = Some(1_765_929_600);
        let texts: Vec<String> = detail_facts(&j)
            .iter()
            .filter(|f| !matches!(f, Fact::Date(_)))
            .map(Fact::text)
            .collect();
        assert_eq!(texts, ["62.4 MB / 141 MB", "Programs", "3 retries"]);
        assert_eq!(detail_facts(&j)[1], Fact::Date(1_765_929_600));

        j.state = JobState::Canceled;
        j.retry_attempts = 1;
        assert_eq!(
            detail_facts(&j).last().map(Fact::text).as_deref(),
            Some("1 retry")
        );
        j.retry_attempts = 0;
        assert_eq!(
            detail_facts(&j).last().map(Fact::text).as_deref(),
            Some("0 retries")
        );
    }

    #[test]
    fn placeholders_never_reach_the_subtitle() {
        let j = job(JobState::Queued);
        assert_eq!(detail_facts(&j), Vec::<Fact>::new());

        let mut j = job(JobState::Starting);
        j.total_bytes = 2048;
        assert_eq!(
            detail_facts(&j).iter().map(Fact::text).collect::<Vec<_>>(),
            ["2.00 KB"]
        );
        j.speed = 1536;
        assert_eq!(
            detail_facts(&j).iter().map(Fact::text).collect::<Vec<_>>(),
            ["2.00 KB", "1.50 KB/s"],
            "Starting shows speed but never a time left"
        );

        let mut j = job(JobState::Paused);
        j.downloaded_bytes = 5 * 1024 * 1024;
        j.speed = 999;
        j.eta_secs = 30;
        j.retry_attempts = 2;
        assert_eq!(
            detail_facts(&j),
            vec![
                Fact::Size {
                    done: Some("5.00 MB".into()),
                    total: None
                },
                Fact::Text("2 retries".into()),
            ]
        );
        for fact in detail_facts(&j) {
            assert!(!fact.text().contains('—'), "{fact:?}");
        }
    }

    #[test]
    fn more_holds_todays_fields_and_labels() {
        let mut j = job(JobState::Downloading);
        j.resume_supported = true;
        j.transfer_mode = Some(TransferMode::Multi);
        j.active_connections = 8;
        j.reconnect_count = 0;
        assert_eq!(
            more_fields(&j),
            vec![
                ("Resume", "Supported".to_string()),
                ("Mode", "Multi".to_string()),
                ("Connections", "8".to_string()),
                ("Reconnects", "0".to_string()),
            ]
        );

        j.resume_supported = false;
        j.transfer_mode = None;
        j.active_connections = 1;
        j.reconnect_count = 4;
        j.fallback_reason = Some("ranges_unsupported".into());
        assert_eq!(
            more_fields(&j),
            vec![
                ("Resume", "Unavailable".to_string()),
                ("Connections", "1".to_string()),
                ("Reconnects", "4".to_string()),
                ("Fallback", "Server does not support ranges".to_string()),
            ]
        );
    }

    #[test]
    fn more_shows_only_on_live_states() {
        let expected = [
            (JobState::Queued, true),
            (JobState::Starting, true),
            (JobState::Downloading, true),
            (JobState::Paused, true),
            (JobState::Completed, false),
            (JobState::Failed, false),
            (JobState::Canceled, false),
        ];
        for (state, shows) in expected {
            assert_eq!(shows_more(state), shows, "{state:?}");
        }
    }

    #[test]
    fn more_never_stays_open_for_another_job() {
        let mut open = Some("job-a".to_string());
        keep_more_open(&mut open, Some("job-a"));
        assert_eq!(open.as_deref(), Some("job-a"));

        keep_more_open(&mut open, Some("job-b"));
        assert_eq!(open, None);
        keep_more_open(&mut open, Some("job-a"));
        assert_eq!(open, None, "coming back to job-a starts collapsed");

        let mut open = Some("job-a".to_string());
        keep_more_open(&mut open, None);
        assert_eq!(open, None);
    }

    fn labels(actions: &[DetailAction]) -> Vec<&'static str> {
        actions.iter().map(|a| a.label()).collect()
    }

    #[test]
    fn actions_per_state() {
        let cases: [(JobState, &[&str]); 6] = [
            (JobState::Queued, &["Pause", "Cancel"]),
            (JobState::Starting, &["Show progress", "Pause", "Cancel"]),
            (JobState::Downloading, &["Show progress", "Pause", "Cancel"]),
            (JobState::Paused, &["Resume"]),
            (JobState::Failed, &["Restart", "Retry"]),
            (JobState::Canceled, &["Restart", "Retry"]),
        ];
        for (state, want) in cases {
            assert_eq!(labels(&detail_actions(&job(state))), want, "{state:?}");
        }
    }

    #[test]
    fn completed_offers_open_only_while_the_file_exists() {
        let dir = std::env::temp_dir().join(format!("rusticdl-detail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Ardia-Setup-x64.exe");
        std::fs::write(&file, b"x").unwrap();

        let mut j = job(JobState::Completed);
        j.target_path = file.clone();
        assert_eq!(labels(&detail_actions(&j)), ["Folder", "Open"]);
        assert_eq!(
            labels(&narrow_action_order(detail_actions(&j))),
            ["Open", "Folder"]
        );

        std::fs::remove_file(&file).unwrap();
        assert_eq!(labels(&detail_actions(&j)), ["Folder"]);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn primary_actions_are_open_and_retry() {
        use DetailAction::*;
        for action in [ShowProgress, Pause, Resume, Restart, Cancel, Folder] {
            assert!(!action.is_primary(), "{action:?}");
        }
        assert!(Open.is_primary());
        assert!(Retry.is_primary());
        assert_eq!(
            labels(&narrow_action_order(vec![Restart, Retry])),
            ["Retry", "Restart"]
        );
        assert_eq!(
            labels(&narrow_action_order(vec![ShowProgress, Pause, Cancel])),
            ["Show progress", "Pause", "Cancel"]
        );
    }

    #[test]
    fn no_em_dash_in_panel_copy() {
        use DetailAction::*;
        for action in [
            ShowProgress,
            Pause,
            Resume,
            Restart,
            Retry,
            Cancel,
            Folder,
            Open,
        ] {
            assert!(!action.label().contains('—'), "{action:?}");
        }
        let mut j = job(JobState::Downloading);
        j.transfer_mode = None;
        for (label, value) in more_fields(&j) {
            assert!(!label.contains('—') && !value.contains('—'), "{label}");
        }
    }

    #[test]
    fn narrow_starts_below_600() {
        assert!(detail_is_narrow(400.0));
        assert!(detail_is_narrow(599.0));
        assert!(!detail_is_narrow(600.0));
        assert!(!detail_is_narrow(1040.0));
    }

    #[test]
    fn default_dark_ink_matches_the_mockup() {
        let ink = detail_ink(ThemePreset::Default, true);
        assert_eq!(ink.secondary, 0xA3A3A3);
        assert_eq!(ink.fact, 0xD4D4D4);
        assert_eq!(ink.ok, 0x4ADE80);
        assert_eq!(ink.err, 0xF87171);
        assert_eq!(detail_ink(ThemePreset::Custom, true), ink);
        assert_eq!(
            detail_ink(ThemePreset::Custom, false),
            detail_ink(ThemePreset::Default, false)
        );
    }

    #[test]
    fn download_blue_is_the_customize_blue_swatch() {
        assert_eq!(hsla_to_hex(download_blue(true)), "#60a5fa");
        assert_eq!(hsla_to_hex(download_blue(false)), "#2563eb");
        assert_eq!(
            hsla_to_hex(downloaded_amount_blue(ThemePreset::Indigo, false)),
            "#1d4ed8"
        );
        assert_eq!(
            hsla_to_hex(downloaded_amount_blue(ThemePreset::Default, false)),
            "#2563eb"
        );
        assert_eq!(
            hsla_to_hex(downloaded_amount_blue(ThemePreset::Indigo, true)),
            "#60a5fa"
        );
    }

    /// The panel paints `secondary` at 28% over `background`.
    fn panel_bg(preset: ThemePreset, is_dark: bool) -> u32 {
        match preset {
            ThemePreset::Default | ThemePreset::Custom => {
                let stock = stock_theme(is_dark);
                mix_hex(hex_of(stock.background), hex_of(stock.secondary), 0.28)
            }
            other => {
                let t = preset_tokens(other, is_dark).unwrap();
                mix_hex(t.bg, t.surface, 0.28)
            }
        }
    }

    #[test]
    fn panel_text_reaches_4_5_to_1_on_every_preset() {
        let mut failures = Vec::new();
        for preset in ThemePreset::ALL {
            for is_dark in [true, false] {
                let bg = panel_bg(preset, is_dark);
                let ink = detail_ink(preset, is_dark);
                let roles = [
                    ("secondary", ink.secondary),
                    ("fact", ink.fact),
                    ("ok", ink.ok),
                    ("warn", ink.warn),
                    ("err", ink.err),
                    ("blue", hex_of(downloaded_amount_blue(preset, is_dark))),
                ];
                for (role, color) in roles {
                    let ratio = contrast_ratio(color, bg);
                    if ratio < 4.5 {
                        failures.push(format!(
                            "{} {} {role} {:.2}",
                            preset.label(),
                            if is_dark { "dark" } else { "light" },
                            ratio
                        ));
                    }
                }
            }
        }
        assert_eq!(failures, Vec::<String>::new());
        let indigo_bg = panel_bg(ThemePreset::Indigo, false);
        let amount = hex_of(downloaded_amount_blue(ThemePreset::Indigo, false));
        assert_eq!(amount, 0x1d4ed8);
        assert!(
            contrast_ratio(amount, indigo_bg) >= 4.5,
            "Indigo light downloaded amount {:.2}",
            contrast_ratio(amount, indigo_bg)
        );
        assert!(
            contrast_ratio(0x2563eb, indigo_bg) < 4.5,
            "the lighter Blue step is the one that missed 4.5:1"
        );
    }
}

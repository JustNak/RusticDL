//! OS file drops (`ExternalPaths` / CF_HDROP) land on the queue list and empty
//! state — freeform browser text/URL drag is not supported by GPUI on Windows.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    div, prelude::FluentBuilder, px, uniform_list, Context, ExternalPaths, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt,
};

use super::add_dialog::enqueue_urls;
use super::detail::{keep_more_open, render_detail, shows_more};
use super::job_row::render_job_row;
use super::layout::{
    QueueColumns, COL_ACTIONS_W, COL_DATE_W, COL_ETA_W, COL_SIZE_W, COL_SPEED_W, DETAIL_MAX_H,
    DETAIL_MIN_CAP, LIST_MIN_H, STATUS_DOT,
};
use super::widgets::{empty_state_badge, sortable_header};
use super::DownloadApp;
use crate::appearance::connected_chrome;
use crate::download::{
    extract_urls_from_dropped_paths, reveal_in_folder, EngineCommand, Job, JobState,
};
use crate::format::filter_jobs;
use crate::settings::SortColumn;

const BATCH_REVEAL_DIR_CAP: usize = 5;
/// Horizontal margin on each side of `#queue-card`.
pub(crate) const QUEUE_CARD_MARGIN_X: f32 = 10.0;
/// 1px border on each side of `#queue-card`.
pub(crate) const QUEUE_CARD_BORDER_X: f32 = 1.0;
/// Total horizontal inset of `#queue-card` inside the main column (margins + borders).
pub(crate) const QUEUE_CARD_INSET_X: f32 = (QUEUE_CARD_MARGIN_X + QUEUE_CARD_BORDER_X) * 2.0;

impl DownloadApp {
    pub(crate) fn handle_external_paths_drop(
        &mut self,
        paths: &ExternalPaths,
        cx: &mut Context<Self>,
    ) {
        let summary = extract_urls_from_dropped_paths(paths.paths());
        let n = enqueue_urls(summary.urls, &self.settings, None, None, &self.engine);

        if n > 0 {
            let mut msg = format!("Added {n} from drop");
            if summary.skipped > 0 || summary.errors > 0 {
                let mut notes = Vec::new();
                if summary.skipped > 0 {
                    notes.push(format!("{} skipped (binary/oversized)", summary.skipped));
                }
                if summary.errors > 0 {
                    notes.push(format!("{} unreadable", summary.errors));
                }
                msg.push_str(&format!(" ({})", notes.join(", ")));
            }
            self.show_toast(msg, cx);
        } else if summary.skipped > 0 || summary.errors > 0 {
            let mut parts = Vec::new();
            if summary.skipped > 0 {
                parts.push(format!(
                    "Skipped {} binary or oversized file(s)",
                    summary.skipped
                ));
            }
            if summary.errors > 0 {
                parts.push(format!("Could not read {} file(s)", summary.errors));
            }
            self.show_error_toast(parts.join(". "), cx);
        } else {
            self.show_toast("No HTTP(S) URLs found", cx);
        }
    }

    pub(crate) fn render_queue(
        &mut self,
        window: &mut Window,
        cx: &mut Context<DownloadApp>,
    ) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let chrome = connected_chrome(cx);
        let jobs = Arc::clone(&self.jobs);
        let filtered = self.visible_jobs_in(&jobs, cx);
        let query = self.search_query(cx);
        let has_query = !query.trim().is_empty();
        let show_true_empty = if filtered.is_empty() && !has_query {
            let type_empty =
                matches!(self.filter, super::FilterKind::FileType(_)) && !jobs.is_empty();
            !type_empty && filter_jobs(&jobs, self.filter.queue_filter()).is_empty()
        } else {
            false
        };

        let viewport = window.viewport_size();
        let sidebar_w = self.settings.ui_density.sidebar_w();
        let main_w = (viewport.width.to_f64() as f32 - sidebar_w).max(0.0);
        let card_w = (main_w - QUEUE_CARD_INSET_X).max(0.0);
        let cols = QueueColumns::from_main_width(card_w);
        let density = self.settings.ui_density;
        let progress_style = self.settings.progress_style;
        let detail_max_h = {
            let vh = viewport.height.to_f64() as f32;
            (vh * 0.36).clamp(DETAIL_MIN_CAP, DETAIL_MAX_H)
        };
        let multi_selected = self.selected_ids.len() > 1;
        let detail = if multi_selected {
            None
        } else {
            self.selected_job().cloned()
        };
        keep_more_open(
            &mut self.detail_more_open,
            detail
                .as_ref()
                .filter(|_| !show_true_empty)
                .filter(|job| shows_more(job.state))
                .map(|job| job.id.as_str()),
        );
        let detail_more_open = self.detail_more_open.is_some();
        let active_preset = self.settings.active_preset();
        let bottom_open = multi_selected || detail.is_some();
        let sort_col = self.settings.sort_column;
        let sort_dir = self.settings.sort_direction;

        let header = h_flex()
            .w_full()
            .h(px(32.))
            .px_4()
            .gap_3()
            .items_center()
            .flex_shrink_0()
            .border_b_1()
            .border_color(chrome.header_hairline)
            .child(div().w(px(STATUS_DOT)).flex_shrink_0())
            .child(sortable_header(
                "Name",
                SortColumn::Name,
                true,
                None,
                false,
                sort_col,
                sort_dir,
                &theme,
                cx,
            ))
            .when(cols.date, |el| {
                el.child(sortable_header(
                    "Date",
                    SortColumn::Date,
                    false,
                    Some(px(COL_DATE_W)),
                    true,
                    sort_col,
                    sort_dir,
                    &theme,
                    cx,
                ))
            })
            .when(cols.speed, |el| {
                el.child(sortable_header(
                    "Speed",
                    SortColumn::Speed,
                    false,
                    Some(px(COL_SPEED_W)),
                    true,
                    sort_col,
                    sort_dir,
                    &theme,
                    cx,
                ))
            })
            .when(cols.eta, |el| {
                el.child(sortable_header(
                    "ETA",
                    SortColumn::Eta,
                    false,
                    Some(px(COL_ETA_W)),
                    true,
                    sort_col,
                    sort_dir,
                    &theme,
                    cx,
                ))
            })
            .child(sortable_header(
                "Size",
                SortColumn::Size,
                false,
                Some(px(COL_SIZE_W)),
                true,
                sort_col,
                sort_dir,
                &theme,
                cx,
            ))
            .child(div().w(px(COL_ACTIONS_W)).flex_shrink_0());

        let list = if show_true_empty {
            self.render_empty(cx).into_any_element()
        } else {
            div()
                .id("queue-scroll")
                .flex_1()
                .min_h_0()
                .when(bottom_open, |el| el.min_h(px(LIST_MIN_H)))
                .overflow_hidden()
                .can_drop(|drag, _, _| drag.is::<ExternalPaths>())
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    this.handle_external_paths_drop(paths, cx);
                }))
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.selected_ids.is_empty() {
                        this.clear_selection();
                        cx.notify();
                    }
                }))
                .when(filtered.is_empty(), |el| {
                    el.child(self.render_filter_empty(has_query, cx))
                })
                .when(!filtered.is_empty(), |el| {
                    // Reuse the already filtered+sorted order inside `uniform_list`
                    // instead of re-filtering and re-sorting `self.jobs` a second
                    // time on every frame.
                    let base_ptr = jobs.as_ptr() as usize;
                    let stride = std::mem::size_of::<Job>();
                    let visible_indices: Vec<usize> = filtered
                        .iter()
                        .map(|job| ((*job as *const Job) as usize - base_ptr) / stride)
                        .collect();
                    let item_count = visible_indices.len();
                    let list_jobs = Arc::clone(&jobs);
                    el.child(
                        uniform_list(
                            "queue-rows",
                            item_count,
                            cx.processor(move |this, range: Range<usize>, _window, cx| {
                                let row_theme = cx.theme().clone();
                                range
                                    .map(|ix| {
                                        let Some(&job_ix) = visible_indices.get(ix) else {
                                            return div().into_any_element();
                                        };
                                        let Some(job) = list_jobs.get(job_ix) else {
                                            return div().into_any_element();
                                        };
                                        let is_selected = this.is_selected(job.id.as_str());
                                        render_job_row(
                                            job,
                                            is_selected,
                                            cols,
                                            card_w,
                                            density,
                                            progress_style,
                                            &row_theme,
                                            cx,
                                        )
                                        .into_any_element()
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .size_full(),
                    )
                })
                .into_any_element()
        };

        v_flex()
            .size_full()
            .bg(chrome.shell)
            .child(
                v_flex()
                    .id("queue-card")
                    .flex_1()
                    .min_h_0()
                    .mt(px(8.))
                    .mx(px(QUEUE_CARD_MARGIN_X))
                    .mb(px(4.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(chrome.card_border)
                    .bg(chrome.card_fill)
                    .overflow_hidden()
                    .shadow_sm()
                    .child(header)
                    .child(list)
                    .when(!show_true_empty && multi_selected, |el| {
                        el.child(self.render_batch_bar(cx))
                    })
                    .when(!show_true_empty, |el| {
                        el.when_some(detail, |el, job| {
                            el.child(render_detail(
                                &job,
                                detail_max_h,
                                card_w,
                                detail_more_open,
                                active_preset,
                                cx,
                            ))
                        })
                    }),
            )
            .into_any_element()
    }

    pub(crate) fn render_batch_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let count = self.selected_ids.len();
        let selected = self.selected_jobs();

        let can_pause = selected.iter().any(|j| {
            matches!(
                j.state,
                JobState::Queued | JobState::Starting | JobState::Downloading
            )
        });
        let can_resume = selected.iter().any(|j| j.state == JobState::Paused);
        let can_retry = selected
            .iter()
            .any(|j| matches!(j.state, JobState::Failed | JobState::Canceled));
        let can_remove = selected.iter().any(|j| j.is_removable());
        let can_delete = selected.iter().any(|j| j.has_deletable_file());

        h_flex()
            .id("batch-action-bar")
            .w_full()
            .flex_shrink_0()
            .px_4()
            .py_2p5()
            .gap_2()
            .items_center()
            .flex_wrap()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.28))
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child(format!("{count} selected")),
            )
            .child(div().flex_1())
            .when(can_pause, |el| {
                el.child(
                    Button::new("batch-pause")
                        .outline()
                        .small()
                        .icon(IconName::Minus)
                        .label("Pause")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.batch_pause_selected();
                            cx.notify();
                        })),
                )
            })
            .when(can_resume, |el| {
                el.child(
                    Button::new("batch-resume")
                        .outline()
                        .small()
                        .icon(IconName::Redo2)
                        .label("Resume")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.batch_resume_selected();
                            cx.notify();
                        })),
                )
            })
            .when(can_retry, |el| {
                el.child(
                    Button::new("batch-retry")
                        .outline()
                        .small()
                        .icon(IconName::Redo)
                        .label("Retry")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.batch_retry_selected();
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("batch-reveal")
                    .outline()
                    .small()
                    .icon(IconName::FolderOpen)
                    .label("Open folder")
                    .tooltip("Open containing folder(s)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.batch_reveal_selected(cx);
                    })),
            )
            .when(can_remove, |el| {
                el.child(
                    Button::new("batch-remove")
                        .outline()
                        .small()
                        .icon(IconName::Close)
                        .label("Remove…")
                        .tooltip("Remove from queue, keep files")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_remove_selected(window, cx);
                        })),
                )
            })
            .when(can_delete, |el| {
                el.child(
                    Button::new("batch-delete")
                        .danger()
                        .small()
                        .icon(IconName::Delete)
                        .label("Delete…")
                        .tooltip("Delete selected files from disk")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_delete_selected(window, cx);
                        })),
                )
            })
            .child(
                Button::new("batch-clear-selection")
                    .ghost()
                    .small()
                    .label("Clear selection")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_selection();
                        cx.notify();
                    })),
            )
    }

    pub(crate) fn selected_jobs(&self) -> Vec<&Job> {
        self.jobs
            .iter()
            .filter(|j| self.selected_ids.iter().any(|id| id == &j.id))
            .collect()
    }

    pub(crate) fn batch_pause_selected(&self) {
        for job in self.selected_jobs() {
            if matches!(
                job.state,
                JobState::Queued | JobState::Starting | JobState::Downloading
            ) {
                self.engine.send(EngineCommand::Pause(job.id.clone()));
            }
        }
    }

    pub(crate) fn batch_resume_selected(&self) {
        for job in self.selected_jobs() {
            if job.state == JobState::Paused {
                self.engine.send(EngineCommand::Resume(job.id.clone()));
            }
        }
    }

    fn batch_retry_selected(&self) {
        for job in self.selected_jobs() {
            if matches!(job.state, JobState::Failed | JobState::Canceled) {
                self.engine.send(EngineCommand::Retry(job.id.clone()));
            }
        }
    }

    fn batch_reveal_selected(&mut self, cx: &mut Context<Self>) {
        let mut parents: BTreeSet<PathBuf> = BTreeSet::new();
        for job in self.selected_jobs() {
            let path = if job.target_path.exists() {
                job.target_path.clone()
            } else {
                job.temp_path.clone()
            };
            if let Some(parent) = path.parent() {
                parents.insert(parent.to_path_buf());
            } else {
                parents.insert(path);
            }
        }

        if parents.is_empty() {
            self.show_toast("No folders to open.", cx);
            return;
        }

        let total = parents.len();
        let mut opened = 0usize;
        let mut last_err: Option<String> = None;
        for (i, dir) in parents.into_iter().enumerate() {
            if i >= BATCH_REVEAL_DIR_CAP {
                break;
            }
            match reveal_in_folder(&dir) {
                Ok(()) => opened += 1,
                Err(msg) => last_err = Some(msg),
            }
        }

        if opened == 0 {
            self.show_toast(
                last_err.unwrap_or_else(|| "Could not open folder.".into()),
                cx,
            );
        } else if total > BATCH_REVEAL_DIR_CAP {
            self.show_toast(format!("Opened {opened} of {total} folders (capped)."), cx);
        } else if total > 1 {
            self.show_toast(format!("Opened {opened} folders."), cx);
        }
    }

    pub(crate) fn render_filter_empty(
        &mut self,
        has_query: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let reduce_motion = self.settings.reduce_motion;
        let (title, hint): (SharedString, SharedString) = match self.filter {
            super::FilterKind::FileType(kind) if !has_query => {
                let title =
                    format!("No {} downloads yet", kind.label().to_ascii_lowercase()).into();
                let hint = if self.settings.organize_by_file_type {
                    let folder = self.settings.category_folders.name(kind);
                    format!(
                        "New {} files save to {}.",
                        kind.label().to_ascii_lowercase(),
                        self.settings
                            .download_directory
                            .join(folder)
                            .to_string_lossy()
                    )
                    .into()
                } else {
                    "Downloads of this type will show up here.".into()
                };
                (title, hint)
            }
            _ => (
                "No matching downloads".into(),
                "Try a different search or clear the filter.".into(),
            ),
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_8()
            .child(
                v_flex()
                    .gap_3()
                    .items_center()
                    .child(empty_state_badge(
                        IconName::Inbox,
                        theme.muted_foreground,
                        theme.secondary.opacity(0.45),
                        theme.border.opacity(0.35),
                        reduce_motion,
                    ))
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(hint),
                    )
                    .when(has_query, |el| {
                        el.child(
                            Button::new("clear-search")
                                .outline()
                                .small()
                                .label("Clear search")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.search_input.update(cx, |input, cx| {
                                        input.set_value("", window, cx);
                                    });
                                    cx.notify();
                                })),
                        )
                    }),
            )
    }

    pub(crate) fn render_empty(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();

        div()
            .id("queue-empty")
            .flex_1()
            .min_h_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .can_drop(|drag, _, _| drag.is::<ExternalPaths>())
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.handle_external_paths_drop(paths, cx);
            }))
            .child(
                Icon::empty()
                    .path("icons/empty-box.svg")
                    .with_size(px(96.))
                    .text_color(theme.muted_foreground.opacity(0.28)),
            )
    }
}

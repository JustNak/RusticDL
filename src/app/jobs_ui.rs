use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::Context;

use super::browser_capture;
use super::filter::resolve_visible_filter;
use super::DownloadApp;
use crate::download::{Job, JobState};
use crate::format::count_jobs;
use crate::notifications::{
    compose_balloon, filter_notify_edges, filter_pending_by_toggles, hard_os_eligible,
    in_app_summary_messages, session_notify_at_flush, soft_os_eligible, spawn_session_notify,
    terminal_edges, InAppToastKind, PendingOsTerminal, TerminalKind,
};
use crate::settings::OsNotifyMode;

impl DownloadApp {
    pub(crate) fn on_jobs_changed(&mut self, jobs: Arc<Vec<Job>>, cx: &mut Context<Self>) {
        if let Some(jobs) = note_jobs_changed(
            &mut self.latest_jobs,
            &mut self.pending_jobs,
            self.last_ui_update,
            jobs,
        ) {
            self.apply_jobs(jobs, cx);
        }
    }

    pub(crate) fn apply_jobs(&mut self, jobs: Arc<Vec<Job>>, cx: &mut Context<Self>) {
        let edges = terminal_edges(&self.jobs, &jobs);
        let notify_edges = filter_notify_edges(
            &edges,
            self.settings.notify_on_complete,
            self.settings.notify_on_fail,
        );

        if !self.window_hidden_to_tray && !notify_edges.is_empty() {
            for (kind, message) in
                in_app_summary_messages(&notify_edges, self.settings.os_notify_mode)
            {
                match kind {
                    InAppToastKind::Info => self.show_toast(message, cx),
                    InAppToastKind::Error => self.show_error_toast(message, cx),
                }
            }
        }

        if soft_os_eligible(self.settings.os_notify_mode) && !notify_edges.is_empty() {
            let pending: Vec<PendingOsTerminal> = notify_edges
                .iter()
                .map(PendingOsTerminal::from_edge)
                .collect();
            let now = Instant::now();
            if self.os_notify_buffer.enqueue(pending, now) {
                self.flush_os_notify(cx);
            }
        }

        self.prune_selection(&jobs);
        self.jobs = jobs;
        let (_, active, _, failed) = count_jobs(&self.jobs);
        self.filter = resolve_visible_filter(self.filter, active as usize, failed as usize);
        self.settings_return_filter = resolve_visible_filter(
            self.settings_return_filter,
            active as usize,
            failed as usize,
        );
        self.last_ui_update = Instant::now();
        self.ipc.update_jobs(Arc::clone(&self.jobs));
        self.sync_extension_settings_from_bridge(false);
        cx.notify();
    }

    /// Capture HUD poll is separate — Confirm / Progress must still open while SW_HIDE.
    pub(crate) fn should_skip_hidden_idle_tick(&self) -> bool {
        hidden_idle_tick_should_skip(
            self.window_hidden_to_tray,
            &self.jobs,
            &self.latest_jobs,
            self.pending_jobs.is_some(),
            !self.os_notify_buffer.pending.is_empty(),
        )
    }

    pub(crate) fn should_park_shell_tick(&self) -> bool {
        should_park_shell_tick(
            self.window_hidden_to_tray,
            &self.jobs,
            &self.latest_jobs,
            self.pending_jobs.is_some(),
            !self.os_notify_buffer.pending.is_empty(),
            !self.browser_watch_complete_ids.is_empty(),
            self.ipc.has_pending_ui_work(),
        )
    }

    pub(crate) fn run_shell_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let skip_apply = self.should_skip_hidden_idle_tick();
        if !skip_apply {
            if let Some(jobs) = self.pending_jobs.take() {
                self.apply_jobs(jobs, cx);
            }
            self.flush_os_notify_if_due(cx);
            self.flush_window_layout_if_due();
        }
        if browser_capture::should_poll_capture_huds(self.window_hidden_to_tray) {
            self.poll_browser_capture(cx);
        }
        self.poll_hidden_window_actions(cx);
        self.should_park_shell_tick()
    }

    pub(crate) fn flush_os_notify_if_due(&mut self, cx: &mut Context<Self>) {
        if self.os_notify_buffer.deadline_elapsed(Instant::now()) {
            self.flush_os_notify(cx);
        }
    }

    pub(crate) fn flush_os_notify(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let pending = self.os_notify_buffer.take_pending();
        if pending.is_empty() {
            return;
        }

        if !hard_os_eligible(self.settings.os_notify_mode, self.window_hidden_to_tray) {
            return;
        }

        let pending = filter_pending_by_toggles(
            pending,
            self.settings.notify_on_complete,
            self.settings.notify_on_fail,
        );
        if pending.is_empty() {
            return;
        }

        let Some(payload) = compose_balloon(&pending) else {
            return;
        };

        self.sync_tray_lifetime(cx);
        if let Some(tray) = self
            .system_tray
            .as_ref()
            .filter(|tray| tray.supports_balloons())
        {
            let context_id = self.balloon_contexts.allocate(&payload);
            tray.show_notification(&payload.title, &payload.body, payload.level, context_id);
            self.os_notify_buffer.after_flush(now);
        } else if session_notify_at_flush(self.settings.os_notify_mode, self.window_hidden_to_tray)
        {
            spawn_session_notify(&payload.title, &payload.body);
            self.os_notify_buffer.after_flush(now);
        } else {
            eprintln!("rusticdl: OS notification skipped (tray unavailable)");
            if self.settings.os_notify_mode == OsNotifyMode::Always && !self.window_hidden_to_tray {
                self.fallback_in_app_for_missed_os_complete(&pending, cx);
            }
        }
    }

    fn fallback_in_app_for_missed_os_complete(
        &mut self,
        pending: &[PendingOsTerminal],
        cx: &mut Context<Self>,
    ) {
        let completes: Vec<&PendingOsTerminal> = pending
            .iter()
            .filter(|p| p.kind == TerminalKind::Complete)
            .collect();
        if completes.is_empty() {
            return;
        }
        let message = if completes.len() == 1 {
            format!("Download complete: {}", completes[0].filename)
        } else {
            format!("{} downloads finished", completes.len())
        };
        self.show_toast(message, cx);
    }
}

pub(crate) const SHELL_TICK_INTERVAL: Duration = Duration::from_millis(80);
const JOBS_UI_THROTTLE: Duration = SHELL_TICK_INTERVAL;

fn job_needs_ui_tick(state: JobState) -> bool {
    matches!(
        state,
        JobState::Queued | JobState::Starting | JobState::Downloading
    )
}

fn hidden_idle_tick_should_skip(
    hidden: bool,
    jobs: &[Job],
    latest_jobs: &[Job],
    has_pending_jobs: bool,
    has_pending_os_notify: bool,
) -> bool {
    hidden
        && !has_pending_jobs
        && !has_pending_os_notify
        && !jobs.iter().any(|job| job_needs_ui_tick(job.state))
        && !latest_jobs.iter().any(|job| job_needs_ui_tick(job.state))
}

fn should_park_shell_tick(
    hidden: bool,
    jobs: &[Job],
    latest_jobs: &[Job],
    has_pending_jobs: bool,
    has_pending_os_notify: bool,
    has_capture_watch: bool,
    has_ipc_ui_work: bool,
) -> bool {
    hidden_idle_tick_should_skip(
        hidden,
        jobs,
        latest_jobs,
        has_pending_jobs,
        has_pending_os_notify,
    ) && !has_capture_watch
        && !has_ipc_ui_work
}

fn note_jobs_changed(
    latest_jobs: &mut Arc<Vec<Job>>,
    pending_jobs: &mut Option<Arc<Vec<Job>>>,
    last_ui_update: Instant,
    jobs: Arc<Vec<Job>>,
) -> Option<Arc<Vec<Job>>> {
    *latest_jobs = Arc::clone(&jobs);
    if last_ui_update.elapsed() < JOBS_UI_THROTTLE {
        *pending_jobs = Some(jobs);
        return None;
    }
    Some(jobs)
}

#[cfg(test)]
mod tests {
    use super::{hidden_idle_tick_should_skip, note_jobs_changed, should_park_shell_tick};
    use crate::download::{Job, JobState};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Instant;

    fn sample_job(id: &str, state: JobState) -> Job {
        let mut job = Job::new(
            "https://example.com/f.bin".into(),
            "f.bin".into(),
            PathBuf::from("C:\\dl\\f.bin"),
            PathBuf::from("C:\\dl\\f.bin.part"),
        );
        job.id = id.into();
        job.state = state;
        job
    }

    #[test]
    fn newer_jobs_changed_updates_latest_while_ui_stays_throttled() {
        let mut rendered_job = sample_job("a", JobState::Downloading);
        rendered_job.transfer_format_version = 0;
        let rendered = Arc::new(vec![rendered_job]);

        let mut latest = Arc::clone(&rendered);
        let mut pending = None;
        let last_ui_update = Instant::now();

        let mut incoming_job = sample_job("a", JobState::Downloading);
        incoming_job.transfer_format_version = 1;
        let incoming = Arc::new(vec![incoming_job]);

        assert!(
            note_jobs_changed(&mut latest, &mut pending, last_ui_update, incoming,).is_none(),
            "same-frame JobsChanged must stay throttled"
        );
        assert!(pending.is_some());
        assert_eq!(latest[0].transfer_format_version, 1);
        assert_eq!(rendered[0].transfer_format_version, 0);
    }

    #[test]
    fn hidden_idle_tick_skips_when_tray_hidden_and_queue_idle() {
        let completed = vec![sample_job("a", JobState::Completed)];
        let paused = vec![sample_job("a", JobState::Paused)];
        assert!(hidden_idle_tick_should_skip(
            true, &completed, &completed, false, false
        ));
        assert!(hidden_idle_tick_should_skip(
            true, &paused, &paused, false, false
        ));
        assert!(hidden_idle_tick_should_skip(true, &[], &[], false, false));
        assert!(super::super::browser_capture::should_poll_capture_huds(
            true
        ));
    }

    #[test]
    fn hidden_idle_tick_runs_when_visible_or_work_remains() {
        let queued = vec![sample_job("a", JobState::Queued)];
        let downloading = vec![sample_job("a", JobState::Downloading)];
        let completed = vec![sample_job("a", JobState::Completed)];
        assert!(!hidden_idle_tick_should_skip(
            false, &completed, &completed, false, false
        ));
        assert!(!hidden_idle_tick_should_skip(
            true, &queued, &queued, false, false
        ));
        assert!(!hidden_idle_tick_should_skip(
            true,
            &downloading,
            &downloading,
            false,
            false
        ));
        assert!(!hidden_idle_tick_should_skip(
            true, &completed, &completed, true, false
        ));
        assert!(!hidden_idle_tick_should_skip(
            true, &completed, &completed, false, true
        ));
        assert!(!hidden_idle_tick_should_skip(
            true, &completed, &queued, false, false
        ));
    }

    #[test]
    fn shell_tick_parks_only_when_tray_hidden_and_capture_is_idle() {
        let completed = vec![sample_job("a", JobState::Completed)];
        let downloading = vec![sample_job("a", JobState::Downloading)];
        assert!(should_park_shell_tick(
            true, &completed, &completed, false, false, false, false
        ));
        assert!(should_park_shell_tick(
            true,
            &[],
            &[],
            false,
            false,
            false,
            false
        ));
        assert!(!should_park_shell_tick(
            false, &completed, &completed, false, false, false, false
        ));
        assert!(!should_park_shell_tick(
            true,
            &downloading,
            &downloading,
            false,
            false,
            false,
            false
        ));
        assert!(!should_park_shell_tick(
            true, &completed, &completed, false, false, true, false
        ));
        assert!(!should_park_shell_tick(
            true, &completed, &completed, false, false, false, true
        ));
    }
}

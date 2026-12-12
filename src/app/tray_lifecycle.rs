use std::time::{Duration, Instant};

use gpui::{Context, Window};
use tokio::sync::oneshot;

use super::DownloadApp;
use crate::download::{open_path, EngineCommand};
use crate::hyprland;
#[cfg(target_os = "linux")]
use crate::linux_restore;
use crate::notifications::{spawn_session_notify, BalloonOutcome};
use crate::prompt_window::close_capture_window;
use crate::settings::OsNotifyMode;
use crate::tray::{
    hide_main_window, main_window_hwnd, show_main_window, show_main_window_hwnd, SystemTray,
    TrayEvent,
};

/// What closing the main window should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseAction {
    /// Flush and exit the process.
    Quit,
    /// Hide the window and keep running behind the tray icon.
    HideToTray,
    /// No tray to restore from: minimize (still reachable from the taskbar/dock)
    /// and keep running.
    Minimize,
    /// Hyprland without a tray host: still hide (special workspace) and keep
    /// running. Relaunch, the extension, and Ctrl+Q after restoring remain.
    HideWithoutTray,
}

/// Pick the close behaviour. Pure so the platform matrix is unit-tested.
///
/// With close-to-background on, the window hides behind a tray, hides to the
/// macOS Dock (reopened via Dock icon / menu / extension), moves to a Hyprland
/// special workspace even when no tray exists, or minimizes on other Linux
/// desktops that honour minimize. The setting off, and Windows without a tray,
/// quit.
pub(crate) fn decide_close_action(
    close_to_background: bool,
    tray_available: bool,
    linux: bool,
    hyprland: bool,
    macos: bool,
) -> CloseAction {
    if !close_to_background {
        CloseAction::Quit
    } else if tray_available || macos {
        CloseAction::HideToTray
    } else if linux && hyprland {
        CloseAction::HideWithoutTray
    } else if linux {
        CloseAction::Minimize
    } else {
        CloseAction::Quit
    }
}

/// How long a failed tray registration is remembered before trying again, so
/// desktops without a tray host are not probed on every close or notification.
pub(crate) const NO_TRAY_RETRY: Duration = Duration::from_secs(30);

/// Whether a (re)start of the tray should be attempted now.
pub(crate) fn should_attempt_tray_start(retry_after: Option<Instant>, now: Instant) -> bool {
    retry_after.is_none_or(|deadline| now >= deadline)
}

/// Quit chord: `Ctrl+Q` on Linux, `Cmd+Q` on macOS.
pub(crate) fn is_quit_chord(keystroke: &gpui::Keystroke) -> bool {
    is_quit_chord_for(
        keystroke,
        cfg!(target_os = "linux"),
        cfg!(target_os = "macos"),
    )
}

pub(crate) fn is_quit_chord_for(keystroke: &gpui::Keystroke, linux: bool, macos: bool) -> bool {
    let m = &keystroke.modifiers;
    if keystroke.key != "q" || m.alt || m.shift {
        return false;
    }
    if linux {
        m.control && !m.platform
    } else if macos {
        m.platform && !m.control
    } else {
        false
    }
}

/// Whether a tray icon should exist.
///
/// Linux (`notify-send`) and macOS (Notification Center) deliver OS
/// notifications without a tray icon, so only Windows forces a tray icon for
/// notification mode alone.
pub(crate) fn tray_wanted(
    close_to_tray: bool,
    window_hidden: bool,
    os_notify_mode: OsNotifyMode,
) -> bool {
    close_to_tray || window_hidden || (cfg!(windows) && os_notify_mode != OsNotifyMode::Off)
}

impl DownloadApp {
    pub(crate) fn handle_window_should_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.force_quit {
            self.flush_window_layout_now();
            return true;
        }
        if self.settings.close_to_tray {
            self.ensure_tray(cx);
        }

        let action = decide_close_action(
            self.settings.close_to_tray,
            self.tray_usable(),
            cfg!(target_os = "linux"),
            hyprland::is_hyprland(),
            cfg!(target_os = "macos"),
        );
        if action == CloseAction::Quit {
            self.force_quit_app(cx);
            return false;
        }

        self.flush_window_layout_now();
        self.remember_main_window(window);
        // A failed hide (stale compositor socket, no minimize support) leaves
        // the window on screen: do not record it as hidden or tell the user it
        // is gone.
        if hide_main_window(window, cx) {
            self.window_hidden_to_tray = true;
            // Reclaim Settings entities if the user hid straight from Settings.
            self.settings_form = None;
            crate::resume_window::sync_tray_hidden(true);
            self.close_capture_huds(cx);
            if action == CloseAction::HideWithoutTray {
                self.notify_hidden_without_tray();
            }
            crate::tray::trim_process_memory_for_background();
            // Follow-up trim once GPUI finishes processing the posted 1×1
            // swapchain shrink and entity GC, if still hidden in tray.
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let _ = this.update(cx, |app, _cx| {
                    if app.window_hidden_to_tray {
                        crate::tray::trim_process_memory_for_background();
                    }
                });
            })
            .detach();
        }
        cx.notify();
        false
    }

    /// A tray that exists *and* is currently displayed. A Linux SNI item whose
    /// watcher vanished is still `Some` but cannot restore a hidden window.
    fn tray_usable(&self) -> bool {
        self.system_tray.as_ref().is_some_and(|t| t.is_online())
    }

    /// One desktop notification per session so a trayless hide is not a
    /// silent disappearance. Best-effort: `notify-send` may be missing.
    fn notify_hidden_without_tray(&mut self) {
        if self.no_tray_hide_notified {
            return;
        }
        self.no_tray_hide_notified = true;
        spawn_session_notify(
            "RusticDL is still running",
            "No system tray was found. Downloads and the browser extension keep working. Launch RusticDL again to bring the window back.",
        );
    }

    fn remember_main_window(&mut self, window: &Window) {
        let hwnd = main_window_hwnd(window);
        if hwnd != 0 {
            self.main_hwnd = hwnd;
        }
        self.main_window = Some(window.window_handle());
    }

    pub(crate) fn close_capture_huds(&mut self, cx: &mut Context<Self>) {
        self.ipc.request_close_capture_windows();
        self.browser_watch_complete_ids.clear();
        for handle in self.capture_windows.drain(..) {
            close_capture_window(&handle, cx);
        }
    }

    fn ensure_tray(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.system_tray.is_some() || !should_attempt_tray_start(self.tray_retry_after, now) {
            return;
        }
        let (tray_tx, tray_rx) = async_channel::unbounded::<TrayEvent>();
        self.system_tray = SystemTray::start(tray_tx);
        if self.system_tray.is_none() {
            self.tray_retry_after = Some(now + NO_TRAY_RETRY);
            return;
        }
        self.tray_retry_after = None;
        cx.spawn(async move |this, cx| {
            while let Ok(event) = tray_rx.recv().await {
                let result = this.update(cx, |app, cx| app.handle_tray_event(event, cx));
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn stop_tray(&mut self) {
        self.system_tray = None;
    }

    fn stop_tray_nonblocking(&mut self) {
        if let Some(tray) = self.system_tray.take() {
            let _ = std::thread::Builder::new()
                .name("rusticdl-tray-shutdown".into())
                .spawn(move || drop(tray));
        }
    }

    /// Fully quit: flush state, tear down tray, and exit the app process loop.
    ///
    /// Must not wait on main-window `Render` — when hidden to tray the HWND
    /// often stops painting, so a deferred "pending exit" never runs.
    pub(crate) fn force_quit_app(&mut self, cx: &mut Context<Self>) {
        if self.force_quit {
            return;
        }
        self.force_quit = true;
        self.flush_window_layout_now();
        let (ack_tx, ack_rx) = oneshot::channel();
        self.engine.send(EngineCommand::Drain { ack: Some(ack_tx) });
        cx.spawn(async move |this, cx| {
            if ack_rx.await.is_err() {
                return;
            }
            let _ = this.update(cx, |app, cx| {
                app.stop_tray_nonblocking();
                cx.quit();
            });
        })
        .detach();
    }

    pub(crate) fn sync_tray_lifetime(&mut self, cx: &mut Context<Self>) {
        if tray_wanted(
            self.settings.close_to_tray,
            self.window_hidden_to_tray,
            self.settings.os_notify_mode,
        ) {
            self.ensure_tray(cx);
        } else {
            self.stop_tray();
        }
    }

    pub(crate) fn handle_tray_event(&mut self, event: TrayEvent, cx: &mut Context<Self>) {
        #[cfg(any(windows, target_os = "linux"))]
        {
            match event {
                TrayEvent::ShowWindow => {
                    self.restore_main_window_now(cx);
                    self.pending_tray_show = true;
                    cx.notify();
                }
                TrayEvent::Exit => {
                    self.force_quit_app(cx);
                }
                TrayEvent::BalloonUserClick { context_id } => {
                    self.restore_main_window_now(cx);
                    self.pending_tray_show = true;
                    self.pending_balloon_click = Some(context_id);
                    cx.notify();
                }
            }
            self.ipc.wake_ui();
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = cx;
            match event {}
        }
    }

    /// Restore the main window without waiting for a render: a hidden window
    /// often stops painting. Windows uses the cached HWND; Linux asks Hyprland
    /// to pull the window back and activates it through the stored GPUI handle.
    pub(crate) fn restore_main_window_now(&mut self, cx: &mut Context<Self>) {
        // Synchronous, before activation: GPUI draws a frame inside
        // windowDidBecomeKey: before any activation callback runs.
        #[cfg(target_os = "macos")]
        crate::mac_hidden_buffers::restore_now_cached();
        // show_hwnd samples iconic/zoomed and publishes tray intent before
        // ShowWindow. Doing that here first would mark a zoomed window normal
        // for a nested display change.
        if self.main_hwnd != 0 {
            show_main_window_hwnd(self.main_hwnd);
        }
        #[cfg(target_os = "macos")]
        let shown = {
            cx.activate(true);
            if let Some(handle) = self.main_window {
                cx.defer(move |cx| {
                    cx.activate(true);
                    let _ = handle.update(cx, |_, window, _| {
                        window.activate_window();
                    });
                });
                true
            } else {
                false
            }
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let shown = {
            let _ = cx;
            self.main_hwnd != 0
        };
        #[cfg(target_os = "linux")]
        let shown = {
            let moved = hyprland::show_main_windows();
            linux_restore::request_compositor_unminimize();
            if let Some(handle) = self.main_window {
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| {
                        linux_restore::activate_for_restore(window);
                    });
                });
            }
            // Wayland activate does not unminimize. A failed or non-Hyprland
            // show leaves the hidden flag set until the compositor activates.
            linux_restore::restore_clears_hidden_flag(moved, linux_restore::wayland_session())
        };
        if shown {
            self.window_hidden_to_tray = false;
            crate::resume_window::sync_tray_hidden(false);
        } else {
            crate::resume_window::sync_tray_hidden(self.window_hidden_to_tray);
        }
    }

    pub(crate) fn poll_hidden_window_actions(&mut self, cx: &mut Context<Self>) {
        if self.ipc.take_show_window_request() {
            self.restore_main_window_now(cx);
            self.pending_tray_show = true;
            cx.notify();
        }
    }

    pub(crate) fn apply_pending_tray_actions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hwnd = main_window_hwnd(window);
        if hwnd != 0 {
            self.main_hwnd = hwnd;
        }
        if self.pending_tray_show {
            self.pending_tray_show = false;
            if show_main_window(window, cx) {
                self.window_hidden_to_tray = false;
            } else {
                crate::resume_window::sync_tray_hidden(self.window_hidden_to_tray);
            }
        }
        // Same frame the tests drive: install once, rehide if a tray window
        // is visible, sample placement outside the resume gap, resync only
        // when the window is already normal.
        crate::resume_window::apply_wake_frame(self.main_hwnd, self.window_hidden_to_tray);
        if let Some(context_id) = self.pending_balloon_click.take() {
            self.handle_balloon_click(context_id, cx);
        }
    }

    fn handle_balloon_click(&mut self, context_id: u64, cx: &mut Context<Self>) {
        let Some(ctx) = self.balloon_contexts.lookup(context_id).cloned() else {
            return;
        };
        if ctx.kind != BalloonOutcome::SingleComplete {
            return;
        }
        let Some(path) = ctx.target_path else {
            return;
        };
        if let Err(msg) = open_path(&path) {
            self.show_error_toast(format!("Could not open file: {msg}"), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_to_background_off_always_quits() {
        for tray in [false, true] {
            for (linux, hypr, macos) in [
                (false, false, false),
                (false, false, true),
                (true, false, false),
                (true, true, false),
            ] {
                assert_eq!(
                    decide_close_action(false, tray, linux, hypr, macos),
                    CloseAction::Quit
                );
            }
        }
    }

    #[test]
    fn tray_present_hides_everywhere() {
        for (linux, hypr, macos) in [
            (false, false, false),
            (false, false, true),
            (true, false, false),
            (true, true, false),
        ] {
            assert_eq!(
                decide_close_action(true, true, linux, hypr, macos),
                CloseAction::HideToTray
            );
        }
    }

    #[test]
    fn linux_without_tray_minimizes_unless_hyprland() {
        assert_eq!(
            decide_close_action(true, false, true, false, false),
            CloseAction::Minimize
        );
    }

    #[test]
    fn hyprland_without_tray_hides_instead_of_quitting() {
        assert_eq!(
            decide_close_action(true, false, true, true, false),
            CloseAction::HideWithoutTray
        );
        assert_eq!(
            decide_close_action(false, false, true, true, false),
            CloseAction::Quit
        );
    }

    #[test]
    fn windows_without_tray_quits_and_macos_hides_to_dock() {
        assert_eq!(
            decide_close_action(true, false, false, false, false),
            CloseAction::Quit
        );
        assert_eq!(
            decide_close_action(true, false, false, false, true),
            CloseAction::HideToTray
        );
        assert_eq!(
            decide_close_action(false, false, false, false, true),
            CloseAction::Quit
        );
    }

    #[test]
    fn offline_tray_is_treated_like_no_tray() {
        // `tray_usable()` is false for a tray whose watcher disappeared, so
        // the decision must match the no-tray rows.
        assert_eq!(
            decide_close_action(true, false, true, true, false),
            CloseAction::HideWithoutTray
        );
        assert_eq!(
            decide_close_action(true, false, true, false, false),
            CloseAction::Minimize
        );
    }

    #[test]
    fn failed_tray_start_is_cached_until_deadline() {
        let now = Instant::now();
        assert!(should_attempt_tray_start(None, now));
        let deadline = now + NO_TRAY_RETRY;
        assert!(!should_attempt_tray_start(Some(deadline), now));
        assert!(!should_attempt_tray_start(
            Some(deadline),
            deadline - Duration::from_millis(1)
        ));
        assert!(should_attempt_tray_start(Some(deadline), deadline));
    }

    #[test]
    fn quit_chord_matches_platform_convention() {
        let parse = |s: &str| gpui::Keystroke::parse(s).expect("keystroke");
        assert!(is_quit_chord_for(&parse("ctrl-q"), true, false));
        assert!(!is_quit_chord_for(&parse("cmd-q"), true, false));
        assert!(is_quit_chord_for(&parse("cmd-q"), false, true));
        assert!(!is_quit_chord_for(&parse("ctrl-q"), false, true));
        assert!(!is_quit_chord_for(&parse("ctrl-q"), false, false));
        assert!(!is_quit_chord_for(&parse("cmd-q"), false, false));
        assert_eq!(is_quit_chord(&parse("ctrl-q")), cfg!(target_os = "linux"));
        assert_eq!(is_quit_chord(&parse("cmd-q")), cfg!(target_os = "macos"));
        assert!(!is_quit_chord(&parse("q")));
        assert!(!is_quit_chord(&parse("ctrl-shift-q")));
        assert!(!is_quit_chord(&parse("cmd-shift-q")));
        assert!(!is_quit_chord(&parse("ctrl-w")));
    }

    #[test]
    fn tray_wanted_follows_close_setting_and_hidden_state() {
        assert!(tray_wanted(true, false, OsNotifyMode::Off));
        assert!(tray_wanted(false, true, OsNotifyMode::Off));
        assert!(!tray_wanted(false, false, OsNotifyMode::Off));
    }

    #[test]
    fn notify_mode_only_forces_tray_on_windows() {
        assert_eq!(
            tray_wanted(false, false, OsNotifyMode::Always),
            cfg!(windows)
        );
    }
}

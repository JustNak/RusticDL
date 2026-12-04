//! Sleep/wake placement for the main window.
//!
//! On wake Windows re-enumerates monitors and sends `WM_DISPLAYCHANGE`.
//! GPUI 0.2.2 `handle_display_change_msg`
//! (`gpui-0.2.2/src/platform/windows/events.rs:843`) calls
//! `ShowWindow(SW_SHOWNORMAL)` when the cached monitor is missing from
//! `EnumDisplayMonitors`. That call clears `SW_HIDE` (tray flash), restores a
//! minimized window, and unmaximizes a zoomed one.
//!
//! The subclass sits in front of GPUI. While the last frame's placement was
//! tray-hidden, minimized, or maximized, `WM_DISPLAYCHANGE` is not forwarded,
//! so that `ShowWindow` never runs. A normal open window is forwarded: GPUI
//! can refresh its monitor, and `SW_SHOWNORMAL` leaves a restored visible
//! window where it was. There is no resume latch. User show/hide updates the
//! tray flag immediately.
//!
//! Skipping the handler drops the only `state.display` refresh GPUI performs
//! when the cached `HMONITOR` is gone (`events.rs:835-852`, assignment at
//! `events.rs:852`). `WM_MOVE` (`events.rs:120-144`) rewrites `state.display`
//! only when the window center leaves the cached bounds, and it does nothing
//! when `MonitorFromWindow` is invalid (`events.rs:139-140`). Those are the
//! only two assignments. A skip sets `display_stale`. The replay is another
//! `WM_DISPLAYCHANGE`, which runs `ShowWindow(SW_SHOWNORMAL)` (`events.rs:843`)
//! and would unmaximize or unminimize, so it waits until the window is
//! already visible, not iconic, and not zoomed. At that show, a rect that
//! intersects no live monitor is moved onto the nearest work area first.
//!
//! GPUI stops requesting frames while the window is minimized
//! (`events.rs:175-177`), so a frame-only sample never sees that minimize.
//! The subclass records `WM_SIZE` (`SIZE_MINIMIZED` / `SIZE_MAXIMIZED` /
//! `SIZE_RESTORED`) itself, and reads `IsIconic` / `IsZoomed` /
//! `IsWindowVisible` again at the display-change decision once the resume
//! gap is closed. The gap opens on suspend, or on a resume that is not
//! part of a suspend already in progress. A suspend with no resume expires
//! on an unbiased clock (`QueryUnbiasedInterruptTime`), which does not
//! count sleep, so a lost resume cannot hold the gap open. Once a resume
//! arrives, the fallback deadline is [`RESUME_GAP_TIMEOUT`], armed once
//! from `Instant` (QPC). QPC keeps running through sleep, so that 30s
//! starts at the resume, not at suspend, and a later resume of the same
//! suspend does not move it. A display change or a user command closes
//! the gap sooner. A later resume of the same suspend does not open it
//! again. A resume with no suspend behind it, after the previous gap has
//! closed, starts a new wake. Size messages inside the gap are Windows
//! moving the window. A
//! repair (`SW_MINIMIZE` / `SW_MAXIMIZE` / `SW_RESTORE`) runs only on the
//! display change that closes a gap which is still open. Every close
//! (timeout, display change, user command) clears those OS-change flags,
//! and once the gap is closed the live `IsIconic` / `IsZoomed` sample wins.
//! `SW_RESTORE` clamps `rcNormalPosition` onto a work area first.

// Win32 ids and the message handler run from the Windows hook and from tests.
// Linux release builds still link tray-flag sync and the frame sampler.
#![cfg_attr(not(any(windows, test)), allow(dead_code))]

use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

/// `WM_DISPLAYCHANGE`.
pub const WM_DISPLAYCHANGE: u32 = 0x007E;
/// `WM_POWERBROADCAST`.
pub const WM_POWERBROADCAST: u32 = 0x0218;
/// `WM_ACTIVATEAPP`.
pub const WM_ACTIVATEAPP: u32 = 0x001C;
/// `WM_USER + 7`, matching gpui 0.2.2 `WM_GPUI_GPU_DEVICE_LOST`.
pub const WM_GPUI_GPU_DEVICE_LOST: u32 = 0x0400 + 7;
/// `PBT_APMRESUMESUSPEND` (user is present again).
pub const PBT_APMRESUMESUSPEND: usize = 0x0007;
/// `PBT_APMRESUMEAUTOMATIC` (system resumed; sent first).
pub const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
/// `PBT_APMSUSPEND` (system is suspending). Placement freezes here.
pub const PBT_APMSUSPEND: usize = 0x0004;
/// `PBT_APMRESUMECRITICAL` (resume after a critical suspend). Same gap rules
/// as the other resume broadcasts.
pub const PBT_APMRESUMECRITICAL: usize = 0x0006;
/// `WM_SYSCOMMAND`.
pub const WM_SYSCOMMAND: u32 = 0x0112;
/// `WM_SETTINGCHANGE`. GPUI updates theme and frame insets
/// (`events.rs:1106`); it does not call `ShowWindow`.
pub const WM_SETTINGCHANGE: u32 = 0x001A;
/// Low bits of `WM_SYSCOMMAND` wParam are reserved by Windows.
pub const SC_COMMAND_MASK: usize = 0xFFF0;
/// `SC_MINIMIZE`.
pub const SC_MINIMIZE: usize = 0xF020;
/// `SC_MAXIMIZE`.
pub const SC_MAXIMIZE: usize = 0xF030;
/// `SC_RESTORE`.
pub const SC_RESTORE: usize = 0xF120;
/// `SC_CLOSE` (Alt+F4 and the system menu). Same user-intent close as the
/// other `SC_*` placement commands.
pub const SC_CLOSE: usize = 0xF060;
/// Resume broadcasts that still belong to one suspend: automatic, then
/// user-present, then critical. A later resume had no suspend of its own
/// and starts a wake. `WM_SIZE` does not spend or refill this budget.
pub const SAME_WAKE_RESUME_BUDGET: u8 = 3;
/// Fallback cap after the first resume, when no display change and no user
/// command arrives. Sleep between suspend and that resume does not count:
/// the deadline is armed at the resume, not at suspend, because
/// [`std::time::Instant`] tracks QPC and QPC includes time asleep.
pub const RESUME_GAP_TIMEOUT_MS: u64 = 30_000;
/// [`RESUME_GAP_TIMEOUT_MS`] as a [`std::time::Duration`].
#[cfg(windows)]
pub const RESUME_GAP_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(RESUME_GAP_TIMEOUT_MS);
/// A window with less than this much of itself on a monitor, or whose title
/// bar misses every work area, is off-screen.
pub const MIN_VISIBLE_ON_MONITOR_PX: i32 = 32;
/// `WM_SIZE`.
pub const WM_SIZE: u32 = 0x0005;
/// `WM_WINDOWPOSCHANGED`.
#[cfg(windows)]
pub const WM_WINDOWPOSCHANGED: u32 = 0x0047;
/// `WM_NCDESTROY`.
#[cfg(windows)]
pub const WM_NCDESTROY: u32 = 0x0082;
/// `SIZE_RESTORED`.
pub const SIZE_RESTORED: usize = 0;
/// `SIZE_MINIMIZED`.
pub const SIZE_MINIMIZED: usize = 1;
/// `SIZE_MAXIMIZED`.
pub const SIZE_MAXIMIZED: usize = 2;

/// What the tray render pass should do to the main HWND.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderTrayDecision {
    /// Call `reassert_tray_hide` because the HWND is visible while tray-hidden.
    Rehide,
    /// Do not change visibility.
    NoChange,
}

/// Whether GPUI's display-change handler is allowed to run.
///
/// `SkipShow` does not call the previous window procedure, so GPUI never
/// reaches `ShowWindow(SW_SHOWNORMAL)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuiDisplayChange {
    SkipShow,
    Forward,
}

/// Placement remembered from the last frame, plus the wake trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeState {
    pub hidden_to_tray: bool,
    pub iconic: bool,
    pub zoomed: bool,
    pub visible: bool,
    pub gpui_show_calls: u32,
    /// GPUI's cached monitor was not refreshed because the display-change
    /// handler was skipped. Cleared only when that handler is forwarded.
    pub display_stale: bool,
    /// Suspend through the first post-resume display change, a user command,
    /// or [`RESUME_GAP_TIMEOUT`] after the first resume. Size messages in
    /// this window are the OS re-enumerating monitors, not the user.
    pub resume_gap: bool,
    /// Monotonic deadline for the fallback cap. `None` while a suspend gap
    /// is waiting for its first resume, so time asleep cannot expire it.
    /// Armed once: a second resume of the same suspend does not move it.
    pub gap_deadline_ms: Option<u64>,
    /// Awake-time deadline for a suspend that has not resumed yet.
    /// `QueryUnbiasedInterruptTime` does not count sleep. `None` on a
    /// resume-opened gap, which uses `gap_deadline_ms` only.
    pub unbiased_deadline_ms: Option<u64>,
    /// Resume broadcasts still belonging to the suspend that opened this
    /// cycle. `WM_SIZE` does not change it, so a user command's size message
    /// cannot block the next resume from starting a wake.
    pub same_wake_resumes_left: u8,
    /// Wake cycle. Suspend starts a new one. A resume with no suspend behind
    /// it starts one too. `0` means no wake yet.
    pub wake_cycle: u64,
    /// Cycle whose gap a display change, the timeout, or a user command
    /// already closed. A resume broadcast does not reopen that cycle.
    pub gap_closed_cycle: u64,
    /// `WM_SIZE`/`SIZE_RESTORED` while iconic, during the gap.
    pub os_restored_iconic: bool,
    /// `WM_SIZE` cleared zoom during the gap.
    pub os_cleared_zoom: bool,
    /// `WM_SIZE`/`SIZE_MINIMIZED` of a normal window during the gap.
    pub os_minimized_normal: bool,
    /// Why the gap is open, or why it last closed.
    pub gap_reason: &'static str,
    pub rect: (i32, i32, i32, i32),
    /// Wake tokens. Empty in release builds: [`push_token`] records only when
    /// tests or debug assertions are on, so a release process does not keep
    /// the 64-entry log.
    #[cfg(any(test, debug_assertions))]
    pub trace: Vec<String>,
}

impl ResumeState {
    const fn fresh() -> Self {
        Self {
            hidden_to_tray: false,
            iconic: false,
            zoomed: false,
            visible: true,
            gpui_show_calls: 0,
            display_stale: false,
            resume_gap: false,
            gap_deadline_ms: None,
            unbiased_deadline_ms: None,
            same_wake_resumes_left: 0,
            wake_cycle: 0,
            gap_closed_cycle: 0,
            os_restored_iconic: false,
            os_cleared_zoom: false,
            os_minimized_normal: false,
            gap_reason: "none",
            rect: (0, 0, 0, 0),
            #[cfg(any(test, debug_assertions))]
            trace: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn tray_hidden() -> Self {
        let mut state = Self::shown();
        state.hidden_to_tray = true;
        state.visible = false;
        state
    }

    #[cfg(test)]
    fn shown() -> Self {
        let mut state = Self::fresh();
        state.rect = (40, 40, 360, 240);
        state
    }

    #[cfg(test)]
    fn maximized() -> Self {
        let mut state = Self::shown();
        // Same transition the hook records from WM_SIZE / SIZE_MAXIMIZED.
        note_size(state.as_mut_parts(), SIZE_MAXIMIZED);
        state.rect = (0, 0, 1920, 1080);
        state
    }
}

/// Fields [`note_size`] updates. Keeps the size transition on one path.
struct SizeTarget<'a> {
    hidden_to_tray: &'a bool,
    resume_gap: &'a bool,
    iconic: &'a mut bool,
    zoomed: &'a mut bool,
    visible: &'a mut bool,
}

impl ResumeState {
    fn as_mut_parts(&mut self) -> SizeTarget<'_> {
        SizeTarget {
            hidden_to_tray: &self.hidden_to_tray,
            resume_gap: &self.resume_gap,
            iconic: &mut self.iconic,
            zoomed: &mut self.zoomed,
            visible: &mut self.visible,
        }
    }
}

fn push_token(state: &mut ResumeState, token: &str) {
    #[cfg(any(test, debug_assertions))]
    {
        if state.trace.last().map(String::as_str) == Some(token) {
            return;
        }
        if state.trace.len() >= 64 {
            state.trace.remove(0);
        }
        state.trace.push(token.to_string());
    }
    #[cfg(not(any(test, debug_assertions)))]
    {
        let _ = (state, token);
    }
}

fn monotonic_ms() -> u64 {
    #[cfg(test)]
    if let Some(ms) = TEST_CLOCK.with(|cell| cell.get()) {
        return ms;
    }
    MONO_BASE.get_or_init(Instant::now).elapsed().as_millis() as u64
}

static MONO_BASE: OnceLock<Instant> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static TEST_CLOCK: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    static TEST_UNBIASED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Test clock for [`RESUME_GAP_TIMEOUT`]. `None` uses [`Instant`].
#[cfg(test)]
pub fn set_test_monotonic_ms(ms: Option<u64>) {
    TEST_CLOCK.with(|cell| cell.set(ms));
}

/// Awake-time test clock. `None` uses `QueryUnbiasedInterruptTime` on
/// Windows and stays at 0 elsewhere. It does not follow [`monotonic_ms`],
/// so a test can advance sleep without consuming the suspend deadline.
#[cfg(test)]
pub fn set_test_unbiased_ms(ms: Option<u64>) {
    TEST_UNBIASED.with(|cell| cell.set(ms));
}

/// Milliseconds the machine has been awake. Sleep does not move this.
fn unbiased_ms() -> u64 {
    #[cfg(test)]
    if let Some(ms) = TEST_UNBIASED.with(|cell| cell.get()) {
        return ms;
    }
    #[cfg(windows)]
    {
        return query_unbiased_ms();
    }
    #[cfg(not(windows))]
    {
        // Not the QPC clock. Sleep tests advance that one by hours and
        // must leave a not-yet-resumed suspend gap open.
        0
    }
}

#[cfg(windows)]
fn query_unbiased_ms() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryUnbiasedInterruptTime(unbiased_time: *mut u64) -> i32;
    }
    let mut ticks_100ns = 0u64;
    // SAFETY: `ticks_100ns` is a live out-pointer. A failed call leaves it 0.
    let ok = unsafe { QueryUnbiasedInterruptTime(&mut ticks_100ns) };
    if ok == 0 {
        return 0;
    }
    ticks_100ns / 10_000
}

fn expire_resume_gap(state: &mut ResumeState) {
    if !state.resume_gap {
        return;
    }
    // A resume already armed the QPC deadline. That is the 30s cap, and it
    // is the only one: the unbiased deadline must not close a resumed gap.
    if let Some(deadline) = state.gap_deadline_ms {
        if monotonic_ms() >= deadline {
            close_resume_gap(state, "timeout");
        }
        return;
    }
    // Suspend with no resume. QPC counts the whole sleep, so this deadline
    // is awake time only. A lost resume cannot leave the gap open forever.
    if let Some(deadline) = state.unbiased_deadline_ms {
        if unbiased_ms() >= deadline {
            close_resume_gap(state, "timeout");
        }
    }
}

fn arm_resume_deadline(state: &mut ResumeState) {
    // Once per wake. A second resume must not push the 30s cap out.
    if state.gap_deadline_ms.is_some() {
        return;
    }
    state.gap_deadline_ms = Some(monotonic_ms().saturating_add(RESUME_GAP_TIMEOUT_MS));
    push_token(state, "deadline-from-resume");
}

fn open_resume_gap(state: &mut ResumeState, reason: &'static str, arm_deadline: bool) {
    state.resume_gap = true;
    state.gap_deadline_ms = None;
    state.unbiased_deadline_ms = None;
    if arm_deadline {
        arm_resume_deadline(state);
    }
    state.os_restored_iconic = false;
    state.os_cleared_zoom = false;
    state.os_minimized_normal = false;
    state.gap_reason = reason;
    push_token(state, "placement-frozen");
}

fn close_resume_gap(state: &mut ResumeState, reason: &'static str) {
    state.resume_gap = false;
    state.gap_deadline_ms = None;
    state.unbiased_deadline_ms = None;
    state.gap_reason = reason;
    if state.wake_cycle != 0 {
        state.gap_closed_cycle = state.wake_cycle;
    }
    // Timeout, display change, and a user command all drop the OS-change
    // flags. A later WM_DISPLAYCHANGE must not repair from a flag left
    // behind by a gap that already closed.
    state.os_restored_iconic = false;
    state.os_cleared_zoom = false;
    state.os_minimized_normal = false;
}

fn begin_suspend(state: &mut ResumeState) {
    state.wake_cycle = state.wake_cycle.saturating_add(1);
    state.same_wake_resumes_left = SAME_WAKE_RESUME_BUDGET;
    open_resume_gap(state, "suspend", false);
    // After `open_resume_gap`, which clears this. Awake time only.
    state.unbiased_deadline_ms = Some(unbiased_ms().saturating_add(RESUME_GAP_TIMEOUT_MS));
}

fn note_resume_broadcast(state: &mut ResumeState) {
    if state.same_wake_resumes_left > 0 {
        state.same_wake_resumes_left -= 1;
        if state.resume_gap {
            arm_resume_deadline(state);
        } else if state.gap_closed_cycle == state.wake_cycle {
            push_token(state, "gap-stays-closed");
        }
        return;
    }
    if state.resume_gap {
        arm_resume_deadline(state);
        return;
    }
    // No suspend for this resume, and the previous gap is already closed.
    // That is its own wake (a second PBT_APMRESUMECRITICAL, for example).
    // An SC_* and its WM_SIZE do not refill same_wake_resumes_left.
    state.wake_cycle = state.wake_cycle.saturating_add(1);
    open_resume_gap(state, "resume", true);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PlacementRepair {
    None,
    Minimize,
    Maximize,
    Restore,
}

impl PlacementRepair {
    fn action(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimize => "sw_minimize",
            Self::Maximize => "sw_maximize",
            Self::Restore => "sw_restore",
        }
    }
}

/// ShowWindow repair for a gap that is still open. A closed gap, including
/// one a timeout just closed, does not repair: the live placement wins.
fn placement_repair(state: &ResumeState) -> PlacementRepair {
    if !state.resume_gap || state.hidden_to_tray {
        return PlacementRepair::None;
    }
    if state.os_restored_iconic && state.iconic {
        PlacementRepair::Minimize
    } else if state.os_cleared_zoom && state.zoomed {
        PlacementRepair::Maximize
    } else if state.os_minimized_normal && !state.iconic && !state.zoomed {
        PlacementRepair::Restore
    } else {
        PlacementRepair::None
    }
}

fn observe_os_size(state: &mut ResumeState, kind: usize) {
    if !state.resume_gap || state.hidden_to_tray {
        return;
    }
    if kind == SIZE_RESTORED && state.iconic {
        state.os_restored_iconic = true;
        push_token(state, "os-restored-during-gap");
    } else if state.zoomed && (kind == SIZE_RESTORED || kind == SIZE_MINIMIZED) {
        state.os_cleared_zoom = true;
        push_token(state, "os-cleared-zoom-during-gap");
    } else if kind == SIZE_MINIMIZED && !state.iconic && !state.zoomed {
        state.os_minimized_normal = true;
        push_token(state, "os-minimized-during-gap");
    }
}

/// Apply one `WM_SIZE` kind. No-op while tray-hidden or inside the resume gap,
/// so an OS minimize between suspend and the first display change cannot
/// replace the user's placement.
fn note_size(target: SizeTarget<'_>, kind: usize) {
    if *target.hidden_to_tray || *target.resume_gap {
        return;
    }
    match kind {
        SIZE_MINIMIZED => {
            *target.iconic = true;
            *target.zoomed = false;
            *target.visible = true;
        }
        SIZE_MAXIMIZED => {
            *target.iconic = false;
            *target.zoomed = true;
            *target.visible = true;
        }
        SIZE_RESTORED => {
            *target.iconic = false;
            *target.zoomed = false;
            *target.visible = true;
        }
        _ => {}
    }
}

/// `SkipShow` unless the window was a normal restored window on the last frame.
pub fn gpui_display_change_action(state: &ResumeState) -> GpuiDisplayChange {
    if state.hidden_to_tray || state.iconic || state.zoomed {
        GpuiDisplayChange::SkipShow
    } else {
        GpuiDisplayChange::Forward
    }
}

/// Record one Win32 message. The monitor is assumed live, which is what the
/// model tests simulate. The hook passes the real check to
/// [`handle_lifecycle_message_ex`].
pub fn handle_lifecycle_message(state: &mut ResumeState, msg: u32, wparam: usize) {
    handle_lifecycle_message_ex(state, msg, wparam, true);
}

/// `forward_ok` is false when the window's monitor is missing from
/// `EnumDisplayMonitors` or a gap repair is about to run `ShowWindow` itself.
/// A forward then keeps `display_stale` set and does not count a GPUI show,
/// so a later replay is not lost if GPUI would bail in `new_with_handle`.
pub fn handle_lifecycle_message_ex(
    state: &mut ResumeState,
    msg: u32,
    wparam: usize,
    forward_ok: bool,
) {
    expire_resume_gap(state);
    match (msg, wparam) {
        (WM_POWERBROADCAST, PBT_APMSUSPEND) => {
            begin_suspend(state);
            push_token(state, "WM_POWERBROADCAST PBT_APMSUSPEND");
        }
        (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC) => {
            note_resume_broadcast(state);
            push_token(state, "WM_POWERBROADCAST PBT_APMRESUMEAUTOMATIC");
        }
        (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND) => {
            note_resume_broadcast(state);
            push_token(state, "WM_POWERBROADCAST PBT_APMRESUMESUSPEND");
        }
        (WM_POWERBROADCAST, PBT_APMRESUMECRITICAL) => {
            note_resume_broadcast(state);
            push_token(state, "WM_POWERBROADCAST PBT_APMRESUMECRITICAL");
        }
        (WM_POWERBROADCAST, other) => {
            push_token(state, &format!("WM_POWERBROADCAST {other:#06x}"));
        }
        (WM_SIZE, kind) => {
            observe_os_size(state, kind);
            let frozen = state.hidden_to_tray || state.resume_gap;
            note_size(state.as_mut_parts(), kind);
            if frozen {
                push_token(state, "placement-frozen");
            } else if kind == SIZE_MINIMIZED {
                push_token(state, "size-minimized");
            } else if kind == SIZE_MAXIMIZED {
                push_token(state, "size-maximized");
            } else if kind == SIZE_RESTORED {
                push_token(state, "size-restored");
            }
        }
        (WM_SYSCOMMAND, wparam) => {
            let cmd = wparam & SC_COMMAND_MASK;
            if cmd == SC_MINIMIZE || cmd == SC_RESTORE || cmd == SC_MAXIMIZE || cmd == SC_CLOSE {
                close_resume_gap(state, "user");
                push_token(state, "user-command");
            }
        }
        (WM_SETTINGCHANGE, _) => {
            // events.rs:1106 updates theme and non-client insets. It does not
            // show, hide, minimize, or move the placement we recorded.
            push_token(state, "WM_SETTINGCHANGE");
        }
        (WM_ACTIVATEAPP, active) => {
            push_token(state, &format!("WM_ACTIVATEAPP {active}"));
        }
        (WM_GPUI_GPU_DEVICE_LOST, _) => {
            push_token(state, "WM_GPUI_GPU_DEVICE_LOST");
        }
        (WM_DISPLAYCHANGE, _) => {
            push_token(state, "WM_DISPLAYCHANGE");
            let action = gpui_display_change_action(state);
            // The freeze covers messages before this one. Later user input,
            // including a restore, is the user's again. This also marks the
            // wake cycle closed so a following resume does not reopen it.
            close_resume_gap(state, "display-change");
            match action {
                GpuiDisplayChange::SkipShow => {
                    // events.rs:852 does not run, so the cached HMONITOR is stale.
                    state.display_stale = true;
                    push_token(state, "skip-gpui-sw-shownormal");
                    push_token(state, "display-stale");
                    push_token(
                        state,
                        if state.visible {
                            "visible=true"
                        } else {
                            "visible=false"
                        },
                    );
                }
                GpuiDisplayChange::Forward => {
                    if forward_ok {
                        // Cleared only when the caller has a live enumerated
                        // monitor. The hook re-checks after DefSubclassProc.
                        state.display_stale = false;
                        push_token(state, "forward-gpui-display-change");
                        push_token(state, "gpui-sw-shownormal");
                        state.gpui_show_calls = state.gpui_show_calls.saturating_add(1);
                        state.visible = true;
                        push_token(state, "visible=true");
                    } else {
                        state.display_stale = true;
                        push_token(state, "display-deferred-monitor");
                    }
                }
            }
        }
        _ => {}
    }
}

/// Messages for one simulated wake, in the order Windows delivers them.
#[cfg(test)]
pub fn simulated_wake_messages() -> [(u32, usize); 6] {
    [
        (WM_POWERBROADCAST, PBT_APMSUSPEND),
        (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
        (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND),
        (WM_DISPLAYCHANGE, 32),
        (WM_GPUI_GPU_DEVICE_LOST, 0),
        (WM_ACTIVATEAPP, 1),
    ]
}

/// Frame policy. A tray-hidden window that is already hidden stays hidden.
/// Rehide is only the safety net for a show this module did not perform.
pub fn render_decision_from_state(
    state: &mut ResumeState,
    app_hidden_to_tray: bool,
) -> RenderTrayDecision {
    if app_hidden_to_tray && state.visible {
        state.visible = false;
        state.hidden_to_tray = true;
        push_token(state, "reassert_tray_hide");
        push_token(state, "visible=false");
        return RenderTrayDecision::Rehide;
    }
    if app_hidden_to_tray {
        push_token(state, "frame-still-hidden");
    } else {
        push_token(state, "frame-nochange");
    }
    RenderTrayDecision::NoChange
}

fn shared() -> MutexGuard<'static, ResumeState> {
    static STATE: Mutex<ResumeState> = Mutex::new(ResumeState::fresh());
    STATE.lock().unwrap_or_else(|err| err.into_inner())
}

#[cfg(test)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn lock_wake_tests() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

#[cfg(test)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn shared_is_tray_hidden() -> bool {
    shared().hidden_to_tray
}

#[cfg(test)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn reset_wake_state_shown() {
    let mut state = shared();
    *state = ResumeState::shown();
}

/// Tray intent for the hook. Hide clears iconic/zoomed so a later show is a
/// normal open window. Show does not invent a minimized or maximized state.
pub fn sync_tray_hidden(hidden: bool) {
    let mut state = shared();
    state.hidden_to_tray = hidden;
    if hidden {
        state.iconic = false;
        state.zoomed = false;
        state.visible = false;
    } else {
        state.visible = true;
    }
}

/// Replay of `WM_DISPLAYCHANGE` is legal only for a window that is already
/// visible and restored. GPUI has no write to `state.display` that avoids
/// `ShowWindow(SW_SHOWNORMAL)` once the cached monitor is disconnected
/// (`events.rs:843` and `events.rs:852`). `WM_MOVE` (`events.rs:132-144`)
/// does not cover a window whose center is still inside the stale bounds,
/// and it bails out when the monitor handle is invalid (`events.rs:139-140`).
/// A zoomed or iconic window therefore keeps the bit until it is normal.
pub fn display_resync_ready(state: &ResumeState) -> bool {
    state.display_stale && state.visible && !state.hidden_to_tray && !state.iconic && !state.zoomed
}

/// Issue one GPUI display resync, or record that the window is not eligible.
/// The resync is a forwarded `WM_DISPLAYCHANGE` (see [`display_resync_ready`]).
/// Tests call this; the window path sends the same message from
/// [`replay_stale_display_if_normal`].
#[cfg(test)]
pub fn take_display_resync(state: &mut ResumeState) -> bool {
    if !display_resync_ready(state) {
        push_token(state, "resync-deferred");
        return false;
    }
    push_token(state, "resync-gpui-display");
    handle_lifecycle_message(state, WM_DISPLAYCHANGE, 32);
    true
}

/// Move `rect` onto `work` (left, top, right, bottom), keeping the size when
/// it fits and shrinking it so the window lies inside the work area.
pub fn clamp_rect_to_work_area(
    rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let (left, top, right, bottom) = rect;
    let (work_left, work_top, work_right, work_bottom) = work;
    let mut width = right.saturating_sub(left).max(1);
    let mut height = bottom.saturating_sub(top).max(1);
    let work_width = work_right.saturating_sub(work_left).max(1);
    let work_height = work_bottom.saturating_sub(work_top).max(1);
    if width > work_width {
        width = work_width;
    }
    if height > work_height {
        height = work_height;
    }
    let mut x = left;
    let mut y = top;
    if x < work_left {
        x = work_left;
    }
    if y < work_top {
        y = work_top;
    }
    if x.saturating_add(width) > work_right {
        x = work_right.saturating_sub(width);
    }
    if y.saturating_add(height) > work_bottom {
        y = work_bottom.saturating_sub(height);
    }
    (x, y, x.saturating_add(width), y.saturating_add(height))
}

/// Remember iconic/zoomed from the live HWND.
///
/// A redraw during the resume gap does not replace the placement `WM_SIZE`
/// recorded before suspend. GPUI does not redraw a minimized window
/// (`events.rs:175-177`), so the hook's size messages are what keep `iconic`
/// current; this sample still runs for windows that are painting.
pub fn remember_live_placement(hwnd: isize, tray_hidden: bool) {
    let mut state = shared();
    let gap = state.resume_gap;
    state.hidden_to_tray = tray_hidden;
    if tray_hidden {
        state.iconic = false;
        state.zoomed = false;
        state.visible = false;
        return;
    }
    if gap {
        return;
    }
    state.visible = true;
    #[cfg(windows)]
    if hwnd != 0 {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsZoomed};

        let handle = HWND(hwnd as *mut core::ffi::c_void);
        // SAFETY: `handle` is the caller's window. These queries do not send
        // messages that re-enter the wake hook.
        let iconic = unsafe { IsIconic(handle).as_bool() };
        let zoomed = unsafe { IsZoomed(handle).as_bool() };
        state.iconic = iconic;
        state.zoomed = zoomed && !iconic;
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
    }
}

fn overlap_size(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> (i32, i32) {
    let left = a.0.max(b.0);
    let top = a.1.max(b.1);
    let right = a.2.min(b.2);
    let bottom = a.3.min(b.3);
    if right <= left || bottom <= top {
        (0, 0)
    } else {
        (right - left, bottom - top)
    }
}

/// True when at least [`MIN_VISIBLE_ON_MONITOR_PX`] of `window` lies on
/// `monitor` and the title-bar band intersects `work`.
pub fn placement_is_on_screen(
    window: (i32, i32, i32, i32),
    monitor: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
) -> bool {
    let (width, height) = overlap_size(window, monitor);
    if width < MIN_VISIBLE_ON_MONITOR_PX || height < MIN_VISIBLE_ON_MONITOR_PX {
        return false;
    }
    let band = MIN_VISIBLE_ON_MONITOR_PX.min(window.3.saturating_sub(window.1).max(1));
    let title = (window.0, window.1, window.2, window.1.saturating_add(band));
    let (title_w, title_h) = overlap_size(title, work);
    title_w > 0 && title_h > 0
}

/// If a normal restored window lies on no live monitor, move it onto the
/// nearest monitor's work area. Does not show the window.
#[cfg(windows)]
pub fn move_onto_nearest_monitor_if_normal(hwnd_raw: isize) {
    if hwnd_raw == 0 || !normal_restored(&shared()) {
        return;
    }
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
    };

    let hwnd = hwnd_from_raw(hwnd_raw);
    // SAFETY: `hwnd` is the caller-supplied window. GetWindowRect writes into
    // a local RECT and does not retain the pointer.
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return;
    }
    let current = (rect.left, rect.top, rect.right, rect.bottom);
    // SAFETY: DEFAULTTONEAREST yields a monitor when any display is attached.
    let nearest = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
    if nearest.is_invalid() {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    // SAFETY: `info.cbSize` is set. GetMonitorInfoW fills `rcMonitor` and `rcWork`.
    if unsafe { !GetMonitorInfoW(nearest, &mut info).as_bool() } {
        return;
    }
    let monitor_rect = info.rcMonitor;
    let work = info.rcWork;
    let monitor = (
        monitor_rect.left,
        monitor_rect.top,
        monitor_rect.right,
        monitor_rect.bottom,
    );
    let work_rect = (work.left, work.top, work.right, work.bottom);
    if placement_is_on_screen(current, monitor, work_rect) {
        return;
    }
    let clamped = clamp_rect_to_work_area(current, work_rect);
    if clamped == current {
        return;
    }
    // SAFETY: moving a normal restored window we already decided is off every
    // monitor. SWP_NOACTIVATE does not show it or take focus.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            clamped.0,
            clamped.1,
            clamped.2.saturating_sub(clamped.0),
            clamped.3.saturating_sub(clamped.1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    let mut state = shared();
    let mut rect = RECT::default();
    // SAFETY: re-read the rectangle we just set so the cache matches the HWND.
    if unsafe { GetWindowRect(hwnd_from_raw(hwnd_raw), &mut rect) }.is_ok() {
        state.rect = (rect.left, rect.top, rect.right, rect.bottom);
        push_token(&mut state, "clamp-onto-work-area");
    }
}

/// Clamp `rcNormalPosition` onto the nearest work area before `SW_RESTORE`.
///
/// A minimized window's on-screen rect is the iconic placeholder. The rect
/// `SW_RESTORE` uses is the placement's normal position, which survives a
/// monitor being removed. `GetWindowPlacement` reports that rect in workspace
/// coordinates; monitors are in screen coordinates, so the primary work-area
/// origin converts between them.
#[cfg(windows)]
pub fn clamp_normal_position_before_restore(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, SetWindowPlacement, WINDOWPLACEMENT,
    };

    let hwnd = hwnd_from_raw(hwnd_raw);
    let mut place = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..WINDOWPLACEMENT::default()
    };
    // SAFETY: `place.length` is set. The HWND is the window about to be restored.
    if unsafe { GetWindowPlacement(hwnd, &mut place) }.is_err() {
        return;
    }
    let origin = primary_work_origin();
    let normal = place.rcNormalPosition;
    let screen = (
        normal.left.saturating_add(origin.0),
        normal.top.saturating_add(origin.1),
        normal.right.saturating_add(origin.0),
        normal.bottom.saturating_add(origin.1),
    );
    let screen_rect = RECT {
        left: screen.0,
        top: screen.1,
        right: screen.2,
        bottom: screen.3,
    };
    // SAFETY: DEFAULTTONEAREST picks a monitor when one exists.
    let nearest = unsafe { MonitorFromRect(&screen_rect, MONITOR_DEFAULTTONEAREST) };
    if nearest.is_invalid() {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    // SAFETY: `info.cbSize` is set.
    if unsafe { !GetMonitorInfoW(nearest, &mut info).as_bool() } {
        return;
    }
    let monitor_rect = info.rcMonitor;
    let work = info.rcWork;
    if placement_is_on_screen(
        screen,
        (
            monitor_rect.left,
            monitor_rect.top,
            monitor_rect.right,
            monitor_rect.bottom,
        ),
        (work.left, work.top, work.right, work.bottom),
    ) {
        return;
    }
    let clamped = clamp_rect_to_work_area(screen, (work.left, work.top, work.right, work.bottom));
    place.rcNormalPosition = RECT {
        left: clamped.0.saturating_sub(origin.0),
        top: clamped.1.saturating_sub(origin.1),
        right: clamped.2.saturating_sub(origin.0),
        bottom: clamped.3.saturating_sub(origin.1),
    };
    // SAFETY: same placement struct, with only the normal rect changed, so
    // showCmd stays minimized until the caller runs SW_RESTORE.
    let _ = unsafe { SetWindowPlacement(hwnd, &place) };
}

#[cfg(windows)]
fn primary_work_origin() -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };

    // SAFETY: (0, 0) is a point, not a dangling pointer. The primary monitor's
    // work-area origin is the workspace origin GetWindowPlacement uses.
    let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if monitor.is_invalid() {
        return (0, 0);
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    // SAFETY: `info.cbSize` is set.
    if unsafe { !GetMonitorInfoW(monitor, &mut info).as_bool() } {
        return (0, 0);
    }
    (info.rcWork.left, info.rcWork.top)
}

/// `MonitorFromWindow` is non-null and that handle is in `EnumDisplayMonitors`.
/// GPUI `WindowsDisplay::new_with_handle` (`display.rs:66-75`) unwraps both
/// the monitor info and the position in that list.
#[cfg(windows)]
pub fn monitor_from_window_is_enumerated(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    use windows::core::BOOL;
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, MonitorFromWindow, HDC, HMONITOR, MONITOR_DEFAULTTONULL,
    };

    let hwnd = hwnd_from_raw(hwnd_raw);
    // SAFETY: the HWND is the caller's window. DEFAULTTONULL does not invent one.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return false;
    }
    struct Found {
        target: *mut core::ffi::c_void,
        hit: bool,
    }
    unsafe extern "system" fn each(
        candidate: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: `data` is the `Found` we pass below and only for this call.
        let found = unsafe { &mut *(data.0 as *mut Found) };
        if candidate.0 == found.target {
            found.hit = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found = Found {
        target: monitor.0,
        hit: false,
    };
    // SAFETY: `each` only writes `found`, which lives until EnumDisplayMonitors returns.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(each),
            LPARAM(&mut found as *mut Found as isize),
        )
    };
    found.hit
}

#[cfg(windows)]
fn enumerated_monitor_count() -> u32 {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};

    unsafe extern "system" fn each(
        _monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: `data` is the `u32` counter for this enumeration only.
        unsafe {
            *(data.0 as *mut u32) = (*(data.0 as *mut u32)).saturating_add(1);
        }
        BOOL(1)
    }
    let mut count = 0u32;
    // SAFETY: `each` only increments `count`, which lives until the call returns.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(each),
            LPARAM(&mut count as *mut u32 as isize),
        )
    };
    count
}

/// Forward one `WM_DISPLAYCHANGE` so GPUI runs `events.rs:835-852`.
/// No-op unless [`display_resync_ready`] and the window's monitor is enumerated.
#[cfg(windows)]
pub fn replay_stale_display_if_normal(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let ready = display_resync_ready(&shared());
    if !ready || !monitor_from_window_is_enumerated(hwnd_raw) {
        return;
    }
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

    // SAFETY: sending WM_DISPLAYCHANGE to the caller's window re-enters the
    // subclass, which does not send it again once the stale bit clears.
    unsafe {
        let _ = SendMessageW(
            hwnd_from_raw(hwnd_raw),
            WM_DISPLAYCHANGE,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        );
    }
}

/// After a skipped display change, the next frame that finds a normal
/// window clamps an off-monitor rect and replays once. A window the user
/// parked off-screen with a fresh display cache is left alone.
pub fn sync_shown_window_display(hwnd: isize) {
    #[cfg(windows)]
    {
        if !shared().display_stale {
            return;
        }
        move_onto_nearest_monitor_if_normal(hwnd);
        replay_stale_display_if_normal(hwnd);
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
    }
}

#[cfg(windows)]
fn normal_restored(state: &ResumeState) -> bool {
    state.visible && !state.hidden_to_tray && !state.iconic && !state.zoomed
}

#[cfg(windows)]
fn hwnd_from_raw(hwnd_raw: isize) -> windows::Win32::Foundation::HWND {
    windows::Win32::Foundation::HWND(hwnd_raw as *mut core::ffi::c_void)
}

/// Render pass: read the hook's trace state and decide. Does not show.
fn take_shared_render_decision(app_hidden_to_tray: bool) -> RenderTrayDecision {
    let mut state = shared();
    render_decision_from_state(&mut state, app_hidden_to_tray)
}

/// One production frame after the optional user show: rehide a tray window
/// that is actually visible, sample placement outside the resume gap, then
/// resync a stale display only when the window is already normal.
pub fn apply_wake_frame(hwnd: isize, tray_hidden: bool) -> RenderTrayDecision {
    {
        let mut state = shared();
        expire_resume_gap(&mut state);
    }
    let _installed = install_wake_hook(hwnd);
    let decision = take_shared_render_decision(tray_hidden);
    // Master's per-frame rehide. The subclass is not the only way a tray
    // window gets shown: `SetWindowSubclass` can fail, and `ShowWindow` from
    // outside the hook does not clear `hidden_to_tray`.
    if tray_hidden && (decision == RenderTrayDecision::Rehide || window_is_visible(hwnd)) {
        crate::tray::reassert_tray_hide(hwnd);
    }
    remember_live_placement(hwnd, tray_hidden);
    sync_shown_window_display(hwnd);
    decision
}

fn window_is_visible(hwnd_raw: isize) -> bool {
    #[cfg(windows)]
    {
        if hwnd_raw == 0 {
            return false;
        }
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        // SAFETY: visibility query. It does not dispatch WM_DISPLAYCHANGE.
        unsafe { IsWindowVisible(hwnd_from_raw(hwnd_raw)).as_bool() }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
        false
    }
}

/// A user show or hide ends the resume freeze so the action is recorded,
/// and a later resume in this wake does not open the gap again.
#[cfg(windows)]
pub fn end_resume_gap() {
    note_user_title_bar_command();
}

/// Title-bar minimize and maximize are the user, including inside the
/// post-wake gap. Close the gap before the window call so the following
/// size message is recorded and a display change does not undo it.
/// Does not refill the same-wake resume budget.
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
pub fn note_user_title_bar_command() {
    let mut state = shared();
    close_resume_gap(&mut state, "user");
}

/// Test seam: `rcNormalPosition` after the pre-restore clamp and before
/// `ShowWindow` / `DefSubclassProc(SC_RESTORE)`.
#[cfg(all(test, windows))]
static PLACEMENT_BEFORE_SHOW: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);

#[cfg_attr(not(windows), allow(dead_code))]
pub fn note_placement_before_show(hwnd_raw: isize) {
    #[cfg(all(test, windows))]
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, WINDOWPLACEMENT};
        if hwnd_raw == 0 {
            return;
        }
        let mut place = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..WINDOWPLACEMENT::default()
        };
        // SAFETY: `place.length` is set. The read is the test seam only.
        if unsafe { GetWindowPlacement(hwnd_from_raw(hwnd_raw), &mut place) }.is_err() {
            return;
        }
        let normal = place.rcNormalPosition;
        *PLACEMENT_BEFORE_SHOW
            .lock()
            .unwrap_or_else(|err| err.into_inner()) =
            Some((normal.left, normal.top, normal.right, normal.bottom));
    }
    #[cfg(not(all(test, windows)))]
    {
        let _ = hwnd_raw;
    }
}

#[cfg(all(test, windows))]
pub(crate) fn placement_before_show() -> Option<(i32, i32, i32, i32)> {
    *PLACEMENT_BEFORE_SHOW
        .lock()
        .unwrap_or_else(|err| err.into_inner())
}

#[cfg(all(test, windows))]
pub(crate) fn clear_placement_before_show() {
    *PLACEMENT_BEFORE_SHOW
        .lock()
        .unwrap_or_else(|err| err.into_inner()) = None;
}

/// Subclass the main HWND so display-change reaches [`handle_lifecycle_message`]
/// before GPUI. Installed once per HWND; a later call with the same HWND does
/// not stack another subclass. `WM_NCDESTROY` removes it.
pub fn install_wake_hook(hwnd: isize) -> bool {
    #[cfg(windows)]
    {
        wake_hook::install(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

#[cfg(all(test, windows))]
pub(crate) fn reset_subclass_installs() {
    wake_hook::SUBCLASS_INSTALLS.store(0, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(all(test, windows))]
pub(crate) fn subclass_installs() -> u32 {
    wake_hook::SUBCLASS_INSTALLS.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(all(test, windows))]
pub(crate) fn force_subclass_failure(fail: bool) {
    wake_hook::FORCE_SUBCLASS_FAIL.store(fail, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(all(test, windows))]
pub(crate) fn installed_hwnd_for_test() -> isize {
    wake_hook::INSTALLED_HWND.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(all(test, windows))]
pub(crate) fn reset_sw_minimize_repairs() {
    wake_hook::SW_MINIMIZE_REPAIRS.store(0, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(all(test, windows))]
pub(crate) fn sw_minimize_repairs() -> u32 {
    wake_hook::SW_MINIMIZE_REPAIRS.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(windows)]
mod wake_hook {
    use super::{
        expire_resume_gap, gpui_display_change_action, handle_lifecycle_message,
        handle_lifecycle_message_ex, note_user_title_bar_command, placement_repair, shared,
        GpuiDisplayChange, PlacementRepair, ResumeState, SC_COMMAND_MASK, SC_MAXIMIZE, SC_MINIMIZE,
        SC_RESTORE, WM_ACTIVATEAPP, WM_DISPLAYCHANGE, WM_GPUI_GPU_DEVICE_LOST, WM_NCDESTROY,
        WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOMMAND, WM_WINDOWPOSCHANGED,
    };
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, IsZoomed, ShowWindow, HTCLOSE, HTMAXBUTTON, HTMINBUTTON,
        SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
        WM_NCLBUTTONUP,
    };

    /// Stable subclass id. A repeat `SetWindowSubclass` with this id succeeds
    /// and replaces the procedure, so the HWND guard below is what keeps the
    /// install at one call.
    const SUBCLASS_ID: usize = 0x5253_5443;

    #[cfg(test)]
    pub(super) static SUBCLASS_INSTALLS: AtomicU32 = AtomicU32::new(0);
    #[cfg(test)]
    pub(super) static FORCE_SUBCLASS_FAIL: AtomicBool = AtomicBool::new(false);
    #[cfg(test)]
    pub(super) static SW_MINIMIZE_REPAIRS: AtomicU32 = AtomicU32::new(0);

    /// HWND currently subclassed. Not a wndproc cache: it only skips a repeat
    /// install. Cleared from `WM_NCDESTROY`. `pub(super)` so the Windows test
    /// helper can read it; production only touches it inside this module.
    pub(super) static INSTALLED_HWND: AtomicIsize = AtomicIsize::new(0);
    /// Stops `SW_HIDE` from re-entering the tray rehide.
    static REHIDE_GUARD: AtomicBool = AtomicBool::new(false);
    /// Hit-test from `WM_NCLBUTTONDOWN` / `WM_NCLBUTTONDBLCLK`. GPUI calls
    /// `ShowWindowAsync` only when the up hit equals this (`events.rs:1033`).
    /// Zero means no caption button is pressed.
    static CAPTION_HIT: AtomicU32 = AtomicU32::new(0);

    fn caption_button(wparam: usize) -> u32 {
        let hit = wparam as u32;
        if hit == HTMINBUTTON || hit == HTMAXBUTTON || hit == HTCLOSE {
            hit
        } else {
            0
        }
    }

    #[cfg(test)]
    pub(super) fn clear_caption_hit() {
        CAPTION_HIT.store(0, Ordering::SeqCst);
    }

    fn rehide_tray_if_shown(hwnd: HWND) {
        if REHIDE_GUARD.swap(true, Ordering::SeqCst) {
            return;
        }
        let hidden = shared().hidden_to_tray;
        if hidden && unsafe { IsWindowVisible(hwnd).as_bool() } {
            // SAFETY: SW_HIDE re-enters this subclass. The guard above makes
            // the nested call return. A tray window an outside ShowWindow
            // just revealed is hidden again before that call returns.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        REHIDE_GUARD.store(false, Ordering::SeqCst);
    }

    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;

    #[repr(C)]
    struct WindowPos {
        _hwnd: HWND,
        _hwnd_insert_after: HWND,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    }

    pub(super) fn install(hwnd_raw: isize) -> bool {
        if hwnd_raw == 0 {
            return false;
        }
        if INSTALLED_HWND.load(Ordering::SeqCst) == hwnd_raw {
            return true;
        }
        #[cfg(test)]
        let forced = FORCE_SUBCLASS_FAIL.load(Ordering::SeqCst);
        #[cfg(not(test))]
        let forced = false;
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        // SAFETY: `wake_subclass_proc` matches SUBCLASSPROC and outlives the
        // window. A repeat call with this id would succeed and replace the
        // procedure; the HWND check above is what skips that call. Failure
        // leaves the atomic unset so the next frame tries again.
        let ok = if forced {
            false
        } else {
            #[cfg(test)]
            SUBCLASS_INSTALLS.fetch_add(1, Ordering::SeqCst);
            unsafe { SetWindowSubclass(hwnd, Some(wake_subclass_proc), SUBCLASS_ID, 0).as_bool() }
        };
        if ok {
            INSTALLED_HWND.store(hwnd_raw, Ordering::SeqCst);
        }
        ok
    }

    unsafe extern "system" fn wake_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_NCDESTROY {
            if INSTALLED_HWND.load(Ordering::SeqCst) == hwnd.0 as isize {
                INSTALLED_HWND.store(0, Ordering::SeqCst);
            }
            // SAFETY: removing this subclass from its own NCDESTROY is the
            // documented lifetime. DefSubclassProc continues the chain.
            let _ = unsafe { RemoveWindowSubclass(hwnd, Some(wake_subclass_proc), SUBCLASS_ID) };
            CAPTION_HIT.store(0, Ordering::SeqCst);
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        let wp = wparam.0;
        if msg == WM_SIZE
            || msg == WM_POWERBROADCAST
            || msg == WM_ACTIVATEAPP
            || msg == WM_GPUI_GPU_DEVICE_LOST
            || msg == WM_SYSCOMMAND
            || msg == WM_SETTINGCHANGE
        {
            let mut state = shared();
            handle_lifecycle_message(&mut state, msg, wp);
        }
        if msg == WM_SYSCOMMAND && (wp & SC_COMMAND_MASK) == SC_RESTORE {
            super::clamp_normal_position_before_restore(hwnd.0 as isize);
            super::note_placement_before_show(hwnd.0 as isize);
        }
        if msg == WM_WINDOWPOSCHANGED && note_window_pos(lparam) {
            log_event(hwnd, msg, wp, "none");
        }
        if msg == WM_DISPLAYCHANGE {
            // Queried before the state lock. EnumDisplayMonitors must not run
            // while that mutex is held.
            let monitor_live = super::monitor_from_window_is_enumerated(hwnd.0 as isize);
            let (action, repair, forward_ok) = {
                let mut state = shared();
                expire_resume_gap(&mut state);
                let hidden = state.hidden_to_tray;
                // Decided before the live sample, and only when this display
                // change is closing a gap that is still open. A timeout that
                // just closed it, or a later display change, does not repair.
                let repair = placement_repair(&state);
                if !state.resume_gap && !hidden {
                    // SAFETY: queries on the window we are subclassing. They
                    // do not dispatch WM_DISPLAYCHANGE. After the gap is
                    // closed the live placement wins over any OS-change flag.
                    let iconic = unsafe { IsIconic(hwnd).as_bool() };
                    let zoomed = unsafe { IsZoomed(hwnd).as_bool() };
                    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
                    state.iconic = iconic;
                    state.zoomed = zoomed && !iconic;
                    state.visible = visible || iconic;
                }
                let action = gpui_display_change_action(&state);
                let forward_ok = action == GpuiDisplayChange::Forward
                    && repair == PlacementRepair::None
                    && monitor_live;
                handle_lifecycle_message_ex(&mut state, msg, wp, forward_ok);
                (action, repair, forward_ok)
            };
            if repair != PlacementRepair::None {
                // SAFETY: putting back the placement recorded before the gap.
                // These ShowWindow calls do not forward WM_DISPLAYCHANGE.
                let _ = unsafe {
                    match repair {
                        PlacementRepair::Minimize => {
                            #[cfg(test)]
                            SW_MINIMIZE_REPAIRS.fetch_add(1, Ordering::SeqCst);
                            ShowWindow(hwnd, SW_MINIMIZE)
                        }
                        PlacementRepair::Maximize => ShowWindow(hwnd, SW_MAXIMIZE),
                        PlacementRepair::Restore => {
                            super::clamp_normal_position_before_restore(hwnd.0 as isize);
                            super::note_placement_before_show(hwnd.0 as isize);
                            ShowWindow(hwnd, SW_RESTORE)
                        }
                        PlacementRepair::None => ShowWindow(hwnd, SW_RESTORE),
                    }
                };
                log_event(hwnd, msg, wp, repair.action());
                rehide_tray_if_shown(hwnd);
                return LRESULT(0);
            }
            if action == GpuiDisplayChange::SkipShow || !forward_ok {
                log_event(hwnd, msg, wp, "skip");
                rehide_tray_if_shown(hwnd);
                return LRESULT(0);
            }
            // events.rs:843 runs in the next procedure only when the monitor
            // is in EnumDisplayMonitors. Otherwise new_with_handle panics.
            // SAFETY: DefSubclassProc is the required way to forward a
            // subclassed message. It does not call this procedure again.
            let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if !super::monitor_from_window_is_enumerated(hwnd.0 as isize) {
                shared().display_stale = true;
            }
            super::move_onto_nearest_monitor_if_normal(hwnd.0 as isize);
            log_event(hwnd, msg, wp, "forward");
            rehide_tray_if_shown(hwnd);
            return result;
        }
        if msg == WM_SIZE
            || msg == WM_POWERBROADCAST
            || msg == WM_SYSCOMMAND
            || msg == WM_SETTINGCHANGE
            || msg == WM_ACTIVATEAPP
            || msg == WM_GPUI_GPU_DEVICE_LOST
        {
            let action = if msg == WM_SYSCOMMAND && (wp & SC_COMMAND_MASK) == SC_RESTORE {
                "clamp"
            } else {
                "none"
            };
            log_event(hwnd, msg, wp, action);
        }
        // GPUI 0.2.2 handles caption clicks itself and returns 0, so no
        // WM_SYSCOMMAND SC_* arrives. Mouse-down and double-click only store
        // the hit (events.rs:63, :989-994). Mouse-up calls ShowWindowAsync
        // only when that hit matches (events.rs:1033-1060). An aborted press
        // must not close the gap. HTCAPTION double-click still arrives as SC_*.
        if msg == WM_NCLBUTTONDOWN || msg == WM_NCLBUTTONDBLCLK {
            CAPTION_HIT.store(caption_button(wp), Ordering::SeqCst);
        } else if msg == WM_NCLBUTTONUP {
            let hit = caption_button(wp);
            let remembered = CAPTION_HIT.swap(0, Ordering::SeqCst);
            if hit != 0 && hit == remembered {
                note_user_title_bar_command();
            }
        }
        // SAFETY: every message we do not consume continues down the chain.
        let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        rehide_tray_if_shown(hwnd);
        result
    }

    fn log_event(hwnd: HWND, msg: u32, wparam: usize, action: &'static str) {
        if !crate::wake_diag::enabled() {
            return;
        }
        let (gap_open, gap_reason, recorded, rect) = {
            let state = shared();
            (
                state.resume_gap,
                state.gap_reason,
                recorded_label(&state),
                state.rect,
            )
        };
        // SAFETY: queries for the diag row only. Diag is off in normal runs,
        // so this block is not on the release path.
        let (live_visible, live_iconic, live_zoomed) = unsafe {
            (
                u8::from(IsWindowVisible(hwnd).as_bool()),
                u8::from(IsIconic(hwnd).as_bool()),
                u8::from(IsZoomed(hwnd).as_bool()),
            )
        };
        crate::wake_diag::record(&crate::wake_diag::WakeDiagRow {
            t_ms: super::monotonic_ms(),
            msg: msg_name(msg),
            wparam,
            gap_open,
            gap_reason,
            recorded,
            live_visible,
            live_iconic,
            live_zoomed,
            rect,
            monitor_count: super::enumerated_monitor_count(),
            action,
        });
    }

    fn recorded_label(state: &ResumeState) -> &'static str {
        if state.hidden_to_tray {
            "hidden"
        } else if state.iconic {
            "min"
        } else if state.zoomed {
            "max"
        } else {
            "normal"
        }
    }

    fn msg_name(msg: u32) -> &'static str {
        match msg {
            WM_DISPLAYCHANGE => "WM_DISPLAYCHANGE",
            WM_POWERBROADCAST => "WM_POWERBROADCAST",
            WM_SIZE => "WM_SIZE",
            WM_SYSCOMMAND => "WM_SYSCOMMAND",
            WM_SETTINGCHANGE => "WM_SETTINGCHANGE",
            WM_ACTIVATEAPP => "WM_ACTIVATEAPP",
            WM_GPUI_GPU_DEVICE_LOST => "WM_GPUI_GPU_DEVICE_LOST",
            WM_WINDOWPOSCHANGED => "WM_WINDOWPOSCHANGED",
            _ => "WM_OTHER",
        }
    }

    fn note_window_pos(lparam: LPARAM) -> bool {
        if lparam.0 == 0 {
            return false;
        }
        let mut state = shared();
        if state.resume_gap || state.hidden_to_tray {
            return false;
        }
        // SAFETY: for WM_WINDOWPOSCHANGED, lparam is a pointer to WINDOWPOS
        // that stays valid for this call.
        let pos = unsafe { &*(lparam.0 as *const WindowPos) };
        if (pos.flags & (SWP_NOMOVE | SWP_NOSIZE)) == (SWP_NOMOVE | SWP_NOSIZE) {
            return false;
        }
        state.rect = (
            pos.x,
            pos.y,
            pos.x.saturating_add(pos.cx),
            pos.y.saturating_add(pos.cy),
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn wake_orders() -> Vec<(&'static str, Vec<(u32, usize)>)> {
        vec![
            (
                "display-change-first",
                vec![
                    (WM_POWERBROADCAST, PBT_APMSUSPEND),
                    (WM_DISPLAYCHANGE, 32),
                    (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
                    (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND),
                    (WM_POWERBROADCAST, PBT_APMRESUMECRITICAL),
                    (WM_GPUI_GPU_DEVICE_LOST, 0),
                    (WM_ACTIVATEAPP, 1),
                ],
            ),
            (
                "resume-then-display-change",
                simulated_wake_messages().to_vec(),
            ),
        ]
    }

    /// Tray window must never become visible across wake, including when
    /// `WM_DISPLAYCHANGE` arrives before the resume broadcast. Fails on
    /// 4cee0c05 at `GPUI ShowWindow(SW_SHOWNORMAL) ran`.
    #[test]
    fn tray_wake_never_shows_including_display_change_first() {
        for (label, order) in wake_orders() {
            let mut state = ResumeState::tray_hidden();
            let rect = state.rect;
            println!(
                "wake-seq tray {label} before visible={} hidden_to_tray={} rect={rect:?} trace={}",
                state.visible,
                state.hidden_to_tray,
                state.trace.join(" | ")
            );
            assert!(!state.visible, "tray window starts hidden");
            for (msg, wparam) in order {
                handle_lifecycle_message(&mut state, msg, wparam);
                let trace = state.trace.join(" | ");
                println!(
                    "wake-seq tray {label} after-msg {msg:#06x} wparam={wparam:#x} visible={} hidden_to_tray={} shows={} rect={:?} trace={trace}",
                    state.visible, state.hidden_to_tray, state.gpui_show_calls, state.rect
                );
                assert!(
                    state
                        .trace
                        .iter()
                        .all(|token| token != "gpui-sw-shownormal"),
                    "GPUI ShowWindow(SW_SHOWNORMAL) ran; trace={trace}"
                );
                assert!(!state.visible, "tray window became visible; trace={trace}");
                assert_eq!(state.rect, rect, "tray rect changed; trace={trace}");
                let decision = render_decision_from_state(&mut state, true);
                let trace = state.trace.join(" | ");
                println!(
                    "wake-seq tray {label} after-frame decision={decision:?} visible={} hidden_to_tray={} shows={} rect={:?} trace={trace}",
                    state.visible, state.hidden_to_tray, state.gpui_show_calls, state.rect
                );
                assert!(
                    !state.visible,
                    "frame showed the tray window; trace={trace}"
                );
                assert!(
                    state.hidden_to_tray,
                    "tray flag must stay set until the user shows the window; trace={trace}"
                );
                assert_eq!(
                    state.gpui_show_calls, 0,
                    "GPUI ShowWindow ran; trace={trace}"
                );
                assert_eq!(
                    state.rect, rect,
                    "frame moved the tray window; trace={trace}"
                );
                if msg == WM_DISPLAYCHANGE {
                    assert!(
                        state
                            .trace
                            .iter()
                            .any(|token| token == "skip-gpui-sw-shownormal"),
                        "display change was not skipped; trace={trace}"
                    );
                }
            }
        }
    }

    /// An open window stays open, same rect, without the keep-visible latch.
    /// Fails on 4cee0c05 at `open window took keep-visible`.
    #[test]
    fn open_wake_stays_visible_without_keep_visible_latch() {
        for (label, order) in wake_orders() {
            let mut state = ResumeState::shown();
            let rect = state.rect;
            println!(
                "wake-seq open {label} before visible={} hidden_to_tray={} rect={rect:?}",
                state.visible, state.hidden_to_tray
            );
            assert!(state.visible, "open window starts visible");
            for (msg, wparam) in order {
                handle_lifecycle_message(&mut state, msg, wparam);
                let trace = state.trace.join(" | ");
                println!(
                    "wake-seq open {label} after-msg {msg:#06x} visible={} shows={} rect={:?} trace={trace}",
                    state.visible, state.gpui_show_calls, state.rect
                );
                assert!(state.visible, "open window was hidden; trace={trace}");
                assert_eq!(state.rect, rect, "open rect changed; trace={trace}");
                let decision = render_decision_from_state(&mut state, false);
                let trace = state.trace.join(" | ");
                println!(
                    "wake-seq open {label} after-frame decision={decision:?} visible={} shows={} rect={:?} trace={trace}",
                    state.visible, state.gpui_show_calls, state.rect
                );
                assert_ne!(
                    decision,
                    RenderTrayDecision::Rehide,
                    "frame hid an open window; trace={trace}"
                );
                assert!(
                    state.trace.iter().all(|token| token != "keep-visible"),
                    "open window took keep-visible; trace={trace}"
                );
                assert!(state.visible, "frame hid an open window; trace={trace}");
                assert!(
                    !state.hidden_to_tray,
                    "open window was marked tray-hidden; trace={trace}"
                );
                assert!(!state.iconic, "open window was minimized; trace={trace}");
                assert!(
                    !state.zoomed,
                    "open window placement changed; trace={trace}"
                );
                assert_eq!(
                    state.rect, rect,
                    "frame moved the open window; trace={trace}"
                );
                if msg == WM_DISPLAYCHANGE {
                    assert!(
                        state
                            .trace
                            .iter()
                            .any(|token| token == "forward-gpui-display-change"),
                        "open display change was not forwarded; trace={trace}"
                    );
                    assert_eq!(
                        state.gpui_show_calls, 1,
                        "open window did not forward exactly once; shows={} trace={trace}",
                        state.gpui_show_calls
                    );
                }
            }
        }
    }

    #[test]
    fn minimized_wake_stays_iconic() {
        for (label, order) in wake_orders() {
            // Start normal, then the same WM_SIZE the hook records. Seeding
            // iconic=true skips the bug: GPUI stops drawing, so nothing else
            // samples the minimize before wake.
            let mut state = ResumeState::shown();
            let rect = state.rect;
            handle_lifecycle_message(&mut state, WM_SIZE, SIZE_MINIMIZED);
            println!(
                "wake-seq min {label} after-size iconic={} shows={} rect={rect:?}",
                state.iconic, state.gpui_show_calls
            );
            for (msg, wparam) in order {
                handle_lifecycle_message(&mut state, msg, wparam);
                let trace = state.trace.join(" | ");
                println!(
                    "wake-seq min {label} after-msg {msg:#06x} iconic={} visible={} shows={} rect={:?} trace={trace}",
                    state.iconic, state.visible, state.gpui_show_calls, state.rect
                );
                if msg == WM_DISPLAYCHANGE {
                    assert_eq!(
                        state.gpui_show_calls, 0,
                        "{label}: minimized window forwarded WM_DISPLAYCHANGE; gpui_shows={} trace={trace}",
                        state.gpui_show_calls
                    );
                    assert!(
                        state.iconic,
                        "{label}: minimized window was restored; gpui_shows={}",
                        state.gpui_show_calls
                    );
                }
                let _ = render_decision_from_state(&mut state, false);
            }
            assert_eq!(state.rect, rect, "{label}: minimized rect changed");
            assert!(state.iconic, "{label}: minimized window was restored");
            assert_eq!(
                state.gpui_show_calls, 0,
                "{label}: minimized window forwarded; gpui_shows={}",
                state.gpui_show_calls
            );
        }
    }

    /// Windows can minimize or restore the HWND after suspend and before the
    /// first display change. Those size messages must not replace the user's
    /// placement, and an open window must still forward.
    #[test]
    fn resume_gap_ignores_os_size_until_display_change() {
        let mut minimized = ResumeState::shown();
        handle_lifecycle_message(&mut minimized, WM_SIZE, SIZE_MINIMIZED);
        handle_lifecycle_message(&mut minimized, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        handle_lifecycle_message(&mut minimized, WM_SIZE, SIZE_RESTORED);
        assert!(
            minimized.iconic,
            "OS restore during the resume gap cleared the user's minimize"
        );
        handle_lifecycle_message(&mut minimized, WM_DISPLAYCHANGE, 32);
        assert!(
            minimized.iconic,
            "display change restored a minimized window"
        );
        assert_eq!(
            minimized.gpui_show_calls, 0,
            "minimized window forwarded; shows={}",
            minimized.gpui_show_calls
        );

        let mut open = ResumeState::shown();
        handle_lifecycle_message(&mut open, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut open, WM_SIZE, SIZE_MINIMIZED);
        assert!(
            !open.iconic,
            "OS minimize during the resume gap replaced an open window"
        );
        handle_lifecycle_message(&mut open, WM_DISPLAYCHANGE, 32);
        assert!(!open.iconic, "open window was left minimized");
        assert_eq!(
            open.gpui_show_calls, 1,
            "open window did not forward exactly once; shows={}",
            open.gpui_show_calls
        );
    }

    #[test]
    fn maximized_wake_stays_zoomed() {
        for (label, order) in wake_orders() {
            let mut state = ResumeState::maximized();
            let rect = state.rect;
            println!(
                "wake-seq max {label} before zoomed={} rect={rect:?}",
                state.zoomed
            );
            for (msg, wparam) in order {
                handle_lifecycle_message(&mut state, msg, wparam);
                let trace = state.trace.join(" | ");
                println!(
                    "wake-seq max {label} after-msg {msg:#06x} zoomed={} shows={} rect={:?} trace={trace}",
                    state.zoomed, state.gpui_show_calls, state.rect
                );
                assert!(
                    state
                        .trace
                        .iter()
                        .all(|token| token != "gpui-sw-shownormal"),
                    "GPUI ShowWindow(SW_SHOWNORMAL) ran; trace={trace}"
                );
                assert!(state.zoomed, "maximized window was restored; trace={trace}");
                assert!(state.visible, "maximized window was hidden; trace={trace}");
                assert_eq!(state.rect, rect, "maximized rect changed; trace={trace}");
                let _ = render_decision_from_state(&mut state, false);
                assert!(state.zoomed, "frame unmaximized the window; trace={trace}");
                assert_eq!(state.gpui_show_calls, 0);
            }
        }
    }

    #[test]
    fn user_show_and_hide_after_wake_are_not_stuck() {
        let mut state = ResumeState::tray_hidden();
        for (msg, wparam) in simulated_wake_messages() {
            handle_lifecycle_message(&mut state, msg, wparam);
            let _ = render_decision_from_state(&mut state, true);
        }
        assert!(!state.visible, "wake showed a tray window");
        assert!(state.hidden_to_tray);
        assert_eq!(state.gpui_show_calls, 0);

        state.hidden_to_tray = false;
        state.iconic = false;
        state.zoomed = false;
        state.visible = true;
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        let trace = state.trace.join(" | ");
        println!(
            "wake-seq user-show after-display visible={} shows={} trace={trace}",
            state.visible, state.gpui_show_calls
        );
        assert!(state.visible, "user show did not stick; trace={trace}");
        assert_eq!(
            state.gpui_show_calls, 1,
            "open window did not forward; trace={trace}"
        );
        let decision = render_decision_from_state(&mut state, false);
        assert_ne!(decision, RenderTrayDecision::Rehide);
        assert!(state.visible);

        let shows = state.gpui_show_calls;
        state.hidden_to_tray = true;
        state.visible = false;
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        let trace = state.trace.join(" | ");
        println!(
            "wake-seq user-hide after-display visible={} shows={} trace={trace}",
            state.visible, state.gpui_show_calls
        );
        assert!(!state.visible, "user hide did not stick; trace={trace}");
        assert_eq!(
            state.gpui_show_calls, shows,
            "user hide was undone by GPUI ShowWindow; trace={trace}"
        );
        let _ = render_decision_from_state(&mut state, true);
        assert!(!state.visible, "frame undid the user hide");
        assert!(state.hidden_to_tray);
    }

    #[test]
    fn stale_display_set_on_skip_and_cleared_after_resync() {
        let mut state = ResumeState::tray_hidden();
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        assert!(
            state.display_stale,
            "skip did not mark the GPUI display cache stale"
        );
        assert_eq!(state.gpui_show_calls, 0);
        assert!(!state.visible, "skip showed the tray window");
        assert!(
            !take_display_resync(&mut state),
            "resync ran while the window was still tray-hidden"
        );
        assert!(state.display_stale, "hidden resync cleared the stale bit");

        state.hidden_to_tray = false;
        state.visible = true;
        state.iconic = false;
        state.zoomed = false;
        assert!(
            take_display_resync(&mut state),
            "normal show did not resync the GPUI display cache"
        );
        assert!(
            !state.display_stale,
            "resync left the GPUI display cache stale"
        );
        assert_eq!(
            state.gpui_show_calls, 1,
            "resync was not exactly one forward"
        );
        assert!(state.visible);
        assert!(
            state
                .trace
                .iter()
                .any(|token| token == "forward-gpui-display-change"),
            "resync did not forward; trace={}",
            state.trace.join(" | ")
        );
        assert!(
            state
                .trace
                .iter()
                .any(|token| token == "resync-gpui-display"),
            "resync token missing; trace={}",
            state.trace.join(" | ")
        );
    }

    #[test]
    fn resync_never_runs_while_hidden_iconic_or_zoomed() {
        let mut minimized = ResumeState::shown();
        handle_lifecycle_message(&mut minimized, WM_SIZE, SIZE_MINIMIZED);
        let mut cases = [
            ResumeState::tray_hidden(),
            minimized,
            ResumeState::maximized(),
        ];
        for state in &mut cases {
            handle_lifecycle_message(state, WM_DISPLAYCHANGE, 32);
            assert!(
                state.display_stale,
                "skip did not mark the display cache stale"
            );
            let shows = state.gpui_show_calls;
            assert!(
                !display_resync_ready(state),
                "resync became ready while hidden, iconic, or zoomed"
            );
            assert!(
                !take_display_resync(state),
                "resync ran before the window was normal"
            );
            assert_eq!(state.gpui_show_calls, shows, "GPUI ShowWindow ran");
            assert!(state.display_stale, "deferred resync cleared the stale bit");
            assert!(
                state.trace.iter().any(|token| token == "resync-deferred"),
                "missing resync-deferred; trace={}",
                state.trace.join(" | ")
            );
            assert!(
                state
                    .trace
                    .iter()
                    .all(|token| token != "gpui-sw-shownormal"),
                "GPUI ShowWindow(SW_SHOWNORMAL) ran; trace={}",
                state.trace.join(" | ")
            );
        }
    }

    #[test]
    fn maximized_wake_user_restore_stays_zoomed_same_rect() {
        let mut state = ResumeState::maximized();
        let rect = state.rect;
        for (msg, wparam) in simulated_wake_messages() {
            handle_lifecycle_message(&mut state, msg, wparam);
        }
        assert!(
            state.display_stale,
            "skip did not mark the GPUI display cache stale"
        );
        assert!(state.zoomed);
        assert_eq!(state.rect, rect);
        assert_eq!(state.gpui_show_calls, 0);
        // User restore shows the window and leaves it zoomed. SW_SHOW does
        // not unmaximize; replaying WM_DISPLAYCHANGE would, via SW_SHOWNORMAL.
        state.hidden_to_tray = false;
        state.visible = true;
        assert!(
            !display_resync_ready(&state),
            "resync ran while the window was still zoomed"
        );
        assert!(
            !take_display_resync(&mut state),
            "resync ran while the window was still zoomed"
        );
        assert!(state.zoomed, "user restore unmaximized the window");
        assert_eq!(state.rect, rect, "user restore moved the maximized window");
        assert_eq!(state.gpui_show_calls, 0);
        assert!(
            state.display_stale,
            "zoomed window cleared the stale bit without a resync"
        );
    }

    #[test]
    fn off_monitor_rect_is_clamped_onto_work_area_at_show() {
        let work = (0, 0, 1920, 1040);
        assert_eq!(
            clamp_rect_to_work_area((-4000, -3000, -3600, -2800), work),
            (0, 0, 400, 200)
        );
        assert_eq!(
            clamp_rect_to_work_area((3000, 3000, 3400, 3200), work),
            (1520, 840, 1920, 1040)
        );
        assert_eq!(
            clamp_rect_to_work_area((0, 0, 3000, 3000), work),
            (0, 0, 1920, 1040)
        );

        let mut state = ResumeState::tray_hidden();
        state.rect = (-4000, -3000, -3600, -2800);
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        assert!(
            state.display_stale,
            "skip did not mark the display cache stale"
        );
        state.hidden_to_tray = false;
        state.visible = true;
        state.iconic = false;
        state.zoomed = false;
        let clamped = clamp_rect_to_work_area(state.rect, work);
        assert_ne!(clamped, state.rect);
        state.rect = clamped;
        push_token(&mut state, "clamp-onto-work-area");
        assert!(
            take_display_resync(&mut state),
            "off-monitor show did not resync"
        );
        assert_eq!(
            state.rect,
            (0, 0, 400, 200),
            "off-monitor rect was not clamped onto the work area"
        );
        assert!(!state.display_stale, "resync left the display cache stale");
        assert_eq!(state.gpui_show_calls, 1);
        assert!(state.visible);
        assert!(!state.zoomed);
        assert!(!state.iconic);
    }

    #[test]
    fn resume_does_not_hide_an_already_visible_window() {
        let mut state = ResumeState::shown();
        for (msg, wparam) in simulated_wake_messages() {
            handle_lifecycle_message(&mut state, msg, wparam);
        }
        let decision = render_decision_from_state(&mut state, false);
        assert_ne!(decision, RenderTrayDecision::Rehide);
        assert!(state.visible);
        assert!(state
            .trace
            .iter()
            .all(|token| token != "reassert_tray_hide"));
    }

    struct ClockGuard;
    impl Drop for ClockGuard {
        fn drop(&mut self) {
            set_test_monotonic_ms(None);
            set_test_unbiased_ms(None);
        }
    }

    /// Display-change-first closes the gap for that wake. The three resume
    /// broadcasts that belong to the suspend do not open it again. With no
    /// display change the gap stays open across sleep and ends
    /// [`RESUME_GAP_TIMEOUT`] after the first resume.
    #[test]
    fn gap_closes_for_display_change_first_and_times_out_without_display_change() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
        assert!(state.resume_gap, "suspend did not open the resume gap");
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        assert!(!state.resume_gap, "display change left the resume gap open");
        for wparam in [
            PBT_APMRESUMEAUTOMATIC,
            PBT_APMRESUMESUSPEND,
            PBT_APMRESUMECRITICAL,
        ] {
            handle_lifecycle_message(&mut state, WM_POWERBROADCAST, wparam);
            assert!(
                !state.resume_gap,
                "resume reopened a gap the display change closed"
            );
        }

        set_test_monotonic_ms(Some(0));
        let mut quiet = ResumeState::shown();
        let before = (
            quiet.iconic,
            quiet.zoomed,
            quiet.visible,
            quiet.rect,
            quiet.gpui_show_calls,
        );
        handle_lifecycle_message(&mut quiet, WM_POWERBROADCAST, PBT_APMSUSPEND);
        assert!(quiet.resume_gap, "suspend did not open the resume gap");
        // An hour of Instant time is still before the resume, so the cap
        // has not started.
        set_test_monotonic_ms(Some(3_600_000));
        handle_lifecycle_message(&mut quiet, WM_SETTINGCHANGE, 0);
        assert!(quiet.resume_gap, "suspend gap closed before the resume");
        assert_eq!(
            (
                quiet.iconic,
                quiet.zoomed,
                quiet.visible,
                quiet.rect,
                quiet.gpui_show_calls,
            ),
            before,
            "WM_SETTINGCHANGE changed placement"
        );
        assert!(
            quiet.trace.iter().any(|token| token == "WM_SETTINGCHANGE"),
            "WM_SETTINGCHANGE was not recorded"
        );
        handle_lifecycle_message(&mut quiet, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        assert!(quiet.resume_gap, "first resume closed the gap");
        set_test_monotonic_ms(Some(3_600_000 + RESUME_GAP_TIMEOUT_MS - 1));
        handle_lifecycle_message(&mut quiet, WM_ACTIVATEAPP, 1);
        assert!(
            quiet.resume_gap,
            "gap closed before the post-resume deadline"
        );
        set_test_monotonic_ms(Some(3_600_000 + RESUME_GAP_TIMEOUT_MS));
        handle_lifecycle_message(&mut quiet, WM_ACTIVATEAPP, 1);
        assert!(
            !quiet.resume_gap,
            "gap stayed open after the post-resume deadline with no display change"
        );

        set_test_monotonic_ms(Some(0));
        let mut critical = ResumeState::shown();
        handle_lifecycle_message(&mut critical, WM_POWERBROADCAST, PBT_APMRESUMECRITICAL);
        assert!(
            critical.resume_gap,
            "PBT_APMRESUMECRITICAL did not open the resume gap"
        );
    }

    #[test]
    fn forward_keeps_display_stale_when_monitor_is_not_live() {
        let mut state = ResumeState::shown();
        state.display_stale = true;
        handle_lifecycle_message_ex(&mut state, WM_DISPLAYCHANGE, 32, false);
        assert!(
            state.display_stale,
            "forward cleared display_stale before a live monitor was confirmed"
        );
        assert_eq!(state.gpui_show_calls, 0);
        assert!(state
            .trace
            .iter()
            .all(|token| token != "gpui-sw-shownormal"));
    }

    #[test]
    fn sliver_or_missing_title_bar_is_off_screen() {
        let monitor = (0, 0, 1920, 1080);
        let work = (0, 40, 1920, 1040);
        assert!(placement_is_on_screen((100, 100, 500, 400), monitor, work));
        assert!(
            !placement_is_on_screen((1900, 100, 2300, 400), monitor, work),
            "20px sliver counted as on screen"
        );
        assert!(
            !placement_is_on_screen((100, -40, 500, 400), monitor, work),
            "title bar above the work area counted as on screen"
        );
    }

    #[test]
    fn user_command_closes_the_gap_for_the_rest_of_the_wake() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut state, WM_SYSCOMMAND, SC_MINIMIZE);
        assert!(!state.resume_gap, "user minimize left the resume gap open");
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        assert!(
            !state.resume_gap,
            "resume reopened a gap a user command closed"
        );
    }

    #[test]
    fn sc_close_drops_the_wake_repair() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        state.iconic = true;
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut state, WM_SIZE, SIZE_RESTORED);
        assert!(state.os_restored_iconic, "OS restore was not recorded");
        assert!(state.iconic, "frozen size cleared iconic");
        handle_lifecycle_message(&mut state, WM_SYSCOMMAND, SC_CLOSE);
        assert!(!state.resume_gap, "SC_CLOSE left the resume gap open");
        assert!(!state.os_restored_iconic, "SC_CLOSE left the wake repair");
        assert_eq!(
            placement_repair(&state),
            PlacementRepair::None,
            "SC_CLOSE left the wake repair"
        );
    }

    fn sleep_gap_keeps_user_state_and_repairs(sleep_ms: u64) {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut problems = Vec::new();

        let mut open = ResumeState::shown();
        handle_lifecycle_message(&mut open, WM_POWERBROADCAST, PBT_APMSUSPEND);
        set_test_monotonic_ms(Some(sleep_ms));
        handle_lifecycle_message(&mut open, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        if !open.resume_gap {
            problems.push(format!(
                "gap closed across a {sleep_ms} ms sleep before resume"
            ));
        }
        handle_lifecycle_message(&mut open, WM_SIZE, SIZE_MINIMIZED);
        if open.iconic {
            problems.push("OS minimize during the gap was recorded as the user's".to_string());
        }
        if !open.os_minimized_normal || open.iconic || open.zoomed {
            problems.push("open window was not repaired with SW_RESTORE".to_string());
        }

        set_test_monotonic_ms(Some(0));
        let mut minimized = ResumeState::shown();
        note_size(minimized.as_mut_parts(), SIZE_MINIMIZED);
        assert!(minimized.iconic, "precondition: window starts minimized");
        handle_lifecycle_message(&mut minimized, WM_POWERBROADCAST, PBT_APMSUSPEND);
        set_test_monotonic_ms(Some(sleep_ms));
        handle_lifecycle_message(&mut minimized, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        if !minimized.resume_gap {
            problems.push(format!(
                "minimized gap closed across a {sleep_ms} ms sleep before resume"
            ));
        }
        handle_lifecycle_message(&mut minimized, WM_SIZE, SIZE_RESTORED);
        if !minimized.iconic {
            problems.push("OS restore during the gap was recorded as the user's".to_string());
        }
        if !minimized.os_restored_iconic || !minimized.iconic {
            problems.push("minimized window was not repaired with SW_MINIMIZE".to_string());
        }

        assert!(problems.is_empty(), "{}", problems.join("; "));
    }

    /// Suspend at t=0, resume at t=1h. The OS minimize of an open window and
    /// the OS restore of a minimized window stay inside the gap. Fails on
    /// 01e351db and 3b982254 at `gap closed across a 3600000 ms sleep`.
    #[test]
    fn hour_sleep_does_not_close_the_gap_before_resume() {
        sleep_gap_keeps_user_state_and_repairs(3_600_000);
    }

    /// Same contract for a 60s sleep, which is longer than the old 5s cap
    /// and the 30s fallback.
    #[test]
    fn sixty_second_sleep_does_not_close_the_gap_before_resume() {
        sleep_gap_keeps_user_state_and_repairs(60_000);
    }

    /// Suspend, no resume. Win+M (`WM_SIZE`/`SIZE_MINIMIZED`, not `SC_*`)
    /// and an un-maximize sit inside the gap. Hours of unbiased time, then
    /// the display-change hook's expire-then-repair, must not undo them.
    /// Fails on c0f20138, which never arms a deadline until resume.
    #[test]
    fn suspend_without_resume_does_not_undo_user_minimize_or_unmaximize() {
        set_test_monotonic_ms(Some(0));
        set_test_unbiased_ms(Some(0));
        let _clock = ClockGuard;

        let mut open = ResumeState::shown();
        handle_lifecycle_message(&mut open, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut open, WM_SIZE, SIZE_MINIMIZED);
        assert!(
            open.os_minimized_normal,
            "Win+M during the suspend gap was not an OS minimize"
        );
        assert_eq!(
            placement_repair(&open),
            PlacementRepair::Restore,
            "Win+M during the open suspend gap was not waiting on a repair"
        );
        set_test_unbiased_ms(Some(3_600_000));
        expire_resume_gap(&mut open);
        assert_eq!(
            placement_repair(&open),
            PlacementRepair::None,
            "suspend without resume repaired away the user minimize"
        );
        assert!(
            !open.resume_gap,
            "suspend without resume repaired away the user minimize"
        );
        handle_lifecycle_message(&mut open, WM_DISPLAYCHANGE, 32);
        assert_eq!(
            placement_repair(&open),
            PlacementRepair::None,
            "suspend without resume repaired away the user minimize"
        );

        set_test_monotonic_ms(Some(0));
        set_test_unbiased_ms(Some(0));
        let mut zoomed = ResumeState::maximized();
        handle_lifecycle_message(&mut zoomed, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut zoomed, WM_SIZE, SIZE_RESTORED);
        assert!(
            zoomed.os_cleared_zoom,
            "un-maximize during the suspend gap was not recorded"
        );
        assert_eq!(
            placement_repair(&zoomed),
            PlacementRepair::Maximize,
            "un-maximize during the open suspend gap was not waiting on a repair"
        );
        set_test_unbiased_ms(Some(3_600_000));
        expire_resume_gap(&mut zoomed);
        assert_eq!(
            placement_repair(&zoomed),
            PlacementRepair::None,
            "suspend without resume repaired away the user un-maximize"
        );
        assert!(
            !zoomed.resume_gap,
            "suspend without resume repaired away the user un-maximize"
        );
        handle_lifecycle_message(&mut zoomed, WM_DISPLAYCHANGE, 32);
        assert_eq!(
            placement_repair(&zoomed),
            PlacementRepair::None,
            "suspend without resume repaired away the user un-maximize"
        );
    }

    /// The post-resume cap is the literal 30000 ms, not the named constant,
    /// and a second resume of that suspend does not move the deadline.
    #[test]
    fn post_resume_cap_is_30000_ms_and_a_second_resume_does_not_rearm() {
        set_test_monotonic_ms(Some(0));
        set_test_unbiased_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
        set_test_monotonic_ms(Some(3_600_000));
        handle_lifecycle_message(&mut state, WM_ACTIVATEAPP, 1);
        assert!(
            state.resume_gap,
            "gap closed across a 3600000 ms sleep before resume"
        );
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        assert!(state.resume_gap, "first resume closed the gap");
        set_test_monotonic_ms(Some(3_600_000 + 30_000));
        handle_lifecycle_message(&mut state, WM_ACTIVATEAPP, 1);
        assert!(!state.resume_gap, "resume gap cap is not 30000 ms");

        set_test_monotonic_ms(Some(0));
        set_test_unbiased_ms(Some(0));
        let mut again = ResumeState::shown();
        handle_lifecycle_message(&mut again, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut again, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        set_test_monotonic_ms(Some(20_000));
        handle_lifecycle_message(&mut again, WM_POWERBROADCAST, PBT_APMRESUMESUSPEND);
        set_test_monotonic_ms(Some(30_000));
        handle_lifecycle_message(&mut again, WM_ACTIVATEAPP, 1);
        assert!(!again.resume_gap, "resume re-armed the 30s cap");
    }

    /// The Linux caption buttons close the gap before the size message, so
    /// a display change does not treat that size as an OS change.
    #[test]
    fn title_bar_minimize_during_the_gap_is_not_undone() {
        let _lock = lock_wake_tests();
        set_test_monotonic_ms(Some(0));
        set_test_unbiased_ms(Some(0));
        let _clock = ClockGuard;
        {
            let mut state = shared();
            *state = ResumeState::shown();
            handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
            handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
            assert!(state.resume_gap, "resume did not leave the gap open");
        }
        note_user_title_bar_command();
        let mut state = shared();
        handle_lifecycle_message(&mut state, WM_SIZE, SIZE_MINIMIZED);
        assert!(state.iconic, "title-bar minimize was undone");
        assert!(!state.os_minimized_normal, "title-bar minimize was undone");
        assert_eq!(
            placement_repair(&state),
            PlacementRepair::None,
            "title-bar minimize was undone"
        );
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        assert!(state.iconic, "title-bar minimize was undone");
        assert_eq!(
            placement_repair(&state),
            PlacementRepair::None,
            "title-bar minimize was undone"
        );
        *state = ResumeState::shown();
    }

    #[test]
    fn title_bar_maximize_during_the_gap_is_not_undone() {
        let _lock = lock_wake_tests();
        set_test_monotonic_ms(Some(0));
        set_test_unbiased_ms(Some(0));
        let _clock = ClockGuard;
        {
            let mut state = shared();
            *state = ResumeState::shown();
            handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
            handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
            assert!(state.resume_gap, "resume did not leave the gap open");
        }
        note_user_title_bar_command();
        let mut state = shared();
        handle_lifecycle_message(&mut state, WM_SIZE, SIZE_MAXIMIZED);
        assert!(state.zoomed, "title-bar maximize was undone");
        assert!(!state.os_cleared_zoom, "title-bar maximize was undone");
        assert_eq!(
            placement_repair(&state),
            PlacementRepair::None,
            "title-bar maximize was undone"
        );
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        assert!(state.zoomed, "title-bar maximize was undone");
        assert_eq!(
            placement_repair(&state),
            PlacementRepair::None,
            "title-bar maximize was undone"
        );
        *state = ResumeState::shown();
    }

    /// A second `PBT_APMRESUMECRITICAL` has no `PBT_APMSUSPEND`. After the
    /// previous gap closed, that resume starts a new wake. Fails on
    /// 01e351db and 3b982254 at `did not open a new gap`.
    #[test]
    fn resume_without_suspend_opens_a_new_gap_after_the_previous_one_closed() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMECRITICAL);
        assert!(
            state.resume_gap,
            "PBT_APMRESUMECRITICAL did not open the resume gap"
        );
        let cycle = state.wake_cycle;
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        assert!(!state.resume_gap, "display change left the gap open");
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMECRITICAL);
        assert!(
            state.resume_gap,
            "resume after the previous gap closed did not open a new gap"
        );
        assert!(
            state.wake_cycle > cycle,
            "resume without suspend did not advance the wake counter"
        );
    }

    /// The three resume broadcasts that belong to one suspend stay closed.
    /// The next resume had no suspend of its own and opens a gap.
    #[test]
    fn resume_after_the_suspend_budget_opens_a_new_gap() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        for wparam in [
            PBT_APMRESUMEAUTOMATIC,
            PBT_APMRESUMESUSPEND,
            PBT_APMRESUMECRITICAL,
        ] {
            handle_lifecycle_message(&mut state, WM_POWERBROADCAST, wparam);
            assert!(
                !state.resume_gap,
                "resume reopened a gap the display change closed"
            );
        }
        let cycle = state.wake_cycle;
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMECRITICAL);
        assert!(
            state.resume_gap,
            "resume after the suspend budget did not open a new gap"
        );
        assert!(
            state.wake_cycle > cycle,
            "resume without suspend did not advance the wake counter"
        );
    }

    /// `SC_*` closes the gap and its `WM_SIZE` is the user's. That size must
    /// not keep the next resume, which had no suspend, from opening a gap.
    #[test]
    fn sc_size_does_not_lock_out_the_next_resume_gap() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMECRITICAL);
        let cycle = state.wake_cycle;
        handle_lifecycle_message(&mut state, WM_SYSCOMMAND, SC_MINIMIZE);
        assert!(!state.resume_gap, "user minimize left the resume gap open");
        handle_lifecycle_message(&mut state, WM_SIZE, SIZE_MINIMIZED);
        assert!(state.iconic, "SC size was not recorded as the user's");
        assert!(
            !state.os_minimized_normal,
            "user SC left os_minimized_normal set"
        );
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMECRITICAL);
        assert!(state.resume_gap, "SC size locked out the next resume gap");
        assert!(
            state.wake_cycle > cycle,
            "resume without suspend did not advance the wake counter"
        );
    }

    #[test]
    fn observe_os_size_records_an_os_minimize_and_restore() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut open = ResumeState::shown();
        handle_lifecycle_message(&mut open, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut open, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        handle_lifecycle_message(&mut open, WM_SIZE, SIZE_MINIMIZED);
        assert!(
            open.os_minimized_normal,
            "observe_os_size recorded no OS minimize"
        );
        assert!(
            !open.iconic,
            "OS minimize during the gap was recorded as the user's"
        );

        let mut minimized = ResumeState::shown();
        note_size(minimized.as_mut_parts(), SIZE_MINIMIZED);
        handle_lifecycle_message(&mut minimized, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut minimized, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        handle_lifecycle_message(&mut minimized, WM_SIZE, SIZE_RESTORED);
        assert!(
            minimized.os_restored_iconic,
            "observe_os_size recorded no OS restore"
        );
        assert!(
            minimized.iconic,
            "OS restore during the gap was recorded as the user's"
        );
    }

    #[test]
    fn display_change_clears_os_flags() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        handle_lifecycle_message(&mut state, WM_SIZE, SIZE_MINIMIZED);
        assert!(
            state.os_minimized_normal,
            "observe_os_size recorded no OS minimize"
        );
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        assert!(!state.resume_gap, "display change left the resume gap open");
        assert!(
            !state.os_minimized_normal && !state.os_restored_iconic && !state.os_cleared_zoom,
            "display change left os_minimized_normal set"
        );
    }

    #[test]
    fn open_gap_repairs_an_os_minimize() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        handle_lifecycle_message(&mut state, WM_SIZE, SIZE_MINIMIZED);
        assert_eq!(
            placement_repair(&state).action(),
            "sw_restore",
            "open gap did not repair SW_RESTORE"
        );
    }

    /// Gap timeout with `os_*` set, then a later display change. The live
    /// minimize is kept. Fails if the timeout leaves the flag set, and fails
    /// if a closed gap still repairs.
    #[test]
    fn later_display_change_keeps_the_live_minimize() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        handle_lifecycle_message(&mut state, WM_SIZE, SIZE_MINIMIZED);
        assert!(
            state.os_minimized_normal,
            "observe_os_size recorded no OS minimize"
        );
        set_test_monotonic_ms(Some(RESUME_GAP_TIMEOUT_MS));
        handle_lifecycle_message(&mut state, WM_ACTIVATEAPP, 1);
        assert!(!state.resume_gap, "gap stayed open after the timeout");
        assert!(
            !state.os_minimized_normal && !state.os_restored_iconic && !state.os_cleared_zoom,
            "timeout left os_minimized_normal set"
        );
        handle_lifecycle_message(&mut state, WM_SIZE, SIZE_MINIMIZED);
        assert!(
            state.iconic,
            "live minimize was not recorded after the timeout"
        );
        assert_eq!(
            placement_repair(&state),
            PlacementRepair::None,
            "later display change repaired away the live minimize"
        );
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        assert!(
            state.iconic,
            "later display change repaired away the live minimize"
        );

        let mut stuck = ResumeState::shown();
        stuck.resume_gap = false;
        stuck.os_minimized_normal = true;
        assert_eq!(
            placement_repair(&stuck),
            PlacementRepair::None,
            "later display change repaired away the live minimize"
        );
    }

    /// A restore that did not arrive as `SC_RESTORE`, then the gap times out.
    /// A later display change must not `SW_MINIMIZE` it back.
    #[test]
    fn non_sc_restore_is_not_reminimized_after_gap_timeout() {
        set_test_monotonic_ms(Some(0));
        let _clock = ClockGuard;
        let mut state = ResumeState::shown();
        note_size(state.as_mut_parts(), SIZE_MINIMIZED);
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMSUSPEND);
        handle_lifecycle_message(&mut state, WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        handle_lifecycle_message(&mut state, WM_SIZE, SIZE_RESTORED);
        assert!(
            state.os_restored_iconic,
            "observe_os_size recorded no OS restore"
        );
        assert!(
            state.iconic,
            "OS restore during the gap was recorded as the user's"
        );
        set_test_monotonic_ms(Some(RESUME_GAP_TIMEOUT_MS));
        handle_lifecycle_message(&mut state, WM_ACTIVATEAPP, 1);
        assert!(
            !state.os_restored_iconic && !state.os_cleared_zoom && !state.os_minimized_normal,
            "timeout left os_restored_iconic set"
        );
        assert_eq!(
            placement_repair(&state),
            PlacementRepair::None,
            "display change after timeout re-minimized a non-SC restore"
        );

        let mut stuck = ResumeState::shown();
        note_size(stuck.as_mut_parts(), SIZE_MINIMIZED);
        stuck.resume_gap = false;
        stuck.os_restored_iconic = true;
        assert_eq!(
            placement_repair(&stuck),
            PlacementRepair::None,
            "display change after timeout re-minimized a non-SC restore"
        );
    }
}

#[cfg(all(test, windows))]
mod hwnd_wake {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::MutexGuard;

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        MONITOR_DEFAULTTONULL,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowPlacement, GetWindowRect,
        IsIconic, IsWindowVisible, IsZoomed, RegisterClassW, SendMessageW, SetWindowPlacement,
        SetWindowPos, ShowWindow, UnregisterClassW, CS_HREDRAW, CS_VREDRAW, HTCAPTION, HTCLOSE,
        HTMAXBUTTON, HTMINBUTTON, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE,
        SW_RESTORE, SW_SHOWNORMAL, WINDOWPLACEMENT, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
        WM_NCLBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    static GPUI_SHOWS: AtomicU32 = AtomicU32::new(0);
    /// Hit-test stored on `WM_NCLBUTTONDOWN`, matching gpui `nc_button_pressed`.
    static NC_PRESSED: AtomicU32 = AtomicU32::new(0);

    fn test_lock() -> MutexGuard<'static, ()> {
        super::lock_wake_tests()
    }

    struct Probe {
        hwnd: HWND,
        class_name: Vec<u16>,
        hinstance: windows::Win32::Foundation::HINSTANCE,
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                let _ = DestroyWindow(self.hwnd);
                let _ = UnregisterClassW(PCWSTR(self.class_name.as_ptr()), Some(self.hinstance));
            }
        }
    }

    unsafe extern "system" fn gpui_like_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        if msg == WM_DISPLAYCHANGE {
            // Stand-in for gpui 0.2.2 events.rs:843.
            GPUI_SHOWS.fetch_add(1, Ordering::SeqCst);
            let _ = unsafe { ShowWindow(hwnd, SW_SHOWNORMAL) };
        }
        // Stand-in for events.rs:989-994 and :1038-1047. GPUI returns 0, so
        // DefWindowProc does not also run. ShowWindow here is synchronous;
        // GPUI uses ShowWindowAsync. Either way the size change is in
        // before the test sends WM_DISPLAYCHANGE.
        // events.rs:63 treats a double-click as another mouse-down. ShowWindow
        // still happens only on a matching mouse-up.
        if msg == WM_NCLBUTTONDOWN || msg == WM_NCLBUTTONDBLCLK {
            let hit = wparam.0 as u32;
            if hit == HTMINBUTTON || hit == HTMAXBUTTON || hit == HTCLOSE {
                NC_PRESSED.store(hit, Ordering::SeqCst);
                return LRESULT(0);
            }
        }
        if msg == WM_NCLBUTTONUP {
            let hit = wparam.0 as u32;
            let last = NC_PRESSED.swap(0, Ordering::SeqCst);
            if hit != 0 && hit == last {
                match hit {
                    HTMINBUTTON => {
                        let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
                        return LRESULT(0);
                    }
                    HTMAXBUTTON => {
                        let cmd = if unsafe { IsZoomed(hwnd).as_bool() } {
                            SW_SHOWNORMAL
                        } else {
                            SW_MAXIMIZE
                        };
                        let _ = unsafe { ShowWindow(hwnd, cmd) };
                        return LRESULT(0);
                    }
                    HTCLOSE => return LRESULT(0),
                    _ => {}
                }
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn create_probe() -> Probe {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        unsafe {
            let module = GetModuleHandleW(None).expect("GetModuleHandleW");
            let hinstance = windows::Win32::Foundation::HINSTANCE(module.0);
            let n = NEXT.fetch_add(1, Ordering::SeqCst);
            let class_name: Vec<u16> = format!("RusticDLWake{n}")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(gpui_like_proc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                Default::default(),
                PCWSTR(class_name.as_ptr()),
                w!("RusticDL Wake Probe"),
                WS_OVERLAPPEDWINDOW,
                40,
                40,
                320,
                200,
                None,
                None,
                Some(hinstance),
                None,
            )
            .expect("CreateWindowExW");
            Probe {
                hwnd,
                class_name,
                hinstance,
            }
        }
    }

    struct Snap {
        visible: bool,
        iconic: bool,
        zoomed: bool,
        rect: (i32, i32, i32, i32),
    }

    fn snap(hwnd: HWND) -> Snap {
        unsafe {
            let mut rect = RECT::default();
            let _ = GetWindowRect(hwnd, &mut rect);
            Snap {
                visible: IsWindowVisible(hwnd).as_bool(),
                iconic: IsIconic(hwnd).as_bool(),
                zoomed: IsZoomed(hwnd).as_bool(),
                rect: (rect.left, rect.top, rect.right, rect.bottom),
            }
        }
    }

    fn prepare(hwnd: HWND, tray_hidden: bool) {
        // Resets trace and the tray flag. A multi-step scenario must call this
        // once at the start: a later call would wipe the placement the next
        // message is judging.
        GPUI_SHOWS.store(0, Ordering::SeqCst);
        NC_PRESSED.store(0, Ordering::SeqCst);
        super::wake_hook::clear_caption_hit();
        {
            let mut state = super::shared();
            *state = if tray_hidden {
                ResumeState::tray_hidden()
            } else {
                ResumeState::shown()
            };
            state.gpui_show_calls = 0;
            state.trace.clear();
        }
        remember_live_placement(hwnd.0 as isize, tray_hidden);
        assert!(
            install_wake_hook(hwnd.0 as isize),
            "SetWindowSubclass failed"
        );
    }

    fn drive(label: &str, hwnd: HWND, tray_hidden: bool, messages: &[(u32, usize)]) -> Vec<String> {
        let mut lines = Vec::new();
        let initial = snap(hwnd);
        let line = format!(
            "wake-seq hwnd {label} before visible={} iconic={} zoomed={} rect={:?}",
            initial.visible, initial.iconic, initial.zoomed, initial.rect
        );
        println!("{line}");
        lines.push(line);
        for (msg, wparam) in messages {
            unsafe {
                let _ = SendMessageW(hwnd, *msg, Some(WPARAM(*wparam)), Some(LPARAM(0)));
            }
            let after_msg = snap(hwnd);
            let line = format!(
                "wake-seq hwnd {label} after-msg {msg:#06x} wparam={wparam:#x} visible={} iconic={} zoomed={} rect={:?} gpui_shows={}",
                after_msg.visible,
                after_msg.iconic,
                after_msg.zoomed,
                after_msg.rect,
                GPUI_SHOWS.load(Ordering::SeqCst)
            );
            println!("{line}");
            lines.push(line);
            let decision = apply_wake_frame(hwnd.0 as isize, tray_hidden);
            let after_frame = snap(hwnd);
            let line = format!(
                "wake-seq hwnd {label} after-frame decision={decision:?} visible={} iconic={} zoomed={} rect={:?} gpui_shows={}",
                after_frame.visible,
                after_frame.iconic,
                after_frame.zoomed,
                after_frame.rect,
                GPUI_SHOWS.load(Ordering::SeqCst)
            );
            println!("{line}");
            lines.push(line);
        }
        lines
    }

    fn rect_on_live_monitor(hwnd: HWND) -> bool {
        unsafe {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return false;
            }
            !MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).is_invalid()
        }
    }

    fn rect_inside_work_area(hwnd: HWND) -> bool {
        unsafe {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return false;
            }
            let nearest = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
            if nearest.is_invalid() {
                return false;
            }
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..MONITORINFO::default()
            };
            if !GetMonitorInfoW(nearest, &mut info).as_bool() {
                return false;
            }
            let work = info.rcWork;
            rect.left >= work.left
                && rect.top >= work.top
                && rect.right <= work.right
                && rect.bottom <= work.bottom
        }
    }

    fn assert_samples(
        lines: &[String],
        want_visible: Option<bool>,
        want_iconic: bool,
        want_zoomed: bool,
        rect: (i32, i32, i32, i32),
    ) {
        let trace = lines.join(" || ");
        for line in lines {
            if let Some(visible) = want_visible {
                assert!(
                    line.contains(&format!("visible={visible}")),
                    "visibility drifted; line={line}; trace={trace}"
                );
            }
            assert!(
                line.contains(&format!("iconic={want_iconic}")),
                "iconic drifted; line={line}; trace={trace}"
            );
            assert!(
                line.contains(&format!("zoomed={want_zoomed}")),
                "zoomed drifted; line={line}; trace={trace}"
            );
            assert!(
                line.contains(&format!("rect={rect:?}")),
                "rect drifted; line={line}; trace={trace}"
            );
        }
    }

    #[test]
    fn hwnd_tray_wake_never_visible() {
        let _guard = test_lock();
        let probe = create_probe();
        for (label, order) in super::tests::wake_orders() {
            unsafe {
                let _ = ShowWindow(probe.hwnd, SW_HIDE);
            }
            prepare(probe.hwnd, true);
            let before = snap(probe.hwnd);
            assert!(!before.visible, "before: tray-hidden HWND is not visible");
            let lines = drive(label, probe.hwnd, true, &order);
            assert_samples(&lines, Some(false), false, false, before.rect);
            assert_eq!(
                GPUI_SHOWS.load(Ordering::SeqCst),
                0,
                "GPUI ShowWindow(SW_SHOWNORMAL) ran; trace={}",
                lines.join(" || ")
            );
            let tokens = super::shared().trace.clone();
            let trace = tokens.join(" | ");
            assert!(
                tokens
                    .iter()
                    .any(|token| token == "skip-gpui-sw-shownormal"),
                "display change was forwarded; trace={trace}"
            );
            // Exact token: `skip-gpui-sw-shownormal` contains the show token
            // as a substring, and that skip is the success path.
            assert!(
                tokens.iter().all(|token| token != "gpui-sw-shownormal"),
                "GPUI ShowWindow(SW_SHOWNORMAL) ran; trace={trace}"
            );
        }
    }

    #[test]
    fn hwnd_open_wake_stays_visible_same_rect() {
        let _guard = test_lock();
        let probe = create_probe();
        for (label, order) in super::tests::wake_orders() {
            unsafe {
                let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
            }
            prepare(probe.hwnd, false);
            let before = snap(probe.hwnd);
            assert!(before.visible, "open probe starts visible");
            assert!(!before.iconic);
            assert!(!before.zoomed);
            let lines = drive(label, probe.hwnd, false, &order);
            assert_samples(&lines, Some(true), false, false, before.rect);
            let tokens = super::shared().trace.clone();
            let trace = tokens.join(" | ");
            assert!(
                tokens.iter().all(|token| token != "keep-visible"),
                "open window took keep-visible; trace={trace}"
            );
            assert!(
                tokens
                    .iter()
                    .any(|token| token == "forward-gpui-display-change"),
                "open display change was not forwarded; trace={trace}"
            );
        }
    }

    fn send_nc(hwnd: HWND, msg: u32, hit: u32) {
        unsafe {
            let _ = SendMessageW(hwnd, msg, Some(WPARAM(hit as usize)), Some(LPARAM(0)));
        }
    }

    /// Minimized before sleep. Suspend and resume leave the gap open, then
    /// Windows restores the window without an `SC_*`.
    fn minimize_then_os_restore_during_gap(hwnd: HWND) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        prepare(hwnd, false);
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
        assert!(snap(hwnd).iconic, "probe did not minimize");
        send_without_resample(
            hwnd,
            &[
                (WM_POWERBROADCAST, PBT_APMSUSPEND),
                (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
            ],
        );
        assert!(
            super::shared().resume_gap,
            "suspend+resume did not open the gap"
        );
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        assert!(!snap(hwnd).iconic, "OS restore left the window iconic");
        assert!(
            super::shared().os_restored_iconic,
            "OS restore was not recorded"
        );
    }

    fn click_nc_button(hwnd: HWND, hit: u32) {
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_NCLBUTTONDOWN,
                Some(WPARAM(hit as usize)),
                Some(LPARAM(0)),
            );
            let _ = SendMessageW(
                hwnd,
                WM_NCLBUTTONUP,
                Some(WPARAM(hit as usize)),
                Some(LPARAM(0)),
            );
        }
    }

    fn send_without_resample(hwnd: HWND, messages: &[(u32, usize)]) {
        for (msg, wparam) in messages {
            // No prepare() and no apply_wake_frame: a minimized GPUI window
            // does not redraw (events.rs:175-177), so nothing may re-sample.
            unsafe {
                let _ = SendMessageW(hwnd, *msg, Some(WPARAM(*wparam)), Some(LPARAM(0)));
            }
        }
    }

    #[test]
    fn hwnd_minimized_wake_stays_iconic() {
        let _guard = test_lock();
        let probe = create_probe();
        for (label, order) in super::tests::wake_orders() {
            unsafe {
                let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
            }
            prepare(probe.hwnd, false);
            assert!(!snap(probe.hwnd).iconic, "probe was already minimized");
            unsafe {
                let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
            }
            assert!(
                snap(probe.hwnd).iconic,
                "{label}: SW_MINIMIZE did not minimize"
            );
            GPUI_SHOWS.store(0, Ordering::SeqCst);
            send_without_resample(probe.hwnd, &order);
            let after = snap(probe.hwnd);
            let shows = GPUI_SHOWS.load(Ordering::SeqCst);
            println!(
                "wake-seq hwnd min-from-normal {label} iconic={} visible={} gpui_shows={shows} rect={:?}",
                after.iconic, after.visible, after.rect
            );
            assert!(
                after.iconic,
                "{label}: minimized window was restored; gpui_shows={shows}"
            );
            assert_eq!(
                shows, 0,
                "{label}: minimized window forwarded WM_DISPLAYCHANGE; gpui_shows={shows}"
            );
        }
    }

    /// Cache says normal, but the HWND is iconic and no redraw will fix the
    /// cache. The live check at the display-change decision must win.
    #[test]
    fn hwnd_live_iconic_wins_over_stale_cache() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
        }
        {
            let mut state = super::shared();
            state.iconic = false;
            state.zoomed = false;
            state.visible = true;
            state.hidden_to_tray = false;
            state.resume_gap = false;
            state.gpui_show_calls = 0;
        }
        GPUI_SHOWS.store(0, Ordering::SeqCst);
        unsafe {
            let _ = SendMessageW(
                probe.hwnd,
                WM_DISPLAYCHANGE,
                Some(WPARAM(32)),
                Some(LPARAM(0)),
            );
        }
        let shows = GPUI_SHOWS.load(Ordering::SeqCst);
        assert!(
            snap(probe.hwnd).iconic,
            "live check did not keep the window iconic; gpui_shows={shows}"
        );
        assert_eq!(
            shows, 0,
            "stale normal cache forwarded a minimized window; gpui_shows={shows}"
        );
    }

    #[test]
    fn hwnd_maximized_wake_stays_zoomed() {
        let _guard = test_lock();
        let probe = create_probe();
        for (label, order) in super::tests::wake_orders() {
            unsafe {
                let _ = ShowWindow(probe.hwnd, SW_MAXIMIZE);
            }
            prepare(probe.hwnd, false);
            let before = snap(probe.hwnd);
            assert!(before.zoomed, "probe did not maximize");
            assert!(before.visible);
            let lines = drive(label, probe.hwnd, false, &order);
            assert_samples(&lines, Some(true), false, true, before.rect);
            assert_eq!(
                GPUI_SHOWS.load(Ordering::SeqCst),
                0,
                "GPUI ShowWindow(SW_SHOWNORMAL) ran; trace={}",
                lines.join(" || ")
            );
        }
    }

    #[test]
    fn hwnd_user_show_hide_after_wake_are_not_stuck() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_HIDE);
        }
        prepare(probe.hwnd, true);
        let hidden_lines = drive(
            "tray-then-user",
            probe.hwnd,
            true,
            &simulated_wake_messages(),
        );
        assert_samples(
            &hidden_lines,
            Some(false),
            false,
            false,
            snap(probe.hwnd).rect,
        );
        assert_eq!(GPUI_SHOWS.load(Ordering::SeqCst), 0);

        crate::tray::show_main_window_hwnd(probe.hwnd.0 as isize);
        remember_live_placement(probe.hwnd.0 as isize, false);
        let shown = snap(probe.hwnd);
        println!(
            "wake-seq hwnd user-show visible={} iconic={} zoomed={} rect={:?}",
            shown.visible, shown.iconic, shown.zoomed, shown.rect
        );
        assert!(shown.visible, "user show did not stick");
        let shows = GPUI_SHOWS.load(Ordering::SeqCst);
        unsafe {
            let _ = SendMessageW(
                probe.hwnd,
                WM_DISPLAYCHANGE,
                Some(WPARAM(32)),
                Some(LPARAM(0)),
            );
        }
        let after = snap(probe.hwnd);
        println!(
            "wake-seq hwnd user-show after-display visible={} rect={:?} gpui_shows={}",
            after.visible,
            after.rect,
            GPUI_SHOWS.load(Ordering::SeqCst)
        );
        assert!(
            after.visible,
            "display change hid the window the user showed"
        );
        assert_eq!(
            after.rect, shown.rect,
            "display change moved the shown window"
        );
        assert!(GPUI_SHOWS.load(Ordering::SeqCst) > shows);

        sync_tray_hidden(true);
        crate::tray::reassert_tray_hide(probe.hwnd.0 as isize);
        let hidden = snap(probe.hwnd);
        println!("wake-seq hwnd user-hide visible={}", hidden.visible);
        assert!(!hidden.visible, "user hide did not stick");
        let shows = GPUI_SHOWS.load(Ordering::SeqCst);
        unsafe {
            let _ = SendMessageW(
                probe.hwnd,
                WM_DISPLAYCHANGE,
                Some(WPARAM(32)),
                Some(LPARAM(0)),
            );
        }
        let after_hide = snap(probe.hwnd);
        println!(
            "wake-seq hwnd user-hide after-display visible={} gpui_shows={}",
            after_hide.visible,
            GPUI_SHOWS.load(Ordering::SeqCst)
        );
        assert!(!after_hide.visible, "display change undid the user hide");
        assert_eq!(
            GPUI_SHOWS.load(Ordering::SeqCst),
            shows,
            "GPUI ShowWindow(SW_SHOWNORMAL) ran after user hide"
        );
    }

    #[test]
    fn hwnd_tray_wake_user_show_resyncs_once_on_screen() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_HIDE);
        }
        prepare(probe.hwnd, true);
        let lines = drive(
            "tray-then-resync",
            probe.hwnd,
            true,
            &simulated_wake_messages(),
        );
        assert_samples(&lines, Some(false), false, false, snap(probe.hwnd).rect);
        assert_eq!(GPUI_SHOWS.load(Ordering::SeqCst), 0);
        assert!(
            super::shared().display_stale,
            "skip did not mark the GPUI display cache stale"
        );

        crate::tray::show_main_window_hwnd(probe.hwnd.0 as isize);
        let shown = snap(probe.hwnd);
        println!(
            "wake-seq hwnd resync visible={} iconic={} zoomed={} rect={:?} gpui_shows={} stale={}",
            shown.visible,
            shown.iconic,
            shown.zoomed,
            shown.rect,
            GPUI_SHOWS.load(Ordering::SeqCst),
            super::shared().display_stale
        );
        assert!(shown.visible, "user show did not stick");
        assert!(!shown.iconic, "resync minimized the window");
        assert!(!shown.zoomed, "resync maximized the window");
        assert_eq!(
            GPUI_SHOWS.load(Ordering::SeqCst),
            1,
            "user show did not replay exactly one GPUI display change"
        );
        assert!(
            !super::shared().display_stale,
            "resync left the GPUI display cache stale"
        );
        assert!(
            rect_inside_work_area(probe.hwnd),
            "shown window is off the work area; rect={:?}",
            shown.rect
        );
    }

    #[test]
    fn hwnd_off_monitor_show_clamps_onto_work_area() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_HIDE);
            let _ = SetWindowPos(
                probe.hwnd,
                None,
                -12000,
                -12000,
                400,
                200,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        let parked = snap(probe.hwnd);
        assert!(
            !rect_on_live_monitor(probe.hwnd),
            "precondition: probe rect should be off every monitor, got {:?}",
            parked.rect
        );
        prepare(probe.hwnd, true);
        let _lines = drive("off-monitor", probe.hwnd, true, &simulated_wake_messages());
        assert!(
            !snap(probe.hwnd).visible,
            "wake showed an off-monitor tray window"
        );
        assert_eq!(GPUI_SHOWS.load(Ordering::SeqCst), 0);
        crate::tray::show_main_window_hwnd(probe.hwnd.0 as isize);
        let shown = snap(probe.hwnd);
        println!(
            "wake-seq hwnd clamp visible={} rect={:?} gpui_shows={}",
            shown.visible,
            shown.rect,
            GPUI_SHOWS.load(Ordering::SeqCst)
        );
        assert!(shown.visible, "show left the window hidden");
        assert!(
            rect_inside_work_area(probe.hwnd),
            "off-monitor rect was not clamped onto the work area; rect={:?}",
            shown.rect
        );
        assert_eq!(shown.rect.2 - shown.rect.0, 400, "clamp changed the width");
        assert_eq!(shown.rect.3 - shown.rect.1, 200, "clamp changed the height");
        assert_eq!(GPUI_SHOWS.load(Ordering::SeqCst), 1);
        assert!(!super::shared().display_stale);
    }

    #[test]
    fn hwnd_maximized_user_show_stays_zoomed_same_rect() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_MAXIMIZE);
        }
        prepare(probe.hwnd, false);
        let before = snap(probe.hwnd);
        assert!(before.zoomed, "probe did not maximize");
        let _lines = drive(
            "max-then-show",
            probe.hwnd,
            false,
            &simulated_wake_messages(),
        );
        assert_eq!(GPUI_SHOWS.load(Ordering::SeqCst), 0);
        assert!(super::shared().display_stale);
        crate::tray::show_main_window_hwnd(probe.hwnd.0 as isize);
        let after = snap(probe.hwnd);
        println!(
            "wake-seq hwnd max-show zoomed={} rect={:?} gpui_shows={} stale={}",
            after.zoomed,
            after.rect,
            GPUI_SHOWS.load(Ordering::SeqCst),
            super::shared().display_stale
        );
        assert!(after.zoomed, "user show unmaximized the window");
        assert_eq!(
            after.rect, before.rect,
            "user show moved the maximized window"
        );
        assert!(after.visible);
        assert_eq!(
            GPUI_SHOWS.load(Ordering::SeqCst),
            0,
            "resync ran ShowWindow(SW_SHOWNORMAL) on a zoomed window"
        );
        assert!(
            super::shared().display_stale,
            "zoomed window cleared the stale bit without a resync"
        );
    }

    #[test]
    fn hwnd_restore_off_monitor_normal_position_is_clamped() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        clear_placement_before_show();
        let parked = RECT {
            left: -12000,
            top: -8000,
            right: -11600,
            bottom: -7800,
        };
        unsafe {
            let mut place = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..WINDOWPLACEMENT::default()
            };
            GetWindowPlacement(probe.hwnd, &mut place).expect("GetWindowPlacement");
            place.rcNormalPosition = parked;
            SetWindowPlacement(probe.hwnd, &place).expect("SetWindowPlacement");
            let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
        }
        assert!(snap(probe.hwnd).iconic, "probe did not minimize");
        crate::tray::show_main_window_hwnd(probe.hwnd.0 as isize);
        let shown = snap(probe.hwnd);
        println!(
            "wake-seq hwnd restore-clamp iconic={} visible={} rect={:?}",
            shown.iconic, shown.visible, shown.rect
        );
        assert!(shown.visible, "restore left the window hidden");
        assert!(!shown.iconic, "restore left the window minimized");
        assert!(
            rect_inside_work_area(probe.hwnd),
            "off-monitor normal position was restored; rect={:?}",
            shown.rect
        );
        assert_ne!(
            shown.rect.0, parked.left,
            "restore kept the off-monitor left edge"
        );
        let before_show =
            placement_before_show().expect("placement was not sampled before ShowWindow");
        assert_ne!(
            before_show.0, parked.left,
            "pre-restore rcNormalPosition kept the off-monitor left edge"
        );
    }

    /// A subclass installed after ours must see a forwarded message exactly
    /// once. A wndproc that calls itself instead of DefSubclassProc loops.
    #[test]
    fn hwnd_second_subclass_forward_does_not_loop() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        static CALLS: AtomicU32 = AtomicU32::new(0);
        CALLS.store(0, Ordering::SeqCst);
        unsafe extern "system" fn outer(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
            _id: usize,
            _data: usize,
        ) -> windows::Win32::Foundation::LRESULT {
            let n = CALLS.fetch_add(1, Ordering::SeqCst);
            if n >= 32 {
                return windows::Win32::Foundation::LRESULT(0);
            }
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
        unsafe {
            assert!(
                SetWindowSubclass(probe.hwnd, Some(outer), 0x4F55_5445, 0).as_bool(),
                "outer subclass was not installed"
            );
        }
        GPUI_SHOWS.store(0, Ordering::SeqCst);
        unsafe {
            let _ = SendMessageW(
                probe.hwnd,
                WM_DISPLAYCHANGE,
                Some(WPARAM(32)),
                Some(LPARAM(0)),
            );
        }
        let calls = CALLS.load(Ordering::SeqCst);
        let shows = GPUI_SHOWS.load(Ordering::SeqCst);
        println!("wake-seq hwnd subclass-chain calls={calls} gpui_shows={shows}");
        unsafe {
            let _ = RemoveWindowSubclass(probe.hwnd, Some(outer), 0x4F55_5445);
        }
        assert!(
            calls < 32,
            "forwarded message looped through the outer subclass; calls={calls}"
        );
        assert!(calls >= 1, "outer subclass was never called");
        assert_eq!(
            shows, 1,
            "forwarded display change did not reach GPUI once; gpui_shows={shows} calls={calls}"
        );
    }

    #[test]
    fn hwnd_user_restore_after_display_change_first_is_not_reminimized() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
        }
        assert!(snap(probe.hwnd).iconic, "probe did not minimize");
        let wake = [
            (WM_POWERBROADCAST, PBT_APMSUSPEND),
            (WM_DISPLAYCHANGE, 32),
            (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
            (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND),
            (WM_POWERBROADCAST, PBT_APMRESUMECRITICAL),
        ];
        send_without_resample(probe.hwnd, &wake);
        reset_sw_minimize_repairs();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_RESTORE);
        }
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        let after = snap(probe.hwnd);
        let repairs = sw_minimize_repairs();
        assert!(
            !after.iconic,
            "user restore was re-minimized; sw_minimize={repairs}"
        );
        assert_eq!(
            repairs, 0,
            "user restore was re-minimized; sw_minimize={repairs}"
        );
    }

    #[test]
    fn hwnd_user_minimize_after_wake_stays_iconic() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        let wake = [
            (WM_POWERBROADCAST, PBT_APMSUSPEND),
            (WM_DISPLAYCHANGE, 32),
            (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
            (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND),
        ];
        send_without_resample(probe.hwnd, &wake);
        GPUI_SHOWS.store(0, Ordering::SeqCst);
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
        }
        assert!(snap(probe.hwnd).iconic, "user minimize did not stick");
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        let shows = GPUI_SHOWS.load(Ordering::SeqCst);
        assert!(
            snap(probe.hwnd).iconic,
            "user minimize after wake was restored; gpui_shows={shows}"
        );
        assert_eq!(
            shows, 0,
            "user minimize after wake was restored; gpui_shows={shows}"
        );
    }

    #[test]
    fn hwnd_os_clear_zoom_during_gap_is_maximized_again() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_MAXIMIZE);
        }
        prepare(probe.hwnd, false);
        assert!(snap(probe.hwnd).zoomed, "probe did not maximize");
        send_without_resample(probe.hwnd, &[(WM_POWERBROADCAST, PBT_APMSUSPEND)]);
        assert!(super::shared().resume_gap, "suspend did not open the gap");
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        assert!(
            !snap(probe.hwnd).zoomed,
            "zoom was not cleared under the hook"
        );
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        assert!(snap(probe.hwnd).zoomed, "wake left the window unzoomed");
    }

    #[test]
    fn hwnd_taskbar_restore_clamps_off_monitor_normal_position() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        clear_placement_before_show();
        let parked = RECT {
            left: -12000,
            top: -8000,
            right: -11600,
            bottom: -7800,
        };
        unsafe {
            let mut place = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..WINDOWPLACEMENT::default()
            };
            GetWindowPlacement(probe.hwnd, &mut place).expect("GetWindowPlacement");
            place.rcNormalPosition = parked;
            SetWindowPlacement(probe.hwnd, &place).expect("SetWindowPlacement");
            let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
            let _ = SendMessageW(
                probe.hwnd,
                WM_SYSCOMMAND,
                Some(WPARAM(SC_RESTORE)),
                Some(LPARAM(0)),
            );
        }
        let before_show =
            placement_before_show().expect("placement was not sampled before ShowWindow");
        assert_ne!(
            before_show.0, parked.left,
            "taskbar restore kept the off-monitor left edge"
        );
        let shown = snap(probe.hwnd);
        assert!(shown.visible, "taskbar restore left the window hidden");
        assert!(!shown.iconic, "taskbar restore left the window minimized");
        assert!(
            rect_inside_work_area(probe.hwnd),
            "taskbar restore kept the off-monitor left edge; rect={:?}",
            shown.rect
        );
    }

    #[test]
    fn hwnd_subclass_installs_once() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        reset_subclass_installs();
        prepare(probe.hwnd, false);
        for _ in 0..8 {
            let _ = apply_wake_frame(probe.hwnd.0 as isize, false);
        }
        assert_eq!(
            subclass_installs(),
            1,
            "SetWindowSubclass ran more than once across frames"
        );
    }

    #[test]
    fn hwnd_live_iconic_wins_after_gap_timeout() {
        let _guard = test_lock();
        set_test_monotonic_ms(Some(0));
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                set_test_monotonic_ms(None);
            }
        }
        let _clock = Guard;
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        send_without_resample(probe.hwnd, &[(WM_POWERBROADCAST, PBT_APMSUSPEND)]);
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
        }
        assert!(snap(probe.hwnd).iconic, "probe did not minimize");
        {
            let mut state = super::shared();
            assert!(
                state.os_minimized_normal,
                "observe_os_size recorded no OS minimize"
            );
            state.iconic = false;
            state.zoomed = false;
            state.visible = true;
            state.hidden_to_tray = false;
            // The minimize above set os_*. The timeout has to clear it.
            state.resume_gap = true;
            state.gap_deadline_ms = Some(0);
            state.wake_cycle = 1;
            state.gap_closed_cycle = 0;
        }
        set_test_monotonic_ms(Some(RESUME_GAP_TIMEOUT_MS));
        GPUI_SHOWS.store(0, Ordering::SeqCst);
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        {
            let state = super::shared();
            assert!(
                !state.os_minimized_normal && !state.os_restored_iconic && !state.os_cleared_zoom,
                "timeout left os_minimized_normal set"
            );
        }
        let shows = GPUI_SHOWS.load(Ordering::SeqCst);
        assert!(
            snap(probe.hwnd).iconic,
            "live check did not keep the window iconic after the gap timed out; gpui_shows={shows}"
        );
        assert_eq!(
            shows, 0,
            "stale normal cache forwarded a minimized window after the gap timed out; gpui_shows={shows}"
        );
    }

    /// `SW_RESTORE` from the gap repair clamps `rcNormalPosition` first.
    /// Deleting that clamp leaves the parked left edge in the pre-show sample.
    #[test]
    fn hwnd_gap_restore_clamps_off_monitor_normal_position() {
        let _guard = test_lock();
        set_test_monotonic_ms(Some(0));
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                set_test_monotonic_ms(None);
            }
        }
        let _clock = Guard;
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        clear_placement_before_show();
        send_without_resample(probe.hwnd, &[(WM_POWERBROADCAST, PBT_APMSUSPEND)]);
        let parked = RECT {
            left: -12000,
            top: -8000,
            right: -11600,
            bottom: -7800,
        };
        unsafe {
            let mut place = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..WINDOWPLACEMENT::default()
            };
            GetWindowPlacement(probe.hwnd, &mut place).expect("GetWindowPlacement");
            place.rcNormalPosition = parked;
            SetWindowPlacement(probe.hwnd, &place).expect("SetWindowPlacement");
            let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
        }
        assert!(
            super::shared().os_minimized_normal,
            "observe_os_size recorded no OS minimize"
        );
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        let before_show =
            placement_before_show().expect("placement was not sampled before ShowWindow");
        assert_ne!(
            before_show.0, parked.left,
            "gap SW_RESTORE kept the off-monitor left edge"
        );
        let shown = snap(probe.hwnd);
        assert!(shown.visible, "gap restore left the window hidden");
        assert!(!shown.iconic, "gap restore left the window minimized");
        assert!(
            rect_inside_work_area(probe.hwnd),
            "gap SW_RESTORE kept the off-monitor left edge; rect={:?}",
            shown.rect
        );
    }

    #[test]
    fn hwnd_later_display_change_keeps_the_live_minimize() {
        let _guard = test_lock();
        set_test_monotonic_ms(Some(0));
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                set_test_monotonic_ms(None);
            }
        }
        let _clock = Guard;
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        send_without_resample(
            probe.hwnd,
            &[
                (WM_POWERBROADCAST, PBT_APMSUSPEND),
                (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
            ],
        );
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
        }
        assert!(
            super::shared().os_minimized_normal,
            "observe_os_size recorded no OS minimize"
        );
        assert!(snap(probe.hwnd).iconic, "probe did not minimize");
        set_test_monotonic_ms(Some(RESUME_GAP_TIMEOUT_MS));
        send_without_resample(probe.hwnd, &[(WM_ACTIVATEAPP, 1)]);
        assert!(
            !super::shared().os_minimized_normal,
            "timeout left os_minimized_normal set"
        );
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        assert!(
            snap(probe.hwnd).iconic,
            "later display change repaired away the live minimize"
        );
    }

    #[test]
    fn hwnd_non_sc_restore_is_not_reminimized_after_timeout() {
        let _guard = test_lock();
        set_test_monotonic_ms(Some(0));
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                set_test_monotonic_ms(None);
            }
        }
        let _clock = Guard;
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
        }
        assert!(snap(probe.hwnd).iconic, "probe did not minimize");
        send_without_resample(
            probe.hwnd,
            &[
                (WM_POWERBROADCAST, PBT_APMSUSPEND),
                (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
            ],
        );
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_RESTORE);
        }
        assert!(
            !snap(probe.hwnd).iconic,
            "non-SC restore left the window iconic"
        );
        assert!(
            super::shared().os_restored_iconic,
            "observe_os_size recorded no OS restore"
        );
        set_test_monotonic_ms(Some(RESUME_GAP_TIMEOUT_MS));
        send_without_resample(probe.hwnd, &[(WM_ACTIVATEAPP, 1)]);
        assert!(
            !super::shared().os_restored_iconic,
            "timeout left os_restored_iconic set"
        );
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        assert!(
            !snap(probe.hwnd).iconic,
            "display change after timeout re-minimized a non-SC restore"
        );
    }

    /// Caption clicks are `WM_NCLBUTTONDOWN`/`UP`, not `SC_*`. GPUI's
    /// `ShowWindowAsync` on mouse-up must not be undone by the next
    /// display change. Fails on 43b7a5e4 at `title-bar HTMINBUTTON was undone`.
    #[test]
    fn hwnd_nc_min_button_during_the_gap_stays_iconic() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        send_without_resample(probe.hwnd, &[(WM_POWERBROADCAST, PBT_APMSUSPEND)]);
        click_nc_button(probe.hwnd, HTMINBUTTON);
        assert!(snap(probe.hwnd).iconic, "HTMINBUTTON did not minimize");
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        let after = snap(probe.hwnd);
        assert!(after.iconic, "title-bar HTMINBUTTON was undone");
        assert!(!after.zoomed, "title-bar HTMINBUTTON was undone");
    }

    #[test]
    fn hwnd_nc_max_button_during_the_gap_stays_zoomed() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        prepare(probe.hwnd, false);
        assert!(!snap(probe.hwnd).zoomed, "probe started zoomed");
        send_without_resample(probe.hwnd, &[(WM_POWERBROADCAST, PBT_APMSUSPEND)]);
        click_nc_button(probe.hwnd, HTMAXBUTTON);
        assert!(snap(probe.hwnd).zoomed, "HTMAXBUTTON did not maximize");
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        let after = snap(probe.hwnd);
        assert!(after.zoomed, "title-bar HTMAXBUTTON was undone");
        assert!(!after.iconic, "title-bar HTMAXBUTTON was undone");
    }

    #[test]
    fn hwnd_nc_max_button_restore_during_the_gap_stays_restored() {
        let _guard = test_lock();
        let probe = create_probe();
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_MAXIMIZE);
        }
        prepare(probe.hwnd, false);
        assert!(snap(probe.hwnd).zoomed, "probe did not start maximized");
        send_without_resample(probe.hwnd, &[(WM_POWERBROADCAST, PBT_APMSUSPEND)]);
        click_nc_button(probe.hwnd, HTMAXBUTTON);
        assert!(!snap(probe.hwnd).zoomed, "HTMAXBUTTON did not restore");
        send_without_resample(probe.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        let after = snap(probe.hwnd);
        assert!(!after.zoomed, "title-bar HTMAXBUTTON restore was undone");
        assert!(!after.iconic, "title-bar HTMAXBUTTON restore was undone");
    }

    /// A press that starts on a caption button and ends elsewhere, or a
    /// mouse-up with no mouse-down, is not a click. GPUI does not call
    /// `ShowWindowAsync`. The wake repair must still run.
    /// Fails on 4487ea41 at `aborted title-bar press dropped the wake repair`.
    #[test]
    fn hwnd_nc_aborted_press_keeps_the_wake_repair() {
        let _guard = test_lock();
        let aborted = create_probe();
        minimize_then_os_restore_during_gap(aborted.hwnd);
        send_nc(aborted.hwnd, WM_NCLBUTTONDOWN, HTMAXBUTTON);
        send_nc(aborted.hwnd, WM_NCLBUTTONUP, HTCAPTION);
        assert!(
            !snap(aborted.hwnd).iconic,
            "aborted press changed the window"
        );
        send_without_resample(aborted.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        assert!(
            snap(aborted.hwnd).iconic,
            "aborted title-bar press dropped the wake repair"
        );

        let stray = create_probe();
        minimize_then_os_restore_during_gap(stray.hwnd);
        send_nc(stray.hwnd, WM_NCLBUTTONUP, HTMINBUTTON);
        assert!(!snap(stray.hwnd).iconic, "stray up changed the window");
        send_without_resample(stray.hwnd, &[(WM_DISPLAYCHANGE, 32)]);
        assert!(
            snap(stray.hwnd).iconic,
            "aborted title-bar press dropped the wake repair"
        );
    }

    #[test]
    fn hwnd_failed_subclass_still_rehides_tray_window() {
        let _guard = test_lock();
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                force_subclass_failure(false);
            }
        }
        let _fail = Guard;
        let probe = create_probe();
        force_subclass_failure(true);
        let raw = probe.hwnd.0 as isize;
        assert!(
            !install_wake_hook(raw),
            "forced subclass failure was reported as installed"
        );
        assert_ne!(
            installed_hwnd_for_test(),
            raw,
            "failed SetWindowSubclass was stored as installed"
        );
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
        }
        assert!(snap(probe.hwnd).visible, "probe did not show");
        {
            let mut state = super::shared();
            *state = ResumeState::tray_hidden();
        }
        let _ = apply_wake_frame(raw, true);
        assert!(
            !snap(probe.hwnd).visible,
            "failed subclass left a tray-hidden window visible"
        );
    }
}

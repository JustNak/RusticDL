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
//! `IsWindowVisible` again at the display-change decision. From
//! `PBT_APMSUSPEND` or a resume broadcast until that first display change,
//! size messages are Windows moving the window, not the user, and they do
//! not replace the placement recorded before suspend.

// Win32 ids and the message handler run from the Windows hook and from tests.
// Linux release builds still link tray-flag sync and the frame sampler.
#![cfg_attr(not(any(windows, test)), allow(dead_code))]

use std::sync::{Mutex, MutexGuard};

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
    /// Suspend through the first post-resume display change. Size messages in
    /// this window are the OS re-enumerating monitors, not the user.
    pub resume_gap: bool,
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

/// Record one Win32 message. Display-change visibility follows
/// [`gpui_display_change_action`]; power, activate, and device-lost do not
/// change placement.
pub fn handle_lifecycle_message(state: &mut ResumeState, msg: u32, wparam: usize) {
    match (msg, wparam) {
        (WM_POWERBROADCAST, PBT_APMSUSPEND) => {
            state.resume_gap = true;
            push_token(state, "WM_POWERBROADCAST PBT_APMSUSPEND");
            push_token(state, "placement-frozen");
        }
        (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC) => {
            state.resume_gap = true;
            push_token(state, "WM_POWERBROADCAST PBT_APMRESUMEAUTOMATIC");
            push_token(state, "placement-frozen");
        }
        (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND) => {
            state.resume_gap = true;
            push_token(state, "WM_POWERBROADCAST PBT_APMRESUMESUSPEND");
            push_token(state, "placement-frozen");
        }
        (WM_POWERBROADCAST, other) => {
            push_token(state, &format!("WM_POWERBROADCAST {other:#06x}"));
        }
        (WM_SIZE, kind) => {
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
            // including a restore, is the user's again.
            state.resume_gap = false;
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
                    // gpui 0.2.2 events.rs:843. Only a normal open window
                    // reaches here. SW_SHOWNORMAL keeps that window shown and
                    // does not change its restored rect. Forwarding is also
                    // the resync: events.rs:835-852 runs and the bit clears.
                    state.display_stale = false;
                    push_token(state, "forward-gpui-display-change");
                    push_token(state, "gpui-sw-shownormal");
                    state.gpui_show_calls = state.gpui_show_calls.saturating_add(1);
                    state.visible = true;
                    push_token(state, "visible=true");
                }
            }
        }
        _ => {}
    }
}

/// Messages for one simulated wake, in the order Windows delivers them.
#[cfg(test)]
pub fn simulated_wake_messages() -> [(u32, usize); 5] {
    [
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
        MONITOR_DEFAULTTONULL,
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
    // SAFETY: `rect` is the window rectangle just read. DEFAULTTONULL returns
    // an invalid monitor when that rectangle hits none.
    if unsafe { !MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).is_invalid() } {
        return;
    }
    // SAFETY: same rectangle. DEFAULTTONEAREST always yields a monitor when
    // any display is attached.
    let nearest = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
    if nearest.is_invalid() {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    // SAFETY: `info.cbSize` is set. GetMonitorInfoW fills `rcWork`.
    if unsafe { !GetMonitorInfoW(nearest, &mut info).as_bool() } {
        return;
    }
    let work = info.rcWork;
    let clamped = clamp_rect_to_work_area(current, (work.left, work.top, work.right, work.bottom));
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
        MONITOR_DEFAULTTONULL,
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
    // SAFETY: `screen_rect` is a local copy of the restored position.
    if unsafe { !MonitorFromRect(&screen_rect, MONITOR_DEFAULTTONULL).is_invalid() } {
        return;
    }
    // SAFETY: same local rectangle. DEFAULTTONEAREST picks a monitor when one exists.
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
    let work = info.rcWork;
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

/// Forward one `WM_DISPLAYCHANGE` so GPUI runs `events.rs:835-852`.
/// No-op unless [`display_resync_ready`].
#[cfg(windows)]
pub fn replay_stale_display_if_normal(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let ready = display_resync_ready(&shared());
    if !ready {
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
/// that became visible, sample placement outside the resume gap, then resync
/// a stale display only when the window is already normal.
pub fn apply_wake_frame(hwnd: isize, tray_hidden: bool) -> RenderTrayDecision {
    install_wake_hook(hwnd);
    let decision = take_shared_render_decision(tray_hidden);
    if decision == RenderTrayDecision::Rehide {
        crate::tray::reassert_tray_hide(hwnd);
    }
    remember_live_placement(hwnd, tray_hidden);
    sync_shown_window_display(hwnd);
    decision
}

/// A user show or hide ends the resume freeze so the action is recorded.
#[cfg(windows)]
pub fn end_resume_gap() {
    shared().resume_gap = false;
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

#[cfg(windows)]
mod wake_hook {
    use super::{
        gpui_display_change_action, handle_lifecycle_message, shared, GpuiDisplayChange,
        WM_ACTIVATEAPP, WM_DISPLAYCHANGE, WM_GPUI_GPU_DEVICE_LOST, WM_NCDESTROY, WM_POWERBROADCAST,
        WM_SIZE, WM_WINDOWPOSCHANGED,
    };
    use std::sync::atomic::{AtomicIsize, Ordering};

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, IsZoomed, ShowWindow, SW_MINIMIZE,
    };

    /// Stable subclass id. A second `SetWindowSubclass` with this id fails,
    /// which is how "installed once" is enforced.
    const SUBCLASS_ID: usize = 0x5253_5443;

    /// HWND currently subclassed. Not a wndproc cache: it only skips a repeat
    /// install. Cleared from `WM_NCDESTROY`.
    static INSTALLED_HWND: AtomicIsize = AtomicIsize::new(0);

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
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        // SAFETY: `wake_subclass_proc` matches SUBCLASSPROC and outlives the
        // window. The id is unique to this hook. Failure means this id is
        // already attached, which we treat as installed.
        let ok =
            unsafe { SetWindowSubclass(hwnd, Some(wake_subclass_proc), SUBCLASS_ID, 0).as_bool() };
        if ok {
            INSTALLED_HWND.store(hwnd_raw, Ordering::SeqCst);
        }
        ok || INSTALLED_HWND.load(Ordering::SeqCst) == hwnd_raw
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
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        let wp = wparam.0;
        if msg == WM_SIZE
            || msg == WM_POWERBROADCAST
            || msg == WM_ACTIVATEAPP
            || msg == WM_GPUI_GPU_DEVICE_LOST
        {
            let mut state = shared();
            handle_lifecycle_message(&mut state, msg, wp);
        }
        if msg == WM_WINDOWPOSCHANGED {
            note_window_pos(lparam);
        }
        if msg == WM_DISPLAYCHANGE {
            let (action, reminimize) = {
                let mut state = shared();
                // Live placement wins outside the resume gap. Inside the gap
                // the cache is the user's pre-sleep placement; Windows may
                // already have minimized or restored the HWND.
                if !state.resume_gap && !state.hidden_to_tray {
                    // SAFETY: queries on the window we are subclassing. They
                    // do not dispatch WM_DISPLAYCHANGE.
                    let iconic = unsafe { IsIconic(hwnd).as_bool() };
                    let zoomed = unsafe { IsZoomed(hwnd).as_bool() };
                    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
                    state.iconic = iconic;
                    state.zoomed = zoomed && !iconic;
                    state.visible = visible || iconic;
                }
                let action = gpui_display_change_action(&state);
                // SAFETY: same window. Used only to see if Windows already
                // undid a minimized placement during the resume gap.
                let live_iconic = unsafe { IsIconic(hwnd).as_bool() };
                let reminimize = action == GpuiDisplayChange::SkipShow
                    && state.iconic
                    && !state.hidden_to_tray
                    && !live_iconic;
                handle_lifecycle_message(&mut state, msg, wp);
                (action, reminimize)
            };
            if action == GpuiDisplayChange::SkipShow {
                if reminimize {
                    // SAFETY: the user minimized before suspend and Windows
                    // restored the HWND during the gap. SW_MINIMIZE puts that
                    // placement back without GPUI's SW_SHOWNORMAL.
                    let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
                }
                return LRESULT(0);
            }
            // events.rs:843 runs in the next procedure. SW_SHOWNORMAL can
            // leave the restored rect off the monitor GPUI just attached.
            // SAFETY: DefSubclassProc is the required way to forward a
            // subclassed message. It does not call this procedure again.
            let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            super::move_onto_nearest_monitor_if_normal(hwnd.0 as isize);
            return result;
        }
        // SAFETY: every message we do not consume continues down the chain.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    fn note_window_pos(lparam: LPARAM) {
        if lparam.0 == 0 {
            return;
        }
        let mut state = shared();
        if state.resume_gap || state.hidden_to_tray {
            return;
        }
        // SAFETY: for WM_WINDOWPOSCHANGED, lparam is a pointer to WINDOWPOS
        // that stays valid for this call.
        let pos = unsafe { &*(lparam.0 as *const WindowPos) };
        if (pos.flags & (SWP_NOMOVE | SWP_NOSIZE)) == (SWP_NOMOVE | SWP_NOSIZE) {
            return;
        }
        state.rect = (
            pos.x,
            pos.y,
            pos.x.saturating_add(pos.cx),
            pos.y.saturating_add(pos.cy),
        );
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
                    (WM_DISPLAYCHANGE, 32),
                    (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
                    (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND),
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
}

#[cfg(all(test, windows))]
mod hwnd_wake {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::MutexGuard;

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        MONITOR_DEFAULTTONULL,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowPlacement, GetWindowRect,
        IsIconic, IsWindowVisible, IsZoomed, RegisterClassW, SendMessageW, SetWindowPlacement,
        SetWindowPos, ShowWindow, UnregisterClassW, CS_HREDRAW, CS_VREDRAW, SWP_NOACTIVATE,
        SWP_NOZORDER, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_SHOWNORMAL, WINDOWPLACEMENT, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };

    static GPUI_SHOWS: AtomicU32 = AtomicU32::new(0);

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
        GPUI_SHOWS.store(0, Ordering::SeqCst);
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
}

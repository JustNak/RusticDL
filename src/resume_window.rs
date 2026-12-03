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
    pub rect: (i32, i32, i32, i32),
    pub trace: Vec<String>,
}

impl ResumeState {
    pub fn tray_hidden() -> Self {
        Self {
            hidden_to_tray: true,
            iconic: false,
            zoomed: false,
            visible: false,
            gpui_show_calls: 0,
            rect: (40, 40, 360, 240),
            trace: Vec::new(),
        }
    }

    fn shown() -> Self {
        Self {
            hidden_to_tray: false,
            iconic: false,
            zoomed: false,
            visible: true,
            gpui_show_calls: 0,
            rect: (40, 40, 360, 240),
            trace: Vec::new(),
        }
    }

    fn minimized() -> Self {
        Self {
            hidden_to_tray: false,
            iconic: true,
            zoomed: false,
            visible: true,
            gpui_show_calls: 0,
            rect: (-32000, -32000, -31840, -31910),
            trace: Vec::new(),
        }
    }

    fn maximized() -> Self {
        Self {
            hidden_to_tray: false,
            iconic: false,
            zoomed: true,
            visible: true,
            gpui_show_calls: 0,
            rect: (0, 0, 1920, 1080),
            trace: Vec::new(),
        }
    }
}

fn push_token(state: &mut ResumeState, token: &str) {
    if state.trace.last().map(String::as_str) == Some(token) {
        return;
    }
    if state.trace.len() >= 64 {
        state.trace.remove(0);
    }
    state.trace.push(token.to_string());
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
        (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC) => {
            push_token(state, "WM_POWERBROADCAST PBT_APMRESUMEAUTOMATIC");
        }
        (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND) => {
            push_token(state, "WM_POWERBROADCAST PBT_APMRESUMESUSPEND");
        }
        (WM_POWERBROADCAST, other) => {
            push_token(state, &format!("WM_POWERBROADCAST {other:#06x}"));
        }
        (WM_ACTIVATEAPP, active) => {
            push_token(state, &format!("WM_ACTIVATEAPP {active}"));
        }
        (WM_GPUI_GPU_DEVICE_LOST, _) => {
            push_token(state, "WM_GPUI_GPU_DEVICE_LOST");
        }
        (WM_DISPLAYCHANGE, _) => {
            push_token(state, "WM_DISPLAYCHANGE");
            match gpui_display_change_action(state) {
                GpuiDisplayChange::SkipShow => {
                    push_token(state, "skip-gpui-sw-shownormal");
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
                    // does not change its restored rect.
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
    static STATE: Mutex<ResumeState> = Mutex::new(ResumeState {
        hidden_to_tray: false,
        iconic: false,
        zoomed: false,
        visible: true,
        gpui_show_calls: 0,
        rect: (0, 0, 0, 0),
        trace: Vec::new(),
    });
    STATE.lock().unwrap_or_else(|err| err.into_inner())
}

/// Tray intent for the hook. Hide clears iconic/zoomed so a later show is a
/// normal open window. Show does not invent a minimized or maximized state.
pub fn sync_tray_hidden(hidden: bool) {
    let mut state = shared();
    state.hidden_to_tray = hidden;
    if hidden {
        state.iconic = false;
        state.zoomed = false;
    }
}

/// Remember iconic/zoomed from the live HWND. Called from the frame, never
/// from `WM_DISPLAYCHANGE`, so wake does not treat an OS minimize during
/// re-enumeration as the user's minimized placement.
pub fn remember_live_placement(hwnd: isize, tray_hidden: bool) {
    let mut state = shared();
    state.hidden_to_tray = tray_hidden;
    if tray_hidden {
        state.iconic = false;
        state.zoomed = false;
        return;
    }
    #[cfg(windows)]
    if hwnd != 0 {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsZoomed};

        let handle = HWND(hwnd as *mut core::ffi::c_void);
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

/// Render pass: read the hook's trace state and decide. Does not show.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn take_shared_render_decision(app_hidden_to_tray: bool) -> RenderTrayDecision {
    let mut state = shared();
    render_decision_from_state(&mut state, app_hidden_to_tray)
}

/// Apply one frame to `hwnd` using the same decision as the GPUI render pass.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn apply_frame(hwnd: isize, tray_hidden: bool) -> RenderTrayDecision {
    let decision = take_shared_render_decision(tray_hidden);
    if decision == RenderTrayDecision::Rehide {
        crate::tray::reassert_tray_hide(hwnd);
    }
    decision
}

/// Subclass the main HWND so display-change reaches [`handle_lifecycle_message`]
/// before GPUI.
pub fn install_wake_hook(hwnd: isize) {
    #[cfg(windows)]
    wake_hook::install(hwnd);
    #[cfg(not(windows))]
    {
        let _ = hwnd;
    }
}

#[cfg(windows)]
mod wake_hook {
    use super::{
        gpui_display_change_action, handle_lifecycle_message, shared, GpuiDisplayChange,
        WM_ACTIVATEAPP, WM_DISPLAYCHANGE, WM_GPUI_GPU_DEVICE_LOST, WM_POWERBROADCAST,
    };
    use std::sync::atomic::{AtomicIsize, Ordering};

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, SetWindowLongPtrW, GWLP_WNDPROC,
    };

    static HOOK_HWND: AtomicIsize = AtomicIsize::new(0);
    static PREV_PROC: AtomicIsize = AtomicIsize::new(0);

    pub(super) fn install(hwnd_raw: isize) {
        if hwnd_raw == 0 || HOOK_HWND.load(Ordering::SeqCst) == hwnd_raw {
            return;
        }
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let ours = wake_wnd_proc as *const () as isize;
            let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, ours);
            if prev == 0 || prev == ours {
                return;
            }
            PREV_PROC.store(prev, Ordering::SeqCst);
            HOOK_HWND.store(hwnd_raw, Ordering::SeqCst);
        }
    }

    unsafe extern "system" fn wake_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let wp = wparam.0;
        if msg == WM_POWERBROADCAST || msg == WM_ACTIVATEAPP || msg == WM_GPUI_GPU_DEVICE_LOST {
            let mut state = shared();
            handle_lifecycle_message(&mut state, msg, wp);
        }
        if msg == WM_DISPLAYCHANGE {
            let action = {
                let mut state = shared();
                let action = gpui_display_change_action(&state);
                handle_lifecycle_message(&mut state, msg, wp);
                action
            };
            if action == GpuiDisplayChange::SkipShow {
                return LRESULT(0);
            }
        }
        call_prev(PREV_PROC.load(Ordering::SeqCst), hwnd, msg, wparam, lparam)
    }

    fn call_prev(
        prev_bits: isize,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if prev_bits == 0 {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let prev: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
            unsafe { std::mem::transmute(prev_bits) };
        unsafe { CallWindowProcW(Some(prev), hwnd, msg, wparam, lparam) }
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
            }
        }
    }

    #[test]
    fn minimized_wake_stays_iconic() {
        for (label, order) in wake_orders() {
            let mut state = ResumeState::minimized();
            let rect = state.rect;
            println!(
                "wake-seq min {label} before iconic={} visible={} rect={rect:?}",
                state.iconic, state.visible
            );
            for (msg, wparam) in order {
                handle_lifecycle_message(&mut state, msg, wparam);
                let trace = state.trace.join(" | ");
                println!(
                    "wake-seq min {label} after-msg {msg:#06x} iconic={} visible={} shows={} rect={:?} trace={trace}",
                    state.iconic, state.visible, state.gpui_show_calls, state.rect
                );
                assert!(
                    state
                        .trace
                        .iter()
                        .all(|token| token != "gpui-sw-shownormal"),
                    "GPUI ShowWindow(SW_SHOWNORMAL) ran; trace={trace}"
                );
                assert!(state.iconic, "minimized window was restored; trace={trace}");
                assert_eq!(state.rect, rect, "minimized rect changed; trace={trace}");
                let decision = render_decision_from_state(&mut state, false);
                let trace = state.trace.join(" | ");
                println!(
                    "wake-seq min {label} after-frame decision={decision:?} iconic={} visible={} trace={trace}",
                    state.iconic, state.visible
                );
                assert_ne!(decision, RenderTrayDecision::Rehide);
                assert!(
                    state.iconic,
                    "frame restored a minimized window; trace={trace}"
                );
                assert_eq!(
                    state.gpui_show_calls, 0,
                    "GPUI ShowWindow ran; trace={trace}"
                );
            }
        }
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
    use std::sync::{Mutex, MutexGuard};

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, IsIconic, IsWindowVisible,
        IsZoomed, RegisterClassW, SendMessageW, ShowWindow, UnregisterClassW, CS_HREDRAW,
        CS_VREDRAW, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_SHOWNORMAL, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };

    static GPUI_SHOWS: AtomicU32 = AtomicU32::new(0);

    fn test_lock() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|err| err.into_inner())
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
        install_wake_hook(hwnd.0 as isize);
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
            let decision = apply_frame(hwnd.0 as isize, tray_hidden);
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
            let trace = super::shared().trace.join(" | ");
            assert!(
                !trace.contains("keep-visible"),
                "open window took keep-visible; trace={trace}"
            );
            assert!(
                trace.contains("forward-gpui-display-change"),
                "open display change was not forwarded; trace={trace}"
            );
        }
    }

    #[test]
    fn hwnd_minimized_wake_stays_iconic() {
        let _guard = test_lock();
        let probe = create_probe();
        for (label, order) in super::tests::wake_orders() {
            unsafe {
                let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
                let _ = ShowWindow(probe.hwnd, SW_MINIMIZE);
            }
            prepare(probe.hwnd, false);
            let before = snap(probe.hwnd);
            assert!(before.iconic, "probe did not minimize");
            let lines = drive(label, probe.hwnd, false, &order);
            assert_samples(&lines, None, true, false, before.rect);
            assert_eq!(
                GPUI_SHOWS.load(Ordering::SeqCst),
                0,
                "GPUI ShowWindow(SW_SHOWNORMAL) ran; trace={}",
                lines.join(" || ")
            );
        }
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
}

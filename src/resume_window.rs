//! Sleep/wake visibility for the main window.
//!
//! On wake Windows re-enumerates displays and sends `WM_POWERBROADCAST`
//! (`PBT_APMRESUMEAUTOMATIC`, then `PBT_APMRESUMESUSPEND`) and
//! `WM_DISPLAYCHANGE`. GPUI 0.2.2 `handle_display_change_msg`
//! (`gpui-0.2.2/src/platform/windows/events.rs`, the `ShowWindow(SW_SHOWNORMAL)`
//! call) treats a missing cached monitor as a disconnect and shows the HWND.
//! `SW_SHOWNORMAL` clears `SW_HIDE`, so a close-to-tray window pops onto the
//! screen. The next frame used to call `reassert_tray_hide` and hide it again.
//!
//! Device-lost recovery in that GPUI build does not destroy the window
//! (`process::exit` is commented out). `WM_ACTIVATEAPP` is not a hide.
//! A second process only sends `show_window` and exits.

// Win32 message ids and the handler are only called from the Windows hook
// and from tests. Linux release builds still link the render-pass decision.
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
    /// Call `reassert_tray_hide`.
    Rehide,
    /// Leave the window on screen. Wake took this instead of `Rehide`.
    KeepVisible,
    /// Do not change visibility.
    NoChange,
}

/// Visibility model shared by the Win32 hook and the render pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeState {
    pub hidden_to_tray: bool,
    pub visible: bool,
    /// A resume broadcast arrived and the render pass has not honored it yet.
    pub resume_latched: bool,
    pub trace: Vec<String>,
}

impl ResumeState {
    pub fn tray_hidden() -> Self {
        Self {
            hidden_to_tray: true,
            visible: false,
            resume_latched: false,
            trace: Vec::new(),
        }
    }

    fn shown() -> Self {
        Self {
            hidden_to_tray: false,
            visible: true,
            resume_latched: false,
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

/// Record one Win32 message. `WM_DISPLAYCHANGE` also records GPUI's
/// `SW_SHOWNORMAL` (the wake path: the cached monitor is not enumerated yet).
pub fn handle_lifecycle_message(state: &mut ResumeState, msg: u32, wparam: usize) {
    match (msg, wparam) {
        (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC) => {
            push_token(state, "WM_POWERBROADCAST PBT_APMRESUMEAUTOMATIC");
            state.resume_latched = true;
        }
        (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND) => {
            push_token(state, "WM_POWERBROADCAST PBT_APMRESUMESUSPEND");
            state.resume_latched = true;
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
            // gpui 0.2.2 events.rs: ShowWindow(SW_SHOWNORMAL) when
            // WindowsDisplay::is_connected is false. Wake drops the old HMONITOR
            // out of EnumDisplayMonitors, so this branch runs.
            state.visible = true;
            push_token(state, "gpui-sw-shownormal");
            push_token(state, "visible=true");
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

/// Decide the render-pass action. A latched resume keeps a tray-hidden window
/// visible; a display change with no resume still rehides.
pub fn render_decision_from_state(
    state: &mut ResumeState,
    app_hidden_to_tray: bool,
) -> RenderTrayDecision {
    if state.resume_latched {
        state.resume_latched = false;
        if app_hidden_to_tray {
            state.hidden_to_tray = false;
            state.visible = true;
            push_token(state, "keep-visible");
            push_token(state, "visible=true");
            eprintln!(
                "rusticdl: resume-seq {} (skip reassert_tray_hide)",
                state.trace.join(" | ")
            );
            return RenderTrayDecision::KeepVisible;
        }
        push_token(state, "keep-visible");
        return RenderTrayDecision::NoChange;
    }
    if app_hidden_to_tray {
        state.visible = false;
        state.hidden_to_tray = true;
        push_token(state, "reassert_tray_hide");
        push_token(state, "visible=false");
        return RenderTrayDecision::Rehide;
    }
    RenderTrayDecision::NoChange
}

fn shared() -> MutexGuard<'static, ResumeState> {
    static STATE: Mutex<ResumeState> = Mutex::new(ResumeState {
        hidden_to_tray: false,
        visible: true,
        resume_latched: false,
        trace: Vec::new(),
    });
    STATE.lock().unwrap_or_else(|err| err.into_inner())
}

/// User hid the window on purpose. A resume already applied must not undo that.
pub fn clear_resume_latch() {
    shared().resume_latched = false;
}

/// Render pass: read the hook's latch and decide.
pub fn take_shared_render_decision(app_hidden_to_tray: bool) -> RenderTrayDecision {
    let mut state = shared();
    render_decision_from_state(&mut state, app_hidden_to_tray)
}

/// Subclass the main HWND so resume broadcasts reach [`handle_lifecycle_message`].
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
        handle_lifecycle_message, shared, WM_ACTIVATEAPP, WM_DISPLAYCHANGE,
        WM_GPUI_GPU_DEVICE_LOST, WM_POWERBROADCAST,
    };
    use std::sync::atomic::{AtomicIsize, Ordering};

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, IsWindowVisible, SetWindowLongPtrW, GWLP_WNDPROC,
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
            let was_latched = state.resume_latched;
            handle_lifecycle_message(&mut state, msg, wp);
            let became_resume = !was_latched && state.resume_latched;
            drop(state);
            if became_resume {
                // Show before GPUI paints a display-change frame, so the render
                // pass observes the latch while the HWND is already visible.
                crate::tray::wake_show_if_hidden(hwnd.0 as isize);
            }
        }
        let result = call_prev(PREV_PROC.load(Ordering::SeqCst), hwnd, msg, wparam, lparam);
        if msg == WM_DISPLAYCHANGE {
            let mut state = shared();
            let record = state.resume_latched || IsWindowVisible(hwnd).as_bool();
            if record {
                handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, wp);
            } else {
                super::push_token(&mut state, "WM_DISPLAYCHANGE");
            }
        }
        result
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

    fn drive(state: &mut ResumeState, label: &str, msg: u32, wparam: usize) {
        handle_lifecycle_message(state, msg, wparam);
        println!(
            "resume-seq {label} visible={} hidden_to_tray={} resume_latched={} trace={}",
            state.visible,
            state.hidden_to_tray,
            state.resume_latched,
            state.trace.join(" | ")
        );
    }

    #[test]
    fn resume_power_display_keeps_main_window_visible() {
        let mut state = ResumeState::tray_hidden();
        println!(
            "resume-seq before visible={} hidden_to_tray={} trace={}",
            state.visible,
            state.hidden_to_tray,
            state.trace.join(" | ")
        );
        assert!(!state.visible, "tray-hidden window starts off screen");

        let messages = simulated_wake_messages();
        drive(
            &mut state,
            "after-PBT_APMRESUMEAUTOMATIC",
            messages[0].0,
            messages[0].1,
        );
        drive(
            &mut state,
            "after-PBT_APMRESUMESUSPEND",
            messages[1].0,
            messages[1].1,
        );
        drive(
            &mut state,
            "after-WM_DISPLAYCHANGE",
            messages[2].0,
            messages[2].1,
        );
        assert!(
            state.visible,
            "GPUI SW_SHOWNORMAL unhides the tray window on WM_DISPLAYCHANGE"
        );
        drive(
            &mut state,
            "after-WM_GPUI_GPU_DEVICE_LOST",
            messages[3].0,
            messages[3].1,
        );
        assert!(
            state.visible,
            "device-lost must not hide the window; trace={}",
            state.trace.join(" | ")
        );
        drive(
            &mut state,
            "after-WM_ACTIVATEAPP",
            messages[4].0,
            messages[4].1,
        );
        assert!(
            state.visible,
            "WM_ACTIVATEAPP must not hide the window; trace={}",
            state.trace.join(" | ")
        );

        let decision = render_decision_from_state(&mut state, true);
        let trace = state.trace.join(" | ");
        println!(
            "resume-seq after-policy visible={} decision={decision:?} trace={trace}",
            state.visible
        );
        assert_eq!(
            decision,
            RenderTrayDecision::KeepVisible,
            "resume must not take reassert_tray_hide; trace={trace}"
        );
        assert!(
            state.visible,
            "window must stay visible after resume; trace={trace}"
        );
        assert!(
            !state.hidden_to_tray,
            "wake clears the tray-hidden flag; trace={trace}"
        );
        assert!(
            state.trace.iter().any(|token| token == "keep-visible"),
            "missing keep-visible token; trace={trace}"
        );
        assert!(
            state
                .trace
                .iter()
                .all(|token| token != "reassert_tray_hide"),
            "reassert_tray_hide hid the window after GPUI showed it; trace={trace}"
        );
        let show_at = state
            .trace
            .iter()
            .position(|token| token == "gpui-sw-shownormal")
            .expect("gpui-sw-shownormal");
        let keep_at = state
            .trace
            .iter()
            .position(|token| token == "keep-visible")
            .expect("keep-visible");
        assert!(
            show_at < keep_at,
            "show must precede keep-visible; trace={trace}"
        );
    }

    #[test]
    fn display_change_without_resume_still_rehides_tray_window() {
        let mut state = ResumeState::tray_hidden();
        handle_lifecycle_message(&mut state, WM_DISPLAYCHANGE, 32);
        assert!(state.visible);
        let decision = render_decision_from_state(&mut state, true);
        assert_eq!(decision, RenderTrayDecision::Rehide);
        assert!(!state.visible);
        assert!(state
            .trace
            .iter()
            .any(|token| token == "reassert_tray_hide"));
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
    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, IsWindowVisible, RegisterClassW,
        SendMessageW, ShowWindow, UnregisterClassW, CS_HREDRAW, CS_VREDRAW, SW_HIDE, SW_SHOWNORMAL,
        WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
    };

    struct Probe {
        hwnd: HWND,
        class: windows::core::PCWSTR,
        hinstance: windows::Win32::Foundation::HINSTANCE,
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                let _ = DestroyWindow(self.hwnd);
                let _ = UnregisterClassW(self.class, Some(self.hinstance));
            }
        }
    }

    unsafe extern "system" fn probe_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn create_probe() -> Probe {
        unsafe {
            let module = GetModuleHandleW(None).expect("GetModuleHandleW");
            let hinstance = windows::Win32::Foundation::HINSTANCE(module.0);
            let class = w!("RusticDLWakeVisibilityProbe");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(probe_wnd_proc),
                hInstance: hinstance,
                lpszClassName: class,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class,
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
                class,
                hinstance,
            }
        }
    }

    fn reset_shared() {
        let mut state = super::shared();
        *state = ResumeState::tray_hidden();
    }

    #[test]
    fn hwnd_resume_messages_keep_window_visible() {
        reset_shared();
        let probe = create_probe();
        let raw = probe.hwnd.0 as isize;
        install_wake_hook(raw);
        unsafe {
            let _ = ShowWindow(probe.hwnd, SW_HIDE);
            assert!(
                !IsWindowVisible(probe.hwnd).as_bool(),
                "before: tray-hidden HWND is not visible"
            );
            println!("resume-seq hwnd before visible=false");
            for (msg, wparam) in simulated_wake_messages() {
                let _ = SendMessageW(probe.hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(0)));
                println!(
                    "resume-seq hwnd after-msg {msg:#06x} wparam={wparam:#x} visible={}",
                    IsWindowVisible(probe.hwnd).as_bool()
                );
            }
            // GPUI 0.2.2 events.rs ShowWindow(SW_SHOWNORMAL) on a missing monitor.
            let _ = ShowWindow(probe.hwnd, SW_SHOWNORMAL);
            let visible_after_gpui = IsWindowVisible(probe.hwnd).as_bool();
            println!("resume-seq hwnd after-gpui-sw-shownormal visible={visible_after_gpui}");
            assert!(visible_after_gpui, "SW_SHOWNORMAL unhides SW_HIDE");
        }
        let decision = take_shared_render_decision(true);
        crate::tray::apply_tray_visibility_decision(raw, decision);
        let visible_after = unsafe { IsWindowVisible(probe.hwnd).as_bool() };
        let trace = super::shared().trace.join(" | ");
        println!(
            "resume-seq hwnd after-policy visible={visible_after} decision={decision:?} trace={trace}"
        );
        assert_eq!(
            decision,
            RenderTrayDecision::KeepVisible,
            "resume must keep the HWND visible; trace={trace}"
        );
        assert!(
            visible_after,
            "HWND must stay visible after resume policy; trace={trace}"
        );
    }
}

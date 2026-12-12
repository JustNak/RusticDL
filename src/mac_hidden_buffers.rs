//! Free GPUI's Metal drawables while RusticDL is hidden on macOS.
//!
//! GPUI 0.2.2 renders into a CAMetalLayer with a three-drawable pool sized to
//! the window in device pixels (`set_maximum_drawable_count(3)`, BGRA8). A
//! 1120×721 pt window at 2× keeps 3 × 12.7 MB IOSurfaces alive even while the
//! app is hidden to the Dock. Windows already shrinks its DXGI swapchain when
//! hidden (`tray::shrink_hidden_swapchain`); this is the macOS twin:
//!
//! - hide: set the layer's `drawableSize` to 1×1 so Core Animation can drop
//!   the full-size pool;
//! - show: send `viewDidChangeBackingProperties` to GPUI's view. That is GPUI's
//!   own handler: it recomputes the drawable size from the live content size
//!   and backing scale, rebuilds its path textures and fires the resize
//!   callback, so a display or scale change while hidden is picked up too.
//!
//! Both run from a spawned main-thread task, never inside a GPUI window
//! update: GPUI's handler takes its window-state lock and re-enters the window
//! through the resize callback.
//!
//! The state machine is compiled on every target so its tests run in all CI
//! jobs; the AppKit calls exist only on macOS.

use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    None,
    Shrink,
    Restore,
}

/// Latest hide/show intent versus what was applied to the layer.
#[derive(Debug)]
pub(crate) struct HiddenBuffers {
    want_hidden: bool,
    shrunk: bool,
    scheduled: bool,
}

impl HiddenBuffers {
    pub(crate) const fn new() -> Self {
        Self {
            want_hidden: false,
            shrunk: false,
            scheduled: false,
        }
    }

    /// Record the latest intent. Returns whether the caller must schedule a
    /// reconcile task (at most one is outstanding; it reads the newest intent).
    pub(crate) fn request(&mut self, hidden: bool) -> bool {
        self.want_hidden = hidden;
        if self.scheduled || self.next_step() == Step::None {
            return false;
        }
        self.scheduled = true;
        true
    }

    pub(crate) fn next_step(&self) -> Step {
        match (self.want_hidden, self.shrunk) {
            (true, false) => Step::Shrink,
            (false, true) => Step::Restore,
            _ => Step::None,
        }
    }

    /// Start of the scheduled task: clears the schedule, returns the step to run.
    pub(crate) fn begin_reconcile(&mut self) -> Step {
        self.scheduled = false;
        self.next_step()
    }

    /// Record that `step` was applied to the layer.
    pub(crate) fn applied(&mut self, step: Step) {
        match step {
            Step::Shrink => self.shrunk = true,
            Step::Restore => self.shrunk = false,
            Step::None => {}
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn is_shrunk(&self) -> bool {
        self.shrunk
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
static STATE: Mutex<HiddenBuffers> = Mutex::new(HiddenBuffers::new());

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn state() -> std::sync::MutexGuard<'static, HiddenBuffers> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ask for the main window's drawables to be freed (`hidden`) or restored.
/// Cheap when nothing changes, so it is safe to call from `Render`.
#[cfg(target_os = "macos")]
pub(crate) fn request(hidden: bool, window: gpui::AnyWindowHandle, cx: &gpui::App) {
    if !state().request(hidden) {
        return;
    }
    cx.spawn(async move |cx| reconcile(window, cx)).detach();
}

/// Safety net for show paths that bypass activation and the restore helpers
/// (for example an unhide that does not make the window key).
#[cfg(target_os = "macos")]
pub(crate) fn restore_if_unhidden(window: gpui::AnyWindowHandle, cx: &gpui::App) {
    if state().is_shrunk() && !platform::app_is_hidden() {
        request(false, window, cx);
    }
}

#[cfg(target_os = "macos")]
fn reconcile(handle: gpui::AnyWindowHandle, cx: &mut gpui::AsyncApp) {
    let step = state().begin_reconcile();
    if step == Step::None {
        return;
    }
    // Never shrink a window that is on screen (hide refused or already undone).
    if step == Step::Shrink && !platform::app_is_hidden() {
        return;
    }
    let Ok(Some(view)) = handle.update(cx, |_, window, _| platform::ns_view(window)) else {
        return;
    };
    // Outside the window update on purpose: see the module docs.
    let done = match step {
        Step::Shrink => unsafe { platform::shrink_drawables(view) },
        Step::Restore => unsafe { platform::restore_drawables(view) },
        Step::None => false,
    };
    if done {
        state().applied(step);
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::NonNull;

    type Id = *mut c_void;
    type Sel = *mut c_void;
    /// `BOOL` is `bool` on arm64 and `signed char` on x86_64; both are one byte.
    type Bool = i8;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[link(name = "objc")]
    extern "C" {
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_getClass(name: *const c_char) -> Id;
        fn objc_msgSend();
    }

    unsafe fn sel(name: &CStr) -> Sel {
        sel_registerName(name.as_ptr())
    }

    unsafe fn send_id(receiver: Id, selector: &CStr) -> Id {
        let f: unsafe extern "C" fn(Id, Sel) -> Id =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector))
    }

    unsafe fn send_bool(receiver: Id, selector: &CStr) -> bool {
        let f: unsafe extern "C" fn(Id, Sel) -> Bool =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector)) != 0
    }

    unsafe fn responds_to(receiver: Id, selector: &CStr) -> bool {
        let f: unsafe extern "C" fn(Id, Sel, Sel) -> Bool =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(c"respondsToSelector:"), sel(selector)) != 0
    }

    /// GPUI's NSView for this window (its backing layer is GPUI's CAMetalLayer).
    pub(super) fn ns_view(window: &gpui::Window) -> Option<NonNull<c_void>> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            RawWindowHandle::AppKit(appkit) => Some(appkit.ns_view),
            _ => None,
        }
    }

    /// `[NSApp isHidden]`.
    pub(super) fn app_is_hidden() -> bool {
        unsafe {
            let class = objc_getClass(c"NSApplication".as_ptr());
            if class.is_null() {
                return false;
            }
            let app = send_id(class, c"sharedApplication");
            !app.is_null() && send_bool(app, c"isHidden")
        }
    }

    /// Shrink the layer's drawables to 1×1. Returns false when the view has no
    /// Metal-style layer (nothing was changed).
    ///
    /// # Safety
    /// `view` must be a live NSView, used on the main thread.
    pub(super) unsafe fn shrink_drawables(view: NonNull<c_void>) -> bool {
        let layer = send_id(view.as_ptr(), c"layer");
        if layer.is_null() || !responds_to(layer, c"setDrawableSize:") {
            return false;
        }
        let f: unsafe extern "C" fn(Id, Sel, CGSize) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(
            layer,
            sel(c"setDrawableSize:"),
            CGSize {
                width: 1.0,
                height: 1.0,
            },
        );
        true
    }

    /// Ask GPUI to size the drawables from the live window again.
    ///
    /// # Safety
    /// `view` must be a live NSView, used on the main thread, outside any
    /// GPUI window update.
    pub(super) unsafe fn restore_drawables(view: NonNull<c_void>) -> bool {
        let view = view.as_ptr();
        if !responds_to(view, c"viewDidChangeBackingProperties") {
            return false;
        }
        let f: unsafe extern "C" fn(Id, Sel) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(view, sel(c"viewDidChangeBackingProperties"));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{HiddenBuffers, Step};

    #[test]
    fn hide_then_reconcile_shrinks_once() {
        let mut s = HiddenBuffers::new();
        assert!(s.request(true));
        assert!(
            !s.request(true),
            "a second hide must not schedule a second task"
        );
        assert_eq!(s.begin_reconcile(), Step::Shrink);
        s.applied(Step::Shrink);
        assert!(s.is_shrunk());
        assert!(!s.request(true), "already shrunk: nothing to schedule");
    }

    #[test]
    fn show_after_shrink_restores() {
        let mut s = HiddenBuffers::new();
        s.request(true);
        s.begin_reconcile();
        s.applied(Step::Shrink);
        assert!(s.request(false));
        assert_eq!(s.begin_reconcile(), Step::Restore);
        s.applied(Step::Restore);
        assert!(!s.is_shrunk());
        assert_eq!(s.next_step(), Step::None);
    }

    #[test]
    fn show_before_pending_shrink_runs_is_a_no_op() {
        let mut s = HiddenBuffers::new();
        assert!(s.request(true));
        assert!(
            !s.request(false),
            "the pending task reads the newest intent"
        );
        assert_eq!(s.begin_reconcile(), Step::None);
        assert!(!s.is_shrunk());
    }

    #[test]
    fn show_without_hide_never_schedules() {
        let mut s = HiddenBuffers::new();
        assert!(!s.request(false));
        assert_eq!(s.next_step(), Step::None);
    }

    #[test]
    fn failed_shrink_is_retried_on_next_hide() {
        let mut s = HiddenBuffers::new();
        s.request(true);
        assert_eq!(s.begin_reconcile(), Step::Shrink);
        // Layer missing: applied() not called.
        assert!(!s.is_shrunk());
        assert!(s.request(true));
    }

    #[test]
    fn hide_show_hide_while_pending_ends_shrunk() {
        let mut s = HiddenBuffers::new();
        assert!(s.request(true));
        assert!(!s.request(false));
        assert!(!s.request(true));
        assert_eq!(s.begin_reconcile(), Step::Shrink);
    }

    #[test]
    fn ten_hide_show_cycles_end_restored() {
        let mut s = HiddenBuffers::new();
        for _ in 0..10 {
            if s.request(true) {
                let step = s.begin_reconcile();
                assert_eq!(step, Step::Shrink);
                s.applied(step);
            }
            if s.request(false) {
                let step = s.begin_reconcile();
                assert_eq!(step, Step::Restore);
                s.applied(step);
            }
        }
        assert!(!s.is_shrunk());
    }

    /// Windows checkouts use CRLF; the tokens below are LF.
    fn lf(source: &str) -> String {
        source.replace("\r\n", "\n")
    }

    /// Exact call sites: hide paths free, show paths restore. A loose match on
    /// "mac_hidden_buffers" alone would also pass if a hide path restored.
    #[test]
    fn call_sites_are_wired() {
        let tray = lf(include_str!("tray.rs"));
        assert!(tray.contains(
            "cx.hide();
        crate::mac_hidden_buffers::request(true, window.window_handle(), cx);"
        ));
        assert!(tray.contains(
            "window.activate_window();
        crate::mac_hidden_buffers::request(false, window.window_handle(), cx);"
        ));
        let lifecycle = lf(include_str!("app/tray_lifecycle.rs"));
        assert!(lifecycle.contains("crate::mac_hidden_buffers::request(false, handle, cx);"));
        let activation = lf(include_str!("app/settings_actions.rs"));
        assert!(activation
            .contains("crate::mac_hidden_buffers::request(false, window.window_handle(), cx);"));
        let render = lf(include_str!("app/mod.rs"));
        assert!(render.contains(
            "crate::mac_hidden_buffers::restore_if_unhidden(window.window_handle(), cx);"
        ));
        let main = lf(include_str!("main.rs"));
        assert!(main.contains("crate::mac_hidden_buffers::request(true, handle, cx);"));
    }
}

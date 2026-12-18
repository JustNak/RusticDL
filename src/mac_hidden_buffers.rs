//! Free GPUI's Metal drawables while RusticDL is hidden on macOS.
//!
//! GPUI 0.2.2 renders into a CAMetalLayer with a three-drawable pool sized to
//! the window in device pixels (set_maximum_drawable_count(3), BGRA8). A
//! 1120x721 pt window at 2x keeps 3 x 12.7 MB IOSurfaces alive even while the
//! app is hidden to the Dock. Windows already shrinks its DXGI swapchain when
//! hidden (tray::shrink_hidden_swapchain); this is the macOS twin:
//!
//! - hide: a spawned main-thread task sets the layer's drawableSize to 1x1, but
//!   only if [NSApp isHidden] (decision in HiddenBuffers::begin_shrink_task);
//! - show: restore synchronously, before the frame that GPUI draws inside
//!   windowDidBecomeKey: (gpui mac/window.rs:1998-2026 runs that frame before it
//!   schedules the activation callback). The restore sets the layer's
//!   drawableSize to the view's backing size, which is what GPUI itself sets in
//!   setFrameSize: / viewDidChangeBackingProperties (window.rs:2080-2127). It is
//!   a plain Core Animation call: no GPUI lock, no re-entry, safe inside a GPUI
//!   window update such as Render.
//!
//! The state machine is compiled on every target so its tests run in all CI
//! jobs; the AppKit calls exist only on macOS.
//!
//! Process-global state assumes the single main window (true today).

use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    None,
    Shrink,
    Restore,
}

/// The operation a step performs on the layer. Kept apart from Step so a test
/// pins which call each step makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayerOp {
    None,
    SetDrawableSizeOneByOne,
    SetDrawableSizeToBackingSize,
}

pub(crate) fn layer_op(step: Step) -> LayerOp {
    match step {
        Step::None => LayerOp::None,
        Step::Shrink => LayerOp::SetDrawableSizeOneByOne,
        Step::Restore => LayerOp::SetDrawableSizeToBackingSize,
    }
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

    /// Record a hide. Returns whether the caller must schedule a shrink task
    /// (at most one is outstanding; it reads the newest state).
    pub(crate) fn request_hide(&mut self) -> bool {
        self.want_hidden = true;
        if self.scheduled || self.shrunk {
            return false;
        }
        self.scheduled = true;
        true
    }

    /// Start of the scheduled shrink task. app_hidden is [NSApp isHidden]
    /// sampled by the caller: a window that is on screen is never shrunk.
    pub(crate) fn begin_shrink_task(&mut self, app_hidden: bool) -> Step {
        self.scheduled = false;
        if self.want_hidden && !self.shrunk && app_hidden {
            Step::Shrink
        } else {
            Step::None
        }
    }

    /// Record that the shrink was applied to the layer.
    pub(crate) fn shrunk(&mut self) {
        self.shrunk = true;
    }

    /// Synchronous restore decision. Returns whether the layer is shrunk and
    /// must be restored now. Any pending shrink is cancelled: the window is
    /// being shown.
    pub(crate) fn take_restore(&mut self) -> bool {
        self.want_hidden = false;
        self.shrunk
    }

    pub(crate) fn restored(&mut self) {
        self.shrunk = false;
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn is_shrunk(&self) -> bool {
        self.shrunk
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
static STATE: Mutex<HiddenBuffers> = Mutex::new(HiddenBuffers::new());

/// GPUI's main NSView, cached for restore paths that have no Window (the
/// NSApplicationWillUnhideNotification observer and on_reopen).
#[cfg(target_os = "macos")]
static VIEW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn lock(state: &Mutex<HiddenBuffers>) -> std::sync::MutexGuard<'_, HiddenBuffers> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn state() -> std::sync::MutexGuard<'static, HiddenBuffers> {
    lock(&STATE)
}

/// Side, in pixels, of the square the layer's drawables shrink to while hidden.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const SHRUNK_DRAWABLE_SIDE: f64 = 1.0;

/// The shrink task's decision. app_is_hidden ([NSApp isHidden] in production)
/// is sampled first and outside the lock, so no AppKit call runs under it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plan_shrink(state: &Mutex<HiddenBuffers>, app_is_hidden: impl FnOnce() -> bool) -> LayerOp {
    let app_hidden = app_is_hidden();
    let step = lock(state).begin_shrink_task(app_hidden);
    layer_op(step)
}

/// Ask for the main window's drawables to be freed once the app is hidden.
#[cfg(target_os = "macos")]
pub(crate) fn request_hide(window: &gpui::Window, cx: &gpui::App) {
    remember_view(platform::ns_view(window));
    request_hide_cached(window.window_handle(), cx);
}

/// HideApp (Cmd-H) variant: only a window handle is at hand.
#[cfg(target_os = "macos")]
pub(crate) fn request_hide_handle(handle: gpui::AnyWindowHandle, cx: &mut gpui::App) {
    if let Ok(Some(view)) = handle.update(cx, |_, window, _| platform::ns_view(window)) {
        remember_view(Some(view));
    }
    request_hide_cached(handle, cx);
}

#[cfg(target_os = "macos")]
fn request_hide_cached(handle: gpui::AnyWindowHandle, cx: &gpui::App) {
    if !state().request_hide() {
        return;
    }
    cx.spawn(async move |cx| shrink_task(handle, cx)).detach();
}

#[cfg(target_os = "macos")]
fn shrink_task(handle: gpui::AnyWindowHandle, cx: &mut gpui::AsyncApp) {
    let view = match cached_view() {
        Some(view) => Some(view),
        None => handle
            .update(cx, |_, window, _| platform::ns_view(window))
            .ok()
            .flatten(),
    };
    let op = plan_shrink(&STATE, || match view {
        Some(view) => unsafe { platform::view_is_hidden(view) },
        None => platform::app_is_hidden(),
    });
    debug_assert_ne!(op, LayerOp::SetDrawableSizeToBackingSize);
    if op != LayerOp::SetDrawableSizeOneByOne {
        return;
    }
    let Some(view) = view else {
        return;
    };
    if unsafe { platform::shrink_drawables(view) } {
        state().shrunk();
        // The window may have been shown or unhidden between the hidden sample
        // and the shrink. If so, undo the shrink now instead of waiting for a frame.
        if !unsafe { platform::view_is_hidden(view) } {
            restore_view(view);
        }
    }
}

/// Restore the drawables now if they are shrunk. Cheap when nothing is shrunk
/// (one mutex lock). Call before cx.activate on show paths.
#[cfg(target_os = "macos")]
pub(crate) fn restore_now(window: &gpui::Window) {
    let view = platform::ns_view(window);
    remember_view(view);
    if let Some(view) = view {
        restore_view(view);
    }
}

/// restore_now for paths without a Window: the cached view is used.
#[cfg(target_os = "macos")]
pub(crate) fn restore_now_cached() {
    if let Some(view) = cached_view() {
        restore_view(view);
    }
}

/// Render safety net: restore if the layer is shrunk and the app is no longer
/// hidden. Runs at the start of Render, inside window.draw and before present,
/// so the frame being drawn already uses the restored size. Only restores.
#[cfg(target_os = "macos")]
pub(crate) fn restore_if_unhidden(window: &gpui::Window) {
    let view = platform::ns_view(window);
    remember_view(view);
    let Some(view) = view else {
        return;
    };
    if !state().is_shrunk() || unsafe { platform::view_is_hidden(view) } {
        return;
    }
    restore_view(view);
}

/// Register the NSApplicationWillUnhideNotification observer once, so Cmd-Tab,
/// a Dock click or the Dock menu restore the drawables before any window is
/// shown. Idempotent.
#[cfg(target_os = "macos")]
pub(crate) fn install_unhide_observer(window: &gpui::Window) {
    remember_view(platform::ns_view(window));
    platform::install_unhide_observer();
}

#[cfg(target_os = "macos")]
fn restore_view(view: std::ptr::NonNull<std::ffi::c_void>) {
    // Decide under the lock, release it, then call AppKit.
    let needed = state().take_restore();
    if !needed {
        return;
    }
    if layer_op(Step::Restore) == LayerOp::SetDrawableSizeToBackingSize
        && unsafe { platform::restore_drawables(view) }
    {
        state().restored();
    }
}

#[cfg(target_os = "macos")]
fn remember_view(view: Option<std::ptr::NonNull<std::ffi::c_void>>) {
    if let Some(view) = view {
        VIEW.store(view.as_ptr() as usize, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(target_os = "macos")]
fn cached_view() -> Option<std::ptr::NonNull<std::ffi::c_void>> {
    std::ptr::NonNull::new(VIEW.load(std::sync::atomic::Ordering::Acquire) as *mut std::ffi::c_void)
}

/// One warning per process.
#[cfg(target_os = "macos")]
fn warn_once(message: &str) {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!("{message}");
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, Ordering};

    type Id = *mut c_void;
    type Sel = *mut c_void;
    /// BOOL is bool on arm64 and signed char on x86_64; both are one byte.
    type Bool = i8;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[link(name = "objc")]
    extern "C" {
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_getClass(name: *const c_char) -> Id;
        fn objc_msgSend();
        fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
        fn objc_registerClassPair(cls: Id);
        fn class_addMethod(cls: Id, sel: Sel, imp: *const c_void, types: *const c_char) -> Bool;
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

    /// NSRect/CGRect return. The 32-byte struct comes back in d0-d3 on arm64,
    /// so plain objc_msgSend works there. On x86_64 it is returned in memory
    /// and needs objc_msgSend_stret, with the result pointer as first argument.
    unsafe fn send_rect(receiver: Id, selector: &CStr) -> CGRect {
        #[cfg(target_arch = "aarch64")]
        {
            let f: unsafe extern "C" fn(Id, Sel) -> CGRect =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            f(receiver, sel(selector))
        }
        #[cfg(target_arch = "x86_64")]
        {
            extern "C" {
                fn objc_msgSend_stret();
            }
            let f: unsafe extern "C" fn(*mut CGRect, Id, Sel) =
                std::mem::transmute(objc_msgSend_stret as unsafe extern "C" fn());
            let mut rect = CGRect::default();
            f(&mut rect, receiver, sel(selector));
            rect
        }
    }

    unsafe fn send_size_to_size(receiver: Id, selector: &CStr, size: CGSize) -> CGSize {
        let f: unsafe extern "C" fn(Id, Sel, CGSize) -> CGSize =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector), size)
    }

    unsafe fn set_size(receiver: Id, selector: &CStr, size: CGSize) {
        let f: unsafe extern "C" fn(Id, Sel, CGSize) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector), size);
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

    /// [NSApp isHidden].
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

    /// Whether the main window backing `view` is hidden: either the entire
    /// application is hidden (Cmd+H -> `[NSApp isHidden]`) or the main window
    /// itself was ordered out for close-to-background (`![[view window] isVisible]`).
    ///
    /// # Safety
    /// `view` must be a live `NSView`, called on the main thread.
    pub(super) unsafe fn view_is_hidden(view: NonNull<c_void>) -> bool {
        if app_is_hidden() {
            return true;
        }
        let view = view.as_ptr();
        if !responds_to(view, c"window") {
            return false;
        }
        let win = send_id(view, c"window");
        if win.is_null() || !responds_to(win, c"isVisible") {
            return false;
        }
        !send_bool(win, c"isVisible")
    }

    /// Everything the restore needs: a Metal layer that takes setDrawableSize:,
    /// and a view that can report its backing size.
    unsafe fn restore_supported(view: Id, layer: Id) -> bool {
        !layer.is_null()
            && responds_to(layer, c"setDrawableSize:")
            && responds_to(view, c"bounds")
            && responds_to(view, c"convertSizeToBacking:")
    }

    /// Shrink the layer's drawables to 1x1. Returns false, changing nothing,
    /// when the view or layer cannot be restored afterwards, so a GPUI change
    /// can never leave the window at 1x1.
    ///
    /// # Safety
    /// view must be a live NSView, used on the main thread.
    pub(super) unsafe fn shrink_drawables(view: NonNull<c_void>) -> bool {
        let view = view.as_ptr();
        let layer = send_id(view, c"layer");
        if !restore_supported(view, layer) {
            super::warn_once(
                "rusticdl: macOS drawable shrink skipped: view or layer lacks setDrawableSize:/convertSizeToBacking:",
            );
            return false;
        }
        set_size(
            layer,
            c"setDrawableSize:",
            CGSize {
                width: super::SHRUNK_DRAWABLE_SIDE,
                height: super::SHRUNK_DRAWABLE_SIDE,
            },
        );
        true
    }

    /// Set the layer's drawableSize to the view's current backing size, the
    /// same value GPUI sets itself. Returns false if the size is unusable.
    ///
    /// # Safety
    /// view must be a live NSView, used on the main thread.
    pub(super) unsafe fn restore_drawables(view: NonNull<c_void>) -> bool {
        let view = view.as_ptr();
        let layer = send_id(view, c"layer");
        if !restore_supported(view, layer) {
            super::warn_once(
                "rusticdl: macOS drawable restore failed: view or layer lacks setDrawableSize:/convertSizeToBacking:",
            );
            return false;
        }
        let bounds = send_rect(view, c"bounds");
        let backing = send_size_to_size(view, c"convertSizeToBacking:", bounds.size);
        if !(backing.width >= 1.0 && backing.height >= 1.0) {
            return false;
        }
        set_size(layer, c"setDrawableSize:", backing);
        true
    }

    extern "C" fn will_unhide(_this: Id, _sel: Sel, _note: Id) {
        super::restore_now_cached();
    }

    static OBSERVER_INSTALLED: AtomicBool = AtomicBool::new(false);

    pub(super) fn install_unhide_observer() {
        if OBSERVER_INSTALLED.swap(true, Ordering::AcqRel) {
            return;
        }
        unsafe {
            let superclass = objc_getClass(c"NSObject".as_ptr());
            let cls = objc_allocateClassPair(superclass, c"RusticDLUnhideObserver".as_ptr(), 0);
            if cls.is_null() {
                return;
            }
            let added = class_addMethod(
                cls,
                sel(c"rusticdlApplicationWillUnhide:"),
                will_unhide as *const c_void,
                c"v@:@".as_ptr(),
            );
            if added == 0 {
                return;
            }
            objc_registerClassPair(cls);
            let observer = send_id(send_id(cls, c"alloc"), c"init");
            if observer.is_null() {
                return;
            }
            let center = send_id(
                objc_getClass(c"NSNotificationCenter".as_ptr()),
                c"defaultCenter",
            );
            let name = {
                let f: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                f(
                    objc_getClass(c"NSString".as_ptr()),
                    sel(c"stringWithUTF8String:"),
                    c"NSApplicationWillUnhideNotification".as_ptr(),
                )
            };
            let f: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            f(
                center,
                sel(c"addObserver:selector:name:object:"),
                observer,
                sel(c"rusticdlApplicationWillUnhide:"),
                name,
                std::ptr::null_mut(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{layer_op, plan_shrink, HiddenBuffers, LayerOp, Step, SHRUNK_DRAWABLE_SIDE};
    use std::cell::Cell;
    use std::sync::Mutex;

    #[test]
    fn hide_then_task_shrinks_once_while_app_hidden() {
        let mut s = HiddenBuffers::new();
        assert!(s.request_hide());
        assert!(
            !s.request_hide(),
            "a second hide must not schedule a second task"
        );
        assert_eq!(s.begin_shrink_task(true), Step::Shrink);
        s.shrunk();
        assert!(s.is_shrunk());
        assert!(!s.request_hide(), "already shrunk: nothing to schedule");
    }

    #[test]
    fn shrink_task_never_shrinks_an_app_that_is_not_hidden() {
        let mut s = HiddenBuffers::new();
        s.request_hide();
        assert_eq!(s.begin_shrink_task(false), Step::None);
        assert!(!s.is_shrunk());
        assert!(s.request_hide(), "a later hide can try again");
    }

    #[test]
    fn show_before_pending_shrink_runs_cancels_it() {
        let mut s = HiddenBuffers::new();
        assert!(s.request_hide());
        assert!(!s.take_restore(), "nothing shrunk yet");
        assert_eq!(s.begin_shrink_task(true), Step::None);
        assert!(!s.is_shrunk());
    }

    #[test]
    fn restore_is_idempotent() {
        let mut s = HiddenBuffers::new();
        s.request_hide();
        s.begin_shrink_task(true);
        s.shrunk();
        assert!(s.take_restore());
        s.restored();
        assert!(!s.take_restore(), "second restore is a no-op");
        assert!(!s.is_shrunk());
    }

    #[test]
    fn failed_shrink_is_retried_on_next_hide() {
        let mut s = HiddenBuffers::new();
        s.request_hide();
        assert_eq!(s.begin_shrink_task(true), Step::Shrink);
        // Layer not shrinkable: shrunk() not called.
        assert!(!s.is_shrunk());
        assert!(s.request_hide());
    }

    #[test]
    fn begin_shrink_task_never_shrinks_twice() {
        let mut s = HiddenBuffers::new();
        assert!(s.request_hide());
        s.shrunk();
        assert_eq!(s.begin_shrink_task(true), Step::None);
    }

    #[test]
    fn plan_shrink_follows_the_hidden_probe_and_samples_it_outside_the_lock() {
        let state = Mutex::new(HiddenBuffers::new());
        state.lock().unwrap().request_hide();
        let calls = Cell::new(0);
        let probe = |answer: bool| {
            calls.set(calls.get() + 1);
            assert!(
                state.try_lock().is_ok(),
                "the hidden probe must run without the state lock held"
            );
            answer
        };
        assert_eq!(plan_shrink(&state, || probe(false)), LayerOp::None);
        assert_eq!(calls.get(), 1);
        assert!(
            state.lock().unwrap().request_hide(),
            "a refused shrink lets the next hide schedule again"
        );
        assert_eq!(
            plan_shrink(&state, || probe(true)),
            LayerOp::SetDrawableSizeOneByOne
        );
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn shrunk_drawable_side_is_one_pixel() {
        assert_eq!(SHRUNK_DRAWABLE_SIDE, 1.0);
    }

    #[test]
    fn layer_ops_match_steps() {
        assert_eq!(layer_op(Step::None), LayerOp::None);
        assert_eq!(layer_op(Step::Shrink), LayerOp::SetDrawableSizeOneByOne);
        assert_eq!(
            layer_op(Step::Restore),
            LayerOp::SetDrawableSizeToBackingSize
        );
    }

    #[test]
    fn ten_hide_show_cycles_end_restored() {
        let mut s = HiddenBuffers::new();
        for _ in 0..10 {
            if s.request_hide() {
                assert_eq!(s.begin_shrink_task(true), Step::Shrink);
                s.shrunk();
            }
            assert!(s.take_restore());
            s.restored();
            assert!(!s.take_restore());
        }
        assert!(!s.is_shrunk());
    }

    /// Windows checkouts use CRLF; the tokens below are LF.
    fn lf(source: &str) -> String {
        source.replace("\r\n", "\n")
    }

    /// Source without comments, so a commented-out call never counts as wired.
    /// Handles // line comments and nested /* */ block comments, and leaves the
    /// contents of string and char literals alone.
    fn strip_comments(source: &str) -> String {
        let b: Vec<char> = lf(source).chars().collect();
        let mut out = String::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            let next = b.get(i + 1).copied();
            if c == '/' && next == Some('/') {
                while i < b.len() && b[i] != '\n' {
                    i += 1;
                }
            } else if c == '/' && next == Some('*') {
                let mut depth = 1;
                i += 2;
                while i < b.len() && depth > 0 {
                    if b[i] == '/' && b.get(i + 1) == Some(&'*') {
                        depth += 1;
                        i += 2;
                    } else if b[i] == '*' && b.get(i + 1) == Some(&'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                out.push(' ');
            } else if c == '"' {
                let start = i;
                i += 1;
                while i < b.len() {
                    if b[i] == '\\' {
                        i += 2;
                        continue;
                    }
                    if b[i] == '"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                out.extend(&b[start..i.min(b.len())]);
            } else if c == '\'' && (next == Some('\\') || b.get(i + 2) == Some(&'\'')) {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != '\'' {
                    i += if b[i] == '\\' { 2 } else { 1 };
                }
                i += 1;
                out.extend(&b[start..i.min(b.len())]);
            } else {
                out.push(c);
                i += 1;
            }
        }
        out
    }

    /// Body range (between the braces) of the unique item starting at header,
    /// or the whole source when header is None.
    fn body_of(code: &str, header: Option<&str>) -> (usize, usize) {
        let Some(header) = header else {
            return (0, code.len());
        };
        let at = code
            .find(header)
            .unwrap_or_else(|| panic!("enclosing item not found: {header}"));
        assert!(
            !code[at + header.len()..].contains(header),
            "enclosing item is not unique: {header}"
        );
        let open = at + code[at..].find('{').expect("item body");
        let mut depth = 0usize;
        for (k, ch) in code[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return (open, open + k);
                    }
                }
                _ => {}
            }
        }
        panic!("unterminated item: {header}");
    }

    const MACOS: &str = "#[cfg(target_os = \"macos\")]";

    /// Exactly one uncommented occurrence of call inside the enclosing item,
    /// directly preceded by the macOS cfg attribute.
    fn check_site(
        file: &str,
        source: &str,
        enclosing: Option<&str>,
        call: &str,
    ) -> Result<usize, String> {
        let mut code = strip_comments(source);
        if let Some(t) = code.find("#[cfg(test)]") {
            code.truncate(t);
        }
        let (start, end) = body_of(&code, enclosing);
        let body = &code[start..end];
        let hits = body.matches(call).count();
        if hits != 1 {
            return Err(format!(
                "{file}: expected exactly 1 uncommented {call:?} inside {enclosing:?}, found {hits}"
            ));
        }
        let at = body.find(call).unwrap();
        // The call is gated if the attribute sits right above it, or right
        // above the "{" of any block that encloses it inside the item.
        let direct = body[..at].trim_end().ends_with(MACOS);
        let mut enclosed = false;
        let bytes = body.as_bytes();
        let mut depth = 0usize;
        let mut k = at;
        while k > 0 {
            k -= 1;
            match bytes[k] {
                b'}' => depth += 1,
                b'{' => {
                    if depth == 0 {
                        if body[..k].trim_end().ends_with(MACOS) {
                            enclosed = true;
                            break;
                        }
                    } else {
                        depth -= 1;
                    }
                }
                _ => {}
            }
        }
        if !(direct || enclosed) {
            return Err(format!(
                "{file}: {call:?} in {enclosing:?} is not gated by {MACOS}"
            ));
        }
        Ok(start + at)
    }

    /// Every hide/show call site: uncommented, inside its own function, and
    /// gated by #[cfg(target_os = "macos")]. Show sites restore synchronously.
    #[test]
    fn call_sites_are_wired() {
        let sites: &[(&str, &str, Option<&str>, &str)] = &[
            (
                "src/tray.rs",
                include_str!("tray.rs"),
                Some("pub fn hide_main_window("),
                "crate::mac_hidden_buffers::request_hide(window, cx);",
            ),
            (
                "src/tray.rs",
                include_str!("tray.rs"),
                Some("pub fn show_main_window("),
                "crate::mac_hidden_buffers::restore_now(window);",
            ),
            (
                "src/app/tray_lifecycle.rs",
                include_str!("app/tray_lifecycle.rs"),
                Some("fn restore_main_window_now("),
                "crate::mac_hidden_buffers::restore_now_cached();",
            ),
            (
                "src/app/settings_actions.rs",
                include_str!("app/settings_actions.rs"),
                Some("fn on_window_activated("),
                "crate::mac_hidden_buffers::restore_now(window);",
            ),
            (
                "src/main.rs",
                include_str!("main.rs"),
                Some("fn configure_macos_menus("),
                "crate::mac_hidden_buffers::request_hide_handle(handle, cx);",
            ),
            (
                "src/main.rs",
                include_str!("main.rs"),
                Some("application.on_reopen("),
                "crate::mac_hidden_buffers::restore_now_cached();",
            ),
        ];
        let failures: Vec<String> = sites
            .iter()
            .filter_map(|(f, s, e, c)| check_site(f, s, *e, c).err())
            .collect();
        assert!(failures.is_empty(), "{failures:#?}");

        // on_reopen restores before cx.activate(true).
        let main = strip_comments(include_str!("main.rs"));
        let (s, e) = body_of(&main, Some("application.on_reopen("));
        let reopen = &main[s..e];
        let restore = reopen
            .find("crate::mac_hidden_buffers::restore_now_cached();")
            .unwrap();
        let activate = reopen
            .find("cx.activate(true);")
            .expect("on_reopen activates");
        assert!(
            restore < activate,
            "main.rs on_reopen: restore must precede cx.activate(true)"
        );

        // restore_main_window_now restores before cx.activate(true).
        let life = strip_comments(include_str!("app/tray_lifecycle.rs"));
        let (s, e) = body_of(&life, Some("fn restore_main_window_now("));
        let restore_fn = &life[s..e];
        let restore = restore_fn
            .find("crate::mac_hidden_buffers::restore_now_cached();")
            .unwrap();
        let activate = restore_fn
            .find("cx.activate(true);")
            .expect("restore_main_window_now activates");
        assert!(
            restore < activate,
            "tray_lifecycle.rs restore_main_window_now: restore must precede cx.activate(true)"
        );

        // show_main_window restores before cx.activate(true).
        let tray = strip_comments(include_str!("tray.rs"));
        let (s, e) = body_of(&tray, Some("pub fn show_main_window("));
        let show = &tray[s..e];
        let restore = show
            .find("crate::mac_hidden_buffers::restore_now(window);")
            .unwrap();
        let activate = show
            .find("cx.activate(true);")
            .expect("show_main_window activates");
        assert!(
            restore < activate,
            "tray.rs show_main_window: restore must precede cx.activate(true)"
        );

        // Render: safety net uncommented, gated, before the hidden-to-tray early
        // return; observer installed, gated.
        let mut render_src = strip_comments(include_str!("app/mod.rs"));
        if let Some(t) = render_src.find("#[cfg(test)]") {
            render_src.truncate(t);
        }
        let (s, e) = body_of(&render_src, Some("fn render("));
        let render = &render_src[s..e];
        let net = "crate::mac_hidden_buffers::restore_if_unhidden(window);";
        assert_eq!(
            render.matches(net).count(),
            1,
            "app/mod.rs render: expected exactly 1 uncommented restore_if_unhidden call"
        );
        let net_at = render.find(net).unwrap();
        let early = render
            .find("if self.window_hidden_to_tray {")
            .expect("render: window_hidden_to_tray early return");
        assert!(
            net_at < early,
            "app/mod.rs render: restore_if_unhidden must run before the window_hidden_to_tray early return"
        );
        assert!(
            render[..net_at].trim_end().ends_with(MACOS),
            "app/mod.rs render: restore_if_unhidden must be gated by {MACOS}"
        );
        let (s, e) = body_of(&render_src, Some("pub fn new("));
        let new_body = &render_src[s..e];
        let obs = "crate::mac_hidden_buffers::install_unhide_observer(window);";
        assert_eq!(
            new_body.matches(obs).count(),
            1,
            "app/mod.rs DownloadApp::new: expected exactly 1 uncommented install_unhide_observer call"
        );
        let obs_at = new_body.find(obs).unwrap();
        assert!(
            new_body[..obs_at].trim_end().ends_with(MACOS),
            "app/mod.rs DownloadApp::new: install_unhide_observer must be gated by {MACOS}"
        );

        // The module itself is compiled on macOS (and in tests).
        let main_top = strip_comments(include_str!("main.rs"));
        let decl = main_top
            .find("mod mac_hidden_buffers;")
            .expect("module declared");
        assert!(
            main_top[..decl]
                .trim_end()
                .ends_with("#[cfg(any(target_os = \"macos\", test))]"),
            "main.rs: mod mac_hidden_buffers must be cfg(any(target_os = \"macos\", test))"
        );

        // The safety net only restores.
        let mut module = strip_comments(include_str!("mac_hidden_buffers.rs"));
        if let Some(t) = module.find("#[cfg(test)]") {
            module.truncate(t);
        }
        let (s, e) = body_of(&module, Some("pub(crate) fn restore_if_unhidden("));
        let body = &module[s..e];
        assert!(
            body.contains("restore_view(view);"),
            "restore_if_unhidden must restore"
        );
        assert!(
            !body.contains("request_hide") && !body.contains("shrink"),
            "restore_if_unhidden must never shrink"
        );
    }

    /// Production source of this module: comments stripped, cut at the first
    /// test module.
    fn module_code() -> String {
        let mut code = strip_comments(include_str!("mac_hidden_buffers.rs"));
        if let Some(t) = code.find("#[cfg(test)]") {
            code.truncate(t);
        }
        code
    }

    fn squash(text: &str) -> String {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// Whitespace-free text of the unique item starting at header, braces included.
    fn item(code: &str, header: &str) -> String {
        let (start, end) = body_of(code, Some(header));
        squash(&code[start..=end])
    }

    /// The AppKit code cannot run on the Linux and Windows jobs, so the exact
    /// tokens that carry each behaviour are pinned inside their own item. The
    /// macOS job also runs them for real (macos_runtime_tests).
    #[test]
    fn appkit_tokens_are_pinned_inside_their_items() {
        let code = module_code();
        let pin = |header: &str, tokens: &[&str]| {
            let body = item(&code, header);
            for token in tokens {
                let token = squash(token);
                assert_eq!(
                    body.matches(&token).count(),
                    1,
                    "{header}: expected exactly one {token}"
                );
            }
        };

        assert_eq!(
            item(&code, "extern \"C\" fn will_unhide("),
            "{super::restore_now_cached();}",
            "will_unhide must do exactly one thing: restore"
        );
        pin(
            "pub(crate) fn restore_now_cached(",
            &["if let Some(view) = cached_view() { restore_view(view); }"],
        );

        let observer = "pub(super) fn install_unhide_observer(";
        pin(
            observer,
            &[
                "class_addMethod(cls, sel(c\"rusticdlApplicationWillUnhide:\"), will_unhide as *const c_void, c\"v@:@\".as_ptr(),)",
                "observer, sel(c\"rusticdlApplicationWillUnhide:\"), name, std::ptr::null_mut(),",
                "c\"NSApplicationWillUnhideNotification\".as_ptr()",
                "sel(c\"addObserver:selector:name:object:\")",
            ],
        );
        assert_eq!(
            item(&code, observer).matches("c\"rusticdlApplicationWillUnhide:\"").count(),
            2,
            "the selector registered with class_addMethod and the one given to addObserver must be the same token"
        );

        pin(
            "fn shrink_task(",
            &[
                "let op = plan_shrink(&STATE, || match view { Some(view) => unsafe { platform::view_is_hidden(view) }, None => platform::app_is_hidden(), });",
                "if op != LayerOp::SetDrawableSizeOneByOne { return; }",
                "if unsafe { platform::shrink_drawables(view) } {",
                "state().shrunk();",
                "if !unsafe { platform::view_is_hidden(view) } { restore_view(view); }",
            ],
        );
        pin(
            "pub(super) unsafe fn view_is_hidden(",
            &[
                "if app_is_hidden() { return true; }",
                "let win = send_id(view, c\"window\");",
                "!send_bool(win, c\"isVisible\")",
            ],
        );
        pin(
            "fn plan_shrink(",
            &[
                "let app_hidden = app_is_hidden();",
                "lock(state).begin_shrink_task(app_hidden)",
                "layer_op(step)",
            ],
        );
        pin(
            "fn restore_view(",
            &[
                "let needed = state().take_restore();",
                "if !needed { return; }",
                "layer_op(Step::Restore) == LayerOp::SetDrawableSizeToBackingSize",
                "platform::restore_drawables(view)",
                "state().restored();",
            ],
        );
        pin(
            "pub(crate) fn restore_if_unhidden(",
            &["if !state().is_shrunk() || unsafe { platform::view_is_hidden(view) } { return; }"],
        );
        pin(
            "pub(super) unsafe fn shrink_drawables(",
            &[
                "width: super::SHRUNK_DRAWABLE_SIDE, height: super::SHRUNK_DRAWABLE_SIDE,",
                "set_size(layer, c\"setDrawableSize:\",",
            ],
        );
        pin(
            "pub(super) unsafe fn restore_drawables(",
            &[
                "let bounds = send_rect(view, c\"bounds\");",
                "send_size_to_size(view, c\"convertSizeToBacking:\", bounds.size)",
                "set_size(layer, c\"setDrawableSize:\", backing);",
            ],
        );
    }

    /// A CGRect return needs objc_msgSend on arm64 and objc_msgSend_stret on
    /// x86_64 (Lens R2-2). Pinned per arch block, because only one compiles.
    #[test]
    fn send_rect_uses_the_right_msgsend_per_arch() {
        let code = module_code();
        let body = item(&code, "unsafe fn send_rect(");
        let arm = squash("#[cfg(target_arch = \"aarch64\")]");
        let x86 = squash("#[cfg(target_arch = \"x86_64\")]");
        let (arm_at, x86_at) = (body.find(&arm).unwrap(), body.find(&x86).unwrap());
        assert_eq!(body.matches(&arm).count(), 1);
        assert_eq!(body.matches(&x86).count(), 1);
        assert!(arm_at < x86_at);
        let arm_block = &body[arm_at..x86_at];
        let x86_block = &body[x86_at..];
        assert!(
            arm_block.contains(&squash("unsafe extern \"C\" fn(Id, Sel) -> CGRect")),
            "aarch64 returns the rect in registers: {arm_block}"
        );
        assert!(
            arm_block.contains(&squash(
                "std::mem::transmute(objc_msgSend as unsafe extern \"C\" fn())"
            )),
            "aarch64 calls objc_msgSend: {arm_block}"
        );
        assert!(
            !arm_block.contains("stret"),
            "aarch64 has no objc_msgSend_stret: {arm_block}"
        );
        for token in [
            "fn objc_msgSend_stret();",
            "unsafe extern \"C\" fn(*mut CGRect, Id, Sel)",
            "std::mem::transmute(objc_msgSend_stret as unsafe extern \"C\" fn())",
            "f(&mut rect, receiver, sel(selector));",
        ] {
            assert_eq!(
                x86_block.matches(&squash(token)).count(),
                1,
                "x86_64 block needs {token}"
            );
        }
        assert_eq!(
            code.matches("objc_msgSend_stret").count(),
            2,
            "objc_msgSend_stret may appear only in the x86_64 block"
        );
    }

    /// The call runs on every pass through its function: no return or ? before
    /// it in its innermost block, and no block around it but macOS cfg blocks.
    fn check_reachable(
        file: &str,
        source: &str,
        enclosing: &str,
        call: &str,
    ) -> Result<(), String> {
        let mut code = strip_comments(source);
        if let Some(t) = code.find("#[cfg(test)]") {
            code.truncate(t);
        }
        let (start, end) = body_of(&code, Some(enclosing));
        let body = &code[start..end];
        let at = body
            .find(call)
            .ok_or_else(|| format!("{file}: {call:?} not found in {enclosing:?}"))?;
        let bytes = body.as_bytes();
        let mut depth = 0usize;
        let mut inner_start = None;
        let mut k = at;
        while k > 0 {
            k -= 1;
            match bytes[k] {
                b'}' => depth += 1,
                b'{' if depth > 0 => depth -= 1,
                b'{' => {
                    inner_start.get_or_insert(k + 1);
                    if k > 0 && !body[..k].trim_end().ends_with(MACOS) {
                        return Err(format!(
                            "{file}: {call:?} in {enclosing:?} sits inside a block that is not a bare {MACOS} block"
                        ));
                    }
                }
                _ => {}
            }
        }
        let scope = &body[inner_start.unwrap_or(1)..at];
        for early in ["return ", "return;", "?;", "?)", "?."] {
            if scope.contains(early) {
                return Err(format!(
                    "{file}: {early:?} appears before {call:?} in {enclosing:?}, so the call can be skipped"
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn hide_and_show_calls_are_reachable() {
        let sites: &[(&str, &str, &str, &str)] = &[
            (
                "src/tray.rs",
                include_str!("tray.rs"),
                "pub fn hide_main_window(",
                "crate::mac_hidden_buffers::request_hide(window, cx);",
            ),
            (
                "src/tray.rs",
                include_str!("tray.rs"),
                "pub fn show_main_window(",
                "crate::mac_hidden_buffers::restore_now(window);",
            ),
            (
                "src/app/tray_lifecycle.rs",
                include_str!("app/tray_lifecycle.rs"),
                "fn restore_main_window_now(",
                "crate::mac_hidden_buffers::restore_now_cached();",
            ),
            (
                "src/app/settings_actions.rs",
                include_str!("app/settings_actions.rs"),
                "fn on_window_activated(",
                "crate::mac_hidden_buffers::restore_now(window);",
            ),
        ];
        let failures: Vec<String> = sites
            .iter()
            .filter_map(|(f, s, e, c)| check_reachable(f, s, e, c).err())
            .collect();
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn check_reachable_rejects_skippable_calls() {
        let early_return = "fn f() {\n    if x {\n        return;\n    }\n    #[cfg(target_os = \"macos\")]\n    crate::m::go();\n}\n";
        let err = check_reachable("t.rs", early_return, "fn f(", "crate::m::go();");
        assert!(err.unwrap_err().contains("\"return;\""));
        let after_return = "fn f() -> bool {\n    #[cfg(target_os = \"macos\")]\n    {\n        return true;\n        crate::m::go();\n    }\n}\n";
        let err = check_reachable("t.rs", after_return, "fn f(", "crate::m::go();");
        assert!(err.unwrap_err().contains("\"return \""));
        let in_if = "fn f() {\n    if x {\n        crate::m::go();\n    }\n}\n";
        let err = check_reachable("t.rs", in_if, "fn f(", "crate::m::go();");
        assert!(err.unwrap_err().contains("not a bare"));
        let fine = "fn f() -> bool {\n    #[cfg(windows)]\n    {\n        return true;\n    }\n    #[cfg(target_os = \"macos\")]\n    {\n        crate::m::go();\n        true\n    }\n}\n";
        assert_eq!(
            check_reachable("t.rs", fine, "fn f(", "crate::m::go();"),
            Ok(())
        );
    }

    #[test]
    fn strip_comments_drops_comments_but_keeps_strings() {
        let src = "a(); // b();\n/* c(); /* d(); */ e(); */\nlet u = \"http://x\"; f();";
        let out = strip_comments(src);
        assert!(!out.contains("b();"), "{out}");
        assert!(!out.contains("c();") && !out.contains("e();"), "{out}");
        assert!(out.contains("let u = \"http://x\";"), "{out}");
        assert!(out.contains("a();") && out.contains("f();"), "{out}");
    }
}

/// Real AppKit and Core Animation, run by the macOS CI job. No window server
/// or GPU is needed: a layer-backed NSView holds a CAMetalLayer.
#[cfg(all(test, target_os = "macos"))]
mod macos_runtime_tests {
    use super::{platform, state, HiddenBuffers, Step, SHRUNK_DRAWABLE_SIDE};
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::NonNull;

    type Id = *mut c_void;
    type Sel = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    struct Size {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    struct Point {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    struct Rect {
        origin: Point,
        size: Size,
    }

    #[link(name = "objc")]
    extern "C" {
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_getClass(name: *const c_char) -> Id;
        fn objc_msgSend();
    }

    // The framework's own constant, independent of the string the code under
    // test registers for.
    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        #[link_name = "NSApplicationWillUnhideNotification"]
        static APPKIT_WILL_UNHIDE_NOTIFICATION: Id;
    }

    unsafe fn sel(name: &CStr) -> Sel {
        sel_registerName(name.as_ptr())
    }

    unsafe fn class(name: &CStr) -> Id {
        let class = objc_getClass(name.as_ptr());
        assert!(!class.is_null(), "Objective-C class {name:?} is not loaded");
        class
    }

    unsafe fn send(receiver: Id, selector: &CStr) -> Id {
        let f: unsafe extern "C" fn(Id, Sel) -> Id =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector))
    }

    unsafe fn send_with_id(receiver: Id, selector: &CStr, arg: Id) {
        let f: unsafe extern "C" fn(Id, Sel, Id) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector), arg);
    }

    unsafe fn send_with_bool(receiver: Id, selector: &CStr, arg: bool) {
        let f: unsafe extern "C" fn(Id, Sel, bool) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector), arg);
    }

    unsafe fn drawable_size(layer: Id) -> Size {
        let f: unsafe extern "C" fn(Id, Sel) -> Size =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(layer, sel(c"drawableSize"))
    }

    unsafe fn set_drawable_size(layer: Id, size: Size) {
        let f: unsafe extern "C" fn(Id, Sel, Size) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(layer, sel(c"setDrawableSize:"), size);
    }

    unsafe fn backing_size(view: Id, size: Size) -> Size {
        let f: unsafe extern "C" fn(Id, Sel, Size) -> Size =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(view, sel(c"convertSizeToBacking:"), size)
    }

    unsafe fn new_view(frame: Rect) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, Rect) -> Id =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(
            send(class(c"NSView"), c"alloc"),
            sel(c"initWithFrame:"),
            frame,
        )
    }

    unsafe fn post_notification(name: Id) {
        let center = send(class(c"NSNotificationCenter"), c"defaultCenter");
        let f: unsafe extern "C" fn(Id, Sel, Id, Id) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(
            center,
            sel(c"postNotificationName:object:"),
            name,
            std::ptr::null_mut(),
        );
    }

    /// A 640x480 pt layer-hosting view whose CAMetalLayer starts at the full
    /// backing size, like a window GPUI has drawn into.
    struct Fixture {
        view: NonNull<c_void>,
        layer: Id,
        full: Size,
    }

    unsafe fn fixture() -> Fixture {
        let view = new_view(Rect {
            origin: Point { x: 10.0, y: 20.0 },
            size: Size {
                width: 640.0,
                height: 480.0,
            },
        });
        assert!(!view.is_null());
        let layer = send(class(c"CAMetalLayer"), c"layer");
        send_with_id(view, c"setLayer:", layer);
        send_with_bool(view, c"setWantsLayer:", true);
        assert_eq!(
            send(view, c"layer"),
            layer,
            "the view must host the Metal layer"
        );
        let full = backing_size(
            view,
            Size {
                width: 640.0,
                height: 480.0,
            },
        );
        assert!(
            full.width >= 640.0
                && full.height >= 480.0
                && full.width / full.height == 640.0 / 480.0,
            "unexpected backing size {full:?}"
        );
        set_drawable_size(layer, full);
        Fixture {
            view: NonNull::new(view).unwrap(),
            layer,
            full,
        }
    }

    #[test]
    fn shrink_sets_exactly_one_by_one_and_restore_sets_the_backing_size() {
        unsafe {
            let f = fixture();
            assert!(platform::shrink_drawables(f.view));
            assert_eq!(
                drawable_size(f.layer),
                Size {
                    width: SHRUNK_DRAWABLE_SIDE,
                    height: SHRUNK_DRAWABLE_SIDE
                },
                "shrunk layer must be exactly 1x1"
            );
            assert!(platform::restore_drawables(f.view));
            assert_eq!(
                drawable_size(f.layer),
                f.full,
                "restore must return the layer to the view's backing size, width and height not swapped"
            );
        }
    }

    #[test]
    fn will_unhide_notification_restores_a_shrunk_layer() {
        unsafe {
            let f = fixture();
            *state() = HiddenBuffers::new();
            super::remember_view(Some(f.view));
            {
                let mut s = state();
                assert!(s.request_hide());
                assert_eq!(s.begin_shrink_task(true), Step::Shrink);
            }
            assert!(platform::shrink_drawables(f.view));
            state().shrunk();
            assert_eq!(drawable_size(f.layer).width, SHRUNK_DRAWABLE_SIDE);

            platform::install_unhide_observer();
            post_notification(APPKIT_WILL_UNHIDE_NOTIFICATION);

            assert_eq!(
                drawable_size(f.layer),
                f.full,
                "NSApplicationWillUnhideNotification must restore the drawables"
            );
            assert!(!state().is_shrunk());
        }
    }

    #[test]
    fn view_is_hidden_detects_ordered_out_window_when_app_is_not_hidden() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::OnceLock;

        #[link(name = "objc")]
        extern "C" {
            fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
            fn objc_registerClassPair(cls: Id);
            fn class_addMethod(cls: Id, sel: Sel, imp: *const c_void, types: *const c_char) -> i8;
        }

        static WIN_VISIBLE: AtomicBool = AtomicBool::new(false);
        static WIN_PTR: AtomicUsize = AtomicUsize::new(0);

        extern "C" fn imp_is_visible(_this: Id, _cmd: Sel) -> i8 {
            i8::from(WIN_VISIBLE.load(Ordering::SeqCst))
        }

        extern "C" fn imp_window(_this: Id, _cmd: Sel) -> Id {
            WIN_PTR.load(Ordering::SeqCst) as Id
        }

        static CLASSES: OnceLock<(usize, usize)> = OnceLock::new();
        let (win_cls, view_cls) = *CLASSES.get_or_init(|| unsafe {
            let ns_object = class(c"NSObject");
            let w = objc_allocateClassPair(ns_object, c"RusticdlTestHiddenWindow".as_ptr(), 0);
            assert!(!w.is_null());
            assert_ne!(
                class_addMethod(
                    w,
                    sel(c"isVisible"),
                    imp_is_visible as *const c_void,
                    c"B@:".as_ptr(),
                ),
                0
            );
            objc_registerClassPair(w);

            let v = objc_allocateClassPair(ns_object, c"RusticdlTestHiddenView".as_ptr(), 0);
            assert!(!v.is_null());
            assert_ne!(
                class_addMethod(
                    v,
                    sel(c"window"),
                    imp_window as *const c_void,
                    c"@@:".as_ptr(),
                ),
                0
            );
            objc_registerClassPair(v);
            (w as usize, v as usize)
        });

        unsafe {
            let win = send(win_cls as Id, c"new");
            let view = send(view_cls as Id, c"new");
            WIN_PTR.store(win as usize, Ordering::SeqCst);

            WIN_VISIBLE.store(false, Ordering::SeqCst);
            assert!(
                platform::view_is_hidden(NonNull::new(view).unwrap()),
                "ordered-out window (isVisible == NO) must count as hidden"
            );

            WIN_VISIBLE.store(true, Ordering::SeqCst);
            assert!(
                !platform::view_is_hidden(NonNull::new(view).unwrap()),
                "visible window with unhidden app must not count as hidden"
            );

            let release_f: unsafe extern "C" fn(Id, Sel) =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            release_f(view, sel(c"release"));
            release_f(win, sel(c"release"));
        }
    }
}

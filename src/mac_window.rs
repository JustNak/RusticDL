//! macOS per-window hide and independent popup presentation.
//!
//! GPUI 0.2.2 maps `WindowKind::Floating` to a normal `NSWindow` at
//! `NSNormalWindowLevel` with default `collectionBehavior` and `canHide = YES`,
//! and only calls `makeKeyAndOrderFront:` without activating. Meanwhile
//! `cx.hide()` calls `[NSApp hide:nil]`, hiding the entire application.
//!
//! Together those caused download prompt and progress popups to stay hidden
//! until the user focused the main window:
//! - While `[NSApp isHidden] == YES`, AppKit suppresses new normal `NSWindow`s.
//! - While another app (the browser) is active, `makeKeyAndOrderFront:` orders
//!   the popup behind the active app (and on RusticDL's old Space).
//!
//! Here we:
//! 1. Hide the main window via `[NSWindow orderOut:nil]` on close-to-background
//!    so `[NSApp isHidden]` stays `NO` while `[mainWindow isVisible]` becomes `NO`.
//! 2. Present browser-capture popups independently on the active Space (even
//!    over fullscreen browsers and even when Cmd+H hid the app) without raising
//!    the unfocused main window (`NSApplicationActivateIgnoringOtherApps` without
//!    `NSApplicationActivateAllWindows`).

/// `NSWindowCollectionBehaviorCanJoinAllSpaces` (1 << 0).
/// Mutually exclusive with `MoveToActiveSpace` in AppKit; must NOT be combined.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: usize = 1 << 0;

/// `NSWindowCollectionBehaviorMoveToActiveSpace` (1 << 1).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) const COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE: usize = 1 << 1;

/// `NSWindowCollectionBehaviorFullScreenAuxiliary` (1 << 8).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) const COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY: usize = 1 << 8;

/// `NSApplicationActivateAllWindows` (1 << 0).
/// Must NOT be passed when presenting a popup, or AppKit raises the unfocused
/// main window alongside the popup.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const ACTIVATE_ALL_WINDOWS: usize = 1 << 0;

/// `NSApplicationActivateIgnoringOtherApps` (1 << 1).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) const ACTIVATE_IGNORING_OTHER_APPS: usize = 1 << 1;

/// Pure AppKit presentation plan for a browser-capture popup window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) struct PopupPresentationPlan {
    pub(crate) collection_behavior: usize,
    pub(crate) can_hide: bool,
    pub(crate) order_front_regardless: bool,
    pub(crate) make_key_and_order_front: bool,
    pub(crate) activate_options: Option<usize>,
}

/// Decide how to present an independent capture popup on macOS.
///
/// When `[NSApp isHidden]` is `true` (the user pressed Cmd+H), activating the
/// app would unhide every window with `canHide == YES` (popping the main window
/// back onto screen). In that state we skip `activateWithOptions:` and rely on
/// `canHide = NO` + `orderFrontRegardless` so only the popup appears.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn plan_popup_presentation(app_is_hidden: bool) -> PopupPresentationPlan {
    PopupPresentationPlan {
        collection_behavior: COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE
            | COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY,
        can_hide: false,
        order_front_regardless: true,
        make_key_and_order_front: true,
        activate_options: if app_is_hidden {
            None
        } else {
            Some(ACTIVATE_IGNORING_OTHER_APPS)
        },
    }
}

/// Order out only this GPUI window on macOS (`[NSWindow orderOut:nil]`),
/// leaving `[NSApp isHidden] == NO` so capture popups remain independent.
#[cfg(target_os = "macos")]
pub(crate) fn order_out_window(window: &gpui::Window) -> bool {
    let Some(win) = platform::ns_window(window) else {
        return false;
    };
    unsafe { platform::order_out_ns_window(win) }
}

/// Present a capture popup window independently on macOS without requiring or
/// raising the main window.
#[cfg(target_os = "macos")]
pub(crate) fn present_independent_popup(window: &gpui::Window) -> bool {
    let Some(win) = platform::ns_window(window) else {
        return false;
    };
    let plan = plan_popup_presentation(platform::app_is_hidden());
    unsafe { platform::apply_popup_presentation(win, plan) };
    true
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::NonNull;

    use super::PopupPresentationPlan;

    type Id = *mut c_void;
    type Sel = *mut c_void;
    /// BOOL is bool on arm64 and signed char on x86_64; both are one byte.
    type Bool = i8;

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

    unsafe fn send_void(receiver: Id, selector: &CStr) {
        let f: unsafe extern "C" fn(Id, Sel) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector));
    }

    unsafe fn send_void_id(receiver: Id, selector: &CStr, arg: Id) {
        let f: unsafe extern "C" fn(Id, Sel, Id) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector), arg);
    }

    unsafe fn send_void_bool(receiver: Id, selector: &CStr, arg: bool) {
        let f: unsafe extern "C" fn(Id, Sel, Bool) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector), if arg { 1 } else { 0 });
    }

    unsafe fn send_void_usize(receiver: Id, selector: &CStr, arg: usize) {
        let f: unsafe extern "C" fn(Id, Sel, usize) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector), arg);
    }

    unsafe fn send_bool_usize(receiver: Id, selector: &CStr, arg: usize) -> bool {
        let f: unsafe extern "C" fn(Id, Sel, usize) -> Bool =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector), arg) != 0
    }

    unsafe fn responds_to(receiver: Id, selector: &CStr) -> bool {
        let f: unsafe extern "C" fn(Id, Sel, Sel) -> Bool =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(c"respondsToSelector:"), sel(selector)) != 0
    }

    /// Resolve the `NSWindow*` backing a GPUI `Window` via its `NSView`.
    pub(super) fn ns_window(window: &gpui::Window) -> Option<NonNull<c_void>> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let view = match handle.as_raw() {
            RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr(),
            _ => return None,
        };
        unsafe {
            if !responds_to(view, c"window") {
                return None;
            }
            NonNull::new(send_id(view, c"window"))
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

    /// Order out `ns_window` via `[ns_window orderOut:nil]`.
    ///
    /// # Safety
    /// `ns_window` must be a live `NSWindow*`, called on the main thread.
    pub(super) unsafe fn order_out_ns_window(ns_window: NonNull<c_void>) -> bool {
        let win = ns_window.as_ptr();
        if !responds_to(win, c"orderOut:") {
            return false;
        }
        send_void_id(win, c"orderOut:", std::ptr::null_mut());
        true
    }

    /// Apply `PopupPresentationPlan` to a live `NSWindow*`.
    ///
    /// # Safety
    /// `ns_window` must be a live `NSWindow*`, called on the main thread.
    pub(super) unsafe fn apply_popup_presentation(
        ns_window: NonNull<c_void>,
        plan: PopupPresentationPlan,
    ) {
        let win = ns_window.as_ptr();
        if responds_to(win, c"setCollectionBehavior:") {
            send_void_usize(win, c"setCollectionBehavior:", plan.collection_behavior);
        }
        if responds_to(win, c"setCanHide:") {
            send_void_bool(win, c"setCanHide:", plan.can_hide);
        }
        if plan.order_front_regardless && responds_to(win, c"orderFrontRegardless") {
            send_void(win, c"orderFrontRegardless");
        }
        if plan.make_key_and_order_front && responds_to(win, c"makeKeyAndOrderFront:") {
            send_void_id(win, c"makeKeyAndOrderFront:", std::ptr::null_mut());
        }
        if let Some(opts) = plan.activate_options {
            let cls = objc_getClass(c"NSRunningApplication".as_ptr());
            if !cls.is_null() {
                let current = send_id(cls, c"currentApplication");
                if !current.is_null() && responds_to(current, c"activateWithOptions:") {
                    let _ = send_bool_usize(current, c"activateWithOptions:", opts);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        plan_popup_presentation, ACTIVATE_ALL_WINDOWS, ACTIVATE_IGNORING_OTHER_APPS,
        COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES, COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY,
        COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE,
    };

    #[test]
    fn plan_when_app_not_hidden_activates_ignoring_other_apps_without_all_windows() {
        let plan = plan_popup_presentation(false);
        assert!(!plan.can_hide);
        assert!(plan.order_front_regardless);
        assert!(plan.make_key_and_order_front);
        let opts = plan
            .activate_options
            .expect("unhidden app activates to give popup keyboard focus");
        assert_ne!(opts & ACTIVATE_IGNORING_OTHER_APPS, 0);
        assert_eq!(
            opts & ACTIVATE_ALL_WINDOWS,
            0,
            "ActivateAllWindows must never be set or the unfocused main window rises too"
        );
    }

    #[test]
    fn plan_when_app_is_hidden_skips_app_activation_and_keeps_can_hide_false() {
        let plan = plan_popup_presentation(true);
        assert!(
            !plan.can_hide,
            "canHide must be false so AppKit displays the popup while [NSApp isHidden] == YES"
        );
        assert!(plan.order_front_regardless);
        assert!(plan.make_key_and_order_front);
        assert_eq!(
            plan.activate_options, None,
            "activating a hidden NSApplication unhides the whole app and its main window"
        );
    }

    #[test]
    fn collection_behavior_moves_to_active_space_without_joining_all_spaces() {
        for app_hidden in [false, true] {
            let b = plan_popup_presentation(app_hidden).collection_behavior;
            assert_ne!(b & COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE, 0);
            assert_ne!(b & COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY, 0);
            assert_eq!(
                b & COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES,
                0,
                "CanJoinAllSpaces and MoveToActiveSpace are mutually exclusive in AppKit"
            );
            assert_eq!(
                b,
                COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE
                    | COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY
            );
        }
    }

    fn lf(source: &str) -> String {
        source.replace("\r\n", "\n")
    }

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
                    } else if b[i] == '"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                out.extend(&b[start..i]);
            } else {
                out.push(c);
                i += 1;
            }
        }
        out
    }

    fn body_of(code: &str, enclosing: &str) -> (usize, usize) {
        let from = code
            .find(enclosing)
            .unwrap_or_else(|| panic!("enclosing {enclosing:?} not found"));
        let mut depth = 0usize;
        let mut open = None;
        for (i, ch) in code[from..].char_indices() {
            match ch {
                '{' => {
                    if depth == 0 {
                        open = Some(from + i);
                    }
                    depth += 1;
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return (open.unwrap(), from + i);
                    }
                }
                _ => {}
            }
        }
        panic!("unbalanced braces in {enclosing:?}");
    }

    fn squash(text: &str) -> String {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }

    fn item(code: &str, header: &str) -> String {
        let (start, end) = body_of(code, header);
        squash(&code[start..=end])
    }

    fn module_code() -> String {
        let mut code = strip_comments(include_str!("mac_window.rs"));
        if let Some(t) = code.find("#[cfg(test)]") {
            code.truncate(t);
        }
        code
    }

    #[test]
    fn call_sites_are_wired() {
        const MACOS: &str = "#[cfg(target_os = \"macos\")]";

        // 1. main.rs declares mod mac_window under #[cfg(any(target_os = "macos", test))].
        let main = strip_comments(include_str!("main.rs"));
        let decl = main
            .find("mod mac_window;")
            .expect("main.rs must declare mod mac_window;");
        assert!(
            main[..decl]
                .trim_end()
                .ends_with("#[cfg(any(target_os = \"macos\", test))]"),
            "main.rs: mod mac_window must be gated by #[cfg(any(target_os = \"macos\", test))]"
        );

        // 2. tray.rs hide_main_window uses order_out_window and no longer calls cx.hide().
        let mut tray = strip_comments(include_str!("tray.rs"));
        if let Some(t) = tray.find("#[cfg(test)]") {
            tray.truncate(t);
        }
        let (s, e) = body_of(&tray, "pub fn hide_main_window(");
        let hide_body = &tray[s..=e];
        let order_out = "crate::mac_window::order_out_window(window)";
        assert_eq!(
            hide_body.matches(order_out).count(),
            1,
            "tray.rs hide_main_window must call {order_out} exactly once"
        );
        assert!(
            !hide_body.contains("cx.hide("),
            "tray.rs hide_main_window must not call cx.hide() (app-wide hide blocks capture popups)"
        );
        let order_out_at = hide_body.find(order_out).unwrap();
        let request_hide_at = hide_body
            .find("crate::mac_hidden_buffers::request_hide(window, cx);")
            .expect("hide_main_window still schedules mac_hidden_buffers::request_hide");
        assert!(
            order_out_at < request_hide_at,
            "order_out_window must run before request_hide so isVisible is already NO"
        );

        // 3. prompt_window/open.rs open_capture_window presents popups independently on macOS.
        let mut open = strip_comments(include_str!("prompt_window/open.rs"));
        if let Some(t) = open.find("#[cfg(test)]") {
            open.truncate(t);
        }
        let (s, e) = body_of(&open, "fn open_capture_window<F>(");
        let open_body = &open[s..=e];
        let present = "crate::mac_window::present_independent_popup(window);";
        assert_eq!(
            open_body.matches(present).count(),
            1,
            "open_capture_window must call {present} exactly once"
        );
        let present_at = open_body.find(present).unwrap();
        assert!(
            open_body[..present_at].trim_end().ends_with(MACOS),
            "open_capture_window: present_independent_popup must be gated by {MACOS}"
        );
        let cascade_at = open_body
            .find("cascade_window(window, cascade_index);")
            .expect("open_capture_window cascades before presenting");
        assert!(
            cascade_at < present_at,
            "open_capture_window: cascade_window must run before present_independent_popup"
        );
    }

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

        pin(
            "pub(super) unsafe fn order_out_ns_window(",
            &[
                "responds_to(win, c\"orderOut:\")",
                "send_void_id(win, c\"orderOut:\", std::ptr::null_mut());",
            ],
        );
        pin(
            "pub(super) unsafe fn apply_popup_presentation(",
            &[
                "send_void_usize(win, c\"setCollectionBehavior:\", plan.collection_behavior);",
                "send_void_bool(win, c\"setCanHide:\", plan.can_hide);",
                "send_void(win, c\"orderFrontRegardless\");",
                "send_void_id(win, c\"makeKeyAndOrderFront:\", std::ptr::null_mut());",
                "objc_getClass(c\"NSRunningApplication\".as_ptr())",
                "send_id(cls, c\"currentApplication\")",
                "send_bool_usize(current, c\"activateWithOptions:\", opts)",
            ],
        );
        pin(
            "pub(super) fn ns_window(",
            &[
                "responds_to(view, c\"window\")",
                "send_id(view, c\"window\")",
            ],
        );
    }
}

/// Real Objective-C runtime tests run by the macOS CI job.
///
/// Uses an `NSObject` subclass rather than instantiating `NSWindow` because
/// `cargo test` runs tests on worker threads and AppKit aborts if `NSWindow`
/// is initialized off the main thread. This still exercises every real
/// `objc_msgSend` / `respondsToSelector:` call in `platform`.
#[cfg(all(test, target_os = "macos"))]
mod macos_runtime_tests {
    use super::{
        plan_popup_presentation, platform, COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY,
        COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE,
    };
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    type Id = *mut c_void;
    type Sel = *mut c_void;
    type Bool = i8;

    #[link(name = "objc")]
    extern "C" {
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_getClass(name: *const c_char) -> Id;
        fn objc_msgSend();
        fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
        fn objc_registerClassPair(cls: Id);
        fn class_addMethod(cls: Id, sel: Sel, imp: *const c_void, types: *const c_char) -> Bool;
    }

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static RECORDED_COLLECTION_BEHAVIOR: AtomicUsize = AtomicUsize::new(0);
    static RECORDED_CAN_HIDE: AtomicBool = AtomicBool::new(true);
    static ORDER_FRONT_REGARDLESS_CALLS: AtomicUsize = AtomicUsize::new(0);
    static MAKE_KEY_AND_ORDER_FRONT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static ORDER_OUT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static VISIBLE: AtomicBool = AtomicBool::new(true);

    extern "C" fn imp_set_collection_behavior(_this: Id, _cmd: Sel, behavior: usize) {
        RECORDED_COLLECTION_BEHAVIOR.store(behavior, Ordering::SeqCst);
    }

    extern "C" fn imp_set_can_hide(_this: Id, _cmd: Sel, can_hide: Bool) {
        RECORDED_CAN_HIDE.store(can_hide != 0, Ordering::SeqCst);
    }

    extern "C" fn imp_order_front_regardless(_this: Id, _cmd: Sel) {
        ORDER_FRONT_REGARDLESS_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn imp_make_key_and_order_front(_this: Id, _cmd: Sel, _sender: Id) {
        MAKE_KEY_AND_ORDER_FRONT_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn imp_order_out(_this: Id, _cmd: Sel, _sender: Id) {
        ORDER_OUT_CALLS.fetch_add(1, Ordering::SeqCst);
        VISIBLE.store(false, Ordering::SeqCst);
    }

    unsafe fn sel(name: &CStr) -> Sel {
        sel_registerName(name.as_ptr())
    }

    unsafe fn send_id(receiver: Id, selector: &CStr) -> Id {
        let f: unsafe extern "C" fn(Id, Sel) -> Id =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector))
    }

    unsafe fn send_void(receiver: Id, selector: &CStr) {
        let f: unsafe extern "C" fn(Id, Sel) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(receiver, sel(selector));
    }

    fn test_window_class() -> Id {
        static CLS: OnceLock<usize> = OnceLock::new();
        *CLS.get_or_init(|| unsafe {
            let superclass = objc_getClass(c"NSObject".as_ptr());
            assert!(!superclass.is_null(), "NSObject class");
            let cls = objc_allocateClassPair(superclass, c"RusticdlTestMacWindow".as_ptr(), 0);
            assert!(!cls.is_null(), "allocate RusticdlTestMacWindow");
            assert_ne!(
                class_addMethod(
                    cls,
                    sel(c"setCollectionBehavior:"),
                    imp_set_collection_behavior as *const c_void,
                    c"v@:Q".as_ptr(),
                ),
                0
            );
            assert_ne!(
                class_addMethod(
                    cls,
                    sel(c"setCanHide:"),
                    imp_set_can_hide as *const c_void,
                    c"v@:B".as_ptr(),
                ),
                0
            );
            assert_ne!(
                class_addMethod(
                    cls,
                    sel(c"orderFrontRegardless"),
                    imp_order_front_regardless as *const c_void,
                    c"v@:".as_ptr(),
                ),
                0
            );
            assert_ne!(
                class_addMethod(
                    cls,
                    sel(c"makeKeyAndOrderFront:"),
                    imp_make_key_and_order_front as *const c_void,
                    c"v@:@".as_ptr(),
                ),
                0
            );
            assert_ne!(
                class_addMethod(
                    cls,
                    sel(c"orderOut:"),
                    imp_order_out as *const c_void,
                    c"v@:@".as_ptr(),
                ),
                0
            );
            objc_registerClassPair(cls);
            cls as usize
        }) as Id
    }

    unsafe fn new_test_window() -> NonNull<c_void> {
        let obj = send_id(test_window_class(), c"new");
        NonNull::new(obj).expect("new RusticdlTestMacWindow")
    }

    #[test]
    fn apply_popup_presentation_dispatches_all_selectors_with_expected_values() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        RECORDED_COLLECTION_BEHAVIOR.store(0, Ordering::SeqCst);
        RECORDED_CAN_HIDE.store(true, Ordering::SeqCst);
        ORDER_FRONT_REGARDLESS_CALLS.store(0, Ordering::SeqCst);
        MAKE_KEY_AND_ORDER_FRONT_CALLS.store(0, Ordering::SeqCst);

        unsafe {
            let win = new_test_window();
            let plan = plan_popup_presentation(true);
            platform::apply_popup_presentation(win, plan);

            assert_eq!(
                RECORDED_COLLECTION_BEHAVIOR.load(Ordering::SeqCst),
                COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE
                    | COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY
            );
            assert!(!RECORDED_CAN_HIDE.load(Ordering::SeqCst));
            assert_eq!(ORDER_FRONT_REGARDLESS_CALLS.load(Ordering::SeqCst), 1);
            assert_eq!(MAKE_KEY_AND_ORDER_FRONT_CALLS.load(Ordering::SeqCst), 1);

            send_void(win.as_ptr(), c"release");
        }
    }

    #[test]
    fn order_out_ns_window_dispatches_order_out_selector() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ORDER_OUT_CALLS.store(0, Ordering::SeqCst);
        VISIBLE.store(true, Ordering::SeqCst);

        unsafe {
            let win = new_test_window();
            assert!(platform::order_out_ns_window(win));
            assert_eq!(ORDER_OUT_CALLS.load(Ordering::SeqCst), 1);
            assert!(!VISIBLE.load(Ordering::SeqCst));
            send_void(win.as_ptr(), c"release");
        }
    }
}

//! Sleek, RusticDL-themed Win32 progress & error UI for the updater process.
//!
//! Uses pure Win32 + DWM + double-buffered GDI (zero GPU/WebView dependencies) so the
//! updater stays tiny, fast, and crash-proof while matching RusticDL's Light/Dark
//! theme, accent color, typography, and Windows 11 rounded chrome.

use crate::work::UpdatePhase;

#[cfg(windows)]
use std::sync::mpsc;
#[cfg(windows)]
use std::thread;

pub trait ProgressSink: Send + Sync {
    fn set_status(&self, text: String);
    fn set_detail(&self, text: String);
    fn set_phase(&self, phase: UpdatePhase);
    fn set_progress_percent(&self, percent: u32);
    fn set_progress_unknown(&self);
}

#[derive(Debug, Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct UiConfig {
    pub title: String,
    pub version_badge: Option<String>,
    pub release_page: Option<String>,
    pub theme_hint: Option<String>,
    pub accent_hint: Option<String>,
}

/// Run `work` on a background thread while showing the themed updater card.
///
/// If `error_of(&outcome)` returns `Some(message)`, the window transitions in-place
/// into a themed error card with "Open Release Page" / "Close" actions so the user
/// sees a cohesive UI instead of a plain white MessageBox.
pub fn run_with_progress_window<F, E, T>(config: &UiConfig, work: F, error_of: E) -> T
where
    F: FnOnce(&dyn ProgressSink) -> T + Send + std::panic::UnwindSafe + 'static,
    E: Fn(&T) -> Option<String> + Send + 'static,
    T: Send + 'static,
{
    #[cfg(windows)]
    {
        windows_ui::run(config, work, error_of)
    }
    #[cfg(not(windows))]
    {
        let _ = (config, error_of);
        struct Noop;
        impl ProgressSink for Noop {
            fn set_status(&self, _text: String) {}
            fn set_detail(&self, _text: String) {}
            fn set_phase(&self, _phase: UpdatePhase) {}
            fn set_progress_percent(&self, _percent: u32) {}
            fn set_progress_unknown(&self) {}
        }
        work(&Noop)
    }
}

/// Fallback modal error dialog used only before the updater window exists
/// (invalid CLI arguments or another updater instance already running).
#[cfg(windows)]
pub fn show_error_message(title: &str, message: &str, release_page: Option<&str>) {
    windows_ui::error_dialog(title, message, release_page);
}

/// RGB triple (0..255) converted to Win32 `COLORREF` (`0x00BBGGRR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    #[cfg(windows)]
    pub(crate) const fn colorref(self) -> u32 {
        (self.0 as u32) | ((self.1 as u32) << 8) | ((self.2 as u32) << 16)
    }

    pub(crate) fn mix(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let inv = 1.0 - t;
        Rgb(
            (self.0 as f32 * inv + other.0 as f32 * t).round() as u8,
            (self.1 as f32 * inv + other.1 as f32 * t).round() as u8,
            (self.2 as f32 * inv + other.2 as f32 * t).round() as u8,
        )
    }

    pub(crate) fn relative_luminance(self) -> f32 {
        (0.2126 * self.0 as f32 + 0.7152 * self.1 as f32 + 0.0722 * self.2 as f32) / 255.0
    }
}

/// Resolved palette mirroring RusticDL's `gpui-component` Light & Dark themes.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Palette {
    pub is_dark: bool,
    pub bg: Rgb,
    pub surface: Rgb,
    pub surface_hover: Rgb,
    pub border: Rgb,
    pub fg: Rgb,
    pub muted: Rgb,
    pub subtle: Rgb,
    pub track: Rgb,
    pub accent: Rgb,
    pub accent_hover: Rgb,
    pub accent_fg: Rgb,
    pub danger: Rgb,
    pub success: Rgb,
}

impl Palette {
    pub(crate) fn build(is_dark: bool, accent_override: Option<Rgb>) -> Self {
        if is_dark {
            let accent = accent_override.unwrap_or(Rgb(0xF5, 0xF5, 0xF5));
            let accent_hover = if accent.relative_luminance() > 0.55 {
                accent.mix(Rgb(0x00, 0x00, 0x00), 0.12)
            } else {
                accent.mix(Rgb(0xFF, 0xFF, 0xFF), 0.14)
            };
            let accent_fg = if accent.relative_luminance() > 0.55 {
                Rgb(0x17, 0x17, 0x17)
            } else {
                Rgb(0xFA, 0xFA, 0xFA)
            };
            Self {
                is_dark: true,
                bg: Rgb(0x0A, 0x0A, 0x0A),
                surface: Rgb(0x17, 0x17, 0x17),
                surface_hover: Rgb(0x26, 0x26, 0x26),
                border: Rgb(0x26, 0x26, 0x26),
                fg: Rgb(0xFA, 0xFA, 0xFA),
                muted: Rgb(0xA3, 0xA3, 0xA3),
                subtle: Rgb(0x52, 0x52, 0x52),
                track: Rgb(0x26, 0x26, 0x26),
                accent,
                accent_hover,
                accent_fg,
                danger: Rgb(0xEF, 0x44, 0x44),
                success: Rgb(0x22, 0xC5, 0x5E),
            }
        } else {
            let accent = accent_override.unwrap_or(Rgb(0x17, 0x17, 0x17));
            let accent_hover = if accent.relative_luminance() > 0.55 {
                accent.mix(Rgb(0x00, 0x00, 0x00), 0.10)
            } else {
                accent.mix(Rgb(0xFF, 0xFF, 0xFF), 0.14)
            };
            let accent_fg = if accent.relative_luminance() > 0.55 {
                Rgb(0x17, 0x17, 0x17)
            } else {
                Rgb(0xFA, 0xFA, 0xFA)
            };
            Self {
                is_dark: false,
                bg: Rgb(0xFF, 0xFF, 0xFF),
                surface: Rgb(0xF5, 0xF5, 0xF5),
                surface_hover: Rgb(0xE8, 0xE8, 0xE8),
                border: Rgb(0xE5, 0xE5, 0xE5),
                fg: Rgb(0x0A, 0x0A, 0x0A),
                muted: Rgb(0x73, 0x73, 0x73),
                subtle: Rgb(0xA3, 0xA3, 0xA3),
                track: Rgb(0xE5, 0xE5, 0xE5),
                accent,
                accent_hover,
                accent_fg,
                danger: Rgb(0xEF, 0x44, 0x44),
                success: Rgb(0x22, 0xC5, 0x5E),
            }
        }
    }
}

pub(crate) fn parse_hex_rgb(raw: &str) -> Option<Rgb> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Rgb(r, g, b))
}

/// Convert HSL (`h` 0..360, `s` 0..100, `l` 0..100) to RGB — matches RusticDL's custom accent.
pub(crate) fn hsl_to_rgb(hue: f32, saturation: f32, lightness: f32) -> Rgb {
    let h = hue.rem_euclid(360.0);
    let s = saturation.clamp(0.0, 100.0) / 100.0;
    let l = lightness.clamp(0.0, 100.0) / 100.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = if (0.0..60.0).contains(&h) {
        (c, x, 0.0)
    } else if (60.0..120.0).contains(&h) {
        (x, c, 0.0)
    } else if (120.0..180.0).contains(&h) {
        (0.0, c, x)
    } else if (180.0..240.0).contains(&h) {
        (0.0, x, c)
    } else if (240.0..300.0).contains(&h) {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    Rgb(
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// Exact `gpui-component` preset accent colors (scale 400 dark / 600 light; slate 300/700).
pub(crate) fn accent_preset_rgb(preset: &str, is_dark: bool) -> Option<Rgb> {
    match preset.trim().to_ascii_lowercase().as_str() {
        "default" | "" => None,
        "blue" => Some(if is_dark {
            Rgb(0x60, 0xA5, 0xFA)
        } else {
            Rgb(0x25, 0x63, 0xEB)
        }),
        "cyan" => Some(if is_dark {
            Rgb(0x22, 0xD3, 0xEE)
        } else {
            Rgb(0x08, 0x91, 0xB2)
        }),
        "emerald" => Some(if is_dark {
            Rgb(0x34, 0xD3, 0x99)
        } else {
            Rgb(0x05, 0x96, 0x69)
        }),
        "amber" => Some(if is_dark {
            Rgb(0xFB, 0xBF, 0x24)
        } else {
            Rgb(0xD9, 0x77, 0x06)
        }),
        "rose" => Some(if is_dark {
            Rgb(0xFB, 0x71, 0x85)
        } else {
            Rgb(0xE1, 0x1D, 0x48)
        }),
        "violet" => Some(if is_dark {
            Rgb(0xA7, 0x8B, 0xFA)
        } else {
            Rgb(0x7C, 0x3A, 0xED)
        }),
        "orange" => Some(if is_dark {
            Rgb(0xFB, 0x92, 0x3C)
        } else {
            Rgb(0xEA, 0x58, 0x0C)
        }),
        "slate" => Some(if is_dark {
            Rgb(0xD1, 0xD5, 0xDB)
        } else {
            Rgb(0x37, 0x41, 0x51)
        }),
        _ => None,
    }
}

/// Lightweight JSON string/number extraction from RusticDL's `settings.json`
/// without pulling `serde_json` into the standalone updater crate.
pub(crate) fn extract_json_string<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let idx = json.find(&needle)?;
    let rest = &json[idx + needle.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let after_quote = after_colon.strip_prefix('"')?;
    let end = after_quote.find('"')?;
    Some(&after_quote[..end])
}

pub(crate) fn extract_json_f32(json: &str, key: &str) -> Option<f32> {
    let needle = format!("\"{key}\"");
    let idx = json.find(&needle)?;
    let rest = &json[idx + needle.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let end = after_colon
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .unwrap_or(after_colon.len());
    after_colon[..end].parse::<f32>().ok()
}

/// Resolve updater palette from CLI hints, falling back to RusticDL's `settings.json`
/// and finally the OS theme preference.
pub(crate) fn resolve_palette(
    theme_hint: Option<&str>,
    accent_hint: Option<&str>,
    settings_json: Option<&str>,
    system_is_dark: bool,
) -> Palette {
    let theme_str = theme_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| settings_json.and_then(|j| extract_json_string(j, "theme")));

    let is_dark = match theme_str.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("dark") => true,
        Some("light") => false,
        Some("system") | None => system_is_dark,
        _ => system_is_dark,
    };

    let accent_override = accent_hint.and_then(parse_hex_rgb).or_else(|| {
        let json = settings_json?;
        let preset = extract_json_string(json, "accentPreset")?;
        if preset.eq_ignore_ascii_case("custom") {
            let h = extract_json_f32(json, "accentHue").unwrap_or(220.0);
            let s = extract_json_f32(json, "accentSaturation").unwrap_or(80.0);
            let l = extract_json_f32(json, "accentLightness").unwrap_or(55.0);
            Some(hsl_to_rgb(h, s, l))
        } else {
            accent_preset_rgb(preset, is_dark)
        }
    });

    Palette::build(is_dark, accent_override)
}

#[cfg(windows)]
mod windows_ui {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_BORDER_COLOR,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateRoundRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint,
        FillRect, GetMonitorInfoW, IntersectClipRect, InvalidateRect, MonitorFromPoint,
        MonitorFromWindow, RestoreDC, RoundRect, SaveDC, SelectClipRgn, SelectObject, SetBkMode,
        SetTextColor, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
        DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
        DT_VCENTER, DT_WORDBREAK, FF_SWISS, FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HFONT,
        MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, OUT_DEFAULT_PRECIS,
        PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    };
    use windows::Win32::UI::Controls::MARGINS;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, DrawIconEx,
        GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowRect, KillTimer,
        LoadCursorW, LoadImageW, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW,
        SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        TranslateMessage, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, DI_NORMAL, GWLP_USERDATA, HICON,
        HTCAPTION, HTCLIENT, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDYES, IMAGE_ICON,
        LR_SHARED, MB_ICONERROR, MB_OK, MB_YESNO, MESSAGEBOX_RESULT, MSG, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOW, WM_APP, WM_CLOSE, WM_CREATE, WM_DESTROY,
        WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST,
        WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_TIMER, WNDCLASSW, WS_CLIPCHILDREN, WS_EX_APPWINDOW,
        WS_POPUP,
    };

    const VK_RETURN_CODE: u16 = 0x0D;
    const VK_ESCAPE_CODE: u16 = 0x1B;

    const WM_UPD_REFRESH: u32 = WM_APP + 1;
    const WM_UPD_DONE: u32 = WM_APP + 2;
    const WM_UPD_ERROR: u32 = WM_APP + 3;
    const TIMER_ANIM_ID: usize = 1;
    const ANIM_INTERVAL_MS: u32 = 16;

    const LOGICAL_W: i32 = 448;
    const LOGICAL_H_PROGRESS: i32 = 188;
    const LOGICAL_H_ERROR: i32 = 252;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ProgressMode {
        Unknown,
        Percent(u32),
    }

    struct Snapshot {
        status: String,
        detail: String,
        phase: UpdatePhase,
        progress: ProgressMode,
        error_message: Option<String>,
    }

    struct SharedState {
        snapshot: Mutex<Snapshot>,
        hwnd: AtomicIsize,
        done: AtomicBool,
        ready: (Mutex<bool>, Condvar),
    }

    struct UiSink {
        state: Arc<SharedState>,
    }

    impl ProgressSink for UiSink {
        fn set_status(&self, text: String) {
            if let Ok(mut g) = self.state.snapshot.lock() {
                g.status = text;
            }
            post(self.state.hwnd.load(Ordering::SeqCst), WM_UPD_REFRESH, 0);
        }

        fn set_detail(&self, text: String) {
            if let Ok(mut g) = self.state.snapshot.lock() {
                g.detail = text;
            }
            post(self.state.hwnd.load(Ordering::SeqCst), WM_UPD_REFRESH, 0);
        }

        fn set_phase(&self, phase: UpdatePhase) {
            if let Ok(mut g) = self.state.snapshot.lock() {
                g.phase = phase;
            }
            post(self.state.hwnd.load(Ordering::SeqCst), WM_UPD_REFRESH, 0);
        }

        fn set_progress_percent(&self, percent: u32) {
            if let Ok(mut g) = self.state.snapshot.lock() {
                g.progress = ProgressMode::Percent(percent.min(100));
            }
            post(self.state.hwnd.load(Ordering::SeqCst), WM_UPD_REFRESH, 0);
        }

        fn set_progress_unknown(&self) {
            if let Ok(mut g) = self.state.snapshot.lock() {
                g.progress = ProgressMode::Unknown;
            }
            post(self.state.hwnd.load(Ordering::SeqCst), WM_UPD_REFRESH, 0);
        }
    }

    fn post(hwnd_raw: isize, msg: u32, wparam: usize) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut _);
        unsafe {
            let _ = PostMessageW(Some(hwnd), msg, WPARAM(wparam), LPARAM(0));
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum HoverTarget {
        None,
        ReleaseBtn,
        CloseBtn,
    }

    struct WindowData {
        shared: Arc<SharedState>,
        palette: Palette,
        title: String,
        version_badge: Option<String>,
        release_page: Option<String>,
        dpi: u32,
        icon_large: HICON,
        icon_small: HICON,
        // Fonts recreated on DPI change
        font_title: HFONT,
        font_badge: HFONT,
        font_status: HFONT,
        font_detail: HFONT,
        font_step: HFONT,
        font_btn: HFONT,
        // Smooth animation state
        display_pct: f32,
        marquee_phase: f32,
        // Error mode interactive state
        error_mode: bool,
        hover: HoverTarget,
        rect_release_btn: RECT,
        rect_close_btn: RECT,
    }

    struct CreatePayload {
        shared: Arc<SharedState>,
        palette: Palette,
        title: String,
        version_badge: Option<String>,
        release_page: Option<String>,
    }

    impl WindowData {
        unsafe fn rebuild_fonts(&mut self) {
            self.destroy_fonts();
            self.font_title = make_font(self.dpi, 16, FW_SEMIBOLD.0 as i32);
            self.font_badge = make_font(self.dpi, 11, FW_MEDIUM.0 as i32);
            self.font_status = make_font(self.dpi, 13, FW_NORMAL.0 as i32);
            self.font_detail = make_font(self.dpi, 12, FW_NORMAL.0 as i32);
            self.font_step = make_font(self.dpi, 11, FW_MEDIUM.0 as i32);
            self.font_btn = make_font(self.dpi, 12, FW_SEMIBOLD.0 as i32);
        }

        unsafe fn destroy_fonts(&mut self) {
            for f in [
                &mut self.font_title,
                &mut self.font_badge,
                &mut self.font_status,
                &mut self.font_detail,
                &mut self.font_step,
                &mut self.font_btn,
            ] {
                if !f.0.is_null() {
                    let _ = DeleteObject((*f).into());
                    *f = HFONT::default();
                }
            }
        }

        fn scale(&self, logical: i32) -> i32 {
            (((logical as i64 * self.dpi as i64) + 48) / 96) as i32
        }
    }

    impl Drop for WindowData {
        fn drop(&mut self) {
            unsafe {
                self.destroy_fonts();
                if !self.icon_large.0.is_null() {
                    let _ = DestroyIcon(self.icon_large);
                }
                if !self.icon_small.0.is_null() {
                    let _ = DestroyIcon(self.icon_small);
                }
            }
        }
    }

    pub fn run<F, E, T>(config: &UiConfig, work: F, error_of: E) -> T
    where
        F: FnOnce(&dyn ProgressSink) -> T + Send + std::panic::UnwindSafe + 'static,
        E: Fn(&T) -> Option<String> + Send + 'static,
        T: Send + 'static,
    {
        unsafe {
            let _ = SetCurrentProcessExplicitAppUserModelID(w!("com.rusticdl.updater"));
        }

        let settings_json = read_rusticdl_settings_json();
        let palette = resolve_palette(
            config.theme_hint.as_deref(),
            config.accent_hint.as_deref(),
            settings_json.as_deref(),
            windows_system_is_dark(),
        );

        let shared = Arc::new(SharedState {
            snapshot: Mutex::new(Snapshot {
                status: "Starting update…".into(),
                detail: String::new(),
                phase: UpdatePhase::Download,
                progress: ProgressMode::Unknown,
                error_message: None,
            }),
            hwnd: AtomicIsize::new(0),
            done: AtomicBool::new(false),
            ready: (Mutex::new(false), Condvar::new()),
        });

        let (tx, rx) = mpsc::channel::<Result<T, String>>();
        let sink_shared = Arc::clone(&shared);
        thread::spawn(move || {
            // Wait until WM_CREATE has published hwnd (bounded 2s safety fallback).
            {
                let (lock, cvar) = &sink_shared.ready;
                if let Ok(guard) = lock.lock() {
                    let _ = cvar.wait_timeout_while(
                        guard,
                        std::time::Duration::from_secs(2),
                        |&mut is_ready| !is_ready,
                    );
                }
            }

            let sink = UiSink {
                state: Arc::clone(&sink_shared),
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| work(&sink)));
            match outcome {
                Ok(result) => {
                    if let Some(err_msg) = error_of(&result) {
                        if let Ok(mut snap) = sink_shared.snapshot.lock() {
                            snap.error_message = Some(err_msg);
                        }
                        let _ = tx.send(Ok(result));
                        post(sink_shared.hwnd.load(Ordering::SeqCst), WM_UPD_ERROR, 0);
                    } else {
                        sink_shared.done.store(true, Ordering::SeqCst);
                        let _ = tx.send(Ok(result));
                        post(sink_shared.hwnd.load(Ordering::SeqCst), WM_UPD_DONE, 0);
                    }
                }
                Err(panic_payload) => {
                    let msg = panic_payload
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_string())
                        .or_else(|| panic_payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "Unexpected internal error during update.".into());
                    if let Ok(mut snap) = sink_shared.snapshot.lock() {
                        snap.error_message = Some(format!("Updater encountered an error:\n{msg}"));
                    }
                    let _ = tx.send(Err(msg));
                    post(sink_shared.hwnd.load(Ordering::SeqCst), WM_UPD_ERROR, 0);
                }
            }
        });

        unsafe {
            pump_window(config, palette, Arc::clone(&shared));
        }

        match rx.recv() {
            Ok(Ok(value)) => value,
            Ok(Err(msg)) => {
                eprintln!("RusticDL Updater panic: {msg}");
                std::process::exit(1);
            }
            Err(_) => {
                eprintln!("RusticDL Updater worker ended unexpectedly.");
                std::process::exit(1);
            }
        }
    }

    pub fn error_dialog(title: &str, message: &str, release_page: Option<&str>) {
        let title_w = wide(title);
        let body = if release_page.is_some() {
            format!("{message}\n\nOpen the release page in your browser?")
        } else {
            message.to_string()
        };
        let body_w = wide(&body);
        let flags = if release_page.is_some() {
            MB_ICONERROR | MB_YESNO
        } else {
            MB_ICONERROR | MB_OK
        };
        let result = unsafe {
            MessageBoxW(
                None,
                PCWSTR(body_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                flags,
            )
        };
        if release_page.is_some() && result == MESSAGEBOX_RESULT(IDYES.0) {
            if let Some(url) = release_page {
                let _ = open::that(url);
            }
        }
    }

    unsafe fn pump_window(config: &UiConfig, palette: Palette, shared: Arc<SharedState>) {
        let instance = GetModuleHandleW(None).expect("GetModuleHandleW");
        let class_name = w!("RusticDLUpdaterCard");

        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH::default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let title_w = wide(&config.title);
        let payload = Box::into_raw(Box::new(CreatePayload {
            shared: Arc::clone(&shared),
            palette,
            title: config.title.clone(),
            version_badge: config.version_badge.clone(),
            release_page: config.release_page.clone(),
        }));

        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name,
            PCWSTR(title_w.as_ptr()),
            WS_POPUP | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            LOGICAL_W,
            LOGICAL_H_PROGRESS,
            None,
            None,
            Some(instance.into()),
            Some(payload as *const std::ffi::c_void),
        )
        .expect("CreateWindowExW");

        apply_dwm_chrome(hwnd, palette);
        resize_for_dpi(hwnd, LOGICAL_W, LOGICAL_H_PROGRESS);
        center_window_on_work_area(hwnd);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe fn apply_dwm_chrome(hwnd: HWND, palette: Palette) {
        let dark: u32 = if palette.is_dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );

        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );

        let border = palette.border.colorref();
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );

        // 1px bottom margin gives WS_POPUP a crisp native DWM drop shadow on Win10 & Win11.
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 0,
            cyBottomHeight: 1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }

    unsafe fn resize_for_dpi(hwnd: HWND, logical_w: i32, logical_h: i32) {
        let dpi = window_dpi(hwnd) as i64;
        let w = ((logical_w as i64 * dpi) + 48) / 96;
        let h = ((logical_h as i64 * dpi) + 48) / 96;
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            w as i32,
            h as i32,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }

    unsafe fn window_dpi(hwnd: HWND) -> u32 {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            96
        } else {
            dpi
        }
    }

    unsafe fn load_embedded_icon(size_px: i32) -> HICON {
        let Ok(instance) = GetModuleHandleW(None) else {
            return HICON::default();
        };
        // winresource embeds the application .ico at integer resource ID 1 (MAKEINTRESOURCEW(1)).
        #[allow(clippy::manual_dangling_ptr)]
        let res_id = PCWSTR(1usize as *const u16);
        LoadImageW(
            Some(instance.into()),
            res_id,
            IMAGE_ICON,
            size_px,
            size_px,
            LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }

    unsafe fn make_font(dpi: u32, logical_px: i32, weight: i32) -> HFONT {
        let height = -(((logical_px as i64 * dpi as i64) + 48) / 96) as i32;
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI"),
        )
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CREATE => {
                let create =
                    &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
                let payload = *Box::from_raw(create.lpCreateParams as *mut CreatePayload);
                let dpi = window_dpi(hwnd);

                let icon_px = ((36 * dpi as i64) + 48) / 96;
                let icon_large = load_embedded_icon(icon_px as i32);
                let icon_small = load_embedded_icon(16);
                if !icon_large.0.is_null() {
                    let _ = SendMessageW(
                        hwnd,
                        WM_SETICON,
                        Some(WPARAM(ICON_BIG as usize)),
                        Some(LPARAM(icon_large.0 as isize)),
                    );
                }
                if !icon_small.0.is_null() {
                    let _ = SendMessageW(
                        hwnd,
                        WM_SETICON,
                        Some(WPARAM(ICON_SMALL as usize)),
                        Some(LPARAM(icon_small.0 as isize)),
                    );
                }

                let mut data = Box::new(WindowData {
                    shared: Arc::clone(&payload.shared),
                    palette: payload.palette,
                    title: payload.title,
                    version_badge: payload.version_badge,
                    release_page: payload.release_page,
                    dpi,
                    icon_large,
                    icon_small,
                    font_title: HFONT::default(),
                    font_badge: HFONT::default(),
                    font_status: HFONT::default(),
                    font_detail: HFONT::default(),
                    font_step: HFONT::default(),
                    font_btn: HFONT::default(),
                    display_pct: 0.0,
                    marquee_phase: 0.0,
                    error_mode: false,
                    hover: HoverTarget::None,
                    rect_release_btn: RECT::default(),
                    rect_close_btn: RECT::default(),
                });
                data.rebuild_fonts();
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(data) as isize);

                // Publish hwnd and wake worker thread AFTER userdata is ready.
                payload.shared.hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
                {
                    let (lock, cvar) = &payload.shared.ready;
                    if let Ok(mut ready) = lock.lock() {
                        *ready = true;
                        cvar.notify_all();
                    }
                }

                let _ = SetTimer(Some(hwnd), TIMER_ANIM_ID, ANIM_INTERVAL_MS, None);
                if payload.shared.done.load(Ordering::SeqCst) {
                    let _ = PostMessageW(Some(hwnd), WM_UPD_DONE, WPARAM(0), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1), // Double-buffered WM_PAINT draws the entire frame.
            WM_DPICHANGED => {
                if let Some(data) = data_of(hwnd) {
                    let new_dpi = (wparam.0 & 0xFFFF) as u32;
                    if new_dpi > 0 && new_dpi != data.dpi {
                        data.dpi = new_dpi;
                        data.rebuild_fonts();
                        let h = if data.error_mode {
                            LOGICAL_H_ERROR
                        } else {
                            LOGICAL_H_PROGRESS
                        };
                        resize_for_dpi(hwnd, LOGICAL_W, h);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if let Some(data) = data_of(hwnd) {
                    if !data.error_mode && data.shared.done.load(Ordering::SeqCst) {
                        let _ = DestroyWindow(hwnd);
                        return LRESULT(0);
                    }
                    if !data.error_mode {
                        let mode = data
                            .shared
                            .snapshot
                            .lock()
                            .map(|s| s.progress)
                            .unwrap_or(ProgressMode::Unknown);
                        match mode {
                            ProgressMode::Unknown => {
                                data.marquee_phase = (data.marquee_phase + 0.014) % 1.0;
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                            ProgressMode::Percent(target) => {
                                let target = target as f32;
                                let diff = target - data.display_pct;
                                if diff.abs() > 0.15 {
                                    data.display_pct += diff * 0.22;
                                    let _ = InvalidateRect(Some(hwnd), None, false);
                                } else if (data.display_pct - target).abs() > 0.01 {
                                    data.display_pct = target;
                                    let _ = InvalidateRect(Some(hwnd), None, false);
                                }
                            }
                        }
                    }
                }
                LRESULT(0)
            }
            WM_UPD_REFRESH => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_UPD_ERROR => {
                if let Some(data) = data_of(hwnd) {
                    data.error_mode = true;
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM_ID);
                    resize_for_dpi(hwnd, LOGICAL_W, LOGICAL_H_ERROR);
                    center_window_on_work_area(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_UPD_DONE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_NCHITTEST => {
                if let Some(data) = data_of(hwnd) {
                    if data.error_mode {
                        let pt = screen_lparam_to_client(hwnd, lparam);
                        if pt_in_rect(pt, data.rect_release_btn)
                            || pt_in_rect(pt, data.rect_close_btn)
                        {
                            return LRESULT(HTCLIENT as isize);
                        }
                    }
                }
                // Drag the sleek frameless card from anywhere outside buttons.
                LRESULT(HTCAPTION as isize)
            }
            WM_SETCURSOR => {
                if let Some(data) = data_of(hwnd) {
                    if data.error_mode && data.hover != HoverTarget::None {
                        if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                            SetCursor(Some(hand));
                            return LRESULT(1);
                        }
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_MOUSEMOVE => {
                if let Some(data) = data_of(hwnd) {
                    if data.error_mode {
                        let pt = client_lparam_point(lparam);
                        let next = if data.release_page.is_some()
                            && pt_in_rect(pt, data.rect_release_btn)
                        {
                            HoverTarget::ReleaseBtn
                        } else if pt_in_rect(pt, data.rect_close_btn) {
                            HoverTarget::CloseBtn
                        } else {
                            HoverTarget::None
                        };
                        if next != data.hover {
                            data.hover = next;
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if let Some(data) = data_of(hwnd) {
                    if data.error_mode {
                        let pt = client_lparam_point(lparam);
                        if data.release_page.is_some() && pt_in_rect(pt, data.rect_release_btn) {
                            if let Some(ref url) = data.release_page {
                                let _ = open::that(url);
                            }
                            let _ = DestroyWindow(hwnd);
                        } else if pt_in_rect(pt, data.rect_close_btn) {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if let Some(data) = data_of(hwnd) {
                    if data.error_mode {
                        let vk = wparam.0 as u16;
                        if vk == VK_ESCAPE_CODE || vk == VK_RETURN_CODE {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if let Some(data) = data_of(hwnd) {
                    paint_card(hwnd, hdc, data);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_CLOSE => {
                if let Some(data) = data_of(hwnd) {
                    if data.error_mode {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), TIMER_ANIM_ID);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
                if ptr != 0 {
                    drop(Box::from_raw(ptr as *mut WindowData));
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe fn paint_card(
        hwnd: HWND,
        hdc: windows::Win32::Graphics::Gdi::HDC,
        data: &mut WindowData,
    ) {
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_err() {
            return;
        }
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem_dc, bmp.into());
        let _ = SetBkMode(mem_dc, TRANSPARENT);

        let p = data.palette;
        fill_rect_rgb(mem_dc, &rc, p.bg);

        // Subtle 1px outer frame (ensures crisp edges on Win10 and Win11 alike).
        stroke_rect_rgb(mem_dc, rc.left, rc.top, rc.right, rc.bottom, p.border);

        let pad_x = data.scale(24);
        let pad_top = data.scale(22);

        // App icon (36x36 logical) with crisp rounded-square clip on left of header
        let icon_sz = data.scale(36);
        let icon_y = pad_top + data.scale(3);
        let text_x = if !data.icon_large.0.is_null() {
            let saved = SaveDC(mem_dc);
            let rgn = CreateRoundRectRgn(
                pad_x,
                icon_y,
                pad_x + icon_sz + 1,
                icon_y + icon_sz + 1,
                data.scale(9),
                data.scale(9),
            );
            let _ = SelectClipRgn(mem_dc, Some(rgn));
            let _ = DrawIconEx(
                mem_dc,
                pad_x,
                icon_y,
                data.icon_large,
                icon_sz,
                icon_sz,
                0,
                None,
                DI_NORMAL,
            );
            let _ = RestoreDC(mem_dc, saved);
            let _ = DeleteObject(rgn.into());
            pad_x + icon_sz + data.scale(14)
        } else {
            pad_x
        };

        let (status, detail, phase, progress_mode, error_msg) = data
            .shared
            .snapshot
            .lock()
            .map(|s| {
                (
                    s.status.clone(),
                    s.detail.clone(),
                    s.phase,
                    s.progress,
                    s.error_message.clone(),
                )
            })
            .unwrap_or_else(|_| {
                (
                    "Updating…".into(),
                    String::new(),
                    UpdatePhase::Download,
                    ProgressMode::Unknown,
                    None,
                )
            });

        if data.error_mode {
            paint_error_body(
                mem_dc,
                w,
                h,
                pad_x,
                pad_top,
                text_x,
                data,
                error_msg.as_deref().unwrap_or("Update failed."),
            );
        } else {
            paint_progress_body(
                mem_dc,
                w,
                pad_x,
                pad_top,
                text_x,
                data,
                &status,
                &detail,
                phase,
                progress_mode,
            );
        }

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn paint_progress_body(
        dc: windows::Win32::Graphics::Gdi::HDC,
        w: i32,
        pad_x: i32,
        pad_top: i32,
        text_x: i32,
        data: &WindowData,
        status: &str,
        detail: &str,
        phase: UpdatePhase,
        progress_mode: ProgressMode,
    ) {
        let p = data.palette;
        let right_edge = w - pad_x;

        // Title
        let title_r = RECT {
            left: text_x,
            top: pad_top,
            right: right_edge - data.scale(56),
            bottom: pad_top + data.scale(22),
        };
        draw_text(
            dc,
            &data.title,
            data.font_title,
            p.fg,
            title_r,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        // Version badge pill (e.g. "v0.3.7 → v0.3.8")
        if let Some(ref badge) = data.version_badge {
            let badge_y = pad_top + data.scale(26);
            let badge_h = data.scale(20);
            let badge_w = measure_text_w(dc, badge, data.font_badge) + data.scale(16);
            let badge_r = RECT {
                left: text_x,
                top: badge_y,
                right: (text_x + badge_w).min(right_edge - data.scale(56)),
                bottom: badge_y + badge_h,
            };
            draw_rounded_rect(dc, badge_r, data.scale(10), p.surface, p.border);
            draw_text(
                dc,
                badge,
                data.font_badge,
                p.muted,
                badge_r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }

        // Right-aligned percentage (determinate) or subtle pulsing indicator
        if let ProgressMode::Percent(_) = progress_mode {
            let pct_text = format!("{}%", data.display_pct.round().clamp(0.0, 100.0) as u32);
            let pct_r = RECT {
                left: right_edge - data.scale(54),
                top: pad_top + data.scale(2),
                right: right_edge,
                bottom: pad_top + data.scale(24),
            };
            draw_text(
                dc,
                &pct_text,
                data.font_title,
                p.fg,
                pct_r,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // Status + Transfer detail row
        let status_y = data.scale(84);
        let status_h = data.scale(20);
        let detail_w = if detail.is_empty() {
            0
        } else {
            (measure_text_w(dc, detail, data.font_detail) + data.scale(8)).min(data.scale(200))
        };
        let status_r = RECT {
            left: pad_x,
            top: status_y,
            right: right_edge - detail_w,
            bottom: status_y + status_h,
        };
        draw_text(
            dc,
            status,
            data.font_status,
            p.fg,
            status_r,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        if !detail.is_empty() {
            let detail_r = RECT {
                left: right_edge - detail_w,
                top: status_y,
                right: right_edge,
                bottom: status_y + status_h,
            };
            draw_text(
                dc,
                detail,
                data.font_detail,
                p.muted,
                detail_r,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // Sleek capsule progress track + animated fill
        let bar_y = data.scale(112);
        let bar_h = data.scale(7).max(4);
        let bar_r = RECT {
            left: pad_x,
            top: bar_y,
            right: right_edge,
            bottom: bar_y + bar_h,
        };
        let bar_w = (bar_r.right - bar_r.left).max(1);
        draw_rounded_rect(dc, bar_r, bar_h, p.track, p.track);

        let saved = SaveDC(dc);
        let _ = IntersectClipRect(dc, bar_r.left, bar_r.top, bar_r.right, bar_r.bottom);
        match progress_mode {
            ProgressMode::Percent(_) => {
                let frac = (data.display_pct / 100.0).clamp(0.0, 1.0);
                if frac > 0.002 {
                    let fill_w = ((bar_w as f32 * frac).round() as i32).max(bar_h);
                    let fill_r = RECT {
                        left: bar_r.left,
                        top: bar_r.top,
                        right: (bar_r.left + fill_w).min(bar_r.right),
                        bottom: bar_r.bottom,
                    };
                    draw_rounded_rect(dc, fill_r, bar_h, p.accent, p.accent);
                }
            }
            ProgressMode::Unknown => {
                // Smooth eased sliding capsule across the track
                let seg_w = ((bar_w as f32) * 0.30).round() as i32;
                let t = data.marquee_phase;
                let eased = t * t * (3.0 - 2.0 * t);
                let travel = (bar_w + seg_w) as f32;
                let x0 = bar_r.left - seg_w + (travel * eased).round() as i32;
                let fill_r = RECT {
                    left: x0,
                    top: bar_r.top,
                    right: x0 + seg_w,
                    bottom: bar_r.bottom,
                };
                draw_rounded_rect(dc, fill_r, bar_h, p.accent, p.accent);
            }
        }
        let _ = RestoreDC(dc, saved);

        // Minimal 4-step footer stepper: Download · Close · Install · Relaunch
        let steps = [
            ("Download", 0usize),
            ("Close app", 1),
            ("Install", 2),
            ("Relaunch", 3),
        ];
        let active_idx = match phase {
            UpdatePhase::Download | UpdatePhase::ResolveLocal => 0,
            UpdatePhase::CloseApp => 1,
            UpdatePhase::Install => 2,
            UpdatePhase::Relaunch => 3,
        };
        let step_y = data.scale(142);
        let step_h = data.scale(18);
        let col_w = bar_w / 4;
        let dot_d = data.scale(6).max(5);
        for (label, idx) in steps {
            let x = pad_x + (idx as i32) * col_w;
            let dot_color = if idx < active_idx {
                p.success
            } else if idx == active_idx {
                p.accent
            } else {
                p.subtle
            };
            let text_color = if idx == active_idx {
                p.fg
            } else if idx < active_idx {
                p.muted
            } else {
                p.subtle
            };
            let dot_y = step_y + (step_h - dot_d) / 2;
            draw_circle(dc, x, dot_y, dot_d, dot_color);
            let label_r = RECT {
                left: x + dot_d + data.scale(6),
                top: step_y,
                right: x + col_w - data.scale(4),
                bottom: step_y + step_h,
            };
            draw_text(
                dc,
                label,
                data.font_step,
                text_color,
                label_r,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn paint_error_body(
        dc: windows::Win32::Graphics::Gdi::HDC,
        w: i32,
        h: i32,
        pad_x: i32,
        pad_top: i32,
        text_x: i32,
        data: &mut WindowData,
        error_msg: &str,
    ) {
        let p = data.palette;
        let right_edge = w - pad_x;

        // Error header with red status dot
        let dot_d = data.scale(8).max(6);
        let dot_y = pad_top + data.scale(7);
        draw_circle(dc, text_x, dot_y, dot_d, p.danger);

        let title_r = RECT {
            left: text_x + dot_d + data.scale(8),
            top: pad_top,
            right: right_edge,
            bottom: pad_top + data.scale(22),
        };
        draw_text(
            dc,
            "Update could not complete",
            data.font_title,
            p.fg,
            title_r,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        if let Some(ref badge) = data.version_badge {
            let badge_y = pad_top + data.scale(26);
            let badge_h = data.scale(20);
            let badge_w = measure_text_w(dc, badge, data.font_badge) + data.scale(16);
            let badge_r = RECT {
                left: text_x,
                top: badge_y,
                right: (text_x + badge_w).min(right_edge),
                bottom: badge_y + badge_h,
            };
            draw_rounded_rect(dc, badge_r, data.scale(10), p.surface, p.border);
            draw_text(
                dc,
                badge,
                data.font_badge,
                p.muted,
                badge_r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }

        // Error detail card
        let box_top = data.scale(78);
        let box_bottom = h - data.scale(62);
        let box_r = RECT {
            left: pad_x,
            top: box_top,
            right: right_edge,
            bottom: box_bottom,
        };
        draw_rounded_rect(dc, box_r, data.scale(8), p.surface, p.border);

        // Compact message inside box
        let msg_r = RECT {
            left: box_r.left + data.scale(12),
            top: box_r.top + data.scale(10),
            right: box_r.right - data.scale(12),
            bottom: box_r.bottom - data.scale(10),
        };
        draw_text(
            dc,
            error_msg,
            data.font_detail,
            p.fg,
            msg_r,
            DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        // Footer action buttons
        let btn_h = data.scale(32);
        let btn_y = h - pad_top - btn_h + data.scale(4);
        let close_w = data.scale(86);
        let close_r = RECT {
            left: right_edge - close_w,
            top: btn_y,
            right: right_edge,
            bottom: btn_y + btn_h,
        };
        data.rect_close_btn = close_r;

        if data.release_page.is_some() {
            let rel_w = data.scale(148);
            let gap = data.scale(10);
            let rel_r = RECT {
                left: close_r.left - gap - rel_w,
                top: btn_y,
                right: close_r.left - gap,
                bottom: btn_y + btn_h,
            };
            data.rect_release_btn = rel_r;

            let rel_bg = if data.hover == HoverTarget::ReleaseBtn {
                p.accent_hover
            } else {
                p.accent
            };
            draw_rounded_rect(dc, rel_r, data.scale(6), rel_bg, rel_bg);
            draw_text(
                dc,
                "Open Release Page",
                data.font_btn,
                p.accent_fg,
                rel_r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let close_bg = if data.hover == HoverTarget::CloseBtn {
                p.surface_hover
            } else {
                p.surface
            };
            draw_rounded_rect(dc, close_r, data.scale(6), close_bg, p.border);
            draw_text(
                dc,
                "Close",
                data.font_btn,
                p.fg,
                close_r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        } else {
            data.rect_release_btn = RECT::default();
            let close_bg = if data.hover == HoverTarget::CloseBtn {
                p.accent_hover
            } else {
                p.accent
            };
            draw_rounded_rect(dc, close_r, data.scale(6), close_bg, close_bg);
            draw_text(
                dc,
                "Close",
                data.font_btn,
                p.accent_fg,
                close_r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn fill_rect_rgb(dc: windows::Win32::Graphics::Gdi::HDC, rc: &RECT, color: Rgb) {
        let brush = CreateSolidBrush(COLORREF(color.colorref()));
        let _ = FillRect(dc, rc, brush);
        let _ = DeleteObject(brush.into());
    }

    unsafe fn stroke_rect_rgb(
        dc: windows::Win32::Graphics::Gdi::HDC,
        l: i32,
        t: i32,
        r: i32,
        b: i32,
        color: Rgb,
    ) {
        let brush = CreateSolidBrush(COLORREF(color.colorref()));
        let top = RECT {
            left: l,
            top: t,
            right: r,
            bottom: t + 1,
        };
        let bottom = RECT {
            left: l,
            top: b - 1,
            right: r,
            bottom: b,
        };
        let left = RECT {
            left: l,
            top: t,
            right: l + 1,
            bottom: b,
        };
        let right = RECT {
            left: r - 1,
            top: t,
            right: r,
            bottom: b,
        };
        let _ = FillRect(dc, &top, brush);
        let _ = FillRect(dc, &bottom, brush);
        let _ = FillRect(dc, &left, brush);
        let _ = FillRect(dc, &right, brush);
        let _ = DeleteObject(brush.into());
    }

    unsafe fn draw_rounded_rect(
        dc: windows::Win32::Graphics::Gdi::HDC,
        r: RECT,
        radius: i32,
        fill: Rgb,
        stroke: Rgb,
    ) {
        let brush = CreateSolidBrush(COLORREF(fill.colorref()));
        let pen = CreatePen(PS_SOLID, 1, COLORREF(stroke.colorref()));
        let old_b = SelectObject(dc, brush.into());
        let old_p = SelectObject(dc, pen.into());
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(dc, old_b);
        SelectObject(dc, old_p);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }

    unsafe fn draw_circle(
        dc: windows::Win32::Graphics::Gdi::HDC,
        x: i32,
        y: i32,
        diameter: i32,
        color: Rgb,
    ) {
        let brush = CreateSolidBrush(COLORREF(color.colorref()));
        let pen = CreatePen(PS_SOLID, 1, COLORREF(color.colorref()));
        let old_b = SelectObject(dc, brush.into());
        let old_p = SelectObject(dc, pen.into());
        let _ = Ellipse(dc, x, y, x + diameter, y + diameter);
        SelectObject(dc, old_b);
        SelectObject(dc, old_p);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }

    unsafe fn draw_text(
        dc: windows::Win32::Graphics::Gdi::HDC,
        text: &str,
        font: HFONT,
        color: Rgb,
        mut rect: RECT,
        flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
    ) {
        let old_f = SelectObject(dc, font.into());
        let _ = SetTextColor(dc, COLORREF(color.colorref()));
        let mut buf: Vec<u16> = OsStr::new(text).encode_wide().collect();
        let _ = DrawTextW(dc, &mut buf, &mut rect, flags);
        SelectObject(dc, old_f);
    }

    unsafe fn measure_text_w(
        dc: windows::Win32::Graphics::Gdi::HDC,
        text: &str,
        font: HFONT,
    ) -> i32 {
        use windows::Win32::Graphics::Gdi::DT_CALCRECT;
        let old_f = SelectObject(dc, font.into());
        let mut rect = RECT::default();
        let mut buf: Vec<u16> = OsStr::new(text).encode_wide().collect();
        let _ = DrawTextW(
            dc,
            &mut buf,
            &mut rect,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(dc, old_f);
        rect.right - rect.left
    }

    fn pt_in_rect(pt: POINT, r: RECT) -> bool {
        pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
    }

    fn client_lparam_point(lparam: LPARAM) -> POINT {
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        POINT { x, y }
    }

    unsafe fn screen_lparam_to_client(hwnd: HWND, lparam: LPARAM) -> POINT {
        use windows::Win32::Graphics::Gdi::ScreenToClient;
        let mut pt = client_lparam_point(lparam);
        let _ = ScreenToClient(hwnd, &mut pt);
        pt
    }

    unsafe fn data_of<'a>(hwnd: HWND) -> Option<&'a mut WindowData> {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut WindowData))
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn read_rusticdl_settings_json() -> Option<String> {
        let appdata = std::env::var_os("APPDATA")?;
        let path = std::path::PathBuf::from(appdata)
            .join("RusticDL")
            .join("settings.json");
        std::fs::read_to_string(path).ok()
    }

    fn windows_system_is_dark() -> bool {
        let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let value = w!("AppsUseLightTheme");
        let mut hkey = HKEY::default();
        let opened =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey) };
        if opened.is_err() {
            return true;
        }
        let mut data: u32 = 1;
        let mut data_size = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_DWORD;
        let ok = unsafe {
            RegQueryValueExW(
                hkey,
                value,
                None,
                Some(&mut kind),
                Some(&mut data as *mut u32 as *mut u8),
                Some(&mut data_size),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if ok.is_ok() {
            data == 0
        } else {
            true
        }
    }

    /// Center `hwnd` on the monitor work area (excludes taskbar). Uses physical
    /// screen coordinates so it is correct for any DPI / resolution.
    unsafe fn center_window_on_work_area(hwnd: HWND) {
        if hwnd.0.is_null() {
            return;
        }

        let mut window_rect = RECT::default();
        if GetWindowRect(hwnd, &mut window_rect).is_err() {
            return;
        }
        let width = window_rect.right - window_rect.left;
        let height = window_rect.bottom - window_rect.top;
        if width <= 0 || height <= 0 {
            return;
        }

        let monitor = {
            let mut cursor = POINT::default();
            if GetCursorPos(&mut cursor).is_ok() {
                let m = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
                if !m.0.is_null() {
                    m
                } else {
                    MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY)
                }
            } else {
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY)
            }
        };
        if monitor.0.is_null() {
            return;
        }

        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return;
        }

        let work = info.rcWork;
        let work_w = work.right - work.left;
        let work_h = work.bottom - work.top;
        if work_w <= 0 || work_h <= 0 {
            return;
        }

        let x = work.left + (work_w - width) / 2;
        let y = work.top + (work_h - height) / 2;
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_cli_theme_and_hex_accent() {
        let pal = resolve_palette(Some("dark"), Some("#60a5fa"), None, false);
        assert!(pal.is_dark);
        assert_eq!(pal.bg, Rgb(0x0A, 0x0A, 0x0A));
        assert_eq!(pal.accent, Rgb(0x60, 0xA5, 0xFA));

        let light = resolve_palette(Some("light"), None, None, true);
        assert!(!light.is_dark);
        assert_eq!(light.bg, Rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(light.accent, Rgb(0x17, 0x17, 0x17));
    }

    #[test]
    fn falls_back_to_settings_json_theme_and_preset() {
        let json = r#"{
            "theme": "dark",
            "accentPreset": "emerald",
            "accentHue": 220.0
        }"#;
        let pal = resolve_palette(None, None, Some(json), false);
        assert!(pal.is_dark);
        assert_eq!(pal.accent, Rgb(0x34, 0xD3, 0x99));
    }

    #[test]
    fn falls_back_to_settings_json_custom_hsl_accent() {
        let json = r#"{
            "theme": "system",
            "accentPreset": "custom",
            "accentHue": 0.0,
            "accentSaturation": 100.0,
            "accentLightness": 50.0
        }"#;
        let pal = resolve_palette(None, None, Some(json), true);
        assert!(pal.is_dark);
        assert_eq!(pal.accent, Rgb(0xFF, 0x00, 0x00));
    }

    #[test]
    fn parse_hex_rejects_invalid_values() {
        assert_eq!(parse_hex_rgb("#2563eb"), Some(Rgb(0x25, 0x63, 0xEB)));
        assert_eq!(parse_hex_rgb("2563EB"), Some(Rgb(0x25, 0x63, 0xEB)));
        assert_eq!(parse_hex_rgb("#fff"), None);
        assert_eq!(parse_hex_rgb("zzzzzz"), None);
    }
}

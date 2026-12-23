//! Appearance pipeline: resolve theme mode, tint accents, apply surface opacity,

use std::sync::{Arc, Mutex, OnceLock};

use gpui::{
    hsla, px, rgb, App, Global, Hsla, RenderImage, Window, WindowAppearance,
    WindowBackgroundAppearance,
};
use gpui_component::{ColorName, Colorize, Theme, ThemeMode};
use image::{imageops::FilterType, Frame, ImageFormat, Rgba, RgbaImage};
use smallvec::SmallVec;

#[cfg(not(windows))]
use crate::hyprland;
use crate::settings::{
    AccentPreset, AppTheme, Settings, ThemePreset, MAX_NOISE_INTENSITY, MAX_VIGNETTE_INTENSITY,
    MAX_WINDOW_TRANSPARENCY, MIN_WINDOW_OPACITY,
};
use crate::theme_presets::{preset_tokens, PresetTokens};

/// Map a user theme choice to a concrete light/dark mode.
pub fn resolve_theme_mode(theme: AppTheme, window: Option<&Window>, cx: &App) -> ThemeMode {
    let os = window
        .map(|w| w.appearance())
        .unwrap_or_else(|| cx.window_appearance());
    theme_mode_for(theme, os)
}

/// Theme choice + OS appearance → light/dark. `System` follows the OS.
pub fn theme_mode_for(theme: AppTheme, os: WindowAppearance) -> ThemeMode {
    match theme {
        AppTheme::Light => ThemeMode::Light,
        AppTheme::Dark => ThemeMode::Dark,
        AppTheme::System => match os {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeMode::Light,
        },
    }
}

/// Map the transparency slider (0–100) to window alpha with a hard floor.
///
/// - `0` → fully opaque (`1.0`) — default, no transparency
/// - `100` → [`MIN_WINDOW_OPACITY`]% alpha (never fully invisible)
/// - values in between interpolate linearly
pub fn effective_window_opacity_alpha(transparency_pct: u8) -> f32 {
    let t = (transparency_pct.min(MAX_WINDOW_TRANSPARENCY) as f32) / 100.0;
    let floor = (MIN_WINDOW_OPACITY as f32) / 100.0;
    1.0 - t * (1.0 - floor)
}

/// Accent Hsla for the Customize preset (named accent or custom HSL).
/// `None` = keep stock theme primary (any other preset, or Default accent).
pub fn resolve_accent_color(settings: &Settings, is_dark: bool) -> Option<Hsla> {
    if settings.active_preset() != ThemePreset::Custom {
        return None;
    }
    if settings.accent_preset == AccentPreset::Custom {
        return Some(custom_accent_hsla(
            settings.accent_hue,
            settings.accent_saturation,
            settings.accent_lightness,
        ));
    }
    named_accent_color(settings.accent_preset, is_dark)
}

/// Color of a named Customize swatch for the mode. `None` for Default and
/// Custom, which have no fixed swatch.
pub fn named_accent_color(accent: AccentPreset, is_dark: bool) -> Option<Hsla> {
    let scale = if is_dark { 400 } else { 600 };
    let color = match accent {
        AccentPreset::Default | AccentPreset::Custom => return None,
        AccentPreset::Blue => ColorName::Blue.scale(scale),
        AccentPreset::Cyan => ColorName::Cyan.scale(scale),
        AccentPreset::Emerald => ColorName::Emerald.scale(scale),
        AccentPreset::Amber => ColorName::Amber.scale(scale),
        AccentPreset::Rose => ColorName::Rose.scale(scale),
        AccentPreset::Violet => ColorName::Violet.scale(scale),
        AccentPreset::Orange => ColorName::Orange.scale(scale),
        AccentPreset::Slate => ColorName::Gray.scale(if is_dark { 300 } else { 700 }),
    };
    Some(color)
}

/// Seed the Customize mixer (hue/saturation/lightness) from the accent that is
/// actually painted, so a migrated named accent (for example Rose) shows its
/// real color in the mixer and the first slider move continues from it. The
/// accent itself is unchanged until a slider moves. Returns whether the
/// stored values changed.
pub fn seed_mixer_from_accent(settings: &mut Settings, is_dark: bool) -> bool {
    if settings.active_preset() != ThemePreset::Custom
        || matches!(
            settings.accent_preset,
            AccentPreset::Default | AccentPreset::Custom
        )
    {
        return false;
    }
    let Some(color) = resolve_accent_color(settings, is_dark) else {
        return false;
    };
    let (h, s, l) = (color.h * 360.0, color.s * 100.0, color.l * 100.0);
    let changed = (settings.accent_hue - h).abs() > 1e-3
        || (settings.accent_saturation - s).abs() > 1e-3
        || (settings.accent_lightness - l).abs() > 1e-3;
    settings.accent_hue = h;
    settings.accent_saturation = s;
    settings.accent_lightness = l;
    changed
}

pub fn custom_accent_hsla(hue: f32, saturation: f32, lightness: f32) -> Hsla {
    let h = hue.rem_euclid(360.0);
    let s = saturation.clamp(0.0, 100.0);
    let l = lightness.clamp(0.0, 100.0);
    gpui_component::hsl(h, s, l)
}

fn readable_on(primary: Hsla) -> Hsla {
    if primary.l > 0.55 {
        hsla(0.0, 0.0, 0.12, 1.0)
    } else {
        hsla(0.0, 0.0, 0.98, 1.0)
    }
}

fn with_alpha(color: Hsla, a: f32) -> Hsla {
    Hsla {
        a: a.clamp(0.0, 1.0),
        ..color
    }
}

fn apply_accent(theme: &mut Theme, settings: &Settings) {
    let is_dark = theme.is_dark();
    let Some(primary) = resolve_accent_color(settings, is_dark) else {
        return;
    };
    let fg = readable_on(primary);
    let hover = if is_dark {
        primary.lighten(0.12)
    } else {
        primary.darken(0.08)
    };
    let active = primary.darken(if is_dark { 0.1 } else { 0.14 });

    theme.primary = primary;
    theme.primary_foreground = fg;
    theme.primary_hover = hover;
    theme.primary_active = active;
    theme.progress_bar = primary;
    theme.ring = primary;
    theme.link = primary;
    theme.link_hover = hover;
    theme.link_active = active;
    theme.selection = with_alpha(primary, 0.28);
    theme.list_active = with_alpha(primary, if is_dark { 0.18 } else { 0.12 });
    theme.list_active_border = with_alpha(primary, 0.55);
    theme.table_active = with_alpha(primary, if is_dark { 0.18 } else { 0.12 });
    theme.table_active_border = with_alpha(primary, 0.55);
    theme.sidebar_primary = primary;
    theme.sidebar_primary_foreground = fg;
    theme.sidebar_accent = with_alpha(primary, if is_dark { 0.22 } else { 0.12 });
    theme.sidebar_accent_foreground = if is_dark {
        hsla(0.0, 0.0, 0.96, 1.0)
    } else {
        primary.darken(0.25)
    };
    theme.slider_bar = primary;
    theme.slider_thumb = primary;
    theme.drag_border = with_alpha(primary, 0.65);
    theme.drop_target = with_alpha(primary, 0.2);
    theme.accent = if is_dark {
        with_alpha(primary.mix(theme.background, 0.35), 1.0).lightness(0.22)
    } else {
        with_alpha(primary.mix(theme.background, 0.15), 1.0).lightness(0.94)
    };
    theme.accent_foreground = if is_dark {
        hsla(0.0, 0.0, 0.96, 1.0)
    } else {
        primary.darken(0.3)
    };
}

fn token(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn channel(hex: u32, shift: u32) -> f32 {
    ((hex >> shift) & 0xFF) as f32
}

/// WCAG relative luminance of `0xRRGGBB`.
pub(crate) fn rel_luminance(hex: u32) -> f32 {
    let lin = |v: f32| {
        let v = v / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(channel(hex, 16)) + 0.7152 * lin(channel(hex, 8)) + 0.0722 * lin(channel(hex, 0))
}

/// WCAG contrast ratio between two `0xRRGGBB` colors.
pub(crate) fn contrast_ratio(a: u32, b: u32) -> f32 {
    let (la, lb) = (rel_luminance(a), rel_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// `a` mixed `t` of the way toward `b`, rounded per channel (same as the
/// mockup generator's `mix`).
pub(crate) fn mix_hex(a: u32, b: u32, t: f32) -> u32 {
    let m = |shift: u32| {
        let (x, y) = (channel(a, shift), channel(b, shift));
        ((x + (y - x) * t).round() as u32) & 0xFF
    };
    (m(16) << 16) | (m(8) << 8) | m(0)
}

/// Text color for a filled state: white or the preset's darkest ink, whichever
/// reads better on `fill`.
fn on_fill(fill: u32, dark_ink: u32) -> u32 {
    if contrast_ratio(0xFFFFFF, fill) >= contrast_ratio(dark_ink, fill) {
        0xFFFFFF
    } else {
        dark_ink
    }
}

/// Success/warning/danger fill with its foreground and hover/active fills,
/// all derived from the preset color. Hover and active move away from the
/// foreground, so their contrast only grows.
struct StateColors {
    fill: Hsla,
    foreground: Hsla,
    hover: Hsla,
    active: Hsla,
}

fn state_colors(fill: u32, dark_ink: u32) -> StateColors {
    let fg = on_fill(fill, dark_ink);
    let away = if fg == 0xFFFFFF { 0x000000 } else { 0xFFFFFF };
    StateColors {
        fill: token(fill),
        foreground: token(fg),
        hover: token(mix_hex(fill, away, 0.10)),
        active: token(mix_hex(fill, away, 0.18)),
    }
}

/// `fg` pulled toward `text` just far enough to reach 4.5:1 on `bg`.
fn readable_on_bg(fg: u32, bg: u32, text: u32) -> u32 {
    (0..=20)
        .map(|i| mix_hex(fg, text, i as f32 * 0.05))
        .find(|c| contrast_ratio(*c, bg) >= 4.5)
        .unwrap_or(text)
}

/// The preset's darkest text color (used as ink on light fills).
fn darkest_ink(t: &PresetTokens) -> u32 {
    if rel_luminance(t.bg) < rel_luminance(t.text) {
        t.bg
    } else {
        t.text
    }
}

/// Paint a preset's tokens over the stock theme (every preset but Default
/// and Customize).
fn apply_preset(theme: &mut Theme, t: &PresetTokens) {
    let bg = token(t.bg);
    let surface = token(t.surface);
    let border = token(t.border);
    let text = token(t.text);
    let muted = token(t.muted);
    let accent = token(t.accent);
    let hover = token(t.hover);
    let btnbg = token(t.btnbg);

    theme.background = bg;
    theme.foreground = text;
    theme.caret = text;
    theme.border = border;
    theme.input = border;
    theme.ring = accent;
    theme.selection = with_alpha(accent, 0.28);
    theme.muted = surface;
    theme.muted_foreground = muted;
    theme.secondary = surface;
    theme.secondary_foreground = text;
    theme.secondary_hover = hover;
    theme.secondary_active = hover;
    theme.accent = hover;
    theme.accent_foreground = text;
    theme.group_box = surface;
    theme.group_box_foreground = text;
    theme.popover = bg;
    theme.popover_foreground = text;
    theme.title_bar = bg;
    theme.title_bar_border = border;

    theme.primary = btnbg;
    theme.primary_foreground = token(t.btnfg);
    // Hover and active move away from the button text, so contrast only grows.
    let away = if rel_luminance(t.btnfg) < rel_luminance(t.btnbg) {
        0xFFFFFF
    } else {
        0x000000
    };
    theme.primary_hover = token(mix_hex(t.btnbg, away, 0.08));
    theme.primary_active = token(mix_hex(t.btnbg, away, 0.16));
    theme.progress_bar = token(t.progress);
    theme.link = token(t.accent_text);
    theme.link_hover = token(t.accent_text);
    theme.link_active = token(t.accent_text);
    theme.slider_bar = accent;
    theme.drag_border = accent;
    theme.drop_target = with_alpha(accent, 0.2);
    theme.slider_thumb = accent;
    let ink = darkest_ink(t);
    let (ok, warn, err) = (
        state_colors(t.ok, ink),
        state_colors(t.warn, ink),
        state_colors(t.err, ink),
    );
    theme.success = ok.fill;
    theme.success_foreground = ok.foreground;
    theme.success_hover = ok.hover;
    theme.success_active = ok.active;
    theme.warning = warn.fill;
    theme.warning_foreground = warn.foreground;
    theme.warning_hover = warn.hover;
    theme.warning_active = warn.active;
    theme.danger = err.fill;
    theme.danger_foreground = err.foreground;
    theme.danger_hover = err.hover;
    theme.danger_active = err.active;

    theme.list = bg;
    theme.list_even = bg;
    theme.list_head = bg;
    theme.list_hover = hover;
    theme.list_active = token(t.rowsel);
    theme.list_active_border = accent;
    theme.table = bg;
    theme.table_even = bg;
    theme.table_head = bg;
    theme.table_head_foreground = muted;
    theme.table_hover = hover;
    theme.table_active = token(t.rowsel);
    theme.table_active_border = accent;
    theme.table_row_border = border;

    theme.sidebar = token(t.side);
    theme.sidebar_border = border;
    theme.sidebar_foreground = text;
    theme.sidebar_accent = token(t.navsel);
    theme.sidebar_accent_foreground = text;
    theme.sidebar_primary = text;
    theme.sidebar_primary_foreground = bg;
}

/// Preset colors the app paints itself (not stock theme fields): the active
/// nav item, the progress track and the status bar. `None` while Default or
/// Customize is active, so those keep today's look.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresetChrome {
    /// Active nav item background.
    pub nav_active: Hsla,
    /// Active nav marker and selected picker card.
    pub accent: Hsla,
    /// Text or icon on an accent fill: the check mark, the switch thumb.
    pub ink: Hsla,
    /// Progress bar track: the preset's `border` token.
    pub track: Hsla,
    /// Accent used as text or small icons.
    pub accent_text: Hsla,
    /// Done / limit / failed text on the status bar (`side`), nudged toward
    /// `text` only where the preset's own color is under 4.5:1 there.
    pub status_ok: Hsla,
    pub status_warn: Hsla,
    pub status_err: Hsla,
    /// Text on an accent fill (the Downloading tag).
    pub on_accent: Hsla,
    /// Search field: the preset's `surface` token.
    pub surface: Hsla,
    /// Switch track when off: `bg` mixed 55% toward `text`.
    pub switch_off: Hsla,
    /// Switch thumb when off: `text` in dark variants, white in light.
    pub switch_thumb: Hsla,
}

impl PresetChrome {
    pub(crate) fn from_tokens(t: &PresetTokens) -> Self {
        Self {
            nav_active: token(t.navsel),
            accent: token(t.accent),
            ink: token(t.ink),
            track: token(t.border),
            accent_text: token(t.accent_text),
            status_ok: token(readable_on_bg(t.ok, t.side, t.text)),
            status_warn: token(readable_on_bg(t.warn, t.side, t.text)),
            status_err: token(readable_on_bg(t.err, t.side, t.text)),
            on_accent: token(on_fill(t.accent, darkest_ink(t))),
            surface: token(t.surface),
            switch_off: token(mix_hex(t.bg, t.text, 0.55)),
            switch_thumb: token(if rel_luminance(t.bg) < rel_luminance(t.text) {
                t.text
            } else {
                0xFFFFFF
            }),
        }
    }
}

/// Fill color for the accent role (state dots, sort chevron, toggles). A
/// named preset uses its accent; Default and Customize keep `primary`.
pub fn accent_fill(theme: &Theme, chrome: Option<PresetChrome>) -> Hsla {
    chrome.map_or(theme.primary, |c| c.accent)
}

/// Accent used as text (the Downloading status, the active-count chip).
pub fn accent_text(theme: &Theme, chrome: Option<PresetChrome>) -> Hsla {
    chrome.map_or(theme.primary, |c| c.accent_text)
}

/// Status bar background. A named preset paints its sidebar color (read from
/// the applied theme so window transparency still compensates it); Default
/// and Customize keep the stock `secondary` wash.
///
/// Queue and Settings paint [`ConnectedChrome::shell`] instead; this helper
/// remains for the preset-token tests that pin the pre-connected-chrome wash.
#[cfg_attr(not(test), allow(dead_code))]
pub fn status_bar_bg(theme: &Theme, chrome: Option<PresetChrome>) -> Hsla {
    match chrome {
        Some(_) => theme.sidebar,
        None => theme.secondary.opacity(0.4),
    }
}

/// Connected chrome: L-shaped shell, floating downloads/settings cards, nav
/// pills and search field. Mix amounts reproduce the approved Default Dark /
/// Default Light mockup when applied to Default's `bg`/`text` (dark: mix toward
/// foreground; light: slightly darker than `bg`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConnectedChrome {
    pub shell: Hsla,
    pub card_fill: Hsla,
    pub card_border: Hsla,
    pub header_hairline: Hsla,
    pub nav_active: Hsla,
    pub nav_hover: Hsla,
    pub search_fill: Hsla,
    pub search_border: Hsla,
    /// Inner Settings section cards (Downloads, Type folders, About, …).
    pub section_fill: Hsla,
    pub section_border: Hsla,
}

/// Dark: `bg` mixed toward `text`. Light: `bg` mixed toward black.
const SHELL_DARK_T: f32 = 0.02;
const CARD_FILL_DARK_T: f32 = 0.05;
const NAV_HOVER_DARK_T: f32 = 0.068;
const NAV_ACTIVE_DARK_T: f32 = 0.077;
const HAIRLINE_DARK_T: f32 = 0.111;
const CARD_BORDER_DARK_T: f32 = 0.136;
const SEARCH_BORDER_DARK_T: f32 = 0.162;

const SHELL_LIGHT_T: f32 = 0.043;
const HAIRLINE_LIGHT_T: f32 = 0.059;
const NAV_HOVER_LIGHT_T: f32 = 0.078;
const NAV_ACTIVE_LIGHT_T: f32 = 0.086;
const CARD_BORDER_LIGHT_T: f32 = 0.114;
const SEARCH_BORDER_LIGHT_T: f32 = 0.137;
/// Default Light inner section cards: `#F7F7F7` fill / `#E6E6E6` border.
const SECTION_FILL_LIGHT_T: f32 = 0.031;
const SECTION_BORDER_LIGHT_T: f32 = 0.098;

impl ConnectedChrome {
    /// Derive connected-chrome tokens from a background/foreground pair.
    pub fn from_bg_fg(bg: u32, fg: u32, is_dark: bool) -> Self {
        if is_dark {
            Self {
                shell: token(mix_hex(bg, fg, SHELL_DARK_T)),
                card_fill: token(mix_hex(bg, fg, CARD_FILL_DARK_T)),
                card_border: token(mix_hex(bg, fg, CARD_BORDER_DARK_T)),
                header_hairline: token(mix_hex(bg, fg, HAIRLINE_DARK_T)),
                nav_active: token(mix_hex(bg, fg, NAV_ACTIVE_DARK_T)),
                nav_hover: token(mix_hex(bg, fg, NAV_HOVER_DARK_T)),
                search_fill: token(bg),
                search_border: token(mix_hex(bg, fg, SEARCH_BORDER_DARK_T)),
                // Default Dark: `#1C1C1C` / `#2A2A2A` (nav pill + card border).
                section_fill: token(mix_hex(bg, fg, NAV_ACTIVE_DARK_T)),
                section_border: token(mix_hex(bg, fg, CARD_BORDER_DARK_T)),
            }
        } else {
            let black = 0x000000;
            Self {
                shell: token(mix_hex(bg, black, SHELL_LIGHT_T)),
                card_fill: token(bg),
                card_border: token(mix_hex(bg, black, CARD_BORDER_LIGHT_T)),
                header_hairline: token(mix_hex(bg, black, HAIRLINE_LIGHT_T)),
                nav_active: token(mix_hex(bg, black, NAV_ACTIVE_LIGHT_T)),
                nav_hover: token(mix_hex(bg, black, NAV_HOVER_LIGHT_T)),
                search_fill: token(bg),
                search_border: token(mix_hex(bg, black, SEARCH_BORDER_LIGHT_T)),
                section_fill: token(mix_hex(bg, black, SECTION_FILL_LIGHT_T)),
                section_border: token(mix_hex(bg, black, SECTION_BORDER_LIGHT_T)),
            }
        }
    }

    fn resolve(preset: ThemePreset, theme: &Theme) -> Self {
        let is_dark = theme.is_dark();
        match preset {
            ThemePreset::Custom => Self::from_bg_fg(
                hsla_rgb(Hsla {
                    a: 1.0,
                    ..theme.background
                }),
                hsla_rgb(Hsla {
                    a: 1.0,
                    ..theme.foreground
                }),
                is_dark,
            ),
            other => {
                let t = preset_tokens(other, is_dark).expect("preset has connected-chrome tokens");
                Self::from_bg_fg(t.bg, t.text, is_dark)
            }
        }
    }

    fn apply_surface_opacity(self, alpha: f32) -> Self {
        #[cfg(not(windows))]
        if hyprland::is_hyprland() {
            return self;
        }
        if (alpha - 1.0).abs() < 0.001 {
            return self;
        }
        let elevated = (alpha + 0.08).min(1.0);
        Self {
            shell: self.shell.divide(alpha),
            card_fill: self.card_fill.divide(elevated),
            card_border: self.card_border,
            header_hairline: self.header_hairline,
            nav_active: self.nav_active.divide(elevated),
            nav_hover: self.nav_hover.divide(elevated),
            search_fill: self.search_fill.divide(elevated),
            search_border: self.search_border,
            section_fill: self.section_fill.divide(elevated),
            section_border: self.section_border,
        }
    }
}

#[derive(Default)]
struct ActivePresetChrome(Option<PresetChrome>);

impl Global for ActivePresetChrome {}

pub fn preset_chrome(cx: &App) -> Option<PresetChrome> {
    cx.try_global::<ActivePresetChrome>().and_then(|g| g.0)
}

#[derive(Clone, Copy)]
struct ActiveConnectedChrome(ConnectedChrome);

impl Global for ActiveConnectedChrome {}

/// Connected-chrome tokens for the active theme (queue and Settings).
pub fn connected_chrome(cx: &App) -> ConnectedChrome {
    cx.try_global::<ActiveConnectedChrome>().map_or_else(
        || ConnectedChrome::from_bg_fg(0x0A0A0A, 0xF5F5F5, true),
        |g| g.0,
    )
}

/// Theme tokens for the active preset and variant, or `None` for Default and
/// Customize (stock theme, optional custom accent).
fn applied_preset_tokens(preset: ThemePreset, is_dark: bool) -> Option<&'static PresetTokens> {
    match preset {
        ThemePreset::Default | ThemePreset::Custom => None,
        other => preset_tokens(other, is_dark),
    }
}

/// Soften large surface tokens for per-pixel translucency (non-Windows / composition path).
#[cfg(not(windows))]
fn apply_surface_opacity(theme: &mut Theme, alpha: f32) {
    if hyprland::is_hyprland() {
        return;
    }
    if (alpha - 1.0).abs() < 0.001 {
        return;
    }
    let elevated = (alpha + 0.08).min(1.0);

    theme.background = theme.background.divide(alpha);
    theme.sidebar = theme.sidebar.divide(alpha);
    theme.title_bar = theme.title_bar.divide(alpha);
    theme.list = theme.list.divide(alpha);
    theme.list_even = theme.list_even.divide(alpha);
    theme.list_head = theme.list_head.divide(elevated);
    theme.table = theme.table.divide(alpha);
    theme.table_even = theme.table_even.divide(alpha);
    theme.table_head = theme.table_head.divide(elevated);
    theme.popover = theme.popover.divide(elevated);
    theme.group_box = theme.group_box.divide(elevated);
    theme.secondary = theme.secondary.divide(elevated);
    theme.muted = theme.muted.divide(elevated);
    theme.tab_bar = theme.tab_bar.divide(alpha);
    theme.tab = theme.tab.divide(alpha);
    theme.accordion = theme.accordion.divide(alpha);
}

fn apply_shape_and_density(theme: &mut Theme, settings: &Settings) {
    let (r, r_lg) = settings.corner_radius.radii();
    theme.radius = px(r);
    theme.radius_lg = px(r_lg);
    theme.font_size = px(settings.ui_density.font_size());
    if settings.window_transparency > 0 {
        theme.border = theme.border.darken(0.08);
        theme.sidebar_border = theme.sidebar_border.darken(0.08);
    }
}

///
/// Layered alpha multiplies the final frame (reliable translucency). When blur is
/// requested and the window is not solid, also enable DWM acrylic-style blur.
#[cfg(windows)]
pub fn apply_window_opacity(window: &Window, transparency_pct: u8, backdrop_blur: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{COLORREF, HWND};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE, LWA_ALPHA,
        WS_EX_LAYERED,
    };

    let Ok(handle) = <Window as HasWindowHandle>::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };

    let hwnd = HWND(win32.hwnd.get() as *mut core::ffi::c_void);
    let alpha = (effective_window_opacity_alpha(transparency_pct) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;

    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if alpha == 255 {
            let cleared = (ex as u32) & !WS_EX_LAYERED.0;
            SetWindowLongW(hwnd, GWL_EXSTYLE, cleared as i32);
            window.set_background_appearance(WindowBackgroundAppearance::Opaque);
        } else {
            let layered = (ex as u32) | WS_EX_LAYERED.0;
            SetWindowLongW(hwnd, GWL_EXSTYLE, layered as i32);
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
            if backdrop_blur {
                window.set_background_appearance(WindowBackgroundAppearance::Blurred);
            } else {
                window.set_background_appearance(WindowBackgroundAppearance::Transparent);
            }
        }
    }
}

#[cfg(not(windows))]
pub fn apply_window_opacity(window: &Window, transparency_pct: u8, backdrop_blur: bool) {
    window.set_background_appearance(resolve_window_background_appearance(
        transparency_pct,
        backdrop_blur,
        hyprland::is_hyprland(),
    ));
}

/// Non-Windows window background for the transparency slider (unit-testable).
#[cfg(not(windows))]
fn resolve_window_background_appearance(
    transparency_pct: u8,
    backdrop_blur: bool,
    on_hyprland: bool,
) -> WindowBackgroundAppearance {
    if on_hyprland {
        return WindowBackgroundAppearance::Opaque;
    }
    let alpha = effective_window_opacity_alpha(transparency_pct);
    if alpha >= 0.999 {
        WindowBackgroundAppearance::Opaque
    } else if backdrop_blur {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Transparent
    }
}

/// Paint `settings` onto a freshly mode-changed theme. Pure, so tests can run
/// the same pipeline `apply_appearance` does.
fn paint_theme(
    theme: &mut Theme,
    settings: &Settings,
    tokens: Option<&PresetTokens>,
) -> ConnectedChrome {
    match tokens {
        Some(t) => apply_preset(theme, t),
        None => apply_accent(theme, settings),
    }
    apply_shape_and_density(theme, settings);
    let mut chrome = ConnectedChrome::resolve(settings.active_preset(), theme);
    // On Windows, layered alpha handles translucency — keep surfaces solid.
    // Elsewhere, fade theme surfaces for per-pixel glass.
    #[cfg(not(windows))]
    {
        let effective = effective_window_opacity_alpha(settings.window_transparency);
        apply_surface_opacity(theme, effective);
        chrome = chrome.apply_surface_opacity(effective);
    }
    chrome
}

/// Full appearance apply: theme → accent → density/radius → chrome.
pub fn apply_appearance(settings: &Settings, window: Option<&mut Window>, cx: &mut App) {
    let mut settings = settings.clone();
    settings.sanitize_appearance();

    let mode = resolve_theme_mode(settings.theme, window.as_deref(), cx);
    Theme::change(mode, None, cx);
    let tokens = applied_preset_tokens(settings.active_preset(), mode.is_dark());
    cx.set_global(ActivePresetChrome(tokens.map(PresetChrome::from_tokens)));

    let connected = paint_theme(Theme::global_mut(cx), &settings, tokens);
    cx.set_global(ActiveConnectedChrome(connected));

    if let Some(window) = window {
        apply_window_opacity(window, settings.window_transparency, settings.backdrop_blur);
        window.refresh();
    }
}

/// Whether the noise overlay should paint at this intensity.
pub fn noise_enabled(intensity: u8) -> bool {
    intensity > 0
}

/// Whether the vignette overlay should paint.
pub fn vignette_enabled(intensity: u8) -> bool {
    intensity > 0
}

/// Edge vignette alpha from intensity 0..100 (peak ~0.42 at the rim).
pub fn vignette_edge_alpha(intensity: u8) -> f32 {
    let t = (intensity.min(MAX_VIGNETTE_INTENSITY) as f32) / 100.0;
    t * 0.42
}

/// Quantize slider 1–100 into cache keys so we don't rebuild every drag step.
pub fn noise_cache_key(intensity: u8) -> u8 {
    let i = intensity.min(MAX_NOISE_INTENSITY);
    if i == 0 {
        return 0;
    }
    (((i as u16 + 4) / 5) * 5).min(100) as u8
}

/// Film-grain strength baked into the texture (0.0–1.0).
///
/// Canvas `.opacity()` is a no-op in GPUI's `Style::paint`, so intensity must
/// live in per-pixel alpha — not element opacity.
///
/// Slider **100%** matches the former **~25%** strength (anything above that
/// was too heavy).
fn noise_strength(intensity: u8) -> f32 {
    let t = noise_cache_key(intensity) as f32 / 100.0;
    let former_t = t * 0.25;
    (former_t.powf(0.85) * 0.78).clamp(0.0, 1.0)
}

/// Sidebar brand logo target pixel size (3× HiDPI for a 32×32 px slot).
///
/// The source `logo.png` / `logo-light.png` files are 1024×1024 (4 MiB raw RGBA
/// each, occupying a full 1024×1024 GPU atlas page). Decoding and downsampling
/// to 96×96 cuts both CPU RAM and GPU atlas usage by ~113× (36 KiB vs 4 MiB)
/// with identical crispness up to 300% display scaling.
const SIDEBAR_LOGO_PX: u32 = 96;

/// Film-grain seamless tile dimension. 256×256 cuts CPU + GPU texture footprint
/// 4× vs 512×512 (256 KiB vs 1 MiB) with identical random tile coverage.
const FILM_GRAIN_TILE_PX: u32 = 256;

type GrainCache = Option<(u8, Arc<RenderImage>)>;

fn grain_cache() -> &'static Mutex<GrainCache> {
    static CACHE: OnceLock<Mutex<GrainCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Cached grain texture for a given slider intensity, plus any previously
/// cached image that should be evicted from GPUI's GPU sprite atlas via
/// `window.drop_image`.
pub fn film_grain_image_with_eviction(
    intensity: u8,
) -> (Arc<RenderImage>, Option<Arc<RenderImage>>) {
    let key = noise_cache_key(intensity);
    let mut guard = grain_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_key, image)) = guard.as_ref() {
        if *cached_key == key {
            return (Arc::clone(image), None);
        }
    }
    let image = Arc::new(build_film_grain_texture(
        FILM_GRAIN_TILE_PX,
        noise_strength(key),
    ));
    let evicted = guard.replace((key, Arc::clone(&image))).map(|(_, old)| old);
    (image, evicted)
}

/// Drop any cached film-grain texture (e.g. when noise is turned off) and
/// return it so the caller can evict it from GPUI's GPU sprite atlas.
pub fn clear_film_grain_cache() -> Option<Arc<RenderImage>> {
    let mut guard = grain_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.take().map(|(_, old)| old)
}

/// Cached grain texture for a given slider intensity (0 → empty / unused).
/// Holds only the current intensity key.
#[cfg(test)]
pub fn film_grain_image(intensity: u8) -> Arc<RenderImage> {
    film_grain_image_with_eviction(intensity).0
}

type LogoCache = Option<(bool, Arc<RenderImage>)>;

fn logo_cache() -> &'static Mutex<LogoCache> {
    static CACHE: OnceLock<Mutex<LogoCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Cached downsampled sidebar brand mark for the active theme (`is_dark`), plus
/// any replaced theme variant that should be evicted via `window.drop_image`.
pub fn sidebar_brand_logo(is_dark: bool) -> Option<(Arc<RenderImage>, Option<Arc<RenderImage>>)> {
    let mut guard = logo_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_dark, image)) = guard.as_ref() {
        if *cached_dark == is_dark {
            return Some((Arc::clone(image), None));
        }
    }
    let png_bytes = crate::assets::embedded_logo_bytes(is_dark);
    let decoded = image::load_from_memory_with_format(png_bytes, ImageFormat::Png).ok()?;
    let mut resized = decoded
        .resize_exact(SIDEBAR_LOGO_PX, SIDEBAR_LOGO_PX, FilterType::CatmullRom)
        .to_rgba8();
    // RGBA → BGRA for GPUI RenderImage.
    for px in resized.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let mut frames: SmallVec<[Frame; 1]> = SmallVec::new();
    frames.push(Frame::new(resized));
    let image = Arc::new(RenderImage::new(frames));
    let evicted = guard
        .replace((is_dark, Arc::clone(&image)))
        .map(|(_, old)| old);
    Some((image, evicted))
}

/// Dense dual-polarity film grain (BGRA for [`RenderImage`]).
///
/// - Continuous coverage (not sparse "stars")
/// - Black + white flecks with low–medium alpha (not mid-gray fog)
/// - `strength` (0–1) scales fleck alpha so 1% ≠ 100%
fn build_film_grain_texture(size: u32, strength: f32) -> RenderImage {
    let size = size.max(16);
    let strength = strength.clamp(0.0, 1.0);
    let mut state: u64 = 0xF11C_A1B2_C3D4_E5F6 ^ 0x00C0_FFEE_4242;
    let mut next_u01 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state & 0xFFFF) as f32 / 65535.0
    };

    // Quantize the raw noise field to i16 (-32767..=32767) and compute the
    // 5-tap wrap blur on the fly — cuts temporary scratch memory ~16× vs two
    // full-resolution f32 buffers.
    let len = (size * size) as usize;
    let mut field = vec![0i16; len];
    for sample in &mut field {
        let fine = next_u01() * 2.0 - 1.0;
        let mid = next_u01() * 2.0 - 1.0;
        let v = (fine * 0.78 + mid * 0.22).clamp(-1.0, 1.0);
        *sample = (v * 32767.0).round() as i16;
    }

    let max_a = 28.0 + strength * 72.0; // ~28 at tiny, ~100 at full
    let inv_scale = 1.0 / (9.0 * 32767.0);
    let size_usize = size as usize;

    let mut img = RgbaImage::new(size, size);
    for y in 0..size_usize {
        let y_up = if y == 0 { size_usize - 1 } else { y - 1 };
        let y_dn = if y + 1 == size_usize { 0 } else { y + 1 };
        let row = y * size_usize;
        let row_up = y_up * size_usize;
        let row_dn = y_dn * size_usize;

        for x in 0..size_usize {
            let x_lt = if x == 0 { size_usize - 1 } else { x - 1 };
            let x_rt = if x + 1 == size_usize { 0 } else { x + 1 };

            let acc = (field[row + x] as i32) * 5
                + field[row + x_lt] as i32
                + field[row + x_rt] as i32
                + field[row_up + x] as i32
                + field[row_dn + x] as i32;
            let n = (acc as f32 * inv_scale).clamp(-1.0, 1.0);
            let mag = n.abs().powf(0.62);
            let a = (mag * max_a * strength).round().clamp(0.0, 255.0) as u8;
            // BGRA layout for GPUI (black and white flecks are symmetric in B/R).
            let pixel = if a < 2 {
                Rgba([0, 0, 0, 0])
            } else if n >= 0.0 {
                Rgba([255, 255, 255, a])
            } else {
                Rgba([0, 0, 0, a])
            };
            img.put_pixel(x as u32, y as u32, pixel);
        }
    }

    let frame = Frame::new(img);
    let mut frames: SmallVec<[Frame; 1]> = SmallVec::new();
    frames.push(frame);
    RenderImage::new(frames)
}

/// The theme `apply_appearance` starts from: gpui-component's stock light or
/// dark colors (what `Theme::change` installs). `Theme::default()` is all
/// zeros, so a test built on it can't see a color the preset forgot to set.
#[cfg(test)]
pub(crate) fn stock_theme(dark: bool) -> Theme {
    let colors = if dark {
        gpui_component::ThemeColor::dark()
    } else {
        gpui_component::ThemeColor::light()
    };
    let mut theme = Theme::from(colors.as_ref());
    theme.mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    theme
}

#[cfg(test)]
mod tests {
    use super::*;

    // Copied from PRESETS.md "Tokens" table: preset, dark, then
    // bg, side, surface, border, text, muted, accent, progress, rowsel, navsel, btnbg, btnfg.
    const PRESETS_MD: [(ThemePreset, bool, [&str; 12]); 18] = [
        (
            ThemePreset::Default,
            true,
            [
                "#0A0A0A", "#0A0A0A", "#161616", "#262626", "#F5F5F5", "#A3A3A3", "#E5E5E5",
                "#E5E5E5", "#262626", "#262626", "#F5F5F5", "#0A0A0A",
            ],
        ),
        (
            ThemePreset::Default,
            false,
            [
                "#FFFFFF", "#FAFAFA", "#FAFAFA", "#E5E5E5", "#171717", "#525252", "#171717",
                "#171717", "#EAEAEA", "#EAEAEA", "#171717", "#FFFFFF",
            ],
        ),
        (
            ThemePreset::GraphiteAmber,
            true,
            [
                "#17181A", "#121315", "#1E2022", "#2B2E32", "#ECEDEE", "#A9AEB4", "#E5A63B",
                "#E5A63B", "#2C2E30", "#2C2E30", "#ECEDEE", "#17181A",
            ],
        ),
        (
            ThemePreset::GraphiteAmber,
            false,
            [
                "#FBFBFB", "#F2F2F3", "#FFFFFF", "#E0E2E5", "#17181A", "#55595F", "#BF790A",
                "#B57209", "#EFEFEF", "#EFEFEF", "#17181A", "#FBFBFB",
            ],
        ),
        (
            ThemePreset::Harbor,
            true,
            [
                "#0F1720", "#0B121A", "#152130", "#243447", "#E6EDF3", "#9FB1C2", "#3FC1BA",
                "#3FC1BA", "#242F3E", "#242F3E", "#E6EDF3", "#0F1720",
            ],
        ),
        (
            ThemePreset::Harbor,
            false,
            [
                "#FFFFFF", "#F1F4F7", "#F8FAFC", "#D9E0E7", "#15212C", "#455768", "#0B7F7A",
                "#0B7F7A", "#E8EBED", "#E8EBED", "#15212C", "#FFFFFF",
            ],
        ),
        (
            ThemePreset::Paper,
            true,
            [
                "#1C1B1A", "#171615", "#262524", "#373533", "#F5F5F4", "#B8B3AD", "#8FA8FF",
                "#8FA8FF", "#343433", "#343433", "#F5F5F4", "#1C1B1A",
            ],
        ),
        (
            ThemePreset::Paper,
            false,
            [
                "#FAFAF9", "#F3F2F0", "#FFFFFF", "#E7E5E4", "#1C1917", "#57534E", "#2F54D6",
                "#2F54D6", "#EFEFEF", "#EFEFEF", "#1C1917", "#FAFAF9",
            ],
        ),
        (
            ThemePreset::Linen,
            true,
            [
                "#1F1C19", "#191714", "#28241F", "#3A352E", "#F3EEE4", "#BDB5A6", "#D3A1D6",
                "#D3A1D6", "#36322D", "#36322D", "#F3EEE4", "#1F1C19",
            ],
        ),
        (
            ThemePreset::Linen,
            false,
            [
                "#FBFAF7", "#F2F0EB", "#FFFFFF", "#E3DFD6", "#26231E", "#5A554B", "#7B3F7E",
                "#7B3F7E", "#F0F0EF", "#F0F0EF", "#26231E", "#FBFAF7",
            ],
        ),
        (
            ThemePreset::Moss,
            true,
            [
                "#11170F", "#1A2A15", "#182216", "#2C3E27", "#EAF0E6", "#AEBCA6", "#6AC059",
                "#6AC059", "#243B1E", "#243B1E", "#6AC059", "#0E1A0A",
            ],
        ),
        (
            ThemePreset::Moss,
            false,
            [
                "#F8FAF6", "#E3EDDD", "#FFFFFF", "#D3E0CC", "#17200F", "#4C5A45", "#296E1C",
                "#296E1C", "#DCEBD4", "#D2E5C8", "#296E1C", "#FFFFFF",
            ],
        ),
        (
            ThemePreset::Copper,
            true,
            [
                "#1A1410", "#2E211A", "#241B15", "#43332A", "#F3EAE3", "#C4AFA1", "#E08A4F",
                "#E08A4F", "#4A3226", "#4A3226", "#E08A4F", "#22120A",
            ],
        ),
        (
            ThemePreset::Copper,
            false,
            [
                "#FDFAF8", "#F5E7DD", "#FFFFFF", "#EAD8CB", "#241811", "#644E41", "#A8501C",
                "#A8501C", "#F4DFD1", "#F0D6C5", "#A8501C", "#FFFFFF",
            ],
        ),
        (
            ThemePreset::Cerise,
            true,
            [
                "#2C0D1B", "#4E092E", "#3A0D23", "#6C2E4A", "#FBF0F4", "#C5BEC0", "#FF77B4",
                "#FF77B4", "#66153F", "#7F1D4F", "#FF77B4", "#1E0410",
            ],
        ),
        (
            ThemePreset::Cerise,
            false,
            [
                "#FFF2F6", "#FFC7DC", "#FFFAFC", "#EFACC6", "#250C17", "#46393E", "#B1086B",
                "#B1086B", "#FFD4E4", "#FEABCC", "#B1086B", "#FFF8FA",
            ],
        ),
        (
            ThemePreset::Indigo,
            true,
            [
                "#1B0548", "#250460", "#24075B", "#4B1AAD", "#F3F2FB", "#A9A9AE", "#9B8BFC",
                "#9B8BFC", "#310778", "#3D0794", "#9B8BFC", "#0E0922",
            ],
        ),
        (
            ThemePreset::Indigo,
            false,
            [
                "#EBEAFE", "#A497FC", "#F6F6FD", "#9280F5", "#151229", "#232136", "#41079D",
                "#41079D", "#CBC7FD", "#A497FC", "#41079D", "#FAF9FF",
            ],
        ),
    ];

    fn hex(c: u32) -> String {
        format!("#{c:06X}")
    }

    #[test]
    fn preset_token_table_matches_presets_md() {
        for (preset, dark, want) in PRESETS_MD {
            let t = preset_tokens(preset, dark).expect("preset has tokens");
            let got = [
                t.bg, t.side, t.surface, t.border, t.text, t.muted, t.accent, t.progress, t.rowsel,
                t.navsel, t.btnbg, t.btnfg,
            ]
            .map(hex);
            assert_eq!(got, want, "{preset:?} dark={dark}");
        }
    }

    #[test]
    fn every_preset_variant_paints_exact_theme_fields() {
        for (preset, dark, want) in PRESETS_MD {
            if preset == ThemePreset::Default {
                continue;
            }
            let tokens = applied_preset_tokens(preset, dark).expect("preset applies tokens");
            let mut theme = stock_theme(dark);
            apply_preset(&mut theme, tokens);
            let got = [
                theme.background,
                theme.sidebar,
                theme.secondary,
                theme.border,
                theme.foreground,
                theme.muted_foreground,
                theme.ring,
                theme.progress_bar,
                theme.list_active,
                theme.sidebar_accent,
                theme.primary,
                theme.primary_foreground,
            ]
            // Rounded, as painted (`Colorize::to_hex` truncates, e.g. 0A → 09).
            .map(|c| hsla_to_hex(c).to_uppercase());
            assert_eq!(got, want, "{preset:?} dark={dark}");
        }
    }

    #[test]
    fn named_presets_paint_track_and_status_bar_from_exact_tokens() {
        for (preset, dark, want) in PRESETS_MD {
            if preset == ThemePreset::Default {
                continue;
            }
            let tokens = applied_preset_tokens(preset, dark).expect("preset applies tokens");
            let chrome = PresetChrome::from_tokens(tokens);
            let mut theme = stock_theme(dark);
            apply_preset(&mut theme, tokens);
            // PRESETS_MD columns: 1 = side, 3 = border, 7 = progress.
            assert_eq!(
                hsla_to_hex(chrome.track).to_uppercase(),
                want[3],
                "track = border, {preset:?} dark={dark}"
            );
            assert_eq!(
                hsla_to_hex(status_bar_bg(&theme, Some(chrome))).to_uppercase(),
                want[1],
                "status bar = side, {preset:?} dark={dark}"
            );
            assert_ne!(chrome.track, theme.progress_bar, "{preset:?} dark={dark}");
        }
    }

    #[test]
    fn default_and_customize_keep_todays_track_and_status_bar() {
        for dark in [true, false] {
            for preset in [ThemePreset::Default, ThemePreset::Custom] {
                // No chrome → the progress widget keeps its own tint and the
                // status bar keeps the stock secondary wash, exactly as master.
                let chrome = applied_preset_tokens(preset, dark).map(PresetChrome::from_tokens);
                assert_eq!(chrome, None, "{preset:?} dark={dark}");
                // The stock secondary (#171717 dark / #F5F5F5 light) at 40%.
                let theme = stock_theme(dark);
                let bar = status_bar_bg(&theme, chrome);
                assert_eq!(
                    hsla_to_hex(Hsla { a: 1.0, ..bar }).to_uppercase(),
                    if dark { "#171717" } else { "#F5F5F5" },
                    "{preset:?} dark={dark}"
                );
                assert!((bar.a - 0.4).abs() < 1e-6, "{preset:?} dark={dark}");
            }
        }
    }

    fn connected_hex(c: Hsla) -> String {
        hsla_to_hex(c).to_uppercase()
    }

    #[test]
    fn connected_chrome_default_tokens_match_mockup() {
        let dark = ConnectedChrome::from_bg_fg(0x0A0A0A, 0xF5F5F5, true);
        assert_eq!(connected_hex(dark.shell), "#0F0F0F");
        assert_eq!(connected_hex(dark.card_fill), "#161616");
        assert_eq!(connected_hex(dark.card_border), "#2A2A2A");
        assert_eq!(connected_hex(dark.header_hairline), "#242424");
        assert_eq!(connected_hex(dark.nav_active), "#1C1C1C");
        assert_eq!(connected_hex(dark.nav_hover), "#1A1A1A");
        assert_eq!(connected_hex(dark.search_fill), "#0A0A0A");
        assert_eq!(connected_hex(dark.search_border), "#303030");
        assert_eq!(connected_hex(dark.section_fill), "#1C1C1C");
        assert_eq!(connected_hex(dark.section_border), "#2A2A2A");
        assert_ne!(
            connected_hex(dark.shell),
            connected_hex(dark.card_fill),
            "Default Dark shell vs card"
        );
        assert_ne!(
            connected_hex(dark.section_fill),
            connected_hex(dark.card_fill),
            "Default Dark section vs card"
        );
        assert!(contrast_ratio(0xF5F5F5, 0x0F0F0F) >= 4.5);
        assert!(contrast_ratio(0xF5F5F5, 0x161616) >= 4.5);

        let light = ConnectedChrome::from_bg_fg(0xFFFFFF, 0x171717, false);
        assert_eq!(connected_hex(light.shell), "#F4F4F4");
        assert_eq!(connected_hex(light.card_fill), "#FFFFFF");
        assert_eq!(connected_hex(light.card_border), "#E2E2E2");
        assert_eq!(connected_hex(light.header_hairline), "#F0F0F0");
        assert_eq!(connected_hex(light.nav_active), "#E9E9E9");
        assert_eq!(connected_hex(light.nav_hover), "#EBEBEB");
        assert_eq!(connected_hex(light.search_fill), "#FFFFFF");
        assert_eq!(connected_hex(light.search_border), "#DCDCDC");
        assert_eq!(connected_hex(light.section_fill), "#F7F7F7");
        assert_eq!(connected_hex(light.section_border), "#E6E6E6");
        assert_ne!(
            connected_hex(light.shell),
            connected_hex(light.card_fill),
            "Default Light shell vs card"
        );
        assert_ne!(
            connected_hex(light.section_fill),
            connected_hex(light.card_fill),
            "Default Light section vs card"
        );
        assert!(contrast_ratio(0x171717, 0xF4F4F4) >= 4.5);
        assert!(contrast_ratio(0x171717, 0xFFFFFF) >= 4.5);
    }

    #[test]
    fn connected_chrome_named_preset_has_shell_card_contrast_and_aa_text() {
        for dark in [true, false] {
            let tokens =
                preset_tokens(ThemePreset::GraphiteAmber, dark).expect("Graphite Amber tokens");
            let chrome = ConnectedChrome::from_bg_fg(tokens.bg, tokens.text, dark);
            let shell = hex_u32(chrome.shell);
            let card = hex_u32(chrome.card_fill);
            assert_ne!(
                shell, card,
                "GraphiteAmber dark={dark} shell vs card must differ"
            );
            assert!(
                contrast_ratio(tokens.text, shell) >= 4.5,
                "GraphiteAmber dark={dark} text on shell"
            );
            assert!(
                contrast_ratio(tokens.text, card) >= 4.5,
                "GraphiteAmber dark={dark} text on card"
            );
            assert_ne!(
                hex_u32(chrome.nav_active),
                shell,
                "nav pill must contrast the shell, dark={dark}"
            );
            assert_ne!(
                hex_u32(chrome.section_fill),
                card,
                "section card must contrast the floating card, dark={dark}"
            );
            assert_ne!(
                hex_u32(chrome.search_border),
                shell,
                "search border must contrast the shell, dark={dark}"
            );
        }
    }

    #[test]
    fn connected_chrome_default_tokens_match_preset_table() {
        for dark in [true, false] {
            let t = preset_tokens(ThemePreset::Default, dark).expect("Default tokens");
            let from_table = ConnectedChrome::from_bg_fg(t.bg, t.text, dark);
            let expected = ConnectedChrome::from_bg_fg(
                if dark { 0x0A0A0A } else { 0xFFFFFF },
                if dark { 0xF5F5F5 } else { 0x171717 },
                dark,
            );
            assert_eq!(from_table, expected, "dark={dark}");
        }
    }

    #[test]
    fn connected_chrome_apply_pipeline_paints_default_and_named() {
        for dark in [true, false] {
            let mut theme = stock_theme(dark);
            let settings = Settings {
                theme: if dark {
                    crate::settings::AppTheme::Dark
                } else {
                    crate::settings::AppTheme::Light
                },
                ..Settings::default()
            };
            let chrome = paint_theme(&mut theme, &settings, None);
            let want = ConnectedChrome::from_bg_fg(
                if dark { 0x0A0A0A } else { 0xFFFFFF },
                if dark { 0xF5F5F5 } else { 0x171717 },
                dark,
            );
            assert_eq!(chrome, want, "Default dark={dark}");

            let tokens =
                applied_preset_tokens(ThemePreset::GraphiteAmber, dark).expect("named tokens");
            let named_settings = Settings {
                theme_preset: Some(ThemePreset::GraphiteAmber),
                theme: if dark {
                    crate::settings::AppTheme::Dark
                } else {
                    crate::settings::AppTheme::Light
                },
                ..Settings::default()
            };
            let mut named_theme = stock_theme(dark);
            let named = paint_theme(&mut named_theme, &named_settings, Some(tokens));
            let derived = ConnectedChrome::from_bg_fg(tokens.bg, tokens.text, dark);
            assert_eq!(named, derived, "GraphiteAmber dark={dark}");
        }
    }

    #[test]
    fn connected_chrome_respects_surface_opacity() {
        let opaque = ConnectedChrome::from_bg_fg(0x0A0A0A, 0xF5F5F5, true);
        let faded = opaque.apply_surface_opacity(0.8);
        assert_ne!(faded.shell, opaque.shell);
        assert_ne!(faded.card_fill, opaque.card_fill);
        assert_ne!(faded.section_fill, opaque.section_fill);
        assert_eq!(faded.card_border, opaque.card_border);
        assert_eq!(faded.section_border, opaque.section_border);
        assert_eq!(faded.search_border, opaque.search_border);
        let still = opaque.apply_surface_opacity(1.0);
        assert_eq!(still, opaque);
    }

    /// (preset, dark, [accent_text, ink, ok, warn, err, hover], bold) from themes-v2/_gen/presets.py,
    /// plus Cerise and Indigo from design/bold-themes/THEMES.md and Copper's accent_text fix there.
    type ExtraRow = (ThemePreset, bool, [&'static str; 6], bool);
    const EXTRA_TOKENS: [ExtraRow; 18] = [
        (
            ThemePreset::Default,
            true,
            [
                "#E5E5E5", "#0A0A0A", "#4ADE80", "#FBBF24", "#F87171", "#262626",
            ],
            false,
        ),
        (
            ThemePreset::Default,
            false,
            [
                "#171717", "#FAFAFA", "#15803D", "#A16207", "#B91C1C", "#EAEAEA",
            ],
            false,
        ),
        (
            ThemePreset::GraphiteAmber,
            true,
            [
                "#E5A63B", "#17181A", "#5FC48A", "#8FA6CF", "#F0707A", "#2C2E30",
            ],
            false,
        ),
        (
            ThemePreset::GraphiteAmber,
            false,
            [
                "#8A5A00", "#17181A", "#1B7F46", "#3F5F9E", "#B42335", "#EFEFEF",
            ],
            false,
        ),
        (
            ThemePreset::Harbor,
            true,
            [
                "#3FC1BA", "#04201F", "#5BC98A", "#E0B04C", "#F28B82", "#242F3E",
            ],
            false,
        ),
        (
            ThemePreset::Harbor,
            false,
            [
                "#0A6C68", "#FFFFFF", "#1B7F46", "#9A5B00", "#B42335", "#E8EBED",
            ],
            false,
        ),
        (
            ThemePreset::Paper,
            true,
            [
                "#8FA8FF", "#0F1730", "#5BC98A", "#E0B04C", "#F28B82", "#343433",
            ],
            false,
        ),
        (
            ThemePreset::Paper,
            false,
            [
                "#2F54D6", "#FFFFFF", "#15803D", "#A16207", "#B91C1C", "#EFEFEF",
            ],
            false,
        ),
        (
            ThemePreset::Linen,
            true,
            [
                "#D3A1D6", "#2A1230", "#6FC08F", "#E0B04C", "#F28B82", "#36322D",
            ],
            false,
        ),
        (
            ThemePreset::Linen,
            false,
            [
                "#7B3F7E", "#FFFFFF", "#2F7A4F", "#94600B", "#B3392E", "#F0F0EF",
            ],
            false,
        ),
        (
            ThemePreset::Moss,
            true,
            [
                "#6AC059", "#0E1A0A", "#6FC79A", "#E0B04C", "#F28B82", "#273025",
            ],
            true,
        ),
        (
            ThemePreset::Moss,
            false,
            [
                "#296E1C", "#FFFFFF", "#1B7F46", "#94600B", "#B42335", "#EFEFEE",
            ],
            true,
        ),
        (
            ThemePreset::Copper,
            true,
            [
                "#E18B50", "#22120A", "#6FC79A", "#E0B04C", "#F28B82", "#322923",
            ],
            true,
        ),
        (
            ThemePreset::Copper,
            false,
            [
                "#A44C17", "#FFFFFF", "#1B7F46", "#94600B", "#B42335", "#F0EFEE",
            ],
            true,
        ),
        (
            ThemePreset::Cerise,
            true,
            [
                "#FF77B4", "#1E0410", "#6FC79A", "#E0B04C", "#F28B82", "#4D2235",
            ],
            true,
        ),
        (
            ThemePreset::Cerise,
            false,
            [
                "#B1086B", "#FFF8FA", "#1B7F46", "#94600B", "#B42335", "#FFE5EE",
            ],
            true,
        ),
        (
            ThemePreset::Indigo,
            true,
            [
                "#9B8BFC", "#0E0922", "#6FC79A", "#E0B04C", "#F28B82", "#290A64",
            ],
            true,
        ),
        (
            ThemePreset::Indigo,
            false,
            [
                "#41079D", "#FAF9FF", "#166A39", "#94600B", "#B42335", "#DDDCFC",
            ],
            true,
        ),
    ];

    fn hex_u32(c: Hsla) -> u32 {
        u32::from_str_radix(hsla_to_hex(c).trim_start_matches('#'), 16).unwrap()
    }

    /// `c` as painted over `bg` (primary hover/active were translucent in the
    /// stock theme; presets use solid fills, so this is a plain read there).
    fn flat_hex(c: Hsla, bg: Hsla) -> u32 {
        let a = c.a;
        let (c, bg) = (hex_u32(Hsla { a: 1.0, ..c }), hex_u32(bg));
        mix_hex(bg, c, a)
    }

    fn row_theme(preset: ThemePreset, dark: bool) -> (Theme, PresetChrome, &'static PresetTokens) {
        let tokens = applied_preset_tokens(preset, dark).expect("named preset");
        let mut theme = stock_theme(dark);
        apply_preset(&mut theme, tokens);
        (theme, PresetChrome::from_tokens(tokens), tokens)
    }

    /// Every text/background pair the app paints from the theme, for all 16
    /// named variants, at the WCAG AA minimum (4.5:1 text, 3:1 icons/bars).
    #[test]
    fn every_painted_pair_meets_contrast() {
        let mut failures = Vec::new();
        for (preset, dark, _) in PRESETS_MD {
            if preset == ThemePreset::Default {
                continue;
            }
            let (t, c, tok) = row_theme(preset, dark);
            let bg = t.background;
            let h = hex_u32;
            let mut pairs: Vec<(String, u32, u32, f32)> = vec![
                (
                    "Tag/Button success".to_string(),
                    h(t.success_foreground),
                    h(t.success),
                    4.5,
                ),
                (
                    "success hover".to_string(),
                    h(t.success_foreground),
                    h(t.success_hover),
                    4.5,
                ),
                (
                    "success active".to_string(),
                    h(t.success_foreground),
                    h(t.success_active),
                    4.5,
                ),
                (
                    "Tag warning".to_string(),
                    h(t.warning_foreground),
                    h(t.warning),
                    4.5,
                ),
                (
                    "warning hover".to_string(),
                    h(t.warning_foreground),
                    h(t.warning_hover),
                    4.5,
                ),
                (
                    "warning active".to_string(),
                    h(t.warning_foreground),
                    h(t.warning_active),
                    4.5,
                ),
                (
                    "Tag/Button danger (Delete, Overwrite)".to_string(),
                    h(t.danger_foreground),
                    h(t.danger),
                    4.5,
                ),
                (
                    "danger hover".to_string(),
                    h(t.danger_foreground),
                    h(t.danger_hover),
                    4.5,
                ),
                (
                    "danger active".to_string(),
                    h(t.danger_foreground),
                    h(t.danger_active),
                    4.5,
                ),
                (
                    "primary button".to_string(),
                    h(t.primary_foreground),
                    h(t.primary),
                    4.5,
                ),
                (
                    "primary hover".to_string(),
                    h(t.primary_foreground),
                    flat_hex(t.primary_hover, bg),
                    4.5,
                ),
                (
                    "primary active".to_string(),
                    h(t.primary_foreground),
                    flat_hex(t.primary_active, bg),
                    4.5,
                ),
                (
                    "Downloading tag".to_string(),
                    h(c.on_accent),
                    h(c.accent),
                    4.5,
                ),
                (
                    "check / switch thumb on accent".to_string(),
                    h(c.ink),
                    h(c.accent),
                    3.0,
                ),
                (
                    "slider thumb on bg".to_string(),
                    h(t.slider_thumb),
                    h(bg),
                    3.0,
                ),
                ("accent on bg".to_string(), h(c.accent), h(bg), 3.0),
                ("link".to_string(), h(t.link), h(bg), 4.5),
                (
                    "accent text on bg".to_string(),
                    h(c.accent_text),
                    h(bg),
                    4.5,
                ),
                (
                    "active chip on status bar".to_string(),
                    h(c.accent_text),
                    h(t.sidebar),
                    4.5,
                ),
                (
                    "done chip on status bar".to_string(),
                    h(c.status_ok),
                    h(t.sidebar),
                    4.5,
                ),
                (
                    "limit chip on status bar".to_string(),
                    h(c.status_warn),
                    h(t.sidebar),
                    4.5,
                ),
                (
                    "failed chip on status bar".to_string(),
                    h(c.status_err),
                    h(t.sidebar),
                    4.5,
                ),
                ("success text on bg".to_string(), h(t.success), h(bg), 4.5),
                ("warning text on bg".to_string(), h(t.warning), h(bg), 4.5),
                ("danger text on bg".to_string(), h(t.danger), h(bg), 4.5),
            ];
            for (fg, name) in [(t.foreground, "text"), (t.muted_foreground, "muted")] {
                for (surface, on) in [
                    (bg, "bg"),
                    (t.sidebar, "sidebar"),
                    (t.secondary, "surface"),
                    (t.list_active, "selected row"),
                    (t.list_hover, "hover"),
                    (t.sidebar_accent, "active nav"),
                    (c.surface, "search field"),
                ] {
                    pairs.push((format!("{name} on {on}"), h(fg), h(surface), 4.5));
                }
            }
            for (what, fg, surface, min) in pairs {
                let ratio = contrast_ratio(fg, surface);
                if ratio < min {
                    failures.push(format!(
                        "{preset:?} dark={dark} {what}: #{fg:06X} on #{surface:06X} = {ratio:.2} < {min}"
                    ));
                }
            }
            // Progress fill against its track (non-text, 3:1), no exceptions.
            let ratio = contrast_ratio(tok.progress, tok.border);
            if ratio < 3.0 {
                failures.push(format!(
                    "{preset:?} dark={dark} progress/track = {ratio:.2}"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "contrast failures:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn state_foregrounds_are_dark_ink_on_dark_pastels_and_white_on_light() {
        // The stock foregrounds (#F0FDF4 ...) were what failed at 1.9–2.6:1.
        let (t, ..) = row_theme(ThemePreset::GraphiteAmber, true);
        assert_eq!(hsla_to_hex(t.success_foreground).to_uppercase(), "#17181A");
        assert_eq!(hsla_to_hex(t.warning_foreground).to_uppercase(), "#17181A");
        assert_eq!(hsla_to_hex(t.danger_foreground).to_uppercase(), "#17181A");
        let (t, ..) = row_theme(ThemePreset::GraphiteAmber, false);
        assert_eq!(hsla_to_hex(t.success_foreground).to_uppercase(), "#FFFFFF");
        assert_eq!(hsla_to_hex(t.danger_foreground).to_uppercase(), "#FFFFFF");
    }

    #[test]
    fn preset_chrome_extras_match_presets_py() {
        for (preset, dark, [accent_text, ink, ok, warn, err, hover], bold) in EXTRA_TOKENS {
            let Some(t) = preset_tokens(preset, dark) else {
                panic!("{preset:?}");
            };
            let hex = |v: u32| format!("#{v:06X}");
            assert_eq!(
                [t.accent_text, t.ink, t.ok, t.warn, t.err, t.hover].map(hex),
                [accent_text, ink, ok, warn, err, hover].map(String::from),
                "{preset:?} dark={dark}"
            );
            assert_eq!(t.bold, bold, "{preset:?}");
        }
    }

    #[test]
    fn switch_tokens_match_the_mockup() {
        // appearance-dark.html / appearance-light.html: --offsw for Graphite Amber.
        let (_, c, _) = row_theme(ThemePreset::GraphiteAmber, true);
        assert_eq!(hsla_to_hex(c.switch_off).to_uppercase(), "#8C8D8F");
        assert_eq!(hsla_to_hex(c.switch_thumb).to_uppercase(), "#ECEDEE");
        let (_, c, _) = row_theme(ThemePreset::GraphiteAmber, false);
        assert_eq!(hsla_to_hex(c.switch_off).to_uppercase(), "#7E7E7F");
        assert_eq!(hsla_to_hex(c.switch_thumb).to_uppercase(), "#FFFFFF");
    }

    #[test]
    fn accent_roles_use_the_preset_accent_only_on_named_presets() {
        let stock = stock_theme(false);
        assert_eq!(accent_fill(&stock, None), stock.primary);
        assert_eq!(accent_text(&stock, None), stock.primary);
        for (preset, dark, [accent_text_hex, ..], _) in EXTRA_TOKENS {
            if preset == ThemePreset::Default {
                continue;
            }
            let (t, c, tok) = row_theme(preset, dark);
            assert_eq!(hex_u32(accent_fill(&t, Some(c))), tok.accent, "{preset:?}");
            assert_eq!(
                hsla_to_hex(accent_text(&t, Some(c))).to_uppercase(),
                accent_text_hex,
                "{preset:?}"
            );
            // The five non-bold presets have a button color that is not the
            // accent; the accent roles must not fall back to it.
            if !tok.bold {
                assert_ne!(hex_u32(accent_fill(&t, Some(c))), hex_u32(t.primary));
            }
        }
    }

    #[test]
    fn default_through_the_apply_pipeline_is_the_stock_theme() {
        let settings = Settings::default();
        assert_eq!(settings.active_preset(), ThemePreset::Default);
        let fields = |t: &Theme| {
            [
                t.background,
                t.foreground,
                t.border,
                t.input,
                t.ring,
                t.selection,
                t.muted,
                t.muted_foreground,
                t.secondary,
                t.secondary_hover,
                t.secondary_active,
                t.accent,
                t.primary,
                t.primary_foreground,
                t.primary_hover,
                t.primary_active,
                t.progress_bar,
                t.link,
                t.slider_bar,
                t.slider_thumb,
                t.success,
                t.success_foreground,
                t.success_hover,
                t.warning,
                t.warning_foreground,
                t.danger,
                t.danger_foreground,
                t.danger_hover,
                t.list,
                t.list_active,
                t.list_hover,
                t.table,
                t.sidebar,
                t.sidebar_accent,
                t.sidebar_border,
                t.popover,
                t.title_bar,
                t.group_box,
                t.drag_border,
                t.drop_target,
                t.caret,
            ]
        };
        for dark in [true, false] {
            let stock = stock_theme(dark);
            // The base must be the real stock colors, not the all-zero default.
            assert_ne!(fields(&stock), fields(&Theme::default()), "dark={dark}");
            let mut painted = stock_theme(dark);
            paint_theme(&mut painted, &settings, None);
            assert_eq!(fields(&painted), fields(&stock), "dark={dark}");
            // Customize with a named accent is the old accent path, not a preset.
            let custom = Settings {
                theme_preset: None,
                accent_preset: AccentPreset::Rose,
                ..Settings::default()
            };
            assert_eq!(custom.active_preset(), ThemePreset::Custom);
            let mut themed = stock_theme(dark);
            paint_theme(
                &mut themed,
                &custom,
                applied_preset_tokens(custom.active_preset(), dark),
            );
            assert_ne!(themed.primary, stock.primary, "dark={dark}");
        }
    }

    #[test]
    fn migrated_named_accent_seeds_the_mixer_with_its_real_color() {
        use gpui_component::ColorName;
        for (accent, name) in [
            (AccentPreset::Rose, ColorName::Rose),
            (AccentPreset::Emerald, ColorName::Emerald),
            (AccentPreset::Violet, ColorName::Violet),
        ] {
            for dark in [true, false] {
                // legacy file: no themePreset
                let mut s = Settings {
                    theme_preset: None,
                    accent_preset: accent,
                    ..Settings::default()
                };
                assert_eq!(s.active_preset(), ThemePreset::Custom);
                let painted = resolve_accent_color(&s, dark).unwrap();
                assert_eq!(painted, name.scale(if dark { 400 } else { 600 }));

                assert!(seed_mixer_from_accent(&mut s, dark));
                // The mixer shows the painted color, not the stored blue default.
                let seeded =
                    custom_accent_hsla(s.accent_hue, s.accent_saturation, s.accent_lightness);
                assert_eq!(
                    hsla_to_hex(seeded),
                    hsla_to_hex(painted),
                    "{accent:?} dark={dark}"
                );
                assert_ne!(
                    (
                        s.accent_hue.round(),
                        s.accent_saturation.round(),
                        s.accent_lightness.round()
                    ),
                    (220.0, 80.0, 55.0)
                );
                // Seeding changes nothing visible: still the named accent.
                assert_eq!(s.accent_preset, accent);
                assert_eq!(resolve_accent_color(&s, dark), Some(painted));
                // And is a fixed point.
                assert!(!seed_mixer_from_accent(&mut s, dark));
            }
        }
        // Default accent, Customize with a custom mix, and named presets are untouched.
        let mut s = Settings::default();
        assert!(!seed_mixer_from_accent(&mut s, true));
        s.theme_preset = Some(ThemePreset::Custom);
        s.accent_preset = AccentPreset::Custom;
        s.accent_hue = 123.0;
        assert!(!seed_mixer_from_accent(&mut s, true));
        assert_eq!(s.accent_hue, 123.0);
    }

    #[test]
    fn default_and_customize_keep_the_stock_theme() {
        for dark in [true, false] {
            assert!(applied_preset_tokens(ThemePreset::Default, dark).is_none());
            assert!(applied_preset_tokens(ThemePreset::Custom, dark).is_none());
            assert!(preset_tokens(ThemePreset::Custom, dark).is_none());
        }
    }

    #[test]
    fn system_theme_follows_os_appearance() {
        use WindowAppearance::*;
        assert_eq!(theme_mode_for(AppTheme::System, Dark), ThemeMode::Dark);
        assert_eq!(
            theme_mode_for(AppTheme::System, VibrantDark),
            ThemeMode::Dark
        );
        assert_eq!(theme_mode_for(AppTheme::System, Light), ThemeMode::Light);
        assert_eq!(
            theme_mode_for(AppTheme::System, VibrantLight),
            ThemeMode::Light
        );
        for os in [Dark, Light] {
            assert_eq!(theme_mode_for(AppTheme::Dark, os), ThemeMode::Dark);
            assert_eq!(theme_mode_for(AppTheme::Light, os), ThemeMode::Light);
        }
    }

    #[test]
    fn accent_applies_only_under_customize() {
        let mut s = Settings {
            accent_preset: AccentPreset::Rose,
            ..Settings::default()
        };
        for preset in ThemePreset::ALL {
            s.theme_preset = Some(preset);
            assert_eq!(
                resolve_accent_color(&s, true).is_some(),
                preset == ThemePreset::Custom,
                "{preset:?}"
            );
        }
    }

    #[test]
    fn default_accent_is_none() {
        let s = Settings::default();
        assert!(resolve_accent_color(&s, true).is_none());
    }

    #[test]
    fn custom_accent_uses_hue() {
        let s = Settings {
            theme_preset: Some(ThemePreset::Custom),
            accent_preset: AccentPreset::Custom,
            accent_hue: 120.0,
            accent_saturation: 70.0,
            accent_lightness: 48.0,
            ..Settings::default()
        };
        let c = resolve_accent_color(&s, false).unwrap();
        assert!((c.h - 120.0 / 360.0).abs() < 0.02);
    }

    #[test]
    fn custom_accent_respects_lightness() {
        let mut s = Settings {
            theme_preset: Some(ThemePreset::Custom),
            accent_preset: AccentPreset::Custom,
            accent_hue: 200.0,
            accent_saturation: 80.0,
            accent_lightness: 30.0,
            ..Settings::default()
        };
        let dark = resolve_accent_color(&s, true).unwrap();
        s.accent_lightness = 70.0;
        let light = resolve_accent_color(&s, true).unwrap();
        assert!(light.l > dark.l);
    }

    #[test]
    fn transparency_slider_maps_with_floor() {
        assert!((effective_window_opacity_alpha(0) - 1.0).abs() < 0.001);
        assert!((effective_window_opacity_alpha(100) - 0.75).abs() < 0.001);
        let mid = effective_window_opacity_alpha(50);
        assert!(mid > 0.75 && mid < 1.0);
        assert!((mid - 0.875).abs() < 0.001);
    }

    #[test]
    fn vignette_scales_with_intensity() {
        assert!(!vignette_enabled(0));
        assert!(vignette_enabled(1));
        assert_eq!(vignette_edge_alpha(0), 0.0);
        assert!((vignette_edge_alpha(100) - 0.42).abs() < 0.001);
        assert!(vignette_edge_alpha(50) < vignette_edge_alpha(100));
    }

    #[test]
    fn noise_strength_ramps_with_slider() {
        assert!(!noise_enabled(0));
        assert!(noise_enabled(1));
        assert_eq!(noise_cache_key(0), 0);
        assert_eq!(noise_cache_key(3), 5);
        assert_eq!(noise_cache_key(100), 100);
        let s5 = noise_strength(5);
        let s50 = noise_strength(50);
        let s100 = noise_strength(100);
        assert!(s5 < s50 && s50 < s100, "s5={s5} s50={s50} s100={s100}");
        let old_25 = (0.25f32).powf(0.85) * 0.78;
        assert!((s100 - old_25).abs() < 0.02, "s100={s100} old_25={old_25}");
    }

    #[test]
    #[cfg(not(windows))]
    fn hyprland_window_background_is_opaque() {
        use gpui::WindowBackgroundAppearance;

        let opaque = resolve_window_background_appearance(50, true, true);
        assert!(matches!(opaque, WindowBackgroundAppearance::Opaque));

        let glassy = resolve_window_background_appearance(50, false, false);
        assert!(matches!(glassy, WindowBackgroundAppearance::Transparent));
    }

    /// Serialize tests that mutate the process-global `grain_cache()`.
    static GRAIN_CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn grain_texture_is_dense_not_stars() {
        let _guard = GRAIN_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let low = film_grain_image(10);
        let high = film_grain_image(100);
        assert!(low.frame_count() >= 1 && high.frame_count() >= 1);

        let mean_a = |img: &RenderImage| {
            let bytes = img.as_bytes(0).unwrap();
            let mut sum = 0u64;
            let mut n = 0u64;
            for px in bytes.chunks_exact(4) {
                sum += px[3] as u64;
                n += 1;
            }
            sum as f32 / n as f32
        };

        let a_low = mean_a(&low);
        let a_high = mean_a(&high);
        assert!(
            a_high > a_low * 1.8,
            "expected intensity baked into alpha: low={a_low} high={a_high}"
        );

        let bytes = high.as_bytes(0).unwrap();
        let flecks = bytes.chunks_exact(4).filter(|px| px[3] >= 4).count();
        let ratio = flecks as f32 / (bytes.len() / 4) as f32;
        assert!(
            ratio > 0.35,
            "expected dense grain coverage, fleck_ratio={ratio}"
        );
        assert_eq!(
            bytes.len(),
            (FILM_GRAIN_TILE_PX * FILM_GRAIN_TILE_PX * 4) as usize,
            "grain tile must stay compact ({FILM_GRAIN_TILE_PX}x{FILM_GRAIN_TILE_PX})"
        );
    }

    #[test]
    fn film_grain_cache_evicts_on_change_and_clear() {
        let _guard = GRAIN_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = clear_film_grain_cache();
        let (first, evicted0) = film_grain_image_with_eviction(20);
        assert!(evicted0.is_none());

        let (same, evicted_same) = film_grain_image_with_eviction(20);
        assert!(evicted_same.is_none());
        assert!(Arc::ptr_eq(&first, &same));

        let (second, evicted1) = film_grain_image_with_eviction(80);
        assert!(
            evicted1
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &first)),
            "changing intensity must return previous image for GPU atlas eviction"
        );

        let cleared = clear_film_grain_cache();
        assert!(
            cleared
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &second)),
            "clearing cache must return active image for GPU atlas eviction"
        );
        assert!(clear_film_grain_cache().is_none());
    }

    #[test]
    fn sidebar_brand_logo_is_downsampled_and_evicts_on_theme_switch() {
        let (dark, _) = sidebar_brand_logo(true).expect("dark logo decodes");
        let dark_size = dark.size(0);
        assert_eq!(dark_size.width.0 as u32, SIDEBAR_LOGO_PX);
        assert_eq!(dark_size.height.0 as u32, SIDEBAR_LOGO_PX);

        let (dark_again, evicted_same) = sidebar_brand_logo(true).expect("dark cache hit");
        assert!(evicted_same.is_none());
        assert!(Arc::ptr_eq(&dark, &dark_again));

        let (light, evicted_dark) = sidebar_brand_logo(false).expect("light logo decodes");
        let light_size = light.size(0);
        assert_eq!(light_size.width.0 as u32, SIDEBAR_LOGO_PX);
        assert_eq!(light_size.height.0 as u32, SIDEBAR_LOGO_PX);
        assert!(
            evicted_dark
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &dark)),
            "switching themes must evict previous logo for GPU atlas drop"
        );
    }

    // Extension popup accent sync (POPUP-SPEC.md §3): exact `accentColorLight` and `accentColorDark` per
    // preset and variant, from the `accent_text` column of PRESETS.md.
    const EXTENSION_ACCENTS: [(ThemePreset, &str, &str); 8] = [
        (ThemePreset::GraphiteAmber, "#e5a63b", "#8a5a00"),
        (ThemePreset::Harbor, "#3fc1ba", "#0a6c68"),
        (ThemePreset::Paper, "#8fa8ff", "#2f54d6"),
        (ThemePreset::Linen, "#d3a1d6", "#7b3f7e"),
        (ThemePreset::Moss, "#6ac059", "#296e1c"),
        // Copper's accent_text is the THEMES.md "Extension: full theme" fix
        // (pressed-row accent text 4.5:1), not the PRESETS.md value.
        (ThemePreset::Copper, "#e18b50", "#a44c17"),
        (ThemePreset::Cerise, "#ff77b4", "#b1086b"),
        (ThemePreset::Indigo, "#9b8bfc", "#41079d"),
    ];

    #[test]
    fn extension_dto_sends_both_named_preset_accents() {
        for (preset, dark_hex, light_hex) in EXTENSION_ACCENTS {
            for theme in [AppTheme::Dark, AppTheme::Light, AppTheme::System] {
                let s = Settings {
                    theme_preset: Some(preset),
                    theme,
                    ..Settings::default()
                };
                let dto = appearance_settings_dto(&s);
                assert_eq!(dto["accentColorDark"], dark_hex, "{preset:?} {theme:?}");
                assert_eq!(dto["accentColorLight"], light_hex, "{preset:?} {theme:?}");
                assert!(dto.get("accentColor").is_none(), "{preset:?} {dto}");
                // theme, both accents, both palettes.
                assert_eq!(dto.as_object().map(|o| o.len()), Some(5), "{dto}");
            }
        }
    }

    #[test]
    fn extension_accent_hex_is_the_accent_text_per_variant() {
        for (preset, dark_hex, light_hex) in EXTENSION_ACCENTS {
            let s = Settings {
                theme_preset: Some(preset),
                ..Settings::default()
            };
            assert_eq!(extension_accent_hex(&s, true).as_deref(), Some(dark_hex));
            assert_eq!(extension_accent_hex(&s, false).as_deref(), Some(light_hex));
        }
    }

    #[test]
    fn extension_dto_theme_value_follows_the_setting_and_never_the_accent() {
        let mut s = Settings {
            theme_preset: Some(ThemePreset::GraphiteAmber),
            ..Settings::default()
        };
        for (theme, want) in [
            (AppTheme::Light, "light"),
            (AppTheme::Dark, "dark"),
            (AppTheme::System, "system"),
        ] {
            s.theme = theme;
            let dto = appearance_settings_dto(&s);
            assert_eq!(dto["theme"], want);
            assert_eq!(dto["accentColorLight"], "#8a5a00");
            assert_eq!(dto["accentColorDark"], "#e5a63b");
        }
    }

    /// The palette each preset sends, per variant, equals
    /// apps/extension/scripts/fixtures/theme-palettes.json (generated from the
    /// THEMES.md mockup values; the extension tests read the same file).
    #[test]
    fn extension_palette_matches_the_shared_fixture() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../apps/extension/scripts/fixtures/theme-palettes.json"
        ))
        .unwrap();
        let named = [
            (ThemePreset::Default, "default"),
            (ThemePreset::GraphiteAmber, "graphite-amber"),
            (ThemePreset::Harbor, "harbor"),
            (ThemePreset::Paper, "paper"),
            (ThemePreset::Linen, "linen"),
            (ThemePreset::Moss, "moss"),
            (ThemePreset::Copper, "copper"),
            (ThemePreset::Cerise, "cerise"),
            (ThemePreset::Indigo, "indigo"),
        ];
        assert_eq!(fixture["themes"].as_object().map(|o| o.len()), Some(9));
        for (preset, name) in named {
            let s = Settings {
                theme_preset: Some(preset),
                ..Settings::default()
            };
            let dto = appearance_settings_dto(&s);
            for (dark, mode, key) in [
                (true, "dark", "paletteDark"),
                (false, "light", "paletteLight"),
            ] {
                let want = &fixture["themes"][name][mode]["palette"];
                assert_eq!(want.as_object().map(|o| o.len()), Some(16), "{name} {mode}");
                assert_eq!(
                    extension_palette(&s, dark).as_ref(),
                    Some(want),
                    "{name} {mode}"
                );
                assert_eq!(&dto[key], want, "{name} {mode}");
            }
        }
    }

    #[test]
    fn extension_palette_switch_colours_are_the_mockup_derivation() {
        let s = |preset| Settings {
            theme_preset: Some(preset),
            ..Settings::default()
        };
        // Copper dark: mix(#1A1410, #F3EAE3, 0.50) = #867F7A (134.5 -> 0x86 and 121.5 -> 0x7A: ties to even),
        // thumb = text. Copper light: mix(#FDFAF8, #241811, 0.55) = #867E79, thumb = surface.
        let dark = extension_palette(&s(ThemePreset::Copper), true).unwrap();
        assert_eq!(dark["offTrack"], "#867f7a");
        assert_eq!(dark["offThumb"], "#f3eae3");
        let light = extension_palette(&s(ThemePreset::Copper), false).unwrap();
        assert_eq!(light["offTrack"], "#867e79");
        assert_eq!(light["offThumb"], "#ffffff");
        // Half-away rounding would give 0x010203.
        assert_eq!(mix_hex_ties_even(0x000000, 0x010305, 0.5), 0x000202);
    }

    #[test]
    fn customize_sends_no_palette() {
        let s = Settings {
            theme_preset: Some(ThemePreset::Custom),
            accent_preset: AccentPreset::Rose,
            ..Settings::default()
        };
        assert_eq!(extension_palette(&s, true), None);
        assert_eq!(extension_palette(&s, false), None);
        let dto = appearance_settings_dto(&s);
        assert!(dto.get("paletteLight").is_none(), "{dto}");
        assert!(dto.get("paletteDark").is_none(), "{dto}");
    }

    #[test]
    fn extension_dto_omits_both_accents_for_the_default_preset() {
        let mut s = Settings {
            theme_preset: Some(ThemePreset::Default),
            ..Settings::default()
        };
        for theme in [AppTheme::Dark, AppTheme::Light, AppTheme::System] {
            s.theme = theme;
            assert_eq!(extension_accent_hex(&s, true), None);
            assert_eq!(extension_accent_hex(&s, false), None);
            let dto = appearance_settings_dto(&s);
            // theme and both palettes (Default's own tokens), no accents.
            assert_eq!(dto.as_object().map(|o| o.len()), Some(3), "{dto}");
            assert!(dto.get("paletteLight").is_some(), "{dto}");
            assert!(dto.get("paletteDark").is_some(), "{dto}");
            assert!(dto.get("accentColorLight").is_none(), "{dto}");
            assert!(dto.get("accentColorDark").is_none(), "{dto}");
        }
        // Customize with the Default accent has no accent to sync either.
        s.theme_preset = Some(ThemePreset::Custom);
        s.accent_preset = AccentPreset::Default;
        assert_eq!(
            appearance_settings_dto(&s).as_object().map(|o| o.len()),
            Some(1)
        );
    }

    #[test]
    fn extension_dto_sends_each_customize_swatch_hex() {
        // Exact hex per swatch and mode (400 dark / 600 light; Slate is gray 300 / 700).
        // The extension tests (popup-harness.mjs CUSTOMIZE_SWATCHES) pin the same table.
        let table = [
            (AccentPreset::Blue, "#60a5fa", "#2563eb"),
            (AccentPreset::Cyan, "#22d3ee", "#0891b2"),
            (AccentPreset::Emerald, "#34d399", "#059669"),
            (AccentPreset::Amber, "#fbbf24", "#d97706"),
            (AccentPreset::Rose, "#fb7185", "#e11d48"),
            (AccentPreset::Violet, "#a78bfa", "#7c3aed"),
            (AccentPreset::Orange, "#fb923c", "#ea580c"),
            (AccentPreset::Slate, "#d1d5db", "#374151"),
        ];
        for (accent_preset, dark_hex, light_hex) in table {
            let s = Settings {
                theme_preset: Some(ThemePreset::Custom),
                accent_preset,
                ..Settings::default()
            };
            let dto = appearance_settings_dto(&s);
            assert_eq!(dto["accentColorDark"], dark_hex, "{accent_preset:?}");
            assert_eq!(dto["accentColorLight"], light_hex, "{accent_preset:?}");
        }
    }

    #[test]
    fn extension_dto_sends_the_customize_accent_per_variant() {
        let s = Settings {
            theme_preset: Some(ThemePreset::Custom),
            accent_preset: AccentPreset::Emerald,
            ..Settings::default()
        };
        let dto = appearance_settings_dto(&s);
        assert_eq!(
            dto["accentColorDark"],
            hsla_to_hex(ColorName::Emerald.scale(400)).as_str()
        );
        assert_eq!(
            dto["accentColorLight"],
            hsla_to_hex(ColorName::Emerald.scale(600)).as_str()
        );
    }
}

/// CSS-friendly appearance DTO for the browser extension popup/options.
///
/// The extension resolves light/dark from its own `prefers-color-scheme`, which
/// can differ from the desktop's, so both text-safe accents are sent:
/// `accentColorLight` and `accentColorDark` (`#rrggbb`). Each key is omitted
/// when the active preset has no accent to sync (Default), so the popup keeps
/// its Default preset tokens. The old single `accentColor` key is no longer sent.
pub fn appearance_settings_dto(settings: &Settings) -> serde_json::Value {
    let theme = match settings.theme {
        AppTheme::Light => "light",
        AppTheme::Dark => "dark",
        AppTheme::System => "system",
    };
    let mut dto = serde_json::json!({ "theme": theme });
    if let Some(accent) = extension_accent_hex(settings, false) {
        dto["accentColorLight"] = serde_json::Value::String(accent);
    }
    if let Some(accent) = extension_accent_hex(settings, true) {
        dto["accentColorDark"] = serde_json::Value::String(accent);
    }
    if let Some(palette) = extension_palette(settings, false) {
        dto["paletteLight"] = palette;
    }
    if let Some(palette) = extension_palette(settings, true) {
        dto["paletteDark"] = palette;
    }
    dto
}

/// Theme the extension popup and options pages paint for one variant
/// (design/bold-themes/THEMES.md "Extension: full theme"): the preset tokens
/// the 19-token mapping reads, as lowercase `#rrggbb`, plus the two switch
/// colours the mockup derives. `None` for Customize, which has no fixed palette
/// (the extension keeps today's surfaces and takes the accent only).
pub fn extension_palette(settings: &Settings, is_dark: bool) -> Option<serde_json::Value> {
    let t = match settings.active_preset() {
        ThemePreset::Custom => return None,
        preset => preset_tokens(preset, is_dark)?,
    };
    let hex = |c: u32| serde_json::Value::String(format!("#{c:06x}"));
    // Switch OFF track: bg mixed toward text (0.50 dark, 0.55 light); OFF thumb:
    // text on dark, surface on light. Rounded like the mockup generator.
    let off_track = mix_hex_ties_even(t.bg, t.text, if is_dark { 0.50 } else { 0.55 });
    let off_thumb = if is_dark { t.text } else { t.surface };
    Some(serde_json::json!({
        "bg": hex(t.bg),
        "side": hex(t.side),
        "surface": hex(t.surface),
        "border": hex(t.border),
        "text": hex(t.text),
        "muted": hex(t.muted),
        "accentText": hex(t.accent_text),
        "btnfg": hex(t.btnfg),
        "ok": hex(t.ok),
        "warn": hex(t.warn),
        "err": hex(t.err),
        "hover": hex(t.hover),
        "rowsel": hex(t.rowsel),
        "navsel": hex(t.navsel),
        "offTrack": hex(off_track),
        "offThumb": hex(off_thumb),
    }))
}

/// `a` mixed `t` of the way toward `b` per channel, rounded half to even (the
/// mockup generator's Python `round`), so the extension's derived switch
/// colours equal the mockup values exactly.
fn mix_hex_ties_even(a: u32, b: u32, t: f64) -> u32 {
    let m = |shift: u32| {
        let (x, y) = (
            f64::from((a >> shift) & 0xFF),
            f64::from((b >> shift) & 0xFF),
        );
        ((x * (1.0 - t) + y * t).round_ties_even() as u32) & 0xFF
    };
    (m(16) << 16) | (m(8) << 8) | m(0)
}

/// Accent the extension popup takes from the desktop, as `#rrggbb`:
/// - named presets: the preset's `accent_text` for the variant (the popup draws
///   this accent as text, so it uses the text-safe role),
/// - Customize: the chosen accent, or `None` when its accent is Default,
/// - Default: `None`.
pub fn extension_accent_hex(settings: &Settings, is_dark: bool) -> Option<String> {
    match settings.active_preset() {
        ThemePreset::Default => None,
        ThemePreset::Custom => resolve_accent_color(settings, is_dark).map(hsla_to_hex),
        preset => preset_tokens(preset, is_dark).map(|t| format!("#{:06x}", t.accent_text)),
    }
}

/// Resolve the active accent to `#RRGGBB` when a non-Default preset is chosen.
pub fn resolved_accent_hex(settings: &Settings, is_dark: bool) -> Option<String> {
    resolve_accent_color(settings, is_dark).map(hsla_to_hex)
}

fn hsla_rgb(color: Hsla) -> u32 {
    u32::from_str_radix(hsla_to_hex(color).trim_start_matches('#'), 16).unwrap_or(0)
}

pub(crate) fn hsla_to_hex(color: Hsla) -> String {
    // gpui Hsla: h in 0..1 turns, s/l in 0..1
    let h = color.h * 360.0;
    let s = color.s;
    let l = color.l;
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
    let r = ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

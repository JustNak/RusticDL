import type { AppearanceSettings, AppearanceTheme, ExtensionPalette } from '@rusticdl/protocol';

import {
  desktopAccentColor,
  guardedOptionsAccent,
  guardedPopupAccent,
  OPTIONS_FALLBACK_ACCENT,
  readableForegroundForHex,
} from './accentGuard';
import { clearPalette, normalizePalette, paintPalette } from './themePalette';

export {
  accentIsSafe,
  contrastRatio,
  desktopAccentColor,
  guardedOptionsAccent,
  guardedPopupAccent,
  OPTIONS_ACCENT_BACKDROPS,
  OPTIONS_FALLBACK_ACCENT,
  POPUP_ACCENT_BACKDROPS,
  readableForegroundForHex,
} from './accentGuard';

/** Options page accent when the desktop sends none (Default) or it fails the guard. Blue 400, as on master. */
export const DEFAULT_ACCENT_COLOR = OPTIONS_FALLBACK_ACCENT;
/** localStorage key for FOUC-free paint in popup/options pages. */
export const APPEARANCE_CACHE_KEY = 'rusticdl-appearance';
/** browser.storage.local key — cached desktop appearance for the extension. */
export const APPEARANCE_STORAGE_KEY = 'appearance-settings';

/**
 * Popup tokens the desktop accent feeds (POPUP-SPEC.md §3). With no valid
 * desktop accent they are removed, so the Default preset values in theme.css apply.
 */
export const POPUP_ACCENT_TOKENS = [
  '--popup-accent',
  '--popup-accent-text',
  '--popup-focus-ring',
  '--popup-accent-contrast',
] as const;

/** Never connected: light theme and no desktop accent. */
export const DEFAULT_APPEARANCE_SETTINGS: AppearanceSettings = {
  theme: 'light',
};

/** Desktop accent, or the options page fallback `DEFAULT_ACCENT_COLOR`. */
export function normalizeAccentColor(rawColor: string | undefined): string {
  return desktopAccentColor(rawColor) ?? DEFAULT_ACCENT_COLOR;
}

/**
 * Keep `theme`, the two per-variant accents and the two per-variant palettes
 * (a palette with any missing or invalid value is dropped whole). The old single
 * `accentColor` (an old desktop sends Blue 400 for every preset, 2.54:1 on the
 * light popup) is dropped, so it can never reach a popup token.
 */
export function normalizeAppearanceSettings(
  settings?: Partial<AppearanceSettings> | null,
): AppearanceSettings {
  const normalized: AppearanceSettings = { theme: normalizeTheme(settings?.theme) };
  const light = desktopAccentColor(settings?.accentColorLight);
  const dark = desktopAccentColor(settings?.accentColorDark);
  if (light) normalized.accentColorLight = light;
  if (dark) normalized.accentColorDark = dark;
  const paletteLight = normalizePalette(settings?.paletteLight);
  const paletteDark = normalizePalette(settings?.paletteDark);
  if (paletteLight) normalized.paletteLight = paletteLight;
  if (paletteDark) normalized.paletteDark = paletteDark;
  return normalized;
}

/** The desktop accent for the mode the page is actually painting, if any. */
export function accentForMode(settings: AppearanceSettings, dark: boolean): string | undefined {
  return dark ? settings.accentColorDark : settings.accentColorLight;
}

/** The desktop palette for the mode the page is actually painting, if any. */
export function paletteForMode(settings: AppearanceSettings, dark: boolean): ExtensionPalette | undefined {
  return dark ? settings.paletteDark : settings.paletteLight;
}

/** Connection states in which the desktop app is not running or not reachable (the popup's offline phrases). */
const OFFLINE_CONNECTIONS: ReadonlySet<string> = new Set(['host_missing', 'app_missing', 'app_unreachable']);

/**
 * The settings a page paints for its connection: while the desktop app is
 * offline the palettes are dropped (today's look, accent kept as today).
 * `connected`, `checking`, `error` (the app answered, a request failed) and an
 * unknown connection keep the last known theme.
 */
export function appearanceForConnection(
  settings: Partial<AppearanceSettings> | undefined,
  connection: string | undefined,
): AppearanceSettings {
  const normalized = normalizeAppearanceSettings(settings);
  if (connection === undefined || !OFFLINE_CONNECTIONS.has(connection)) return normalized;
  delete normalized.paletteLight;
  delete normalized.paletteDark;
  return normalized;
}

function normalizeTheme(theme: AppearanceTheme | undefined): AppearanceTheme {
  return theme === 'light' || theme === 'dark' || theme === 'system'
    ? theme
    : DEFAULT_APPEARANCE_SETTINGS.theme;
}

/** Persist a FOUC cache so the next open paints with the last theme immediately. */
export function cacheAppearanceLocally(settings: AppearanceSettings): void {
  try {
    window.localStorage?.setItem(APPEARANCE_CACHE_KEY, JSON.stringify(settings));
  } catch {
    // ignore quota / private mode
  }
}

export function readCachedAppearance(): AppearanceSettings {
  try {
    const raw = window.localStorage?.getItem(APPEARANCE_CACHE_KEY);
    if (!raw) return { ...DEFAULT_APPEARANCE_SETTINGS };
    return normalizeAppearanceSettings(JSON.parse(raw) as Partial<AppearanceSettings>);
  } catch {
    return { ...DEFAULT_APPEARANCE_SETTINGS };
  }
}

let lastApplied: AppearanceSettings | undefined;

export function applyExtensionAppearance(settings: Partial<AppearanceSettings> | undefined): void {
  const root = document.documentElement;
  const normalized = normalizeAppearanceSettings(settings);
  lastApplied = normalized;
  const systemPrefersDark =
    typeof window !== 'undefined'
    && typeof window.matchMedia === 'function'
    && window.matchMedia('(prefers-color-scheme: dark)').matches;
  const dark = normalized.theme === 'dark' || (normalized.theme === 'system' && systemPrefersDark);
  const desktopAccent = accentForMode(normalized, dark);
  // Options page: the desktop accent if it passes the shared guard for this mode, else the Options Default.
  const accent = guardedOptionsAccent(desktopAccent, dark);
  const foreground = readableForegroundForHex(accent);

  root.classList.toggle('light', normalized.theme === 'light');
  root.classList.toggle('dark', dark);
  root.classList.remove('oled-dark');
  clearPalette(root);
  root.style.setProperty('--color-primary', accent);
  root.style.setProperty('--color-ring', accent);
  root.style.setProperty('--color-primary-foreground', foreground);
  root.style.setProperty(
    '--color-primary-soft',
    `color-mix(in oklch, ${accent} 20%, var(--color-background))`,
  );
  root.style.setProperty(
    '--color-accent',
    `color-mix(in oklch, ${accent} 20%, var(--color-background))`,
  );
  root.style.setProperty('--color-accent-foreground', accent);
  root.style.setProperty(
    '--color-selected',
    `color-mix(in oklch, ${accent} 24%, var(--color-background))`,
  );
  applyPopupAccent(root, desktopAccent, dark);
  // Full theme over the accent-only values, when the desktop sent a palette that passes the guard.
  paintPalette(root, paletteForMode(normalized, dark));

  cacheAppearanceLocally(normalized);
}

/**
 * Feed the desktop accent into the four popup accent tokens, or clear them
 * (no accent, or one that fails the shared guard for this mode).
 */
export function applyPopupAccent(
  root: HTMLElement,
  accentColor: string | undefined,
  dark: boolean,
): void {
  const accent = guardedPopupAccent(accentColor, dark);
  if (!accent) {
    for (const token of POPUP_ACCENT_TOKENS) root.style.removeProperty(token);
    return;
  }
  root.style.setProperty('--popup-accent', accent);
  root.style.setProperty('--popup-accent-text', accent);
  root.style.setProperty('--popup-focus-ring', accent);
  root.style.setProperty('--popup-accent-contrast', readableForegroundForHex(accent));
}

const DARK_SCHEME_QUERY = '(prefers-color-scheme: dark)';

/**
 * Re-apply the appearance when the browser's light/dark mode flips while the
 * page is open (theme `system`), so the accent variant follows the mode.
 */
export function watchColorScheme(): void {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
  window.matchMedia(DARK_SCHEME_QUERY).addEventListener('change', () => {
    if (lastApplied) applyExtensionAppearance(lastApplied);
  });
}

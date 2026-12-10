import type { AppearanceSettings, AppearanceTheme } from '@rusticdl/protocol';

/** Options page accent when the desktop sends none (Default preset). Same Blue 400 as master. */
export const DEFAULT_ACCENT_COLOR = '#60a5fa';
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

/** A valid desktop accent as lowercase `#rrggbb`, or `undefined` when none or invalid. */
export function desktopAccentColor(rawColor: unknown): string | undefined {
  const color = typeof rawColor === 'string' ? rawColor.trim() : '';
  return /^#[0-9a-f]{6}$/i.test(color) ? color.toLowerCase() : undefined;
}

/** Desktop accent, or the options page fallback `DEFAULT_ACCENT_COLOR`. */
export function normalizeAccentColor(rawColor: string | undefined): string {
  return desktopAccentColor(rawColor) ?? DEFAULT_ACCENT_COLOR;
}

/**
 * Keep `theme` and the two per-variant accents. The old single `accentColor`
 * (an old desktop sends Blue 400 for every preset, 2.54:1 on the light popup)
 * is dropped, so it can never reach a popup token.
 */
export function normalizeAppearanceSettings(
  settings?: Partial<AppearanceSettings> | null,
): AppearanceSettings {
  const normalized: AppearanceSettings = { theme: normalizeTheme(settings?.theme) };
  const light = desktopAccentColor(settings?.accentColorLight);
  const dark = desktopAccentColor(settings?.accentColorDark);
  if (light) normalized.accentColorLight = light;
  if (dark) normalized.accentColorDark = dark;
  return normalized;
}

/** The desktop accent for the mode the page is actually painting, if any. */
export function accentForMode(settings: AppearanceSettings, dark: boolean): string | undefined {
  return dark ? settings.accentColorDark : settings.accentColorLight;
}

/**
 * Default popup surface and row-hover fill per mode (POPUP-SPEC.md §3, the Default
 * token values). A desktop accent is drawn as text and icons on both, so it must
 * clear 4.5:1 against both. `test-popup.mjs` keeps these equal to theme.css.
 */
export const POPUP_ACCENT_BACKDROPS = {
  light: { surface: '#ffffff', hover: '#eaeaea' },
  dark: { surface: '#0a0a0a', hover: '#262626' },
} as const;

function relativeLuminance(hex: string): number {
  const channel = (offset: number) => {
    const value = Number.parseInt(hex.slice(offset, offset + 2), 16) / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
}

/** WCAG contrast ratio of two `#rrggbb` colours. */
export function contrastRatio(a: string, b: string): number {
  const [x, y] = [relativeLuminance(a), relativeLuminance(b)];
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

/**
 * True when a desktop accent is safe as popup accent text/icons for the mode:
 * at least 4.5:1 on the surface and on the hover fill, and at least 3:1 for the
 * switch thumb on the accent track. The colour is never adjusted; an unsafe
 * accent is dropped so the Default monochrome tokens apply for that mode.
 */
export function popupAccentIsSafe(accentColor: string | undefined, dark: boolean): boolean {
  const accent = desktopAccentColor(accentColor);
  if (!accent) return false;
  const { surface, hover } = POPUP_ACCENT_BACKDROPS[dark ? 'dark' : 'light'];
  return (
    contrastRatio(accent, surface) >= 4.5
    && contrastRatio(accent, hover) >= 4.5
    && contrastRatio(readableForegroundForHex(accent), accent) >= 3
  );
}

export function readableForegroundForHex(hex: string): string {
  const normalized = normalizeAccentColor(hex);
  const red = Number.parseInt(normalized.slice(1, 3), 16);
  const green = Number.parseInt(normalized.slice(3, 5), 16);
  const blue = Number.parseInt(normalized.slice(5, 7), 16);
  const luminance = (0.2126 * red + 0.7152 * green + 0.0722 * blue) / 255;
  return luminance > 0.58 ? '#0a0f14' : '#ffffff';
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
  const accent = normalizeAccentColor(desktopAccent);
  const foreground = readableForegroundForHex(accent);

  root.classList.toggle('light', normalized.theme === 'light');
  root.classList.toggle('dark', dark);
  root.classList.remove('oled-dark');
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

  cacheAppearanceLocally(normalized);
}

/**
 * Feed the desktop accent into the four popup accent tokens, or clear them
 * (no accent, or one that fails `popupAccentIsSafe` for this mode).
 */
export function applyPopupAccent(
  root: HTMLElement,
  accentColor: string | undefined,
  dark: boolean,
): void {
  const accent = desktopAccentColor(accentColor);
  if (!accent || !popupAccentIsSafe(accent, dark)) {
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

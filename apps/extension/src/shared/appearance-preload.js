/**
 * Synchronous FOUC guard for popup/options pages.
 * Reads the same localStorage key written by applyExtensionAppearance().
 * The build bundles this file with `accentGuard.ts` (the one shared accent rule) and
 * `themePalette.ts` (the full-theme mapping) into a classic script.
 * Cache is last-known desktop appearance (no network / native messaging here).
 */
import {
  desktopAccentColor,
  guardedOptionsAccent,
  guardedPopupAccent,
  readableForegroundForHex,
} from './accentGuard';
import { normalizePalette, paintPalette } from './themePalette';

(function () {
  const CACHE_KEY = 'rusticdl-appearance';
  // Never connected: light theme and no desktop accent (popup keeps Default preset tokens).
  const DEFAULT_APPEARANCE = { theme: 'light' };
  const root = document.documentElement;

  function normalizeTheme(theme) {
    return theme === 'light' || theme === 'dark' || theme === 'system'
      ? theme
      : DEFAULT_APPEARANCE.theme;
  }

  function normalizeAppearance(settings) {
    return {
      theme: normalizeTheme(settings && settings.theme),
      accentColorLight: desktopAccentColor(settings && settings.accentColorLight),
      accentColorDark: desktopAccentColor(settings && settings.accentColorDark),
      paletteLight: normalizePalette(settings && settings.paletteLight),
      paletteDark: normalizePalette(settings && settings.paletteDark),
    };
  }

  function cachedAppearance() {
    try {
      return normalizeAppearance(JSON.parse(localStorage.getItem(CACHE_KEY) || 'null'));
    } catch {
      return DEFAULT_APPEARANCE;
    }
  }

  function systemPrefersDark() {
    return typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: dark)').matches;
  }

  const settings = cachedAppearance();
  const dark =
    settings.theme === 'dark'
    || (settings.theme === 'system' && systemPrefersDark());
  // Accent for the mode this page paints (the old single accentColor is ignored).
  const desktopAccent = dark ? settings.accentColorDark : settings.accentColorLight;
  const accent = guardedOptionsAccent(desktopAccent, dark);

  root.classList.toggle('light', settings.theme === 'light');
  root.classList.toggle('dark', dark);
  root.classList.remove('oled-dark');
  root.style.setProperty('--color-primary', accent);
  root.style.setProperty('--color-ring', accent);
  root.style.setProperty('--color-primary-foreground', readableForegroundForHex(accent));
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

  // Popup accent tokens (POPUP-SPEC.md §3): desktop accent or Default preset values.
  const popupAccent = guardedPopupAccent(desktopAccent, dark);
  if (popupAccent) {
    root.style.setProperty('--popup-accent', popupAccent);
    root.style.setProperty('--popup-accent-text', popupAccent);
    root.style.setProperty('--popup-focus-ring', popupAccent);
    root.style.setProperty('--popup-accent-contrast', readableForegroundForHex(popupAccent));
  } else {
    root.style.removeProperty('--popup-accent');
    root.style.removeProperty('--popup-accent-text');
    root.style.removeProperty('--popup-focus-ring');
    root.style.removeProperty('--popup-accent-contrast');
  }

  // Full theme over the accent-only values (the cache holds what the page last painted).
  paintPalette(root, dark ? settings.paletteDark : settings.paletteLight);
})();

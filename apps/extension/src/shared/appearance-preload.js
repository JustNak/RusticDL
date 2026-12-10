/**
 * Synchronous FOUC guard for popup/options pages.
 * Reads the same localStorage key written by applyExtensionAppearance().
 * Cache is last-known desktop appearance (no network / native messaging here).
 */
(function () {
  const CACHE_KEY = 'rusticdl-appearance';
  const DEFAULT_ACCENT_COLOR = '#60a5fa';
  // Never connected: light theme and no desktop accent (popup keeps Default preset tokens).
  const DEFAULT_APPEARANCE = { theme: 'light' };
  const root = document.documentElement;

  function desktopAccentColor(rawColor) {
    const color = typeof rawColor === 'string' ? rawColor.trim() : '';
    return /^#[0-9a-f]{6}$/i.test(color) ? color.toLowerCase() : undefined;
  }

  function normalizeAccentColor(rawColor) {
    return desktopAccentColor(rawColor) || DEFAULT_ACCENT_COLOR;
  }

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

  function readableForegroundForHex(hex) {
    const normalized = normalizeAccentColor(hex);
    const red = Number.parseInt(normalized.slice(1, 3), 16);
    const green = Number.parseInt(normalized.slice(3, 5), 16);
    const blue = Number.parseInt(normalized.slice(5, 7), 16);
    const luminance = (0.2126 * red + 0.7152 * green + 0.0722 * blue) / 255;
    return luminance > 0.58 ? '#0a0f14' : '#ffffff';
  }

  // Same rule as popupAccentIsSafe() in appearance.ts (Default popup surface and hover per mode).
  const BACKDROPS = {
    light: { surface: '#ffffff', hover: '#eaeaea' },
    dark: { surface: '#0a0a0a', hover: '#262626' },
  };

  function relativeLuminance(hex) {
    function channel(offset) {
      const value = Number.parseInt(hex.slice(offset, offset + 2), 16) / 255;
      return value <= 0.04045 ? value / 12.92 : Math.pow((value + 0.055) / 1.055, 2.4);
    }
    return 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
  }

  function contrastRatio(a, b) {
    const x = relativeLuminance(a);
    const y = relativeLuminance(b);
    return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
  }

  function popupAccentIsSafe(accent, isDark) {
    if (!accent) return false;
    const backdrop = BACKDROPS[isDark ? 'dark' : 'light'];
    return (
      contrastRatio(accent, backdrop.surface) >= 4.5
      && contrastRatio(accent, backdrop.hover) >= 4.5
      && contrastRatio(readableForegroundForHex(accent), accent) >= 3
    );
  }

  const settings = cachedAppearance();
  const dark =
    settings.theme === 'dark'
    || (settings.theme === 'system' && systemPrefersDark());
  // Accent for the mode this page paints (the old single accentColor is ignored).
  const desktopAccent = dark ? settings.accentColorDark : settings.accentColorLight;
  const accent = normalizeAccentColor(desktopAccent);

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
  const popupAccent = desktopAccent;
  if (popupAccent && popupAccentIsSafe(popupAccent, dark)) {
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
})();

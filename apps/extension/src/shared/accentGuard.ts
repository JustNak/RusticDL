/**
 * The one accent contrast rule, shared by the popup, the Options page and
 * `appearance-preload.js` (the build bundles this file into the preload, so
 * nothing is copied).
 *
 * A desktop accent is drawn as text and icons, so for the mode a page paints it
 * must be at least 4.5:1 against every backdrop it sits on (the page surface,
 * and the row hover fill). The foreground drawn on the accent must also clear a
 * minimum: 3:1 for the popup's switch thumb (non-text), 4.5:1 for the Options
 * page, where the same foreground is the "Save settings" label (text).
 * The colour is never adjusted: a failing accent is dropped and the page uses
 * its own fallback for that mode.
 */

/** Options page accent when the desktop sends none (Default) or the accent fails the guard. Blue 400, as on master. */
export const OPTIONS_FALLBACK_ACCENT = '#60a5fa';

export const TEXT_CONTRAST_MIN = 4.5;
export const THUMB_CONTRAST_MIN = 3;
/** The Options primary button label is text: the foreground on the accent needs the text minimum there. */
export const LABEL_CONTRAST_MIN = TEXT_CONTRAST_MIN;

export type Mode = 'light' | 'dark';

/** Default popup surface and row hover fill (POPUP-SPEC.md §3). `test-popup.mjs` pins them to theme.css. */
export const POPUP_ACCENT_BACKDROPS: Record<Mode, readonly string[]> = {
  light: ['#ffffff', '#eaeaea'],
  dark: ['#0a0a0a', '#262626'],
};

/**
 * Options page backdrops: the page surface (`--color-surface`), the panel
 * (`--color-card`) and the row hover fill (`--color-row-hover`). The browser
 * test pins them to the computed colours of the real page.
 */
export const OPTIONS_ACCENT_BACKDROPS: Record<Mode, readonly string[]> = {
  light: ['#f4f4f5', '#ffffff', '#f4f4f5'],
  dark: ['#0d0d0f', '#0f0f12', '#1d1d20'],
};

/** A valid desktop accent as lowercase `#rrggbb`, or `undefined` when none or invalid. */
export function desktopAccentColor(rawColor: unknown): string | undefined {
  const color = typeof rawColor === 'string' ? rawColor.trim() : '';
  return /^#[0-9a-f]{6}$/i.test(color) ? color.toLowerCase() : undefined;
}

/** `#0a0f14` or `#ffffff`, whichever reads on the accent. Invalid input reads on the Options fallback. */
export function readableForegroundForHex(hex: string): string {
  const normalized = desktopAccentColor(hex) ?? OPTIONS_FALLBACK_ACCENT;
  const red = Number.parseInt(normalized.slice(1, 3), 16);
  const green = Number.parseInt(normalized.slice(3, 5), 16);
  const blue = Number.parseInt(normalized.slice(5, 7), 16);
  const luminance = (0.2126 * red + 0.7152 * green + 0.0722 * blue) / 255;
  return luminance > 0.58 ? '#0a0f14' : '#ffffff';
}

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
 * True when `accent` clears the text minimum on every backdrop and `foregroundMin`
 * between the accent and the foreground drawn on it.
 */
export function accentIsSafe(
  accentColor: string | undefined,
  backdrops: readonly string[],
  foregroundMin: number,
): boolean {
  const accent = desktopAccentColor(accentColor);
  if (!accent) return false;
  return (
    backdrops.every((backdrop) => contrastRatio(accent, backdrop) >= TEXT_CONTRAST_MIN)
    && contrastRatio(readableForegroundForHex(accent), accent) >= foregroundMin
  );
}

/** Popup: the accent if it passes for the mode, else `undefined` (Default monochrome tokens). */
export function guardedPopupAccent(accent: string | undefined, dark: boolean): string | undefined {
  const valid = desktopAccentColor(accent);
  return valid && accentIsSafe(valid, POPUP_ACCENT_BACKDROPS[dark ? 'dark' : 'light'], THUMB_CONTRAST_MIN) ? valid : undefined;
}

/** Options page: the accent if it passes for the mode, else exactly the Options Default `#60a5fa`. */
export function guardedOptionsAccent(accent: string | undefined, dark: boolean): string {
  const valid = desktopAccentColor(accent);
  return valid && accentIsSafe(valid, OPTIONS_ACCENT_BACKDROPS[dark ? 'dark' : 'light'], LABEL_CONTRAST_MIN)
    ? valid
    : OPTIONS_FALLBACK_ACCENT;
}

/** The palette fields the full-theme guard reads (a subset of `ExtensionPalette`). */
export interface PaletteAccentInputs {
  accentText: string;
  bg: string;
  surface: string;
  hover: string;
  rowsel: string;
  btnfg: string;
}

/**
 * Full theme (THEMES.md "Extension: full theme"): the accent is drawn as text on
 * the theme's own backdrops, not the fixed neutrals above, so it must clear
 * 4.5:1 on the page (`bg`), the raised surface and card (`surface`), the hover
 * fill (`hover`) and the pressed row (`rowsel`). The popup switch thumb
 * (`btnfg`) needs 3:1 on it and the Options label (readable foreground) 4.5:1.
 */
export function paletteAccentIsSafe(palette: PaletteAccentInputs): boolean {
  const accent = desktopAccentColor(palette.accentText);
  if (!accent) return false;
  return (
    [palette.bg, palette.surface, palette.hover, palette.rowsel].every(
      (backdrop) => contrastRatio(accent, backdrop) >= TEXT_CONTRAST_MIN,
    )
    && contrastRatio(palette.btnfg, accent) >= THUMB_CONTRAST_MIN
    && contrastRatio(readableForegroundForHex(accent), accent) >= LABEL_CONTRAST_MIN
  );
}

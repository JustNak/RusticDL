/**
 * The desktop theme on the popup and Options page (design/bold-themes/THEMES.md
 * "Extension: full theme"). The desktop sends one palette per variant; this file
 * maps it onto the theme.css variables. Bundled into `appearance-preload.js` too.
 */
import type { ExtensionPalette } from '@rusticdl/protocol';

import { desktopAccentColor, paletteAccentIsSafe, readableForegroundForHex } from './accentGuard';

export const PALETTE_KEYS = [
  'bg',
  'side',
  'surface',
  'border',
  'text',
  'muted',
  'accentText',
  'btnfg',
  'ok',
  'warn',
  'err',
  'hover',
  'rowsel',
  'navsel',
  'offTrack',
  'offThumb',
] as const satisfies readonly (keyof ExtensionPalette)[];

/** CSS variable → palette value, row for row the THEMES.md mapping table. */
const MAPPING: readonly (readonly [string, (p: ExtensionPalette) => string])[] = [
  ['--popup-surface', (p) => p.bg],
  ['--popup-surface-raised', (p) => p.surface],
  ['--popup-text', (p) => p.text],
  ['--popup-icon', (p) => p.muted],
  ['--popup-border', (p) => p.border],
  ['--popup-accent', (p) => p.accentText],
  ['--popup-accent-text', (p) => p.accentText],
  ['--popup-accent-contrast', (p) => p.btnfg],
  ['--popup-success', (p) => p.ok],
  ['--popup-danger', (p) => p.err],
  ['--popup-hover', (p) => p.hover],
  ['--popup-pressed', (p) => p.rowsel],
  ['--popup-switch-off', (p) => p.offTrack],
  ['--popup-switch-thumb-off', (p) => p.offThumb],
  ['--popup-tooltip-bg', (p) => p.text],
  ['--popup-tooltip-text', (p) => p.bg],
  ['--popup-focus-ring', (p) => p.accentText],
  ['--color-background', (p) => p.bg],
  ['--color-foreground', (p) => p.text],
  ['--color-surface', (p) => p.surface],
  ['--color-sidebar', (p) => p.side],
  ['--color-command', (p) => p.surface],
  ['--color-header', (p) => p.side],
  ['--color-muted', (p) => p.hover],
  ['--color-muted-foreground', (p) => p.muted],
  ['--color-card', (p) => p.surface],
  ['--color-border', (p) => p.border],
  ['--color-input', (p) => p.border],
  ['--color-row-hover', (p) => p.hover],
  ['--color-selected', (p) => p.rowsel],
  ['--color-primary', (p) => p.accentText],
  ['--color-primary-foreground', (p) => readableForegroundForHex(p.accentText)],
  ['--color-primary-soft', (p) => p.navsel],
  ['--color-accent', (p) => p.navsel],
  ['--color-accent-foreground', (p) => p.accentText],
  ['--color-destructive', (p) => p.err],
  ['--color-success', (p) => p.ok],
  ['--color-warning', (p) => p.warn],
  ['--color-ring', (p) => p.accentText],
  // Options focus ring at full strength: the 70% ring falls under 3:1 on the themed header and chips
  // (checker M2). Not a THEMES.md row; theme.css keeps the 70% ring when no palette is painted.
  ['--color-focus-ring', (p) => p.accentText],
  ['--color-title-bar', (p) => p.side],
  ['--color-title-bar-border', (p) => p.border],
];

/** Every variable a palette sets; all are cleared when the page falls back to today's look. */
export const PALETTE_CSS_VARIABLES: readonly string[] = MAPPING.map(([name]) => name);

/** A complete palette with every value as lowercase `#rrggbb`, else `undefined`. */
export function normalizePalette(raw: unknown): ExtensionPalette | undefined {
  if (!raw || typeof raw !== 'object') return undefined;
  const source = raw as Record<string, unknown>;
  const palette = {} as ExtensionPalette;
  for (const key of PALETTE_KEYS) {
    const hex = desktopAccentColor(source[key]);
    if (!hex) return undefined;
    palette[key] = hex;
  }
  return palette;
}

/** The mapped variables for a palette, in mapping order. */
export function paletteCssVariables(palette: ExtensionPalette): [string, string][] {
  return MAPPING.map(([name, value]) => [name, value(palette)]);
}

/** Remove every palette variable, so theme.css and the accent-only path (today's look) apply. */
export function clearPalette(root: HTMLElement): void {
  for (const name of PALETTE_CSS_VARIABLES) root.style.removeProperty(name);
}

/**
 * Paint `palette` over whatever the accent-only path set, if its accent passes
 * the guard on the theme's own backdrops. Returns whether it was painted; when
 * not, the caller's earlier `clearPalette` leaves today's look.
 */
export function paintPalette(root: HTMLElement, palette: ExtensionPalette | undefined): boolean {
  if (!palette || !paletteAccentIsSafe(palette)) return false;
  for (const [name, value] of paletteCssVariables(palette)) root.style.setProperty(name, value);
  return true;
}

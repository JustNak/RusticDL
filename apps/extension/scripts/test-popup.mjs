/**
 * Popup direction 2 (design/polish-2026-12-10/POPUP-SPEC.md) regressions.
 * Run: node ./scripts/test-popup.mjs
 */
import * as esbuild from 'esbuild';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const tmp = mkdtempSync(join(tmpdir(), 'rusticdl-popup-'));
const require = createRequire(import.meta.url);
const read = (rel) => readFileSync(join(root, rel), 'utf8');

async function load(entry) {
  const outfile = join(tmp, `${entry.replace(/[\\/]/g, '_')}.cjs`);
  await esbuild.build({
    entryPoints: [join(root, entry)],
    bundle: true,
    platform: 'node',
    format: 'cjs',
    outfile,
    logLevel: 'silent',
  });
  return require(outfile);
}

let passed = 0;
function test(name, fn) {
  fn();
  passed += 1;
  console.log(`ok - ${name}`);
}

try {
  const view = await load('src/popup/view.ts');
  const appearance = await load('src/shared/appearance.ts');
  const css = read('src/shared/theme.css');
  const html = read('src/popup/index.html');

  const CONNECTIONS = ['connected', 'checking', 'host_missing', 'app_missing', 'app_unreachable', 'error'];
  const WORD = {
    connected: 'Connected',
    checking: '',
    host_missing: 'Offline',
    app_missing: 'Offline',
    app_unreachable: 'Unreachable',
    error: 'Error',
  };
  const DOT = {
    connected: 'success',
    checking: 'muted',
    host_missing: 'danger',
    app_missing: 'danger',
    app_unreachable: 'danger',
    error: 'danger',
  };
  const OPEN = new Set(['host_missing', 'app_missing', 'app_unreachable']);

  test('§5a header word and dot follow connection; Error only for error or connected+lastError (Atlas 2026-12-10)', () => {
    for (const c of CONNECTIONS) {
      assert.equal(view.headerWord(c, false), WORD[c], c);
      assert.equal(view.headerDot(c, false), DOT[c], c);
      const withError = c === 'connected' ? 'Error' : WORD[c];
      assert.equal(view.headerWord(c, true), withError, `${c} + lastError`);
      assert.equal(view.headerDot(c, true), c === 'connected' ? 'danger' : DOT[c], `${c} + lastError dot`);
    }
  });

  test('THEMES.md polish P1: Connected draws the dot alone (tooltip Connected); failure words stay', () => {
    for (const c of CONNECTIONS) {
      for (const hasError of [false, true]) {
        const word = view.headerWord(c, hasError);
        const healthy = word === 'Connected';
        assert.equal(view.visibleHeaderWord(c, hasError), healthy ? '' : word, `${c} + ${hasError} word`);
        assert.equal(view.headerDotTitle(c, hasError), healthy ? 'Connected' : '', `${c} + ${hasError} dot title`);
      }
    }
    assert.equal(view.visibleHeaderWord('connected', false), '');
    assert.equal(view.headerDotTitle('connected', false), 'Connected');
    assert.equal(view.visibleHeaderWord('connected', true), 'Error');
    assert.equal(view.visibleHeaderWord('app_unreachable', false), 'Unreachable');
    assert.equal(view.visibleHeaderWord('host_missing', false), 'Offline');
  });

  test('§5a Open RusticDL follows connection only', () => {
    for (const c of CONNECTIONS) assert.equal(view.showsOpenApp(c), OPEN.has(c), c);
  });

  test('§5b Sync status slot: fixed offline phrases, message otherwise, tooltip = full message', () => {
    const q = (active, total) => ({ total, active, attention: 0, queued: 0, downloading: active, completed: 0, failed: 0 });
    const err = { code: 'APP_UNREACHABLE', message: 'RusticDL did not respond on the app transport.' };
    // THEMES.md polish P2: one number (`N active`), no total; idle draws nothing.
    assert.deepEqual(view.statusLineParts({ connection: 'connected', queueSummary: q(0, 7) }), {});
    assert.deepEqual(view.statusLineParts({ connection: 'connected', queueSummary: q(2, 7) }), { active: '2 active' });
    assert.deepEqual(view.statusLineParts({ connection: 'checking' }), {});
    assert.deepEqual(view.statusLineParts({ connection: 'host_missing', lastError: err }), { text: 'Host not installed', title: err.message });
    assert.deepEqual(view.statusLineParts({ connection: 'app_missing', lastError: err }), { text: 'App not running', title: err.message });
    assert.deepEqual(view.statusLineParts({ connection: 'app_unreachable', lastError: err, queueSummary: q(2, 7) }), { text: 'App not running', title: err.message });
    assert.deepEqual(view.statusLineParts({ connection: 'app_unreachable' }), { text: 'App not running', title: undefined });
    assert.deepEqual(view.statusLineParts({ connection: 'error', queueSummary: q(2, 7) }), { text: 'Connection error', title: undefined });
    assert.deepEqual(view.statusLineParts({ connection: 'error', lastError: err }), { text: err.message, title: err.message });
    assert.deepEqual(view.statusLineParts({ connection: 'connected', lastError: err, queueSummary: q(2, 7) }), { text: err.message, title: err.message });
  });

  test('§3 desktop accent per variant; none, invalid or the old single accentColor keeps Default tokens', () => {
    assert.deepEqual(appearance.DEFAULT_APPEARANCE_SETTINGS, { theme: 'light' });
    assert.deepEqual(appearance.normalizeAppearanceSettings({ theme: 'dark' }), { theme: 'dark' });
    assert.deepEqual(appearance.normalizeAppearanceSettings({ theme: 'dark', accentColor: '#60a5fa' }), { theme: 'dark' });
    assert.deepEqual(appearance.normalizeAppearanceSettings({ theme: 'dark', accentColorDark: 'blue', accentColorLight: '#fff' }), { theme: 'dark' });
    assert.deepEqual(
      appearance.normalizeAppearanceSettings({ theme: 'system', accentColorLight: ' #8A5A00 ', accentColorDark: '#E5A63B' }),
      { theme: 'system', accentColorLight: '#8a5a00', accentColorDark: '#e5a63b' },
    );
    const s = { theme: 'system', accentColorLight: '#8a5a00', accentColorDark: '#e5a63b' };
    assert.equal(appearance.accentForMode(s, true), '#e5a63b');
    assert.equal(appearance.accentForMode(s, false), '#8a5a00');
    assert.equal(appearance.accentForMode({ theme: 'dark' }, true), undefined);
    // Options page Default accent: Blue 400, unchanged from master (Atlas 2026-12-10).
    assert.equal(appearance.normalizeAccentColor(undefined), '#60a5fa');
    assert.equal(appearance.DEFAULT_ACCENT_COLOR, '#60a5fa'); // Options Default, same as master

    const calls = [];
    const fakeRoot = {
      style: {
        setProperty: (k, v) => calls.push(['set', k, v]),
        removeProperty: (k) => calls.push(['remove', k]),
      },
    };
    appearance.applyPopupAccent(fakeRoot, undefined, true);
    assert.deepEqual(calls, [
      ['remove', '--popup-accent'],
      ['remove', '--popup-accent-text'],
      ['remove', '--popup-focus-ring'],
      ['remove', '--popup-accent-contrast'],
    ]);
    calls.length = 0;
    appearance.applyPopupAccent(fakeRoot, '#e5a63b', true);
    assert.deepEqual(calls, [
      ['set', '--popup-accent', '#e5a63b'],
      ['set', '--popup-accent-text', '#e5a63b'],
      ['set', '--popup-focus-ring', '#e5a63b'],
      ['set', '--popup-accent-contrast', '#0a0f14'],
    ]);
    calls.length = 0;
    appearance.applyPopupAccent(fakeRoot, '#8a5a00', false);
    assert.deepEqual(calls.at(-1), ['set', '--popup-accent-contrast', '#ffffff']);
  });

  const REMOVED = [
    ['remove', '--popup-accent'],
    ['remove', '--popup-accent-text'],
    ['remove', '--popup-focus-ring'],
    ['remove', '--popup-accent-contrast'],
  ];
  function applied(hex, dark) {
    const calls = [];
    appearance.applyPopupAccent(
      { style: { setProperty: (k, v) => calls.push(['set', k, v]), removeProperty: (k) => calls.push(['remove', k]) } },
      hex,
      dark,
    );
    return calls;
  }

  test('B3 Customize Amber #d97706 in light mode falls back to the Default tokens', () => {
    assert.equal(appearance.guardedPopupAccent('#d97706', false), undefined);
    assert.deepEqual(applied('#d97706', false), REMOVED);
    // The same swatch in dark mode (#fbbf24) is fine and kept unchanged.
    assert.deepEqual(applied('#fbbf24', true)[0], ['set', '--popup-accent', '#fbbf24']);
  });

  test('B3 Customize Rose dark #fb7185 falls back (thumb 2.69:1), light #e11d48 falls back on hover', () => {
    assert.ok(appearance.contrastRatio('#0a0a0a', '#fb7185') < 3 || appearance.contrastRatio('#ffffff', '#fb7185') < 3);
    assert.deepEqual(applied('#fb7185', true), REMOVED);
    assert.deepEqual(applied('#e11d48', false), REMOVED);
  });

  test('B3 a passing named-preset accent is kept as sent, never adjusted', () => {
    const named = [
      ['#e5a63b', true], ['#8a5a00', false], ['#3fc1ba', true], ['#0a6c68', false], ['#8fa8ff', true], ['#2f54d6', false],
      ['#d3a1d6', true], ['#7b3f7e', false], ['#6ac059', true], ['#296e1c', false], ['#e18b50', true], ['#a44c17', false],
      ['#ff77b4', true], ['#b1086b', false], ['#9b8bfc', true], ['#41079d', false],
    ];
    for (const [hex, dark] of named) {
      const calls = applied(hex, dark);
      assert.deepEqual(calls[0], ['set', '--popup-accent', hex], `${hex} ${dark ? 'dark' : 'light'}`);
      assert.deepEqual(calls[1], ['set', '--popup-accent-text', hex]);
    }
  });

  test('B3 all 8 Customize swatches, both modes (the exact table the browser test also checks)', () => {
    const swatches = {
      Blue: ['#60a5fa', '#2563eb'], Cyan: ['#22d3ee', '#0891b2'], Emerald: ['#34d399', '#059669'], Amber: ['#fbbf24', '#d97706'],
      Rose: ['#fb7185', '#e11d48'], Violet: ['#a78bfa', '#7c3aed'], Orange: ['#fb923c', '#ea580c'], Slate: ['#d1d5db', '#374151'],
    };
    const fallsBack = { dark: ['Rose'], light: ['Blue', 'Cyan', 'Emerald', 'Amber', 'Rose', 'Orange'] };
    for (const [name, [dark, light]] of Object.entries(swatches)) {
      assert.equal(appearance.guardedPopupAccent(dark, true) === undefined, fallsBack.dark.includes(name), `${name} dark ${dark}`);
      assert.equal(appearance.guardedPopupAccent(light, false) === undefined, fallsBack.light.includes(name), `${name} light ${light}`);
    }
  });

  const OPTIONS_FALLBACK = '#60a5fa';

  test('Options guard: Customize Amber #d97706 in light mode falls back to #60a5fa', () => {
    assert.equal(appearance.guardedOptionsAccent('#d97706', false), OPTIONS_FALLBACK);
    assert.equal(appearance.guardedOptionsAccent('#fbbf24', true), '#fbbf24'); // Amber dark passes
    assert.equal(appearance.guardedOptionsAccent('#fb7185', true), OPTIONS_FALLBACK); // Rose dark: thumb 2.69:1
  });

  test('Options guard: a named preset is kept as sent in both modes, Default stays #60a5fa', () => {
    const named = [
      ['#e5a63b', '#8a5a00'], ['#3fc1ba', '#0a6c68'], ['#8fa8ff', '#2f54d6'],
      ['#d3a1d6', '#7b3f7e'], ['#6ac059', '#296e1c'], ['#e18b50', '#a44c17'],
      ['#ff77b4', '#b1086b'], ['#9b8bfc', '#41079d'],
    ];
    for (const [dark, light] of named) {
      assert.equal(appearance.guardedOptionsAccent(dark, true), dark);
      assert.equal(appearance.guardedOptionsAccent(light, false), light);
    }
    assert.equal(appearance.guardedOptionsAccent(undefined, false), OPTIONS_FALLBACK);
    assert.equal(appearance.guardedOptionsAccent(undefined, true), OPTIONS_FALLBACK);
    assert.equal(appearance.guardedOptionsAccent('not-a-colour', true), OPTIONS_FALLBACK);
  });

  test('Options guard: all 8 Customize swatches, both modes (Options surfaces differ from the popup)', () => {
    const swatches = {
      Blue: ['#60a5fa', '#2563eb'], Cyan: ['#22d3ee', '#0891b2'], Emerald: ['#34d399', '#059669'], Amber: ['#fbbf24', '#d97706'],
      Rose: ['#fb7185', '#e11d48'], Violet: ['#a78bfa', '#7c3aed'], Orange: ['#fb923c', '#ea580c'], Slate: ['#d1d5db', '#374151'],
    };
    const fallsBack = { dark: ['Rose'], light: ['Cyan', 'Emerald', 'Amber', 'Rose', 'Orange'] };
    for (const [name, [dark, light]] of Object.entries(swatches)) {
      assert.equal(appearance.guardedOptionsAccent(dark, true) === OPTIONS_FALLBACK && dark !== OPTIONS_FALLBACK, fallsBack.dark.includes(name), `${name} dark ${dark}`);
      assert.equal(appearance.guardedOptionsAccent(light, false) === OPTIONS_FALLBACK, fallsBack.light.includes(name), `${name} light ${light}`);
    }
  });

  test('Options guard: an accent whose Save settings label is under 4.5:1 falls back (label is text), the popup thumb rule stays 3:1', () => {
    // Dark #788cc8: 5.9:1 on the Options surface, white label only 3.29:1 on it.
    assert.ok(appearance.contrastRatio('#ffffff', '#788cc8') < 4.5 && appearance.contrastRatio('#ffffff', '#788cc8') >= 3);
    assert.equal(appearance.readableForegroundForHex('#788cc8'), '#ffffff');
    assert.equal(appearance.guardedOptionsAccent('#788cc8', true), OPTIONS_FALLBACK);
    assert.equal(appearance.guardedPopupAccent('#788cc8', true), '#788cc8'); // thumb 3.29:1 >= 3
  });

  const guard = await load('src/shared/accentGuard.ts');

  test('L14 guard boundary: TEXT_CONTRAST_MIN is 4.5 and the text check is inclusive at 4.5:1, just below fails', () => {
    // Light popup row hover fill --popup hover #eaeaea (POPUP_ACCENT_BACKDROPS.light[1]).
    assert.equal(guard.POPUP_ACCENT_BACKDROPS.light[1], '#eaeaea');
    const above = guard.contrastRatio('#98518a', '#eaeaea');
    const below = guard.contrastRatio('#b11bca', '#eaeaea');
    assert.ok(above >= 4.5 && above < 4.500001, `#98518a on #eaeaea is ${above}, want 4.5 (just at/above)`);
    assert.ok(below < 4.5 && below > 4.4999, `#b11bca on #eaeaea is ${below}, want just below 4.5`);
    assert.equal(guard.accentIsSafe('#98518a', guard.POPUP_ACCENT_BACKDROPS.light, guard.THUMB_CONTRAST_MIN), true, 'accentIsSafe #98518a (4.5000004:1 on #eaeaea)');
    assert.equal(guard.accentIsSafe('#b11bca', guard.POPUP_ACCENT_BACKDROPS.light, guard.THUMB_CONTRAST_MIN), false, 'accentIsSafe #b11bca (4.4999985:1 on #eaeaea)');
    assert.equal(guard.guardedPopupAccent('#98518a', false), '#98518a', 'guardedPopupAccent #98518a light kept');
    assert.equal(guard.guardedPopupAccent('#b11bca', false), undefined, 'guardedPopupAccent #b11bca light falls back');
    // Dark popup row hover fill #262626 (POPUP_ACCENT_BACKDROPS.dark[1]).
    assert.equal(guard.POPUP_ACCENT_BACKDROPS.dark[1], '#262626');
    assert.ok(guard.contrastRatio('#e85f62', '#262626') >= 4.5 && guard.contrastRatio('#f404fa', '#262626') < 4.5);
    assert.equal(guard.guardedPopupAccent('#e85f62', true), '#e85f62', 'guardedPopupAccent #e85f62 dark kept');
    assert.equal(guard.guardedPopupAccent('#f404fa', true), undefined, 'guardedPopupAccent #f404fa dark falls back');
    // The Lens pair, further from the boundary: #696969 kept, #6a6a6a falls back (light).
    assert.equal(guard.guardedPopupAccent('#696969', false), '#696969');
    assert.equal(guard.guardedPopupAccent('#6a6a6a', false), undefined);
    assert.equal(guard.TEXT_CONTRAST_MIN, 4.5, 'TEXT_CONTRAST_MIN');
  });

  test('L14 guard boundary: THUMB_CONTRAST_MIN is 3 and the non-text check is inclusive at 3:1, just below fails', () => {
    // Both accents clear 4.5:1 on the dark popup surface #0a0a0a and hover #262626; only the thumb differs.
    const above = guard.contrastRatio('#ffffff', '#e969a1');
    const below = guard.contrastRatio('#ffffff', '#989a30');
    assert.equal(guard.readableForegroundForHex('#e969a1'), '#ffffff');
    assert.equal(guard.readableForegroundForHex('#989a30'), '#ffffff');
    assert.ok(above >= 3 && above < 3.000001, `thumb #ffffff on #e969a1 is ${above}, want 3 (just at/above)`);
    assert.ok(below < 3 && below > 2.9999, `thumb #ffffff on #989a30 is ${below}, want just below 3`);
    for (const h of ['#e969a1', '#989a30']) {
      assert.ok(guard.contrastRatio(h, '#0a0a0a') >= 4.5 && guard.contrastRatio(h, '#262626') >= 4.5, `${h} clears the dark popup text check`);
    }
    assert.equal(guard.accentIsSafe('#e969a1', guard.POPUP_ACCENT_BACKDROPS.dark, guard.THUMB_CONTRAST_MIN), true, 'accentIsSafe #e969a1 (thumb 3.0000002:1)');
    assert.equal(guard.accentIsSafe('#989a30', guard.POPUP_ACCENT_BACKDROPS.dark, guard.THUMB_CONTRAST_MIN), false, 'accentIsSafe #989a30 (thumb 2.9999998:1)');
    assert.equal(guard.guardedPopupAccent('#e969a1', true), '#e969a1', 'guardedPopupAccent #e969a1 dark kept');
    assert.equal(guard.guardedPopupAccent('#989a30', true), undefined, 'guardedPopupAccent #989a30 dark falls back');
    assert.equal(guard.THUMB_CONTRAST_MIN, 3, 'THUMB_CONTRAST_MIN');
  });

  test('one shared guard: the preload, appearance.ts and the pages do not carry a copy of the contrast maths', () => {
    const guard = read('src/shared/accentGuard.ts');
    assert.equal((guard.match(/0\.04045/g) ?? []).length, 1, 'relative luminance exists once, in accentGuard.ts');
    for (const file of ['src/shared/appearance.ts', 'src/shared/appearance-preload.js', 'src/popup/index.ts', 'src/options/index.ts', 'src/popup/view.ts']) {
      const text = read(file);
      assert.ok(!/0\.04045|Math\.pow|\*\* 2\.4|>= 4\.5|>= 3\b/.test(text), `${file} must not carry contrast maths`);
    }
    assert.match(read('src/shared/appearance-preload.js'), /from '\.\/accentGuard'/);
    assert.match(read('src/shared/appearance.ts'), /from '\.\/accentGuard'/);
  });

  test('B3 the guard backdrops equal the Default popup surface and hover tokens in theme.css', () => {
    const block = (selector) => {
      const m = css.match(new RegExp(`${selector.replace(/[.:()]/g, '\\$&')}\\s*\\{([^}]*)\\}`));
      assert.ok(m, selector);
      return m[1];
    };
    const token = (body, name) => body.match(new RegExp(`${name}:\\s*(#[0-9A-Fa-f]{6})`))[1].toLowerCase();
    for (const [mode, sel] of [['light', ':root.light'], ['dark', ':root.dark']]) {
      const body = block(sel);
      assert.equal(token(body, '--popup-surface'), appearance.POPUP_ACCENT_BACKDROPS[mode][0], `${mode} surface`);
      assert.equal(token(body, '--popup-hover'), appearance.POPUP_ACCENT_BACKDROPS[mode][1], `${mode} hover`);
    }
  });

  // Token blocks: light in `:root` and `:root.light`, dark in `:root.dark` and
  // the prefers-color-scheme block.
  const LIGHT = {
    '--popup-surface': '#FFFFFF',
    '--popup-surface-raised': '#FAFAFA',
    '--popup-text': '#171717',
    '--popup-icon': '#525252',
    '--popup-border': '#E5E5E5',
    '--popup-accent': '#171717',
    '--popup-accent-text': '#171717',
    '--popup-accent-contrast': '#FAFAFA',
    '--popup-success': '#15803D',
    '--popup-danger': '#B91C1C',
    '--popup-hover': '#EAEAEA',
    '--popup-pressed': 'var(--popup-hover)',
    '--popup-switch-off': '#7F7F7F',
    '--popup-switch-thumb-off': '#FFFFFF',
    '--popup-tooltip-bg': '#171717',
    '--popup-tooltip-text': '#FFFFFF',
    '--popup-focus-ring': 'var(--popup-accent-text)',
    '--popup-disabled-opacity': '0.45',
  };
  const DARK = {
    '--popup-surface': '#0A0A0A',
    '--popup-surface-raised': '#161616',
    '--popup-text': '#F5F5F5',
    '--popup-icon': '#A3A3A3',
    '--popup-border': '#262626',
    '--popup-accent': '#E5E5E5',
    '--popup-accent-text': '#E5E5E5',
    '--popup-accent-contrast': '#0A0A0A',
    '--popup-success': '#4ADE80',
    '--popup-danger': '#F87171',
    '--popup-hover': '#262626',
    '--popup-pressed': 'var(--popup-hover)',
    '--popup-switch-off': '#8B8B8B',
    '--popup-switch-thumb-off': '#F5F5F5',
    '--popup-tooltip-bg': '#F5F5F5',
    '--popup-tooltip-text': '#0A0A0A',
    '--popup-focus-ring': 'var(--popup-accent-text)',
    '--popup-disabled-opacity': '0.45',
  };
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, (m) => ' '.repeat(m.length));
  function block(selector) {
    const start = stripped.indexOf(`${selector} {`);
    assert.notEqual(start, -1, selector);
    let depth = 0;
    for (let i = stripped.indexOf('{', start); i < stripped.length; i += 1) {
      if (stripped[i] === '{') depth += 1;
      if (stripped[i] === '}' && --depth === 0) return { start, end: i + 1, body: stripped.slice(start, i + 1) };
    }
    throw new Error(`unclosed ${selector}`);
  }
  const BLOCKS = [
    [':root', LIGHT],
    [':root.light', LIGHT],
    [':root.dark', DARK],
    [':root:not(.light):not(.dark)', DARK],
  ];

  test('§3 every --popup-* token has the exact Default preset value in each token block', () => {
    for (const [selector, want] of BLOCKS) {
      const { body } = block(selector);
      const got = Object.fromEntries(
        [...body.matchAll(/(--popup-[a-z-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]),
      );
      assert.deepEqual(got, want, selector);
    }
    assert.ok(stripped.includes('@media (prefers-color-scheme: dark)'));
  });

  test('§10.4 hex only inside token blocks (theme.css and popup HTML)', () => {
    const ranges = BLOCKS.map(([s]) => block(s));
    const outside = [...stripped.matchAll(/#[0-9a-fA-F]{3,8}\b/g)].filter(
      (m) => !ranges.some((r) => m.index > r.start && m.index < r.end),
    );
    assert.deepEqual(outside.map((m) => m[0]), []);
    assert.deepEqual(html.match(/#[0-9a-fA-F]{3,8}\b/g), null);
  });

  test('§9 popup CSS uses tokens only, no preset names, no outline removal, no @font-face', () => {
    const popupCss = stripped.slice(stripped.indexOf('.popup-page {'), stripped.indexOf('@media (prefers-reduced-motion'));
    assert.ok(popupCss.includes('.pop .li'));
    assert.doesNotMatch(popupCss, /--color-/);
    assert.doesNotMatch(popupCss, /graphite|amber|harbor|paper|linen|moss|copper/i);
    assert.doesNotMatch(popupCss, /outline:\s*(none|0)\b/);
    assert.doesNotMatch(stripped, /@font-face/);
    assert.match(popupCss, /\.pop \.li:focus-visible,\s*\.pop \.ic-btn:focus-visible,\s*\.pop \.switch input:focus-visible \{\s*outline: 2px solid var\(--popup-focus-ring\);\s*outline-offset: 2px;/);
    const motion = stripped.slice(stripped.indexOf('@media (prefers-reduced-motion'));
    for (const sel of ['.pop .li', '.pop .switch .trk', '.pop .switch .thm']) assert.ok(motion.includes(sel), sel);
  });

  test('Sync status slot CSS: label never wraps, slot is one line with an ellipsis', () => {
    const rule = (sel) => {
      const i = stripped.indexOf(`${sel} {`);
      assert.notEqual(i, -1, sel);
      return stripped.slice(i, stripped.indexOf('}', i));
    };
    const slot = rule('.pop .li .r.slot');
    for (const decl of ['min-width: 0', 'overflow: hidden', 'text-overflow: ellipsis', 'white-space: nowrap']) {
      assert.ok(slot.includes(decl), `slot ${decl}`);
    }
    const lbl = rule('.pop .li .lbl');
    assert.ok(lbl.includes('flex: none') && lbl.includes('white-space: nowrap'), 'label flex none + nowrap');
  });

  test('§7/§8/§10.14 copy, tooltips, ids and Lucide path data', () => {
    for (const id of [
      'connection-status',
      'connection-status-label',
      'silent-download-toggle',
      'extension-enabled-toggle',
      'open-app-button',
      'sync-button',
      'status-line',
      'advanced-button',
    ]) {
      assert.match(html, new RegExp(`id="${id}"`), id);
    }
    assert.match(html, /id="status-line" class="r slot" role="status" aria-live="polite"/);
    assert.match(html, /title="Auto-send without a prompt"/);
    assert.match(html, /title="Intercept browser downloads"/);
    assert.doesNotMatch(html, /class="hint"|Browser handoff/);
    const text = html
      .replace(/<script[\s\S]*?<\/script>|<title>[\s\S]*?<\/title>|<svg[\s\S]*?<\/svg>/g, '')
      .replace(/<[^>]+>/g, '\n')
      .split('\n')
      .map((s) => s.trim())
      .filter(Boolean);
    assert.deepEqual(text, [
      'RusticDL',
      'Checking connection',
      'Silent download',
      'Capture downloads',
      'Open RusticDL',
      'Sync status',
    ]);
    const pathData = (svg) => [...svg.matchAll(/<path d="([^"]+)"/g)].map((m) => m[1]);
    for (const name of ['zap', 'arrow-down-to-line']) {
      const want = pathData(read(`src/icons/${name}.svg`));
      assert.ok(want.length > 0, name);
      assert.ok(html.includes(want.map((d) => `<path d="${d}"/>`).join('')), name);
    }
  });

  test('THEMES.md polish P3: Options is a header gear (#advanced-button) with tooltip and aria-label', () => {
    const header = html.match(/<header class="hd">([\s\S]*?)<\/header>/)[1];
    assert.match(
      header,
      /<button id="advanced-button" type="button" class="ic-btn" title="Options" aria-label="Options">\s*<svg viewBox="0 0 24 24"[^>]*aria-hidden="true"><path d="M9\.671 4\.136a2\.34 2\.34 0 0 1 4\.659 0 [^"]+"\/><circle cx="12" cy="12" r="3"\/><\/svg>\s*<\/button>\s*$/,
    );
    assert.equal((html.match(/id="advanced-button"/g) ?? []).length, 1);
    assert.doesNotMatch(html, /class="li"[^>]*id="advanced-button"|id="advanced-button"[^>]*class="li"/);
    const popupCss = stripped.slice(stripped.indexOf('.popup-page {'), stripped.indexOf('@media (prefers-reduced-motion'));
    assert.match(popupCss, /\.pop \.ic-btn \{[^}]*width: 28px;[^}]*height: 28px;[^}]*min-height: 0;[^}]*border: 0;[^}]*border-radius: 6px;[^}]*background: transparent;[^}]*color: var\(--popup-icon\);/);
    assert.match(popupCss, /\.pop \.ic-btn:hover \{\s*background: var\(--popup-hover\);/);
    assert.match(popupCss, /\.pop \.ic-btn:disabled \{[^}]*opacity: var\(--popup-disabled-opacity\);/);
  });

  test('§10.14 Lucide ISC notice exists and the build ships it', () => {
    const notice = read('THIRD_PARTY_NOTICES.md');
    assert.match(notice, /ISC License/);
    assert.match(notice, /Copyright \(c\) \d{4} Lucide Icons and Contributors/);
    assert.match(notice, /Permission to use, copy, modify, and\/or distribute this software/);
    assert.match(read('scripts/build.mjs'), /THIRD_PARTY_NOTICES\.md/);
  });

  console.log(`popup: ${passed} passed`);
} finally {
  rmSync(tmp, { recursive: true, force: true });
}

/**
 * Extension full theme (design/bold-themes/THEMES.md "Extension: full theme").
 * Pure checks on the mapping, the guard on the theme's own backdrops and the
 * fallbacks, against scripts/fixtures/theme-palettes.json (the Rust test
 * `extension_palette_matches_the_shared_fixture` pins the desktop side to it).
 * Run: node ./scripts/test-theme-palette.mjs
 */
import * as esbuild from 'esbuild';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const tmp = mkdtempSync(join(tmpdir(), 'rusticdl-palette-'));
const require = createRequire(import.meta.url);
const fixture = JSON.parse(readFileSync(join(root, 'scripts/fixtures/theme-palettes.json'), 'utf8'));
const PRESETS = ['default', 'graphite-amber', 'harbor', 'paper', 'linen', 'moss', 'copper', 'cerise', 'indigo'];

async function load(entry) {
  const outfile = join(tmp, `${entry.replace(/[\\/]/g, '_')}.cjs`);
  await esbuild.build({ entryPoints: [join(root, entry)], bundle: true, platform: 'node', format: 'cjs', outfile, logLevel: 'silent' });
  return require(outfile);
}

let passed = 0;
function test(name, fn) {
  fn();
  passed += 1;
  console.log(`ok - ${name}`);
}

/** A fake <html> that records the inline variables like CSSStyleDeclaration does. */
function fakeRoot() {
  const vars = new Map();
  return {
    vars,
    style: { setProperty: (k, v) => vars.set(k, v), removeProperty: (k) => vars.delete(k) },
  };
}

try {
  const palette = await load('src/shared/themePalette.ts');
  const guard = await load('src/shared/accentGuard.ts');
  const appearance = await load('src/shared/appearance.ts');

  test('fixture covers the 9 presets, both modes, 16 palette keys each', () => {
    assert.deepEqual(Object.keys(fixture.themes), PRESETS);
    for (const p of PRESETS) {
      for (const mode of ['light', 'dark']) {
        assert.deepEqual(Object.keys(fixture.themes[p][mode].palette), [...palette.PALETTE_KEYS], `${p} ${mode}`);
      }
    }
  });

  test('mapping: every preset and mode sets exactly the THEMES.md variables with the mockup values', () => {
    for (const p of PRESETS) {
      for (const mode of ['light', 'dark']) {
        const f = fixture.themes[p][mode];
        const want = { ...f.popup, ...f.options };
        const got = Object.fromEntries(palette.paletteCssVariables(f.palette));
        assert.deepEqual(got, want, `${p} ${mode}`);
        assert.equal(Object.keys(got).length, 42, `${p} ${mode}: 17 popup + 25 options variables (24 THEMES.md rows + --color-focus-ring)`);
      }
    }
    assert.deepEqual([...palette.PALETTE_CSS_VARIABLES].sort(), Object.keys({ ...fixture.themes.cerise.dark.popup, ...fixture.themes.cerise.dark.options }).sort());
  });

  test('mapping spot checks by name (Cerise dark, Indigo light)', () => {
    const c = Object.fromEntries(palette.paletteCssVariables(fixture.themes.cerise.dark.palette));
    assert.equal(c['--popup-surface'], '#2c0d1b');
    assert.equal(c['--popup-pressed'], '#66153f');
    assert.equal(c['--popup-switch-off'], '#947e88');
    assert.equal(c['--popup-switch-thumb-off'], '#fbf0f4');
    assert.equal(c['--popup-accent-contrast'], '#1e0410');
    assert.equal(c['--color-sidebar'], '#4e092e');
    assert.equal(c['--color-primary-soft'], '#7f1d4f');
    assert.equal(c['--color-primary-foreground'], '#0a0f14');
    const i = Object.fromEntries(palette.paletteCssVariables(fixture.themes.indigo.light.palette));
    assert.equal(i['--color-background'], '#ebeafe');
    assert.equal(i['--color-primary'], '#41079d');
    assert.equal(i['--color-primary-foreground'], '#ffffff');
    assert.equal(i['--popup-tooltip-bg'], '#151229');
    assert.equal(i['--popup-tooltip-text'], '#ebeafe');
  });

  test('guard on own backdrops: all 9 presets pass in both modes', () => {
    for (const p of PRESETS) {
      for (const mode of ['light', 'dark']) {
        assert.equal(guard.paletteAccentIsSafe(fixture.themes[p][mode].palette), true, `${p} ${mode}`);
      }
    }
  });

  test("Copper pressed row: accent text >= 4.5 on rowsel; the old accent (#e08a4f / #a8501c) fails there", () => {
    const dark = fixture.themes.copper.dark.palette;
    const light = fixture.themes.copper.light.palette;
    assert.equal(dark.accentText, '#e18b50');
    assert.equal(light.accentText, '#a44c17');
    assert.ok(guard.contrastRatio(dark.accentText, dark.rowsel) >= 4.5, `dark ${guard.contrastRatio(dark.accentText, dark.rowsel)}`);
    assert.ok(guard.contrastRatio(light.accentText, light.rowsel) >= 4.5, `light ${guard.contrastRatio(light.accentText, light.rowsel)}`);
    assert.equal(guard.contrastRatio('#e08a4f', dark.rowsel).toFixed(2), '4.46');
    assert.equal(guard.contrastRatio('#a8501c', light.rowsel).toFixed(2), '4.26');
    assert.equal(guard.paletteAccentIsSafe({ ...dark, accentText: '#e08a4f' }), false);
    assert.equal(guard.paletteAccentIsSafe({ ...light, accentText: '#a8501c' }), false);
  });

  test('guard checks each own backdrop, the thumb and the label separately', () => {
    const base = fixture.themes.cerise.light.palette; // accent #b1086b
    assert.equal(guard.paletteAccentIsSafe(base), true);
    // Each backdrop alone at the accent's lightness neighbourhood fails the guard.
    for (const key of ['bg', 'surface', 'hover', 'rowsel']) {
      assert.equal(guard.paletteAccentIsSafe({ ...base, [key]: '#c0407f' }), false, key);
    }
    // A backdrop key the guard does not read (side) cannot fail it.
    assert.equal(guard.paletteAccentIsSafe({ ...base, side: '#c0407f' }), true);
    // Thumb (btnfg) below 3:1 on the accent fails.
    assert.equal(guard.paletteAccentIsSafe({ ...base, btnfg: '#b1086b' }), false);
    // The fixed neutral backdrops are not used: an accent that fails #0a0a0a passes on its own light backdrops.
    assert.equal(guard.accentIsSafe('#5a5a5a', guard.POPUP_ACCENT_BACKDROPS.dark, 3), false);
    assert.equal(guard.paletteAccentIsSafe({ accentText: '#5a5a5a', bg: '#ffffff', surface: '#ffffff', hover: '#f4f4f4', rowsel: '#f0f0f0', btnfg: '#ffffff' }), true);
    // Label: readable foreground on the accent below 4.5:1 fails (#7c7cff: white 3.40:1; backdrops 5.60, thumb 6.18 pass).
    assert.ok(guard.contrastRatio(guard.readableForegroundForHex('#7c7cff'), '#7c7cff') < 4.5);
    assert.equal(guard.paletteAccentIsSafe({ accentText: '#7c7cff', bg: '#101010', surface: '#101010', hover: '#101010', rowsel: '#101010', btnfg: '#000000' }), false);
  });

  test('normalizePalette: a palette missing or with any invalid value is dropped whole', () => {
    const good = fixture.themes.indigo.dark.palette;
    assert.deepEqual(palette.normalizePalette(good), good);
    assert.deepEqual(palette.normalizePalette(Object.fromEntries(Object.entries(good).map(([k, v]) => [k, ` ${v.toUpperCase()} `]))), good);
    for (const key of palette.PALETTE_KEYS) {
      const { [key]: _drop, ...missing } = good;
      assert.equal(palette.normalizePalette(missing), undefined, `missing ${key}`);
      assert.equal(palette.normalizePalette({ ...good, [key]: 'red' }), undefined, `invalid ${key}`);
    }
    assert.equal(palette.normalizePalette(undefined), undefined);
    assert.equal(palette.normalizePalette('#ffffff'), undefined);
    const withExtra = palette.normalizePalette({ ...good, injected: 'url(x)' });
    assert.deepEqual(withExtra, good);
  });

  test('normalizeAppearanceSettings keeps both palettes, whatever the connection (there is no offline stripping)', () => {
    const dto = { theme: 'system', accentColorLight: '#41079d', accentColorDark: '#9b8bfc', paletteLight: fixture.themes.indigo.light.palette, paletteDark: fixture.themes.indigo.dark.palette };
    assert.deepEqual(appearance.normalizeAppearanceSettings(dto), dto);
    assert.equal(appearance.appearanceForConnection, undefined, 'the offline palette drop is gone (M1)');
    assert.equal(appearance.paletteForMode(dto, true), dto.paletteDark);
    assert.equal(appearance.paletteForMode(dto, false), dto.paletteLight);
  });

  test('M2: the Options focus ring is the full-strength accent_text whenever a palette is painted', () => {
    for (const p of PRESETS) {
      for (const mode of ['light', 'dark']) {
        const f = fixture.themes[p][mode];
        const vars = Object.fromEntries(palette.paletteCssVariables(f.palette));
        assert.equal(vars['--color-focus-ring'], f.palette.accentText, `${p} ${mode}`);
        assert.equal(f.options['--color-focus-ring'], f.palette.accentText, `${p} ${mode} fixture`);
        assert.equal(vars['--color-focus-ring'], vars['--color-ring'], `${p} ${mode} ring and focus ring`);
      }
    }
    const css = readFileSync(join(root, 'src/shared/theme.css'), 'utf8');
    assert.match(css, /outline: 2px solid var\(--color-focus-ring, color-mix\(in srgb, var\(--color-ring\) 70%, transparent\)\);/);
  });

  test('W226-2: hostile palette values are rejected (the whole palette is dropped)', () => {
    const good = fixture.themes.indigo.dark.palette;
    const hostile = {
      semicolon: '#112233;background:url(//evil/x)',
      semicolonOnly: '#112233;',
      closingBrace: '#112233}body{x:y',
      urlFunction: 'url(https://evil/x)',
      urlAfterHex: '#112233 url(x)',
      newlineTrailing: '#112233\n#445566',
      newlineInside: '#11223\n3',
      carriageReturn: '#112233\r\n#445566',
      nul: '#11223\u0000',
      oversized: '#' + 'a'.repeat(1_000_000),
      oversizedValid: '#112233' + ' '.repeat(100_000) + '44',
      importRule: '@import "x"',
      expression: 'expression(1)',
      customProperty: 'var(--x)',
      shortHex: '#fff',
      alphaHex: '#11223344',
      nonString: { toString: () => '#112233' },
      array: ['#112233'],
      number: 1122867,
    };
    for (const key of palette.PALETTE_KEYS) {
      for (const [name, value] of Object.entries(hostile)) {
        assert.equal(palette.normalizePalette({ ...good, [key]: value }), undefined, `${key} ${name}`);
        assert.equal(appearance.normalizeAppearanceSettings({ theme: 'dark', paletteDark: { ...good, [key]: value } }).paletteDark, undefined, `${key} ${name} via appearance`);
      }
    }
    const r = fakeRoot();
    assert.equal(palette.paintPalette(r, palette.normalizePalette({ ...good, bg: hostile.semicolon })), false);
    assert.equal(r.vars.size, 0);
    const proto = JSON.parse('{"__proto__":{"polluted":"#112233","bg":"#000000"},' + Object.entries(good).map(([k, v]) => `"${k}":"${v}"`).join(',') + '}');
    const kept = palette.normalizePalette(proto);
    assert.deepEqual(kept, good);
    assert.equal(Object.hasOwn(kept, '__proto__'), false);
    assert.equal(({}).polluted, undefined);
    assert.equal(({}).bg, undefined);
    const protoOnly = JSON.parse('{"__proto__":' + JSON.stringify(good) + '}');
    assert.equal(palette.normalizePalette(protoOnly), undefined, 'palette values supplied only through a __proto__ key are not read');
    assert.deepEqual(palette.normalizePalette({ ...good, bg: '  #AABBCC\t' }), { ...good, bg: '#aabbcc' });
  });

  test('paint and clear: a safe palette sets every variable; clearPalette removes exactly those', () => {
    const r = fakeRoot();
    r.style.setProperty('--popup-disabled-opacity', '0.45');
    assert.equal(palette.paintPalette(r, fixture.themes.moss.light.palette), true);
    assert.equal(r.vars.size, 43);
    assert.equal(r.vars.get('--color-background'), '#f8faf6');
    palette.clearPalette(r);
    assert.deepEqual([...r.vars.keys()], ['--popup-disabled-opacity']);
    assert.equal(palette.paintPalette(r, undefined), false);
    assert.equal(palette.paintPalette(r, { ...fixture.themes.copper.dark.palette, accentText: '#e08a4f' }), false);
    assert.deepEqual([...r.vars.keys()], ['--popup-disabled-opacity']);
  });

  // Background store: a palette change with the same theme and accents is stored (not skipped as unchanged).
  {
    const stub = join(tmp, 'browser-stub.cjs');
    const { writeFileSync } = await import('node:fs');
    writeFileSync(stub, 'const p = new Proxy({}, { get: (_t, k) => globalThis.__browser?.[k] });\nmodule.exports = p;\nmodule.exports.default = p;\n');
    const outfile = join(tmp, 'state.cjs');
    await esbuild.build({
      entryPoints: [join(root, 'src/background/state.ts')], bundle: true, platform: 'node', format: 'cjs', outfile, logLevel: 'silent',
      plugins: [{ name: 'stub-browser', setup(b) { b.onResolve({ filter: /^\.\/browser$/ }, () => ({ path: stub })); } }],
    });
    const store = {};
    globalThis.__browser = {
      runtime: { getManifest: () => ({ version: '0.1.4' }) },
      storage: { local: {
        get: async (key) => (typeof key === 'string' ? (key in store ? { [key]: store[key] } : {}) : { ...store }),
        set: async (items) => Object.assign(store, JSON.parse(JSON.stringify(items))),
      } },
    };
    const state = require(outfile);
    const base = { theme: 'dark', accentColorDark: '#ff77b4', accentColorLight: '#b1086b' };
    await state.setAppearanceSettings({ ...base, paletteDark: fixture.themes.cerise.dark.palette });
    const next = { ...fixture.themes.cerise.dark.palette, hover: '#4d2236' };
    const stored = await state.setAppearanceSettings({ ...base, paletteDark: next });
    test('background stores a palette-only change (same theme and accents)', () => {
      assert.equal(stored.paletteDark.hover, '#4d2236');
      assert.equal(store['appearance-settings'].paletteDark.hover, '#4d2236');
    });
    // M1: an offline answer keeps the last known palette in the store and in the state the pages paint.
    const withPalette = { ...base, paletteDark: fixture.themes.cerise.dark.palette, paletteLight: fixture.themes.cerise.light.palette };
    const pong = (appearanceSettings) => ({ ok: true, requestId: 'r', type: 'pong', payload: { connectionState: 'connected', appearanceSettings } });
    const offline = (code) => ({ ok: false, requestId: 'r', type: 'rejected', code, message: 'offline' });
    await state.setLastResult('connected', pong(withPalette));
    for (const [connection, code] of [['host_missing', 'HOST_NOT_FOUND'], ['app_missing', 'APP_NOT_INSTALLED'], ['app_unreachable', 'APP_UNREACHABLE']]) {
      const after = await state.setLastResult(connection, offline(code));
      test(`offline ${connection}: the state keeps the last known palettes and the store is untouched`, () => {
        assert.equal(after.connection, connection);
        assert.deepEqual(after.appearanceSettings.paletteDark, fixture.themes.cerise.dark.palette);
        assert.deepEqual(after.appearanceSettings.paletteLight, fixture.themes.cerise.light.palette);
        assert.deepEqual(store['appearance-settings'].paletteDark, fixture.themes.cerise.dark.palette);
      });
    }
    // A pong with no appearance at all (older app) keeps it too; only an explicit appearance without a palette clears it.
    const noAppearance = await state.setLastResult('connected', { ok: true, requestId: 'r', type: 'pong', payload: { connectionState: 'connected' } });
    test('a connected pong without appearanceSettings keeps the palette', () => {
      assert.deepEqual(noAppearance.appearanceSettings.paletteDark, fixture.themes.cerise.dark.palette);
    });
    const customize = await state.setLastResult('connected', pong(base));
    test('a connected pong with appearance and no palette (Customize) clears it from state and store', () => {
      assert.equal(customize.appearanceSettings.paletteDark, undefined);
      assert.equal(customize.appearanceSettings.paletteLight, undefined);
      assert.equal(store['appearance-settings'].paletteDark, undefined);
      assert.equal(store['appearance-settings'].paletteLight, undefined);
    });
    await state.setAppearanceSettings(base);
    test('background stores the palette removal (Customize after a preset)', () => {
      assert.equal(store['appearance-settings'].paletteDark, undefined);
    });
  }
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
console.log(`theme palette: ${passed} passed`);

/**
 * Popup direction 2 in a real browser (POPUP-SPEC.md §3, §5, §10 and Atlas's
 * 2026-12-10 offline/lastError rule). Runs in `npm test` (CI: ubuntu-latest has Chrome).
 *
 * Builds the extension, loads dist/chromium/popup.html in headless Chrome, and
 * feeds it states produced by the real background code (nativeMessaging.ts +
 * state.ts), where `lastError` is always set in offline/error states.
 * Asserts computed styles for 7 presets x light/dark x 15 states, the System
 * theme accent follow, the FOUC preload, and WCAG contrast of what the desktop sends.
 *
 * Run: node ./scripts/test-popup-browser.mjs   (CHROME_BIN=... to pick a browser)
 */
import { buildExtension, loadBackground, openBrowser, presetAccents, STATE_NAMES } from './popup-harness.mjs';

const failures = [];
let checks = 0;
const ok = (cond, msg) => { checks += 1; if (!cond) failures.push(msg); };
const rgb = (h) => `rgb(${parseInt(h.slice(1, 3), 16)}, ${parseInt(h.slice(3, 5), 16)}, ${parseInt(h.slice(5, 7), 16)})`;
const lum = (c) => {
  const v = c.match(/\d+/g).slice(0, 3).map((x) => x / 255).map((x) => (x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4));
  return 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2];
};
const ratio = (a, b) => { const [x, y] = [lum(a), lum(b)]; return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05); };
const readable = (hex) => ((0.2126 * parseInt(hex.slice(1, 3), 16) + 0.7152 * parseInt(hex.slice(3, 5), 16) + 0.0722 * parseInt(hex.slice(5, 7), 16)) / 255 > 0.58 ? '#0a0f14' : '#ffffff');

const DEFAULT_TOKENS = {
  dark: { surface: '#0A0A0A', text: '#F5F5F5', icon: '#A3A3A3', border: '#262626', accent: '#E5E5E5', contrast: '#0A0A0A', success: '#4ADE80', danger: '#F87171', hover: '#262626', off: '#8B8B8B', thumbOff: '#F5F5F5' },
  light: { surface: '#FFFFFF', text: '#171717', icon: '#525252', border: '#E5E5E5', accent: '#171717', contrast: '#FAFAFA', success: '#15803D', danger: '#B91C1C', hover: '#EAEAEA', off: '#7F7F7F', thumbOff: '#FFFFFF' },
};
const ZAP = ['M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z'];
const ARROW = ['M12 17V3', 'm6 11 6 6 6-6', 'M19 21H5'];

const MSG_ENQUEUE = 'Choose a download folder in RusticDL settings before sending downloads.';
// Expected popup per state. `slot` and `title` are the exact Atlas phrases; messages are what the
// real background stored in lastError.
const EXPECT = {
  'connected-idle': { word: 'Connected', dot: 'success', open: false, slot: '7 total', title: null },
  'connected-active': { word: 'Connected', dot: 'success', open: false, slot: '2 active / 7 total', title: null },
  checking: { word: '', dot: 'icon', open: false, slot: '', title: null, silentOn: false },
  host_missing: { word: 'Offline', dot: 'danger', open: true, slot: 'Host not installed', titleStarts: 'RusticDL Backend is not registered for Chrome.' },
  app_missing: { word: 'Offline', dot: 'danger', open: true, slot: 'App not running', title: 'RusticDL executable not found.' },
  app_unreachable: { word: 'Unreachable', dot: 'danger', open: true, slot: 'App not running', title: 'RusticDL did not respond on the app transport.' },
  'app_unreachable-fallback-message': { word: 'Unreachable', dot: 'danger', open: true, slot: 'App not running', title: 'RusticDL is not responding. Launch RusticDL and try again.' },
  'error-native-host': { word: 'Error', dot: 'danger', open: false, slot: 'Native host has exited.', title: 'Native host has exited.' },
  'error-enqueue': { word: 'Error', dot: 'danger', open: false, slot: MSG_ENQUEUE, title: MSG_ENQUEUE, truncated: true },
  'connected-lasterror': { word: 'Error', dot: 'danger', open: false, slot: MSG_ENQUEUE, title: MSG_ENQUEUE, truncated: true },
  'capture-off': { word: 'Connected', dot: 'success', open: false, slot: '7 total', title: null, silentOn: false, captureOn: false },
  'silent-off': { word: 'Connected', dot: 'success', open: false, slot: '7 total', title: null, silentOn: false },
  'synthetic-host_missing': { word: 'Offline', dot: 'danger', open: true, slot: 'Host not installed', title: null },
  'synthetic-app_unreachable': { word: 'Unreachable', dot: 'danger', open: true, slot: 'App not running', title: null },
  'synthetic-error': { word: 'Error', dot: 'danger', open: false, slot: 'Connection error', title: null },
};
for (const n of STATE_NAMES) if (!EXPECT[n]) throw new Error(`no expectation for ${n}`);

function checkShot(tag, name, mode, accent, p) {
  const e = EXPECT[name];
  const d = DEFAULT_TOKENS[mode];
  const t = p.tokens;
  const accentHex = accent ?? d.accent;
  const contrastHex = accent ? readable(accent) : d.contrast;
  // Size: exact, every preset and mode (Atlas: 285 offline, 241 otherwise).
  ok(p.box.width === 320, `${tag} width ${p.box.width}`);
  ok(p.box.height === (e.open ? 285 : 241), `${tag} height ${p.box.height} want ${e.open ? 285 : 241}`);
  ok(p.popup.borderTopWidth === '1px' && p.popup.borderTopColor === rgb(d.border) && p.popup.borderRadius === '12px', `${tag} border`);
  for (const r of p.rows) {
    ok(r.minHeight === '38px' && r.pl === '8px' && r.pr === '8px' && r.radius === '7px', `${tag} row ${r.id} ${JSON.stringify(r)}`);
    ok(r.h === 38, `${tag} row ${r.id} height ${r.h} (must stay 38)`);
    ok(r.labelH <= 20, `${tag} row ${r.id} label wraps (height ${r.labelH})`);
  }
  ok(p.rule.height === '1px' && p.rule.bg === rgb(d.border), `${tag} rule`);
  ok(p.header.height === 28 && p.header.logo.join() === '26,26' && p.header.dot.join() === '8,8' && p.header.logoBg === rgb(d.text), `${tag} header ${JSON.stringify(p.header)}`);
  for (const sw of p.switches) ok(sw.w === 34 && sw.h === 18 && sw.thmSize.join() === '12,12' && sw.title === '', `${tag} switch`);
  // Tokens: only the 4 accent tokens move with the desktop accent.
  ok(t['--popup-surface'].toLowerCase() === d.surface.toLowerCase() && t['--popup-text'].toLowerCase() === d.text.toLowerCase() && t['--popup-icon'].toLowerCase() === d.icon.toLowerCase() && t['--popup-border'].toLowerCase() === d.border.toLowerCase() && t['--popup-success'].toLowerCase() === d.success.toLowerCase() && t['--popup-danger'].toLowerCase() === d.danger.toLowerCase() && t['--popup-hover'].toLowerCase() === d.hover.toLowerCase() && t['--popup-switch-off'].toLowerCase() === d.off.toLowerCase() && t['--popup-switch-thumb-off'].toLowerCase() === d.thumbOff.toLowerCase(), `${tag} fixed tokens ${JSON.stringify(t)}`);
  ok(t['--popup-accent'].toLowerCase() === accentHex.toLowerCase() && t['--popup-accent-text'].toLowerCase() === accentHex.toLowerCase() && t['--popup-accent-contrast'].toLowerCase() === contrastHex.toLowerCase(), `${tag} accent tokens ${t['--popup-accent']} ${t['--popup-accent-text']} ${t['--popup-accent-contrast']} want ${accentHex} ${contrastHex}`);
  ok(accent ? t['--popup-focus-ring'].toLowerCase() === accent : /^(var\(--popup-accent-text\)|#e5e5e5|#171717)$/i.test(t['--popup-focus-ring']), `${tag} focus ring ${t['--popup-focus-ring']}`);
  ok(!JSON.stringify(t).includes('3b82f6'), `${tag} blue leaked`);
  // Header word and dot.
  ok(p.header.stText === e.word, `${tag} header word ${JSON.stringify(p.header.stText)} want ${JSON.stringify(e.word)}`);
  const dotColor = { success: d.success, danger: d.danger, icon: d.icon }[e.dot];
  ok(p.header.dotBg === rgb(dotColor), `${tag} dot ${p.header.dotBg} want ${dotColor}`);
  // The word element is hidden while empty, so the dot sits at the header's right padding edge (320 - 1 - 10 - 6 = 303).
  ok(p.header.wordHidden === (e.word === ''), `${tag} word element hidden=${p.header.wordHidden} for word ${JSON.stringify(e.word)}`);
  if (e.word === '') ok(p.header.dotRight === 303, `${tag} dot right edge ${p.header.dotRight}`);
  if (name === 'checking') ok(p.header.label === 'Checking connection', `${tag} hidden label`);
  ok(p.openShown === e.open, `${tag} open row shown=${p.openShown}`);
  // Sync status slot: one line, exact phrase, full message in the tooltip.
  const st = p.status;
  ok(st.text === e.slot, `${tag} slot ${JSON.stringify(st.text)} want ${JSON.stringify(e.slot)}`);
  if (e.titleStarts) ok(typeof st.title === 'string' && st.title.startsWith(e.titleStarts), `${tag} slot title ${JSON.stringify(st.title)}`);
  else ok(st.title === e.title, `${tag} slot title ${JSON.stringify(st.title)} want ${JSON.stringify(e.title)}`);
  ok(st.whiteSpace === 'nowrap' && st.overflow === 'hidden' && st.textOverflow === 'ellipsis', `${tag} slot one-line rules ${st.whiteSpace} ${st.overflow} ${st.textOverflow}`);
  if (e.truncated) ok(st.scrollW > st.clientW, `${tag} long message should be ellipsised`);
  ok(!st.text.includes(' · app '), `${tag} app version`);
  ok(st.role === 'status' && st.live === 'polite', `${tag} slot role`);
  if (e.slot.startsWith('2 active')) ok(st.actColor === rgb(accentHex), `${tag} .act colour ${st.actColor}`);
  ok(st.font.startsWith('ui-monospace') && st.fontSize === '12px', `${tag} slot font`);
  // Copy.
  const slotWords = e.slot.startsWith('2 active') ? ['2 active', '/ 7 total'] : (e.slot ? [e.slot] : []);
  const want = ['RusticDL', ...(e.word ? [e.word] : []), 'Silent download', 'Capture downloads', ...(e.open ? ['Open RusticDL'] : []), 'Sync status', ...slotWords, 'Options'];
  const got = e.slot.startsWith('2 active') ? p.visibleText.map((x) => x.replace(/^\/ 7 total$/, '/ 7 total')) : p.visibleText;
  ok(JSON.stringify(got.join(' ').replace(/\s+/g, ' ')) === JSON.stringify(want.join(' ').replace(/\s+/g, ' ')), `${tag} copy ${JSON.stringify(p.visibleText)}`);
  ok(p.hint === 0 && p.iconOnlyControls === 0, `${tag} hint/icon-only`);
  // Icons and switches.
  for (const [k, i] of Object.entries(p.icons)) ok(i.w === '16px' && i.h === '16px' && i.strokeWidth === '1.6px', `${tag} icon ${k}`);
  ok(JSON.stringify(p.icons['#silent-download-row'].paths) === JSON.stringify(ZAP) && JSON.stringify(p.icons['#extension-enabled-row'].paths) === JSON.stringify(ARROW), `${tag} lucide paths`);
  const on = [e.silentOn !== false, e.captureOn !== false];
  p.switches.forEach((sw, i) => {
    ok(sw.checked === on[i], `${tag} switch ${i} checked=${sw.checked}`);
    const icon = p.icons[i === 0 ? '#silent-download-row' : '#extension-enabled-row'].color;
    if (sw.checked) ok(icon === rgb(accentHex) && sw.trk === rgb(accentHex) && sw.thm === rgb(contrastHex) && sw.thmLeft === '19px', `${tag} switch ${i} on: icon ${icon} track ${sw.trk} thumb ${sw.thm}`);
    else ok(icon === rgb(d.icon) && sw.trk === rgb(d.off) && sw.thm === rgb(d.thumbOff) && sw.thmLeft === '3px', `${tag} switch ${i} off`);
  });
  ok(p.icons['#sync-button'].color === rgb(d.icon) && p.icons['#advanced-button'].color === rgb(d.icon), `${tag} sync/options icon`);
  ok(p.icons['#open-app-button'].color === rgb(d.text) && p.openLabelColor === rgb(d.text) && p.openLabelWeight === '600', `${tag} open icon/label`);
  // Tooltips and names.
  const byId = Object.fromEntries(p.rows.map((r) => [r.id, r]));
  ok(byId['silent-download-row'].title === 'Auto-send without a prompt' && byId['extension-enabled-row'].title === 'Intercept browser downloads', `${tag} row titles`);
  for (const id of ['open-app-button', 'sync-button', 'advanced-button']) if (byId[id]) ok(byId[id].title === null, `${tag} ${id} must have no title`);
  ok(byId['sync-button'].name === 'Sync status' && byId['advanced-button'].name === 'Options' && (!e.open || byId['open-app-button'].name === 'Open RusticDL'), `${tag} names`);
  // Fonts and reduced motion (page is emulated reduced-motion).
  ok(p.popup.fontFamily.startsWith('"Segoe UI Variable"'), `${tag} font ${p.popup.fontFamily}`);
  ok(p.rows.every((r) => r.transition === '0s') && p.switches.every((sw) => sw.trkTransition === '0s' && sw.thmTransition === '0s'), `${tag} reduced motion`);
  // Contrast of what the desktop sends (text 4.5:1, non-text 3:1).
  ok(ratio(rgb(accentHex), rgb(d.surface)) >= 4.5, `${tag} accent text on surface ${ratio(rgb(accentHex), rgb(d.surface)).toFixed(2)}`);
  ok(ratio(rgb(accentHex), rgb(d.hover)) >= 4.5, `${tag} accent text on hover ${ratio(rgb(accentHex), rgb(d.hover)).toFixed(2)}`);
  ok(ratio(rgb(contrastHex), rgb(accentHex)) >= 4.5, `${tag} thumb on track ${ratio(rgb(contrastHex), rgb(accentHex)).toFixed(2)}`);
  ok(ratio(rgb(d.text), rgb(d.hover)) >= 4.5 && ratio(rgb(d.text), rgb(d.surface)) >= 4.5, `${tag} text contrast`);
}

const dist = buildExtension();
const bg = await loadBackground();
const page = await openBrowser(dist);
const accents = presetAccents();
try {
  ok(accents.length === 7 && accents[1].dark === '#e5a63b' && accents[1].light === '#8a5a00', `preset accents parsed from theme_presets.rs: ${JSON.stringify(accents)}`);

  // ---- 7 presets x light/dark x 15 states, with the real background states.
  outer: for (const { preset, dark, light } of accents) {
    for (const mode of ['dark', 'light']) {
      await page.media(mode);
      // Exactly what the desktop DTO sends (src/appearance.rs appearance_settings_dto).
      const appearance = { theme: mode, ...(light ? { accentColorLight: light } : {}), ...(dark ? { accentColorDark: dark } : {}) };
      const accent = mode === 'dark' ? dark : light;
      const before = failures.length;
      for (const name of STATE_NAMES) {
        const state = await bg.state(name, appearance);
        if (!name.startsWith('synthetic')) {
          // The real background sets lastError in every offline/error state.
          const offline = ['host_missing', 'app_missing', 'app_unreachable', 'app_unreachable-fallback-message', 'error-native-host', 'error-enqueue', 'connected-lasterror'].includes(name);
          ok(offline === Boolean(state.lastError), `${preset}/${mode}/${name} real lastError=${JSON.stringify(state.lastError)}`);
        }
        await page.load({ state }); // no FOUC cache: tokens must come from index.ts + state
        const probe = await page.probe();
        checkShot(`${preset}/${mode}/${name}`, name, mode, accent, probe);
      }
      // Interaction states (hover, keyboard focus, updating/disabled).
      const active = await bg.state('connected-active', appearance);
      await page.load({ state: active });
      let b = await page.evaluate("(() => { const r = document.querySelector('#sync-button').getBoundingClientRect(); return [r.x + 60, r.y + r.height / 2]; })()");
      await page.mouse(b[0], b[1]);
      await new Promise((r) => setTimeout(r, 80));
      let p = await page.probe();
      ok(p.rows.find((r) => r.id === 'sync-button').bg === rgb(DEFAULT_TOKENS[mode].hover), `${preset}/${mode} hover bg`);
      await page.mouse(319, 299);
      await page.tab(1);
      p = await page.probe();
      const ring = accent ?? DEFAULT_TOKENS[mode].accent;
      ok(p.focus?.id === 'silent-download-toggle' && p.focus.outlineStyle === 'solid' && p.focus.outlineWidth === '2px' && p.focus.outlineOffset === '2px' && p.focus.outlineColor === rgb(ring), `${preset}/${mode} focus switch ${JSON.stringify(p.focus)}`);
      const off = await bg.state('app_unreachable', appearance);
      await page.load({ state: off });
      await page.tab(3);
      p = await page.probe();
      ok(p.focus?.id === 'open-app-button' && p.focus.outlineStyle === 'solid' && p.focus.outlineWidth === '2px' && p.focus.outlineColor === rgb(ring), `${preset}/${mode} focus open row ${JSON.stringify(p.focus)}`);
      await page.load({ state: off, hangPing: true });
      p = await page.probe();
      ok(['open-app-button', 'sync-button', 'advanced-button'].every((id) => p.rows.find((r) => r.id === id).disabled && p.rows.find((r) => r.id === id).opacity === '0.45') && p.switches.every((sw) => sw.disabled && sw.opacity === '0.45'), `${preset}/${mode} updating disables controls`);
      ok(p.box.height === 285, `${preset}/${mode} updating height ${p.box.height}`);
      if (failures.length > before) break outer;
    }
  }

  // ---- M1: System theme follows the browser's own mode, live.
  if (!failures.length) {
    const ga = accents[1];
    const appearance = { theme: 'system', accentColorLight: ga.light, accentColorDark: ga.dark };
    const state = await bg.state('connected-active', appearance);
    for (const [first, second] of [['dark', 'light'], ['light', 'dark']]) {
      await page.media(first);
      await page.load({ state });
      let p = await page.probe();
      const want = (m) => (m === 'dark' ? ga.dark : ga.light);
      ok(p.tokens['--popup-accent-text'] === want(first) && p.tokens['--popup-accent'] === want(first) && p.tokens['--popup-focus-ring'] === want(first), `system/${first} tokens ${JSON.stringify(p.tokens)}`);
      ok(p.popup.background === rgb(DEFAULT_TOKENS[first].surface), `system/${first} surface ${p.popup.background}`);
      await page.media(second); // flip while the popup is open
      await new Promise((r) => setTimeout(r, 200));
      p = await page.probe();
      ok(p.tokens['--popup-accent-text'] === want(second) && p.tokens['--popup-accent'] === want(second) && p.tokens['--popup-focus-ring'] === want(second), `system ${first}->${second} live tokens ${JSON.stringify(p.tokens)}`);
      ok(p.popup.background === rgb(DEFAULT_TOKENS[second].surface), `system ${first}->${second} live surface ${p.popup.background}`);
      ok(ratio(rgb(p.tokens['--popup-accent-text']), p.popup.background) >= 4.5, `system ${first}->${second} live contrast`);
      ok(p.status.actColor === rgb(want(second)), `system ${first}->${second} live .act ${p.status.actColor}`);
    }
    // Explicit theme ignores the other variant even when the browser disagrees.
    await page.media('dark');
    await page.load({ state: await bg.state('connected-active', { theme: 'light', accentColorLight: ga.light, accentColorDark: ga.dark }) });
    let p = await page.probe();
    ok(p.tokens['--popup-accent'] === ga.light && p.popup.background === rgb(DEFAULT_TOKENS.light.surface), `explicit light under dark browser ${p.tokens['--popup-accent']}`);

    // ---- Old single accentColor (an old desktop sends Blue 400) is ignored: Default tokens apply.
    for (const mode of ['dark', 'light']) {
      await page.media(mode);
      const oldDesktop = { theme: mode, accentColor: '#60a5fa' };
      await page.load({ state: await bg.state('connected-active', oldDesktop), appearance: oldDesktop });
      p = await page.probe();
      ok(p.tokens['--popup-accent'].toLowerCase() === DEFAULT_TOKENS[mode].accent.toLowerCase() && !JSON.stringify(p.tokens).includes('60a5fa'), `old accentColor ignored (${mode}) ${p.tokens['--popup-accent']}`);
    }

    // ---- FOUC: first paint from the cache, popup.js not yet answered (index.ts applies the cache) ...
    for (const mode of ['dark', 'light']) {
      await page.media(mode);
      const cache = { theme: mode, accentColorLight: ga.light, accentColorDark: ga.dark };
      await page.load({ hangMessages: true, appearance: cache, state: {} });
      p = await page.probe();
      ok(p.tokens['--popup-accent'] === (mode === 'dark' ? ga.dark : ga.light), `cache first paint ${mode} ${p.tokens['--popup-accent']}`);
      // ... and appearance-preload.js alone (popup.js blocked): sets the tokens before any module runs.
      await page.load({ blockUrls: ['*popup.js'], appearance: cache, state: {} });
      p = await page.probe();
      ok(p.tokens['--popup-accent'] === (mode === 'dark' ? ga.dark : ga.light) && p.tokens['--popup-accent-text'] === p.tokens['--popup-accent'] && p.tokens['--popup-focus-ring'] === p.tokens['--popup-accent'], `preload alone ${mode} ${JSON.stringify(p.tokens)}`);
      ok(p.tokens['--popup-accent-contrast'] === readable(p.tokens['--popup-accent']), `preload contrast ${mode} ${p.tokens['--popup-accent-contrast']}`);
      // Old cache format (single accentColor, e.g. the former #3b82f6) never reaches a popup token.
      await page.load({ blockUrls: ['*popup.js'], cacheRaw: JSON.stringify({ theme: mode, accentColor: '#3b82f6' }), state: {} });
      p = await page.probe();
      ok(p.tokens['--popup-accent'].toLowerCase() === DEFAULT_TOKENS[mode].accent.toLowerCase(), `preload ignores old cache ${mode} ${p.tokens['--popup-accent']}`);
    }

    // ---- Motion: 140ms without reduced motion.
    await page.media('dark', 'no-preference');
    await page.load({ state: await bg.state('connected-idle', undefined) });
    p = await page.probe();
    ok(p.rows.every((r) => r.transition.split(', ').every((x) => x === '0.14s')) && p.switches.every((sw) => sw.trkTransition === '0.14s' && sw.thmTransition.split(', ').every((x) => x === '0.14s')), `motion 140ms ${JSON.stringify(p.rows.map((r) => r.transition))}`);
  }
} finally {
  await page.close();
}

console.log(`popup browser (${page.chrome}): ${checks} checks, ${failures.length} failures`);
for (const f of failures.slice(0, 25)) console.log(`FAIL ${f}`);
process.exit(failures.length ? 1 : 0);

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
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { buildExtension, CUSTOMIZE_SWATCHES, extRoot, loadBackground, openBrowser, presetAccents, STATE_NAMES } from './popup-harness.mjs';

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
const GEAR = 'M9.671 4.136a2.34 2.34 0 0 1 4.659 0 2.34 2.34 0 0 0 3.319 1.915 2.34 2.34 0 0 1 2.33 4.033 2.34 2.34 0 0 0 0 3.831 2.34 2.34 0 0 1-2.33 4.033 2.34 2.34 0 0 0-3.319 1.915 2.34 2.34 0 0 1-4.659 0 2.34 2.34 0 0 0-3.32-1.915 2.34 2.34 0 0 1-2.33-4.033 2.34 2.34 0 0 0 0-3.831A2.34 2.34 0 0 1 6.35 6.051a2.34 2.34 0 0 0 3.319-1.915';

const MSG_ENQUEUE = 'Choose a download folder in RusticDL settings before sending downloads.';
// Expected popup per state. `slot` and `title` are the exact Atlas phrases; messages are what the
// real background stored in lastError.
const EXPECT = {
  // THEMES.md polish P2: the slot is `N active` only; an idle queue draws nothing.
  'connected-idle': { word: 'Connected', dot: 'success', open: false, slot: '', title: null },
  'connected-active': { word: 'Connected', dot: 'success', open: false, slot: '2 active', title: null },
  checking: { word: '', dot: 'icon', open: false, slot: '', title: null, silentOn: false },
  host_missing: { word: 'Offline', dot: 'danger', open: true, slot: 'Host not installed', titleStarts: 'RusticDL Backend is not registered for Chrome.' },
  app_missing: { word: 'Offline', dot: 'danger', open: true, slot: 'App not running', title: 'RusticDL executable not found.' },
  app_unreachable: { word: 'Unreachable', dot: 'danger', open: true, slot: 'App not running', title: 'RusticDL did not respond on the app transport.' },
  'app_unreachable-fallback-message': { word: 'Unreachable', dot: 'danger', open: true, slot: 'App not running', title: 'RusticDL is not responding. Launch RusticDL and try again.' },
  'error-native-host': { word: 'Error', dot: 'danger', open: false, slot: 'Native host has exited.', title: 'Native host has exited.' },
  'error-enqueue': { word: 'Error', dot: 'danger', open: false, slot: MSG_ENQUEUE, title: MSG_ENQUEUE, truncated: true },
  'connected-lasterror': { word: 'Error', dot: 'danger', open: false, slot: MSG_ENQUEUE, title: MSG_ENQUEUE, truncated: true },
  'capture-off': { word: 'Connected', dot: 'success', open: false, slot: '', title: null, silentOn: false, captureOn: false },
  'silent-off': { word: 'Connected', dot: 'success', open: false, slot: '', title: null, silentOn: false },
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
  // Size: exact, every preset and mode. THEMES.md polish P3 removes the 38px Options row and its
  // 6px gap: 285 -> 241 offline, 241 -> 197 otherwise (round2/renders/results-jobs-polish.json).
  ok(p.box.width === 320, `${tag} width ${p.box.width}`);
  ok(p.bodyWidth === 320, `${tag} .popup-page body width ${p.bodyWidth} want 320`);
  ok(p.box.height === (e.open ? 241 : 197), `${tag} height ${p.box.height} want ${e.open ? 241 : 197}`);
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
  // THEMES.md polish P1: a healthy Connected shows the dot alone, with `Connected` as its tooltip.
  const shownWord = e.word === 'Connected' ? '' : e.word;
  ok(p.header.stText === shownWord, `${tag} header word ${JSON.stringify(p.header.stText)} want ${JSON.stringify(shownWord)}`);
  ok(p.dotTitle === (e.word === 'Connected' ? 'Connected' : null), `${tag} dot title ${JSON.stringify(p.dotTitle)}`);
  const dotColor = { success: d.success, danger: d.danger, icon: d.icon }[e.dot];
  ok(p.header.dotBg === rgb(dotColor), `${tag} dot ${p.header.dotBg} want ${dotColor}`);
  // The word element is hidden while empty, so the dot sits 9px (header gap) left of the 28px gear,
  // which ends at the header's right padding edge: 320 - 1 - 10 - 6 = 303; 303 - 28 - 9 = 266.
  ok(p.header.wordHidden === (shownWord === ''), `${tag} word element hidden=${p.header.wordHidden} for word ${JSON.stringify(shownWord)}`);
  if (shownWord === '') ok(p.header.dotRight === 266, `${tag} dot right edge ${p.header.dotRight}`);
  // THEMES.md polish P3: Options is the header's last child, an icon-only 28px gear with a tooltip and a name.
  const g = p.gear;
  ok(g.parentClass === 'hd' && g.lastInHeader && g.className === 'ic-btn' && g.w === 28 && g.h === 28 && g.right === 303, `${tag} gear box ${JSON.stringify(g)}`);
  ok(g.title === 'Options' && g.ariaLabel === 'Options', `${tag} gear tooltip/name ${g.title} ${g.ariaLabel}`);
  ok(g.bg === 'rgba(0, 0, 0, 0)' && g.color === rgb(d.icon) && g.radius === '6px' && g.borderTop === '0px' && g.transition === '0s', `${tag} gear style ${JSON.stringify(g)}`);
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
  if (e.slot === '2 active') ok(st.actColor === rgb(accentHex), `${tag} .act colour ${st.actColor}`);
  ok(st.font.startsWith('ui-monospace') && st.fontSize === '12px', `${tag} slot font`);
  // Copy.
  const want = ['RusticDL', ...(shownWord ? [shownWord] : []), 'Silent download', 'Capture downloads', ...(e.open ? ['Open RusticDL'] : []), 'Sync status', ...(e.slot ? [e.slot] : [])];
  ok(JSON.stringify(p.visibleText.join(' ').replace(/\s+/g, ' ')) === JSON.stringify(want.join(' ').replace(/\s+/g, ' ')), `${tag} copy ${JSON.stringify(p.visibleText)} want ${JSON.stringify(want)}`);
  // The gear is the only icon-only control, and it carries both a tooltip and an aria-label.
  ok(p.hint === 0 && JSON.stringify(p.iconOnlyControls) === JSON.stringify([{ id: 'advanced-button', title: 'Options', ariaLabel: 'Options' }]), `${tag} hint/icon-only ${JSON.stringify(p.iconOnlyControls)}`);
  // Icons and switches.
  // Row icons draw at 1.6; the header gear keeps the mockup's Lucide stroke of 2 (round2/scripts/make_jobs.py SVG).
  for (const [k, i] of Object.entries(p.icons)) ok(i.w === '16px' && i.h === '16px' && i.strokeWidth === (k === '#advanced-button' ? '2px' : '1.6px'), `${tag} icon ${k} ${i.strokeWidth}`);
  ok(JSON.stringify(p.icons['#advanced-button'].paths) === JSON.stringify([GEAR]), `${tag} gear path`);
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
  ok(!byId['advanced-button'], `${tag} Options row is gone (P3)`);
  for (const id of ['open-app-button', 'sync-button']) if (byId[id]) ok(byId[id].title === null, `${tag} ${id} must have no title`);
  ok(byId['sync-button'].name === 'Sync status' && (!e.open || byId['open-app-button'].name === 'Open RusticDL'), `${tag} names`);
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
  ok(accents.length === 9 && accents[1].dark === '#e5a63b' && accents[1].light === '#8a5a00' && accents[7].preset === 'cerise' && accents[7].dark === '#ff77b4' && accents[7].light === '#b1086b' && accents[8].preset === 'indigo' && accents[8].dark === '#9b8bfc' && accents[8].light === '#41079d', `preset accents parsed from theme_presets.rs: ${JSON.stringify(accents)}`);

  // ---- 9 presets x light/dark x 15 states, with the real background states.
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
      // THEMES.md polish P3: the header gear is now the first tab stop, ringed like the rows.
      ok(p.focus?.id === 'advanced-button' && p.focus.outlineStyle === 'solid' && p.focus.outlineWidth === '2px' && p.focus.outlineOffset === '2px' && p.focus.outlineColor === rgb(ring), `${preset}/${mode} focus gear ${JSON.stringify(p.focus)}`);
      await page.tab(1);
      p = await page.probe();
      ok(p.focus?.id === 'silent-download-toggle' && p.focus.outlineStyle === 'solid' && p.focus.outlineWidth === '2px' && p.focus.outlineOffset === '2px' && p.focus.outlineColor === rgb(ring), `${preset}/${mode} focus switch ${JSON.stringify(p.focus)}`);
      const off = await bg.state('app_unreachable', appearance);
      await page.load({ state: off });
      await page.tab(4);
      p = await page.probe();
      ok(p.focus?.id === 'open-app-button' && p.focus.outlineStyle === 'solid' && p.focus.outlineWidth === '2px' && p.focus.outlineColor === rgb(ring), `${preset}/${mode} focus open row ${JSON.stringify(p.focus)}`);
      await page.load({ state: off, hangPing: true });
      p = await page.probe();
      ok(['open-app-button', 'sync-button'].every((id) => p.rows.find((r) => r.id === id).disabled && p.rows.find((r) => r.id === id).opacity === '0.45') && p.gear.disabled && p.gear.opacity === '0.45' && p.switches.every((sw) => sw.disabled && sw.opacity === '0.45'), `${preset}/${mode} updating disables controls`);
      ok(p.box.height === 241, `${preset}/${mode} updating height ${p.box.height}`);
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

  // ---- B3: Customize accents are contrast-guarded per mode (never adjusted, fall back to Default tokens).
  // Independent of the extension's own guard: 4.5:1 on surface and hover, 3:1 for the thumb.
  const FALLS_BACK = {
    light: ['Blue', 'Cyan', 'Emerald', 'Amber', 'Rose', 'Orange'],
    dark: ['Rose'],
  };
  const customizeRows = [];
  for (const sw of CUSTOMIZE_SWATCHES) {
    for (const mode of ['dark', 'light']) {
      const hex = sw[mode];
      const d = DEFAULT_TOKENS[mode];
      const unsafe = ratio(rgb(hex), rgb(d.surface)) < 4.5 || ratio(rgb(hex), rgb(d.hover)) < 4.5 || ratio(rgb(readable(hex)), rgb(hex)) < 3;
      ok(unsafe === FALLS_BACK[mode].includes(sw.name), `Customize ${sw.name} ${mode} ${hex}: computed unsafe=${unsafe}, table says ${FALLS_BACK[mode].includes(sw.name)}`);
      await page.media(mode);
      const appearance = { theme: mode, accentColorLight: sw.light, accentColorDark: sw.dark };
      await page.load({ state: await bg.state('connected-active', appearance) });
      const probe = await page.probe();
      checkShot(`customize/${sw.name}/${mode}/connected-active`, 'connected-active', mode, unsafe ? undefined : hex, probe);
      // First paint from appearance-preload.js alone applies the same guard.
      await page.load({ blockUrls: ['*popup.js'], appearance, state: {} });
      const pre = await page.probe();
      const want = unsafe ? d.accent : hex;
      ok(pre.tokens['--popup-accent'].toLowerCase() === want.toLowerCase() && pre.tokens['--popup-accent-text'].toLowerCase() === want.toLowerCase(), `customize preload ${sw.name} ${mode} ${pre.tokens['--popup-accent']} want ${want}`);
      customizeRows.push({ swatch: sw.name, mode, hex, kept: !unsafe, accentToken: probe.tokens['--popup-accent'], accentOnSurface: ratio(rgb(hex), rgb(d.surface)).toFixed(2), accentOnHover: ratio(rgb(hex), rgb(d.hover)).toFixed(2), thumb: ratio(rgb(readable(hex)), rgb(hex)).toFixed(2) });
    }
  }
  console.log('customize swatch results (swatch mode hex kept surface hover thumb):');
  for (const r of customizeRows) console.log(`  ${r.swatch.padEnd(8)} ${r.mode.padEnd(5)} ${r.hex} ${r.kept ? 'kept' : 'FALLS BACK'}  ${r.accentOnSurface} ${r.accentOnHover} ${r.thumb}  token ${r.accentToken}`);
  // System theme: the guard runs per mode on every live flip (Amber: dark kept, light falls back).
  {
    const amber = CUSTOMIZE_SWATCHES.find((x) => x.name === 'Amber');
    const appearance = { theme: 'system', accentColorLight: amber.light, accentColorDark: amber.dark };
    const state = await bg.state('connected-active', appearance);
    await page.media('dark');
    await page.load({ state });
    let p = await page.probe();
    ok(p.tokens['--popup-accent'] === amber.dark, `Amber system/dark kept ${p.tokens['--popup-accent']}`);
    await page.media('light');
    await new Promise((r) => setTimeout(r, 200));
    p = await page.probe();
    ok(p.tokens['--popup-accent'].toLowerCase() === DEFAULT_TOKENS.light.accent.toLowerCase() && p.status.actColor === rgb(DEFAULT_TOKENS.light.accent), `Amber system dark->light falls back live ${p.tokens['--popup-accent']} ${p.status.actColor}`);
    await page.media('dark');
    await new Promise((r) => setTimeout(r, 200));
    p = await page.probe();
    ok(p.tokens['--popup-accent'] === amber.dark, `Amber system light->dark kept again ${p.tokens['--popup-accent']}`);
  }

  // ---- B1: Options page appearance (options.html, real build). Atlas 2026-12-10: the Options page uses the same
  // contrast guard as the popup, measured on its own surfaces; an accent that fails falls back to exactly the
  // Options Default #60a5fa (master behaviour), which is also what Default shows.
  const OPTIONS_DEFAULT = '#60a5fa';
  const hexOf = (c) => `#${c.match(/\d+/g).slice(0, 3).map((x) => Number(x).toString(16).padStart(2, '0')).join('')}`;
  const optionsProbe = () => page.evaluate(`(() => {
    const root = document.documentElement;
    const save = getComputedStyle(document.querySelector('#save'));
    const hoverProbe = document.createElement('div');
    hoverProbe.style.background = 'var(--color-row-hover)';
    document.body.append(hoverProbe);
    const hover = getComputedStyle(hoverProbe).backgroundColor;
    hoverProbe.remove();
    return {
      primary: root.style.getPropertyValue('--color-primary'),
      ring: root.style.getPropertyValue('--color-ring'),
      foreground: root.style.getPropertyValue('--color-primary-foreground'),
      dark: root.classList.contains('dark'),
      light: root.classList.contains('light'),
      saveBg: save.backgroundColor,
      saveColor: save.color,
      backdrops: [getComputedStyle(document.querySelector('.options-shell')).backgroundColor, getComputedStyle(document.querySelector('.panel')).backgroundColor, hover],
    };
  })()`);
  // The Options page's own surface, panel and row-hover colours, measured on the real page, equal the guard's constants.
  const OPTIONS_BACKDROPS = { light: ['#f4f4f5', '#ffffff', '#f4f4f5'], dark: ['#0d0d0f', '#0f0f12', '#1d1d20'] };
  // Options: accent >= 4.5 on every Options backdrop, and the "Save settings" label (text) >= 4.5 on the accent.
  const optionsSafe = (hex, mode) => OPTIONS_BACKDROPS[mode].every((b) => ratio(rgb(hex), rgb(b)) >= 4.5) && ratio(rgb(readable(hex)), rgb(hex)) >= 4.5;
  for (const mode of ['light', 'dark']) {
    await page.media(mode);
    await page.load({ page: 'options.html', state: await bg.state('connected-idle', { theme: mode }) });
    const o = await optionsProbe();
    ok(JSON.stringify(o.backdrops.map(hexOf)) === JSON.stringify(OPTIONS_BACKDROPS[mode]), `options ${mode} backdrops measured ${JSON.stringify(o.backdrops.map(hexOf))} want ${JSON.stringify(OPTIONS_BACKDROPS[mode])}`);
  }
  const OPTIONS_FALLS_BACK = { light: ['Cyan', 'Emerald', 'Amber', 'Rose', 'Orange'], dark: ['Rose'] };
  const optionsCases = [
    ['Default', {}, undefined],
    ['Default + old accentColor', { accentColor: '#3b82f6' }, undefined],
    ['Graphite Amber', { accentColorLight: '#8a5a00', accentColorDark: '#e5a63b' }, undefined],
    ['Harbor', { accentColorLight: '#0a6c68', accentColorDark: '#3fc1ba' }, undefined],
    ['Copper', { accentColorLight: '#a44c17', accentColorDark: '#e18b50' }, undefined],
    // L20: the other named presets (incl. the bold themes), read from theme_presets.rs like the popup cases.
    ...accents.filter((a) => ['paper', 'linen', 'moss', 'cerise', 'indigo'].includes(a.preset)).map((a) => [a.preset[0].toUpperCase() + a.preset.slice(1), { accentColorLight: a.light, accentColorDark: a.dark }, undefined]),
    ['Mixer #788cc8 (label 3.29:1)', { accentColorDark: '#788cc8' }, undefined],
    ['Mixer #9f6fcc (label 3.737:1)', { accentColorDark: '#9f6fcc' }, undefined],
    // M-220: kept light accent with the lowest label ratio (4.946:1); the label does not start with "Mixer", so the loop asserts it is kept.
    ['Kept #b235c9 (label 4.946:1)', { accentColorLight: '#b235c9' }, undefined],
    ...CUSTOMIZE_SWATCHES.map((sw) => [`Customize ${sw.name}`, { accentColorLight: sw.light, accentColorDark: sw.dark }, sw.name]),
  ];
  const optionsRows = [];
  const saveRatios = {};
  for (const [label, extra, swatch] of optionsCases) {
    for (const mode of ['dark', 'light']) {
      await page.media(mode);
      const appearance = { theme: mode, ...extra };
      const sent = mode === 'dark' ? extra.accentColorDark : extra.accentColorLight;
      const safe = sent ? optionsSafe(sent, mode) : false;
      if (swatch) ok(!safe === OPTIONS_FALLS_BACK[mode].includes(swatch), `options ${label}/${mode} ${sent}: computed safe=${safe}, table says falls back=${OPTIONS_FALLS_BACK[mode].includes(swatch)}`);
      else if (sent && !label.startsWith('Mixer')) ok(safe, `options ${label}/${mode} ${sent} is a named-preset accent and must be kept`);
      else if (sent) ok(!safe, `options ${label}/${mode} ${sent}: the Save settings label is under 4.5:1, so the accent must fall back`);
      const want = safe ? sent : OPTIONS_DEFAULT;
      await page.load({ page: 'options.html', state: await bg.state('connected-idle', appearance) });
      const o = await optionsProbe();
      ok(o.primary === want && o.ring === want, `options ${label}/${mode} --color-primary ${o.primary} want ${want}`);
      ok(o.saveBg === rgb(want), `options ${label}/${mode} primary button ${o.saveBg} want ${rgb(want)}`);
      ok(o.foreground === readable(want), `options ${label}/${mode} foreground ${o.foreground}`);
      ok(o.dark === (mode === 'dark') && o.light === (mode === 'light'), `options ${label}/${mode} mode classes`);
      ok(o.primary !== '#3b82f6', `options ${label}/${mode} must not be #3b82f6`);
      // M-r3: the "Save settings" label is text, it must be at least 4.5:1 on its own button, whatever is sent.
      const saveRatio = ratio(o.saveColor, o.saveBg);
      ok(saveRatio >= 4.5, `M-r3 Options "Save settings" text ${label}/${mode} ${saveRatio.toFixed(2)}:1 (${o.saveColor} on ${o.saveBg}) must be >= 4.5`);
      saveRatios[`${label}/${mode}`] = saveRatio;
      // First paint: cache + appearance-preload.js alone (options.js blocked) applies the same guard.
      await page.load({ page: 'options.html', blockUrls: ['*options.js'], appearance, state: {} });
      const pre = await optionsProbe();
      ok(pre.primary === want && pre.saveBg === rgb(want), `options preload ${label}/${mode} ${pre.primary} want ${want}`);
      if (sent) optionsRows.push({ label, mode, sent, kept: safe, shown: o.primary, onBackdrops: OPTIONS_BACKDROPS[mode].map((b) => ratio(rgb(sent), rgb(b)).toFixed(2)), thumb: ratio(rgb(readable(sent)), rgb(sent)).toFixed(2) });
    }
  }
  // M-r3, by name: the swatches that failed at 2f5b8cc now show a readable "Save settings" label.
  for (const key of ['Customize Cyan/light', 'Customize Emerald/light', 'Customize Amber/light', 'Customize Orange/light', 'Customize Rose/dark']) {
    ok(saveRatios[key] >= 4.5, `M-r3 Options "Save settings" text ${key} ${saveRatios[key]?.toFixed(2)}:1 >= 4.5`);
  }
  console.log('options "Save settings" text contrast (label on button):');
  for (const [k, v] of Object.entries(saveRatios)) console.log(`  ${k.padEnd(34)} ${v.toFixed(2)}`);
  console.log('options guard results (case mode sent -> shown | ratio on surface, panel, hover | thumb):');
  for (const r of optionsRows) console.log(`  ${r.label.padEnd(20)} ${r.mode.padEnd(5)} ${r.sent} -> ${r.shown} ${r.kept ? 'kept' : 'FALLS BACK'} | ${r.onBackdrops.join(' ')} | ${r.thumb}`);
  console.log('options fallback #60a5fa (what Default shows):');
  for (const mode of ['light', 'dark']) console.log(`  ${mode.padEnd(5)} ${OPTIONS_BACKDROPS[mode].map((b) => ratio(rgb(OPTIONS_DEFAULT), rgb(b)).toFixed(2)).join(' ')} | thumb ${ratio(rgb(readable(OPTIONS_DEFAULT)), rgb(OPTIONS_DEFAULT)).toFixed(2)}`);
  // Default is #60a5fa, the master value, in both modes, and with nothing cached.
  await page.media('light');
  await page.load({ page: 'options.html', blockUrls: ['*options.js'], state: {} });
  ok((await optionsProbe()).primary === '#60a5fa', 'options Default (no cache) is #60a5fa');
  // System theme: Options follows the browser's own mode live (watchColorScheme in options/index.ts),
  // and the guard runs per mode on every flip (Amber: dark kept, light falls back).
  for (const [accents, label] of [[{ accentColorLight: '#8a5a00', accentColorDark: '#e5a63b' }, 'Graphite Amber'], [{ accentColorLight: '#d97706', accentColorDark: '#fbbf24' }, 'Customize Amber']]) {
    for (const [first, second] of [['dark', 'light'], ['light', 'dark']]) {
      const appearance = { theme: 'system', ...accents };
      await page.media(first);
      await page.load({ page: 'options.html', state: await bg.state('connected-idle', appearance) });
      let o = await optionsProbe();
      const wantOf = (m) => { const a = m === 'dark' ? accents.accentColorDark : accents.accentColorLight; return optionsSafe(a, m) ? a : OPTIONS_DEFAULT; };
      ok(o.primary === wantOf(first), `options ${label} system/${first} ${o.primary}`);
      await page.media(second);
      await new Promise((r) => setTimeout(r, 200));
      o = await optionsProbe();
      ok(o.primary === wantOf(second) && o.saveBg === rgb(wantOf(second)) && o.dark === (second === 'dark'), `options ${label} system ${first}->${second} live ${o.primary} ${o.saveBg}`);
    }
  }

  // ---- Toggle rows (Atlas 2026-12-10): the whole row toggles, exactly once; the switch stays the only focus stop.
  {
    await page.media('light');
    const updates = () => page.evaluate('window.__updates');
    const pointOf = (rowId, part) => page.evaluate(`(() => {
      const part = ${JSON.stringify(part)};
      const row = document.querySelector('#${rowId}');
      const el = part === 'switch' ? row.querySelector('.switch') : part === 'icon' ? row.querySelector('.i') : part === 'label' ? row.querySelector('.lbl') : row;
      const r = el.getBoundingClientRect();
      return [part === 'row' ? r.x + 170 : r.x + r.width / 2, r.y + r.height / 2];
    })()`);
    const ROWS = [
      { id: 'silent-download-row', toggle: 'silent-download-toggle', name: 'Silent download', key: 'downloadHandoffMode', flipped: 'ask' },
      { id: 'extension-enabled-row', toggle: 'extension-enabled-toggle', name: 'Capture downloads', key: 'enabled', flipped: false },
    ];
    const withChangeCounter = () => page.evaluate(`(() => { window.__changes = 0; document.querySelectorAll('.pop .switch input').forEach((i) => i.addEventListener('change', () => { window.__changes += 1; })); })()`);
    // Hovering a row (mouse move only) must never toggle it.
    await page.load({ state: await bg.state('connected-active', undefined) });
    for (const row of ROWS) {
      const [hx, hy] = await pointOf(row.id, 'row');
      await page.mouse(hx, hy);
      await new Promise((r) => setTimeout(r, 80));
    }
    ok((await updates()).length === 0, 'hovering toggle rows changes nothing');
    for (const row of ROWS) {
      for (const part of ['row', 'label', 'icon', 'switch']) {
        await page.load({ state: await bg.state('connected-active', undefined) });
        await withChangeCounter();
        const [x, y] = await pointOf(row.id, part);
        await page.click(x, y);
        const u = await updates();
        const changes = await page.evaluate('window.__changes');
        ok(u.length === 1 && u[0][row.key] === row.flipped && changes === 1, `toggle ${row.name}: click on ${part} -> ${u.length} updates, ${changes} change events ${JSON.stringify(u.map((x) => x[row.key]))} (want exactly 1, ${row.key}=${row.flipped})`);
      }
      // Accessible name and focus: the input is named by its row label, the row is not a focus stop.
      await page.load({ state: await bg.state('connected-active', undefined) });
      const a11y = await page.evaluate(`(() => {
        const row = document.querySelector('#${row.id}');
        const input = row.querySelector('input');
        const label = document.getElementById(input.getAttribute('aria-labelledby'));
        return { name: label && label.textContent.trim(), rowTabindex: row.getAttribute('tabindex'), rowRole: row.getAttribute('role'), inputs: row.querySelectorAll('input').length, type: input.type };
      })()`);
      ok(a11y.name === row.name && a11y.rowTabindex === null && a11y.rowRole === null && a11y.inputs === 1 && a11y.type === 'checkbox', `toggle ${row.name} accessible name/focus ${JSON.stringify(a11y)}`);
    }
    // Keyboard: Tab reaches each switch (and nothing else in between), Space and Enter toggle once.
    for (const key of ['space', 'enter']) {
      for (const row of ROWS) {
        await page.load({ state: await bg.state('connected-active', undefined) });
        await withChangeCounter();
        await page.tab(ROWS.indexOf(row) + 2); // +1 for the header gear (P3)
        const focused = await page.evaluate('document.activeElement && document.activeElement.id');
        ok(focused === row.toggle, `toggle keyboard: tab stop ${ROWS.indexOf(row) + 2} is ${focused}, want ${row.toggle}`);
        if (key === 'space') await page.key(' ', 'Space', 32);
        else await page.key('Enter', 'Enter', 13);
        const u = await updates();
        const changes = await page.evaluate('window.__changes');
        ok(u.length === 1 && u[0][row.key] === row.flipped && changes === 1, `toggle ${row.name}: ${key} -> ${u.length} updates, ${changes} change events`);
      }
    }
    // L-r3a: holding a key sends exactly one update (auto-repeat keydowns must not re-toggle).
    for (const [key, code, vk, name] of [['Enter', 'Enter', 13, 'Enter'], [' ', 'Space', 32, 'Space']]) {
      for (const row of ROWS) {
        await page.load({ state: await bg.state('connected-active', undefined) });
        await withChangeCounter();
        await page.tab(ROWS.indexOf(row) + 2); // +1 for the header gear (P3)
        await page.holdKey(key, code, vk, 6);
        const u = await updates();
        const changes = await page.evaluate('window.__changes');
        ok(u.length === 1 && u[0][row.key] === row.flipped && changes === 1, `L-r3a held ${name} on ${row.name}: ${u.length} updates, ${changes} change events (want exactly 1)`);
      }
    }
    // L18: Escape on a focused toggle does not toggle it; Enter and Space still do, a held Enter still sends one.
    for (const row of ROWS) {
      await page.load({ state: await bg.state('connected-active', undefined) });
      await withChangeCounter();
      await page.tab(ROWS.indexOf(row) + 2); // +1 for the header gear (P3)
      ok((await page.evaluate('document.activeElement && document.activeElement.id')) === row.toggle, `L18 ${row.name}: the switch has focus before Escape`);
      const before = await page.evaluate(`document.querySelector('#${row.toggle}').checked`);
      await page.key('Escape', 'Escape', 27);
      await page.holdKey('Escape', 'Escape', 27, 3);
      const u = await updates();
      const changes = await page.evaluate('window.__changes');
      const checked = await page.evaluate(`document.querySelector('#${row.toggle}').checked`);
      ok(u.length === 0 && changes === 0 && checked === before, `L18 Escape on ${row.name}: ${u.length} updates, ${changes} change events, checked ${checked} (want 0, 0, unchanged)`);
      await page.key('Enter', 'Enter', 13);
      let u2 = await updates();
      ok(u2.length === 1 && u2[0][row.key] === row.flipped, `L18 Enter still toggles ${row.name} after Escape: ${u2.length} updates`);
      await page.key(' ', 'Space', 32);
      u2 = await updates();
      ok(u2.length === 2, `L18 Space still toggles ${row.name} after Escape: ${u2.length} updates (want 2)`);
    }
    // Disabled rows stay inert: capture off disables Silent download; "updating" disables both.
    await page.load({ state: await bg.state('capture-off', undefined) });
    await withChangeCounter();
    for (const part of ['row', 'label', 'icon', 'switch']) {
      const [x, y] = await pointOf('silent-download-row', part);
      await page.click(x, y);
    }
    ok((await updates()).length === 0 && (await page.evaluate('window.__changes')) === 0, 'disabled Silent download row (capture off) ignores clicks');
    const stillOff = await page.evaluate("document.querySelector('#silent-download-toggle').checked");
    ok(stillOff === false, 'disabled Silent download row did not change');
    await page.load({ state: await bg.state('connected-active', undefined), hangPing: true });
    await withChangeCounter();
    for (const row of ROWS) for (const part of ['row', 'switch']) {
      const [x, y] = await pointOf(row.id, part);
      await page.click(x, y);
    }
    ok((await updates()).length === 0 && (await page.evaluate('window.__changes')) === 0, 'updating (disabled) rows ignore clicks');
    // Space/Enter on a disabled switch: it cannot take focus, so nothing is sent.
    await page.tab(1);
    await page.key(' ', 'Space', 32);
    await page.key('Enter', 'Enter', 13);
    ok((await updates()).length === 0, 'keyboard does nothing while the rows are disabled');
  }

  // ---- Full theme (design/bold-themes/THEMES.md "Extension: full theme"): the real pages paint the desktop palette.
  {
    const fixture = JSON.parse(readFileSync(join(extRoot, 'scripts/fixtures/theme-palettes.json'), 'utf8'));
    const inlineVars = (names) => `(() => { const st = document.documentElement.style; return Object.fromEntries(${JSON.stringify(names)}.map((n) => [n, st.getPropertyValue(n).trim().toLowerCase()])); })()`;
    const dtoFor = (preset) => {
      const a = accents.find((x) => x.preset === preset);
      const m = fixture.themes[preset];
      return { ...(a.light ? { accentColorLight: a.light } : {}), ...(a.dark ? { accentColorDark: a.dark } : {}), paletteLight: m.light.palette, paletteDark: m.dark.palette };
    };
    ok(Object.keys(fixture.themes).length === 9 && fixture.themes.cerise && fixture.themes.indigo, 'full theme fixture has the 9 presets');
    for (const preset of Object.keys(fixture.themes)) {
      for (const mode of ['light', 'dark']) {
        const want = fixture.themes[preset][mode];
        await page.media(mode);
        const appearance = { theme: mode, ...dtoFor(preset) };
        await page.load({ state: await bg.state('connected-active', appearance) });
        const pv = await page.evaluate(inlineVars(Object.keys(want.popup)));
        ok(JSON.stringify(pv) === JSON.stringify(want.popup), `full theme popup ${preset}/${mode} vars ${JSON.stringify(pv)} want ${JSON.stringify(want.popup)}`);
        const popBg = await page.evaluate("getComputedStyle(document.querySelector('.pop')).backgroundColor");
        ok(popBg === rgb(want.palette.bg), `full theme popup ${preset}/${mode} .pop background ${popBg} want ${want.palette.bg}`);
        const act = await page.evaluate("(() => { const e = document.querySelector('#status-line .act'); return e ? getComputedStyle(e).color : null; })()");
        ok(act === rgb(want.palette.accentText), `full theme popup ${preset}/${mode} #status-line .act color ${act} want ${want.palette.accentText}`);
        await page.load({ page: 'options.html', state: await bg.state('connected-idle', appearance) });
        await new Promise((r) => setTimeout(r, 150));
        const ov = await page.evaluate(inlineVars(Object.keys(want.options)));
        ok(JSON.stringify(ov) === JSON.stringify(want.options), `full theme options ${preset}/${mode} vars ${JSON.stringify(ov)} want ${JSON.stringify(want.options)}`);
        const bodyBg = await page.evaluate('getComputedStyle(document.body).backgroundColor');
        ok(bodyBg === rgb(want.palette.bg), `full theme options ${preset}/${mode} body background ${bodyBg} want ${want.palette.bg}`);
        const save = await page.evaluate("getComputedStyle(document.querySelector('#save')).backgroundColor");
        ok(save === rgb(want.palette.accentText), `full theme options ${preset}/${mode} #save background ${save} want ${want.palette.accentText}`);
      }
    }

    // Fallbacks: no palette from a connected app, an invalid palette, or an accent that fails on its own backdrops -> today's look.
    // (Offline is not a fallback: the last known palette stays, see "offline keeps the last known theme" below.)
    const PALETTE_VARS = Object.keys({ ...fixture.themes.cerise.dark.popup, ...fixture.themes.cerise.dark.options });
    const noPaletteVars = async () => Object.values(await page.evaluate(inlineVars(PALETTE_VARS.filter((n) => !['--popup-accent', '--popup-accent-text', '--popup-focus-ring', '--popup-accent-contrast', '--color-primary', '--color-ring', '--color-primary-foreground', '--color-primary-soft', '--color-accent', '--color-accent-foreground', '--color-selected'].includes(n))))).every((v) => v === '');
    const cerise = dtoFor('cerise');
    const badPalette = { ...cerise.paletteDark, rowsel: 'not-a-colour' };
    const oldCopper = { ...fixture.themes.copper.dark.palette, accentText: '#e08a4f' };
    const fallbackCases = [
      ['accent only (Customize / older desktop)', 'connected-active', { accentColorLight: cerise.accentColorLight, accentColorDark: cerise.accentColorDark }],
      ['invalid palette value', 'connected-active', { ...cerise, paletteDark: badPalette, paletteLight: { ...cerise.paletteLight, bg: '#fff' } }],
      ['accent fails its own pressed row (Copper before the fix)', 'connected-active', { accentColorDark: '#e08a4f', accentColorLight: '#a8501c', paletteDark: oldCopper, paletteLight: { ...fixture.themes.copper.light.palette, accentText: '#a8501c' } }],
    ];
    for (const [label, stateName, extra] of fallbackCases) {
      for (const mode of ['light', 'dark']) {
        await page.media(mode);
        const appearance = { theme: mode, ...extra };
        // The FOUC cache still holds the Cerise palette, so the preload paints it first and the page must clear it.
        const cached = { theme: mode, ...cerise };
        await page.load({ state: await bg.state(stateName, appearance), appearance: cached });
        ok(await noPaletteVars(), `fallback popup ${label} ${mode}: no palette variables inline`);
        const popBg = await page.evaluate("getComputedStyle(document.querySelector('.pop')).backgroundColor");
        ok(popBg === rgb(DEFAULT_TOKENS[mode].surface), `fallback popup ${label} ${mode}: .pop background ${popBg} want today's ${DEFAULT_TOKENS[mode].surface}`);
        await page.load({ page: 'options.html', state: await bg.state(stateName === 'connected-active' ? 'connected-idle' : stateName, appearance), appearance: cached });
        await new Promise((r) => setTimeout(r, 150));
        ok(await noPaletteVars(), `fallback options ${label} ${mode}: no palette variables inline`);
      }
    }
    // A connected app that sends no palette (Customize, an older app) clears the palette AND the page-load cache.
    const cacheOf = async () => JSON.parse(await page.evaluate("localStorage.getItem('rusticdl-appearance')"));
    for (const [pageName, stateName] of [['popup.html', 'connected-active'], ['options.html', 'connected-idle']]) {
      for (const mode of ['light', 'dark']) {
        await page.media(mode);
        const custom = { theme: mode, accentColorLight: cerise.accentColorLight, accentColorDark: cerise.accentColorDark };
        await page.load({ page: pageName, state: await bg.state(stateName, custom), appearance: { theme: mode, ...cerise } });
        await new Promise((r) => setTimeout(r, 150));
        ok(await noPaletteVars(), `connected no-palette ${pageName} ${mode}: variables cleared`);
        const c = await cacheOf();
        ok(c.paletteLight === undefined && c.paletteDark === undefined && c.accentColorDark === cerise.accentColorDark, `connected no-palette ${pageName} ${mode}: page-load cache holds no palette ${JSON.stringify(Object.keys(c))}`);
      }
    }

    // Offline keeps the last known theme (the Options copy says "using last known appearance"): the background
    // answered offline with the palette it stored while connected, the page paints it and does not overwrite the cache.
    for (const stateName of ['app_unreachable', 'app_missing', 'host_missing']) {
      for (const mode of ['light', 'dark']) {
        await page.media(mode);
        const appearance = { theme: mode, ...cerise };
        const want = fixture.themes.cerise[mode];
        for (const [pageName, seeded] of [['popup.html', true], ['popup.html', false], ['options.html', true], ['options.html', false]]) {
          const state = await bg.state(stateName, appearance);
          ok(state.connection === stateName && state.appearanceSettings.paletteDark && state.appearanceSettings.paletteLight, `offline ${stateName}: background state is offline and still holds the palette`);
          await page.load({ page: pageName, state, appearance: seeded ? appearance : undefined });
          await new Promise((r) => setTimeout(r, 150));
          const vars = await page.evaluate(inlineVars(Object.keys(pageName === 'popup.html' ? want.popup : want.options)));
          ok(JSON.stringify(vars) === JSON.stringify(pageName === 'popup.html' ? want.popup : want.options), `offline ${stateName} ${pageName} ${mode} seeded=${seeded}: Cerise variables kept ${JSON.stringify(vars)}`);
          const c = await cacheOf();
          ok(JSON.stringify(c.paletteLight) === JSON.stringify(cerise.paletteLight) && JSON.stringify(c.paletteDark) === JSON.stringify(cerise.paletteDark), `offline ${stateName} ${pageName} ${mode} seeded=${seeded}: page-load cache still holds both palettes`);
        }
      }
    }
    // Going offline after a palette was applied: the page-load cache from the connected visit paints it with no script
    // (preload only), and the offline visit leaves the cache byte for byte as it was.
    {
      await page.media('dark');
      const appearance = { theme: 'dark', ...cerise };
      await page.load({ state: await bg.state('connected-active', appearance), appearance });
      const connectedCache = await page.evaluate("localStorage.getItem('rusticdl-appearance')");
      ok(JSON.parse(connectedCache).paletteDark.accentText === cerise.paletteDark.accentText, 'connected visit wrote the palette to the page-load cache');
      await page.load({ state: await bg.state('app_unreachable', appearance), cacheRaw: connectedCache });
      await new Promise((r) => setTimeout(r, 150));
      ok((await page.evaluate("document.documentElement.style.getPropertyValue('--popup-surface')")) === fixture.themes.cerise.dark.popup['--popup-surface'], 'offline popup keeps the Cerise surface');
      ok((await page.evaluate("localStorage.getItem('rusticdl-appearance')")) === connectedCache, 'offline visit leaves the page-load cache byte for byte as the connected visit wrote it');
    }
    // 'error' (the app answered, a request failed) keeps the theme.
    await page.media('dark');
    await page.load({ state: await bg.state('error-enqueue', { theme: 'dark', ...cerise }) });
    ok((await page.evaluate("document.documentElement.style.getPropertyValue('--popup-surface')")) === fixture.themes.cerise.dark.popup['--popup-surface'], 'error-enqueue keeps the Cerise palette');

    // FOUC preload alone (popup.js / options.js blocked) paints the cached palette.
    for (const mode of ['light', 'dark']) {
      await page.media(mode);
      const appearance = { theme: mode, ...dtoFor('indigo') };
      await page.load({ blockUrls: ['*popup.js'], appearance, state: {} });
      const pv = await page.evaluate(inlineVars(Object.keys(fixture.themes.indigo[mode].popup)));
      ok(JSON.stringify(pv) === JSON.stringify(fixture.themes.indigo[mode].popup), `preload popup indigo/${mode} vars ${JSON.stringify(pv)}`);
      await page.load({ page: 'options.html', blockUrls: ['*options.js'], appearance, state: {} });
      const ov = await page.evaluate(inlineVars(Object.keys(fixture.themes.indigo[mode].options)));
      ok(JSON.stringify(ov) === JSON.stringify(fixture.themes.indigo[mode].options), `preload options indigo/${mode} vars ${JSON.stringify(ov)}`);
      await page.load({ blockUrls: ['*popup.js'], appearance: { theme: mode, ...cerise, paletteDark: badPalette, paletteLight: { ...cerise.paletteLight, bg: 'x' } }, state: {} });
      ok(await noPaletteVars(), `preload popup invalid palette ${mode}: no palette variables`);
    }
  }

  // ---- Polish P4-P13 (design/bold-themes/THEMES.md "Polish"), on the real Options page. IDs stay (HOW-EXTENSION-UI.md).
  {
    const SEARCH = ['m21 21-4.34-4.34'];
    const PLUS = ['M5 12h14', 'M12 5v14'];
    const RESET = ['M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8', 'M3 3v5h5'];
    const OPTION_IDS = ['connection-pill', 'connection-label', 'status', 'save', 'enabled', 'context-menu', 'badge', 'silent',
      ...['filter', 'input', 'add', 'list', 'empty', 'feedback', 'count'].flatMap((x) => [`hosts-${x}`, `exts-${x}`]), 'exts-reset'];
    const optionsPolishProbe = () => page.evaluate(`(() => {
      const $ = (s) => document.querySelector(s);
      const cs = (el) => getComputedStyle(el);
      const shown = (el) => el.getClientRects().length > 0; // laid out (not display:none itself or via an ancestor)
      const paths = (el) => [...el.querySelectorAll('svg path')].map((p) => p.getAttribute('d'));
      const btn = (id) => { const b = $('#' + id); return { cls: b.className, text: b.textContent.trim(), title: b.getAttribute('title'), aria: b.getAttribute('aria-label'), paths: paths(b), display: cs(b).display, gap: cs(b).columnGap, w: b.getBoundingClientRect().width, svg: b.querySelector('svg') ? [cs(b.querySelector('svg')).width, cs(b.querySelector('svg')).height] : null }; };
      const ef = $('#exts-filter');
      const wrapSvg = ef.parentElement.querySelector('svg');
      return {
        missing: ${JSON.stringify(OPTION_IDS)}.filter((id) => !document.getElementById(id)),
        eyebrow: document.querySelectorAll('.eyebrow').length,
        subtitle: document.querySelectorAll('.subtitle').length,
        switchHints: document.querySelectorAll('.switch-row .hint').length,
        switchLabels: [...document.querySelectorAll('.switch-row .label')].map((l) => l.textContent.trim()),
        connection: $('#connection-label').textContent,
        shown: Object.fromEntries(['hosts-count', 'exts-count', 'hosts-hint', 'exts-hint', 'hosts-empty', 'hosts-list', 'hosts-toolbar', 'hosts-filter', 'exts-list', 'exts-filter'].map((id) => [id, shown(document.getElementById(id))])),
        hostsPlaceholder: $('#hosts-input').placeholder,
        extsPlaceholder: $('#exts-input').placeholder,
        filter: { placeholder: ef.placeholder, wrapTag: ef.parentElement.tagName, wrapClass: ef.parentElement.className, pl: cs(ef).paddingLeft, svgPaths: wrapSvg ? paths(ef.parentElement) : [], svgLeft: wrapSvg && cs(wrapSvg).left, svgSize: wrapSvg && [cs(wrapSvg).width, cs(wrapSvg).height], svgColor: wrapSvg && cs(wrapSvg).color, muted: (() => { const t = document.createElement('span'); t.style.color = 'var(--color-muted-foreground)'; document.body.append(t); const c = cs(t).color; t.remove(); return c; })(), svgAria: wrapSvg && wrapSvg.getAttribute('aria-hidden') },
        hostsAdd: btn('hosts-add'),
        extsAdd: btn('exts-add'),
        reset: btn('exts-reset'),
        save: $('#save').textContent.trim(),
        chips: [...document.querySelectorAll('#exts-list .tag-chip')].map((c) => { const r = c.querySelector('.tag-chip-remove'); return [c.querySelector('.tag-chip-label').textContent, r.getAttribute('title'), r.getAttribute('aria-label')]; }),
        iconOnly: [...document.querySelectorAll('button')].filter((b) => shown(b) && !b.textContent.trim() && !b.getAttribute('aria-labelledby')).map((b) => [b.id || b.className, b.getAttribute('title'), b.getAttribute('aria-label')]),
        height: Math.ceil(document.documentElement.scrollHeight),
      };
    })()`);
    for (const mode of ['light', 'dark']) {
      await page.media(mode);
      await page.viewport(900, 800);
      await page.load({ page: 'options.html', state: await bg.state('connected-idle', { theme: mode }) });
      const o = await optionsPolishProbe();
      const tag = `options polish ${mode}`;
      ok(JSON.stringify(o.missing) === '[]', `${tag} every HOW-EXTENSION-UI id is still in the page ${JSON.stringify(o.missing)}`);
      ok(o.eyebrow === 0 && o.subtitle === 0, `${tag} P4/P5 eyebrow ${o.eyebrow} subtitle ${o.subtitle}`);
      ok(o.connection === 'Connected', `${tag} P6 #connection-label ${JSON.stringify(o.connection)}`);
      ok(o.switchHints === 0 && JSON.stringify(o.switchLabels) === JSON.stringify(['Enable browser capture', 'Context menu on links', 'Show toolbar badge', 'Silent handoff']), `${tag} P7 ${o.switchHints} ${JSON.stringify(o.switchLabels)}`);
      ok(!o.shown['hosts-count'] && !o.shown['exts-count'], `${tag} P8 counts hidden ${JSON.stringify(o.shown)}`);
      ok(!o.shown['hosts-hint'] && !o.shown['hosts-empty'] && !o.shown['hosts-list'] && !o.shown['hosts-toolbar'] && !o.shown['hosts-filter'], `${tag} P9 empty host list draws nothing ${JSON.stringify(o.shown)}`);
      ok(o.hostsPlaceholder === 'Add host, e.g. *.cdn.example.com' && o.extsPlaceholder === 'Add extension, e.g. zip', `${tag} P9 placeholders ${o.hostsPlaceholder} | ${o.extsPlaceholder}`);
      ok(!o.shown['exts-hint'] && o.shown['exts-list'] && o.shown['exts-filter'], `${tag} P10 exts hint hidden, list and filter shown ${JSON.stringify(o.shown)}`);
      const f = o.filter;
      ok(f.placeholder === 'Filter' && f.wrapTag === 'SPAN' && f.wrapClass === 'search-wrap' && f.pl === '32px' && JSON.stringify(f.svgPaths) === JSON.stringify(SEARCH) && f.svgLeft === '10px' && f.svgSize.join() === '16px,16px' && f.svgAria === 'true', `${tag} P10 search field ${JSON.stringify(f)}`);
      ok(f.svgColor === f.muted && f.muted === (mode === 'light' ? 'rgb(113, 113, 122)' : 'rgb(161, 161, 170)'), `${tag} P10 search icon is --color-muted-foreground ${f.svgColor} ${f.muted}`);
      // .btn-ic is inline-flex and .ic-only inline-grid; as grid items of .tag-editor-add they compute blockified (flex / grid).
      for (const [k, b] of [['hosts-add', o.hostsAdd], ['exts-add', o.extsAdd]]) {
        ok(b.cls === 'button secondary btn-ic' && b.text === 'Add' && JSON.stringify(b.paths) === JSON.stringify(PLUS) && b.display === 'flex' && b.gap === '6px' && b.svg.join() === '16px,16px', `${tag} P11 #${k} ${JSON.stringify(b)}`);
      }
      const r = o.reset;
      ok(r.cls === 'button secondary ic-only' && r.text === '' && r.title === 'Restore default extensions' && r.aria === 'Restore default extensions' && JSON.stringify(r.paths) === JSON.stringify(RESET) && r.w === 36 && r.display === 'grid', `${tag} P11 #exts-reset ${JSON.stringify(r)}`);
      ok(o.chips.length > 0 && o.chips.every(([v, t, a]) => t === `Remove ${v}` && a === `Remove ${v}`), `${tag} P12 chip remove tooltips ${JSON.stringify(o.chips.slice(0, 3))}`);
      ok(o.chips.some(([v, t]) => v === '7z' && t === 'Remove 7z'), `${tag} P12 'Remove 7z'`);
      ok(o.save === 'Save', `${tag} P13 #save ${JSON.stringify(o.save)}`);
      // Every icon-only control carries a tooltip and an aria-label.
      ok(o.iconOnly.length === o.chips.length + 1 && o.iconOnly.every(([, t, a]) => t && a && t === a), `${tag} icon-only controls ${JSON.stringify(o.iconOnly.filter(([, t, a]) => !t || !a))}`);
      // round2/renders/results-jobs-polish.json: polished Options page is 800 px tall at 900 wide (1018 today).
      ok(o.height === 800, `${tag} page height ${o.height} want 800`);
      // P9 behaviour: the first host brings the list and filter back; removing it collapses them again.
      await page.evaluate(`(() => { const i = document.querySelector('#hosts-input'); i.value = 'example.com'; document.querySelector('#hosts-add').click(); })()`);
      let h = await optionsPolishProbe();
      ok(h.shown['hosts-list'] && h.shown['hosts-toolbar'] && h.shown['hosts-filter'] && !h.shown['hosts-empty'] && !h.shown['hosts-count'], `${tag} P9 one host shows list and filter ${JSON.stringify(h.shown)}`);
      ok(await page.evaluate(`document.querySelector('#hosts-list .tag-chip-remove').getAttribute('title')`) === 'Remove example.com', `${tag} P12 host chip tooltip`);
      await page.evaluate(`document.querySelector('#hosts-list .tag-chip-remove').click()`);
      h = await optionsPolishProbe();
      ok(!h.shown['hosts-list'] && !h.shown['hosts-toolbar'] && !h.shown['hosts-empty'], `${tag} P9 last host removed collapses again ${JSON.stringify(h.shown)}`);
      // Restore defaults still works from the icon-only button (behaviour unchanged).
      await page.evaluate(`(() => { document.querySelector('#exts-list .tag-chip-remove').click(); document.querySelector('#exts-reset').click(); })()`);
      const after = await optionsPolishProbe();
      ok(after.chips.length === o.chips.length, `${tag} #exts-reset restores ${after.chips.length} of ${o.chips.length}`);
      ok(await page.evaluate(`document.querySelector('#exts-feedback').textContent`) === 'Restored default file extensions (not saved yet).', `${tag} #exts-reset feedback`);
    }
    // P6 only shortens the healthy label; offline labels keep their text.
    await page.load({ page: 'options.html', state: await bg.state('app_unreachable', { theme: 'dark' }) });
    ok(await page.evaluate(`document.querySelector('#connection-label').textContent`) === 'RusticDL unreachable — using last known appearance', 'options polish P6 offline label unchanged');
  }
} finally {
  await page.close();
}

// L15: the Firefox build ships the bundled preload, and it runs the shared guard (popup.js / options.js blocked,
// so only appearance-preload.js paints). Unsafe accents fall back exactly as in the Chromium build.
{
  const ffDist = join(extRoot, 'dist/firefox');
  for (const f of ['appearance-preload.js', 'popup.html', 'options.html']) {
    ok(existsSync(join(ffDist, f)), `L15 dist/firefox/${f} exists`);
  }
  const src = existsSync(join(ffDist, 'appearance-preload.js')) ? readFileSync(join(ffDist, 'appearance-preload.js'), 'utf8') : '';
  ok(src.length > 0 && !/^\s*(import|export)\b/m.test(src) && !/\bfrom\s*['"]\.\/accentGuard['"]/.test(src), 'L15 dist/firefox/appearance-preload.js is a bundled classic script (no import/export)');
  ok(/appearance-preload\.js/.test(readFileSync(join(ffDist, 'popup.html'), 'utf8')) && /appearance-preload\.js/.test(readFileSync(join(ffDist, 'options.html'), 'utf8')), 'L15 Firefox popup.html and options.html load appearance-preload.js');
  if (existsSync(join(ffDist, 'appearance-preload.js'))) {
    const fp = await openBrowser(ffDist);
    try {
      const cases = [
        ['Customize Amber', { accentColorLight: '#d97706', accentColorDark: '#fbbf24' }, { light: undefined, dark: '#fbbf24' }, { light: '#60a5fa', dark: '#fbbf24' }],
        ['Customize Rose', { accentColorLight: '#e11d48', accentColorDark: '#fb7185' }, { light: undefined, dark: undefined }, { light: '#60a5fa', dark: '#60a5fa' }],
        ['Graphite Amber', { accentColorLight: '#8a5a00', accentColorDark: '#e5a63b' }, { light: '#8a5a00', dark: '#e5a63b' }, { light: '#8a5a00', dark: '#e5a63b' }],
      ];
      for (const [label, acc, popupWant, optionsWant] of cases) {
        for (const mode of ['light', 'dark']) {
          await fp.media(mode);
          const appearance = { theme: mode, ...acc };
          await fp.load({ blockUrls: ['*popup.js'], appearance, state: {} });
          const t = (await fp.probe()).tokens;
          const want = popupWant[mode] ?? DEFAULT_TOKENS[mode].accent;
          ok(t['--popup-accent'].toLowerCase() === want.toLowerCase(), `L15 firefox popup preload ${label} ${mode}: --popup-accent ${t['--popup-accent']} want ${want}`);
          await fp.load({ page: 'options.html', blockUrls: ['*options.js'], appearance, state: {} });
          const primary = await fp.evaluate("document.documentElement.style.getPropertyValue('--color-primary')");
          ok(primary === optionsWant[mode], `L15 firefox options preload ${label} ${mode}: --color-primary ${primary} want ${optionsWant[mode]}`);
        }
      }
    } finally {
      await fp.close();
    }
  }
}

console.log(`popup browser (${page.chrome}): ${checks} checks, ${failures.length} failures`);
for (const f of failures.slice(0, 25)) console.log(`FAIL ${f}`);
process.exit(failures.length ? 1 : 0);

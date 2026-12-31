/**
 * Real-browser harness for the popup (design/polish-2026-12-10/POPUP-SPEC.md).
 *
 * - Popup states come from the REAL background code: `nativeMessaging.ts` maps a
 *   native-host reply or failure, and `state.ts` stores it, exactly as
 *   `background/index.ts` `refreshConnectionState` does. So `lastError` is set
 *   in every offline/error state, as it is in the product.
 * - The popup itself is the built `dist/chromium/popup.html` + `theme.css` +
 *   `appearance-preload.js` + `popup.js`, loaded in Chrome (headless) over CDP.
 *   Only the browser runtime (`sendMessage`, `storage.onChanged`) is stubbed.
 * - Dependency free: Node + a Chrome/Chromium binary (CHROME_BIN, or
 *   google-chrome/chromium on PATH; GitHub's ubuntu runners have Chrome).
 */
import * as esbuild from 'esbuild';
import { spawn, spawnSync } from 'node:child_process';
import { createServer } from 'node:http';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { delimiter, extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

export const extRoot = fileURLToPath(new URL('..', import.meta.url));
const require = createRequire(import.meta.url);

// ---------------------------------------------------------------- presets

/** Preset accents the desktop sends, read from the Rust source of truth. */
export function presetAccents() {
  const src = readFileSync(join(extRoot, '../../src/theme_presets.rs'), 'utf8');
  const hex = (name) => {
    const m = src.match(new RegExp(`const ${name}: PresetTokens = PresetTokens \\{[\\s\\S]*?accent_text: 0x([0-9A-Fa-f]{6})`));
    if (!m) throw new Error(`theme_presets.rs: ${name} not found`);
    return `#${m[1].toLowerCase()}`;
  };
  return [
    { preset: 'default', dark: undefined, light: undefined },
    ...['GRAPHITE_AMBER', 'HARBOR', 'PAPER', 'LINEN', 'MOSS', 'COPPER', 'CERISE', 'INDIGO'].map((n) => ({
      preset: n.toLowerCase().replace('_', '-'),
      dark: hex(`${n}_DARK`),
      light: hex(`${n}_LIGHT`),
    })),
  ];
}

/**
 * The 8 Customize swatches and the accent the desktop sends for each, as `#rrggbb`
 * (src/appearance.rs `resolve_accent_color`: scale 400 dark / 600 light; Slate is
 * gray 300 / 700). Values are gpui-component 0.5.1 `default-colors.json` (Cargo.lock);
 * the Rust test `extension_dto_sends_each_customize_swatch_hex` pins the same hex.
 */
export const CUSTOMIZE_SWATCHES = [
  { name: 'Blue', dark: '#60a5fa', light: '#2563eb' },
  { name: 'Cyan', dark: '#22d3ee', light: '#0891b2' },
  { name: 'Emerald', dark: '#34d399', light: '#059669' },
  { name: 'Amber', dark: '#fbbf24', light: '#d97706' },
  { name: 'Rose', dark: '#fb7185', light: '#e11d48' },
  { name: 'Violet', dark: '#a78bfa', light: '#7c3aed' },
  { name: 'Orange', dark: '#fb923c', light: '#ea580c' },
  { name: 'Slate', dark: '#d1d5db', light: '#374151' },
];

// ------------------------------------------------- real background states

const queue = (active, total) => ({ total, active, attention: 0, queued: 0, downloading: active, completed: total - active, failed: 0 });

const NATIVE = {
  ok: (q, settings) => ({
    ok: true,
    requestId: 'ping',
    type: 'pong',
    payload: { appState: 'running', appVersion: '0.1.4', connectionState: 'connected', queueSummary: q, extensionSettings: settings },
  }),
  reject: (code, message) => ({ ok: false, requestId: 'r', type: 'rejected', code, message }),
};

/**
 * `[name, kind, run]`. `run(api)` drives the real background functions.
 * kind `real`: reachable through the background. kind `synthetic`: a state the
 * background never produces (offline without `lastError`), kept for rule coverage.
 */
export const STATE_NAMES = [
  'connected-idle',
  'connected-active',
  'checking',
  'host_missing',
  'app_missing',
  'app_unreachable',
  'app_unreachable-fallback-message',
  'error-native-host',
  'error-enqueue',
  'connected-lasterror',
  'capture-off',
  'silent-off',
  'synthetic-host_missing',
  'synthetic-app_unreachable',
  'synthetic-error',
];

export async function loadBackground() {
  const tmp = mkdtempSync(join(tmpdir(), 'popup-bg-'));
  const stub = join(tmp, 'browser-stub.cjs');
  writeFileSync(
    stub,
    'const proxy = new Proxy({}, { get: (_t, key) => globalThis.__browser?.[key] });\n'
      + 'module.exports = proxy;\nmodule.exports.default = proxy;\n',
  );
  const entry = join(tmp, 'entry.ts');
  const abs = (rel) => JSON.stringify(join(extRoot, rel));
  writeFileSync(
    entry,
    `export * from ${abs('src/background/nativeMessaging.ts')};\n`
      + `export * from ${abs('src/background/state.ts')};\n`
      + `export { isErrorResponse, toUserFacingMessage } from ${abs('../../packages/protocol/src/index.ts')};\n`,
  );
  const outfile = join(tmp, 'bg.cjs');
  await esbuild.build({
    entryPoints: [entry],
    bundle: true,
    platform: 'node',
    format: 'cjs',
    outfile,
    logLevel: 'silent',
    plugins: [{ name: 'stub-browser', setup(b) { b.onResolve({ filter: /^\.\/browser$/ }, () => ({ path: stub })); } }],
  });
  if (!globalThis.navigator) {
    globalThis.navigator = { platform: 'Linux x86_64', userAgent: 'Mozilla/5.0 (X11; Linux x86_64) Chrome/156.0' };
  }
  const bg = require(outfile);
  rmSync(tmp, { recursive: true, force: true });

  /** Run one scenario and return the PopupStateResponse the background would store. */
  async function state(name, appearance) {
    const store = {};
    let native = () => NATIVE.ok(queue(0, 7));
    globalThis.__browser = {
      runtime: {
        getManifest: () => ({ version: '0.1.4' }),
        sendNativeMessage: async (_host, _req) => native(),
      },
      storage: {
        local: {
          get: async (key) => {
            if (typeof key === 'string') {
              return key in store ? { [key]: store[key] } : {};
            }
            if (Array.isArray(key)) {
              const out = {};
              for (const k of key) {
                if (k in store) out[k] = store[k];
              }
              return out;
            }
            return { ...store };
          },
          set: async (items) => Object.assign(store, JSON.parse(JSON.stringify(items))),
        },
      },
    };
    // index.ts refreshConnectionState, verbatim in behaviour.
    const refresh = async () => {
      const response = await bg.pingNativeHost();
      if (bg.isErrorResponse(response)) {
        return bg.setHostError(
          response.code,
          response.message || bg.toUserFacingMessage(response.code, response.message),
          bg.connectionForErrorCode(response.code),
        );
      }
      return bg.setLastResult('connected', response);
    };
    const pong = (q, extra = {}) => {
      const r = NATIVE.ok(q);
      r.payload = { ...r.payload, ...extra };
      if (appearance) r.payload.appearanceSettings = appearance;
      return r;
    };
    const baseSettings = (await bg.getExtensionSettings());
    const withSettings = (enabled, auto) => ({ ...baseSettings, enabled, downloadHandoffMode: auto ? 'auto' : 'ask' });
    const connect = async (q, extra) => {
      native = () => pong(q, extra);
      return refresh();
    };
    switch (name) {
      case 'connected-idle': return connect(queue(0, 7), { extensionSettings: withSettings(true, true) });
      case 'connected-active': return connect(queue(2, 7), { extensionSettings: withSettings(true, true) });
      case 'capture-off': return connect(queue(0, 7), { extensionSettings: withSettings(false, false) });
      case 'silent-off': return connect(queue(0, 7), { extensionSettings: withSettings(true, false) });
      case 'checking': {
        await connect(queue(0, 7), { extensionSettings: withSettings(true, true) });
        // Fresh popup state, never pinged: the default `checking` state with cached appearance.
        delete store['popup-state'];
        return bg.getPopupState();
      }
      case 'host_missing':
      case 'synthetic-host_missing':
        await connect(queue(2, 7), { extensionSettings: withSettings(true, true) });
        native = () => { throw new Error('Specified native messaging host not found.'); };
        return withoutError(await refresh(), name.startsWith('synthetic'));
      case 'app_missing':
        await connect(queue(2, 7), { extensionSettings: withSettings(true, true) });
        native = () => NATIVE.reject('APP_NOT_INSTALLED', 'RusticDL executable not found.');
        return refresh();
      case 'app_unreachable':
      case 'synthetic-app_unreachable':
        await connect(queue(2, 7), { extensionSettings: withSettings(true, true) });
        native = () => NATIVE.reject('APP_UNREACHABLE', 'RusticDL did not respond on the app transport.');
        return withoutError(await refresh(), name.startsWith('synthetic'));
      case 'app_unreachable-fallback-message':
        await connect(queue(0, 7), { extensionSettings: withSettings(true, true) });
        native = () => NATIVE.reject('APP_UNREACHABLE', '');
        return refresh();
      case 'error-native-host':
      case 'synthetic-error':
        await connect(queue(2, 7), { extensionSettings: withSettings(true, true) });
        native = () => { throw new Error('Native host has exited.'); };
        return withoutError(await refresh(), name.startsWith('synthetic'));
      case 'error-enqueue':
        await connect(queue(2, 7), { extensionSettings: withSettings(true, true) });
        return bg.setHostError(
          'DESTINATION_NOT_CONFIGURED',
          'Choose a download folder in RusticDL settings before sending downloads.',
          bg.connectionForErrorCode('DESTINATION_NOT_CONFIGURED'),
        );
      case 'connected-lasterror':
        await connect(queue(2, 7), { extensionSettings: withSettings(true, true) });
        return bg.setLastResult('connected', NATIVE.reject('DESTINATION_NOT_CONFIGURED', 'Choose a download folder in RusticDL settings before sending downloads.'));
      default:
        throw new Error(`unknown state ${name}`);
    }
  }
  function withoutError(s, strip) {
    if (!strip) return s;
    const { lastError, ...rest } = s;
    return rest;
  }
  return { state };
}

// ------------------------------------------------------------------ build

export function buildExtension() {
  const r = spawnSync(process.execPath, [join(extRoot, 'scripts/build.mjs')], { cwd: extRoot, encoding: 'utf8' });
  if (r.status !== 0) throw new Error(`build failed:\n${r.stdout}\n${r.stderr}`);
  return join(extRoot, 'dist/chromium');
}

// ----------------------------------------------------------------- chrome

export function findChrome() {
  const names = ['google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser', 'chrome'];
  const candidates = [process.env.CHROME_BIN, ...names.flatMap((n) => (process.env.PATH ?? '').split(delimiter).map((d) => join(d, n)))];
  const found = candidates.find((c) => c && existsSync(c));
  if (!found) throw new Error('No Chrome/Chromium found. Install one or set CHROME_BIN.');
  return found;
}

const MIME = { '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript', '.png': 'image/png', '.json': 'application/json', '.map': 'application/json', '.md': 'text/plain' };

export async function openBrowser(distDir) {
  const server = createServer(async (req, res) => {
    try {
      const p = decodeURIComponent(new URL(req.url, 'http://x').pathname);
      const body = await readFile(join(distDir, p));
      res.writeHead(200, { 'content-type': MIME[extname(p)] || 'application/octet-stream' });
      res.end(body);
    } catch {
      res.writeHead(404);
      res.end();
    }
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const url = `${origin}/popup.html`;

  const profile = mkdtempSync(join(tmpdir(), 'popup-chrome-'));
  const chrome = spawn(findChrome(), [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--hide-scrollbars', '--no-first-run',
    '--remote-debugging-pipe', `--user-data-dir=${profile}`, '--font-render-hinting=none', 'about:blank',
  ], { stdio: ['ignore', 'ignore', 'ignore', 'pipe', 'pipe'] });
  const toChrome = chrome.stdio[3];
  const fromChrome = chrome.stdio[4];
  let nextId = 1;
  const pending = new Map();
  let buf = '';
  fromChrome.on('data', (d) => {
    buf += d.toString('utf8');
    let i;
    while ((i = buf.indexOf('\0')) >= 0) {
      const msg = JSON.parse(buf.slice(0, i));
      buf = buf.slice(i + 1);
      const waiter = msg.id && pending.get(msg.id);
      if (waiter) {
        pending.delete(msg.id);
        msg.error ? waiter.reject(new Error(JSON.stringify(msg.error))) : waiter.resolve(msg.result);
      }
    }
  });
  const send = (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject });
    toChrome.write(`${JSON.stringify({ id, method, params, sessionId })}\0`);
  });
  const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
  const S = (m, p) => send(m, p, sessionId);
  await S('Page.enable');
  await S('Network.enable');
  await S('Runtime.enable');
  await S('Emulation.setDeviceMetricsOverride', { width: 320, height: 300, deviceScaleFactor: 2, mobile: false });
  const version = await send('Browser.getVersion');
  let scriptId = null;

  const page = {
    url,
    chrome: version.product,
    async evaluate(expr) {
      const r = await S('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
      if (r.exceptionDetails) throw new Error(JSON.stringify(r.exceptionDetails));
      return r.result.value;
    },
    async media(scheme, reducedMotion = 'reduce') {
      await S('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }, { name: 'prefers-reduced-motion', value: reducedMotion }] });
    },
    /** Load the popup (or `stub.page`, e.g. `options.html`) with a stubbed runtime; resolves once it has asked for its state. */
    async load(stub) {
      if (scriptId) await S('Page.removeScriptToEvaluateOnNewDocument', { identifier: scriptId });
      ({ identifier: scriptId } = await S('Page.addScriptToEvaluateOnNewDocument', { source: stubSource(stub) }));
      await S('Network.setBlockedURLs', { urls: stub.blockUrls ?? [] });
      await S('Page.navigate', { url: `${origin}/${stub.page ?? 'popup.html'}` });
      const want = stub.blockUrls ? null : (stub.hangMessages ? 'popup_get_state' : 'popup_ping');
      for (let i = 0; want && i < 200; i += 1) {
        const seen = await page.evaluate(`(window.__messages || []).includes(${JSON.stringify(want)})`).catch(() => false);
        if (seen) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await page.evaluate('document.fonts.ready.then(() => new Promise((r) => setTimeout(r, 30)))');
    },
    async mouse(x, y) { await S('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y }); },
    async click(x, y) {
      await S('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
      await S('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
      await S('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
      await new Promise((r) => setTimeout(r, 60));
    },
    /** Hold a key: one keyDown, then `repeats` auto-repeat keyDowns (as the OS sends), then keyUp. */
    async holdKey(key, code, vk, repeats = 5) {
      const text = key === ' ' ? { text: ' ' } : key === 'Enter' ? { text: '\r' } : {};
      await S('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk, ...text });
      for (let i = 0; i < repeats; i += 1) {
        await S('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk, autoRepeat: true, ...text });
      }
      await S('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
      await new Promise((r) => setTimeout(r, 60));
    },
    async key(key, code, vk) {
      await S('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk, ...(key === ' ' ? { text: ' ' } : key === 'Enter' ? { text: '\r' } : {}) });
      await S('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
      await new Promise((r) => setTimeout(r, 60));
    },
    async tab(times) {
      for (let i = 0; i < times; i += 1) {
        await S('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
        await S('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
      }
      await new Promise((r) => setTimeout(r, 60));
    },
    /** Resize the emulated viewport (the popup tests use 320 wide; the Options page is wider). */
    async viewport(width, height) {
      await S('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
    },
    async shotFull(width, height) {
      const r = await S('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width, height, scale: 1 } });
      return Buffer.from(r.data, 'base64');
    },
    async shot(height) {
      const r = await S('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width: 320, height, scale: 1 } });
      return Buffer.from(r.data, 'base64');
    },
    probe: () => page.evaluate(`(${probeFn.toString()})()`),
    async close() {
      const exited = new Promise((r) => chrome.once('exit', r));
      try { await send('Browser.close'); } catch { /* already gone */ }
      chrome.kill();
      await Promise.race([exited, new Promise((r) => setTimeout(r, 3000))]);
      server.close();
      try { rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch { /* temp dir, best effort */ }
    },
  };
  return page;
}

/** Page script: stub the browser runtime and seed the FOUC cache. */
function stubSource(stub) {
  return `(() => {
    const cfg = ${JSON.stringify(stub)};
    try {
      localStorage.clear();
      if (cfg.cacheRaw !== undefined) localStorage.setItem('rusticdl-appearance', cfg.cacheRaw);
      else if (cfg.appearance) localStorage.setItem('rusticdl-appearance', JSON.stringify(cfg.appearance));
    } catch {}
    window.__messages = [];
    window.__updates = [];
    const reply = (msg) => {
      window.__messages.push(msg.type);
      if (msg.type === 'extension_settings_update') window.__updates.push(msg.settings);
      if (cfg.hangMessages || (cfg.hangPing && msg.type === 'popup_ping')) return new Promise(() => {});
      return Promise.resolve(JSON.parse(JSON.stringify(cfg.state)));
    };
    const api = {
      runtime: {
        id: 'popup-render-stub',
        getManifest: () => ({ manifest_version: 3, version: '0.1.4' }),
        // Promise form for the shim, callback form for the real polyfill.
        sendMessage: (msg, cb) => { const p = reply(msg); return typeof cb === 'function' ? void p.then(cb) : p; },
      },
      storage: {
        onChanged: { addListener() {}, removeListener() {}, hasListener: () => false },
        local: { get: async () => ({}), set: async () => {} },
      },
    };
    globalThis.chrome = api;
    globalThis.browser = api;
  })();`;
}

/** Runs inside the page. Everything the §10 checks read, as computed values. */
function probeFn() {
  const $ = (s) => document.querySelector(s);
  const cs = (el) => getComputedStyle(el);
  const rootCs = getComputedStyle(document.documentElement);
  const tok = (n) => rootCs.getPropertyValue(n).trim();
  const pop = $('.pop');
  const r = pop.getBoundingClientRect();
  const visibleText = [];
  const walker = document.createTreeWalker(pop, NodeFilter.SHOW_TEXT);
  while (walker.nextNode()) {
    const n = walker.currentNode;
    const t = n.textContent.trim();
    if (!t) continue;
    const el = n.parentElement;
    if (el.closest('[hidden]') || el.closest('.visually-hidden') || el.closest('svg')) continue;
    visibleText.push(t);
  }
  const rows = [...pop.querySelectorAll('.li')].filter((el) => !el.hidden);
  const svgOf = (sel) => pop.querySelector(`${sel} svg`);
  const focused = document.activeElement;
  const fcs = focused && focused !== document.body ? cs(focused) : null;
  const act = $('#status-line .act');
  const sl = $('#status-line');
  const tokens = {};
  for (const n of ['--popup-surface', '--popup-surface-raised', '--popup-text', '--popup-icon', '--popup-border', '--popup-accent', '--popup-accent-text', '--popup-accent-contrast', '--popup-success', '--popup-danger', '--popup-hover', '--popup-pressed', '--popup-switch-off', '--popup-switch-thumb-off', '--popup-tooltip-bg', '--popup-tooltip-text', '--popup-focus-ring', '--popup-disabled-opacity']) tokens[n] = tok(n);
  const rect = (el) => { const b = el.getBoundingClientRect(); return [b.width, b.height]; };
  return {
    rootClass: document.documentElement.className,
    box: { width: r.width, height: r.height },
    popup: { borderTopWidth: cs(pop).borderTopWidth, borderTopColor: cs(pop).borderTopColor, borderRadius: cs(pop).borderTopLeftRadius, background: cs(pop).backgroundColor, fontFamily: cs(pop).fontFamily },
    header: { height: $('.hd').getBoundingClientRect().height, logo: rect($('.logo')), logoBg: cs($('.logo')).backgroundColor, dot: rect($('#connection-status')), dotRight: $('#connection-status').getBoundingClientRect().right, wordHidden: $('#connection-word').hidden, dotBg: cs($('#connection-status')).backgroundColor, stText: $('.st').innerText.trim(), label: $('#connection-status-label').textContent, wordColor: cs($('.st')).color },
    rows: rows.map((el) => ({ id: el.id, minHeight: cs(el).minHeight, pl: cs(el).paddingLeft, pr: cs(el).paddingRight, radius: cs(el).borderTopLeftRadius, h: el.getBoundingClientRect().height, bg: cs(el).backgroundColor, color: cs(el).color, opacity: cs(el).opacity, title: el.getAttribute('title'), transition: cs(el).transitionDuration, disabled: el.disabled ?? null, labelH: (el.querySelector('.lbl') || el).getBoundingClientRect().height, name: el.getAttribute('aria-labelledby') ? document.getElementById(el.getAttribute('aria-labelledby')).textContent : el.textContent.trim() })),
    rule: { height: cs($('.rule')).height, bg: cs($('.rule')).backgroundColor },
    switches: [...pop.querySelectorAll('.switch')].map((sw) => ({ w: sw.getBoundingClientRect().width, h: sw.getBoundingClientRect().height, opacity: cs(sw).opacity, title: sw.getAttribute('title'), checked: sw.querySelector('input').checked, disabled: sw.querySelector('input').disabled, trk: cs(sw.querySelector('.trk')).backgroundColor, thm: cs(sw.querySelector('.thm')).backgroundColor, thmLeft: cs(sw.querySelector('.thm')).left, thmSize: rect(sw.querySelector('.thm')), trkTransition: cs(sw.querySelector('.trk')).transitionDuration, thmTransition: cs(sw.querySelector('.thm')).transitionDuration })),
    icons: Object.fromEntries(['#silent-download-row', '#extension-enabled-row', '#open-app-button', '#sync-button', '#advanced-button'].map((s) => { const i = svgOf(s); const c = cs(i); return [s, { w: c.width, h: c.height, strokeWidth: c.strokeWidth, color: c.color, paths: [...i.querySelectorAll('path')].map((p) => p.getAttribute('d')) }]; })),
    gear: (() => {
      const b = $('#advanced-button');
      const c = cs(b);
      const box = b.getBoundingClientRect();
      return { parentClass: b.parentElement.className, lastInHeader: $('.hd').lastElementChild === b, className: b.className, w: box.width, h: box.height, right: box.right, title: b.getAttribute('title'), ariaLabel: b.getAttribute('aria-label'), bg: c.backgroundColor, color: c.color, radius: c.borderTopLeftRadius, borderTop: c.borderTopWidth, disabled: b.disabled, opacity: c.opacity, transition: c.transitionDuration };
    })(),
    dotTitle: $('#connection-status').getAttribute('title'),
    openShown: !$('#open-app-button').hidden,
    openLabelColor: cs($('#open-app-button span')).color,
    openLabelWeight: cs($('#open-app-button span')).fontWeight,
    status: { text: sl.textContent, title: sl.getAttribute('title'), clientW: sl.clientWidth, scrollW: sl.scrollWidth, whiteSpace: cs(sl).whiteSpace, overflow: cs(sl).overflowX, textOverflow: cs(sl).textOverflow, actColor: act ? cs(act).color : null, color: cs(sl).color, font: cs(sl).fontFamily, fontSize: cs(sl).fontSize, role: sl.getAttribute('role'), live: sl.getAttribute('aria-live') },
    visibleText,
    focus: fcs ? { id: focused.id, tag: focused.tagName, outlineStyle: fcs.outlineStyle, outlineWidth: fcs.outlineWidth, outlineColor: fcs.outlineColor, outlineOffset: fcs.outlineOffset } : null,
    tokens,
    hint: document.querySelectorAll('.hint').length,
    iconOnlyControls: [...pop.querySelectorAll('button, input')].filter((el) => !el.getAttribute('aria-labelledby') && !el.textContent.trim()).map((el) => ({ id: el.id, title: el.getAttribute('title'), ariaLabel: el.getAttribute('aria-label') })),
    messages: window.__messages || [],
    bodyWidth: document.body.getBoundingClientRect().width,
  };
}

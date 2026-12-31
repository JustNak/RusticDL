/**
 * Storage-churn + latency bench for background state / native ping paths.
 * Fails if setLastResult or popup-boot storage ops regress above budgets.
 * Run: node ./scripts/bench-extension-state.mjs
 */
import * as esbuild from 'esbuild';
import { createRequire } from 'module';
import { mkdtempSync, writeFileSync, rmSync } from 'fs';
import { join } from 'path';
import { tmpdir } from 'os';
import { fileURLToPath } from 'url';
import { performance } from 'perf_hooks';

const root = fileURLToPath(new URL('..', import.meta.url));
const tmp = mkdtempSync(join(tmpdir(), 'rusticdl-bench-'));
const browserStub = join(tmp, 'browser-stub.js');
const storage = new Map();
const nativeLatencies = [];

writeFileSync(
  browserStub,
  `
const storage = globalThis.__storage;
const api = {
  storage: { local: {
    async get(key) {
      globalThis.__storageOps += 1;
      if (Array.isArray(key)) {
        const out = {};
        for (const k of key) out[k] = storage.get(k);
        return out;
      }
      if (key && typeof key === 'object') {
        const out = {};
        for (const k of Object.keys(key)) out[k] = storage.get(k);
        return out;
      }
      return { [key]: storage.get(key) };
    },
    async set(obj) {
      globalThis.__storageOps += 1;
      for (const [k, v] of Object.entries(obj)) storage.set(k, v);
    },
  }},
  runtime: {
    getManifest() { return { version: '0.1.4' }; },
    async sendNativeMessage(_n, req) {
      const t0 = performance.now();
      await new Promise((r) => setTimeout(r, 1));
      globalThis.__nativeLatencies.push(performance.now() - t0);
      return {
        ok: true,
        requestId: req.requestId || 'x',
        type: 'pong',
        payload: {
          appState: 'running',
          appVersion: '0.1.4',
          connectionState: 'connected',
          queueSummary: { total: 0, active: 0, attention: 0, queued: 0, downloading: 0, completed: 0, failed: 0 },
          extensionSettings: {
            enabled: true, downloadHandoffMode: 'ask', contextMenuEnabled: true,
            showProgressAfterHandoff: true, showBadgeStatus: true, excludedHosts: [],
            ignoredFileExtensions: [], capturedFileExtensions: ['zip'], downloadCaptureDebugLogging: false,
          },
          appearanceSettings: { theme: 'dark', accentColorLight: '#2563eb', accentColorDark: '#60a5fa' },
        },
      };
    },
  },
};
module.exports = api;
module.exports.default = api;
`,
);

globalThis.__storage = storage;
globalThis.__storageOps = 0;
globalThis.__nativeLatencies = nativeLatencies;
Object.defineProperty(globalThis, 'navigator', {
  value: { userAgent: 'Mozilla/5.0 Chrome/140', platform: 'Linux' },
  configurable: true,
});
Object.defineProperty(globalThis, 'crypto', {
  value: { randomUUID: () => '00000000-0000-4000-8000-000000000001' },
  configurable: true,
});

const require = createRequire(import.meta.url);
async function load(entry) {
  const outfile = join(tmp, `${entry.replace(/[\\/]/g, '_')}.cjs`);
  await esbuild.build({
    entryPoints: [join(root, entry)],
    bundle: true,
    platform: 'node',
    format: 'cjs',
    outfile,
    logLevel: 'silent',
    plugins: [{
      name: 'stub-browser',
      setup(build) {
        build.onResolve({ filter: /^\.\/browser$/ }, () => ({ path: browserStub }));
        build.onResolve({ filter: /^webextension-polyfill$/ }, () => ({ path: browserStub }));
      },
    }],
  });
  return require(outfile);
}

function stats(arr) {
  const s = [...arr].sort((a, b) => a - b);
  const mean = s.reduce((a, b) => a + b, 0) / s.length;
  return {
    n: s.length,
    mean: +mean.toFixed(3),
    p50: +s[Math.floor(s.length * 0.5)].toFixed(3),
    p95: +s[Math.floor(s.length * 0.95)].toFixed(3),
    min: +s[0].toFixed(3),
    max: +s[s.length - 1].toFixed(3),
  };
}

const state = await load('src/background/state.ts');
const native = await load('src/background/nativeMessaging.ts');

const RUNS = 25;
const setLastOps = [];
const getOps = [];
const bootOps = [];
const setLastMs = [];
const bootMs = [];

const samplePong = {
  ok: true,
  requestId: 'r',
  type: 'pong',
  payload: {
    appState: 'running',
    appVersion: '0.1.4',
    connectionState: 'connected',
    queueSummary: {
      total: 1, active: 1, attention: 0, queued: 0, downloading: 1, completed: 0, failed: 0,
    },
    extensionSettings: {
      enabled: true, downloadHandoffMode: 'ask', contextMenuEnabled: true,
      showProgressAfterHandoff: true, showBadgeStatus: true, excludedHosts: [],
      ignoredFileExtensions: [], capturedFileExtensions: ['zip'], downloadCaptureDebugLogging: false,
    },
    appearanceSettings: {
      theme: 'dark', accentColorLight: '#2563eb', accentColorDark: '#60a5fa',
    },
  },
};

for (let i = 0; i < RUNS; i += 1) {
  globalThis.__storageOps = 0;
  let t0 = performance.now();
  await state.getPopupState();
  getOps.push(globalThis.__storageOps);

  globalThis.__storageOps = 0;
  t0 = performance.now();
  await state.setLastResult('connected', samplePong);
  setLastMs.push(performance.now() - t0);
  setLastOps.push(globalThis.__storageOps);

  globalThis.__storageOps = 0;
  t0 = performance.now();
  await state.getPopupState();
  await native.pingNativeHost();
  await state.setLastResult('connected', samplePong);
  bootMs.push(performance.now() - t0);
  bootOps.push(globalThis.__storageOps);
}

const report = {
  getPopupState_storageOps: stats(getOps),
  setLastResult_storageOps: stats(setLastOps),
  popupBoot_storageOps: stats(bootOps),
  setLastResult_ms: stats(setLastMs),
  popupBoot_ms: stats(bootMs),
  heapUsedMB: +(process.memoryUsage().heapUsed / 1024 / 1024).toFixed(2),
};

console.log(JSON.stringify(report, null, 2));

// Budgets: master did ~10 ops/setLastResult and ~14/boot. Stay well under that.
const maxSetLast = Math.max(...setLastOps);
const maxBoot = Math.max(...bootOps);
const maxGet = Math.max(...getOps);
let failed = 0;
function budget(name, value, limit) {
  if (value <= limit) {
    console.log(`  ok  ${name}: ${value} <= ${limit}`);
  } else {
    failed += 1;
    console.error(`  FAIL ${name}: ${value} > ${limit}`);
  }
}
console.log('\nStorage budgets\n');
budget('getPopupState ops (steady)', maxGet, 2);
budget('setLastResult ops', maxSetLast, 3);
budget('popup boot (get+ping+setLast) ops', maxBoot, 5);

rmSync(tmp, { recursive: true, force: true });
if (failed > 0) process.exit(1);
console.log(`\nbench budgets: ${3 - failed} passed, ${failed} failed`);

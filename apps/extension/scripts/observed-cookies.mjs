/**
 * Cookie handoff through the real capture coordinator: the events Chromium
 * fires for a download go in, and the native-messaging payload comes out.
 * Run from `test-capture-security.mjs`.
 */
import { readFileSync } from 'fs';
import { join } from 'path';

const UA = 'Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0 Safari/537.36';
const SIZE = 8 * 1024 * 1024;
const SETTINGS = {
  enabled: true,
  downloadHandoffMode: 'auto',
  excludedHosts: [],
  ignoredFileExtensions: [],
  capturedFileExtensions: ['zip', 'bin'],
};

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

function pathMatches(path, scope = '/') {
  return scope === '/' || path === scope || path.startsWith(scope.endsWith('/') ? scope : `${scope}/`);
}

/** A cookie jar that answers like Chromium's `cookies.getAll`. */
function jarLookup(cookies, query) {
  if (query.url) {
    const url = new URL(query.url);
    return cookies.filter((c) => c.domain === url.hostname && pathMatches(url.pathname, c.path));
  }
  // Chromium stores IPv6 hosts with their brackets.
  return cookies.filter((c) => c.domain === query.domain);
}

let nextId = 1;

/**
 * scenario: {
 *   jar: [{ name, value, sameSite, path, domain }],
 *   incognito, stores, jarError,
 *   top,                       // URL of the tab's top-level page
 *   requests: [{ type, initiator, frameId, hops: [[url, cookie|null]] }],
 *   url, finalUrl, referrer,
 * }
 */
async function capture(app, scenario) {
  const sent = [];
  const store = {};
  const area = {
    async get(key) { return typeof key === 'string' ? { [key]: store[key] } : { ...store }; },
    async set(items) { Object.assign(store, items); },
    async remove() {},
  };
  const incognito = scenario.incognito === true;
  const tabId = incognito ? 20 : 10;
  const jar = scenario.jar ?? [];
  globalThis.__browser = {
    runtime: {
      id: 'ext',
      getManifest: () => ({ version: '0.1.4' }),
      getURL: (path) => `chrome-extension://ext/${path}`,
      async sendNativeMessage(_host, request) {
        sent.push(request);
        return {
          protocolVersion: request.protocolVersion,
          ok: true,
          requestId: request.requestId,
          type: 'accepted',
          payload: { status: 'queued', jobId: 'j1', appState: 'running' },
        };
      },
    },
    storage: { local: area, session: area },
    downloads: {
      async pause() {},
      async resume() {},
      async cancel() {},
      async removeFile() {},
      async erase({ id }) { return [id]; },
      async search() { return []; },
      async download() { return 99; },
    },
    tabs: {
      async get(id) {
        if (id === 10) return { id, incognito: false, url: scenario.top };
        if (id === 20) return { id, incognito: true, url: scenario.top };
        throw new Error('No tab');
      },
      async query() {
        return [{ id: 10, incognito: false }, { id: 20, incognito: true }];
      },
    },
    cookies: {
      async getAllCookieStores() {
        return scenario.stores ?? [{ id: '0', tabIds: [10] }, { id: '1', tabIds: [20] }];
      },
      async getAll(query) {
        if (scenario.jarError) throw new Error('jar unavailable');
        const wanted = incognito ? '1' : '0';
        const used = query.storeId ?? '0';
        if (used !== wanted) {
          return jarLookup(jar.map((c) => ({ ...c, value: 'OTHER-PROFILE' })), query);
        }
        return jarLookup(jar, query).map((c) => ({ hostOnly: true, path: '/', storeId: used, ...c }));
      },
    },
  };
  app.resetCaptureCoordinatorForTests();
  app.resetRequestAuthForTests?.();
  app.resetDownloadRedirectsForTests?.();

  for (const request of scenario.requests ?? []) {
    const requestId = String(nextId++);
    const type = request.type ?? 'main_frame';
    const frameId = request.frameId ?? (type === 'sub_frame' ? 5 : 0);
    const base = {
      requestId,
      type,
      tabId,
      frameId,
      parentFrameId: frameId > 0 ? 0 : -1,
      frameType: frameId > 0 ? 'sub_frame' : 'outermost_frame',
      method: 'GET',
      ...(request.initiator ? { initiator: request.initiator } : {}),
    };
    request.hops.forEach(([url, cookie], index) => {
      const requestHeaders = type === 'other' ? [] : [
        { name: 'User-Agent', value: UA },
        ...(cookie ? [{ name: 'Cookie', value: cookie }] : []),
      ];
      app.onChromiumBeforeSendHeaders({ ...base, url, requestHeaders });
      const next = request.hops[index + 1]?.[0];
      if (next) {
        app.onChromiumHeadersReceived({ ...base, url, statusCode: 302, responseHeaders: [{ name: 'Location', value: next }] }, SETTINGS);
        app.followCaptureRedirect(url, next, undefined, 'GET');
        app.onChromiumBeforeRedirect?.({ ...base, url, redirectUrl: next });
      } else {
        const responseHeaders = request.page
          ? [{ name: 'Content-Type', value: 'text/html' }]
          : [
            { name: 'Content-Type', value: 'application/zip' },
            { name: 'Content-Disposition', value: 'attachment; filename="export.zip"' },
            { name: 'Content-Length', value: String(SIZE) },
          ];
        app.onChromiumHeadersReceived({ ...base, url, statusCode: 200, responseHeaders }, SETTINGS);
      }
    });
  }
  if (!scenario.noWait) await tick();
  await app.onDownloadCreated({
    id: nextId++,
    url: scenario.url,
    finalUrl: scenario.finalUrl ?? scenario.url,
    referrer: scenario.referrer ?? '',
    filename: '/home/u/Downloads/export.zip',
    mime: 'application/zip',
    totalBytes: SIZE,
    fileSize: SIZE,
    bytesReceived: 0,
    state: 'in_progress',
    incognito,
    startTime: new Date().toISOString(),
  }, SETTINGS);
  await tick();
  return sent.map((request) => request.payload);
}

function summary(payloads) {
  if (payloads.length !== 1) return `${payloads.length} handoffs`;
  const auth = payloads[0].handoffAuth ?? {};
  const top = (auth.headers ?? []).filter((h) => h.name.toLowerCase() === 'cookie').map((h) => h.value);
  const entries = (auth.originAuth ?? []).map((entry) =>
    `${entry.origin} ${entry.headers.map((h) => `${h.name}=[${h.value}]`).join(' ')}`);
  return [payloads[0].url, `cookie=[${top.join('|')}]`, ...entries].join(' ; ');
}

export async function runObservedCookieTests({ app, assert, root, setUserAgent }) {
  setUserAgent(UA);
  console.log('\nObserved Cookie headers are the truth\n');
  const check = (name, got, want) => {
    assert(name, got === want);
    if (got !== want) console.error(`       got  ${got}\n       want ${want}`);
  };
  const run = async (name, scenario, want) => check(name, summary(await capture(app, scenario)), want);

  const B = 'https://bank.com';
  const E = 'https://evil.com';
  const jar = [
    { name: 'sid', value: 'STRICT', sameSite: 'strict', domain: 'bank.com' },
    { name: 'pref', value: 'lax', sameSite: 'lax', domain: 'bank.com' },
  ];
  const strictOnly = [jar[0]];
  const none = (url) => `${url} ; cookie=[]`;
  const some = (url, origin, cookie, extra = '') =>
    `${url} ; cookie=[${cookie}] ; ${origin} Cookie=[${cookie}]${extra}`;
  const marked = (names) => ` X-RusticDL-Strict-Cookies=[${names}]`;
  const seen = (origins) => ` X-RusticDL-Seen-Hops=[${origins}]`;
  const visit = (url, cookie) => ({ page: true, hops: [[url, cookie]] });
  const file = `${B}/export.zip`;

  // new-5
  const dl = 'https://dl.a5.com';
  await run('r3_n5_sibling_subdomain_keeps_strict_cookie', {
    jar: [{ ...jar[0], domain: 'dl.a5.com' }],
    requests: [{ initiator: 'https://www.a5.com', hops: [[`${dl}/f.zip`, 'sid=STRICT']] }],
    url: `${dl}/f.zip`,
    referrer: 'https://www.a5.com/',
  }, some(`${dl}/f.zip`, dl, 'sid=STRICT', marked('sid')));
  await run('r3_n5_no_referrer_keeps_strict_cookie', {
    jar,
    requests: [{ initiator: B, hops: [[file, 'sid=STRICT; pref=lax']] }],
    url: file,
  }, some(file, B, 'sid=STRICT; pref=lax', marked('sid')));
  await run('r3_n5_typed_url_keeps_strict_cookie', {
    jar,
    requests: [{ hops: [[file, 'sid=STRICT; pref=lax']] }],
    url: file,
  }, some(file, B, 'sid=STRICT; pref=lax', marked('sid')));
  await run('r3_n5_crossing_chrome_followed_keeps_strict_cookie', {
    jar,
    requests: [{ initiator: B, hops: [[`${B}/go`, 'sid=STRICT; pref=lax'], [`${E}/hop`, null], [file, 'sid=STRICT; pref=lax']] }],
    url: `${B}/go`,
    finalUrl: file,
    referrer: `${B}/`,
  }, some(`${B}/go`, B, 'sid=STRICT; pref=lax', marked('sid') + seen(E)));
  await run('r3_n5_observed_header_is_sent_verbatim', {
    jar,
    requests: [{ initiator: B, hops: [[file, 'pref=lax']] }],
    url: file,
    referrer: `${B}/`,
  }, some(file, B, 'pref=lax'));

  // Security M1 in incognito
  await run('r3_sec_m1_incognito_sends_no_cached_cookie', {
    jar: strictOnly,
    incognito: true,
    requests: [visit(`${B}/home`, 'sid=STRICT'), { initiator: E, hops: [[file, null]] }],
    url: file,
    referrer: `${E}/`,
  }, none(file));
  await run('r3_sec_m1_incognito_without_store_sends_no_cached_cookie', {
    jar: strictOnly,
    incognito: true,
    stores: [{ id: '0' }, { id: '1' }],
    requests: [visit(`${B}/home`, 'sid=STRICT'), { initiator: E, hops: [[file, null]] }],
    url: file,
    referrer: `${E}/`,
  }, none(file));
  await run('r3_sec_m1_incognito_marks_strict_cookie', {
    jar,
    incognito: true,
    requests: [{ initiator: B, hops: [[file, 'sid=STRICT; pref=lax']] }],
    url: file,
    referrer: `${B}/`,
  }, some(file, B, 'sid=STRICT; pref=lax', marked('sid')));
  await run('r3_sec_m1_incognito_unknown_store_marks_every_cookie', {
    jar,
    incognito: true,
    stores: [{ id: '0' }, { id: '1' }],
    requests: [{ initiator: B, hops: [[file, 'sid=STRICT; pref=lax']] }],
    url: file,
    referrer: `${B}/`,
  }, some(file, B, 'sid=STRICT; pref=lax', marked('sid; pref')));
  await run('r3_sec_m1_incognito_hidden_headers_use_private_store', {
    jar,
    incognito: true,
    requests: [{ type: 'other', initiator: B, hops: [[file, null]] }],
    url: file,
    referrer: `${B}/page`,
  }, some(file, B, 'sid=STRICT; pref=lax', marked('sid')));
  await run('r3_sec_m1_same_url_seen_earlier_is_not_reused', {
    jar: strictOnly,
    incognito: true,
    requests: [visit(file, 'sid=STRICT'), { initiator: E, hops: [[file, null]] }],
    url: file,
    referrer: `${E}/`,
  }, none(file));

  // Unmatched cookies
  await run('r3_sec_l2_nameless_cached_cookie_not_sent', {
    jar: [{ name: '', value: 'SECRETVALUE', sameSite: 'strict', domain: 'bank.com' }],
    requests: [visit(`${B}/home`, 'SECRETVALUE'), { initiator: E, hops: [[file, null]] }],
    url: file,
    referrer: `${E}/`,
  }, none(file));
  await run('r3_sec_l2_deleted_cached_cookie_not_sent', {
    jar: [],
    requests: [visit(`${B}/home`, 'tok=STRICT'), { initiator: E, hops: [[file, null]] }],
    url: file,
    referrer: `${E}/`,
  }, none(file));
  const V6 = 'http://[::1]:8080';
  await run('r3_sec_l2_ipv6_path_cached_cookie_not_sent', {
    jar: [{ name: 'ps', value: 'STRICT', sameSite: 'strict', path: '/acct', domain: '[::1]' }],
    requests: [visit(`${V6}/acct/home`, 'ps=STRICT'), { initiator: 'http://evil.com', hops: [[`${V6}/export.zip`, null]] }],
    url: `${V6}/export.zip`,
    referrer: 'http://evil.com/',
  }, none(`${V6}/export.zip`));
  await run('r3_low_ipv6_path_strict_cookie_is_marked', {
    jar: [{ name: 'ps', value: 'STRICT', sameSite: 'strict', path: '/acct', domain: '[::1]' }],
    requests: [{ initiator: V6, hops: [[`${V6}/go`, null], [`${V6}/acct/next`, 'ps=STRICT'], [`${V6}/export.zip`, null]] }],
    url: `${V6}/go`,
    finalUrl: `${V6}/export.zip`,
    referrer: `${V6}/`,
  }, some(`${V6}/go`, V6, 'ps=STRICT', marked('ps')));
  await run('r3_sec_l2_nameless_strict_cookie_is_marked', {
    jar: [{ name: '', value: 'SECRETVALUE', sameSite: 'strict', domain: 'bank.com' }, jar[1]],
    requests: [{ initiator: B, hops: [[file, 'SECRETVALUE; pref=lax']] }],
    url: file,
    referrer: `${B}/`,
  }, some(file, B, 'SECRETVALUE; pref=lax', marked('=SECRETVALUE')));
  await run('r3_sec_l2_deleted_observed_cookie_is_marked', {
    jar: [jar[1]],
    requests: [{ initiator: B, hops: [[file, 'tok=STRICT; pref=lax']] }],
    url: file,
    referrer: `${B}/`,
  }, some(file, B, 'tok=STRICT; pref=lax', marked('tok')));
  await run('r3_sec_l2_nameless_jar_cookie_is_sent_bare', {
    jar: [{ name: '', value: 'SECRETVALUE', sameSite: 'strict', domain: 'bank.com' }],
    requests: [{ type: 'other', initiator: B, hops: [[file, null]] }],
    url: file,
    referrer: `${B}/page`,
  }, some(file, B, 'SECRETVALUE', marked('=SECRETVALUE')));
  await run('r3_sec_l2_jar_error_marks_every_cookie', {
    jar,
    jarError: true,
    requests: [{ initiator: B, hops: [[file, 'sid=STRICT; pref=lax']] }],
    url: file,
    referrer: `${B}/`,
  }, some(file, B, 'sid=STRICT; pref=lax', marked('sid; pref')));

  // Iframes
  await run('r3_sec_l3_iframe_sends_what_chrome_sent', {
    jar,
    top: `${E}/page`,
    requests: [{ type: 'sub_frame', initiator: E, hops: [[file, null]] }],
    url: file,
    referrer: `${E}/`,
  }, none(file));
  await run('r3_sec_l3_embedded_page_sends_what_chrome_sent', {
    jar,
    top: `${E}/page`,
    requests: [{ type: 'sub_frame', initiator: B, hops: [[file, null]] }],
    url: file,
    referrer: `${B}/widget`,
  }, none(file));
  const withNone = [...jar, { name: 'any', value: 'none', sameSite: 'no_restriction', domain: 'bank.com' }];
  await run('r3_sec_l3_hidden_headers_subframe_cross_site_initiator', {
    jar: withNone,
    top: `${B}/page`,
    requests: [{ type: 'other', frameId: 5, initiator: E, hops: [[file, null]] }],
    url: file,
    referrer: `${E}/`,
  }, some(file, B, 'any=none'));
  await run('r3_sec_l3_hidden_headers_subframe_cross_site_top', {
    jar: withNone,
    top: `${E}/page`,
    requests: [{ type: 'other', frameId: 5, initiator: B, hops: [[file, null]] }],
    url: file,
    referrer: `${B}/widget`,
  }, some(file, B, 'any=none'));
  await run('r3_sec_l3_hidden_headers_use_initiator_over_referrer', {
    jar,
    requests: [{ type: 'other', initiator: E, hops: [[file, null]] }],
    url: file,
    referrer: `${B}/widget`,
  }, some(file, B, 'pref=lax'));
  await run('r3_sec_l3_hidden_headers_same_site_subframe_keeps_all', {
    jar: withNone,
    top: `${B}/page`,
    requests: [{ type: 'other', frameId: 5, initiator: B, hops: [[file, null]] }],
    url: file,
    referrer: `${B}/widget`,
  }, some(file, B, 'sid=STRICT; pref=lax; any=none', marked('sid')));

  // The `r3_*` engine tests replay these payloads.
  const site = 'http://127.0.0.1:18431';
  const away = 'http://localhost:18432';
  const cases = JSON.parse(
    readFileSync(join(root, 'scripts/fixtures/observed-cookies.json'), 'utf8')
      .replaceAll('{site}', site)
      .replaceAll('{away}', away),
  );
  for (const fixture of cases) {
    const payloads = await capture(app, {
      ...fixture,
      jar: fixture.jar.map((c) => ({ ...c, domain: '127.0.0.1' })),
    });
    check(fixture.name, JSON.stringify(payloads.map((p) => [p.url, p.handoffAuth])), JSON.stringify([[fixture.url, fixture.handoff]]));
  }
}

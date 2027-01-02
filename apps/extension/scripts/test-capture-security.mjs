/**
 * Security regressions for download capture + handoff auth.
 * Run: node ./scripts/test-capture-security.mjs
 */
import * as esbuild from 'esbuild';
import { createRequire } from 'module';
import { mkdtempSync, writeFileSync, readFileSync, rmSync } from 'fs';
import { join, resolve } from 'path';
import { tmpdir } from 'os';
import { fileURLToPath } from 'url';
import { runObservedCookieTests } from './observed-cookies.mjs';

const root = fileURLToPath(new URL('..', import.meta.url));
const tmp = mkdtempSync(join(tmpdir(), 'rusticdl-security-'));
const browserStub = join(tmp, 'browser-stub.js');
// Tests swap globalThis.__browser per case.
writeFileSync(
  browserStub,
  'const proxy = new Proxy({}, { get: (_t, key) => globalThis.__browser?.[key] });\n'
    + 'module.exports = proxy;\nmodule.exports.default = proxy;\n',
);

const require = createRequire(import.meta.url);
async function load(entry) {
  const outfile = join(tmp, `${entry.replace(/[\\/]/g, '_')}.cjs`);
  await esbuild.build({
    entryPoints: [resolve(root, entry)],
    bundle: true,
    platform: 'node',
    format: 'cjs',
    outfile,
    logLevel: 'silent',
    plugins: [{
      name: 'stub-browser',
      setup(build) {
        build.onResolve({ filter: /^\.\/browser$/ }, () => ({ path: browserStub }));
      },
    }],
  });
  return require(outfile);
}

const filter = await load('src/background/captureFilter.ts');
const chromium = await load('src/background/chromiumCapture.ts');
const firefox = await load('src/background/firefoxCapture.ts');
const guard = await load('src/background/messageGuard.ts');
const native = await load('src/background/nativeMessaging.ts');
const coordinator = await load('src/background/captureCoordinator.ts');

let passed = 0;
let failed = 0;
function assert(name, condition) {
  if (condition) {
    passed += 1;
    console.log(`  ok  ${name}`);
  } else {
    failed += 1;
    console.error(`  FAIL ${name}`);
  }
}

function setUserAgent(ua) {
  Object.defineProperty(globalThis, 'navigator', {
    value: { userAgent: ua, platform: 'Linux x86_64' },
    configurable: true,
    writable: true,
  });
}
const CHROME_UA = 'Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0 Safari/537.36';
const FIREFOX_UA = 'Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0';

console.log('SameSite scoping\n');

assert('same host is same-site', filter.isSameSiteForCookies('https://a.com/x', 'https://a.com/y'));
assert('subdomain is same-site', filter.isSameSiteForCookies('https://dl.a.com/x', 'https://a.com/'));
assert('scheme mismatch is cross-site', !filter.isSameSiteForCookies('https://a.com/', 'http://a.com/'));
assert('other site is cross-site', !filter.isSameSiteForCookies('https://bank.com/', 'https://evil.com/'));
assert('suffix trick is cross-site', !filter.isSameSiteForCookies('https://bank.com/', 'https://evilbank.com/'));
assert('missing initiator is cross-site', !filter.isSameSiteForCookies('https://bank.com/', undefined));
assert('IP literals need exact match', !filter.isSameSiteForCookies('http://1.2.3.4/', 'http://2.3.4/'));

const nav = { sameSite: false, topLevelNavigation: true, unspecifiedIsLax: true };
const sub = { sameSite: false, topLevelNavigation: false, unspecifiedIsLax: true };
assert('cross-site nav drops Strict', !filter.cookieAllowedForHandoff({ name: 's', value: '1', sameSite: 'strict' }, nav));
assert('cross-site nav keeps Lax', filter.cookieAllowedForHandoff({ name: 'l', value: '1', sameSite: 'lax' }, nav));
assert('cross-site subresource drops Lax', !filter.cookieAllowedForHandoff({ name: 'l', value: '1', sameSite: 'lax' }, sub));
assert('cross-site subresource drops Chromium-unspecified', !filter.cookieAllowedForHandoff({ name: 'u', value: '1', sameSite: 'unspecified' }, sub));
assert('cross-site subresource keeps None', filter.cookieAllowedForHandoff({ name: 'n', value: '1', sameSite: 'no_restriction' }, sub));
assert('same-site keeps Strict', filter.cookieAllowedForHandoff({ name: 's', value: '1', sameSite: 'strict' }, { ...sub, sameSite: true }));

console.log('\nReferer trimming\n');
assert('same-origin keeps full referrer', filter.handoffReferrer('https://a.com/f.zip', 'https://a.com/page?q=1#h') === 'https://a.com/page?q=1');
assert('cross-origin trims to origin', filter.handoffReferrer('https://cdn.com/f.zip', 'https://a.com/secret?token=abc') === 'https://a.com/');
assert('https→http downgrade drops referrer', filter.handoffReferrer('http://a.com/f.zip', 'https://a.com/page') === undefined);
assert('non-http referrer dropped', filter.handoffReferrer('https://a.com/f.zip', 'file:///etc/passwd') === undefined);
assert('credentials stripped', filter.handoffReferrer('https://a.com/f', 'https://u:p@a.com/p') === 'https://a.com/p');

console.log('\ncollectHandoffAuth cookie store isolation\n');

function cookieBrowser({ stores, jar, calls }) {
  return {
    cookies: {
      async getAllCookieStores() { return stores; },
      async getAll(query) {
        calls.push(query);
        const storeId = query.storeId ?? 'default';
        const host = query.domain ?? new URL(query.url).hostname;
        return (jar[storeId]?.[host] ?? []).map((c) => ({ domain: host, ...c }));
      },
    },
  };
}

setUserAgent(FIREFOX_UA);
{
  const calls = [];
  globalThis.__browser = cookieBrowser({
    stores: [{ id: 'default' }, { id: 'firefox-container-1' }],
    jar: { default: { 'site.com': [{ name: 'main', value: 'SECRET', sameSite: 'lax' }] } },
    calls,
  });
  const auth = await native.collectHandoffAuth('https://site.com/f.zip', {
    cookieStoreId: 'firefox-container-1',
    referrer: 'https://site.com/',
  });
  const json = JSON.stringify(auth ?? {});
  assert('container download never reads default store', calls.every((q) => q.storeId === 'firefox-container-1'));
  assert('container download carries no default-store cookie', !json.includes('SECRET'));
}

setUserAgent(CHROME_UA);
{
  const calls = [];
  globalThis.__browser = cookieBrowser({
    // Chromium store list with no incognito flag exposed
    stores: [{ id: '0' }, { id: '1' }],
    jar: { default: { 'site.com': [{ name: 'main', value: 'SECRET', sameSite: 'lax' }] } },
    calls,
  });
  const auth = await native.collectHandoffAuth('https://site.com/f.zip', {
    incognito: true,
    referrer: 'https://site.com/',
  });
  assert('incognito with unknown store skips cookies entirely', calls.length === 0);
  assert('incognito download has no normal-profile cookie', !JSON.stringify(auth ?? {}).includes('SECRET'));
}

{
  const calls = [];
  globalThis.__browser = cookieBrowser({
    stores: [{ id: '0' }],
    jar: {
      default: {
        'bank.com': [
          { name: 'strict_sess', value: 'S1', sameSite: 'strict' },
          { name: 'lax_sess', value: 'L1', sameSite: 'lax' },
          { name: 'none_c', value: 'N1', sameSite: 'no_restriction' },
        ],
      },
    },
    calls,
  });
  const navAuth = await native.collectHandoffAuth('https://bank.com/export.zip', {
    referrer: 'https://evil.com/',
  });
  const navCookie = navAuth.headers.find((h) => h.name === 'Cookie')?.value ?? '';
  assert('cross-site nav: no Strict cookie', !navCookie.includes('S1'));
  assert('cross-site nav: Lax + None kept', navCookie.includes('L1') && navCookie.includes('N1'));

  const subAuth = await native.collectHandoffAuth('https://bank.com/export.zip', {
    referrer: 'https://evil.com/',
    topLevelNavigation: false,
  });
  const subCookie = subAuth.headers.find((h) => h.name === 'Cookie')?.value ?? '';
  assert('cross-site subresource: only None', subCookie === 'none_c=N1');

  const sameAuth = await native.collectHandoffAuth('https://bank.com/export.zip', {
    referrer: 'https://bank.com/account',
  });
  const sameCookie = sameAuth.headers.find((h) => h.name === 'Cookie')?.value ?? '';
  assert('same-site: all cookies', sameCookie.includes('S1') && sameCookie.includes('L1'));
  assert(
    'cross-site referer trimmed to origin',
    navAuth.headers.find((h) => h.name === 'Referer')?.value === 'https://evil.com/',
  );
}

console.log('\noriginAuth scope across redirects\n');

{
  const calls = [];
  const jarFor = (tag) => [
    { name: `${tag}_strict`, value: 'S', sameSite: 'strict' },
    { name: `${tag}_lax`, value: 'L', sameSite: 'lax' },
  ];
  globalThis.__browser = cookieBrowser({
    stores: [{ id: '0' }],
    jar: {
      default: {
        'bank.com': jarFor('bank'),
        'evil.com': jarFor('evil'),
        'other.com': jarFor('other'),
      },
    },
    calls,
  });
  const origins = (auth) => (auth?.originAuth ?? []).map((entry) => entry.origin).join(',');
  const header = (auth, origin, name) => auth?.originAuth
    ?.find((entry) => entry.origin === origin)?.headers
    .find((h) => h.name === name)?.value ?? '';

  const scoped = await native.collectHandoffAuth('https://evil.com/go', {
    finalUrl: 'https://other.com/f.zip',
    referrer: 'https://bank.com/',
    pageUrl: 'https://bank.com/',
    originAuth: [{ origin: 'https://bank.com', headers: [{ name: 'Cookie', value: 'seen=1' }] }],
  });
  assert(
    'only the download and final origins carry auth',
    origins(scoped) === 'https://evil.com,https://other.com',
  );
  assert(
    'cookies of the linking page are never read',
    calls.map((q) => q.url).join(',') === 'https://evil.com/go,https://other.com/f.zip',
  );

  const crossed = await native.collectHandoffAuth('https://evil.com/go', {
    finalUrl: 'https://bank.com/export.zip',
    referrer: 'https://bank.com/',
  });
  assert(
    'chain that crossed sites drops Strict cookies',
    header(crossed, 'https://bank.com', 'Cookie') === 'bank_lax=L',
  );

  const captured = await native.collectHandoffAuth('https://evil.com/go', {
    finalUrl: 'https://bank.com/export.zip',
    referrer: 'https://bank.com/',
    originAuth: [{
      origin: 'https://bank.com',
      headers: [{ name: 'cookie', value: 'bank_strict=S; bank_lax=L' }],
    }],
  });
  assert(
    'captured Cookie header is replayed as the browser sent it',
    header(captured, 'https://bank.com', 'cookie') === 'bank_strict=S; bank_lax=L'
      && header(captured, 'https://bank.com', 'X-RusticDL-Strict-Cookies') === 'bank_strict',
  );

  const bounced = await native.collectHandoffAuth('https://bank.com/go', {
    finalUrl: 'https://bank.com/export.zip',
    referrer: 'https://bank.com/',
    chainCrossedSites: true,
  });
  assert(
    'chain that left and came back drops Strict cookies',
    header(bounced, 'https://bank.com', 'Cookie') === 'bank_lax=L',
  );

  const direct = await native.collectHandoffAuth('https://bank.com/go', {
    referrer: 'https://bank.com/',
  });
  assert(
    'same-site chain keeps Strict and names it for the engine',
    header(direct, 'https://bank.com', 'Cookie') === 'bank_strict=S; bank_lax=L'
      && header(direct, 'https://bank.com', 'X-RusticDL-Strict-Cookies') === 'bank_strict',
  );

  filter.resetDownloadRedirectsForTests();
  filter.rememberDownloadRedirect('https://bank.com/go', 'https://evil.com/hop');
  filter.rememberDownloadRedirect('https://evil.com/hop', 'https://bank.com/export.zip');
  filter.rememberDownloadRedirect('https://bank.com/a', 'https://bank.com/b');
  assert(
    'a remembered chain knows it crossed sites',
    filter.redirectChainCrossedSites?.('https://bank.com/export.zip') === true
      && filter.redirectChainCrossedSites?.('https://bank.com/b') === false,
  );
  filter.resetDownloadRedirectsForTests();
}

console.log('\nChromium captured request auth\n');

chromium.resetRequestAuthForTests();
const tabProfiles = new Map([[1, false], [2, true]]);
chromium.setTabIncognitoResolverForTests(async (tabId) => tabProfiles.get(tabId));

chromium.rememberRequestAuth({
  url: 'https://api.site.com/v1/me',
  type: 'xmlhttprequest',
  tabId: 1,
  requestHeaders: [{ name: 'Authorization', value: 'Bearer page-api-token' }],
});
assert(
  'XHR Authorization is never recorded',
  chromium.lookupOriginAuth(['https://api.site.com/file.zip']).length === 0,
);

chromium.rememberRequestAuth({
  url: 'https://private.site.com/file.zip',
  type: 'main_frame',
  tabId: 2,
  requestHeaders: [{ name: 'Cookie', value: 'private=1' }],
});
await new Promise((resolve) => setTimeout(resolve, 0));
assert(
  'incognito tab auth not used for normal download',
  chromium.lookupOriginAuth(['https://private.site.com/file.zip'], { incognito: false }).length === 0,
);
assert(
  'incognito tab auth used for incognito download',
  chromium.lookupOriginAuth(['https://private.site.com/file.zip'], { incognito: true }).length === 1,
);

chromium.rememberRequestAuth({
  url: 'https://normal.site.com/file.zip',
  type: 'main_frame',
  tabId: 1,
  requestHeaders: [{ name: 'Cookie', value: 'normal=1' }],
});
await new Promise((resolve) => setTimeout(resolve, 0));
assert(
  'normal tab auth not used for incognito download',
  chromium.lookupOriginAuth(['https://normal.site.com/file.zip'], { incognito: true }).length === 0,
);
chromium.rememberRequestAuth({
  url: 'https://unknown.site.com/file.zip',
  type: 'other',
  tabId: -1,
  requestHeaders: [{ name: 'Cookie', value: 'u=1' }],
});
assert(
  'unknown-profile auth never serves incognito',
  chromium.lookupOriginAuth(['https://unknown.site.com/file.zip'], { incognito: true }).length === 0,
);

console.log('\nCached Cookie headers and SameSite=Strict\n');

// The Rust test `r2_ext_handoff_fixtures_send_exact_cookies` feeds the same
// `handoff` payloads to the engine and checks the `engine` lines.
{
  const site = 'http://127.0.0.1:18431';
  const away = 'http://localhost:18432';
  const cases = JSON.parse(
    readFileSync(join(root, 'scripts/fixtures/handoff-auth.json'), 'utf8')
      .replaceAll('{site}', site)
      .replaceAll('{away}', away),
  );
  setUserAgent(CHROME_UA);
  for (const fixture of cases) {
    globalThis.__browser = {
      cookies: {
        async getAllCookieStores() { return [{ id: '0' }]; },
        async getAll(query) {
          const host = query.url ? new URL(query.url).hostname : query.domain;
          if (host !== '127.0.0.1') return [];
          const path = query.url ? new URL(query.url).pathname : null;
          return fixture.jar
            .filter((c) => path === null || c.path === '/' || path === c.path || path.startsWith(`${c.path}/`))
            .map((c) => ({ ...c, domain: host, hostOnly: true }));
        },
      },
    };
    chromium.resetRequestAuthForTests();
    for (const seen of fixture.seen) {
      chromium.rememberRequestAuth({
        url: site + seen.path,
        type: 'main_frame',
        tabId: 1,
        requestHeaders: seen.cookie ? [{ name: 'Cookie', value: seen.cookie }] : [],
      });
    }
    await new Promise((resolve) => setTimeout(resolve, 0));
    const url = site + fixture.path;
    const finalUrl = fixture.finalPath ? site + fixture.finalPath : url;
    const auth = await native.collectHandoffAuth(url, {
      referrer: fixture.referrer,
      finalUrl,
      chainCrossedSites: fixture.chainCrossedSites === true,
      originAuth: chromium.lookupOriginAuth([url, finalUrl]),
    });
    const got = JSON.stringify(auth);
    const want = JSON.stringify(fixture.handoff);
    assert(fixture.name, got === want);
    if (got !== want) console.error(`       got  ${got}\n       want ${want}`);
  }
  chromium.resetRequestAuthForTests();

  // A parent domain's path-scoped cookie reaches the subdomain too.
  globalThis.__browser = {
    cookies: {
      async getAllCookieStores() { return [{ id: '0' }]; },
      async getAll(query) {
        if (query.url) return [];
        const all = [
          { name: 'parent', value: 'P', sameSite: 'strict', domain: '.bank.com', hostOnly: false, path: '/a' },
          { name: 'apex', value: 'A', sameSite: 'lax', domain: 'bank.com', hostOnly: true, path: '/a' },
          { name: 'sibling', value: 'S', sameSite: 'lax', domain: 'www.bank.com', hostOnly: true, path: '/a' },
          { name: 'other', value: 'O', sameSite: 'lax', domain: '.bank.com', hostOnly: false, path: '/a' },
        ];
        return query.domain === 'bank.com' ? all : [];
      },
    },
  };
  const auth = await native.collectHandoffAuth('https://dl.bank.com/f.zip', {
    referrer: 'https://evil.com/',
    originAuth: [{
      origin: 'https://dl.bank.com',
      headers: [{ name: 'Cookie', value: 'parent=P; apex=A; sibling=S; other=O' }],
    }],
  });
  assert(
    'r2_m8_parent_domain_path_cookie_is_checked',
    JSON.stringify(auth?.originAuth) === JSON.stringify([{
      origin: 'https://dl.bank.com',
      headers: [
        { name: 'Cookie', value: 'parent=P; apex=A; sibling=S; other=O' },
        // Only `parent` and `other` apply to this host; the rest are unknown.
        { name: 'X-RusticDL-Strict-Cookies', value: 'parent; apex; sibling' },
      ],
    }]),
  );
}

console.log('\nRestore stays in the original profile\n');

assert(
  'Chromium incognito restore is skipped',
  coordinator.restoreDownloadOptions({ url: 'https://a.com/f.zip', incognito: true }, false) === null,
);
const ffRestore = coordinator.restoreDownloadOptions(
  { url: 'https://a.com/f.zip', incognito: true, cookieStoreId: 'firefox-private', filename: 'f.zip' },
  true,
);
assert(
  'Firefox restore keeps private + container',
  ffRestore?.incognito === true && ffRestore?.cookieStoreId === 'firefox-private' && ffRestore?.filename === 'f.zip',
);
assert(
  'restore drops path-like filename',
  coordinator.restoreDownloadOptions({ url: 'https://a.com/f', filename: 'C:evil' }, false)?.filename === undefined,
);

console.log('\nFirefox candidate navigation flag\n');
const settings = {
  enabled: true,
  downloadHandoffMode: 'ask',
  excludedHosts: [],
  ignoredFileExtensions: [],
  capturedFileExtensions: ['zip'],
};
const objectCandidate = firefox.firefoxWebRequestDownloadCandidate({
  url: 'https://bank.com/export.zip',
  type: 'object',
  method: 'GET',
  statusCode: 200,
  originUrl: 'https://evil.com/',
  documentUrl: 'https://evil.com/',
  responseHeaders: [
    { name: 'content-type', value: 'application/zip' },
    { name: 'content-length', value: '200000' },
  ],
}, settings);
assert('object embed is not a top-level navigation', objectCandidate?.topLevelNavigation === false);
const navCandidate = firefox.firefoxWebRequestDownloadCandidate({
  url: 'https://site.com/file.zip',
  type: 'main_frame',
  method: 'GET',
  statusCode: 200,
  responseHeaders: [
    { name: 'content-type', value: 'application/zip' },
    { name: 'content-length', value: '200000' },
  ],
}, settings);
assert('main_frame is a top-level navigation', navCandidate?.topLevelNavigation === true);

console.log('\nBackground message sender guard\n');
const id = 'abcdefghijklmnop';
const base = `chrome-extension://${id}/`;
assert('own popup accepted', guard.isTrustedPopupSender({ id, url: `${base}popup.html` }, id, base));
assert('other extension rejected', !guard.isTrustedPopupSender({ id: 'zzz', url: 'chrome-extension://zzz/x.html' }, id, base));
assert('web page rejected', !guard.isTrustedPopupSender({ id, url: 'https://evil.com/' }, id, base));
assert('missing sender rejected', !guard.isTrustedPopupSender(undefined, id, base));
assert('unknown message type rejected', !guard.isPopupRequest({ type: 'enqueue_anything' }));
assert('settings update without settings rejected', !guard.isPopupRequest({ type: 'extension_settings_update' }));
assert('valid ping accepted', guard.isPopupRequest({ type: 'popup_ping' }));

console.log('\nContent-script download-attr hint guard\n');
assert(
  'accepts valid same-origin download_attr_hint from own extension tab',
  guard.isDownloadAttrHintMessage({
    type: 'download_attr_hint',
    url: 'https://site.com/C1',
    filename: 'app.zip',
  })
    && guard.isTrustedDownloadAttrHintSender(
      { id, url: 'https://site.com/page/C1', tab: { id: 1 } },
      id,
      'https://site.com/C1',
    ),
);
assert(
  'rejects cross-origin download_attr_hint spoofing',
  !guard.isTrustedDownloadAttrHintSender(
    { id, url: 'https://evil.com/page', tab: { id: 1 } },
    id,
    'https://bank.com/export.zip',
  ),
);
assert(
  'rejects download_attr_hint from another extension or non-tab sender',
  !guard.isTrustedDownloadAttrHintSender(
    { id: 'other-ext', url: 'https://site.com/page', tab: { id: 1 } },
    id,
    'https://site.com/C1',
  )
    && !guard.isTrustedDownloadAttrHintSender(
      { id, url: 'https://site.com/page' },
      id,
      'https://site.com/C1',
    ),
);
assert(
  'rejects invalid download_attr_hint payloads (empty, too long, non-http)',
  !guard.isDownloadAttrHintMessage({ type: 'download_attr_hint', url: 'https://site.com/C1', filename: '   ' })
    && !guard.isDownloadAttrHintMessage({ type: 'download_attr_hint', url: 'javascript:alert(1)', filename: 'x.zip' })
    && !guard.isDownloadAttrHintMessage({ type: 'download_attr_hint', url: 'https://site.com/C1', filename: 'a'.repeat(256) }),
);
assert(
  'content-script tab sender still cannot call popup/settings messages',
  !guard.isTrustedPopupSender({ id, url: 'https://site.com/page', tab: { id: 1 } }, id, base),
);

const subframeCandidate = firefox.firefoxWebRequestDownloadCandidate({
  url: 'https://bank.com/export.zip',
  type: 'sub_frame',
  method: 'GET',
  statusCode: 200,
  originUrl: 'https://evil.com/',
  documentUrl: 'https://evil.com/',
  responseHeaders: [
    { name: 'content-type', value: 'application/zip' },
    { name: 'content-disposition', value: 'attachment; filename="export.zip"' },
    { name: 'content-length', value: '200000' },
  ],
}, settings);
assert('sub_frame iframe download is not a top-level navigation', subframeCandidate?.topLevelNavigation === false);

const appEntry = join(tmp, 'app.ts');
writeFileSync(appEntry, ['captureCoordinator', 'chromiumCapture', 'captureFilter']
  .map((name) => `export * from ${JSON.stringify(join(root, 'src/background', `${name}.ts`))};`).join('\n'));
await runObservedCookieTests({ app: await load(appEntry), assert, root, setUserAgent });

rmSync(tmp, { recursive: true, force: true });
console.log(`\n${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);

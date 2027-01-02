import {
  HOST_NAME,
  createEnqueueDownloadRequest,
  createOpenAppRequest,
  createPingRequest,
  createPromptDownloadRequest,
  createSaveExtensionSettingsRequest,
  toUserFacingMessage,
  type BrowserKind,
  type DownloadRequestMetadata,
  type EnqueueDownloadPayload,
  type ErrorCode,
  type ExtensionIntegrationSettings,
  type HandoffAuthHeader,
  type HostToExtensionResponse,
  type OriginHandoffAuth,
  type RequestSource,
} from '@rusticdl/protocol';
import {
  cookieAllowedForHandoff,
  cookieAppliesToHost,
  cookieSearchDomains,
  cookieStoreIdForHandoff,
  cookieUrlsForHandoff,
  handoffReferrer,
  httpOrigin,
  isSameSiteForCookies,
} from './captureFilter';
import browser from './browser';
import type { ObservedHop, ObservedRequest } from './chromiumCapture';
import type { PopupStateResponse } from '../shared/messages';

function isLinuxHost(): boolean {
  const platform = `${navigator.platform} ${navigator.userAgent}`;
  return /linux/i.test(platform);
}

function registerNativeHostHint(includeHostPath: boolean): string {
  if (isLinuxHost()) {
    return includeHostPath
      ? './scripts/register-native-host.sh --host-binary "$PWD/target/debug/rusticdl-native-host"'
      : './scripts/register-native-host.sh';
  }
  return includeHostPath
    ? '.\\scripts\\register-native-host.ps1 -HostBinaryPath "$PWD\\target\\debug\\rusticdl-native-host.exe"'
    : '.\\scripts\\register-native-host.ps1';
}

function browserLabel(): string {
  switch (detectBrowser()) {
    case 'firefox':
      return 'Firefox';
    case 'edge':
      return 'Edge';
    default:
      return 'Chrome';
  }
}

function mapNativeMessagingError(error: unknown): {
  code: ErrorCode;
  message: string;
  connection: PopupStateResponse['connection'];
} {
  const message = error instanceof Error ? error.message : 'Native messaging failed.';
  const lowered = message.toLowerCase();

  if (lowered.includes('forbidden')) {
    return {
      code: 'HOST_REGISTRATION_MISSING',
      message:
        `This ${browserLabel()} extension is not allowed to use RusticDL Backend. `
        + 'The host is registered, but this extension id is missing from allowed_origins. '
        + 'Reload the unpacked extension after rebuilding, or from the repo root run:\n'
        + registerNativeHostHint(false),
      connection: 'host_missing',
    };
  }

  if (
    (lowered.includes('host') && lowered.includes('not found'))
    || lowered.includes('specified native messaging host not found')
    || lowered.includes('no such native application')
    || (lowered.includes('native application') && lowered.includes('not found'))
  ) {
    return {
      code: 'HOST_REGISTRATION_MISSING',
      message:
        `RusticDL Backend is not registered for ${browserLabel()}. From the repo root run:\n`
        + registerNativeHostHint(true),
      connection: 'host_missing',
    };
  }

  return {
    code: 'HOST_NOT_AVAILABLE',
    message: toUserFacingMessage('HOST_NOT_AVAILABLE', message),
    connection: 'error',
  };
}

export function connectionForErrorCode(code: ErrorCode): PopupStateResponse['connection'] {
  switch (code) {
    case 'HOST_REGISTRATION_MISSING':
      return 'host_missing';
    case 'APP_NOT_INSTALLED':
      return 'app_missing';
    case 'APP_UNREACHABLE':
      return 'app_unreachable';
    default:
      return 'error';
  }
}

async function sendNativeMessage(request: object): Promise<HostToExtensionResponse> {
  try {
    return (await browser.runtime.sendNativeMessage(HOST_NAME, request)) as HostToExtensionResponse;
  } catch (error) {
    const mapped = mapNativeMessagingError(error);
    return {
      ok: false,
      requestId: 'native_messaging_error',
      type: 'rejected',
      code: mapped.code,
      message: mapped.message,
    };
  }
}

export function detectBrowser(): BrowserKind {
  const userAgent = navigator.userAgent.toLowerCase();
  if (userAgent.includes('firefox')) return 'firefox';
  if (userAgent.includes('edg/')) return 'edge';
  return 'chrome';
}

export async function pingNativeHost(): Promise<HostToExtensionResponse> {
  return sendNativeMessage(createPingRequest());
}

export async function openApp(): Promise<HostToExtensionResponse> {
  return sendNativeMessage(createOpenAppRequest({ reason: 'user_request' }));
}

export async function enqueueDownload(
  url: string,
  source: Omit<RequestSource, 'browser'>,
  metadata: DownloadRequestMetadata = {},
): Promise<HostToExtensionResponse> {
  const request = createEnqueueDownloadRequest(
    url,
    { ...source, browser: detectBrowser() },
    undefined,
    metadata,
  );
  if (!request.ok) {
    return {
      ok: false,
      requestId: 'validation_error',
      type: 'rejected',
      code: request.code,
      message: request.message,
    };
  }
  return sendNativeMessage(request.value);
}

export async function promptDownload(
  url: string,
  source: Omit<RequestSource, 'browser'>,
  metadata: DownloadRequestMetadata = {},
): Promise<HostToExtensionResponse> {
  const request = createPromptDownloadRequest(url, { ...source, browser: detectBrowser() }, metadata);
  if (!request.ok) {
    return {
      ok: false,
      requestId: 'validation_error',
      type: 'rejected',
      code: request.code,
      message: request.message,
    };
  }
  return sendNativeMessage(request.value);
}

/**
 * Manual + automatic handoffs share the same ask/auto policy.
 * - auto → enqueue immediately
 * - ask (or off for explicit user actions) → desktop confirm dialog
 */
export async function handoffDownload(
  url: string,
  source: Omit<RequestSource, 'browser'>,
  mode: ExtensionIntegrationSettings['downloadHandoffMode'],
  metadata: DownloadRequestMetadata = {},
): Promise<HostToExtensionResponse> {
  if (mode === 'auto') {
    return enqueueDownload(url, source, metadata);
  }
  return promptDownload(url, source, metadata);
}

export async function saveExtensionSettings(
  settings: ExtensionIntegrationSettings,
): Promise<HostToExtensionResponse> {
  return sendNativeMessage(createSaveExtensionSettingsRequest(settings));
}

function mergeOriginHeaders(
  byOrigin: Map<string, HandoffAuthHeader[]>,
  origin: string,
  incoming: HandoffAuthHeader[],
): void {
  const existing = byOrigin.get(origin) ?? [];
  const names = new Set(existing.map((header) => header.name.toLowerCase()));
  for (const header of incoming) {
    if (!header.name || !header.value || names.has(header.name.toLowerCase())) continue;
    existing.push(header);
    names.add(header.name.toLowerCase());
  }
  if (existing.length > 0) {
    byOrigin.set(origin, existing);
  }
}

/**
 * Names the SameSite=Strict cookies in an entry's Cookie header so the
 * desktop app can drop them if a later redirect crosses sites. Never sent.
 */
const STRICT_COOKIES_MARKER = 'X-RusticDL-Strict-Cookies';

/**
 * Origins on other sites that the browser itself visited for this download.
 * The desktop app doesn't count a visit to one of them as a crossing.
 */
const SEEN_HOPS_MARKER = 'X-RusticDL-Seen-Hops';

type JarCookie = { name: string; value: string; sameSite?: string; domain?: string; hostOnly?: boolean };

function isStrictCookie(cookie: JarCookie): boolean {
  return (cookie.sameSite ?? '').toLowerCase() === 'strict';
}

/** Chromium sends a cookie without a name as its bare value. */
function serializeCookie(cookie: JarCookie): string {
  return cookie.name ? `${cookie.name}=${cookie.value}` : cookie.value;
}

function cookiePairs(header: string): string[] {
  return header.split(';').map((pair) => pair.trim()).filter(Boolean);
}

/** How the marker names one pair of a Cookie header. */
function markerName(pair: string): string {
  const eq = pair.indexOf('=');
  if (eq < 0) return `=${pair}`;
  return eq === 0 ? pair : pair.slice(0, eq).trim();
}

/**
 * Pairs of an observed header to drop after a crossing. A pair the jar can't
 * account for (deleted, rotated, partitioned, or no jar) counts as Strict.
 */
function strictPairs(header: string, jar: JarCookie[]): string[] {
  const names = cookiePairs(header).filter((pair) => {
    const matches = jar.filter((cookie) => serializeCookie(cookie) === pair);
    return matches.length === 0 || matches.some(isStrictCookie);
  }).map(markerName);
  return [...new Set(names)];
}

function headerNamed(headers: HandoffAuthHeader[] | undefined, name: string): HandoffAuthHeader | undefined {
  return headers?.find((header) => header.name.toLowerCase() === name);
}

/**
 * Chromium cookie stores carry no incognito flag, only the tabs using them.
 * The private store is the one holding a tab known to be incognito.
 */
async function privateStoreByTab(
  stores: Array<{ id: string; tabIds?: number[] }>,
  tabId: number | undefined,
): Promise<string | undefined> {
  if (typeof tabId === 'number' && tabId >= 0) {
    const own = stores.find((store) => store.tabIds?.includes(tabId));
    if (own) return own.id;
  }
  const tabs = (browser as unknown as {
    tabs?: { get?(id: number): Promise<{ incognito?: boolean }> };
  }).tabs;
  if (!tabs?.get) return undefined;
  for (const store of stores) {
    const first = store.tabIds?.[0];
    if (first === undefined) continue;
    try {
      if ((await tabs.get(first))?.incognito === true) return store.id;
    } catch {
      // tab closed
    }
  }
  return undefined;
}

/**
 * Browser session headers so the desktop GET can replay the same file the
 * tab just requested. Without cookies/referer, file hosts return a 3 KB HTML
 * wait page that still has `filename="Game.rar"`.
 *
 * Collect cookies only for the download URL and its final URL (Canvas file
 * URL and the Drive/Inst-FS hop). Do not log header values.
 *
 * Security:
 * - When the browser's own request headers were observed, its Cookie header
 *   is replayed as is. The jar only says which of those cookies are Strict,
 *   so the desktop app can drop them after a crossing the browser never made.
 * - Otherwise cookies come only from the download's own cookie store. An
 *   incognito or container download never falls back to the default store.
 * - SameSite is then enforced against the initiating page, as the browser
 *   would: a cross-site page cannot make the desktop app send Strict (or, for
 *   non-navigation fetches, Lax) cookies for another site. A redirect chain
 *   that crosses sites counts as cross-site for every hop.
 * - Referer is trimmed to the origin cross-origin and dropped on downgrade.
 */
export async function collectHandoffAuth(
  url: string,
  extra: {
    referrer?: string;
    pageUrl?: string;
    finalUrl?: string;
    incognito?: boolean;
    cookieStoreId?: string;
    /** Headers observed for this download, per origin. */
    originAuth?: OriginHandoffAuth[];
    /** The request the browser made for this download. */
    observed?: ObservedRequest;
    /** An intermediate redirect of this download crossed sites. */
    chainCrossedSites?: boolean;
    /** Page that started the request; defaults to referrer, then pageUrl. */
    initiatorUrl?: string;
    /**
     * True for top-level navigations and explicit user saves (downloads,
     * context menu). False for subresource / XHR captures. Default true.
     */
    topLevelNavigation?: boolean;
  } = {},
): Promise<DownloadRequestMetadata['handoffAuth']> {
  const headers: HandoffAuthHeader[] = [];
  const byOrigin = new Map<string, HandoffAuthHeader[]>();
  const chainUrls = cookieUrlsForHandoff([url, extra.finalUrl]);
  const chainOrigins = new Set(chainUrls.map((chainUrl) => httpOrigin(chainUrl)));
  const hops: ObservedHop[] = extra.observed?.hops ?? [];

  const captured = new Map<string, HandoffAuthHeader[]>();
  for (const entry of extra.originAuth ?? []) {
    const origin = httpOrigin(entry.origin) ?? httpOrigin(`${entry.origin}/`);
    if (!origin || !chainOrigins.has(origin) || !entry.headers?.length) continue;
    mergeOriginHeaders(captured, origin, entry.headers);
  }
  const seenOrigins = new Set(captured.keys());
  for (const origin of chainOrigins) {
    if (!origin) continue;
    const own = hops.filter((hop) => hop.origin === origin && hop.observed);
    if (own.length === 0) continue;
    seenOrigins.add(origin);
    // One header per origin: the last hop that carried it.
    const latest = [...own].reverse();
    mergeOriginHeaders(captured, origin, ['cookie', 'authorization']
      .map((name) => latest.map((hop) => headerNamed(hop.headers, name)).find(Boolean))
      .filter((header): header is HandoffAuthHeader => Boolean(header)));
  }

  const subframe = extra.observed?.subframe === true;
  const initiatorUrl = extra.observed?.initiator
    ?? extra.initiatorUrl ?? extra.referrer ?? extra.pageUrl;
  const topLevelNavigation = !subframe && (extra.topLevelNavigation ?? true);
  const crossedSites = extra.chainCrossedSites === true
    || (Boolean(extra.finalUrl) && !isSameSiteForCookies(url, extra.finalUrl))
    || hops.some((hop) => !isSameSiteForCookies(url, hop.url));
  // Chromium treats SameSite-unspecified as Lax; Firefox (default prefs) as None.
  const unspecifiedIsLax = detectBrowser() !== 'firefox';
  const seenHops = [...new Set(hops
    .filter((hop) => !isSameSiteForCookies(url, hop.url))
    .map((hop) => hop.origin))].join(' ');

  let storeId = extra.cookieStoreId;
  if (!storeId) {
    try {
      const stores = await browser.cookies.getAllCookieStores();
      storeId = cookieStoreIdForHandoff(stores, extra);
      if (!storeId && extra.incognito === true) {
        storeId = await privateStoreByTab(stores, extra.observed?.tabId);
      }
    } catch {
      // Chromium may omit getAllCookieStores in some contexts.
    }
  }
  // A private download with no resolvable private store must not read the
  // default store: that would replay normal-profile cookies.
  const skipCookies = extra.incognito === true && !storeId;
  // Never retry unbound when a store is pinned: that silently switches to
  // the default profile / container.
  const jar = async (jarUrl: string): Promise<JarCookie[]> =>
    browser.cookies.getAll(storeId ? { url: jarUrl, storeId } : { url: jarUrl });

  for (const cookieUrl of chainUrls) {
    const origin = httpOrigin(cookieUrl);
    if (!origin) continue;

    if (seenOrigins.has(origin)) {
      const sent = captured.get(origin) ?? [];
      mergeOriginHeaders(byOrigin, origin, sent);
      const cookie = headerNamed(sent, 'cookie')?.value;
      if (!cookie) continue;
      let known: JarCookie[] = [];
      if (!skipCookies) {
        try {
          const urls = new Set([cookieUrl, ...hops.filter((hop) => hop.origin === origin).map((hop) => hop.url)]);
          if (extra.finalUrl && httpOrigin(extra.finalUrl) === origin) urls.add(extra.finalUrl);
          known = (await Promise.all([...urls].map(jar))).flat();
          const unmatched = cookiePairs(cookie)
            .some((pair) => !known.some((entry) => serializeCookie(entry) === pair));
          if (unmatched) {
            const host = new URL(cookieUrl).hostname;
            const found = await Promise.all(cookieSearchDomains(host).map((domain) =>
              browser.cookies.getAll(storeId ? { domain, storeId } : { domain })));
            known = [...known, ...found.flat().filter((entry) => cookieAppliesToHost(entry, host))];
          }
        } catch {
          known = [];
        }
      }
      const strict = strictPairs(cookie, known);
      if (strict.length > 0) {
        mergeOriginHeaders(byOrigin, origin, [
          { name: STRICT_COOKIES_MARKER, value: strict.join('; ') },
          { name: SEEN_HOPS_MARKER, value: seenHops },
        ]);
      }
      continue;
    }

    if (skipCookies) continue;
    let cookies: JarCookie[];
    try {
      cookies = await jar(cookieUrl);
    } catch {
      // Restricted cookie / missing permission — still send referer/UA.
      continue;
    }
    const sameSite = !crossedSites
      && isSameSiteForCookies(cookieUrl, initiatorUrl)
      && (!subframe || isSameSiteForCookies(cookieUrl, extra.observed?.topUrl));
    const allowed = cookies.filter((cookie) =>
      cookieAllowedForHandoff(cookie, { sameSite, topLevelNavigation, unspecifiedIsLax }),
    );
    const value = allowed.map(serializeCookie).filter(Boolean).join('; ');
    if (!value) continue;
    const strict = [...new Set(allowed.filter(isStrictCookie)
      .map(serializeCookie).filter(Boolean).map(markerName))];
    mergeOriginHeaders(byOrigin, origin, [
      { name: 'Cookie', value },
      { name: STRICT_COOKIES_MARKER, value: strict.join('; ') },
    ]);
  }

  const primaryOrigin = httpOrigin(url);
  const primaryCookie = primaryOrigin
    ? byOrigin.get(primaryOrigin)?.find((header) => header.name.toLowerCase() === 'cookie')
    : undefined;
  if (primaryCookie) {
    headers.push(primaryCookie);
  }

  const referrer = handoffReferrer(url, extra.referrer || extra.pageUrl);
  if (referrer) {
    headers.push({ name: 'Referer', value: referrer });
    headers.push({ name: 'Origin', value: new URL(referrer).origin });
  }

  if (typeof navigator !== 'undefined' && navigator.userAgent) {
    headers.push({ name: 'User-Agent', value: navigator.userAgent });
  }

  // Download origin first, then the final origin; the engine relies on it.
  const originAuth = chainUrls.flatMap((chainUrl) => {
    const origin = httpOrigin(chainUrl);
    const originHeaders = origin ? byOrigin.get(origin) : undefined;
    return origin && originHeaders ? [{ origin, headers: originHeaders }] : [];
  });
  if (headers.length === 0 && originAuth.length === 0) return undefined;
  return {
    headers,
    ...(originAuth.length > 0 ? { originAuth } : {}),
  };
}

export function buildContextMenuPayload(
  info: browser.menus.OnClickData,
  tab?: browser.tabs.Tab,
): EnqueueDownloadPayload | null {
  if (!info.linkUrl) return null;
  return {
    url: info.linkUrl,
    source: {
      entryPoint: 'context_menu',
      browser: detectBrowser(),
      extensionVersion: browser.runtime.getManifest().version,
      pageUrl: tab?.url,
      pageTitle: tab?.title,
      referrer: tab?.url,
      incognito: tab?.incognito,
    },
  };
}

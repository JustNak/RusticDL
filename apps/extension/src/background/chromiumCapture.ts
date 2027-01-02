/**
 * Chromium filename hints. MV3 cannot cancel via blocking webRequest, so
 * downloads.onCreated is the capture path — but Chrome fills `filename` from
 * the URL token (UUID) before it applies Content-Disposition.
 *
 * Observe response headers and downloads.onDeterminingFilename so handoff
 * can send the real name the way Firefox webRequest already does.
 */
import {
  downloadBasename,
  filenameFromContentDisposition,
  httpOrigin,
  mimeLooksLikeDownload,
  normalizeCaptureUrl,
  preferredSuggestedFilename,
} from './captureFilter';
import browser from './browser';

const HINT_TTL_MS = 15_000;
const MAX_CACHE_ENTRIES = 500;

/**
 * Resource types that can become a browser download. Excludes XHR/fetch/media/
 * image/script/CSS so background page fetches (e.g. fetch() with attachment)
 * never pollute download metadata or method tracking.
 */
export const DOWNLOAD_REQUEST_TYPES = ['main_frame', 'sub_frame', 'other', 'object'] as const;

export type FilenameHint = {
  filename?: string;
  totalBytes?: number;
  hasAttachment?: boolean;
  mime?: string;
  ts: number;
};

export type ResponseMeta = {
  method?: string;
  statusCode?: number;
  mime?: string;
  ts: number;
};

export type ChromiumHeadersReceivedDetails = {
  url: string;
  requestId?: string;
  method?: string;
  statusCode?: number;
  type?: string;
  responseHeaders?: Array<{ name: string; value?: string }>;
};

export type ChromiumBeforeSendHeadersDetails = {
  url: string;
  requestId?: string;
  tabId?: number;
  frameId?: number;
  frameType?: string;
  /** Origin of the page that started the request; `"null"` when opaque. */
  initiator?: string;
  type?: string;
  requestHeaders?: Array<{ name: string; value?: string; binaryValue?: ArrayBuffer | number[] }>;
};

export type ChromiumBeforeRedirectDetails = {
  url: string;
  redirectUrl?: string;
  requestId?: string;
  method?: string;
  type?: string;
};

/**
 * Request types whose auth can belong to a download. XHR / fetch / script
 * Authorization headers are page API tokens, not file transfers; never keep
 * them.
 */
export const REQUEST_AUTH_TYPES = ['main_frame', 'sub_frame', 'other'] as const;

export type CapturedOriginAuth = {
  origin: string;
  headers: Array<{ name: string; value: string }>;
};

export type ChromiumDeterminingFilenameItem = {
  id: number;
  url: string;
  finalUrl?: string;
  filename?: string;
};

type SuggestFn = (suggestion?: { filename?: string }) => void;

const filenameHints = new Map<string, FilenameHint>();
const responseMetaByUrl = new Map<string, ResponseMeta>();
const determinedFilenames = new Map<number, { filename: string; ts: number }>();
const downloadAttrHints = new Map<string, { filename: string; ts: number }>();
const REQUEST_AUTH_NAMES = new Set(['cookie', 'authorization']);
/** One hop of a request Chromium made. */
export type ObservedHop = {
  url: string;
  origin: string;
  /** False when Chromium hid this hop's headers, as it does for `<a download>`. */
  observed: boolean;
  headers: CapturedOriginAuth['headers'];
};

/** The request behind a download, with every hop Chromium followed for it. */
export type ObservedRequest = {
  hops: ObservedHop[];
  initiator?: string;
  subframe: boolean;
  /** Top-level page of the tab, looked up for subframe requests. */
  topUrl?: string;
  tabId?: number;
};

type StoredRequest = ObservedRequest & {
  ts: number;
  /** Resolved from the tab; undefined while unknown (no tab / lookup failed). */
  incognito?: boolean;
  profile?: Promise<void>;
  /** Where the last hop redirected to. */
  next?: string;
  download: boolean;
};

const REQUEST_TTL_MS = 60_000;
const MAX_REQUESTS = 500;
const MAX_HOPS = 25;
const requests = new Map<string, StoredRequest>();
let anonymousRequests = 0;

type TabInfo = { incognito?: boolean; url?: string; pendingUrl?: string };

function tabsApi(): { get?(id: number): Promise<TabInfo> } | undefined {
  return (browser as unknown as { tabs?: { get?(id: number): Promise<TabInfo> } }).tabs;
}

type TabIncognitoResolver = (tabId: number) => Promise<boolean | undefined>;

let resolveTabIncognito: TabIncognitoResolver = async (tabId) => {
  const tabs = tabsApi();
  if (!tabs?.get) return undefined;
  const tab = await tabs.get(tabId);
  return tab?.incognito;
};

export function setTabIncognitoResolverForTests(resolver: TabIncognitoResolver): void {
  resolveTabIncognito = resolver;
}

export function resetRequestAuthForTests(): void {
  requests.clear();
  responseMetaByUrl.clear();
  filenameHints.clear();
  determinedFilenames.clear();
  downloadAttrHints.clear();
}

function headerValue(
  headers: ChromiumHeadersReceivedDetails['responseHeaders'],
  name: string,
): string | undefined {
  const lower = name.toLowerCase();
  return headers?.find((header) => header.name.toLowerCase() === lower)?.value;
}

function contentLength(headers: ChromiumHeadersReceivedDetails['responseHeaders']): number | undefined {
  const raw = headerValue(headers, 'content-length');
  if (!raw) return undefined;
  const n = Number(raw);
  return Number.isFinite(n) && n > 0 ? Math.floor(n) : undefined;
}

function pruneMap<K, V extends { ts: number }>(map: Map<K, V>, now: number): void {
  for (const [key, entry] of map) {
    if (now - entry.ts > HINT_TTL_MS) map.delete(key);
  }
  while (map.size > MAX_CACHE_ENTRIES) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
}

function pruneFilenameHints(now = Date.now()): void {
  pruneMap(filenameHints, now);
  pruneMap(responseMetaByUrl, now);
  pruneMap(determinedFilenames, now);
  pruneMap(downloadAttrHints, now);
  for (const [key, entry] of requests) {
    if (now - entry.ts > REQUEST_TTL_MS) requests.delete(key);
  }
  // Ordinary page loads go first, so a burst of them can't evict a download.
  for (const keepDownloads of [true, false]) {
    for (const [key, entry] of requests) {
      if (requests.size <= MAX_REQUESTS) return;
      if (!keepDownloads || !entry.download) requests.delete(key);
    }
  }
}

/**
 * Remember the filename from a same-origin `<a download="...">` click.
 * Sanitized to basename; lower priority than Content-Disposition or Chrome's
 * onDeterminingFilename, higher than a URL path or UUID temp name.
 */
export function rememberDownloadAttrHint(url: string, filename: string): string | undefined {
  if (!url.startsWith('http://') && !url.startsWith('https://')) return undefined;
  const clean = downloadBasename(filename.replace(/[\r\n\0]/g, '').trim());
  if (!clean) return undefined;
  const ts = Date.now();
  pruneFilenameHints(ts);
  downloadAttrHints.set(normalizeCaptureUrl(url), { filename: clean, ts });
  return clean;
}

export function lookupDownloadAttrHint(url: string | undefined): string | undefined {
  if (!url) return undefined;
  pruneFilenameHints();
  return downloadAttrHints.get(normalizeCaptureUrl(url))?.filename;
}

/** Last non-empty decoded pathname segment (e.g. `/C3/file.zip` → `file.zip`, `/get?id=5` → `get`). */
export function urlPathnameBasename(url: string | undefined): string | undefined {
  if (!url) return undefined;
  try {
    const parsed = new URL(url);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return undefined;
    const raw = parsed.pathname.split('/').filter(Boolean).pop();
    if (!raw) return undefined;
    try {
      return downloadBasename(decodeURIComponent(raw));
    } catch {
      return downloadBasename(raw);
    }
  } catch {
    return undefined;
  }
}

function isDownloadRequestType(type: string | undefined): boolean {
  if (!type) return true;
  return (DOWNLOAD_REQUEST_TYPES as readonly string[]).includes(type.toLowerCase());
}

/**
 * Record the HTTP method / status / MIME observed on webRequest so
 * downloads.onCreated (Chromium primary + Firefox fallback) never captures
 * non-GET responses (e.g. form POST downloads) or HTTP error pages.
 */
export function rememberResponseMeta(
  url: string,
  meta: { method?: string; statusCode?: number; mime?: string; type?: string },
): void {
  if (!url.startsWith('http://') && !url.startsWith('https://')) return;
  if (!isDownloadRequestType(meta.type)) return;
  const ts = Date.now();
  pruneFilenameHints(ts);
  responseMetaByUrl.set(normalizeCaptureUrl(url), {
    method: meta.method ? meta.method.toUpperCase() : undefined,
    statusCode: meta.statusCode,
    mime: meta.mime || undefined,
    ts,
  });
}

export function lookupResponseMeta(url: string | undefined): ResponseMeta | undefined {
  if (!url) return undefined;
  pruneFilenameHints();
  return responseMetaByUrl.get(normalizeCaptureUrl(url));
}

function requestHeaderValue(header: { value?: string; binaryValue?: ArrayBuffer | number[] }): string | undefined {
  if (header.value !== undefined || !header.binaryValue) return header.value;
  const bytes = Array.isArray(header.binaryValue)
    ? Uint8Array.from(header.binaryValue)
    : new Uint8Array(header.binaryValue);
  return new TextDecoder().decode(bytes);
}

/**
 * Observe the request the tab actually made, including one that carried no
 * Cookie header. Values stay in memory only and are never logged — used to
 * replay the same hop the browser made.
 */
export function rememberRequestAuth(
  details: ChromiumBeforeSendHeadersDetails,
  options: { cookiesHidden?: boolean } = {},
): CapturedOriginAuth | undefined {
  const origin = httpOrigin(details.url);
  if (!origin) return undefined;
  const type = details.type?.toLowerCase();
  if (type && !(REQUEST_AUTH_TYPES as readonly string[]).includes(type)) return undefined;
  const headers = (details.requestHeaders ?? [])
    .filter((header) => REQUEST_AUTH_NAMES.has(header.name.toLowerCase()))
    .map((header) => ({ name: header.name, value: requestHeaderValue(header) ?? '' }))
    .filter((header) => header.value);
  // Chromium reports no headers at all for `<a download>` (`other`), and no
  // Cookie header to a listener registered without `extraHeaders`.
  const hidden = type === 'other' || options.cookiesHidden === true;
  const hop: ObservedHop = {
    url: normalizeCaptureUrl(details.url),
    origin,
    observed: !hidden || headers.length > 0,
    headers,
  };
  const ts = Date.now();
  const key = details.requestId ?? `anonymous-${anonymousRequests++}`;
  let request = requests.get(key);
  if (!request && details.requestId) {
    // A cross-origin redirect of `<a download>` continues under a new id.
    for (const [previous, entry] of requests) {
      if (entry.next === hop.url && entry.tabId === details.tabId
        && entry.hops[entry.hops.length - 1]?.observed === false) {
        requests.delete(previous);
        request = entry;
        break;
      }
    }
  }
  if (request) {
    requests.delete(key);
    if (request.hops.length < MAX_HOPS) request.hops.push(hop);
    else request.hops[MAX_HOPS - 1] = hop;
    request.next = undefined;
    request.ts = ts;
  } else {
    const created: StoredRequest = {
      hops: [hop],
      initiator: details.initiator || undefined,
      subframe: type === 'sub_frame'
        || details.frameType === 'sub_frame'
        || details.frameType === 'fenced_frame'
        || (details.frameId ?? 0) > 0,
      tabId: details.tabId,
      ts,
      download: false,
    };
    // One service worker serves normal + incognito tabs (spanning mode). Tag
    // the entry so a private session's auth never replays for a normal-profile
    // download, or the reverse.
    if (typeof details.tabId === 'number' && details.tabId >= 0) {
      created.profile = resolveTabIncognito(details.tabId).then(
        (incognito) => {
          created.incognito = incognito;
        },
        () => {
          // tab closed — leave unknown
        },
      );
    }
    request = created;
  }
  requests.set(key, request);
  pruneFilenameHints(ts);
  return headers.length > 0 ? { origin, headers } : undefined;
}

export function rememberRequestRedirect(details: ChromiumBeforeRedirectDetails): void {
  const request = details.requestId ? requests.get(details.requestId) : undefined;
  if (!request || !details.redirectUrl) return;
  request.next = normalizeCaptureUrl(details.redirectUrl);
  request.ts = Date.now();
}

function rememberRequestAnswered(requestId: string | undefined, download: boolean): void {
  const request = requestId ? requests.get(requestId) : undefined;
  if (!request) return;
  request.ts = Date.now();
  if (download) request.download = true;
}

/**
 * Entries with an unknown profile only serve normal-profile downloads; a
 * private download only takes auth proven to come from a private tab.
 */
function requestAuthMatchesProfile(entry: StoredRequest, incognito: boolean): boolean {
  if (entry.incognito === undefined) return !incognito;
  return entry.incognito === incognito;
}

/** Newest request that reached `url`. */
function findRequest(url: string | undefined, incognito: boolean): StoredRequest | undefined {
  if (!url) return undefined;
  const key = normalizeCaptureUrl(url);
  let best: StoredRequest | undefined;
  let bestRank = -1;
  for (const request of requests.values()) {
    if (!requestAuthMatchesProfile(request, incognito)) continue;
    const index = request.hops.findIndex((hop) => hop.url === key);
    if (index < 0) continue;
    const rank = (index === request.hops.length - 1 ? 2 : 0) + (request.download ? 1 : 0);
    if (rank >= bestRank) {
      best = request;
      bestRank = rank;
    }
  }
  return best;
}

/** Auth headers Chromium sent to exactly these URLs. */
export function lookupOriginAuth(
  urls: Array<string | undefined>,
  options: { incognito?: boolean } = {},
): CapturedOriginAuth[] {
  pruneFilenameHints();
  const incognito = options.incognito === true;
  const byOrigin = new Map<string, CapturedOriginAuth['headers']>();
  for (const url of urls) {
    const request = findRequest(url, incognito);
    const key = url ? normalizeCaptureUrl(url) : '';
    const hit = request?.hops.filter((hop) => hop.url === key).pop();
    if (!hit || hit.headers.length === 0 || byOrigin.has(hit.origin)) continue;
    byOrigin.set(hit.origin, hit.headers);
  }
  return [...byOrigin.entries()].map(([origin, headers]) => ({ origin, headers }));
}

/**
 * The request that produced a download. `url` may be a session URL from an
 * earlier request that led to the same file; that request's hops come first.
 */
export async function lookupObservedRequest(
  url: string,
  finalUrl: string | undefined,
  options: { incognito?: boolean } = {},
): Promise<ObservedRequest | undefined> {
  pruneFilenameHints();
  await Promise.all([...requests.values()].map((request) => request.profile));
  const incognito = options.incognito === true;
  const request = findRequest(finalUrl || url, incognito) ?? findRequest(url, incognito);
  if (!request) return undefined;
  let hops = request.hops;
  const start = normalizeCaptureUrl(url);
  if (!hops.some((hop) => hop.url === start)) {
    const earlier = findRequest(start, incognito);
    if (earlier && earlier !== request) {
      hops = [...earlier.hops.slice(earlier.hops.findIndex((hop) => hop.url === start)), ...hops];
    }
  }
  let topUrl: string | undefined;
  if (request.subframe && typeof request.tabId === 'number' && request.tabId >= 0) {
    try {
      const tab = await tabsApi()?.get?.(request.tabId);
      topUrl = tab?.url || tab?.pendingUrl || undefined;
    } catch {
      // Unknown top-level page: the subframe counts as cross-site.
    }
  }
  return {
    hops: hops.map((hop) => ({ ...hop })),
    initiator: request.initiator,
    subframe: request.subframe,
    topUrl,
    tabId: request.tabId,
  };
}

export function rememberResponseFilenameHint(
  details: ChromiumHeadersReceivedDetails,
): FilenameHint | undefined {
  const url = details.url;
  if (!url.startsWith('http://') && !url.startsWith('https://')) {
    return undefined;
  }
  if (!isDownloadRequestType(details.type)) {
    return undefined;
  }
  const disposition = headerValue(details.responseHeaders, 'content-disposition') ?? '';
  const filename = filenameFromContentDisposition(disposition);
  const mime = (headerValue(details.responseHeaders, 'content-type') ?? '')
    .toLowerCase()
    .split(';')[0]
    .trim();
  rememberRequestAnswered(
    details.requestId,
    /\battachment\b/i.test(disposition) || Boolean(filename) || mimeLooksLikeDownload(mime),
  );
  rememberResponseMeta(url, {
    method: details.method,
    statusCode: details.statusCode,
    mime,
    type: details.type,
  });
  if (details.method && details.method.toUpperCase() !== 'GET') {
    return undefined;
  }
  if (details.statusCode != null && details.statusCode !== 200 && details.statusCode !== 206) {
    return undefined;
  }
  const totalBytes = contentLength(details.responseHeaders);
  const hasAttachment = /\battachment\b/i.test(disposition);
  const downloadLike =
    Boolean(filename)
    || hasAttachment
    || mimeLooksLikeDownload(mime);
  if (!downloadLike || (!filename && totalBytes == null && !hasAttachment)) {
    return undefined;
  }
  const hint: FilenameHint = { filename, totalBytes, hasAttachment, mime: mime || undefined, ts: Date.now() };
  pruneFilenameHints(hint.ts);
  filenameHints.set(normalizeCaptureUrl(url), hint);
  return hint;
}

export function lookupFilenameHint(url: string | undefined): FilenameHint | undefined {
  if (!url) return undefined;
  pruneFilenameHints();
  return filenameHints.get(normalizeCaptureUrl(url));
}

export function rememberDeterminedFilename(id: number, filename?: string): void {
  const name = filename?.split(/[\\/]/).pop()?.trim();
  if (!name) return;
  pruneFilenameHints();
  determinedFilenames.set(id, { filename: name, ts: Date.now() });
}

export function lookupDeterminedFilename(id: number | undefined): string | undefined {
  if (id == null) return undefined;
  pruneFilenameHints();
  return determinedFilenames.get(id)?.filename;
}

export function hasDeterminedFilename(id: number | undefined): boolean {
  return lookupDeterminedFilename(id) !== undefined;
}

function hintNamesForDownload(item: {
  id?: number;
  url?: string;
  finalUrl?: string;
}): Array<string | undefined> {
  return [
    lookupFilenameHint(item.finalUrl)?.filename,
    lookupFilenameHint(item.url)?.filename,
    lookupDeterminedFilename(item.id),
    lookupDownloadAttrHint(item.finalUrl),
    lookupDownloadAttrHint(item.url),
  ];
}

export function resolveSuggestedFilename(item: {
  id?: number;
  url?: string;
  finalUrl?: string;
  filename?: string;
}): string | undefined {
  return preferredSuggestedFilename(
    ...hintNamesForDownload(item),
    item.filename,
    urlPathnameBasename(item.finalUrl),
    urlPathnameBasename(item.url),
  );
}

type ChromiumWebRequestApi = {
  onHeadersReceived?: {
    addListener(
      listener: (details: ChromiumHeadersReceivedDetails) => void,
      filter: { urls: string[]; types?: string[] },
      extraInfoSpec: string[],
    ): void;
  };
  onBeforeSendHeaders?: {
    addListener(
      listener: (details: ChromiumBeforeSendHeadersDetails) => void,
      filter: { urls: string[]; types?: string[] },
      extraInfoSpec: string[],
    ): void;
  };
  onBeforeRedirect?: {
    addListener(
      listener: (details: ChromiumBeforeRedirectDetails) => void,
      filter: { urls: string[]; types?: string[] },
    ): void;
  };
};

export function getChromiumWebRequest(): ChromiumWebRequestApi | null {
  if (navigator.userAgent.toLowerCase().includes('firefox')) {
    return null;
  }
  const wr = (browser as unknown as { webRequest?: ChromiumWebRequestApi }).webRequest;
  if (!wr?.onHeadersReceived && !wr?.onBeforeSendHeaders) {
    return null;
  }
  return wr ?? null;
}

export function getChromiumDeterminingFilenameApi(): {
  addListener(listener: (item: ChromiumDeterminingFilenameItem, suggest: SuggestFn) => void): void;
} | null {
  if (navigator.userAgent.toLowerCase().includes('firefox')) {
    return null;
  }
  const api = (globalThis as {
    chrome?: {
      downloads?: {
        onDeterminingFilename?: {
          addListener(
            listener: (item: ChromiumDeterminingFilenameItem, suggest: SuggestFn) => void,
          ): void;
        };
      };
    };
  }).chrome?.downloads?.onDeterminingFilename;
  return api ?? null;
}

/**
 * Observe Chrome's determined name. Always `suggest()` with no override —
 * rewriting the shelf name is a side effect when we are not capturing.
 * Chrome times out if suggest is not called synchronously.
 */
export function applyDeterminedFilename(
  item: ChromiumDeterminingFilenameItem,
  suggest: SuggestFn,
): string | undefined {
  try {
    suggest();
  } catch {
    // already settled / API rejected a second suggest
  }
  rememberDeterminedFilename(item.id, item.filename);
  return resolveSuggestedFilename(item);
}

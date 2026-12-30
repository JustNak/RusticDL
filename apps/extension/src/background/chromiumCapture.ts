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
  method?: string;
  statusCode?: number;
  type?: string;
  responseHeaders?: Array<{ name: string; value?: string }>;
};

export type ChromiumBeforeSendHeadersDetails = {
  url: string;
  tabId?: number;
  type?: string;
  requestHeaders?: Array<{ name: string; value?: string }>;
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
type StoredRequestAuth = CapturedOriginAuth & {
  ts: number;
  /** Resolved from the tab; undefined while unknown (no tab / lookup failed). */
  incognito?: boolean;
};
const requestAuthByUrl = new Map<string, StoredRequestAuth>();
const requestAuthByOrigin = new Map<string, StoredRequestAuth>();

type TabIncognitoResolver = (tabId: number) => Promise<boolean | undefined>;

let resolveTabIncognito: TabIncognitoResolver = async (tabId) => {
  const tabs = (browser as unknown as {
    tabs?: { get(id: number): Promise<{ incognito?: boolean }> };
  }).tabs;
  if (!tabs?.get) return undefined;
  const tab = await tabs.get(tabId);
  return tab?.incognito;
};

export function setTabIncognitoResolverForTests(resolver: TabIncognitoResolver): void {
  resolveTabIncognito = resolver;
}

export function resetRequestAuthForTests(): void {
  requestAuthByUrl.clear();
  requestAuthByOrigin.clear();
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
  pruneMap(requestAuthByUrl, now);
  pruneMap(requestAuthByOrigin, now);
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

/**
 * Observe Cookie / Authorization the tab actually sent. Values stay in memory
 * only and are never logged — used to replay the same hop the browser made.
 */
export function rememberRequestAuth(
  details: ChromiumBeforeSendHeadersDetails,
): CapturedOriginAuth | undefined {
  const origin = httpOrigin(details.url);
  if (!origin) return undefined;
  const type = details.type?.toLowerCase();
  if (type && !(REQUEST_AUTH_TYPES as readonly string[]).includes(type)) return undefined;
  const headers = (details.requestHeaders ?? [])
    .filter((header) => REQUEST_AUTH_NAMES.has(header.name.toLowerCase()) && header.value)
    .map((header) => ({ name: header.name, value: header.value as string }));
  if (headers.length === 0) return undefined;
  const captured: StoredRequestAuth = { origin, headers, ts: Date.now() };
  pruneFilenameHints(captured.ts);
  requestAuthByUrl.set(normalizeCaptureUrl(details.url), captured);
  requestAuthByOrigin.set(origin, captured);
  // One service worker serves normal + incognito tabs (spanning mode). Tag
  // the entry so a private session's auth never replays for a normal-profile
  // download, or the reverse.
  if (typeof details.tabId === 'number' && details.tabId >= 0) {
    void resolveTabIncognito(details.tabId).then(
      (incognito) => {
        captured.incognito = incognito;
      },
      () => {
        // tab closed — leave unknown
      },
    );
  }
  return { origin, headers };
}

/**
 * Entries with an unknown profile only serve normal-profile downloads; a
 * private download only takes auth proven to come from a private tab.
 */
function requestAuthMatchesProfile(entry: StoredRequestAuth, incognito: boolean): boolean {
  if (entry.incognito === undefined) return !incognito;
  return entry.incognito === incognito;
}

export function lookupOriginAuth(
  urls: Array<string | undefined>,
  options: { incognito?: boolean } = {},
): CapturedOriginAuth[] {
  pruneFilenameHints();
  const incognito = options.incognito === true;
  const byOrigin = new Map<string, CapturedOriginAuth['headers']>();
  for (const url of urls) {
    if (!url) continue;
    const fromUrl = requestAuthByUrl.get(normalizeCaptureUrl(url));
    const origin = httpOrigin(url);
    const fromOrigin = origin ? requestAuthByOrigin.get(origin) : undefined;
    const hit = [fromUrl, fromOrigin].find(
      (entry): entry is StoredRequestAuth =>
        Boolean(entry && requestAuthMatchesProfile(entry, incognito)),
    );
    if (!hit || byOrigin.has(hit.origin)) continue;
    byOrigin.set(hit.origin, hit.headers);
  }
  return [...byOrigin.entries()].map(([origin, headers]) => ({ origin, headers }));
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
      listener: (details: { url: string; redirectUrl?: string; method?: string; type?: string }) => void,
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

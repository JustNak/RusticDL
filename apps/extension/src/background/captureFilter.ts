/**
 * Shared download-capture heuristics (Firefox webRequest + downloads.onCreated).
 *
 * Bias: miss an exotic file rather than steal page data fetches. Sites routinely
 * serve `.csv` / `.json` as live APIs (Nexus Mods download-count stats, etc.).
 *
 * File hosts (Gofile, Buzzheavier, SteamRIP mirrors) often emit a tiny HTML
 * "ticket" / wait page with `Content-Disposition: filename="Game.rar"` (~3 KB)
 * *before* the real archive. Catching that stub cancels the real transfer and
 * completes a 3 KB `.rar` of HTML. Known-small bodies are never captured.
 */
import {
  isUrlHostExcludedByPatterns,
  type ExtensionIntegrationSettings,
} from '@rusticdl/protocol';

/**
 * Skip known-size responses smaller than this. A 3 KB `.rar` is a wait-page
 * stub, not a user file. Context-menu still works for tiny legit files.
 */
export const MIN_CAPTURE_BYTES = 8 * 1024;

/**
 * Desktop ask-mode waits 5 minutes. Keep a capture family (and LMS redirect
 * map) until that prompt settles, plus a short grace for Drive/CDN hops.
 */
export const CAPTURE_SESSION_TTL_MS = 6 * 60 * 1000;

/**
 * Extensions that pages commonly fetch as data, not as user-initiated files.
 * Even if the user added them to capturedFileExtensions, filename-alone is
 * never enough — need a download MIME / top-level navigation.
 */
export const WEAK_CAPTURE_EXTENSIONS = new Set([
  'csv',
  'tsv',
  'json',
  'xml',
  'txt',
  'html',
  'htm',
  'js',
  'mjs',
  'css',
  'map',
]);

/** MIME substrings that mean "this is a real file the browser is saving". */
export const DOWNLOAD_ITEM_MIME_HINTS = [
  'octet-stream',
  'force-download',
  'x-download',
  'application/download',
  'zip',
  'x-rar',
  'x-7z',
  'x-tar',
  'gzip',
  'x-bzip',
  'x-xz',
  'zstd',
  'lzma',
  'lz4',
  'pdf',
  'msdownload',
  'x-msi',
  'x-ms-installer',
  'portable-executable',
  'x-executable',
  'x-dosexec',
  'x-mach-binary',
  'x-elf',
  'appimage',
  'java-archive',
  'android.package',
  'x-iso9660',
  'x-cd-image',
  'x-raw-disk-image',
  'x-apple-diskimage',
  'x-debian',
  'x-redhat-package',
  'vnd.ms-cab-compressed',
  'x-bittorrent',
  'epub+zip',
  'x-mobipocket-ebook',
  'vnd.ms-excel',
  'vnd.ms-powerpoint',
  'msword',
  'officedocument',
  'opendocument',
];

export type DownloadItemLike = {
  url: string;
  finalUrl?: string;
  filename?: string;
  mime?: string;
  totalBytes?: number;
  fileSize?: number;
  bytesReceived?: number;
  referrer?: string;
  byExtensionId?: string;
  incognito?: boolean;
  cookieStoreId?: string;
  /** Content-Disposition: attachment from header hints. */
  hasAttachment?: boolean;
  /** Observed HTTP method (e.g. GET / POST) from webRequest. */
  httpMethod?: string;
  /** Observed HTTP status code from webRequest. */
  statusCode?: number;
};

/** Prefer Firefox totalBytes, then fileSize (totalBytes is often -1 onCreated). */
export function knownDownloadBytes(item: DownloadItemLike): number | undefined {
  if (item.totalBytes && item.totalBytes > 0) return item.totalBytes;
  if (item.fileSize && item.fileSize > 0) return item.fileSize;
  return undefined;
}

/** True when known total size or received bytes already prove the body is not a tiny stub. */
export function hasProvenMinBytes(item: DownloadItemLike): boolean {
  const known = knownDownloadBytes(item);
  if (known != null) return known >= MIN_CAPTURE_BYTES;
  return typeof item.bytesReceived === 'number' && item.bytesReceived >= MIN_CAPTURE_BYTES;
}

export function filenameExtension(filename: string | undefined): string | undefined {
  if (!filename) return undefined;
  const base = filename.split(/[\\/]/).pop() ?? filename;
  const dot = base.lastIndexOf('.');
  if (dot < 0 || dot === base.length - 1) return undefined;
  const ext = base.slice(dot + 1).toLowerCase();
  if (!/^[a-z0-9]{1,10}$/.test(ext)) return undefined;
  return ext;
}

/** Last path segment, ignoring folders Chrome/Firefox put on DownloadItem.filename. */
export function downloadBasename(filename: string | undefined): string | undefined {
  const base = filename?.split(/[\\/]/).pop()?.trim();
  return base || undefined;
}

/**
 * Parse Content-Disposition `filename` / `filename*` (RFC 6266 / RFC 5987).
 * Handles arbitrary charsets/language tags (`UTF-8'en'...`), quoted values
 * containing semicolons or escaped quotes, and strips any path segments.
 */
export function filenameFromContentDisposition(value: string): string | undefined {
  const star = value.match(/filename\*\s*=\s*"?([^;"\r\n]+)"?/i);
  if (star?.[1]) {
    const raw = star[1].trim().replace(/^[^']*'[^']*'/, '');
    try {
      const decoded = downloadBasename(decodeURIComponent(raw));
      if (decoded) return decoded;
    } catch {
      const fallback = downloadBasename(raw);
      if (fallback) return fallback;
    }
  }
  const quoted = value.match(/filename\s*=\s*"((?:\\.|[^"\\])*)"/i);
  if (quoted?.[1]) {
    const unescaped = quoted[1].replace(/\\(.)/g, '$1').trim();
    const base = downloadBasename(unescaped);
    if (base) return base;
  }
  const unquoted = value.match(/filename\s*=\s*([^;\r\n]+)/i);
  if (unquoted?.[1]) {
    return downloadBasename(unquoted[1].trim().replace(/^"|"$/g, ''));
  }
  return undefined;
}

/**
 * True when the name is a CDN token / Chrome temp name, not a user-facing file.
 */
export function isWeakSuggestedFilename(filename: string | undefined): boolean {
  const base = downloadBasename(filename);
  if (!base) return true;
  if (/\.crdownload$/i.test(base)) return true;
  if (/^unconfirmed\s+\d+/i.test(base)) return true;
  if (/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(base)) {
    return true;
  }
  return /^[0-9a-f]{20,}$/i.test(base);
}

/** Prefer a Content-Disposition / Chrome-determined name over a URL token. */
export function preferredSuggestedFilename(
  ...candidates: Array<string | undefined>
): string | undefined {
  const names = candidates
    .map(downloadBasename)
    .filter((value): value is string => Boolean(value));
  return names.find((name) => !isWeakSuggestedFilename(name)) ?? names[0];
}

export function isWeakCaptureExtension(ext: string | undefined): boolean {
  return Boolean(ext && WEAK_CAPTURE_EXTENSIONS.has(ext));
}

/**
 * Documents browsers commonly preview in-page (chat widgets, PDF.js, Office
 * viewers). XHR / plugin fetches of these are not downloads unless the server
 * marks them `Content-Disposition: attachment`.
 */
export const PREVIEWABLE_CAPTURE_EXTENSIONS = new Set([
  'pdf',
  'doc',
  'docx',
  'ppt',
  'pptx',
  'xls',
  'xlsx',
]);

const PREVIEWABLE_CAPTURE_MIME = new Set([
  'application/pdf',
  'application/msword',
  'application/vnd.ms-excel',
  'application/vnd.ms-powerpoint',
  'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
  'application/vnd.openxmlformats-officedocument.presentationml.presentation',
]);

export function isPreviewableMime(mime: string | undefined): boolean {
  const normalizedMime = mime?.split(';')[0].trim().toLowerCase();
  return Boolean(normalizedMime && PREVIEWABLE_CAPTURE_MIME.has(normalizedMime));
}

export function isPreviewableDownload(ext: string | undefined, mime: string | undefined): boolean {
  if (ext && PREVIEWABLE_CAPTURE_EXTENSIONS.has(ext.toLowerCase())) return true;
  return isPreviewableMime(mime);
}

/** Page documents / XHR-style payloads — never treat as a file download. */
export function isPageOrApiMime(mime: string): boolean {
  if (!mime) return false;
  if (
    mime === 'text/plain' ||
    mime === 'text/html' ||
    mime === 'text/css' ||
    mime === 'text/javascript' ||
    mime === 'text/csv' ||
    mime === 'text/tab-separated-values' ||
    mime === 'application/json' ||
    mime === 'application/javascript' ||
    mime === 'application/xml' ||
    mime === 'application/xhtml+xml' ||
    mime === 'application/csv' ||
    mime === 'text/xml'
  ) {
    return true;
  }
  if (mime.startsWith('text/html')) return true;
  if (mime.endsWith('+json') || mime.endsWith('+xml')) return true;
  return false;
}

export function mimeLooksLikeDownload(mime: string): boolean {
  if (!mime) return false;
  return DOWNLOAD_ITEM_MIME_HINTS.some((hint) => mime.includes(hint));
}

/**
 * downloads.onCreated filter (Firefox fallback + Chromium primary).
 *
 * Never capture just because a filename exists — Firefox always supplies one,
 * and pages fetch `.csv` / `.json` as data.
 */
export function shouldCaptureDownloadItem(
  item: DownloadItemLike,
  settings: ExtensionIntegrationSettings,
): boolean {
  if (!settings.enabled || settings.downloadHandoffMode === 'off') return false;
  const url = item.finalUrl || item.url;
  if (!url || !(url.startsWith('http://') || url.startsWith('https://'))) return false;
  if (
    isUrlHostExcludedByPatterns(url, settings.excludedHosts)
    || (item.url && item.url !== url && isUrlHostExcludedByPatterns(item.url, settings.excludedHosts))
  ) {
    return false;
  }
  if (
    shouldSkipAppOwnedDownloadOrigin({
      url: item.url,
      finalUrl: item.finalUrl,
      referrer: item.referrer,
    })
  ) {
    return false;
  }
  if (item.byExtensionId) return false;
  if (url.startsWith('blob:') || url.startsWith('data:')) return false;

  // Non-GET requests (e.g. form POST) cannot be replayed safely as desktop GET.
  if (item.httpMethod && item.httpMethod.toUpperCase() !== 'GET') return false;
  // HTTP errors (404/500 error pages) are not downloads.
  if (item.statusCode != null && item.statusCode !== 200 && item.statusCode !== 206) return false;

  const mime = (item.mime || '').toLowerCase().split(';')[0].trim();
  const ext = filenameExtension(item.filename);
  const ignored = new Set(
    (settings.ignoredFileExtensions ?? []).map((e) => e.toLowerCase()),
  );
  if (ext && ignored.has(ext)) return false;

  const captured = new Set(settings.capturedFileExtensions.map((e) => e.toLowerCase()));
  const strongName = Boolean(ext && captured.has(ext) && !isWeakCaptureExtension(ext));
  const dispositionHint = mimeLooksLikeDownload(mime);
  const hasAttachment = item.hasAttachment === true;

  // In-page PDF/Office previews (Grok, PDF.js) must not prompt. A .docx
  // served as octet-stream (Canvas → Drive) is a real shelf save.
  if (
    !hasAttachment
    && isPreviewableDownload(ext, mime)
    && (!mime || isPreviewableMime(mime))
  ) {
    return false;
  }

  // text/plain is common for user-added .log/.srt; only veto weak/unknown names.
  if (isPageOrApiMime(mime) && !strongName) return false;

  // Media MIME types are usually page assets; allow only when the filename matches
  // a user-configured *strong* captured extension (e.g. user added mp3/mp4/png).
  if (
    (mime.startsWith('image/') ||
      mime.startsWith('audio/') ||
      mime.startsWith('video/') ||
      mime.startsWith('font/')) &&
    !strongName
  ) {
    return false;
  }

  const knownBytes = knownDownloadBytes(item);
  // Known-small bodies are stubs even with a captured extension.
  if (knownBytes != null && knownBytes < MIN_CAPTURE_BYTES) {
    return false;
  }

  if (isWeakCaptureExtension(ext)) {
    return Boolean(ext && captured.has(ext) && dispositionHint);
  }

  if (strongName) return true;
  // Explicit Content-Disposition: attachment paired with a binary download MIME
  // (e.g. huge.bin, .img, .AppImage, .gguf, .mkv) is a real file download.
  if (hasAttachment && dispositionHint) return true;
  if (ext) {
    // When the user explicitly cleared capturedFileExtensions, rely on MIME hints.
    return captured.size === 0 && dispositionHint;
  }
  // Extension-less determined filenames (e.g. `/get?id=5` → `get` or CDN UUID
  // tokens) with a download MIME are real browser downloads; empty/missing
  // filenames must wait for filename determination instead of capturing blindly.
  const name = downloadBasename(item.filename);
  return Boolean(name && dispositionHint);
}

/**
 * True when Chromium's downloads.onCreated fired before Chrome determined the
 * final filename (e.g. `<a download="app.zip">`, inline `.zip`, `/get?id=5`,
 * or a CDN UUID token) and the response otherwise passes every capture veto.
 */
export function shouldWaitForDownloadName(
  item: DownloadItemLike,
  settings: ExtensionIntegrationSettings,
): boolean {
  if (!isWeakSuggestedFilename(item.filename)) return false;
  return shouldCaptureDownloadItem(
    {
      ...item,
      filename: '__pending_name__',
      totalBytes: knownDownloadBytes(item) ?? MIN_CAPTURE_BYTES,
    },
    settings,
  );
}

/**
 * True when onCreated fired before Firefox filled in `totalBytes` for a
 * would-be capture. Wait for downloads.onChanged so we can reject a 3 KB stub
 * instead of handing it off at `totalBytes: -1`.
 */
export function shouldWaitForDownloadSize(
  item: DownloadItemLike,
  settings: ExtensionIntegrationSettings,
): boolean {
  if (knownDownloadBytes(item) != null || hasProvenMinBytes(item)) return false;
  // Assume a non-stub size so wait matches the eventual capture decision.
  return shouldCaptureDownloadItem({ ...item, totalBytes: MIN_CAPTURE_BYTES }, settings);
}

/** Wait for size before capturing unknown-size strong names (3 KB wait-page stubs). */
export function downloadCreatedAction(
  item: DownloadItemLike,
  settings: ExtensionIntegrationSettings,
): 'wait' | 'capture' | 'ignore' {
  if (shouldWaitForDownloadSize(item, settings)) return 'wait';
  if (shouldCaptureDownloadItem(item, settings)) return 'capture';
  return 'ignore';
}

/** Pause immediately — do not let Firefox keep reading the body while we wait or hand off. */
export function shouldPauseDownloadItem(
  item: DownloadItemLike,
  settings: ExtensionIntegrationSettings,
): boolean {
  const action = downloadCreatedAction(item, settings);
  return action === 'capture' || action === 'wait';
}

/** Strip hash so the same file is recognized after a fragment-only change. */
export function normalizeCaptureUrl(url: string): string {
  try {
    const parsed = new URL(url);
    parsed.hash = '';
    return parsed.href;
  } catch {
    return url;
  }
}

/**
 * Firefox collision names: `file (1).rar` / `file(1).rar`.
 * Only strip 1–2 digit suffixes so `Game (2024).rar` stays intact.
 */
export function canonicalDownloadFilename(filename: string | undefined): string | undefined {
  if (!filename) return undefined;
  const base = filename.split(/[\\/]/).pop() ?? filename;
  const stripped = base.replace(/\s*\(\d{1,2}\)(?=\.[^.]+$)/, '');
  return stripped || undefined;
}

export type InterceptedDownload = {
  url: string;
  filename?: string;
  ts: number;
};

/**
 * True when this downloads.onCreated item is the browser ghost of a capture
 * we already canceled (blocking webRequest) or claimed for handoff.
 */
export function matchesInterceptedDownload(
  item: Pick<DownloadItemLike, 'url' | 'finalUrl' | 'filename'>,
  intercepted: Iterable<InterceptedDownload>,
  now = Date.now(),
  ttlMs = 15_000,
): boolean {
  const itemUrls = [item.url, item.finalUrl]
    .filter((value): value is string => Boolean(value))
    .map(normalizeCaptureUrl);
  const itemName = canonicalDownloadFilename(item.filename);

  for (const entry of intercepted) {
    if (now - entry.ts > ttlMs) continue;
    if (itemUrls.includes(normalizeCaptureUrl(entry.url))) return true;
    const entryName = canonicalDownloadFilename(entry.filename);
    if (itemName && entryName && itemName === entryName) return true;
  }
  return false;
}

export const RESTORE_SKIP_TTL_MS = 15_000;

export function pruneTimestampMap(
  map: Map<string, number>,
  now = Date.now(),
  ttlMs = RESTORE_SKIP_TTL_MS,
): void {
  for (const [key, ts] of map) {
    if (now - ts > ttlMs) map.delete(key);
  }
}

/**
 * If this hop belongs to a restored (dismissed) download, remember the current
 * URL and requestId so later Drive / CDN redirects stay skipped.
 */
export function followRestoreSkip(args: {
  url?: string;
  requestId?: string;
  skippedUrls: Map<string, number>;
  skippedRequestIds: Map<string, number>;
  sessionUrl?: string;
  now?: number;
  ttlMs?: number;
}): boolean {
  const now = args.now ?? Date.now();
  const ttlMs = args.ttlMs ?? RESTORE_SKIP_TTL_MS;
  pruneTimestampMap(args.skippedUrls, now, ttlMs);
  pruneTimestampMap(args.skippedRequestIds, now, ttlMs);

  const urlKey = args.url ? normalizeCaptureUrl(args.url) : undefined;
  const sessionKey = args.sessionUrl ? normalizeCaptureUrl(args.sessionUrl) : undefined;
  const urlHit = Boolean(
    (urlKey && args.skippedUrls.has(urlKey))
    || (sessionKey && args.skippedUrls.has(sessionKey)),
  );
  const idHit = Boolean(args.requestId && args.skippedRequestIds.has(args.requestId));
  if (!urlHit && !idHit) return false;

  if (urlKey) args.skippedUrls.set(urlKey, now);
  if (sessionKey) args.skippedUrls.set(sessionKey, now);
  if (args.requestId) args.skippedRequestIds.set(args.requestId, now);
  return true;
}

/**
 * Chrome `downloads` fills `finalUrl` after an LMS/app gateway redirects to
 * Drive, Inst-FS, or a CDN. That hop often carries a one-time token the
 * browser already used. Replay the original http(s) URL so the desktop can
 * mint a fresh Location with the tab session.
 */
const REDIRECT_TTL_MS = CAPTURE_SESSION_TTL_MS;
const MAX_REDIRECT_ENTRIES = 500;
const redirectSessionByUrl = new Map<string, { sessionUrl: string; ts: number; crossedSites: boolean }>();

export function httpOrigin(url: string | undefined): string | undefined {
  if (!url) return undefined;
  try {
    const parsed = new URL(url);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return undefined;
    return parsed.origin;
  } catch {
    return undefined;
  }
}

export function isHttpDownloadUrl(url: string | undefined): url is string {
  return Boolean(httpOrigin(url));
}

/** One-time Inst-FS / Drive / verifier hops the browser may already have used. */
export function isEphemeralSignedUrl(url: string | undefined): boolean {
  if (!url) return false;
  try {
    const parsed = new URL(url);
    const host = parsed.hostname.toLowerCase();
    const path = parsed.pathname.toLowerCase();
    const query = parsed.search.toLowerCase();
    if (
      host.includes('inst-fs')
      || host.endsWith('.inscloudgate.net')
      || host.endsWith('.googleusercontent.com')
    ) {
      return true;
    }
    if (query.includes('verifier=') || /[?&]confirm=/.test(parsed.search)) {
      return true;
    }
    if (
      (host === 'drive.google.com' || host.endsWith('.drive.google.com'))
      && (path.includes('/uc') || path.includes('/download'))
      && (query.includes('export=download') || query.includes('confirm='))
    ) {
      return true;
    }
    return false;
  } catch {
    return false;
  }
}

/** LMS / app gateway that can mint a fresh signed Location with the tab session. */
export function isSessionGatewayUrl(url: string | undefined): boolean {
  if (!url) return false;
  try {
    const parsed = new URL(url);
    const host = parsed.hostname.toLowerCase();
    const path = parsed.pathname;
    const query = parsed.search.toLowerCase();
    if (query.includes('download_frd=')) return true;
    if (/\/files\/\d+\/download\/?$/i.test(path)) return true;
    if (/\/courses\/\d+\/files\/\d+/i.test(path)) return true;
    if (
      (host.includes('instructure') || host.includes('canvas'))
      && /\/download\/?$/i.test(path)
    ) {
      return true;
    }
    return false;
  } catch {
    return false;
  }
}

function pruneDownloadRedirects(now = Date.now()): void {
  for (const [key, entry] of redirectSessionByUrl) {
    if (now - entry.ts > REDIRECT_TTL_MS) redirectSessionByUrl.delete(key);
  }
  while (redirectSessionByUrl.size > MAX_REDIRECT_ENTRIES) {
    const oldest = redirectSessionByUrl.keys().next().value;
    if (oldest === undefined) break;
    redirectSessionByUrl.delete(oldest);
  }
}

export function resetDownloadRedirectsForTests(): void {
  redirectSessionByUrl.clear();
}

/**
 * Remember GET redirect chains (`from` → `to`) so handoff replays the original
 * URL rather than an intermediate/final hop that may carry a consumed token.
 * Non-GET redirects (e.g. POST → 303 → GET) are not chained back to the POST.
 */
export function rememberDownloadRedirect(from: string, to: string, method?: string): void {
  if (!isHttpDownloadUrl(from) || !isHttpDownloadUrl(to)) return;
  if (method && method.toUpperCase() !== 'GET') return;
  pruneDownloadRedirects();
  const fromKey = normalizeCaptureUrl(from);
  const toKey = normalizeCaptureUrl(to);
  if (fromKey === toKey) return;
  const inherited = redirectSessionByUrl.get(fromKey)?.sessionUrl;
  const session = isSessionGatewayUrl(from)
    ? from
    : inherited ?? from;
  if (!session || !isHttpDownloadUrl(session)) return;
  const crossedSites = redirectSessionByUrl.get(fromKey)?.crossedSites === true
    || !isSameSiteForCookies(from, to)
    || !isSameSiteForCookies(session, to);
  const rec = { sessionUrl: session, ts: Date.now(), crossedSites };
  redirectSessionByUrl.set(fromKey, rec);
  redirectSessionByUrl.set(toKey, rec);
}

export function lookupRedirectSessionUrl(url: string | undefined): string | undefined {
  if (!url) return undefined;
  pruneDownloadRedirects();
  return redirectSessionByUrl.get(normalizeCaptureUrl(url))?.sessionUrl;
}

/** True when any hop of the remembered chain that reached `url` crossed sites. */
export function redirectChainCrossedSites(url: string | undefined): boolean {
  if (!url) return false;
  pruneDownloadRedirects();
  return redirectSessionByUrl.get(normalizeCaptureUrl(url))?.crossedSites === true;
}

/** Product rule, not settings.excludedHosts: putting Drive there would drop LMS remint. */
const APP_OWNED_DOWNLOAD_ORIGINS: readonly string[] = [
  'drive.google.com',
  'googleusercontent.com',
  'dropbox.com',
  'dropboxusercontent.com',
  'onedrive.live.com',
  '1drv.ms',
  'sharepoint.com',
  'box.com',
  'boxcloud.com',
  'mega.nz',
  'mega.co.nz',
  'web.telegram.org',
];

export function shouldSkipAppOwnedDownloadOrigin(args: {
  url?: string;
  finalUrl?: string;
  pageUrl?: string;
  referrer?: string;
}): boolean {
  const urls = [args.url, args.finalUrl, args.pageUrl, args.referrer];
  if (urls.some((value) => isSessionGatewayUrl(value))) {
    return false;
  }
  const remembered =
    lookupRedirectSessionUrl(args.url) ?? lookupRedirectSessionUrl(args.finalUrl);
  if (isSessionGatewayUrl(remembered)) {
    return false;
  }
  return urls.some((value) => Boolean(value && isUrlHostExcludedByPatterns(value, APP_OWNED_DOWNLOAD_ORIGINS)));
}

export function handoffUrlForCapturedDownload(item: {
  url?: string;
  finalUrl?: string;
  originalMethod?: string;
}): string | undefined {
  const original = isHttpDownloadUrl(item.url) ? item.url : undefined;
  const final = isHttpDownloadUrl(item.finalUrl) ? item.finalUrl : undefined;
  const remembered = lookupRedirectSessionUrl(final)
    ?? lookupRedirectSessionUrl(original);
  if (remembered && isHttpDownloadUrl(remembered)) {
    return remembered;
  }
  if (item.originalMethod && item.originalMethod.toUpperCase() !== 'GET' && final) {
    return final;
  }
  return original || final;
}

/** First http(s) URL per origin — Canvas session plus Drive/CDN hop. */
export function cookieUrlsForHandoff(urls: Array<string | undefined>): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const url of urls) {
    const origin = httpOrigin(url);
    if (!url || !origin || seen.has(origin)) continue;
    seen.add(origin);
    out.push(url);
  }
  return out;
}

/**
 * Chromium CookieStore has no `incognito` field. Guessing store "0" and
 * passing it to cookies.getAll can return an empty list in an MV3 worker.
 * Only pin a store when the download gave cookieStoreId (Firefox) or the
 * store actually exposes incognito.
 */
export function cookieStoreIdForHandoff(
  stores: Array<{ id: string; incognito?: boolean }>,
  extra: { incognito?: boolean; cookieStoreId?: string },
): string | undefined {
  if (extra.cookieStoreId) return extra.cookieStoreId;
  // Never guess store "0" — Chromium MV3 getAll({ storeId: "0" }) can return [].
  if (extra.incognito === true) {
    return stores.find((store) => store.incognito === true)?.id;
  }
  return undefined;
}

export function urlIsClaimed(
  url: string | undefined,
  claimedUrls: Iterable<string>,
): boolean {
  if (!url) return false;
  const normalized = normalizeCaptureUrl(url);
  for (const claimed of claimedUrls) {
    if (normalizeCaptureUrl(claimed) === normalized) return true;
  }
  return false;
}

function isIpLiteralHost(host: string): boolean {
  return host.includes(':') || host.startsWith('[') || /^\d{1,3}(?:\.\d{1,3}){3}$/.test(host);
}

/**
 * Conservative same-site test for cookie scoping (no public-suffix list).
 * Schemeful; hosts must match or be a parent/child domain. Sibling subdomains
 * (`www.a.com` vs `dl.a.com`) count as cross-site. This only decides which
 * cookies come out of the jar when the browser's own request headers are
 * unknown; observed headers are replayed as the browser sent them.
 */
export function isSameSiteForCookies(
  targetUrl: string | undefined,
  initiatorUrl: string | undefined,
): boolean {
  if (!targetUrl || !initiatorUrl) return false;
  try {
    const target = new URL(targetUrl);
    const initiator = new URL(initiatorUrl);
    if (target.protocol !== initiator.protocol) return false;
    const a = target.hostname.toLowerCase();
    const b = initiator.hostname.toLowerCase();
    if (!a || !b) return false;
    if (a === b) return true;
    if (isIpLiteralHost(a) || isIpLiteralHost(b)) return false;
    return a.endsWith(`.${b}`) || b.endsWith(`.${a}`);
  } catch {
    return false;
  }
}

/**
 * Every domain that can own cookies sent to `host`. `cookies.getAll` with a
 * domain returns that domain's cookies and its subdomains', never a parent's.
 */
export function cookieSearchDomains(host: string): string[] {
  const name = host.toLowerCase();
  // Chromium finds IPv6 cookies only with the brackets kept.
  if (isIpLiteralHost(name)) return [name];
  const labels = name.split('.');
  const domains = [name];
  for (let i = 1; i < labels.length - 1; i += 1) domains.push(labels.slice(i).join('.'));
  return domains;
}

/** Whether a cookie found by domain can be sent to some path on `host`. */
export function cookieAppliesToHost(
  cookie: { domain?: string; hostOnly?: boolean },
  host: string,
): boolean {
  const name = host.toLowerCase().replace(/^\[|\]$/g, '');
  const domain = (cookie.domain ?? '').toLowerCase().replace(/^\./, '').replace(/^\[|\]$/g, '');
  if (!domain) return false;
  if (domain === name) return true;
  return cookie.hostOnly !== true && !isIpLiteralHost(name) && name.endsWith(`.${domain}`);
}

export type HandoffCookieLike = { name: string; value: string; sameSite?: string };

/**
 * Mirror the browser's SameSite rules before replaying cookies from the
 * desktop app. Without this, any page could make RusticDL send Strict/Lax
 * session cookies for another site (a SameSite bypass / CSRF primitive).
 */
export function cookieAllowedForHandoff(
  cookie: HandoffCookieLike,
  ctx: { sameSite: boolean; topLevelNavigation: boolean; unspecifiedIsLax: boolean },
): boolean {
  if (ctx.sameSite) return true;
  const mode = (cookie.sameSite ?? 'unspecified').toLowerCase();
  if (mode === 'no_restriction' || mode === 'none') return true;
  if (mode === 'strict') return false;
  const laxLike = mode === 'lax' || ctx.unspecifiedIsLax;
  if (!laxLike) return true;
  return ctx.topLevelNavigation;
}

/**
 * Referer the browser itself would send under the default
 * `strict-origin-when-cross-origin` policy: full URL same-origin, origin only
 * cross-origin, nothing on an https → http downgrade.
 */
export function handoffReferrer(
  targetUrl: string,
  referrer: string | undefined,
): string | undefined {
  if (!referrer) return undefined;
  let target: URL;
  let source: URL;
  try {
    target = new URL(targetUrl);
    source = new URL(referrer);
  } catch {
    return undefined;
  }
  if (source.protocol !== 'http:' && source.protocol !== 'https:') return undefined;
  if (source.protocol === 'https:' && target.protocol !== 'https:') return undefined;
  source.hash = '';
  source.username = '';
  source.password = '';
  if (source.origin === target.origin) return source.href;
  return `${source.origin}/`;
}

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
  cookieStoreIdForHandoff,
  cookieUrlsForHandoff,
  handoffReferrer,
  httpOrigin,
  isSameSiteForCookies,
} from './captureFilter';
import browser from './browser';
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
 * Browser session headers so the desktop GET can replay the same file the
 * tab just requested. Without cookies/referer, file hosts return a 3 KB HTML
 * wait page that still has `filename="Game.rar"`.
 *
 * Collect cookies for every origin on the capture (Canvas file URL and the
 * Drive/Inst-FS hop). Do not log header values.
 *
 * Security:
 * - Cookies come only from the download's own cookie store. An incognito or
 *   container download never falls back to the default store.
 * - SameSite is enforced against the initiating page, as the browser would:
 *   a cross-site page cannot make the desktop app send Strict (or, for
 *   non-navigation fetches, Lax) cookies for another site.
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
    originAuth?: OriginHandoffAuth[];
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

  for (const entry of extra.originAuth ?? []) {
    const origin = httpOrigin(entry.origin) ?? httpOrigin(`${entry.origin}/`);
    if (!origin || !entry.headers?.length) continue;
    mergeOriginHeaders(byOrigin, origin, entry.headers);
  }

  const initiatorUrl = extra.initiatorUrl ?? extra.referrer ?? extra.pageUrl;
  const topLevelNavigation = extra.topLevelNavigation ?? true;
  // Chromium treats SameSite-unspecified as Lax; Firefox (default prefs) as None.
  const unspecifiedIsLax = detectBrowser() !== 'firefox';

  try {
    let storeId = extra.cookieStoreId;
    if (!storeId) {
      try {
        const stores = await browser.cookies.getAllCookieStores();
        storeId = cookieStoreIdForHandoff(stores, extra);
      } catch {
        // Chromium may omit getAllCookieStores in some contexts.
      }
    }
    // A private download with no resolvable private store must not read the
    // default store: that would replay normal-profile cookies.
    const skipCookies = extra.incognito === true && !storeId;
    const cookieUrls = skipCookies
      ? []
      : cookieUrlsForHandoff([url, extra.finalUrl, extra.referrer, extra.pageUrl]);
    for (const cookieUrl of cookieUrls) {
      // Never retry unbound when a store is pinned: that silently switches to
      // the default profile / container.
      const cookies = await browser.cookies.getAll(
        storeId ? { url: cookieUrl, storeId } : { url: cookieUrl },
      );
      const sameSite = isSameSiteForCookies(cookieUrl, initiatorUrl);
      const allowed = cookies.filter((cookie) =>
        cookieAllowedForHandoff(cookie, { sameSite, topLevelNavigation, unspecifiedIsLax }),
      );
      if (allowed.length === 0) continue;
      const origin = httpOrigin(cookieUrl);
      if (!origin) continue;
      mergeOriginHeaders(byOrigin, origin, [{
        name: 'Cookie',
        value: allowed.map((cookie) => `${cookie.name}=${cookie.value}`).join('; '),
      }]);
    }
  } catch {
    // Restricted cookie / missing permission — still send referer/UA.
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

  // Always forward the browser UA for host fidelity. Desktop preflight only
  // treats Cookie/Authorization as session secrets — UA/Referer alone must not
  // skip range probes (see handoff_auth_has_session_secrets).
  if (typeof navigator !== 'undefined' && navigator.userAgent) {
    headers.push({ name: 'User-Agent', value: navigator.userAgent });
  }

  const originAuth = [...byOrigin.entries()].map(([origin, originHeaders]) => ({
    origin,
    headers: originHeaders,
  }));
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

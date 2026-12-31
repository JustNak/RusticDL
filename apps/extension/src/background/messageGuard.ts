import type { PopupRequest } from '../shared/messages';
import { httpOrigin, sanitizeSuggestedFilename } from './captureFilter';

export type DownloadAttrHintMessage = {
  type: 'download_attr_hint';
  url: string;
  filename: string;
};

const POPUP_REQUEST_TYPES: ReadonlySet<string> = new Set<PopupRequest['type']>([
  'popup_ping',
  'popup_get_state',
  'popup_open_app',
  'popup_open_options',
  'extension_settings_update',
  'appearance_settings_get',
]);

/**
 * Only this extension's own pages (popup / options) may drive the
 * background popup API. Content scripts may only send read-only same-origin
 * `<a download>` filename hints (never settings, open_app, or enqueue).
 */
export function isTrustedPopupSender(
  sender: { id?: string; url?: string; tab?: unknown } | undefined,
  extensionId: string,
  extensionBaseUrl: string,
): boolean {
  if (!sender || sender.id !== extensionId) return false;
  if (!sender.url) return false;
  return sender.url.startsWith(extensionBaseUrl);
}

export function isPopupRequest(message: unknown): message is PopupRequest {
  if (!message || typeof message !== 'object') return false;
  const type = (message as { type?: unknown }).type;
  if (typeof type !== 'string' || !POPUP_REQUEST_TYPES.has(type)) return false;
  if (type === 'extension_settings_update') {
    const settings = (message as { settings?: unknown }).settings;
    return Boolean(settings && typeof settings === 'object');
  }
  return true;
}

export function isDownloadAttrHintMessage(message: unknown): message is DownloadAttrHintMessage {
  if (!message || typeof message !== 'object') return false;
  const raw = message as Partial<DownloadAttrHintMessage>;
  if (raw.type !== 'download_attr_hint') return false;
  if (typeof raw.url !== 'string' || typeof raw.filename !== 'string') return false;
  // Reject path-like and empty-after-sanitize names; bidi/format chars are
  // stripped by sanitizeSuggestedFilename so a spoofed extension cannot pass.
  const filename = sanitizeSuggestedFilename(raw.filename);
  if (!filename || filename.length > 255 || /[\\/]/.test(raw.filename)) return false;
  return Boolean(httpOrigin(raw.url));
}

/**
 * Validate a content-script `<a download>` filename hint. Requires our own
 * extension id, a real tab sender, and a same-origin URL (matching the HTML
 * `<a download>` spec so one site cannot spoof filenames for another origin).
 */
export function isTrustedDownloadAttrHintSender(
  sender: { id?: string; url?: string; tab?: unknown } | undefined,
  extensionId: string,
  targetUrl: string,
): boolean {
  if (!sender || sender.id !== extensionId || !sender.tab) return false;
  const senderOrigin = httpOrigin(sender.url);
  const targetOrigin = httpOrigin(targetUrl);
  return Boolean(senderOrigin && targetOrigin && senderOrigin === targetOrigin);
}

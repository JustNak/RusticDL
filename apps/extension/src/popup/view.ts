import type { PopupStateResponse } from '../shared/messages';

// Pure view rules for the popup (POPUP-SPEC.md §5). No DOM or browser access.

type Connection = PopupStateResponse['connection'];

/** Fixed phrases for the Sync status slot while the desktop app is offline. */
export const OFFLINE_SLOT_TEXT = {
  host_missing: 'Host not installed',
  app_missing: 'App not running',
  app_unreachable: 'App not running',
} as const;

/**
 * Visible header word (POPUP-SPEC.md §5a, §8). It follows `connection`.
 * `Error` shows for `connection === 'error'`, or `connected` with `lastError`.
 */
export function headerWord(connection: Connection, hasError: boolean): string {
  switch (connection) {
    case 'connected':
      return hasError ? 'Error' : 'Connected';
    case 'host_missing':
    case 'app_missing':
      return 'Offline';
    case 'app_unreachable':
      return 'Unreachable';
    case 'error':
      return 'Error';
    default:
      return '';
  }
}

/**
 * Header word as drawn (THEMES.md polish P1): a healthy `Connected` shows the
 * dot alone, which carries `Connected` as its tooltip; Offline, Unreachable and
 * Error keep their word, so a failure is never colour-only.
 */
export function visibleHeaderWord(connection: Connection, hasError: boolean): string {
  const word = headerWord(connection, hasError);
  return word === 'Connected' ? '' : word;
}

/** Tooltip on the header dot: `Connected` when the word is not drawn, else none. */
export function headerDotTitle(connection: Connection, hasError: boolean): string {
  return headerWord(connection, hasError) === 'Connected' ? 'Connected' : '';
}

/** Header dot role: success, danger, or muted (`checking`). Follows the header word. */
export function headerDot(connection: Connection, hasError: boolean): 'success' | 'danger' | 'muted' {
  if (connection === 'checking') return 'muted';
  if (connection === 'connected') return hasError ? 'danger' : 'success';
  return 'danger';
}

/** Open RusticDL row follows `connection` only (POPUP-SPEC.md §5a). */
export function showsOpenApp(connection: Connection): boolean {
  return connection === 'host_missing' || connection === 'app_missing' || connection === 'app_unreachable';
}

export interface StatusSlot {
  /** Whole text when the slot is not the active count. */
  text?: string;
  /** `<n> active`, drawn in the accent text colour (THEMES.md polish P2: no total). */
  active?: string;
  /** Tooltip: the full `lastError.message`. */
  title?: string;
}

/** `#status-line` content (POPUP-SPEC.md §5b). One line, never more. */
export function statusLineParts(
  state: Pick<PopupStateResponse, 'connection' | 'lastError' | 'queueSummary'>,
): StatusSlot {
  const full = state.lastError?.message || undefined;
  if (
    state.connection === 'host_missing'
    || state.connection === 'app_missing'
    || state.connection === 'app_unreachable'
  ) {
    return { text: OFFLINE_SLOT_TEXT[state.connection], title: full };
  }
  if (state.lastError || state.connection === 'error') {
    return { text: full ?? 'Connection error', title: full };
  }
  const summary = state.queueSummary;
  return summary && summary.active > 0 ? { active: `${summary.active} active` } : {};
}

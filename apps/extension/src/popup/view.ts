import type { PopupStateResponse } from '../shared/messages';

// Pure view rules for the popup (POPUP-SPEC.md §5). No DOM or browser access.

type Connection = PopupStateResponse['connection'];

/** Visible header word (POPUP-SPEC.md §5a, §8). `lastError` wins over `connection`. */
export function headerWord(connection: Connection, hasError: boolean): string {
  if (hasError) return 'Error';
  switch (connection) {
    case 'connected':
      return 'Connected';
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

/** Header dot role: success, danger, or muted (`checking`). */
export function headerDot(connection: Connection, hasError: boolean): 'success' | 'danger' | 'muted' {
  if (hasError) return 'danger';
  if (connection === 'connected') return 'success';
  if (connection === 'checking') return 'muted';
  return 'danger';
}

/** Open RusticDL row follows `connection` only (POPUP-SPEC.md §5a). */
export function showsOpenApp(connection: Connection): boolean {
  return connection === 'host_missing' || connection === 'app_missing' || connection === 'app_unreachable';
}

/** `#status-line` content (POPUP-SPEC.md §5b). */
export function statusLineParts(
  state: Pick<PopupStateResponse, 'connection' | 'lastError' | 'queueSummary'>,
): { error?: string; active?: string; total?: string } {
  if (state.lastError || state.connection === 'error') {
    return { error: state.lastError?.message || 'Connection error' };
  }
  const summary = state.queueSummary;
  if (!summary) return {};
  const total = `${summary.total} total`;
  return summary.active > 0 ? { active: `${summary.active} active`, total: ` / ${total}` } : { total };
}


import type { ExtensionIntegrationSettings } from '@rusticdl/protocol';
import browser from 'webextension-polyfill';
import type { PopupRequest, PopupStateResponse } from '../shared/messages';
import { createDefaultExtensionSettings } from '../shared/defaultExtensionSettings';
import { headerDot, headerDotTitle, showsOpenApp, statusLineParts, visibleHeaderWord } from './view';
import {
  APPEARANCE_STORAGE_KEY,
  applyExtensionAppearance,
  watchColorScheme,
  readCachedAppearance,
} from '../shared/appearance';

const connectionStatusDot = document.querySelector<HTMLSpanElement>('#connection-status');
const connectionStatusLabel = document.querySelector<HTMLSpanElement>('#connection-status-label');
const connectionWord = document.querySelector<HTMLSpanElement>('#connection-word');
const openAppButton = document.querySelector<HTMLButtonElement>('#open-app-button');
const syncButton = document.querySelector<HTMLButtonElement>('#sync-button');
const silentDownloadToggle = document.querySelector<HTMLInputElement>('#silent-download-toggle');
const extensionEnabledToggle = document.querySelector<HTMLInputElement>('#extension-enabled-toggle');
const advancedButton = document.querySelector<HTMLButtonElement>('#advanced-button');
const statusLine = document.querySelector<HTMLElement>('#status-line');

let currentState: PopupStateResponse | null = null;
let isUpdating = false;

// Paint immediately from last-known desktop appearance (FOUC cache).
applyExtensionAppearance(readCachedAppearance());

async function sendMessage<T>(message: PopupRequest): Promise<T> {
  return browser.runtime.sendMessage(message) as Promise<T>;
}

function connectionLabel(connection: PopupStateResponse['connection']): string {
  switch (connection) {
    case 'connected':
      return 'Connected to RusticDL';
    case 'host_missing':
      return 'RusticDL Backend not registered';
    case 'app_missing':
      return 'RusticDL not installed';
    case 'app_unreachable':
      return 'RusticDL unreachable — start the app';
    case 'error':
      return 'Connection error';
    default:
      return 'Checking connection';
  }
}

function renderStatusLine(target: HTMLElement, state: PopupStateResponse) {
  const parts = statusLineParts(state);
  target.textContent = '';
  if (parts.title) target.title = parts.title;
  else target.removeAttribute('title');
  if (parts.text !== undefined) {
    target.textContent = parts.text;
    return;
  }
  if (parts.active) {
    const active = document.createElement('span');
    active.className = 'act';
    active.textContent = parts.active;
    target.append(active);
  }
}

function renderState(state: PopupStateResponse) {
  currentState = state;
  const settings = state.extensionSettings ?? createDefaultExtensionSettings();

  // Appearance comes from the desktop app; offline, the background still holds the last known one.
  // Only a connected app that sends no palette (Customize) clears it. No appearance leaves the page-load paint alone.
  if (state.appearanceSettings) applyExtensionAppearance(state.appearanceSettings);

  const hasError = Boolean(state.lastError);
  if (connectionStatusDot) {
    connectionStatusDot.dataset.state = headerDot(state.connection, hasError);
    const title = headerDotTitle(state.connection, hasError);
    if (title) connectionStatusDot.title = title;
    else connectionStatusDot.removeAttribute('title');
  }
  if (connectionWord) {
    const word = visibleHeaderWord(state.connection, hasError);
    connectionWord.textContent = word;
    connectionWord.hidden = word === '';
  }
  if (connectionStatusLabel) {
    connectionStatusLabel.textContent = connectionLabel(state.connection);
  }
  if (statusLine) renderStatusLine(statusLine, state);

  if (silentDownloadToggle) {
    silentDownloadToggle.checked = settings.downloadHandoffMode === 'auto';
    silentDownloadToggle.disabled = isUpdating || settings.enabled === false;
  }
  if (extensionEnabledToggle) {
    extensionEnabledToggle.checked = settings.enabled !== false;
    extensionEnabledToggle.disabled = isUpdating;
  }
  if (syncButton) syncButton.disabled = isUpdating;
  if (advancedButton) advancedButton.disabled = isUpdating;
  if (openAppButton) {
    openAppButton.hidden = !showsOpenApp(state.connection);
    openAppButton.disabled = isUpdating;
  }
}

async function patchSettings(patch: Partial<ExtensionIntegrationSettings>) {
  if (!currentState?.extensionSettings) return;
  isUpdating = true;
  renderState(currentState);
  const settings = { ...currentState.extensionSettings, ...patch };
  const state = await sendMessage<PopupStateResponse>({
    type: 'extension_settings_update',
    settings,
  });
  isUpdating = false;
  renderState(state);
}

async function refresh() {
  isUpdating = true;
  if (currentState) renderState(currentState);
  const state = await sendMessage<PopupStateResponse>({ type: 'popup_ping' });
  isUpdating = false;
  renderState(state);
}

syncButton?.addEventListener('click', () => {
  void refresh();
});

openAppButton?.addEventListener('click', () => {
  void (async () => {
    isUpdating = true;
    if (currentState) renderState(currentState);
    const state = await sendMessage<PopupStateResponse>({ type: 'popup_open_app' });
    isUpdating = false;
    renderState(state);
  })();
});

advancedButton?.addEventListener('click', () => {
  void sendMessage({ type: 'popup_open_options' });
});

silentDownloadToggle?.addEventListener('change', () => {
  void patchSettings({
    downloadHandoffMode: silentDownloadToggle.checked ? 'auto' : 'ask',
  });
});

extensionEnabledToggle?.addEventListener('change', () => {
  void patchSettings({ enabled: extensionEnabledToggle.checked });
});

/**
 * The whole toggle row toggles (Atlas 2026-12-10). The switch input stays the one
 * focusable control, so Space works natively and Enter is added here. A click on
 * the switch itself already toggles through its label, so only clicks elsewhere on
 * the row are forwarded, which keeps a click to exactly one change.
 */
function wireToggleRow(rowId: string, toggle: HTMLInputElement | null): void {
  if (!toggle) return;
  document.querySelector<HTMLElement>(rowId)?.addEventListener('click', (event) => {
    if (toggle.disabled) return;
    if (event.target instanceof Element && event.target.closest('.switch')) return;
    toggle.click();
  });
  toggle.addEventListener('keydown', (event) => {
    if (event.key !== 'Enter' || event.repeat) return;
    event.preventDefault();
    toggle.click();
  });
}

wireToggleRow('#silent-download-row', silentDownloadToggle);
wireToggleRow('#extension-enabled-row', extensionEnabledToggle);

watchColorScheme();

// Background may refresh appearance on connection health / ping — apply without polling.
browser.storage.onChanged.addListener((changes, area) => {
  if (area !== 'local') return;
  const appearanceChange = changes[APPEARANCE_STORAGE_KEY];
  if (appearanceChange?.newValue) {
    applyExtensionAppearance(appearanceChange.newValue);
  }
});

void (async () => {
  const state = await sendMessage<PopupStateResponse>({ type: 'popup_get_state' });
  renderState(state);
  await refresh();
})();

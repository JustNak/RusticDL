import type {
  AppearanceSettings,
  ErrorCode,
  ExtensionIntegrationSettings,
  HostToExtensionResponse,
  PongPayload,
} from '@rusticdl/protocol';
import browser from './browser';
import type { PopupStateResponse } from '../shared/messages';
import {
  createDefaultExtensionSettings,
  normalizeExtensionSettings,
} from '../shared/defaultExtensionSettings';
import {
  APPEARANCE_STORAGE_KEY,
  DEFAULT_APPEARANCE_SETTINGS,
  normalizeAppearanceSettings,
} from '../shared/appearance';

const STATE_KEY = 'popup-state';
const EXTENSION_SETTINGS_KEY = 'extension-settings';

const STORAGE_KEYS = [STATE_KEY, APPEARANCE_STORAGE_KEY, EXTENSION_SETTINGS_KEY] as const;

const defaultState: PopupStateResponse = {
  connection: 'checking',
  isSubmitting: false,
  extensionSettings: createDefaultExtensionSettings(),
  appearanceSettings: DEFAULT_APPEARANCE_SETTINGS,
  extensionVersion: readExtensionVersion(),
};

type LocalBundle = {
  popup: Partial<PopupStateResponse> | undefined;
  appearance: Partial<AppearanceSettings> | undefined;
  extensionSettings: Partial<ExtensionIntegrationSettings> | undefined;
  /** True when appearance lived only inside popup-state and needs a dedicated write. */
  needsAppearanceMigration: boolean;
};

async function readLocalBundle(): Promise<LocalBundle> {
  const stored = await browser.storage.local.get([...STORAGE_KEYS]);
  const popup = stored[STATE_KEY] as Partial<PopupStateResponse> | undefined;
  const appearance = stored[APPEARANCE_STORAGE_KEY] as Partial<AppearanceSettings> | undefined;
  const extensionSettings = stored[EXTENSION_SETTINGS_KEY] as
    | Partial<ExtensionIntegrationSettings>
    | undefined;
  return {
    popup,
    appearance,
    extensionSettings,
    needsAppearanceMigration: !appearance && Boolean(popup?.appearanceSettings),
  };
}

function appearanceFromBundle(bundle: LocalBundle): AppearanceSettings {
  if (bundle.appearance) {
    return normalizeAppearanceSettings(bundle.appearance);
  }
  return normalizeAppearanceSettings(bundle.popup?.appearanceSettings);
}

function popupFromBundle(bundle: LocalBundle): PopupStateResponse {
  const state = { ...defaultState, ...(bundle.popup ?? {}) };
  return {
    ...state,
    extensionVersion: state.extensionVersion ?? readExtensionVersion(),
    // Appearance always comes from the dedicated key (FOUC cache / live sync).
    appearanceSettings: appearanceFromBundle(bundle),
    // Popup UI keeps reading the embedded copy inside popup-state (same as
    // before the storage batch). Capture code uses getExtensionSettings().
    extensionSettings: normalizeExtensionSettings(state.extensionSettings),
  };
}

export async function getAppearanceSettings(): Promise<AppearanceSettings> {
  const bundle = await readLocalBundle();
  const normalized = appearanceFromBundle(bundle);
  if (bundle.needsAppearanceMigration) {
    await browser.storage.local.set({ [APPEARANCE_STORAGE_KEY]: normalized });
  }
  return normalized;
}

export async function setAppearanceSettings(
  settings: Partial<AppearanceSettings> | AppearanceSettings,
): Promise<AppearanceSettings> {
  const normalized = normalizeAppearanceSettings(settings);
  const bundle = await readLocalBundle();
  const current = appearanceFromBundle(bundle);
  // Both sides come out of normalizeAppearanceSettings, so key order matches and
  // this also catches a palette change with the same accents.
  if (JSON.stringify(current) === JSON.stringify(normalized)) {
    return current;
  }
  const nextPopup: PopupStateResponse = {
    ...popupFromBundle(bundle),
    appearanceSettings: normalized,
  };
  await browser.storage.local.set({
    [APPEARANCE_STORAGE_KEY]: normalized,
    [STATE_KEY]: nextPopup,
  });
  return normalized;
}

export async function getPopupState(): Promise<PopupStateResponse> {
  const bundle = await readLocalBundle();
  const state = popupFromBundle(bundle);
  if (bundle.needsAppearanceMigration) {
    await browser.storage.local.set({ [APPEARANCE_STORAGE_KEY]: state.appearanceSettings });
  }
  return state;
}

export async function updatePopupState(
  update: Partial<PopupStateResponse>,
): Promise<PopupStateResponse> {
  const bundle = await readLocalBundle();
  const current = popupFromBundle(bundle);
  const nextState: PopupStateResponse = {
    ...current,
    ...update,
    appearanceSettings: normalizeAppearanceSettings(
      update.appearanceSettings ?? current.appearanceSettings,
    ),
  };
  const writes: Record<string, unknown> = { [STATE_KEY]: nextState };
  if (bundle.needsAppearanceMigration || update.appearanceSettings) {
    writes[APPEARANCE_STORAGE_KEY] = nextState.appearanceSettings;
  }
  await browser.storage.local.set(writes);
  return nextState;
}

export async function getExtensionSettings(): Promise<ExtensionIntegrationSettings> {
  const stored = await browser.storage.local.get(EXTENSION_SETTINGS_KEY);
  return normalizeExtensionSettings(
    stored[EXTENSION_SETTINGS_KEY] as Partial<ExtensionIntegrationSettings> | undefined,
  );
}

export async function setExtensionSettings(
  settings: ExtensionIntegrationSettings,
): Promise<ExtensionIntegrationSettings> {
  const normalized = normalizeExtensionSettings(settings);
  const bundle = await readLocalBundle();
  const nextPopup: PopupStateResponse = {
    ...popupFromBundle(bundle),
    extensionSettings: normalized,
  };
  await browser.storage.local.set({
    [EXTENSION_SETTINGS_KEY]: normalized,
    [STATE_KEY]: nextPopup,
  });
  return normalized;
}

export async function setHostError(
  code: ErrorCode,
  message: string,
  connection: PopupStateResponse['connection'],
) {
  const bundle = await readLocalBundle();
  const extensionSettings = normalizeExtensionSettings(bundle.extensionSettings);
  const nextState: PopupStateResponse = {
    ...popupFromBundle(bundle),
    connection,
    isSubmitting: false,
    extensionSettings,
    lastResult: undefined,
    lastError: { code, message },
  };
  await browser.storage.local.set({ [STATE_KEY]: nextState });
  return nextState;
}

/**
 * Apply a native-host response into local storage in one read + one write.
 * Previously nested get/setAppearance + get/setExtension + updatePopupState
 * issued ~10 storage ops per ping and raced under MV3 suspend.
 */
export async function setLastResult(
  connection: PopupStateResponse['connection'],
  response: HostToExtensionResponse,
) {
  const bundle = await readLocalBundle();
  const currentState = popupFromBundle(bundle);
  const payload =
    response.ok && response.type === 'pong' ? (response.payload as PongPayload) : undefined;

  const extensionSettings = payload?.extensionSettings
    ? normalizeExtensionSettings(payload.extensionSettings)
    : normalizeExtensionSettings(bundle.extensionSettings);

  const appearanceSettings = payload?.appearanceSettings
    ? normalizeAppearanceSettings(payload.appearanceSettings)
    : appearanceFromBundle(bundle);

  const nextState: PopupStateResponse = {
    ...currentState,
    connection: payload?.connectionState ?? connection,
    isSubmitting: false,
    queueSummary: payload?.queueSummary ?? currentState.queueSummary,
    extensionSettings,
    appearanceSettings,
    desktopAppVersion: payload?.appVersion ?? currentState.desktopAppVersion,
    lastResult: response,
    lastError: response.ok ? undefined : { code: response.code, message: response.message },
  };

  const writes: Record<string, unknown> = { [STATE_KEY]: nextState };
  if (payload?.extensionSettings) {
    writes[EXTENSION_SETTINGS_KEY] = extensionSettings;
  }
  if (payload?.appearanceSettings || bundle.needsAppearanceMigration) {
    writes[APPEARANCE_STORAGE_KEY] = appearanceSettings;
  }
  await browser.storage.local.set(writes);
  return nextState;
}

function readExtensionVersion(): string {
  try {
    return browser.runtime.getManifest().version || '0.0.0';
  } catch {
    return '0.0.0';
  }
}

export type { AppearanceSettings };

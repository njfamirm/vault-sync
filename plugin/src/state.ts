import type { BaseEntry, PendingOp } from "./core-types";

export const DEFAULT_SERVER_URL = "https://obsidian.njfamirm.ir";

export interface VaultSyncSettings {
  serverUrl: string;
  vaultId: string;
  token: string;
  device: string;
  autoSync: boolean;
}

export interface VaultSyncState {
  files: Record<string, BaseEntry>;
  outbox: PendingOp[];
  cursor: number;
}

export interface PluginData {
  settings: VaultSyncSettings;
  state: VaultSyncState;
}

export const DEFAULT_SETTINGS: VaultSyncSettings = {
  serverUrl: DEFAULT_SERVER_URL,
  vaultId: "main",
  token: "",
  device: "",
  autoSync: true,
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Defensive load of persisted data (local data.json is never synced). */
export function normalizePluginData(raw: unknown): PluginData {
  const root = isRecord(raw) ? raw : {};
  const rawSettings = isRecord(root.settings) ? root.settings : {};
  const settings: VaultSyncSettings = {
    serverUrl:
      typeof rawSettings.serverUrl === "string" && rawSettings.serverUrl.trim()
        ? rawSettings.serverUrl
        : DEFAULT_SETTINGS.serverUrl,
    vaultId:
      typeof rawSettings.vaultId === "string" && rawSettings.vaultId.trim()
        ? rawSettings.vaultId
        : DEFAULT_SETTINGS.vaultId,
    token: typeof rawSettings.token === "string" ? rawSettings.token : "",
    device: typeof rawSettings.device === "string" ? rawSettings.device : "",
    autoSync:
      typeof rawSettings.autoSync === "boolean"
        ? rawSettings.autoSync
        : DEFAULT_SETTINGS.autoSync,
  };
  const rawState = isRecord(root.state) ? root.state : {};
  const state: VaultSyncState = {
    files: isRecord(rawState.files)
      ? (rawState.files as Record<string, BaseEntry>)
      : {},
    outbox: Array.isArray(rawState.outbox)
      ? (rawState.outbox as PendingOp[])
      : [],
    cursor:
      typeof rawState.cursor === "number" && Number.isFinite(rawState.cursor)
        ? rawState.cursor
        : 0,
  };
  return { settings, state };
}

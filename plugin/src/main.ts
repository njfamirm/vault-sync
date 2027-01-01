import { Notice, Platform, Plugin, type TAbstractFile } from "obsidian";

import { VaultApi } from "./api";
import type { SyncMode } from "./core-types";
import { ObsidianVaultFs } from "./fs";
import { VaultSyncSettingTab } from "./settings";
import { normalizePluginData, type PluginData, type VaultSyncSettings } from "./state";
import { runSync, type SyncReport } from "./sync";
import { initCore } from "./wasm";

const PLUGIN_ID = "vault-sync";
const SYNC_DEBOUNCE_MS = 900;

export default class VaultSyncPlugin extends Plugin {
  data!: PluginData;
  private syncing = false;
  private applying = false;
  private pendingResync = false;
  private debounceTimer: number | null = null;
  private statusBarEl!: HTMLElement;

  async onload(): Promise<void> {
    // Load the embedded Rust/WASM core synchronously (no network/remote code).
    initCore();
    this.data = normalizePluginData(await this.loadData());
    this.statusBarEl = this.addStatusBarItem();
    this.updateStatus("idle");

    this.addSettingTab(new VaultSyncSettingTab(this.app, this, this));

    this.addCommand({
      id: "sync-now",
      name: "Sync now",
      callback: () => {
        void this.syncNow("both");
      },
    });
    this.addCommand({
      id: "push-now",
      name: "Push local changes",
      callback: () => {
        void this.syncNow("push");
      },
    });
    this.addCommand({
      id: "pull-now",
      name: "Pull remote changes",
      callback: () => {
        void this.syncNow("pull");
      },
    });
    this.addRibbonIcon("refresh-cw", "Vault Sync: sync now", () => {
      void this.syncNow("both");
    });

    const onVaultEvent = (_file: TAbstractFile, _oldPath?: string): void => {
      if (this.applying) {
        return;
      }
      this.scheduleSync();
    };
    this.registerEvent(this.app.vault.on("create", onVaultEvent));
    this.registerEvent(this.app.vault.on("modify", onVaultEvent));
    this.registerEvent(this.app.vault.on("delete", onVaultEvent));
    this.registerEvent(this.app.vault.on("rename", onVaultEvent));

    this.app.workspace.onLayoutReady(() => {
      if (this.data.settings.token && this.data.settings.autoSync) {
        void this.syncNow("both");
      }
    });
  }

  onunload(): void {
    if (this.debounceTimer !== null) {
      window.clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
  }

  getSettings(): VaultSyncSettings {
    return this.data.settings;
  }

  async saveSettings(settings: VaultSyncSettings): Promise<void> {
    this.data.settings = {
      ...settings,
      serverUrl: settings.serverUrl.trim() || "https://obsidian.njfamirm.ir",
      vaultId: settings.vaultId.trim() || "main",
      token: settings.token.trim(),
    };
    await this.saveData(this.data);
  }

  async clearLocalState(): Promise<void> {
    this.data.state = { files: {}, outbox: [], cursor: 0 };
    await this.saveData(this.data);
    new Notice("Vault Sync: local sync state cleared (vault files untouched).");
    this.updateStatus("idle");
  }

  syncNow(mode: SyncMode = "both"): void {
    void this.runSyncSafe(mode);
  }

  private scheduleSync(): void {
    if (!this.data.settings.token || !this.data.settings.autoSync) {
      return;
    }
    if (this.syncing) {
      this.pendingResync = true;
      return;
    }
    if (this.debounceTimer !== null) {
      window.clearTimeout(this.debounceTimer);
    }
    this.debounceTimer = window.setTimeout(() => {
      this.debounceTimer = null;
      void this.runSyncSafe("both");
    }, SYNC_DEBOUNCE_MS);
  }

  private updateStatus(text: string): void {
    this.statusBarEl.setText(`Vault Sync: ${text}`);
  }

  private async runSyncSafe(mode: SyncMode): Promise<void> {
    if (this.syncing) {
      this.pendingResync = true;
      return;
    }
    const settings = this.data.settings;
    if (!settings.token.trim()) {
      new Notice("Vault Sync: set your device token in settings first.");
      this.updateStatus("not configured");
      return;
    }
    this.syncing = true;
    this.updateStatus("syncing…");
    try {
      const api = new VaultApi(settings.serverUrl, settings.vaultId, settings.token);
      const fs = new ObsidianVaultFs(this.app.vault);
      const ownDirRaw =
        this.manifest.dir ?? `.obsidian/plugins/${PLUGIN_ID}`;
      const ownDir = ownDirRaw.replace(/^\/+|\/+$/g, "");
      const ignoredPrefixes = [
        `${ownDir}/`,
        `.obsidian/plugins/${PLUGIN_ID}/`,
      ];
      // Obsidian UI/config files that are device-local and must never be
      // synced (otherwise one device's open tabs/workspace jump onto another).
      const ignoredPaths = [
        ".obsidian/workspace.json",
        ".obsidian/workspace-mobile.json",
        ".obsidian/workspaces.json",
        ".obsidian/graph.json",
        ".obsidian/hotkeys.json",
        ".obsidian/switcher.json",
      ];
      let report: SyncReport;
      this.applying = true;
      try {
        report = await runSync(
          {
            fs,
            api,
            state: this.data.state,
            save: async () => {
              await this.saveData(this.data);
            },
            device:
              settings.device.trim() || (Platform.isMobile ? "mobile" : "desktop"),
            now: () => Math.floor(Date.now() / 1000),
            ignoredPrefixes,
            ignoredPaths,
          },
          mode,
        );
      } finally {
        this.applying = false;
      }

      if (!report.online) {
        this.updateStatus(`offline · ${report.pending} pending`);
        if (report.pending > 0) {
          new Notice(`Vault Sync: offline — ${report.pending} change(s) queued.`);
        }
      } else if (report.errors.length > 0) {
        this.updateStatus(`error · ${report.errors.length}`);
      } else {
        this.updateStatus("synced");
      }
      if (report.conflicts.length > 0) {
        new Notice(
          `Vault Sync: ${report.conflicts.length} conflict(s) resolved; local copies kept.`,
        );
      }
      if (report.errors.length > 0) {
        new Notice(`Vault Sync: ${report.errors.length} change(s) were rejected.`);
        console.warn("Vault Sync errors:", report.errors);
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      this.updateStatus("error");
      new Notice(`Vault Sync failed: ${message}`);
      console.error("Vault Sync failed:", message);
    } finally {
      this.syncing = false;
      if (this.pendingResync) {
        this.pendingResync = false;
        this.scheduleSync();
      }
    }
  }
}

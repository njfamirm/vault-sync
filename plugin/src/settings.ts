import { App, Plugin, PluginSettingTab, Setting } from "obsidian";

import { DEFAULT_SERVER_URL, type VaultSyncSettings } from "./state";

export interface VaultSyncSettingsHost {
  getSettings(): VaultSyncSettings;
  saveSettings(settings: VaultSyncSettings): Promise<void>;
  clearLocalState(): Promise<void>;
  syncNow(): void;
}

export class VaultSyncSettingTab extends PluginSettingTab {
  private readonly host: VaultSyncSettingsHost;

  constructor(app: App, plugin: Plugin, host: VaultSyncSettingsHost) {
    super(app, plugin);
    this.host = host;
  }

  display(): void {
    const { containerEl } = this;
    containerEl.empty();
    containerEl.addClass("vault-sync-settings");
    const settings = this.host.getSettings();

    new Setting(containerEl)
      .setName("Server URL")
      .setDesc("vault-sync hub base URL (Bearer-token authenticated HTTPS).")
      .addText((text) =>
        text
          .setPlaceholder(DEFAULT_SERVER_URL)
          .setValue(settings.serverUrl)
          .onChange((value) => {
            settings.serverUrl = value.trim() || DEFAULT_SERVER_URL;
          }),
      );

    new Setting(containerEl)
      .setName("Vault ID")
      .setDesc("Vault identifier on the server (default: main).")
      .addText((text) =>
        text
          .setPlaceholder("main")
          .setValue(settings.vaultId)
          .onChange((value) => {
            settings.vaultId = value.trim() || "main";
          }),
      );

    new Setting(containerEl)
      .setName("Device token")
      .setDesc(
        "Per-device Bearer token (or deployment bootstrap token). Stored only in this vault's local plugin data and never synced or logged.",
      )
      .addText((text) => {
        text.inputEl.type = "password";
        text.inputEl.autocomplete = "off";
        text
          .setPlaceholder("vs_...")
          .setValue(settings.token)
          .onChange((value) => {
            settings.token = value.trim();
          });
      });

    new Setting(containerEl)
      .setName("Device label")
      .setDesc(
        "Used in conflict copy names (default: desktop or mobile).",
      )
      .addText((text) =>
        text
          .setPlaceholder("desktop")
          .setValue(settings.device)
          .onChange((value) => {
            settings.device = value.trim();
          }),
      );

    new Setting(containerEl)
      .setName("Auto sync")
      .setDesc("Sync on startup, on vault changes (debounced), and after saving settings.")
      .addToggle((toggle) =>
        toggle.setValue(settings.autoSync).onChange((value) => {
          settings.autoSync = value;
        }),
      );

    new Setting(containerEl)
      .setName("Actions")
      .setDesc("Changes are saved locally; syncing only talks to the configured server.")
      .addButton((button) =>
        button.setButtonText("Save & sync").setCta().onClick(async () => {
          await this.host.saveSettings(settings);
          this.host.syncNow();
        }),
      )
      .addButton((button) =>
        button.setButtonText("Sync now").onClick(() => {
          this.host.syncNow();
        }),
      )
      .addButton((button) =>
        button
          .setButtonText("Clear local sync state")
          .setWarning()
          .onClick(async () => {
            await this.host.clearLocalState();
          }),
      );

    const hint = containerEl.createEl("p", {
      cls: "vault-sync-status-hint",
      text: "Never commit or share data.json; it contains this device's token. Conflict copies are kept locally and synced as new files.",
    });
    void hint;
  }
}

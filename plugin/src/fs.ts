// Vault filesystem boundary. ObsidianVaultFs uses only the cross-platform
// DataAdapter API (desktop + mobile); tests provide an in-memory adapter.
import type { Vault } from "obsidian";

export const META_DIR = ".vault-sync";
export const TMP_DIR = ".vault-sync/tmp";

export interface VaultFs {
  listFiles(): Promise<string[]>;
  readBinary(path: string): Promise<Uint8Array>;
  exists(path: string): Promise<boolean>;
  /** Atomic vault write: stage under .vault-sync/tmp, then rename into place. */
  writeBinaryAtomic(path: string, data: Uint8Array): Promise<void>;
  rename(from: string, to: string): Promise<void>;
  remove(path: string): Promise<void>;
}

export function parentOf(path: string): string {
  const index = path.lastIndexOf("/");
  return index === -1 ? "" : path.slice(0, index);
}

export function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

export function newId(): string {
  const cryptoObj = globalThis.crypto;
  if (cryptoObj && typeof cryptoObj.randomUUID === "function") {
    return cryptoObj.randomUUID();
  }
  if (cryptoObj && typeof cryptoObj.getRandomValues === "function") {
    const bytes = new Uint8Array(16);
    cryptoObj.getRandomValues(bytes);
    return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  }
  return `id-${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

export class ObsidianVaultFs implements VaultFs {
  private readonly vault: Vault;

  constructor(vault: Vault) {
    this.vault = vault;
  }

  private async mkdirp(path: string): Promise<void> {
    if (!path) {
      return;
    }
    let current = "";
    for (const part of path.split("/").filter(Boolean)) {
      current = current ? `${current}/${part}` : part;
      if (!(await this.vault.adapter.exists(current))) {
        try {
          await this.vault.adapter.mkdir(current);
        } catch (err) {
          if (!(await this.vault.adapter.exists(current))) {
            throw err;
          }
        }
      }
    }
  }

  async listFiles(): Promise<string[]> {
    const files: string[] = [];
    const walk = async (folder: string): Promise<void> => {
      let listed;
      try {
        listed = await this.vault.adapter.list(folder);
      } catch (err) {
        if (folder === "") {
          listed = await this.vault.adapter.list("/");
        } else {
          throw err;
        }
      }
      for (const file of listed.files) {
        files.push(file.replace(/^\/+/, ""));
      }
      for (const sub of listed.folders) {
        await walk(sub.replace(/^\/+/, ""));
      }
    };
    await walk("");
    return files;
  }

  async readBinary(path: string): Promise<Uint8Array> {
    return new Uint8Array(await this.vault.adapter.readBinary(path));
  }

  async exists(path: string): Promise<boolean> {
    return this.vault.adapter.exists(path);
  }

  async writeBinaryAtomic(path: string, data: Uint8Array): Promise<void> {
    await this.mkdirp(TMP_DIR);
    await this.mkdirp(parentOf(path));
    const tmp = `${TMP_DIR}/${newId()}.tmp`;
    await this.vault.adapter.writeBinary(tmp, toArrayBuffer(data));
    try {
      await this.vault.adapter.rename(tmp, path);
    } catch (err) {
      // Some mobile adapters refuse to rename over an existing destination
      // ("destination exists"). Replace the target explicitly and retry once.
      let retried = false;
      try {
        if (await this.vault.adapter.exists(path)) {
          await this.vault.adapter.remove(path);
          await this.vault.adapter.rename(tmp, path);
          retried = true;
        }
      } catch (retryErr) {
        err = retryErr;
      }
      if (retried) {
        return;
      }
      try {
        await this.vault.adapter.remove(tmp);
      } catch {
        // best-effort cleanup; the staging temp is ignored by scanning
      }
      throw err;
    }
  }

  async rename(from: string, to: string): Promise<void> {
    if (!(await this.vault.adapter.exists(from))) {
      throw new Error(`source file does not exist: ${from}`);
    }
    await this.mkdirp(parentOf(to));
    await this.vault.adapter.rename(from, to);
  }

  async remove(path: string): Promise<void> {
    if (await this.vault.adapter.exists(path)) {
      await this.vault.adapter.remove(path);
    }
  }
}

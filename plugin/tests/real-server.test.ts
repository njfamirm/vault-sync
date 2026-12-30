// Real-service smoke test: spawns the actual Rust `vault-sync serve` binary
// (local data dir, ephemeral port, fake test bootstrap token) and drives the
// plugin sync engine over real HTTP (global fetch) against it.
import { expect, test } from "bun:test";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import { VaultApi } from "../src/api";
import { runSync } from "../src/sync";
import type { VaultSyncState } from "../src/state";
import { MemoryVaultFs } from "./helpers";

const repoRoot = resolve(import.meta.dir, "..", "..");
const binary = resolve(repoRoot, "target", "debug", "vault-sync");
const FAKE_TOKEN = "0123456789abcdef".repeat(4);

interface RealServer {
  url: string;
  stop: () => Promise<void>;
}

async function startRealServer(): Promise<RealServer> {
  if (!existsSync(binary)) {
    throw new Error(
      `vault-sync binary not found at ${binary}; run \`cargo build\` at the repo root first`,
    );
  }
  const dataDir = mkdtempSync(join(tmpdir(), "vault-sync-plugin-test-"));
  const proc = Bun.spawn(
    [
      binary,
      "serve",
      "--data-dir",
      dataDir,
      "--bind",
      "127.0.0.1:0",
    ],
    {
      env: {
        ...process.env,
        VAULT_SYNC_BOOTSTRAP_TOKEN: FAKE_TOKEN,
        VAULT_SYNC_VAULT_ID: "main",
        VAULT_SYNC_BOOTSTRAP_DEVICE: "plugin-test",
      },
      stdout: "pipe",
      stderr: "pipe",
    },
  );
  const reader = proc.stdout.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  while (!buffer.includes("\n")) {
    const { value, done } = await reader.read();
    if (done) {
      throw new Error("vault-sync server exited before printing its listen address");
    }
    buffer += decoder.decode(value, { stream: true });
  }
  reader.releaseLock();
  const line = buffer.split("\n")[0] ?? "";
  const match = /listening on (http:\/\/[0-9.:]+)/.exec(line);
  if (!match) {
    proc.kill();
    throw new Error(`unexpected server banner: ${line}`);
  }
  const url = match[1];
  return {
    url,
    stop: async () => {
      proc.kill();
      await proc.exited;
      rmSync(dataDir, { recursive: true, force: true });
    },
  };
}

function freshState(): VaultSyncState {
  return { files: {}, outbox: [], cursor: 0 };
}

test("plugin sync engine works end to end against the real vault-sync server", async () => {
  const server = await startRealServer();
  try {
    const api = new VaultApi(server.url, "main", FAKE_TOKEN);
    const fsA = new MemoryVaultFs();
    fsA.seedText("notes/hello.md", "# Hello\nسلام [[other]]\n");
    fsA.seedText("other.md", "Other [[hello]]\n");
    fsA.seedBytes("assets/data.bin", new Uint8Array([0, 1, 2, 255, 10]));

    const stateA = freshState();
    let seqA = 0;
    const depsA = {
      fs: fsA,
      api,
      state: stateA,
      save: async () => {},
      device: "laptop",
      now: () => 1_767_225_600,
      ignoredPrefixes: [".obsidian/plugins/vault-sync/"],
      ignoredPaths: [".obsidian/workspace.json", ".obsidian/workspace-mobile.json"],
      randomId: () => `real-a-${(seqA += 1)}`,
    };

    const firstA = await runSync(depsA, "both");
    expect(firstA.online).toBe(true);
    expect(firstA.errors).toEqual([]);
    expect(firstA.pushedOps).toBe(3);
    expect(firstA.pending).toBe(0);
    expect(stateA.outbox).toEqual([]);
    expect(Object.keys(stateA.files).sort()).toEqual([
      "assets/data.bin",
      "notes/hello.md",
      "other.md",
    ]);

    // Second device pulls everything from the real server.
    const fsB = new MemoryVaultFs();
    const stateB = freshState();
    let seqB = 0;
    const depsB = {
      fs: fsB,
      api,
      state: stateB,
      save: async () => {},
      device: "desktop",
      now: () => 1_767_225_600,
      ignoredPrefixes: [".obsidian/plugins/vault-sync/"],
      ignoredPaths: [".obsidian/workspace.json", ".obsidian/workspace-mobile.json"],
      randomId: () => `real-b-${(seqB += 1)}`,
    };
    const firstB = await runSync(depsB, "both");
    expect(firstB.errors).toEqual([]);
    expect(firstB.pulledFiles).toBe(3);
    expect(firstB.pushedOps).toBe(0);
    expect(fsB.text("notes/hello.md")).toBe("# Hello\nسلام [[other]]\n");
    expect(Array.from(fsB.bytes("assets/data.bin"))).toEqual([0, 1, 2, 255, 10]);

    // Concurrent edit: B pushes first, A gets a conflict copy via the real API.
    fsA.seedText("notes/hello.md", "A edit\n");
    fsB.seedText("notes/hello.md", "B edit\n");
    const pushB = await runSync(depsB, "both");
    expect(pushB.errors).toEqual([]);
    expect(stateB.files["notes/hello.md"]).toMatchObject({ state: "live" });

    const conflictA = await runSync(depsA, "both");
    expect(conflictA.errors).toEqual([]);
    const conflictName = "notes/hello (conflict laptop 20260101-000000).md";
    expect(conflictA.conflicts.some((c) => c.includes("both sides changed"))).toBe(true);
    expect(fsA.text("notes/hello.md")).toBe("B edit\n");
    expect(fsA.text(conflictName)).toBe("A edit\n");
    expect(stateA.outbox).toEqual([]);

    const pullB = await runSync(depsB, "both");
    expect(pullB.errors).toEqual([]);
    expect(fsB.text("notes/hello.md")).toBe("B edit\n");
    expect(fsB.text(conflictName)).toBe("A edit\n");

    // Wrong token is an authentication error, not offline queueing.
    const badApi = new VaultApi(server.url, "main", "wrong-token");
    const badState = freshState();
    await expect(
      runSync({ ...depsA, api: badApi, state: badState }, "both"),
    ).rejects.toThrow(/authentication failed/);
    expect(badState.outbox).toEqual([]);
  } finally {
    await server.stop();
  }
});

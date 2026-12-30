import { describe, expect, test } from "bun:test";

import { VaultApi } from "../src/api";
import type { VaultSyncState } from "../src/state";
import { runSync } from "../src/sync";
import { hashBytes } from "../src/wasm";
import { MockHub, makeClient } from "./helpers";

const enc = new TextEncoder();
const NOW = 1_767_225_600; // 2026-01-01T00:00:00Z

describe("headless plugin sync engine (mock vault adapter + mock hub)", () => {
  test("initial sync uploads local files using WASM hashing/reconcile and ignores internal/private paths", async () => {
    const hub = new MockHub();
    const client = makeClient({ hub, device: "laptop", now: () => NOW });
    const fs = client.fs;
    fs.seedText("notes/a.md", "# A\n");
    const binary = new Uint8Array([0, 1, 2, 255, 254, 10]);
    fs.seedBytes("assets/b.bin", binary);
    fs.seedText(".obsidian/app.json", '{"safe":true}\n');
    // Must never be uploaded: plugin data.json can contain the device token.
    fs.seedText(".obsidian/plugins/vault-sync/data.json", '{"token":"FAKE-SECRET"}');
    fs.seedText(".obsidian/workspace.json", "device-local");
    fs.seedText(".obsidian/workspace-mobile.json", "device-local-mobile");
    fs.seedText(".vault-sync/tmp/leftover.tmp", "partial");
    fs.seedText(".trash/old.md", "old");
    fs.seedText(".git/config", "git");
    fs.seedText(".DS_Store", "junk");
    fs.seedText("notes/.DS_Store", "junk");

    const report = await client.sync();
    expect(report.online).toBe(true);
    expect(report.pushedOps).toBe(3);
    expect(report.pulledFiles).toBe(0);
    expect(report.pending).toBe(0);
    expect(report.conflicts).toEqual([]);
    expect(report.errors).toEqual([]);

    expect([...hub.files.keys()].sort()).toEqual([
      ".obsidian/app.json",
      "assets/b.bin",
      "notes/a.md",
    ]);
    expect(new TextDecoder().decode(hub.blobs.get(hub.files.get("assets/b.bin")!.hash))).toBe(
      new TextDecoder().decode(binary),
    );
    // Local plugin data is preserved but not synced; leftover staging temp is cleaned.
    expect(fs.has(".obsidian/plugins/vault-sync/data.json")).toBe(true);
    expect(fs.has(".vault-sync/tmp/leftover.tmp")).toBe(false);
    expect(fs.has(".trash/old.md")).toBe(true);
    expect(Object.keys(client.state.files).sort()).toEqual([
      ".obsidian/app.json",
      "assets/b.bin",
      "notes/a.md",
    ]);
    expect(client.state.cursor).toBe(hub.rev);
    expect(client.state.outbox).toEqual([]);
    // Each new blob uploaded exactly once via HEAD-before-PUT.
    for (const file of hub.files.values()) {
      expect(hub.putCounts.get(file.hash)).toBe(1);
      expect(hub.headCounts.get(file.hash)).toBeGreaterThanOrEqual(1);
    }
    expect(client.saveCount()).toBeGreaterThan(0);
  });

  test("second device pulls, rename/duplicates reuse blobs, and remote delete moves local file to trash", async () => {
    const hub = new MockHub();
    const a = makeClient({ hub, device: "laptop", now: () => NOW });
    a.fs.seedText("notes/a.md", "alpha\n");
    a.fs.seedText("notes/keep.md", "keep\n");
    await a.sync();

    const b = makeClient({ hub, device: "desktop", now: () => NOW });
    const firstPull = await b.sync();
    expect(firstPull.pulledFiles).toBe(2);
    expect(firstPull.pushedOps).toBe(0);
    expect(b.fs.text("notes/a.md")).toBe("alpha\n");
    expect(b.fs.text("notes/keep.md")).toBe("keep\n");
    // Downloads were staged under .vault-sync/tmp before atomic rename.
    expect(b.fs.log.some((line) => line.startsWith("stage:.vault-sync/tmp/"))).toBe(true);

    // Rename on B (delete + put same content hash) and add a duplicate file.
    const hashAlpha = hashBytes(enc.encode("alpha\n"));
    expect(hub.putCounts.get(hashAlpha)).toBe(1);
    await b.fs.rename("notes/a.md", "notes/renamed.md");
    b.fs.seedText("notes/copy.md", "alpha\n");
    const renamed = await b.sync();
    expect(renamed.conflicts).toEqual([]);
    expect(renamed.pushedOps).toBe(3);
    expect(hub.putCounts.get(hashAlpha)).toBe(1);
    expect(hub.files.has("notes/a.md")).toBe(false);
    expect(hub.files.has("notes/renamed.md")).toBe(true);
    expect(hub.files.has("notes/copy.md")).toBe(true);

    // A sees the remote delete (a.md -> local .trash) and downloads the new paths.
    const pulled = await a.sync();
    expect(pulled.trashedFiles).toBe(1);
    expect(pulled.pulledFiles).toBe(2);
    expect(pulled.conflicts).toEqual([]);
    expect(a.fs.has("notes/a.md")).toBe(false);
    expect(a.fs.text("notes/renamed.md")).toBe("alpha\n");
    expect(a.fs.text("notes/copy.md")).toBe("alpha\n");
    const trashEntries = [...a.fs.files.keys()].filter((p) => p.startsWith(".trash/"));
    expect(trashEntries).toHaveLength(1);
    expect(trashEntries[0].endsWith("notes/a.md")).toBe(true);
    expect(a.fs.text(trashEntries[0])).toBe("alpha\n");
    // Trash/staging/plugin state are never pushed.
    for (const key of hub.files.keys()) {
      expect(key.startsWith(".trash/")).toBe(false);
      expect(key.startsWith(".vault-sync/")).toBe(false);
    }
    expect(hub.putCounts.get(hashAlpha)).toBe(1);
  });

  test("concurrent edits keep remote at path, save local bytes as conflict copy, and sync both", async () => {
    const hub = new MockHub();
    const a = makeClient({ hub, device: "laptop", now: () => NOW });
    const b = makeClient({ hub, device: "desktop", now: () => NOW });
    a.fs.seedText("notes/shared.md", "base\n");
    await a.sync();
    await b.sync();

    a.fs.seedText("notes/shared.md", "A edit\n");
    b.fs.seedText("notes/shared.md", "B edit\n");
    await b.sync();

    const report = await a.sync();
    const conflictName = "notes/shared (conflict laptop 20260101-000000).md";
    expect(report.conflicts.some((c) => c.includes("both sides changed"))).toBe(true);
    expect(a.fs.text("notes/shared.md")).toBe("B edit\n");
    expect(a.fs.text(conflictName)).toBe("A edit\n");
    expect(hub.files.get("notes/shared.md")?.hash).toBe(hashBytes(enc.encode("B edit\n")));
    expect(hub.files.get(conflictName)?.hash).toBe(hashBytes(enc.encode("A edit\n")));
    expect(a.state.outbox).toEqual([]);
    expect(report.pending).toBe(0);

    const bPull = await b.sync();
    expect(bPull.conflicts).toEqual([]);
    expect(b.fs.text("notes/shared.md")).toBe("B edit\n");
    expect(b.fs.text(conflictName)).toBe("A edit\n");
  });

  test("offline changes queue in durable outbox, skip duplicates, resolve conflicts on reconnect", async () => {
    const hub = new MockHub();
    const a = makeClient({ hub, device: "laptop", now: () => NOW });
    const b = makeClient({ hub, device: "desktop", now: () => NOW });
    a.fs.seedText("shared.md", "base\n");
    a.fs.seedText("remove-me.md", "bye\n");
    await a.sync();
    await b.sync();

    hub.offline = true;
    a.fs.seedText("shared.md", "A offline\n");
    a.fs.seedText("offline.md", "draft1\n");
    await a.fs.remove("remove-me.md");
    const r1 = await a.sync();
    expect(r1.online).toBe(false);
    expect(r1.pending).toBe(3);
    expect(a.state.outbox).toHaveLength(3);
    const draft1Hash = hashBytes(enc.encode("draft1\n"));
    expect(a.fs.has(`.vault-sync/outbox/${draft1Hash}`)).toBe(true);

    // Editing a path that already has a pending op does not create a second op.
    a.fs.seedText("offline.md", "draft2\n");
    const r2 = await a.sync();
    expect(r2.pending).toBe(3);

    // Pull mode while offline does not enqueue or alter the outbox.
    const outboxBefore = JSON.stringify(a.state.outbox);
    const rp = await a.sync("pull");
    expect(rp.online).toBe(false);
    expect(rp.pending).toBe(3);
    expect(JSON.stringify(a.state.outbox)).toBe(outboxBefore);

    // B pushes a conflicting edit while A is offline.
    hub.offline = false;
    b.fs.seedText("shared.md", "B wins\n");
    await b.sync();

    // A reconnects: outbox pushes, stale shared op conflicts and is resolved
    // by the WASM reconcile loop into a conflict copy; latest draft uploads.
    const r3 = await a.sync();
    expect(r3.online).toBe(true);
    expect(r3.conflicts.some((c) => c.includes("both sides changed"))).toBe(true);
    expect(a.fs.text("shared.md")).toBe("B wins\n");
    const conflictName = "shared (conflict laptop 20260101-000000).md";
    expect(a.fs.text(conflictName)).toBe("A offline\n");
    expect(a.fs.text("offline.md")).toBe("draft2\n");
    expect(a.fs.has("remove-me.md")).toBe(false);
    expect(a.state.outbox).toEqual([]);
    expect(r3.pending).toBe(0);
    expect(hub.files.has("offline.md")).toBe(true);
    expect(hub.files.get("offline.md")?.hash).toBe(hashBytes(enc.encode("draft2\n")));
    expect(hub.files.has("remove-me.md")).toBe(false);
    expect(hub.files.get(conflictName)?.hash).toBe(hashBytes(enc.encode("A offline\n")));

    await b.sync();
    expect(b.fs.text("offline.md")).toBe("draft2\n");
    expect(b.fs.text(conflictName)).toBe("A offline\n");
    expect(b.fs.has("remove-me.md")).toBe(false);
  });

  test("crash cut points converge from stale state without extra ops or data loss", async () => {
    const hub = new MockHub();
    const a = makeClient({ hub, device: "laptop", now: () => NOW });
    a.fs.seedText("p1.md", "base1\n");
    a.fs.seedText("p2.md", "base2\n");
    await a.sync();

    hub.seedFile("p1.md", "remote1\n");
    hub.seedFile("p2.md", "remote2\n");
    const revBefore = hub.rev;

    // As if the process died after writing p1.md but before p2.md and state.
    a.fs.seedText("p1.md", "remote1\n");
    a.fs.log.length = 0;
    const partial = await a.sync();
    expect(partial.pushedOps).toBe(0);
    expect(partial.pulledFiles).toBe(1);
    expect(partial.conflicts).toEqual([]);
    expect(a.fs.text("p1.md")).toBe("remote1\n");
    expect(a.fs.text("p2.md")).toBe("remote2\n");
    expect(a.fs.log.some((line) => line.startsWith("stage:.vault-sync/tmp/"))).toBe(true);
    expect(hub.rev).toBe(revBefore);

    // Snapshot old state, apply a remote update, then restore the old state
    // (state.json still stale) and resync: no new server ops, no conflicts.
    const stateBefore = JSON.parse(JSON.stringify(a.state)) as VaultSyncState;
    hub.seedFile("p1.md", "remote1b\n");
    const first = await a.sync();
    expect(first.pulledFiles).toBe(1);
    const revAfter = hub.rev;
    a.state.files = JSON.parse(JSON.stringify(stateBefore.files));
    a.state.outbox = [];
    a.state.cursor = stateBefore.cursor;
    const replay = await a.sync();
    expect(replay.pushedOps).toBe(0);
    expect(replay.pulledFiles).toBe(0);
    expect(replay.conflicts).toEqual([]);
    expect(hub.rev).toBe(revAfter);
    expect(a.fs.text("p1.md")).toBe("remote1b\n");
    expect(a.fs.text("p2.md")).toBe("remote2\n");
  });

  test("initial sync chunks outbox pushes beyond the 500-ops server batch limit", async () => {
    const hub = new MockHub();
    const client = makeClient({ hub, device: "laptop", now: () => NOW });
    for (let i = 0; i < 520; i += 1) {
      client.fs.seedText(`notes/n-${String(i).padStart(3, "0")}.md`, `# ${i}\n`);
    }
    const report = await client.sync();
    expect(report.online).toBe(true);
    expect(report.errors).toEqual([]);
    expect(report.conflicts).toEqual([]);
    expect(report.pushedOps).toBe(520);
    expect(report.pending).toBe(0);
    expect(client.state.outbox).toEqual([]);
    expect(hub.files.size).toBe(520);
    expect(Object.keys(client.state.files)).toHaveLength(520);
    expect(hub.opsBatchSizes).toEqual([500, 20]);

    // Second sync is a no-op; no further batch is sent.
    const again = await client.sync();
    expect(again.pushedOps).toBe(0);
    expect(again.pulledFiles).toBe(0);
    expect(hub.opsBatchSizes).toEqual([500, 20]);
  });

  test("authentication errors are surfaced (not treated as offline) and do not enqueue", async () => {
    const hub = new MockHub();
    const client = makeClient({ hub, device: "laptop", now: () => NOW });
    client.fs.seedText("note.md", "content\n");
    const badApi = new VaultApi("https://hub.test", "main", "wrong-token", hub.fetch);
    const deps = { ...client.deps, api: badApi };
    await expect(runSync(deps, "both")).rejects.toThrow(/authentication failed/);
    expect(deps.state.outbox).toEqual([]);
    expect(hub.files.size).toBe(0);
    // No token ever appears in request URLs.
    expect(hub.requests.every((request) => !request.includes("wrong-token"))).toBe(true);
  });

  test("normalizes NFD names and rejects conflicting normalized duplicate paths", async () => {
    const hub = new MockHub();
    const client = makeClient({ hub, device: "laptop", now: () => NOW });
    // "cafe" + combining acute (NFD) and composed NFC names map to one logical path.
    client.fs.seedText("notes/cafe\u0301.md", "nfd content\n");
    await client.sync();
    expect(Object.keys(client.state.files)).toEqual(["notes/caf\u00e9.md"]);
    expect(hub.files.has("notes/caf\u00e9.md")).toBe(true);

    const dupHub = new MockHub();
    const dup = makeClient({ hub: dupHub, device: "laptop", now: () => NOW });
    dup.fs.seedText("notes/cafe\u0301.md", "one\n");
    dup.fs.seedText("notes/caf\u00e9.md", "two\n");
    await expect(dup.sync()).rejects.toThrow(/same normalized path/);
    expect(dupHub.files.size).toBe(0);
  });
});

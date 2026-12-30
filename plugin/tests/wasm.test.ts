import { describe, expect, test } from "bun:test";

import type { Manifest } from "../src/core-types";
import * as core from "../src/wasm";

const enc = new TextEncoder();

describe("WASM core wrapper (vault-sync-core compiled with wasm-bindgen)", () => {
  test("initializes synchronously from embedded bytes and hashes with BLAKE3", () => {
    expect(core.isCoreInitialized()).toBe(true);
    // Official BLAKE3 test vector for the empty input.
    expect(core.hashBytes(new Uint8Array())).toBe(
      "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
    );
    const a = core.hashBytes(enc.encode("same content"));
    const b = core.hashBytes(enc.encode("same content"));
    expect(a).toBe(b);
    expect(a).not.toBe(core.hashBytes(enc.encode("different")));
    expect(core.isValidHash(a)).toBe(true);
    expect(core.isValidHash(a.toUpperCase())).toBe(false);
    expect(core.isValidHash("short")).toBe(false);
  });

  test("validates and normalizes paths with the core path rules", () => {
    expect(core.normalizeRelPath("cafe\u0301.md")).toBe("caf\u00e9.md");
    expect(core.validateUserPath("notes/a.md")).toBe("notes/a.md");
    for (const bad of ["../escape.md", "/etc/passwd", "a\\b.md", "a//b.md", ".trash/x", ".git/config", ".vault-sync/state.json", ".DS_Store"]) {
      expect(() => core.validateUserPath(bad)).toThrow();
    }
    expect(core.isReservedPath(".trash/old.md")).toBe(true);
    expect(core.isIgnoredComponent(".git")).toBe(true);
    expect(core.isIgnoredComponent(".obsidian")).toBe(false);
  });

  test("normalizes Persian search text and builds FTS queries", () => {
    expect(core.normalizePersian("كتاب علي مدرسة")).toBe("کتاب علی مدرسه");
    expect(core.normalizePersian("می‌رود")).toBe("میرود");
    expect(core.buildFtsQuery("می‌رود")).toBe('"میرود"*');
    expect(core.buildFtsQuery("می رود")).toContain('"میرود"*');
    expect(core.buildFtsQuery("...")).toBeUndefined();
    expect(core.titleFromPath("notes/daily.md")).toBe("daily");
  });

  test("reconciles three ways, offline, and applies accepted ops identically to CLI", () => {
    const localN = { hash: core.hashBytes(enc.encode("N")), size: 1 };
    const localR = { hash: core.hashBytes(enc.encode("R")), size: 1 };
    const manifest: Manifest = {
      vault_id: "main",
      rev: 3,
      files: [],
      tombstones: [{ path: "remote.md", rev: 3 }],
    };
    const plan = core.reconcile(
      { "new.md": localN, "remote.md": localR },
      {
        "remote.md": { state: "live", hash: localR.hash, size: 1, rev: 1 },
      },
      manifest,
      "both",
      "laptop",
      1_767_225_600,
    );
    expect(plan.ops).toEqual([
      {
        kind: "put",
        path: "new.md",
        blob_hash: localN.hash,
        size: 1,
        base_rev: 0,
        source_path: "new.md",
      },
    ]);
    expect(plan.moves).toEqual([{ move: "to_trash", path: "remote.md" }]);
    expect(plan.state_updates).toEqual([
      ["remote.md", { state: "deleted", rev: 3 }],
    ]);
    expect(plan.conflicts).toEqual([]);

    // Conflict plan carries the core conflict-copy name and local source.
    const manifest2: Manifest = {
      vault_id: "main",
      rev: 5,
      files: [
        { path: "a.md", hash: core.hashBytes(enc.encode("R2")), size: 2, rev: 5 },
      ],
      tombstones: [],
    };
    const conflictPlan = core.reconcile(
      { "a.md": { hash: core.hashBytes(enc.encode("L2")), size: 2 } },
      { "a.md": { state: "live", hash: core.hashBytes(enc.encode("B1")), size: 2, rev: 1 } },
      manifest2,
      "both",
      "laptop",
      1_767_225_600,
    );
    const conflictName = "a (conflict laptop 20260101-000000).md";
    expect(conflictPlan.moves).toEqual([
      { move: "to_conflict", from: "a.md", to: conflictName },
    ]);
    expect(conflictPlan.downloads).toHaveLength(1);
    expect(conflictPlan.ops[0].path).toBe(conflictName);
    expect(conflictPlan.ops[0].source_path).toBe("a.md");
    expect(conflictPlan.ops[0].base_rev).toBe(0);
    expect(conflictPlan.conflicts[0]).toContain("both sides changed");

    // Reconcile ignores remote-only changes in push mode and local-only in pull mode.
    const pullManifest: Manifest = {
      vault_id: "main",
      rev: 2,
      files: [{ path: "b.md", hash: localN.hash, size: 1, rev: 2 }],
      tombstones: [],
    };
    const pushPlan = core.reconcile(
      { "local.md": localN },
      {},
      pullManifest,
      "push",
      "laptop",
      0,
    );
    expect(pushPlan.downloads).toEqual([]);
    expect(pushPlan.ops).toHaveLength(1);
    const pullPlan = core.reconcile(
      { "local.md": localN },
      {},
      pullManifest,
      "pull",
      "laptop",
      0,
    );
    expect(pullPlan.ops).toEqual([]);
    expect(pullPlan.downloads).toHaveLength(1);

    const offlineOps = core.reconcileOffline(
      { "new.md": { hash: core.hashBytes(enc.encode("N2")), size: 2 } },
      { "new.md": { state: "deleted", rev: 4 } },
      [],
    );
    expect(offlineOps).toHaveLength(1);
    expect(offlineOps[0].base_rev).toBe(4);

    expect(
      core.conflictCopyPath("dir/x.tar.gz", "My Phone", 0, [
        "dir/x.tar (conflict my-phone 19700101-000000).gz",
      ]),
    ).toBe("dir/x.tar (conflict my-phone 19700101-000000 2).gz");

    let files = core.applyOpSuccess({}, "put", "a.md", localN.hash, 1, 7);
    expect(files["a.md"]).toEqual({
      state: "live",
      hash: localN.hash,
      size: 1,
      rev: 7,
    });
    files = core.applyOpSuccess(files, "delete", "a.md", null, null, 8);
    expect(files["a.md"]).toEqual({ state: "deleted", rev: 8 });

    expect(core.formatTimestampCompact(1_767_225_600)).toBe("20260101-000000");
    expect(() => core.normalizeRelPath("../bad")).toThrow();
  });
});

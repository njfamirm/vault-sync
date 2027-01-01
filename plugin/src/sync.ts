// Sync orchestration for the Obsidian plugin. All decisions that touch sync
// semantics (three-way reconciliation, conflict names, hashing, path
// validation, op state transitions, timestamps) come from the shared Rust
// core compiled to WASM. This module only performs Obsidian/HTTP I/O and
// applies the resulting plan, mirroring the CLI orchestration.
import { ApiError, VaultApi } from "./api";
import type {
  BaseEntry,
  LocalFile,
  Manifest,
  OpInput,
  PendingOp,
  Plan,
  SyncMode,
} from "./core-types";
import { TMP_DIR, newId, type VaultFs } from "./fs";
import type { VaultSyncState } from "./state";
import {
  applyOpSuccess,
  formatTimestampCompact,
  hashBytes,
  isIgnoredComponent,
  isReservedPath,
  maxOpsPerBatch,
  normalizeRelPath,
  reconcile,
  reconcileOffline,
  validateUserPath,
} from "./wasm";

export const OUTBOX_DIR = ".vault-sync/outbox";
export const TRASH_DIR = ".trash";
const MAX_ROUNDS = 8;

export interface SyncDeps {
  fs: VaultFs;
  api: VaultApi;
  state: VaultSyncState;
  save: () => Promise<void>;
  device: string;
  now: () => number;
  /** Vault-relative prefixes never synced (e.g. this plugin's own data dir). */
  ignoredPrefixes?: string[];
  /** Exact vault-relative paths never synced (e.g. device-local workspace files). */
  ignoredPaths?: string[];
  /** Test seam for deterministic ids. */
  randomId?: () => string;
}

export interface SyncReport {
  online: boolean;
  pushedOps: number;
  pulledFiles: number;
  trashedFiles: number;
  conflicts: string[];
  errors: string[];
  pending: number;
  serverRev: number;
}

function isOffline(err: unknown): boolean {
  return err instanceof ApiError && err.offline;
}

function emptyReport(): SyncReport {
  return {
    online: true,
    pushedOps: 0,
    pulledFiles: 0,
    trashedFiles: 0,
    conflicts: [],
    errors: [],
    pending: 0,
    serverRev: 0,
  };
}

function idFor(deps: SyncDeps): string {
  return (deps.randomId ?? newId)();
}

export function outboxBlobPath(hash: string): string {
  return `${OUTBOX_DIR}/${hash}`;
}

function shouldIgnorePath(path: string, deps: SyncDeps): boolean {
  if (deps.ignoredPaths?.includes(path)) {
    return true;
  }
  for (const prefix of deps.ignoredPrefixes ?? []) {
    const clean = prefix.replace(/^\/+|\/+$/g, "");
    if (clean && (path === clean || path.startsWith(`${clean}/`))) {
      return true;
    }
  }
  return path
    .split("/")
    .some((part) => part.length > 0 && isIgnoredComponent(part));
}

interface ScanResult {
  local: Record<string, LocalFile>;
  rawPaths: Record<string, string>;
}

async function scanLocal(deps: SyncDeps): Promise<ScanResult> {
  const local: Record<string, LocalFile> = {};
  const rawPaths: Record<string, string> = {};
  const listed = await deps.fs.listFiles();
  for (const listedPath of listed) {
    const rawPath = listedPath.replace(/^\/+/, "");
    if (!rawPath || rawPath.endsWith("/")) {
      continue;
    }
    if (shouldIgnorePath(rawPath, deps)) {
      continue;
    }
    const logical = validateUserPath(normalizeRelPath(rawPath));
    if (isReservedPath(logical)) {
      continue;
    }
    const existingRaw = rawPaths[logical];
    if (existingRaw !== undefined && existingRaw !== rawPath) {
      throw new Error(
        `two local files map to the same normalized path: ${logical}`,
      );
    }
    const bytes = await deps.fs.readBinary(rawPath);
    local[logical] = { hash: hashBytes(bytes), size: bytes.length };
    rawPaths[logical] = rawPath;
  }
  return { local, rawPaths };
}

async function cleanupTmp(fs: VaultFs): Promise<void> {
  let listed: string[];
  try {
    listed = await fs.listFiles();
  } catch {
    return;
  }
  for (const path of listed) {
    const clean = path.replace(/^\/+/, "");
    if (clean.startsWith(`${TMP_DIR}/`)) {
      try {
        await fs.remove(clean);
      } catch {
        // staging leftovers are best-effort cleanup and never synced
      }
    }
  }
}

async function cleanupOutboxBlobs(deps: SyncDeps): Promise<void> {
  const keep = new Set(
    deps.state.outbox
      .map((op) => op.blob_hash)
      .filter((hash): hash is string => typeof hash === "string"),
  );
  let listed: string[];
  try {
    listed = await deps.fs.listFiles();
  } catch {
    return;
  }
  for (const path of listed) {
    const clean = path.replace(/^\/+/, "");
    if (!clean.startsWith(`${OUTBOX_DIR}/`)) {
      continue;
    }
    const name = clean.slice(OUTBOX_DIR.length + 1);
    if (name && !name.includes("/") && !keep.has(name)) {
      try {
        await deps.fs.remove(clean);
      } catch {
        // ignore cleanup failure; blob is simply unreferenced
      }
    }
  }
}

async function stashOutboxBlob(
  fs: VaultFs,
  hash: string,
  bytes: Uint8Array,
): Promise<void> {
  const actual = hashBytes(bytes);
  if (actual !== hash) {
    throw new Error(`outbox blob hash mismatch: expected ${hash}, got ${actual}`);
  }
  const path = outboxBlobPath(hash);
  if (await fs.exists(path)) {
    return;
  }
  await fs.writeBinaryAtomic(path, bytes);
}

async function pushOutbox(deps: SyncDeps, report: SyncReport): Promise<void> {
  const state = deps.state;
  // Upload each distinct blob once, with a small worker pool so one slow
  // request does not serialize hundreds of blob checks/uploads.
  const hashes = [
    ...new Set(
      state.outbox
        .map((op) => op.blob_hash)
        .filter((hash): hash is string => typeof hash === "string"),
    ),
  ];
  let nextHash = 0;
  const uploadBlob = async (hash: string): Promise<void> => {
    const bytes = await deps.fs.readBinary(outboxBlobPath(hash));
    const actual = hashBytes(bytes);
    if (actual !== hash) {
      throw new Error(`outbox blob ${hash} is corrupt (actual ${actual})`);
    }
    if (!(await deps.api.headBlob(hash))) {
      await deps.api.putBlob(hash, bytes);
    }
  };
  const worker = async (): Promise<void> => {
    for (;;) {
      const index = nextHash++;
      if (index >= hashes.length) {
        return;
      }
      await uploadBlob(hashes[index]);
    }
  };
  await Promise.all(
    Array.from({ length: Math.min(6, hashes.length) }, () => worker()),
  );
  // Push in server-safe batches (initial sync can exceed the per-request ops
  // limit). Keep unprocessed ops in the outbox on any failure/offline error.
  const pending = state.outbox;
  const batchSize = Math.max(1, maxOpsPerBatch());
  const remaining: PendingOp[] = [];
  for (let offset = 0; offset < pending.length; offset += batchSize) {
    const chunk = pending.slice(offset, offset + batchSize);
    const inputs: OpInput[] = chunk.map((op) => {
      const input: OpInput = {
        client_op_id: op.client_op_id,
        kind: op.kind,
        path: op.path,
        base_rev: op.base_rev,
      };
      if (op.blob_hash) {
        input.blob_hash = op.blob_hash;
      }
      return input;
    });
    let response;
    try {
      response = await deps.api.pushOps(inputs);
    } catch (err) {
      state.outbox = [...remaining, ...pending.slice(offset)];
      throw err;
    }

    const byId = new Map<string, PendingOp>();
    for (const op of chunk) {
      byId.set(op.client_op_id, op);
    }
    for (const result of response.results) {
      const op = byId.get(result.client_op_id);
      if (!op) {
        continue;
      }
      byId.delete(result.client_op_id);
      if (result.status === "ok") {
        state.files = applyOpSuccess(
          state.files,
          op.kind,
          op.path,
          op.blob_hash ?? null,
          op.size ?? null,
          result.rev,
        );
        report.pushedOps += 1;
      } else if (result.status === "conflict") {
        // Drop the rejected op; the next reconcile round sees the fresh
        // manifest and resolves it via the shared core (conflict copy etc.).
      } else {
        report.errors.push(`${op.path}: ${result.message}`);
        remaining.push(op);
      }
    }
    for (const op of byId.values()) {
      remaining.push(op);
    }
  }
  state.outbox = remaining;
}

async function moveToTrash(
  deps: SyncDeps,
  path: string,
  nowUnix: number,
): Promise<boolean> {
  if (!(await deps.fs.exists(path))) {
    return false;
  }
  const stamp = formatTimestampCompact(nowUnix);
  for (let attempt = 1; attempt <= 10000; attempt += 1) {
    const folder = attempt === 1 ? stamp : `${stamp}-${attempt}`;
    const dest = `${TRASH_DIR}/${folder}/${path}`;
    if (!(await deps.fs.exists(dest))) {
      await deps.fs.rename(path, dest);
      return true;
    }
  }
  throw new Error(`could not find a free trash path for ${path}`);
}

async function enqueueOffline(
  deps: SyncDeps,
  mode: SyncMode,
  report: SyncReport,
): Promise<SyncReport> {
  report.online = false;
  const state = deps.state;
  if (mode !== "pull") {
    const { local, rawPaths } = await scanLocal(deps);
    const pendingPaths = state.outbox.map((op) => op.path);
    const planned = reconcileOffline(local, state.files, pendingPaths);
    for (const op of planned) {
      if (op.kind === "put") {
        const rawPath = rawPaths[op.source_path];
        const hash = op.blob_hash;
        if (!rawPath || !hash) {
          throw new Error(`internal error: missing local source for ${op.path}`);
        }
        const bytes = await deps.fs.readBinary(rawPath);
        await stashOutboxBlob(deps.fs, hash, bytes);
      }
      const pending: PendingOp = {
        client_op_id: idFor(deps),
        kind: op.kind,
        path: op.path,
        base_rev: op.base_rev,
      };
      if (op.blob_hash) {
        pending.blob_hash = op.blob_hash;
      }
      if (op.size !== null) {
        pending.size = op.size;
      }
      state.outbox.push(pending);
    }
    await deps.save();
    await cleanupOutboxBlobs(deps);
  }
  report.pending = state.outbox.length;
  report.serverRev = state.cursor;
  return report;
}

function planHasWork(plan: Plan): boolean {
  return (
    plan.ops.length > 0 || plan.downloads.length > 0 || plan.moves.length > 0
  );
}

/**
 * Run one sync pass. Mirrors the CLI engine: push durable outbox, fetch
 * manifest, call the WASM reconcile engine, apply moves/downloads atomically,
 * persist state, repeat until convergence. Offline calls enqueue local
 * changes into the durable outbox (except in `pull` mode).
 */
export async function runSync(
  deps: SyncDeps,
  mode: SyncMode = "both",
): Promise<SyncReport> {
  const report = emptyReport();
  const state = deps.state;
  await cleanupTmp(deps.fs);

  let manifest: Manifest;
  try {
    manifest = await deps.api.manifest();
  } catch (err) {
    if (isOffline(err)) {
      return enqueueOffline(deps, mode, report);
    }
    throw err;
  }
  state.cursor = manifest.rev;

  for (let round = 0; round < MAX_ROUNDS; round += 1) {
    if (mode !== "pull" && state.outbox.length > 0) {
      let offline = false;
      try {
        await pushOutbox(deps, report);
      } catch (err) {
        if (isOffline(err)) {
          offline = true;
        } else {
          await deps.save();
          throw err;
        }
      }
      if (offline) {
        report.online = false;
        report.pending = state.outbox.length;
        report.serverRev = state.cursor;
        await deps.save();
        return report;
      }
      await deps.save();
      await cleanupOutboxBlobs(deps);
      if (state.outbox.length > 0) {
        break;
      }
    }

    try {
      manifest = await deps.api.manifest();
    } catch (err) {
      if (isOffline(err)) {
        report.online = false;
        report.pending = state.outbox.length;
        report.serverRev = state.cursor;
        await deps.save();
        return report;
      }
      throw err;
    }
    state.cursor = manifest.rev;

    const { local, rawPaths } = await scanLocal(deps);
    const nowUnix = Math.floor(deps.now());
    const plan = reconcile(
      local,
      state.files,
      manifest,
      mode,
      deps.device,
      nowUnix,
    );
    report.conflicts.push(...plan.conflicts);

    // Phase 1: stash blobs for new put ops before local moves rename files.
    const newOps: PendingOp[] = [];
    for (const op of plan.ops) {
      if (op.kind === "put") {
        const rawPath = rawPaths[op.source_path];
        const hash = op.blob_hash;
        if (!rawPath || !hash) {
          throw new Error(`internal error: missing local source for ${op.path}`);
        }
        const bytes = await deps.fs.readBinary(rawPath);
        await stashOutboxBlob(deps.fs, hash, bytes);
      }
      const pending: PendingOp = {
        client_op_id: idFor(deps),
        kind: op.kind,
        path: op.path,
        base_rev: op.base_rev,
      };
      if (op.blob_hash) {
        pending.blob_hash = op.blob_hash;
      }
      if (op.size !== null) {
        pending.size = op.size;
      }
      newOps.push(pending);
    }

    // Phase 2: fetch every remote blob before mutating local files.
    const fetched: Array<{ path: string; bytes: Uint8Array }> = [];
    for (const download of plan.downloads) {
      try {
        fetched.push({
          path: download.path,
          bytes: await deps.api.getBlob(download.hash),
        });
      } catch (err) {
        if (isOffline(err)) {
          report.online = false;
          report.pending = state.outbox.length;
          report.serverRev = state.cursor;
          await deps.save();
          return report;
        }
        throw err;
      }
    }

    // Phase 3: local moves then atomic downloads.
    for (const move of plan.moves) {
      if (move.move === "to_conflict") {
        await deps.fs.rename(move.from, move.to);
      } else if (await moveToTrash(deps, move.path, nowUnix)) {
        report.trashedFiles += 1;
      }
    }
    for (const file of fetched) {
      await deps.fs.writeBinaryAtomic(file.path, file.bytes);
    }

    // Phase 4: persist state updates and new outbox ops.
    for (const [path, entry] of plan.state_updates) {
      state.files[path] = entry as BaseEntry;
    }
    state.outbox.push(...newOps);
    await deps.save();
    await cleanupOutboxBlobs(deps);
    report.pulledFiles += fetched.length;

    if (!planHasWork(plan)) {
      break;
    }
  }

  report.pending = state.outbox.length;
  report.serverRev = state.cursor;
  return report;
}

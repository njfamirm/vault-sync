// Headless test doubles: an in-memory VaultFs with the same atomic-write
// semantics as ObsidianVaultFs, and an in-memory hub implementing the
// vault-sync HTTP API (manifest/ops/blobs) for deterministic sync tests.
import { VaultApi, type FetchLike } from "../src/api";
import type { SyncMode } from "../src/core-types";
import type { VaultFs } from "../src/fs";
import { runSync, type SyncDeps, type SyncReport } from "../src/sync";
import type { VaultSyncState } from "../src/state";
import { hashBytes } from "../src/wasm";

export class MemoryVaultFs implements VaultFs {
  readonly files = new Map<string, Uint8Array>();
  readonly log: string[] = [];

  async listFiles(): Promise<string[]> {
    return [...this.files.keys()].sort();
  }

  async readBinary(path: string): Promise<Uint8Array> {
    const data = this.files.get(path);
    if (!data) {
      throw new Error(`ENOENT: ${path}`);
    }
    return new Uint8Array(data);
  }

  async exists(path: string): Promise<boolean> {
    return this.files.has(path);
  }

  async writeBinaryAtomic(path: string, data: Uint8Array): Promise<void> {
    const tmp = `.vault-sync/tmp/test-${this.log.length}.tmp`;
    this.files.set(tmp, new Uint8Array(data));
    this.log.push(`stage:${tmp}`);
    this.files.set(path, new Uint8Array(data));
    this.files.delete(tmp);
    this.log.push(`write:${path}`);
  }

  async rename(from: string, to: string): Promise<void> {
    const data = this.files.get(from);
    if (!data) {
      throw new Error(`ENOENT: ${from}`);
    }
    this.files.delete(from);
    this.files.set(to, new Uint8Array(data));
    this.log.push(`rename:${from}->${to}`);
  }

  async remove(path: string): Promise<void> {
    this.files.delete(path);
    this.log.push(`remove:${path}`);
  }

  seedText(path: string, text: string): void {
    this.files.set(path, new TextEncoder().encode(text));
  }

  seedBytes(path: string, bytes: Uint8Array): void {
    this.files.set(path, new Uint8Array(bytes));
  }

  text(path: string): string {
    const data = this.files.get(path);
    if (!data) {
      throw new Error(`missing file: ${path}`);
    }
    return new TextDecoder().decode(data);
  }

  bytes(path: string): Uint8Array {
    const data = this.files.get(path);
    if (!data) {
      throw new Error(`missing file: ${path}`);
    }
    return new Uint8Array(data);
  }

  has(path: string): boolean {
    return this.files.has(path);
  }
}

interface HubFile {
  hash: string;
  size: number;
  rev: number;
}

interface HubOpRecord {
  seq: number;
  client_op_id: string;
  kind: "put" | "delete";
  path: string;
  blob_hash?: string;
  base_rev: number;
}

interface HubOpInput {
  client_op_id: string;
  kind: "put" | "delete";
  path: string;
  blob_hash?: string;
  base_rev: number;
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function bodyBytes(body: BodyInit | null | undefined): Uint8Array {
  if (body instanceof Uint8Array) {
    return new Uint8Array(body);
  }
  if (body instanceof ArrayBuffer) {
    return new Uint8Array(body);
  }
  if (ArrayBuffer.isView(body)) {
    return new Uint8Array(body.buffer, body.byteOffset, body.byteLength);
  }
  if (typeof body === "string") {
    return new TextEncoder().encode(body);
  }
  throw new Error("unsupported request body in MockHub");
}

export class MockHub {
  readonly vaultId = "main";
  readonly token = "test-device-token-fake";
  rev = 0;
  offline = false;
  readonly files = new Map<string, HubFile>();
  readonly tombstones = new Map<string, number>();
  readonly blobs = new Map<string, Uint8Array>();
  readonly ops: HubOpRecord[] = [];
  readonly opsBatchSizes: number[] = [];
  readonly idempotency = new Map<string, { seq: number; rev: number }>();
  readonly putCounts = new Map<string, number>();
  readonly headCounts = new Map<string, number>();
  readonly requests: string[] = [];

  readonly fetch: FetchLike = async (input, init) => {
    const url =
      typeof input === "string"
        ? input
        : input instanceof URL
          ? input.toString()
          : input.url;
    const method = (init?.method ?? "GET").toUpperCase();
    const path = new URL(url).pathname;
    this.requests.push(`${method} ${path}`);
    if (this.offline) {
      throw new TypeError("fetch failed: offline");
    }
    const headers = new Headers(init?.headers);
    if (headers.get("Authorization") !== `Bearer ${this.token}`) {
      return jsonResponse(
        { error: "unauthorized", message: "invalid token" },
        401,
      );
    }
    const prefix = `/v1/vaults/${this.vaultId}/`;
    if (!path.startsWith(prefix)) {
      return jsonResponse({ error: "not_found", message: "unknown route" }, 404);
    }
    const suffix = path.slice(prefix.length);
    if (suffix === "manifest" && method === "GET") {
      return jsonResponse({
        vault_id: this.vaultId,
        rev: this.rev,
        files: [...this.files.entries()]
          .sort(([a], [b]) => a.localeCompare(b))
          .map(([filePath, meta]) => ({ path: filePath, ...meta })),
        tombstones: [...this.tombstones.entries()]
          .sort(([a], [b]) => a.localeCompare(b))
          .map(([filePath, rev]) => ({ path: filePath, rev })),
      });
    }
    if (suffix === "ops" && method === "POST") {
      const raw = init?.body;
      const request = JSON.parse(
        typeof raw === "string" ? raw : new TextDecoder().decode(bodyBytes(raw)),
      ) as { ops: HubOpInput[] };
      if (
        !Array.isArray(request.ops) ||
        request.ops.length === 0 ||
        request.ops.length > 500
      ) {
        return jsonResponse(
          { error: "invalid_batch", message: "at most 500 ops per batch" },
          400,
        );
      }
      this.opsBatchSizes.push(request.ops.length);
      const results: Array<Record<string, unknown>> = [];
      for (const op of request.ops) {
        const existing = this.idempotency.get(op.client_op_id);
        if (existing) {
          results.push({
            status: "ok",
            client_op_id: op.client_op_id,
            seq: existing.seq,
            rev: existing.rev,
          });
          continue;
        }
        const current = this.files.get(op.path);
        const live = current !== undefined;
        const curRev =
          current?.rev ?? this.tombstones.get(op.path) ?? 0;
        if (op.kind === "put") {
          const blob = op.blob_hash ? this.blobs.get(op.blob_hash) : undefined;
          if (!op.blob_hash || !blob) {
            results.push({
              status: "error",
              client_op_id: op.client_op_id,
              message: "unknown blob",
            });
            continue;
          }
          const accepted = live
            ? op.base_rev === curRev
            : op.base_rev === 0 || op.base_rev === curRev;
          if (!accepted) {
            results.push({
              status: "conflict",
              client_op_id: op.client_op_id,
              remote: {
                exists: live,
                ...(live ? { hash: current.hash, size: current.size } : {}),
                rev: curRev,
              },
            });
            continue;
          }
          this.rev += 1;
          const seq = this.rev;
          this.files.set(op.path, {
            hash: op.blob_hash,
            size: blob.length,
            rev: seq,
          });
          this.tombstones.delete(op.path);
          this.idempotency.set(op.client_op_id, { seq, rev: seq });
          this.ops.push({
            seq,
            client_op_id: op.client_op_id,
            kind: "put",
            path: op.path,
            blob_hash: op.blob_hash,
            base_rev: op.base_rev,
          });
          results.push({
            status: "ok",
            client_op_id: op.client_op_id,
            seq,
            rev: seq,
          });
        } else {
          if (!(live && op.base_rev === curRev)) {
            results.push({
              status: "conflict",
              client_op_id: op.client_op_id,
              remote: {
                exists: live,
                ...(live ? { hash: current.hash, size: current.size } : {}),
                rev: curRev,
              },
            });
            continue;
          }
          this.rev += 1;
          const seq = this.rev;
          this.files.delete(op.path);
          this.tombstones.set(op.path, seq);
          this.idempotency.set(op.client_op_id, { seq, rev: seq });
          this.ops.push({
            seq,
            client_op_id: op.client_op_id,
            kind: "delete",
            path: op.path,
            base_rev: op.base_rev,
          });
          results.push({
            status: "ok",
            client_op_id: op.client_op_id,
            seq,
            rev: seq,
          });
        }
      }
      const hasConflict = results.some((r) => r.status === "conflict");
      const hasError = results.some((r) => r.status === "error");
      return jsonResponse(
        { results },
        hasConflict ? 409 : hasError ? 422 : 200,
      );
    }
    const blobMatch = /^blobs\/([0-9a-f]{64})$/.exec(suffix);
    if (blobMatch && method === "PUT") {
      const hash = blobMatch[1];
      this.putCounts.set(hash, (this.putCounts.get(hash) ?? 0) + 1);
      const bytes = bodyBytes(init?.body);
      if (hashBytes(bytes) !== hash) {
        return jsonResponse(
          { error: "hash_mismatch", message: "body hash mismatch" },
          400,
        );
      }
      this.blobs.set(hash, bytes);
      return jsonResponse({ hash, size: bytes.length });
    }
    if (blobMatch && method === "HEAD") {
      const hash = blobMatch[1];
      this.headCounts.set(hash, (this.headCounts.get(hash) ?? 0) + 1);
      return new Response(null, { status: this.blobs.has(hash) ? 200 : 404 });
    }
    if (blobMatch && method === "GET") {
      const bytes = this.blobs.get(blobMatch[1]);
      if (!bytes) {
        return jsonResponse({ error: "not_found", message: "blob not found" }, 404);
      }
      return new Response(bytes as unknown as BodyInit, { status: 200 });
    }
    return jsonResponse({ error: "not_found", message: "unknown route" }, 404);
  };

  /** Seed a remote file as if another device had pushed it. */
  seedFile(path: string, text: string): void {
    const bytes = new TextEncoder().encode(text);
    const hash = hashBytes(bytes);
    this.blobs.set(hash, bytes);
    this.rev += 1;
    this.files.set(path, { hash, size: bytes.length, rev: this.rev });
    this.tombstones.delete(path);
  }

  opsFor(path: string): HubOpRecord[] {
    return this.ops.filter((op) => op.path === path);
  }
}

let clientSequence = 0;

export interface TestClient {
  fs: MemoryVaultFs;
  api: VaultApi;
  state: VaultSyncState;
  saveCount: () => number;
  deps: SyncDeps;
  sync: (mode?: SyncMode) => Promise<SyncReport>;
}

export function makeClient(options: {
  hub: MockHub;
  fs?: MemoryVaultFs;
  device: string;
  now?: () => number;
  state?: VaultSyncState;
  fetchImpl?: FetchLike;
}): TestClient {
  const fs = options.fs ?? new MemoryVaultFs();
  const state: VaultSyncState = options.state ?? {
    files: {},
    outbox: [],
    cursor: 0,
  };
  let saves = 0;
  const api = new VaultApi(
    "https://hub.test",
    options.hub.vaultId,
    options.hub.token,
    options.fetchImpl ?? options.hub.fetch,
  );
  let counter = 0;
  clientSequence += 1;
  const clientId = `${options.device}-${clientSequence}`;
  const deps: SyncDeps = {
    fs,
    api,
    state,
    save: async () => {
      saves += 1;
    },
    device: options.device,
    now: options.now ?? (() => 1_767_225_600),
    ignoredPrefixes: [".obsidian/plugins/vault-sync/"],
    ignoredPaths: [
      ".obsidian/workspace.json",
      ".obsidian/workspace-mobile.json",
    ],
    randomId: () => `${clientId}-${(counter += 1)}`,
  };
  return {
    fs,
    api,
    state,
    saveCount: () => saves,
    deps,
    sync: (mode: SyncMode = "both") => runSync(deps, mode),
  };
}

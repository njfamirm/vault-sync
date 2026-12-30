// JSON shapes shared with vault-sync-core (Rust) and the hub HTTP API.
// These mirror the serde types in src/core; no logic lives here.

export type SyncMode = "both" | "push" | "pull";

export interface LocalFile {
  hash: string;
  size: number;
}

export interface BaseEntryLive {
  state: "live";
  hash: string;
  size: number;
  rev: number;
}

export interface BaseEntryDeleted {
  state: "deleted";
  rev: number;
}

export type BaseEntry = BaseEntryLive | BaseEntryDeleted;

export interface ManifestFile {
  path: string;
  hash: string;
  size: number;
  rev: number;
}

export interface Tombstone {
  path: string;
  rev: number;
}

export interface Manifest {
  vault_id: string;
  rev: number;
  files: ManifestFile[];
  tombstones: Tombstone[];
}

export interface PlannedOp {
  kind: "put" | "delete";
  path: string;
  blob_hash: string | null;
  size: number | null;
  base_rev: number;
  source_path: string;
}

export interface Download {
  path: string;
  hash: string;
  size: number;
  rev: number;
}

export type LocalMove =
  | { move: "to_conflict"; from: string; to: string }
  | { move: "to_trash"; path: string };

export type StateUpdate = [string, BaseEntry];

export interface Plan {
  ops: PlannedOp[];
  downloads: Download[];
  moves: LocalMove[];
  state_updates: StateUpdate[];
  conflicts: string[];
}

export interface PendingOp {
  client_op_id: string;
  kind: "put" | "delete";
  path: string;
  blob_hash?: string;
  size?: number;
  base_rev: number;
}

export interface OpInput {
  client_op_id: string;
  kind: "put" | "delete";
  path: string;
  blob_hash?: string;
  base_rev: number;
}

export interface RemoteState {
  exists: boolean;
  hash?: string;
  size?: number;
  rev: number;
}

export type OpResult =
  | { status: "ok"; client_op_id: string; seq: number; rev: number }
  | { status: "conflict"; client_op_id: string; remote: RemoteState }
  | { status: "error"; client_op_id: string; message: string };

export interface PushResponse {
  results: OpResult[];
}

export interface FrontmatterInfo {
  present: boolean;
  fields: Record<string, string>;
  title: string | null;
  tags: string[];
}

export interface MarkdownLink {
  label: string;
  target: string;
  is_image: boolean;
}

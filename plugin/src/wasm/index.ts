// Thin typed wrapper around the compiled Rust core (vault-sync-core compiled
// to wasm-bindgen WebAssembly). Every export is initialized synchronously from
// bytes embedded in the bundle — never fetched from the network or loaded from
// a remote URL (Obsidian Community Plugins requirement).

import {
  applyOpSuccess as wasmApplyOpSuccess,
  buildFtsQuery as wasmBuildFtsQuery,
  conflictCopyPath as wasmConflictCopyPath,
  extractMarkdownLinks as wasmExtractMarkdownLinks,
  extractWikilinkTargets as wasmExtractWikilinkTargets,
  formatTimestampCompact as wasmFormatTimestampCompact,
  hashBytes as wasmHashBytes,
  isIgnoredComponent as wasmIsIgnoredComponent,
  isReservedPath as wasmIsReservedPath,
  isValidHash as wasmIsValidHash,
  maxOpsPerBatch as wasmMaxOpsPerBatch,
  normalizePersian as wasmNormalizePersian,
  normalizeRelPath as wasmNormalizeRelPath,
  parseFrontmatter as wasmParseFrontmatter,
  reconcile as wasmReconcile,
  reconcileOffline as wasmReconcileOffline,
  resolveLinkTarget as wasmResolveLinkTarget,
  resolveMarkdownLink as wasmResolveMarkdownLink,
  rewriteLinks as wasmRewriteLinks,
  setFrontmatterField as wasmSetFrontmatterField,
  titleFromPath as wasmTitleFromPath,
  validateUserPath as wasmValidateUserPath,
} from "./pkg/vault_sync_wasm.js";
import { initSync as wasmInitSync } from "./pkg/vault_sync_wasm.js";
import { WASM_BASE64_CHUNKS } from "./wasm-bytes.gen";

import type {
  BaseEntry,
  FrontmatterInfo,
  LocalFile,
  Manifest,
  MarkdownLink,
  Plan,
  PlannedOp,
  SyncMode,
} from "../core-types";

let initialized = false;

export function initCore(): void {
  if (initialized) {
    return;
  }
  const binary = atob(WASM_BASE64_CHUNKS.join(""));
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  // Call the wasm-bindgen glue directly (not default export) to compile the
  // embedded bytes synchronously without any fetch/URL fallback.
  wasmInitSync({ module: bytes });
  initialized = true;
}

export function isCoreInitialized(): boolean {
  return initialized;
}

initCore();

// --------------------------------------------------------------- primitives

export function hashBytes(bytes: Uint8Array): string {
  return wasmHashBytes(bytes);
}

export function isValidHash(value: string): boolean {
  return wasmIsValidHash(value);
}

export function normalizeRelPath(input: string): string {
  return wasmNormalizeRelPath(input);
}

export function validateUserPath(input: string): string {
  return wasmValidateUserPath(input);
}

export function isReservedPath(path: string): boolean {
  return wasmIsReservedPath(path);
}

export function isIgnoredComponent(name: string): boolean {
  return wasmIsIgnoredComponent(name);
}

export function normalizePersian(input: string): string {
  return wasmNormalizePersian(input);
}

export function buildFtsQuery(raw: string): string | undefined {
  return wasmBuildFtsQuery(raw) ?? undefined;
}

export function titleFromPath(path: string): string {
  return wasmTitleFromPath(path);
}

export function formatTimestampCompact(unixSeconds: number): string {
  return wasmFormatTimestampCompact(unixSeconds);
}

export function maxOpsPerBatch(): number {
  return wasmMaxOpsPerBatch();
}

// ------------------------------------------------------------------- links

export function extractWikilinkTargets(text: string): string[] {
  return JSON.parse(wasmExtractWikilinkTargets(text)) as string[];
}

export function resolveLinkTarget(
  target: string,
  livePaths: Iterable<string>,
): string | undefined {
  return wasmResolveLinkTarget(target, JSON.stringify([...livePaths])) ?? undefined;
}

export function extractMarkdownLinks(text: string): MarkdownLink[] {
  return JSON.parse(wasmExtractMarkdownLinks(text)) as MarkdownLink[];
}

export function resolveMarkdownLink(
  target: string,
  fromPath: string,
  livePaths: Iterable<string>,
): string | undefined {
  return (
    wasmResolveMarkdownLink(target, fromPath, JSON.stringify([...livePaths])) ??
    undefined
  );
}

export function rewriteLinks(
  text: string,
  fromPath: string,
  oldPath: string,
  newPath: string,
  livePathsBefore: Iterable<string>,
): string {
  return wasmRewriteLinks(
    text,
    fromPath,
    oldPath,
    newPath,
    JSON.stringify([...livePathsBefore]),
  );
}

// ------------------------------------------------------------- frontmatter

export function parseFrontmatter(text: string): FrontmatterInfo {
  return JSON.parse(wasmParseFrontmatter(text)) as FrontmatterInfo;
}

export function setFrontmatterField(
  text: string,
  key: string,
  value: string,
): string | undefined {
  return wasmSetFrontmatterField(text, key, value) ?? undefined;
}

// ------------------------------------------------------------------- state

export function applyOpSuccess(
  files: Record<string, BaseEntry>,
  kind: "put" | "delete",
  path: string,
  blobHash: string | null,
  size: number | null,
  rev: number,
): Record<string, BaseEntry> {
  return JSON.parse(
    wasmApplyOpSuccess(
      JSON.stringify(files),
      kind,
      path,
      blobHash ?? undefined,
      size ?? undefined,
      rev,
    ),
  ) as Record<string, BaseEntry>;
}

// --------------------------------------------------------------- reconcile

export function reconcile(
  local: Record<string, LocalFile>,
  state: Record<string, BaseEntry>,
  manifest: Manifest,
  mode: SyncMode,
  device: string,
  nowUnix: number,
): Plan {
  return JSON.parse(
    wasmReconcile(
      JSON.stringify(local),
      JSON.stringify(state),
      JSON.stringify(manifest),
      mode,
      device,
      nowUnix,
    ),
  ) as Plan;
}

export function reconcileOffline(
  local: Record<string, LocalFile>,
  state: Record<string, BaseEntry>,
  pendingPaths: Iterable<string>,
): PlannedOp[] {
  return JSON.parse(
    wasmReconcileOffline(
      JSON.stringify(local),
      JSON.stringify(state),
      JSON.stringify([...pendingPaths]),
    ),
  ) as PlannedOp[];
}

export function conflictCopyPath(
  path: string,
  device: string,
  nowUnix: number,
  taken: Iterable<string>,
): string {
  return wasmConflictCopyPath(path, device, nowUnix, JSON.stringify([...taken]));
}

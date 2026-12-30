# ADR-0005: Shared Rust core compiled to WASM for the Obsidian plugin

- Status: accepted
- Date: 2026-12-30

## Context

The user wants an Obsidian plugin (desktop + mobile) that runs **the same sync engine** as the CLI/server — `reconcile.rs`, BLAKE3 hashing, path/NFC validation, link parsing/resolution/rewriting, frontmatter and Persian search normalization — without reimplementing any of that logic in JS/TS. JS/TS must stay a thin UI + Obsidian API shell. Obsidian plugins are distributed as a single bundled `main.js` and Community Plugins rules forbid loading remote code; mobile WebViews have no Node APIs.

The pure core previously lived in the root crate (`src/core`) alongside server/client dependencies (axum, rusqlite/bundled SQLite, ureq, tokio), so it could not be compiled to `wasm32-unknown-unknown` without dragging server/client dependencies along.

## Decision

1. **Extract the pure core into a dedicated workspace crate** `crates/vault-sync-core` (blake3, serde, thiserror, unicode-normalization only; no network/SQLite/clock). The root crate depends on it and re-exports it as `vault_sync::core`, so existing CLI/server/MCP code and tests keep their paths unchanged.
2. **Add `crates/vault-sync-wasm`** (`cdylib` + `rlib`, `wasm-bindgen`) exposing the core as synchronous WASM functions:
   - `hashBytes`, `isValidHash`; `normalizeRelPath`, `validateUserPath`, `isReservedPath`, `isIgnoredComponent`;
   - `reconcile` (local + base state + manifest + mode/device/time → JSON plan with ops, downloads, moves, state updates, conflicts), `reconcileOffline`, `conflictCopyPath`, `applyOpSuccess`, `formatTimestampCompact`;
   - links: `extractWikilinkTargets`, `resolveLinkTarget`, `extractMarkdownLinks`, `resolveMarkdownLink`, `rewriteLinks`;
   - frontmatter: `parseFrontmatter` (explicit scalar/inline-tags/block-tags subset), `setFrontmatterField`;
   - search/Persian: `normalizePersian`, `buildFtsQuery`, `titleFromPath`.
   - JSON strings mirror the serde types already used by the CLI/server (`LocalFile`, `BaseEntry`, `Manifest`, `Plan`, `PendingOp`), so both clients speak the exact same wire/state shapes. Core types `SyncMode`, `LocalFile`, `PlannedOp`, `Download`, `LocalMove`, `Plan` now derive Serialize/Deserialize; `LocalMove` is tagged (`to_conflict`/`to_trash`). Accepted-op state transitions moved to `core::state::apply_op_success` and are shared by CLI and WASM.
   - New pure core modules: `frontmatter.rs`; `links.rs` extended with inline Markdown link parser/resolver and a rewriter for wikilinks + Markdown links (preserves aliases/headings/fragments/titles/angle brackets/relative style/line endings; skips fenced code; resolves only by explicit rules, ambiguous targets untouched).
3. **Embed WASM in the plugin bundle.** `plugin/scripts/build-wasm.ts` runs `wasm-pack build crates/vault-sync-wasm --target web --release` and writes the `.wasm` as base64 chunks into a generated TS module; `plugin/src/wasm/index.ts` decodes the bytes and calls the named `initSync({ module: bytes })` synchronously at load. No fetch, no remote URL, no async init race. The generated pkg/bytes file are git-ignored; `plugin/main.js` (esbuild, CJS, external `obsidian`) is committed.
4. **Plugin shell** (`plugin/`, TypeScript, `isDesktopOnly: false`):
   - `ObsidianVaultFs` implements a small `VaultFs` interface using only Obsidian's cross-platform `Vault.adapter` (`list`, `readBinary`, `writeBinary`, `rename`, `remove`, `mkdir`, `exists`); atomic writes stage under `.vault-sync/tmp/` then rename. No Node APIs; mobile-safe.
   - `runSync` mirrors CLI orchestration but is I/O only: scan via `hashBytes`, call WASM `reconcile`/`reconcileOffline`/`applyOpSuccess`, apply moves/downloads atomically, push/pull via `VaultApi` (global `fetch`, Bearer header only). Push conflicts drop the rejected op and let the next WASM reconcile round resolve via conflict copy — no conflict policy is reimplemented in TS.
   - Sync state (base files, outbox, cursor) and settings/token live in Obsidian plugin data (`data.json`); the plugin's own folder `.obsidian/plugins/vault-sync/` is explicitly excluded from scanning so the token is never uploaded. `.vault-sync`, `.trash`, `.git`, `.DS_Store`, and device-local `.obsidian/workspace*.json` are excluded; `.obsidian/app.json` syncs normally.
   - Vault events (`create`/`modify`/`delete`/`rename`) debounce 900 ms and trigger sync; own apply writes are suppressed. Commands: sync/push/pull; settings tab; status bar; Notices for conflicts/errors/offline; no token logging.
5. **Server CORS** in `src/server/api.rs`: permissive `Access-Control-Allow-Origin: *` + preflight `204` for `Authorization, Content-Type, Accept, MCP-Protocol-Version, Mcp-Session-Id` and methods GET/POST/PUT/HEAD/DELETE/OPTIONS on all responses (including errors and `/mcp`). Wildcard is safe here: authentication is explicit Bearer headers only, no cookies or ambient credentials. This is required for Obsidian desktop (`app://obsidian.md`) and mobile WebViews. **The live server must be redeployed after this PR merges before browser/WebView clients can call it; Node/CLI tests are CORS-agnostic.**
6. **CI**: check job adds wasm target + wasm-pack + Bun; runs plugin `typecheck`, `bun test` (WASM wrapper/links/reconcile, mock vault+hub sync, real local server smoke), and `bun run build`; Rust runs workspace-wide fmt/clippy/test. Dockerfile copies `crates/` (core + wasm manifests) since the root crate now depends on the core workspace member.

## Rejected alternatives

- **Reimplement sync/links/hash in TypeScript:** explicitly forbidden by the user and risks CLI/plugin drift; rejected.
- **Fetch WASM from the server/CDN at runtime:** violates Community Plugins no-remote-code rule and breaks offline/first-load; rejected.
- **Compile the root crate to WASM:** drags axum/rusqlite/ureq/tokio into wasm and fails/bloats; extracting the pure core is the owning-layer fix.
- **Run sync in a Web Worker/iframe:** unnecessary; synchronous WASM init + async I/O on the main plugin loop is simple and works on mobile WebViews.
- **Use the OpenAI/Anthropic-style MCP plugin instead of native sync:** MCP is a separate surface; the plugin needs local vault events/adapter access and offline outbox, so it calls the same HTTP API directly.

## Consequences

- Single source of truth: CLI, server, MCP, and plugin all execute `crates/vault-sync-core`; golden vectors/tests in Rust plus WASM tests lock parity (`Plan` JSON, conflict names, path rules, link rewrite, frontmatter, Persian normalization).
- Wasm binary ~421 KB (base64 ~561 KB) is embedded in `main.js` (~602 KB, unminified); no runtime downloads.
- MVP limits: full hash scan each sync, rename = delete+create (no rename op), no history/conflict UI, no websocket push, link rewriter exported but not yet wired to rename flow; plugin needs server CORS deployment.
- Build requires wasm-pack + wasm32 target + Bun for plugin work; server binary build now resolves workspace core crate (Dockerfile updated).

# Vault Sync — Obsidian plugin (MVP)

Syncs an Obsidian vault (desktop **and** mobile) with a self-hosted `vault-sync` hub. The plugin is a **thin Obsidian UI/adapter shell**; every sync decision, hash, path rule, link parser/resolver/rewriter, frontmatter helper, Persian search normalization, and the three-way reconciliation engine come from the **same Rust core** used by the CLI/server, compiled to WebAssembly and embedded inside `main.js`.

```
 Obsidian (desktop / mobile WebView)
   └─ plugin/main.js  (TypeScript UI + Obsidian Vault/DataAdapter I/O)
        └─ embedded WASM: crates/vault-sync-wasm → crates/vault-sync-core
             reconcile.rs · BLAKE3 · path/NFC · links · frontmatter · Persian normalization
        └─ fetch (Bearer token) → https://obsidian.njfamirm.ir  (hub HTTP API)
```

## Install manually

1. Ensure the hub server is reachable at `https://obsidian.njfamirm.ir` (or your own URL) and that it includes the CORS middleware (this repo's server does).
2. Create a device token on the server (`vault-sync admin device-add ...`) or use the deployment bootstrap token.
3. Copy these files into `<your vault>/.obsidian/plugins/vault-sync/`:
   - `main.js` (prebuilt, includes embedded WASM)
   - `manifest.json`
   - `styles.css`
4. In Obsidian: Settings → Community plugins → enable **Vault Sync** (restart/reload if needed).
5. Open Vault Sync settings:
   - **Server URL:** `https://obsidian.njfamirm.ir`
   - **Vault ID:** `main`
   - **Device token:** your per-device token (stored only in this vault's local `data.json`; never synced or logged)
   - **Device label:** e.g. `laptop` / `phone` (used in conflict copy names)
   - **Auto sync:** on
6. Click **Save & sync** (or run command **Vault Sync: Sync now**). Subsequent changes sync automatically after a short debounce; offline changes queue in the local outbox.

## Build & test

Requirements: Rust (stable) with `wasm32-unknown-unknown`, [`wasm-pack`](https://rustwasm.github.io/wasm-pack/) (e.g. `cargo install wasm-pack --locked`), and [Bun](https://bun.sh/) 1.5+.

```bash
cd plugin
bun install --frozen-lockfile

# Builds crates/vault-sync-wasm with wasm-pack (--target web), embeds the
# binary as base64 in src/wasm/wasm-bytes.gen.ts, then bundles main.js.
bun run build

bun run typecheck
bun test           # WASM wrapper, links/frontmatter, mock vault+hub sync tests, real local server smoke
```

`bun run build` needs the repo root Rust workspace (`crates/vault-sync-core`, `crates/vault-sync-wasm`). The generated `src/wasm/pkg/` and `src/wasm/wasm-bytes.gen.ts` are build artifacts (git-ignored); `main.js` is committed so the plugin can be installed without a toolchain.

## What it does (MVP)

- **Initial sync / manifest / blobs / ops:** connects with a Bearer token, fetches the server manifest, uploads new local blobs (HEAD before PUT, skipped when the server already has the hash), pushes ops with `base_rev`/`client_op_id`, downloads/verifies blobs (BLAKE3 via WASM), applies remote changes atomically (staged under `.vault-sync/tmp/` then renamed).
- **Watcher:** Obsidian vault events (`create`, `modify`, `delete`, `rename`) are debounced (900 ms) and trigger sync; own writes during apply are suppressed to avoid loops.
- **Offline outbox:** when the server is unreachable, local changes are queued as immutable ops with stashed blobs under `.vault-sync/outbox/<hash>` (via the WASM `reconcileOffline`); the next successful sync flushes them with stable `client_op_id`s in batches of at most 500 ops (`maxOpsPerBatch()` from WASM, matching the hub limit). Pull-only mode never enqueues.
- **Conflicts:** never silent overwrite. Concurrent edits keep the remote file at its path and save local bytes as `name (conflict <device> <UTC timestamp>).ext` (name computed by the shared core), then sync the copy as a new file. Remote deletions move the local file to `.trash/<timestamp>/...`.
- **Ignored locally (never synced):** `.vault-sync/`, `.trash/`, `.git/`, `.DS_Store`, this plugin's own data folder `.obsidian/plugins/vault-sync/` (contains the token), and device-local `.obsidian/workspace.json` / `.obsidian/workspace-mobile.json`. Shared config like `.obsidian/app.json` syncs normally.
- **Commands:** Sync now, Push local changes, Pull remote changes, plus ribbon icon. Settings: server URL, vault ID, token, device label, auto-sync, clear local sync state.
- **Platforms:** `isDesktopOnly: false`. Uses only Obsidian's cross-platform `Vault`/`DataAdapter` API and global `fetch`/WebAssembly (no Node `fs`/child processes); works in Electron and mobile WebViews.

## Privacy & security

- No telemetry, analytics, remote code, CDN, or auto-update. The WASM binary is embedded in `main.js` and initialized synchronously from bytes; the only network destination is the configured Server URL.
- The device token lives only in the vault's local plugin `data.json`; that folder is excluded from syncing. Tokens are sent only as `Authorization: Bearer` headers and are never logged or placed in URLs.
- All vault/API routes require Bearer auth on the server; CORS is open (`*`) only because auth is header-based (no cookies/ambient credentials).
- Conflict/outbox rules mirror the CLI because they execute the same Rust code; see `crates/vault-sync-core` and ADR-0005.

## MVP limits / next

- Each sync scans and hashes local files with WASM (no mtime/size cache yet).
- No rename op yet: renames sync as delete + create (local old path is trashed on other devices); `rewriteLinks`/`move` helpers are exported and ready for a future rename flow / Obsidian `fileManager.renameFile` integration.
- No UI for history/restore/conflict browsing (CLI/MCP have them); no selective sync, no background timer beyond startup/events, no realtime push/WebSocket (server has no SSE).
- Token is stored in plain `data.json` (same trust model as other local plugins); OS-level vault encryption is out of scope.
- Requires the server CORS change from this PR to be merged and deployed before real browser/WebView clients can call the hub.

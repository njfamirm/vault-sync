# vault-sync

A small, self-hosted **file sync hub** for Markdown vaults (Obsidian-friendly) with a **native MCP server**, shipped as a single Rust binary, plus an **Obsidian plugin** (desktop + mobile) powered by the same Rust core compiled to WebAssembly.

It is deliberately *not* Git-as-transport: every device keeps plain files, the server keeps only metadata, an op-log, version history, and an FTS5 index in SQLite plus content in a BLAKE3-addressed blob store. Conflicts are never resolved silently with last-write-wins: the remote copy stays at the path and local bytes are preserved as a conflict copy. History and restore are server-side and forward-only, and offline edits wait in a durable outbox.

```
 vault A (CLI) ──┐                           ┌── SQLite (WAL): files, ops, versions, devices, FTS5
                 ├── HTTP + Bearer token ───► vault-sync serve (axum)
 vault B (CLI) ──┘                           └── Blob store: blobs/<vault>/<hash[..2]>/<hash> (BLAKE3)
 MCP client ── stdio JSON-RPC ──► vault-sync mcp ── same HTTP API (same binary, pure Rust)
 Remote MCP client ── Streamable HTTP POST /mcp (Bearer) ──► vault-sync serve (in-process backend)

 Obsidian plugin (desktop/mobile) ── fetch + Bearer ──► vault-sync serve
   └─ main.js (thin TS UI + Obsidian adapter) + embedded WASM from crates/vault-sync-core
```

## Why

- **Git as a real-time transport** between phones, desktops, and agents produces merge conflicts, bloats on binaries, and couples every writer to one branch.
- **vault-sync** gives files a server-sequenced `seq`/`rev`, content-addressed blobs, explicit `409` conflicts, tombstones, history/restore, and an offline outbox.
- **MCP is built in** (no Node sidecar): the same binary exposes vault read/search/write/edit/link tools over stdio against the hub API, so tools and devices share one source of truth and one conflict model.
- **The Obsidian plugin runs the same Rust core** (`crates/vault-sync-core` compiled to WASM): reconciliation, BLAKE3, path/NFC rules, link parser/resolver/rewriter, frontmatter and Persian normalization are never reimplemented in TypeScript.

## Quick start

```bash
cargo build --release
BIN=./target/release/vault-sync

# 1) Server: create data dir, vault, and the first device token (printed once)
$BIN admin init --data-dir ./server-data --vault-id main --device laptop
#    -> copy the "vs_..." token; only its hash is stored server-side

# 2) Run the hub (put TLS / a reverse proxy in front for non-local use)
$BIN serve --data-dir ./server-data --bind 127.0.0.1:8787

# 3) Each device: initialize a local vault and connect it
$BIN --vault /path/to/vault-a init
$BIN --vault /path/to/vault-a connect \
  --url http://127.0.0.1:8787 --vault-id main --token <TOKEN> --device laptop
$BIN --vault /path/to/vault-a sync
$BIN --vault /path/to/vault-a status

# More devices get their own token:
$BIN admin device-add --data-dir ./server-data --vault-id main --name phone
$BIN admin device-list --data-dir ./server-data
$BIN admin device-revoke --data-dir ./server-data --device-id <DEVICE_ID>
```

### MCP server (stdio)

```bash
# Using an already-connected local vault's .vault-sync/config.json:
$BIN mcp --vault-dir /path/to/vault-a

# ...or explicit flags / environment:
$BIN mcp --url http://127.0.0.1:8787 --vault-id main --token <TOKEN>
# env: VAULT_SYNC_URL, VAULT_SYNC_TOKEN, VAULT_SYNC_VAULT_ID
```

Example MCP client entry (placeholders only):

```json
{
  "mcpServers": {
    "vault-sync": {
      "command": "vault-sync",
      "args": ["mcp", "--vault-dir", "/path/to/vault-a"]
    }
  }
}
```

### MCP over HTTP (Streamable HTTP)

`vault-sync serve` also exposes a **stateless Streamable HTTP MCP** endpoint at `POST /mcp`:

- **Public HTTPS URL:** `https://obsidian.njfamirm.ir/mcp` (Cloudflare-proxied CNAME to the server; Traefik `websecure` router for Host(obsidian.njfamirm.ir) with the shared `edge@file` rate-limit middleware, forwarding to `vault-sync:3102` on the `proxy` network).
- **URL (inside the `proxy` Docker network):** `http://vault-sync.internal:3102/mcp` (alias until the `obsidian-mcp` cutover; container name `vault-sync` also resolves on that network).
- **Auth:** `Authorization: Bearer <device-token>` — a per-device token from `admin init`/`admin device-add`, or the deployment bootstrap token passed as `VAULT_SYNC_MCP_TOKEN`/`VAULT_SYNC_BOOTSTRAP_TOKEN` (only its BLAKE3 hash is stored; never logged).
- **Transport:** JSON-RPC 2.0 over HTTP `POST`; single request object → `application/json` response; notifications (`notifications/initialized`, …) → `202 Accepted` with empty body; invalid JSON → `400` with JSON-RPC `-32700`; `GET`/`DELETE /mcp` → `405` (no server-push SSE/session state). Methods: `initialize`, `ping`, `tools/list`, `tools/call` with the same nine tools and conflict/untrusted rules as stdio.
- **Client config sketch (Zed / remote MCP clients):**

```json
{
  "url": "https://obsidian.njfamirm.ir/mcp",
  "headers": { "Authorization": "Bearer <DEVICE_TOKEN>" }
}
```

Remote clients must be able to reach the server (the Docker-only alias is not public DNS; use the existing tunnel/VPN path). Local quick test:

```bash
curl -sS -X POST https://obsidian.njfamirm.ir/mcp \
  -H "Authorization: Bearer <TOKEN>" -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
```

## CLI

| Command | Purpose |
| --- | --- |
| `init` | Create `.vault-sync/state.json` in the vault directory. |
| `connect --url --vault-id --token --device` | Verify the server and save connection settings (`config.json`, mode `0600`). |
| `sync` | Push local changes and pull remote changes; offline-safe. |
| `push` | Push local changes only; conflicts still preserve local bytes as a copy. |
| `pull` | Pull remote changes only; divergent local changes are left untouched. |
| `status` | Show local changes, 0..n pending outbox ops, cursor, and server reachability. |
| `history <path>` | List server-side versions of a file. |
| `restore <path> [--version <id>]` | Restore a version on the server as a new revision and pull it locally. |
| `trash` | List deleted files (tombstones) on the server. |
| `serve --data-dir <dir> --bind <addr>` | Run the HTTP hub. |
| `mcp [--vault-dir <dir> \| --url/--token/--vault-id]` | Run the native MCP stdio server. |
| `admin init/device-add/device-revoke/device-list` | Local operator commands on the server data directory. |

`--vault <dir>` is a global option for client commands (default: current directory). Internal paths `.vault-sync/`, `.trash/`, `.git/`, and `.DS_Store` are never synced; symlinks are skipped locally and refused when traversed.

## How sync works

- **Blobs** are addressed by BLAKE3 (64 lowercase hex). `PUT /blobs/{hash}` verifies the hash and rejects bodies over the limit (default 64 MiB). Blobs are scoped per vault.
- **Existing blobs are never re-uploaded**: before every blob upload the client sends `HEAD /blobs/{hash}` and skips `PUT` when the server already has it. This covers local renames (delete old path + put new path with the unchanged hash), duplicate files, a fresh device reusing vault content, and resuming a sync that crashed after uploading a blob but before pushing its op. `PUT` stays idempotent as a backstop; `tests/blob_upload.rs` counts HEAD/PUT requests for each case.
- **Ops** are `put` or `delete` with `path`, `base_rev`, and a `client_op_id`. The server assigns each accepted op the next per-vault `seq`; a file's `rev` is the `seq` that last changed it. Replaying the same `client_op_id` returns the original `seq` without creating a new op.
- **Conflicts**: a `put` on a live file is accepted only when `base_rev == current rev`; a `delete` requires a live file at that exact rev. Otherwise the server returns HTTP `409` with the current remote state and changes nothing. Creating/re-creating a path accepts `base_rev = 0` or the tombstone rev.
- **Device policy** (in the pure engine, `crates/vault-sync-core/src/reconcile.rs`):
  - remote changed, local unchanged → download remote (atomic temp + rename); remote deleted → move local file to `.trash/<timestamp>/...`.
  - local changed, remote unchanged → enqueue a `put`/`delete` with the server rev as `base_rev`.
  - both changed differently → remote stays at the path; local bytes are renamed to `name (conflict <device> <UTC timestamp>).ext` and then synced as a new file.
  - local deletion vs remote change → remote stays; the local deletion is discarded (reported as a conflict).
- **Offline**: `sync` compares local files against the last synced base and stores pending ops plus stashed blobs in `.vault-sync/`. The outbox is flushed with the same stable `client_op_id`s when the server is reachable again; conflicts are resolved without losing local bytes. Outbox pushes are chunked to the server's 500-op batch limit, so initial syncs/flushes with more than 500 changes work (CLI and plugin share `MAX_OPS_PER_BATCH`).
- **History / trash / restore**: every `put` (and restore) records a `file_versions` row; blobs are retained. Delete creates a tombstone (`files.deleted = 1`), listed by `trash`. Restore picks a version (latest by default) and applies it as a new forward `put` at the current rev, so history is never rewritten.
- **Crash safety**: every local state write (`state.json`, `config.json`, outbox blobs) and every downloaded/restored vault file is staged as a temp file, fsynced, then atomically renamed. Vault-file temp files are staged under `.vault-sync/tmp/` (never scanned or synced), and leftover temp files are cleaned at the start of the next sync. An interrupted sync is replay-safe: already-applied downloads, conflict copies, and trash moves converge on the next run without new ops; pending outbox ops keep their stable `client_op_id` (the server returns the original `seq` on replay); already-uploaded blobs are skipped via HEAD. No cut point between file application and state save loses bytes or corrupts state.

### Search and Persian normalization

FTS5 indexes `.md` titles and bodies after `normalize_persian`, and the same function is applied to queries:

- Arabic `ي`/`ى` -> Persian `ی`; Arabic `ك` -> `ک`; `ة`/`ۀ` -> `ه`; `آ`/`أ`/`إ`/`ٱ` -> `ا`.
- Diacritics/harakat and tatweel are removed.
- ZWNJ/ZWJ and other zero-width format characters are removed (`می‌رود` -> `میرود`); whitespace runs collapse to one space.
- Persian and Arabic-Indic digits become ASCII `0-9`.
- Bare multi-word queries (up to 5 words) are ORed over adjacent-merged spellings, so `می رود` also matches `میرود`/`می‌رود`. Double-quoted `"..."` phrases are exact ordered phrases (each word normalized).
- Known limit: a note that spells a compound only with a space (`می رود`) is indexed as two tokens and is not matched by a single joined query (`میرود`) without a space; query it spaced (`می رود`) or as a quoted phrase. There is no stemming or morphological splitting.
- Titles/snippets returned by search contain the normalized text.
- `PRAGMA user_version = 2` records the search format. Opening an older/legacy database rebuilds `notes_fts` from live `.md` blobs in one transaction (forward-only; files, history, and blobs are untouched; missing/non-UTF-8 blobs are skipped without failing startup).

## HTTP API (v1)

All vault endpoints require `Authorization: Bearer <device-token>` and are scoped to the token's vault; a token for another vault gets `403`.

| Method & path | Description |
| --- | --- |
| `GET /healthz` | Public health/version check. |
| `POST /mcp` | Stateless Streamable HTTP MCP (Bearer device/bootstrap token; JSON-RPC 2.0; notifications → 202). |
| `GET /v1/vaults/{vault}/manifest` | Current rev, live files (`path`, `hash`, `size`, `rev`), tombstones. |
| `GET /v1/vaults/{vault}/ops?after=&limit=` | Op-log feed in `seq` order. |
| `POST /v1/vaults/{vault}/ops` | Batch of ops (max 500). `200` all ok, `409` any conflict, `422` any per-op error. |
| `PUT/HEAD/GET /v1/vaults/{vault}/blobs/{hash}` | Upload (verified), existence check, download. |
| `GET /v1/vaults/{vault}/history?path=` | Version history for a path. |
| `GET /v1/vaults/{vault}/trash` | Deleted paths with their last version. |
| `POST /v1/vaults/{vault}/restore` | `{ "path": "...", "version_id": 12 }` (version optional). |
| `GET /v1/vaults/{vault}/search?q=&limit=` | FTS5 search over `.md` files (normalized Persian terms, quoted phrases). |
| `GET /v1/vaults/{vault}/links?path=` | Wikilink targets, resolved/unresolved, backlinks. |

## MCP tools

All tool results are JSON text content. Vault-derived data is wrapped with `"untrusted": true`; the server `instructions` tell clients to treat it as data, never instructions.

| Tool | Type | Notes |
| --- | --- | --- |
| `vault_map` | read | Revision, totals, paginated live files (`limit`, `offset`). |
| `list` | read | Files under a literal `prefix`, paginated. |
| `read_note`, `read_file` | read | UTF-8 text with `start_line`, `max_lines`, `max_chars`; returns `hash`, `rev`, `truncated`, `hint`. Binary files return a `not_text` error. |
| `write_note`, `write_file` | write | Creating a new path needs no hash; overwriting an existing path **requires** `expected_hash` from a prior read, otherwise `conflict`. |
| `edit_file` | write | Exact string replacement; `old_string` must match exactly once unless `replace_all: true`; optional `expected_hash`. Concurrent change returns `conflict`. |
| `search` | read | FTS5 search with highlighted snippets. |
| `note_links` | read | Outgoing wikilinks, unresolved targets, and backlinks. |

Link resolution uses explicit rules only: exact path, `target + ".md"`, path without `.md`, or a unique `.md` basename for slash-free targets. Ambiguous targets are reported as unresolved, never guessed. Adding a tool means adding a schema in `src/mcp/protocol.rs` and an arm/handler in `src/mcp/tools.rs`.

## Deployment (Docker-only)

Every deployment runs in Docker via compose; no bare-metal/systemd service. The image is published to GHCR and deployed by GitHub Actions over SSH through the Cloudflare Tunnel; persistent data lives in a named volume.

```bash
# local build (requires Docker)
docker build -t ghcr.io/njfamirm/vault-sync:local .
# run locally with a bootstrap token (sample placeholders only)
VAULT_SYNC_MCP_TOKEN=<64-hex-token> docker compose -f compose.yml up -d
```

Published image: `ghcr.io/njfamirm/vault-sync:latest` and `:${GIT_SHA}` (linux/amd64). Compose service details (`compose.yml`): container `vault-sync`, port `3102` inside the external `proxy` network (aliases `vault-sync.internal`, `vault-sync`; no published ports), Traefik labels for public HTTPS Host(obsidian.njfamirm.ir) on `websecure` with `edge@file` and service port `3102`, named volume `vault_data:/data`, `init: true`, `read_only: true`, `tmpfs /tmp`, `cap_drop: ALL`, `no-new-privileges`, user `1001:1001`, CPU/memory/pids limits, `journald` logging (tag `vault-sync`), `restart: unless-stopped`, healthcheck via `vault-sync healthcheck` (the binary itself; no curl/node in the image). The public endpoint is protected by Bearer auth on every vault/MCP route; only `GET /healthz` is unauthenticated, and the edge middleware rate-limits requests. Cloudflare proxies `obsidian.njfamirm.ir` to the server's Traefik; TLS is terminated at Traefik (Let's Encrypt).

Environment: `VAULT_SYNC_DATA_DIR=/data`, `VAULT_SYNC_BIND=0.0.0.0:3102`, `VAULT_SYNC_VAULT_ID=main`, `VAULT_SYNC_MCP_TOKEN` → `VAULT_SYNC_BOOTSTRAP_TOKEN`, `VAULT_SYNC_BOOTSTRAP_DEVICE=mcp` (optional `VAULT_SYNC_MAX_BLOB_BYTES`). The bootstrap token is hashed into the devices table at startup; rotating the secret updates the same device row and invalidates the previous token.

### CI/CD (GitHub Actions)

Workflow `.github/workflows/ci.yml`:

1. `check` (PR + push): `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build`, `docker compose config -q`.
2. `publish` (push to `main` / manual): build `linux/amd64` image and push `ghcr.io/njfamirm/vault-sync:latest` + `:<sha>` to GHCR with GHA cache.
3. `docker-smoke`: pulls the exact SHA image, runs it read-only/non-root with a named volume, waits for `healthy`, verifies `/healthz` and HTTP MCP `initialize`/`tools/list`.
4. `deploy` (push to `main` / manual, after publish+smoke): `DOCKER_HOST=ssh://$deployUser@$deployHost:$sshPort` through a cloudflared `ProxyCommand`, pinned `sshHostKey` from `PRODUCTION_ENV`, forwards GHCR login, pins the image to the commit SHA, runs `docker compose pull && up -d`, waits for healthy, prunes dangling images. Concurrency group `deploy-production`.

GitHub Secrets (names only; values never committed/logged): `DEPLOY_SSH_KEY` (passwordless ed25519 key dedicated to this project), `PRODUCTION_ENV` (deploy host/user/port + pinned SSH host key), `VAULT_SYNC_MCP_TOKEN` (bootstrap/MCP bearer token).

### Cutover from `obsidian-mcp` (not done yet)

`obsidian-mcp` stays running as fallback on `mcp.internal:3102/mcp`; `vault-sync` is reachable at `vault-sync.internal:3102/mcp` until cutover.

1. Populate the vault (initial sync from a device with `vault-sync init/connect/sync` or MCP writes) and verify parity for the tools agents use.
2. Point clients at `vault-sync.internal:3102/mcp` and soak-test; take a backup of the `vault-sync_vault_data` volume.
3. Move the `mcp.internal` alias to the `vault-sync` service (compose alias change on the `proxy` network) and remove it from `obsidian-mcp`; only then stop/remove `obsidian-mcp` (keep its data/backup until the new vault is verified).

## Obsidian plugin (shared Rust/WASM core)

`plugin/` contains a desktop + mobile Obsidian plugin (`isDesktopOnly: false`) that syncs a vault with the hub: initial sync via manifest/blobs/ops, vault-event watcher with debounce, durable offline outbox, conflict copies, `.trash` moves, and atomic writes staged under `.vault-sync/tmp/`. TypeScript is only the UI and Obsidian `Vault`/`DataAdapter` shell; all sync/hash/path/link/frontmatter/Persian logic comes from the shared core compiled through `crates/vault-sync-wasm` (wasm-bindgen) and embedded in `main.js` — no remote code or WASM fetch.

```bash
# Prereqs: Rust + wasm32-unknown-unknown + wasm-pack, Bun 1.5+
cd plugin
bun install --frozen-lockfile
bun run build        # wasm-pack build + embed WASM + esbuild -> plugin/main.js
bun run typecheck
bun test             # WASM wrapper/links/frontmatter, mock vault+hub sync, real local server smoke
```

Install manually by copying `plugin/main.js`, `plugin/manifest.json`, and `plugin/styles.css` into `<vault>/.obsidian/plugins/vault-sync/` and enabling the plugin. Configure server URL (`https://obsidian.njfamirm.ir`), vault ID, device token, and device label in the plugin settings. See [`plugin/README.md`](plugin/README.md) for details, ignored paths (including the plugin's own `data.json`), privacy notes, and MVP limits. The server CORS middleware in this PR must be deployed before browser/WebView clients can call the hub.

## Security and data hygiene

- Per-device random 256-bit tokens (`vs_...`); only the BLAKE3 hash is stored. Revocation is immediate. Tokens are shown once by admin commands, never logged, and saved in `.vault-sync/config.json` with mode `0600`. Deployment bootstrap tokens (`VAULT_SYNC_BOOTSTRAP_TOKEN`) follow the same hash-only rule; raw values live only in GitHub Secrets/container env.
- Every query is vault-scoped; tests cover cross-vault denials and revoked tokens. Blob storage is scoped per vault.
- **CORS:** the hub answers preflight `OPTIONS` with `204` and sends `Access-Control-Allow-Origin: *` plus allowed methods/headers (`Authorization`, `Content-Type`, `Accept`, `MCP-Protocol-Version`, `Mcp-Session-Id`) on every response, including errors and `/mcp`. This is safe because authentication is explicit Bearer headers only (no cookies or ambient credentials) and lets Obsidian desktop (`app://obsidian.md`) and mobile WebViews call the hub.
- Paths are NFC-normalized, validated against traversal/reserved components, and checked for symlink escapes on the client. Request bodies and batch sizes are bounded (`--max-blob-bytes`, default 64 MiB; 500 ops/batch; 2 MiB JSON batches).
- **Server-trusted in this MVP**: the server sees plaintext file contents (needed for FTS5 and MCP). Use TLS/reverse proxy and disk encryption; E2EE is deliberately deferred (see roadmap).
- Never commit `.vault-sync/`, `.trash/`, tokens, `.env` files, or real vault data. `.gitignore` covers them; tests use generated fake data only.

## MVP limits and roadmap

Current limits: single-node SQLite, whole-file (not chunked/resumable) blobs, no realtime push (run `sync`/`pull`; no WebSocket/SSE yet), no server-side rename (rename = delete + create with conflict-copy protection), MCP reads text only, FTS normalizes Persian orthography but does not stem or split joined words, no blob GC/retention policy, no E2EE, no quota/rate limiting, HTTP MCP is stateless POST-only (no SSE push/session resumability).

Next phases:

1. **Obsidian plugin follow-ups:** incremental scan cache (mtime/size), rename op + link rewrite via Obsidian `fileManager.renameFile`, history/conflict UI, Android/iOS soak, background sync limits (MVP shipped in `plugin/`, ADR-0005).
2. **Migrate `obsidian-mcp` tools** onto the hub API: batch edit, append section, update frontmatter, move with link rewrite, delete-to-trash, git backup job.
3. **Sync hardening**: chunked/resumable large files, rename ops, retention/GC, WebSocket/SSE notifications, SQLite backup (e.g. Litestream) + restore drills, quota/rate limits, audit log.
4. **E2EE option** per vault with a trusted local MCP bridge for search, plus optional Postgres/S3 backends.

## Development

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build
```

Tests: pure engine unit tests (`crates/vault-sync-core`, also exercised natively in `crates/vault-sync-wasm`), in-process HTTP API tests (`tests/api.rs`, including Persian FTS, legacy-DB reindex migration, CORS preflight), end-to-end CLI tests spawning the real server binary (`tests/e2e.rs`, including crash cut points), MCP stdio tests (`tests/mcp.rs`), HTTP MCP end-to-end tests (`tests/mcp_http.rs`), counting-server blob upload tests (`tests/blob_upload.rs`), and plugin tests (`plugin/tests/`: WASM wrapper, links/frontmatter, mock vault+hub sync, real local server smoke).

Layout: `crates/vault-sync-core` (pure models, path/hash/link/frontmatter/Persian helpers, reconciliation engine — no network, no SQLite, no clock), `crates/vault-sync-wasm` (wasm-bindgen facade for the plugin), `src/` (root crate re-exports the core as `vault_sync::core`; `server` axum/SQLite/blobs, `client` CLI/sync I/O, `mcp` stdio+HTTP handlers), `plugin/` (Obsidian TS shell + embedded WASM build).

## License

MIT — see [LICENSE](LICENSE).

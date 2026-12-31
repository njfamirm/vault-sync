# Handoff

## State

MVP phase 1 is implemented, verified locally (`fmt`, `clippy -D warnings`, `test`, `build`), and pushed to the public repository. No deployment was done.

`fix/review-hardening` was merged to `main` via PR #1 (merge commit `c74bb9e`). Deployment work is on branch `feat/docker-http-mcp-deploy`: native Streamable HTTP MCP (`POST /mcp`), Dockerfile/compose, CI/CD (publish + docker-smoke + SSH deploy), bootstrap env token, and server deployment to `vault-sync.internal:3102` (container `vault-sync`, volume `vault-sync_vault_data`) alongside the untouched `obsidian-mcp` fallback.

## What exists

- Server (axum): health, manifest, ops (seq/base_rev/idempotency/409), blobs (BLAKE3 verified, size limit, HEAD/GET/PUT), history, trash, restore, search (FTS5), links/backlinks; SQLite WAL + bundled FTS5; per-vault blob dir; bearer auth with hashed per-device tokens; 403 cross-vault; admin CLI for vault/device management.
- CLI: init, connect, sync, push, pull, status, history, restore, trash, serve, mcp, admin.
- Native MCP stdio server (Rust, newline-delimited JSON-RPC 2.0): initialize/ping/tools/list/tools/call; tools: vault_map, list, read_note, read_file, write_note, write_file, edit_file, search, note_links.
- Tests: core unit (reconcile modes/conflicts/path/time/links/search/Persian normalization), API integration (incl. Persian FTS + legacy raw-index reindex migration), CLI e2e (two-device conflict/trash/history/restore, symlink + reserved ignores, offline outbox, push/pull modes, crash replay idempotency, crash cut points between file apply and state save, tenant isolation, revocation), MCP stdio e2e, counting-server HEAD/PUT blob dedupe test (`tests/blob_upload.rs`).
- Review hardening (this branch): verified HEAD-before-PUT was already implemented and added request-counting tests + docs; moved vault-file atomic temp staging from target folders into `.vault-sync/tmp/` (fixes crash leftover being scanned/synced) with cut-point crash tests; added Persian FTS normalization + forward-only `user_version=2` reindex (ADR-0002, ADR-0003).

## Obsidian plugin / WASM workstream (`feat/obsidian-plugin-wasm`, PR pending, not merged)

- Extracted pure core to `crates/vault-sync-core` (root re-exports as `vault_sync::core`), added `crates/vault-sync-wasm` (wasm-bindgen facade) and `plugin/` (Obsidian TS thin shell + embedded WASM `main.js`, `manifest.json`, `styles.css`, `plugin/README.md`, ADR-0005).
- Core additions: frontmatter parse/set (explicit subset), markdown link parser/resolver, wikilink+markdown rewriter, serializable reconcile plans, shared `apply_op_success`.
- Plugin MVP: settings tab/status bar, sync/push/pull commands, vault-event debounce watcher, offline outbox, conflict copies, `.trash` moves, atomic writes under `.vault-sync/tmp`, plugin data dir/workspace files excluded, HEAD-before-PUT, no remote code/telemetry; desktop+mobile (`isDesktopOnly: false`).
- Server: CORS middleware (preflight 204 + `*` origin, Bearer-only auth) + API tests. **Not live on `https://obsidian.njfamirm.ir` until this PR merges and the deploy workflow runs**; the live server currently lacks CORS, so real Obsidian WebViews need that redeploy.
- Tests: `cargo test --workspace` (45 core + 3 wasm-native + root suites incl. 14 API/CORS), plugin `bun test` 16 tests (WASM wrapper, links/frontmatter, mock vault+hub sync/conflict/offline/crash cut points, real local server smoke using a fake token), `bun run typecheck`, `bun run build` (embedded WASM ~421 KB → main.js ~602 KB).
- Plugin MVP limits: full hash scan per sync (no mtime cache), rename = delete+create (no rename op; rewriter exported but not wired), no history/conflict UI, no realtime push, no background timer beyond startup/events.
- CI: `check` job now installs wasm target/wasm-pack + Bun and runs plugin typecheck/tests/build; Rust clippy/test are workspace-wide. Dockerfile copies `crates/`.

## Deployment status (branch `feat/docker-http-mcp-deploy`, merged)

- HTTP MCP: `POST /mcp` (stateless Streamable HTTP, Bearer device/bootstrap token; `VaultBackend` shared with stdio) + e2e tests (`tests/mcp_http.rs`), ADR-0004.
- Docker: multi-stage `Dockerfile` (debian slim runtime, uid 1001, `vault-sync healthcheck`), `compose.yml` (image `ghcr.io/njfamirm/vault-sync:${VAULT_SYNC_IMAGE_TAG:-latest}`, container `vault-sync`, `init`, read-only, cap_drop, tmpfs, limits, journald, volume `vault_data:/data`, external `proxy` aliases `vault-sync.internal`/`vault-sync`, port 3102, no published ports).
- CI/CD: `.github/workflows/ci.yml` jobs `check` → `publish` (GHCR latest+sha) → `docker-smoke` → `deploy` (SSH via cloudflared, pinned host key, compose pull/up, waits healthy).
- Public HTTPS: Traefik labels on compose (router `vaultsync`, rule Host(obsidian.njfamirm.ir), `websecure`, `edge@file`, service port 3102) behind Cloudflare-proxied CNAME `obsidian.njfamirm.ir -> uk.njfamirm.ir`; MCP URL `https://obsidian.njfamirm.ir/mcp`, health `https://obsidian.njfamirm.ir/healthz`. Internal alias `vault-sync.internal:3102` remains for `proxy`-network callers.
- GitHub Secrets set (names only): `DEPLOY_SSH_KEY` (new project ed25519 key; public key appended to server root `authorized_keys`), `PRODUCTION_ENV` (deploy coords + pinned sshHostKey reused from obsidian-mcp production env), `VAULT_SYNC_MCP_TOKEN`.
- Cutover still pending: data migration/initial sync, full obsidian-mcp tool parity, switch `mcp.internal` alias to vault-sync, soak test, then stop/remove obsidian-mcp. `obsidian-mcp` was not modified or stopped.

## Review items status (merged in PR #1)

1. Blob HEAD-before-PUT: already correct in CLI `push_outbox` and MCP `ensure_blob`; now locked by `tests/blob_upload.rs` and documented.
2. Atomic state + crash cut points: state/config/outbox were already temp+fsync+rename; vault-file temp staging moved to `.vault-sync/tmp/` and leftover cleanup added; cut-point tests added.
3. Persian FTS normalization: implemented in `src/core/text.rs` + `src/core/search.rs`, indexed/query normalized, legacy DB reindexed via `user_version=2`; README + ADR-0002 + API tests added.

## Deployment verification log (live as of 2026-12-30)

- PR #2 merged to `main` (`d08baf0ac4f51a931b3e77a1189e48a8ef52c238`); workflow run `52824974128` succeeded: check job `163519913850`, publish `163520683741`, docker-smoke `163522659739`, deploy `163522889248` (`https://github.com/njfamirm/vault-sync/actions/runs/52824974128`).
- Server: container `vault-sync` `Up (healthy)` running image `ghcr.io/njfamirm/vault-sync:d08baf0...`; `ReadonlyRootfs=true`, `User=1001:1001`, `CapDrop=[ALL]`, `SecurityOpt=[no-new-privileges:true]`, `Tmpfs=/tmp`, `Memory=512Mi`, `NanoCpus=0.5`, `PidsLimit=128`, `LogDriver=journald` tag `vault-sync`, `Init=true` (docker-init is PID 1), no published ports (`3102/tcp: null`), network `proxy` with aliases `vault-sync.internal` + `vault-sync`.
- Volume `vault-sync_vault_data` mounted at `/data` (rw), contains `vault.db`, `vault.db-wal`, `vault.db-shm`, `blobs/` owned by uid/gid 1001.
- HTTP checks via `proxy` network: `/healthz` 200; `POST /mcp` without token 401; with bootstrap Bearer token `initialize` returns `serverInfo.name=vault-sync` (protocol 2025-06-18) and `tools/list` returns all 9 tools; in-container `vault-sync healthcheck --url http://vault-sync.internal:3102/healthz` succeeds (alias DNS verified).
- Logs: only startup lines (`bootstrap device 'mcp' is active for vault 'main'`, `listening on http://0.0.0.0:3102`); no errors; bootstrap token does not appear in journald logs.
- `obsidian-mcp` untouched: `Up 3 days (healthy)`, `mcp.internal` alias still on it; no conflict with `vault-sync.internal`.
- GitHub Secrets set (names only): `DEPLOY_SSH_KEY` (project ed25519 key; public key in server root `authorized_keys`), `PRODUCTION_ENV`, `VAULT_SYNC_MCP_TOKEN`.
- Rollback: redeploy previous SHA tag (`VAULT_SYNC_IMAGE_TAG=<old-sha> docker compose up -d --pull always` over SSH) or `git revert`; data lives in `vault-sync_vault_data` volume.

### Final cutover remaining (not done)

1. Populate the production vault: initial sync from a device (`vault-sync init/connect/sync`) or decide the migration from the `obsidian-mcp` Git-backed vault; keep `obsidian-mcp` as fallback until verified.
2. Verify tool parity for every obsidian-mcp tool agents actually use (remote MCP currently exposes the 9 vault tools: vault_map, list, read_note, read_file, write_note, write_file, edit_file, search, note_links).
3. Point clients at `http://vault-sync.internal:3102/mcp` with the bearer token and soak-test; back up the `vault-sync_vault_data` volume before switching.
4. Move the `mcp.internal` alias from `obsidian-mcp` to `vault-sync` (compose alias change), then stop/remove `obsidian-mcp` only after the new path is verified; keep its data/backup until then.

## Next steps (phase 2+)

1. Obsidian plugin follow-ups: incremental scan cache, rename op + link rewrite via `fileManager.renameFile`, history/conflict UI, selective sync, Android/iOS soak + background limits; merge/deploy CORS PR before real WebView use.
2. Migrate the remaining `obsidian-mcp` tools to hub API tools: batch_edit, append_section, update_frontmatter, move_note (with link rewrite), delete_note (to trash), related_notes, git backup job.
3. Protocol: chunked/resumable blobs for large attachments, rename op, WebSocket/SSE change notifications, progress/events.
4. Operations: backup/restore drill (SQLite + blob snapshot / Litestream), retention & blob GC, quota/rate limit, audit metadata log, optional TLS termination docs.
5. Security: decide E2EE model (per-vault) vs server-trusted MCP; if E2EE, MCP must run on a trusted device/bridge with a local index.
6. Search: stemming/morphological splitting (optional), ranking tuning, links parser for Markdown links if needed.

## Open decisions

- E2EE vs server-side search/MCP (see ADR-0001; currently server-trusted).
- Conflict policy for device-local Obsidian files (`.obsidian/workspace*.json`) — plugin-side ignore lists or server-side filters.
- Rename semantics (dedicated op with link rewrite vs delete+create).

## Notes for agents

- Read `AGENTS.md` and `business-rules.md` before touching sync code; invariants there are test-locked.
- Do not introduce client-clock-based merge decisions or silent overwrites.


## Local real-vault copy test finding (`fix/outbox-batch-chunking`)

- Real vault copy (~598 files) initial sync against a local hub failed with `400 invalid_batch: at most 500 ops per batch` because CLI `push_outbox` sent all 598 outbox ops in one request. Root-cause fix in `fix/outbox-batch-chunking`: shared `core::model::MAX_OPS_PER_BATCH` (500) + chunked outbox push in CLI and plugin (plugin reads `maxOpsPerBatch` from WASM), batching results processed per chunk, unprocessed ops preserved on error/offline; 520-file regression tests in `tests/e2e.rs` and plugin `tests/sync.test.ts`. PR pending merge/deploy.

# Context

## What this is

`vault-sync` is a single-binary, self-hosted file sync hub for plain-file vaults (Obsidian-friendly) with a native MCP stdio server in the same binary. It replaces Git-as-real-time-transport with server-sequenced ops, content-addressed blobs, explicit conflict copies, version history/restore, tombstones, and an offline outbox.

The initial phase (MVP) is complete and tested: server, CLI client, native MCP, docs, CI.

## Architecture

```
crates/
  vault-sync-core/   pure: model, state, path (NFC + jail), hash (BLAKE3), time, text (Persian
                     normalization), search (FTS query builder), links (wikilink + markdown links,
                     rewrite), frontmatter, reconcile (Push/Pull/Both, offline, serializable Plan)
  vault-sync-wasm/   wasm-bindgen facade over core (hash/path/links/frontmatter/reconcile/state)
src/                 root crate re-exports core as `vault_sync::core`
  server/            api.rs (axum routes incl. /healthz, /mcp, CORS, auth, limits), db.rs (SQLite),
                     blobs.rs (per-vault content-addressed files), mcp.rs (InternalBackend),
                     mod.rs (serve, SIGTERM/SIGINT grace, bootstrap env provisioning)
  client/            http.rs (ureq API client), store.rs (state/config/outbox, scan, atomic writes),
                     sync.rs (outbox push, conflict resolution, reconcile loop), cli.rs (commands)
  mcp/               mod.rs (handler + stdio loop), backend.rs (VaultBackend + ApiClient),
                     protocol.rs (initialize, tool schemas), tools.rs (9 tool handlers)
plugin/              Obsidian plugin (TS thin UI + Obsidian adapter; embedded WASM core in main.js)
```

Storage layout on the server data dir: `vault.db` (SQLite WAL) and `blobs/<vault>/<hash[..2]>/<hash>`. Local vault metadata: `.vault-sync/config.json` (0600, token), `.vault-sync/state.json` (base state + outbox), `.vault-sync/outbox-blobs/<hash>`, `.vault-sync/tmp/` (staging for atomic vault-file writes). Device trash: `.trash/<UTC timestamp>[-n]/<path>`.

## Glossary

- **blob**: immutable file content addressed by BLAKE3 hex digest, scoped per vault.
- **op**: `put` or `delete` for a path with `base_rev` and `client_op_id`.
- **seq / rev**: server-assigned monotonic per-vault op counter; file `rev` = seq of last op touching it. Tombstones keep their rev.
- **base state**: last synced server representation per path (`Live{hash,size,rev}` or `Deleted{rev}`).
- **outbox**: persisted pending ops with stashed blobs; flushed in order, idempotent by `client_op_id`.
- **conflict copy**: `name (conflict <device> <YYYYMMDD-HHMMSS>).ext` with numeric suffix on collision.
- **tombstone**: `files` row with `deleted=1`; listed by trash; content remains in history.

## Status

- Server API, auth/revocation, per-vault blob store, FTS5 search (Persian-normalized, `user_version=2` with legacy reindex), links, history/trash/restore: done.
- CLI: init/connect/sync/push/pull/status/history/restore/trash/serve/healthcheck/mcp/admin: done. `serve` reads env defaults (`VAULT_SYNC_DATA_DIR`, `VAULT_SYNC_BIND`, `VAULT_SYNC_MAX_BLOB_BYTES`).
- Obsidian plugin MVP (`plugin/`): WASM-embedded `main.js` (embedded `crates/vault-sync-wasm`, no remote code), sync/push/pull commands, vault-event debounce watcher, durable offline outbox, conflict copies, `.trash`, atomic writes under `.vault-sync/tmp`, settings tab + status bar, desktop+mobile (`isDesktopOnly: false`). Server CORS middleware added for Obsidian desktop/mobile clients. Plugin docs: `plugin/README.md`; ADR-0005.
- MCP: vault_map, list, read_note, read_file, write_note, write_file, edit_file, search, note_links: done over both stdio and stateless Streamable HTTP (`POST /mcp`, Bearer device/bootstrap token, in-process backend).
- Deployment: `Dockerfile` (multi-stage, debian-slim, non-root 1001, healthcheck subcommand), `compose.yml` (read-only, cap_drop, tmpfs, limits, journald, named volume, external `proxy` network aliases `vault-sync.internal`/`vault-sync`, no published ports), GitHub Actions check → publish GHCR → docker-smoke → SSH deploy via cloudflared + pinned host key. Bootstrap token env support: `VAULT_SYNC_BOOTSTRAP_TOKEN`/`VAULT_SYNC_VAULT_ID`/`VAULT_SYNC_BOOTSTRAP_DEVICE` (hash stored only, rotation-safe). Live on the server as container `vault-sync` (healthy; public HTTPS `https://obsidian.njfamirm.ir/mcp` and `/healthz` via Traefik Host(obsidian.njfamirm.ir) + Cloudflare proxied CNAME; internal alias `vault-sync.internal:3102`) next to untouched `obsidian-mcp` (`mcp.internal`); cutover pending (see handoff).
- Client durability: HEAD-before-PUT blob reuse, atomic temp+fsync+rename state/config/outbox/vault writes, staging under `.vault-sync/tmp`, replay-safe crash cut points.
- Tests: 45 core unit + 3 wasm-native wrapper tests (`cargo test --workspace`), 14 API (incl. Persian FTS, legacy reindex, bootstrap lifecycle, CORS preflight), 4 CLI e2e (incl. crash cut points), 2 MCP stdio, 1 HTTP MCP e2e, 1 counting-server blob upload test; plugin: 16 Bun tests (WASM wrapper, links/frontmatter, mock vault+hub sync, real local server smoke).
- Not started: plugin follow-ups (incremental scan cache, rename op + link rewrite wiring, history/conflict UI, mobile soak), full obsidian-mcp tool parity/migration, final cutover (mcp.internal alias, stop/remove obsidian-mcp), E2EE, realtime, chunking, retention/GC, quota/rate limits.

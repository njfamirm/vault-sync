# Context

## What this is

`vault-sync` is a single-binary, self-hosted file sync hub for plain-file vaults (Obsidian-friendly) with a native MCP stdio server in the same binary. It replaces Git-as-real-time-transport with server-sequenced ops, content-addressed blobs, explicit conflict copies, version history/restore, tombstones, and an offline outbox.

The initial phase (MVP) is complete and tested: server, CLI client, native MCP, docs, CI.

## Architecture

```
src/
  core/      pure: model, state, path (NFC + jail), hash (BLAKE3), time, search (FTS query),
             links (wikilink parse/resolve), reconcile (SyncMode::Push/Pull/Both, offline reconcile)
  server/    api.rs (axum routes, auth extractor, limits), db.rs (SQLite schema + all SQL),
             blobs.rs (per-vault content-addressed files), mod.rs (serve)
  client/    http.rs (ureq API client), store.rs (state/config/outbox, scan, atomic writes),
             sync.rs (outbox push, conflict resolution, reconcile loop), cli.rs (commands)
  mcp/       mod.rs (stdio loop, options), protocol.rs (initialize, tool schemas),
             tools.rs (9 tool handlers)
```

Storage layout on the server data dir: `vault.db` (SQLite WAL) and `blobs/<vault>/<hash[..2]>/<hash>`. Local vault metadata: `.vault-sync/config.json` (0600, token), `.vault-sync/state.json` (base state + outbox), `.vault-sync/outbox-blobs/<hash>`. Device trash: `.trash/<UTC timestamp>[-n]/<path>`.

## Glossary

- **blob**: immutable file content addressed by BLAKE3 hex digest, scoped per vault.
- **op**: `put` or `delete` for a path with `base_rev` and `client_op_id`.
- **seq / rev**: server-assigned monotonic per-vault op counter; file `rev` = seq of last op touching it. Tombstones keep their rev.
- **base state**: last synced server representation per path (`Live{hash,size,rev}` or `Deleted{rev}`).
- **outbox**: persisted pending ops with stashed blobs; flushed in order, idempotent by `client_op_id`.
- **conflict copy**: `name (conflict <device> <YYYYMMDD-HHMMSS>).ext` with numeric suffix on collision.
- **tombstone**: `files` row with `deleted=1`; listed by trash; content remains in history.

## Status

- Server API, auth/revocation, per-vault blob store, FTS5 search, links, history/trash/restore: done.
- CLI: init/connect/sync/push/pull/status/history/restore/trash/serve/mcp/admin: done.
- MCP: vault_map, list, read_note, read_file, write_note, write_file, edit_file, search, note_links: done.
- Tests: 27 core unit, 10 API, 3 CLI e2e (including offline and crash replay), 2 MCP stdio.
- Not started: Obsidian plugin, full obsidian-mcp tool migration, E2EE, realtime, chunking, retention/GC, quota/rate limits.

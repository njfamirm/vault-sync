# Handoff

## State

MVP phase 1 is implemented, verified locally (`fmt`, `clippy -D warnings`, `test`, `build`), and pushed to the public repository. No deployment was done.

Working tree: review-hardening changes are on branch `fix/review-hardening` (PR open against `main`, not merged). CI workflow is in `.github/workflows/ci.yml` (fmt, clippy, test, build; no secrets).

## What exists

- Server (axum): health, manifest, ops (seq/base_rev/idempotency/409), blobs (BLAKE3 verified, size limit, HEAD/GET/PUT), history, trash, restore, search (FTS5), links/backlinks; SQLite WAL + bundled FTS5; per-vault blob dir; bearer auth with hashed per-device tokens; 403 cross-vault; admin CLI for vault/device management.
- CLI: init, connect, sync, push, pull, status, history, restore, trash, serve, mcp, admin.
- Native MCP stdio server (Rust, newline-delimited JSON-RPC 2.0): initialize/ping/tools/list/tools/call; tools: vault_map, list, read_note, read_file, write_note, write_file, edit_file, search, note_links.
- Tests: core unit (reconcile modes/conflicts/path/time/links/search/Persian normalization), API integration (incl. Persian FTS + legacy raw-index reindex migration), CLI e2e (two-device conflict/trash/history/restore, symlink + reserved ignores, offline outbox, push/pull modes, crash replay idempotency, crash cut points between file apply and state save, tenant isolation, revocation), MCP stdio e2e, counting-server HEAD/PUT blob dedupe test (`tests/blob_upload.rs`).
- Review hardening (this branch): verified HEAD-before-PUT was already implemented and added request-counting tests + docs; moved vault-file atomic temp staging from target folders into `.vault-sync/tmp/` (fixes crash leftover being scanned/synced) with cut-point crash tests; added Persian FTS normalization + forward-only `user_version=2` reindex (ADR-0002, ADR-0003).

## Review items status (branch `fix/review-hardening`)

1. Blob HEAD-before-PUT: already correct in CLI `push_outbox` and MCP `ensure_blob`; now locked by `tests/blob_upload.rs` and documented.
2. Atomic state + crash cut points: state/config/outbox were already temp+fsync+rename; vault-file temp staging moved to `.vault-sync/tmp/` and leftover cleanup added; cut-point tests added.
3. Persian FTS normalization: implemented in `src/core/text.rs` + `src/core/search.rs`, indexed/query normalized, legacy DB reindexed via `user_version=2`; README + ADR-0002 + API tests added.

## Next steps (phase 2+)

1. Obsidian plugin (desktop + mobile) on the same API: vault events + debounce, outbox persistence (IndexedDB), conflict/trash UI, selective device-local ignores, background sync constraints on Android.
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

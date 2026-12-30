# Learnings

- **Stash outbox blobs before local moves.** Planning a conflict involves reading blob bytes from the original path and then renaming that path to the conflict copy; the outbox object must be written before the rename or the pending op loses its content reference.
- **Fetch all downloads before mutating local disk.** The sync loop downloads remote blobs into memory first, then applies moves/downloads. An offline failure mid-download then leaves the working tree and state untouched instead of half-resolved conflicts.
- **Tombstone rev must be remembered.** A fresh `put` over a deleted path conflicts if `base_rev` is a stale live rev, so manifest includes tombstones and client base state keeps `Deleted{rev}`. `base_rev == 0` is accepted for absent/tombstoned paths to support fresh clients.
- **Outbox ops are immutable.** Retrying the same `client_op_id` after a crash relies on the server returning the original `seq`; never edit a pending op in place — let reconcile create a follow-up op for newer local content.
- **Deleted-on-both-sides is a valid convergence.** With base live and both local/remote absent, only the tombstone state is recorded (no ops, no conflict).
- **AXUM body limits**: route-level `DefaultBodyLimit::max` overrides the router default; test oversized uploads expecting 413.
- **Rust edition 2024 let-chains** are accepted by clippy's `collapsible_if` on this toolchain; prefer `if let ... && condition`.
- **Windows/macOS naming**: scan normalizes logical paths to NFC while symlink metadata is checked per component; skip symlinks instead of following them.

- **Never stage vault-file temps inside user-visible folders.** A crash between temp write and rename left `.vault-sync-tmp-*` next to the target, and `scan_local` then synced the garbage file. Stage under ignored `.vault-sync/tmp/` (same filesystem for atomic rename) and clean leftovers on sync start.
- **Cut-point safety comes from convergent reconciliation, not per-file state saves.** Downloads/moves applied with an old state converge on the next sync (equal hashes, both-absent tombstone), outbox ops are immutable and idempotent by `client_op_id`, and blobs are skipped via HEAD. Lock it with tests that restore stale state snapshots and with a request-counting server.
- **Test HTTP request counts with an in-process counting layer.** Wrapping the real axum router with `middleware::from_fn_with_state` counts HEAD/PUT per blob hash without a mock HTTP client; drive blocking `run_sync`/MCP handlers through `spawn_blocking`.
- **FTS index format changes need a versioned rebuild.** `PRAGMA user_version` (0/legacy -> 2) plus a transactional rebuild from live blobs on `Database::open` fixes old raw-indexed rows without touching files/history; missing blobs are skipped so migration cannot brick startup.
- **Persian search normalization is two-sided.** Apply the same letter/ZWNJ/diacritic/digit/whitespace folding at index and query time; add query-side OR-merged spellings for spaced queries so `می رود` matches `میرود`/`می‌رود`. ZWNJ removal joins; indexing both joined and spaced copies was rejected (index bloat, cross-copy phrase artifacts).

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

- **Stateless Streamable HTTP MCP is simple and robust for request/response agents:** answer requests with `application/json`, notifications with HTTP 202 and an empty body, malformed JSON with 400 + JSON-RPC `-32700`, and expose no GET SSE stream (405). Do not cache sessions or per-client MCP state.
- **Share MCP tools through a backend trait, not self-HTTP.** An in-process backend over the same `Database`/`BlobStore` guarantees HTTP MCP and stdio apply identical validation/conflict/untrusted rules without a loopback HTTP call or token re-parsing.
- **Bootstrap env tokens must be hash-only and rotation-aware.** Look up by token hash first (reuse if same vault, fail if other vault), then rotate the named bootstrap device by name; never un-revoke a device just because the same revoked token is still configured.
- **Docker healthchecks can use the binary itself** (`vault-sync healthcheck`) to keep runtime images slim (no curl/node). Handle SIGTERM for graceful shutdown alongside Ctrl-C.
- **Cloudflared SSH tunnels can time out transiently** ("banner exchange"); retry the connection before treating it as an auth/key failure. Keep host key verification pinned via `PRODUCTION_ENV.sshHostKey`.

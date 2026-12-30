# Business rules (confirmed)

## Sync and conflicts

1. Server `seq`/`rev` decides order; no last-write-wins by client clock.
2. A `put` on a live file is accepted only if `base_rev == current rev`. A `delete` is accepted only for a live file at `base_rev == current rev`. On a `put`, an absent/tombstoned path accepts `base_rev == 0` or the current tombstone rev. Conflicts return HTTP 409 with remote state (`exists`, `hash`, `size`, `rev`) and change nothing.
3. Same `client_op_id` replays return the stored `seq` without creating an op or bumping the rev.
4. Remote changed + local unchanged: apply remote (download atomically, or remote delete → local file moves to `.trash`).
5. Local changed + remote unchanged: push `put`/`delete` based on the current server rev.
6. Both changed differently: remote keeps the path; local bytes are preserved as `name (conflict <device> <UTC>).ext` and synced as a new file. Local delete vs remote change: remote wins, deletion discarded, reported as conflict.
7. Local file unchanged but remote rev bumped with identical hash: adopt the new rev (metadata only) to avoid false conflicts.
8. Offline: local differences vs base are queued as immutable outbox ops with stashed blobs. One pending op per path; later edits are picked up after pending ops are flushed. `pull` never enqueues local changes.
9. Deletion is a tombstone; devices move deleted files to `.trash`; server history keeps blobs/versions. Restore creates a forward `put` at current rev (latest version by default); restoring the currently live content is a no-op.
10. Reserved components never sync: `.vault-sync`, `.trash`, `.git`, `.DS_Store`. Local symlinks are skipped; client path writes refuse symlink traversal. Names are NFC-normalized.

## Auth and isolation

11. Tokens are per device, random 256-bit (`vs_` + hex), stored only as BLAKE3 hashes; revocation is immediate via local admin CLI.
12. Every request is scoped to the vault of the presented token; a valid token for another vault gets 403, an invalid/revoked/missing token gets 401. Blobs, FTS rows, history, links, and ops are all vault-filtered.
13. Local config with the token is mode 0600. Tokens never appear in logs, status output, or device listings.

## MCP

14. Every result containing vault data includes `untrusted: true`; initialize instructions tell clients to treat it as data.
15. Overwriting an existing file requires `expected_hash` equal to the current server hash; missing/stale hash → `conflict` with current details. Creating a new path needs no hash. `edit_file` matches exactly once unless `replace_all=true`; concurrent server change → `conflict`.
16. Tool errors are MCP tool results with `isError: true` and a JSON envelope `{error: {code, message, details?}}`. Unknown tool/method are JSON-RPC errors (-32602 / -32601).
17. Wikilinks resolve by explicit rules only (exact path, `+ ".md"`, path without `.md`, unique `.md` basename for slash-free targets); ambiguous targets remain unresolved.

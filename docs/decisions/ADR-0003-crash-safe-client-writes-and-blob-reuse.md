# ADR-0003: Crash-safe client writes, replay convergence, and blob reuse

- Status: accepted
- Date: 2026-12-30

## Context

Review raised two durability/deduplication questions:

1. Does the client avoid re-uploading blobs that already exist on the server (renames, duplicate content, fresh devices, resume)?
2. Are local state updates crash-safe, and what happens at cut points between applying vault files and persisting `state.json` or between blob uploads?

Audit result: `atomic_write` (temp file + fsync + rename + best-effort dir fsync) already backed `state.json`, `config.json`, outbox blob staging, and server blob writes; the sync loop already staged blobs before local moves, fetched downloads before mutating disk, and relied on server replay idempotency. Both the CLI push loop and MCP `ensure_blob` already performed `HEAD /blobs/{hash}` before `PUT`.

One real gap existed: `write_local_atomic` staged the temp file next to the destination inside the user-visible vault folder (`.vault-sync-tmp-*`). A crash mid-write could leave that file behind, and the next `scan_local` would treat it as a normal file, sync it, and never clean it. The dedupe behavior also had no request-counting regression test.

## Decision

1. **Vault-file staging moves to `.vault-sync/tmp/`.** Temp files are written + fsynced there and atomically renamed to the destination (same filesystem). The directory is inside ignored metadata, so `scan_local` can never see a partial or leftover temp; `cleanup_tmp_dir` removes leftovers at the start of each sync. A cross-filesystem rename (nested mount) fails explicitly instead of falling back to a non-atomic write.
2. **Keep one state save per sync round** (after per-file atomic writes), not per-file state persistence. This is safe because every cut point is replay-convergent from the previous state:
   - download written, state old: local hash equals remote hash -> reconcile converges state, no op;
   - conflict copy renamed + remote written/uploaded, state old: original path converges on equal hashes, conflict copy converges as a new/equal file without a duplicate;
   - remote delete moved to `.trash`, state old: both sides absent -> tombstone state is recorded, no further move;
   - push applied on server, state old: outbox replays the same `client_op_id` and the server returns the original `seq`;
   - blob uploaded, op not pushed: next sync HEADs the blob and skips `PUT`.
   Persisting state per file would add writes without removing the rename-to-save window, so the simpler invariant is kept.
3. **Keep `HEAD` before `PUT`** in both the CLI outbox uploader and MCP blob helper; server `PUT` remains idempotent as a backstop.
4. Tests lock the behavior: `tests/e2e.rs::crash_cut_points_between_file_apply_and_state_save_converge_without_loss` restores stale state snapshots after remote download (partial and full), conflict resolution, trash move, and resumes a partial upload; `tests/blob_upload.rs` wraps the real router in counting middleware and asserts exact HEAD/PUT counts for rename, duplicate content, fresh device reuse, MCP write/edit dedupe, and partial-upload resume.

## Consequences

- Crash leftovers are confined to `.vault-sync/tmp` and cleaned on next sync; no temp file ever enters the synced namespace.
- Single-writer per local vault remains assumed (concurrent sync processes on one vault are unsupported), and nested separate mounts inside a vault are rejected with an explicit error on write.
- Extra manual blob uploads outside the client still waste bandwidth but cannot corrupt state.

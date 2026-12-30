# Learnings

- **Stash outbox blobs before local moves.** Planning a conflict involves reading blob bytes from the original path and then renaming that path to the conflict copy; the outbox object must be written before the rename or the pending op loses its content reference.
- **Fetch all downloads before mutating local disk.** The sync loop downloads remote blobs into memory first, then applies moves/downloads. An offline failure mid-download then leaves the working tree and state untouched instead of half-resolved conflicts.
- **Tombstone rev must be remembered.** A fresh `put` over a deleted path conflicts if `base_rev` is a stale live rev, so manifest includes tombstones and client base state keeps `Deleted{rev}`. `base_rev == 0` is accepted for absent/tombstoned paths to support fresh clients.
- **Outbox ops are immutable.** Retrying the same `client_op_id` after a crash relies on the server returning the original `seq`; never edit a pending op in place — let reconcile create a follow-up op for newer local content.
- **Deleted-on-both-sides is a valid convergence.** With base live and both local/remote absent, only the tombstone state is recorded (no ops, no conflict).
- **AXUM body limits**: route-level `DefaultBodyLimit::max` overrides the router default; test oversized uploads expecting 413.
- **Rust edition 2024 let-chains** are accepted by clippy's `collapsible_if` on this toolchain; prefer `if let ... && condition`.
- **Windows/macOS naming**: scan normalizes logical paths to NFC while symlink metadata is checked per component; skip symlinks instead of following them.

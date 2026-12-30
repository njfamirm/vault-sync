# ADR-0001: File sync model — server-sequenced ops, content-addressed blobs, conflict copies

- Status: accepted
- Date: 2026-12-30

## Context

The project needs to sync plain Markdown/attachment vaults across devices without Git-as-transport, with safe handling of concurrent edits/deletes, history/restore, and a native MCP server in the same single Rust binary. Prior research (`ideas/obsidian-sync.md` in the agents repo) concluded that snapshot/LWW sync loses data and that CRDTs do not fit Obsidian's file-centric model for an MVP. Implementation is clean-room Rust; no GPL/AGPL code is copied.

## Decision

1. **Canonical unit is the file**, stored as an immutable BLAKE3-addressed blob per vault; SQLite stores only metadata, op-log, versions, devices, and the FTS5 index.
2. **Ordering**: the server assigns a monotonic per-vault `seq`; each file's `rev` is the `seq` of the last op touching it. Clients never use clocks to decide winners.
3. **Writes are ops** (`put`/`delete`) carrying `base_rev` and `client_op_id`. Apply only at the exact base revision; otherwise return HTTP 409 with remote state and change nothing. Replays are idempotent.
4. **Conflicts preserve both sides**: remote content stays at the path; local changed bytes become a conflict-copy file that is synced normally. If the remote deleted while local changed, local bytes move to a conflict copy. If local deleted while remote changed, the remote wins and the deletion is reported.
5. **History is forward-only**: puts and restores record versions; deletes create tombstones; restoring creates a new put at the current rev. Devices move remotely deleted files to `.trash`.
6. **Offline-first client**: base state + immutable outbox with content-addressed stashed blobs; local writes are atomic (temp file + fsync + rename) and state saves are atomic.
7. **MVP is server-trusted** (no E2EE): required for server-side FTS5 and a native MCP server that can read/search/edit directly. E2EE would require a trusted local MCP bridge and is deferred.
8. **MCP is native Rust over stdio** inside the same binary and talks to the hub HTTP API with the same auth/conflict rules. All vault-derived output is marked `untrusted: true`.

## Rejected alternatives

- **Full snapshot + LWW** (prior taskdrop style): loses data on concurrent text edits, uploads whole vault on each change, no real history.
- **CRDT (Yjs/Automerge/Loro)**: Obsidian saves files, not CRDT docs; binding, attachment sync, rename/delete, MCP writes, and encryption all add complexity outside MVP scope.
- **Git as transport**: merge conflicts, binary bloat, mobile crashes, latency, and coupling to clone state.
- **Overwrite-on-conflict with server-side merge**: silent data loss risk and non-deterministic multi-writer behavior without a merge engine.

## Consequences

- Client sync is a three-way reconciliation (local, base state, manifest) with explicit conflict copies; tests lock every case.
- Large files are whole-blob uploads for now (chunking/resumable is a follow-up).
- Server sees plaintext: deployment needs TLS + disk protection; E2EE remains an open decision.

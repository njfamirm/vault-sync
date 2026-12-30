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

## Blob transfer and crash safety

18. Clients always `HEAD /blobs/{hash}` before `PUT`; existing blobs (renames, duplicate files, fresh devices, partial-upload resume, MCP duplicate content) are not re-uploaded. Server `PUT` remains idempotent.
19. Local state (`state.json`, `config.json`, outbox blobs) and vault files are written with temp file + fsync + rename. Vault-file temp staging lives in `.vault-sync/tmp/` (never scanned/synced) and leftovers are cleaned at the start of sync.
20. State is saved once per sync round after atomic file applies; crash cut points between file apply and state save, or between blob uploads and op push, must be replay-safe via reconcile convergence, stable `client_op_id` idempotency, and HEAD-before-PUT. No cut point may lose vault bytes or corrupt state.

## Search normalization

21. `normalize_persian` is applied identically at index time and query time: Arabic/Persian letter folding (`ي/ى/ی`, `ك/ک`, `ة/ۀ/ه`, `آ/أ/إ/ٱ/ا`), diacritics/tatweel removal, ZWNJ/ZWJ/zero-width removal (joining), digit folding to ASCII, whitespace collapse.
22. Bare multi-word queries (up to 5 words) OR adjacent-merged spellings so spaced and joined spellings match; quoted phrases are exact ordered phrases. A spaced-only compound note is not matched by a single joined query (documented limit). FTS format is `PRAGMA user_version = 2`; older DBs are reindexed from live `.md` blobs inside one transaction on open, skipping missing/non-UTF-8 blobs.

## HTTP MCP and deployment

23. `POST /mcp` is stateless Streamable HTTP MCP using the same handler/tools as stdio via `VaultBackend`: JSON-RPC 2.0 single object, `application/json` response, notifications → HTTP 202 empty body, invalid JSON → 400 with `-32700`, `GET`/`DELETE` → 405. Bearer auth uses per-device tokens (vault resolved from token; no vault id in URL) or the deployment bootstrap device.
24. Deployment bootstrap token: `VAULT_SYNC_BOOTSTRAP_TOKEN` (32-256 non-whitespace chars) + `VAULT_SYNC_VAULT_ID` (default `main`) + `VAULT_SYNC_BOOTSTRAP_DEVICE` (default `bootstrap`). Only BLAKE3 hash stored; raw never logged/stored. Same token idempotent; new token rotates the named device row (old token invalid); a revoked token stays revoked when re-run with the same value; token bound to another vault is rejected.
25. Deployment is Docker-only: image `ghcr.io/njfamirm/vault-sync` (latest + commit sha, linux/amd64), compose container `vault-sync`, internal port 3102 on external `proxy` network with temporary alias `vault-sync.internal` (mcp.internal stays on obsidian-mcp until cutover), named volume `vault_data:/data`, read-only rootfs, tmpfs /tmp, cap_drop ALL, no-new-privileges, user 1001:1001, limits, journald tag `vault-sync`, healthcheck via `vault-sync healthcheck`. No published ports, no secrets in image.
26. CI/CD in GitHub Actions: check → publish GHCR → docker-smoke → deploy via `DOCKER_HOST=ssh://...` with cloudflared ProxyCommand and pinned host key from `PRODUCTION_ENV`; secrets `DEPLOY_SSH_KEY`, `PRODUCTION_ENV`, `VAULT_SYNC_MCP_TOKEN`; deploy job pinned to commit SHA image tag and waits for healthy. `obsidian-mcp` must not be stopped/removed before cutover.

## Shared WASM core and Obsidian plugin

27. The Obsidian plugin must execute the shared Rust core (`crates/vault-sync-core` via `crates/vault-sync-wasm` embedded in `main.js`) for reconcile/conflict naming, BLAKE3, path/NFC validation, link parse/resolve/rewrite, frontmatter, Persian normalization and accepted-op state transitions. No such logic may be reimplemented in TypeScript.
28. Plugin WASM is embedded in `main.js` and initialized synchronously from bytes; no remote code or WASM fetch, no telemetry. The only network destination is the configured server URL with `Authorization: Bearer` (token never logged or put in URLs).
29. Plugin sync state (base files, outbox, cursor) and token live in local plugin data (`data.json`); the plugin's own folder `.obsidian/plugins/vault-sync/` is excluded from scanning. Also excluded: `.vault-sync/`, `.trash/`, `.git/`, `.DS_Store`, `.obsidian/workspace.json`, `.obsidian/workspace-mobile.json`; `.obsidian/app.json` syncs normally.
30. Plugin sync mirrors CLI semantics: HEAD-before-PUT, outbox ops immutable with unique `client_op_id`, push conflicts dropped and resolved by the next WASM reconcile round (conflict copy), atomic writes staged under `.vault-sync/tmp/`, remote delete → `.trash/<timestamp>[-n]/...`, push conflicts/offline never silent-overwrite. Pull-only mode never enqueues.
31. Server sends permissive CORS (`Access-Control-Allow-Origin: *`, preflight `204`, methods GET/POST/PUT/HEAD/DELETE/OPTIONS, headers incl. `Authorization`, `Content-Type`, `MCP-Protocol-Version`) on all responses; safe because authentication is Bearer-header-only with no cookies/ambient credentials.

## Batch limits

32. The hub accepts at most `MAX_OPS_PER_BATCH = 500` ops per `POST /ops`. Clients (CLI `push_outbox` and plugin `pushOutbox`) must chunk outbox pushes to that limit, processing each batch's results (ok/conflict/error) and keeping unprocessed ops on failure. `maxOpsPerBatch` is exported from WASM so the plugin uses the same constant.

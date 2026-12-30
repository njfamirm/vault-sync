# vault-sync — agent guide

Single Rust binary: file sync hub (axum + SQLite WAL/FTS5 + BLAKE3 blob store), CLI client, and native MCP stdio server.

## Commands

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
```

## Architecture boundaries

- `src/core/`: pure logic (models, path/hash/link/search helpers, reconciliation engine). No network, no SQLite, no wall clock; time/device labels arrive via `ReconcileCtx`. Keep it unit-tested.
- `src/server/`: axum API, `db.rs` (all SQL lives here; transactions via `BEGIN IMMEDIATE`), `blobs.rs` (per-vault content-addressed files). Validate at the API boundary.
- `src/client/`: HTTP client (`http.rs`), local state/outbox/atomic writes/scan (`store.rs`), sync orchestration (`sync.rs`), CLI (`cli.rs`).
- `src/mcp/`: JSON-RPC/MCP protocol (`protocol.rs`), tool schemas, tool handlers (`tools.rs`), `VaultBackend` (`backend.rs`). Stdio MCP uses `ApiClient`; the hub's stateless Streamable HTTP `POST /mcp` uses `server/mcp.rs::InternalBackend` over the same DB/blob store. Both share one handler and the nine tools.

## Invariants (do not break)

- No silent overwrite: ops carry `base_rev`; stale rev → 409/conflict with remote state. Device conflicts preserve local bytes as a conflict copy; remote keeps the path.
- Server `seq`/`rev` is authoritative; never use client clocks to decide winners.
- Idempotency: `client_op_id` is unique per vault; replays return the original `seq` without a new op.
- Offline outbox ops are immutable once created; outbox blobs live in `.vault-sync/outbox-blobs/<hash>` and are uploaded before ops.
- Atomic local writes: temp file + fsync + rename; `state.json`/`config.json`/outbox blobs stage in their metadata dir, vault files stage in `.vault-sync/tmp/` (never scanned/synced). Crash cut points must stay replay-convergent (see ADR-0003). Paths are NFC, validated, symlink-checked; reserved components (`.vault-sync`, `.trash`, `.git`, `.DS_Store`) never sync.
- Blob uploads always `HEAD /blobs/{hash}` before `PUT`; existing blobs are never re-uploaded (rename/duplicate/fresh device/resume/MCP).
- Search: `normalize_persian` is applied at index time and query time; FTS format is `PRAGMA user_version = 2` (forward-only reindex from live `.md` blobs on open, ADR-0002).
- Tenant isolation: every DB query is filtered by the token's vault; cross-vault access is 403. Only token hashes are stored.
- Every MCP tool result containing vault data carries `untrusted: true`; writes require `expected_hash` to overwrite.
- No secrets, tokens, PII, or real vault data in code, tests, docs, or commits. Tests use generated data only.

## Deployment and HTTP MCP invariants

- **Docker-only**: deploy and run only via Docker compose (`Dockerfile`, `compose.yml`), never bare-metal/systemd/PM2. Image `ghcr.io/njfamirm/vault-sync:latest`/`:sha`; named volume `vault_data:/data`; external `proxy` network; container port 3102; read-only rootfs, cap_drop ALL, non-root 1001, tmpfs /tmp, limits, journald, healthcheck via `vault-sync healthcheck` (no curl/node in image).
- **CI/CD**: GitHub Actions only; secrets in GitHub Secrets (`DEPLOY_SSH_KEY`, `PRODUCTION_ENV`, `VAULT_SYNC_MCP_TOKEN`); publish to GHCR with `GITHUB_TOKEN`; deploy over SSH (`DOCKER_HOST=ssh://...` via cloudflared ProxyCommand + pinned host key); never commit/print secrets or private keys.
- **HTTP MCP `/mcp`**: stateless Streamable HTTP; JSON-RPC single object; JSON response; notifications → 202 empty; GET/DELETE → 405; Bearer device/bootstrap token; in-process backend must keep the same validation/conflict rules as the API. Stdio stays supported.
- **Bootstrap token**: `VAULT_SYNC_BOOTSTRAP_TOKEN`/`VAULT_SYNC_VAULT_ID`/`VAULT_SYNC_BOOTSTRAP_DEVICE` at server startup; only hash stored; rotation reuses the named device and invalidates the old hash; same revoked token stays revoked; cross-vault reuse rejected.
- **Public HTTPS**: Traefik labels on the compose service route Host(obsidian.njfamirm.ir) on `websecure` with `edge@file` to port 3102 (Cloudflare-proxied CNAME to the UK server). Never expose `/mcp`, `/v1/...` without Bearer auth; only `GET /healthz` is public; admin commands stay local CLI.
- **Cutover**: `obsidian-mcp` keeps `mcp.internal` and stays running until deliberate cutover; `vault-sync` also uses `vault-sync.internal` on the `proxy` network and `https://obsidian.njfamirm.ir`. Do not modify/stop `obsidian-mcp` during deployment of vault-sync.

## Docs

Start at `docs/index.md` → `docs/context.md` → `docs/business-rules.md` → `docs/handoff.md`. Durable decisions live in `docs/decisions/`.

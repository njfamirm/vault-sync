# ADR-0004: Native Streamable HTTP MCP and Docker-only deployment

- Status: accepted
- Date: 2026-12-30

## Context

The MCP server was stdio-only (`vault-sync mcp`). Remote MCP clients (Zed and other agents) need an HTTP MCP endpoint, and the user rule is now **100% Docker** deployment: no bare-metal/systemd/PM2 services, CI/CD in GitHub Actions with secrets in GitHub Secrets, GHCR images, per-project passwordless ed25519 deploy key, and persistent data in volumes.

The target server is the same host that currently runs `obsidian-mcp` (`mcp.internal:3102/mcp` on the shared external `proxy` Docker network). `obsidian-mcp` must keep running as fallback until a deliberate cutover.

## Decision

### MCP over HTTP (Streamable HTTP)

- Add `POST /mcp` on the existing axum server: stateless Streamable HTTP MCP. Requests are single JSON-RPC 2.0 objects; responses are `application/json`; notifications (no `id` or `notifications/*`) return HTTP `202` with an empty body; malformed JSON returns HTTP `400` with JSON-RPC `-32700`; `GET`/`DELETE /mcp` return `405` with a JSON error because no server-initiated SSE stream or session is offered. Body limit is `max_blob_bytes + 1 MiB` so large note writes still fit.
- Reuse the exact stdio MCP handler, protocol/schema definitions, and nine tools through a small `VaultBackend` trait:
  - stdio MCP → `ApiClient` (HTTP to the hub API);
  - hub `/mcp` → `InternalBackend` over the same `Database`/`BlobStore`, applying identical validation, conflict and hash rules in-process (no self-HTTP loop, no token re-parsing).
- Auth is the existing per-device bearer token (`Authorization: Bearer ...`), resolved without a vault id in the URL (`Database::authenticate_any`). `/mcp` is therefore scoped to the token's single vault, with the same revocation semantics and 401/403 behavior.
- Deployment bootstrap token: optional env `VAULT_SYNC_BOOTSTRAP_TOKEN` (32–256 non-whitespace chars), `VAULT_SYNC_VAULT_ID` (default `main`), `VAULT_SYNC_BOOTSTRAP_DEVICE` (default `bootstrap`). At startup the server creates the vault if missing and upserts the named device with the BLAKE3 hash of the token (raw token never stored or logged). Re-running with the same token is idempotent; rotating to a new token updates the same device row and invalidates the old token; a token already bound to another vault is rejected; re-running with a revoked token does not un-revoke it. Compose maps `VAULT_SYNC_MCP_TOKEN` (GitHub secret) into `VAULT_SYNC_BOOTSTRAP_TOKEN`.
- Temporary network alias is `vault-sync.internal` (port `3102`, container `vault-sync`) on the external `proxy` network. `mcp.internal` stays on `obsidian-mcp` until cutover.
- Public HTTPS: the Cloudflare-proxied CNAME `obsidian.njfamirm.ir -> uk.njfamirm.ir` terminates at the server's shared Traefik (`traefik:v3.7`, `providers.docker.network=proxy`, `websecure` entrypoint with Let's Encrypt). Compose labels expose the service as router `vaultsync` (Host(obsidian.njfamirm.ir), entrypoint `websecure`, middleware `edge@file` rate-limit chain, service port `3102`). No host ports are published. Every route except `GET /healthz` requires a Bearer device/bootstrap token; `admin` commands remain local-CLI-only and are not exposed over HTTP.

### Docker and deployment

- Multi-stage `Dockerfile`: `rust:1-bookworm` builds `--release --locked`; runtime is `debian:bookworm-slim` with a uid/gid `1001` user, `/data` owned by 1001, binary at `/usr/local/bin/vault-sync`, non-root `USER 1001:1001`, `CMD ["serve"]`, and a `HEALTHCHECK` calling the new `vault-sync healthcheck` subcommand (no curl/node in the image).
- `serve` accepts env defaults (`VAULT_SYNC_DATA_DIR`, `VAULT_SYNC_BIND`, `VAULT_SYNC_MAX_BLOB_BYTES`) and shuts down gracefully on SIGTERM as well as Ctrl-C (Docker stop).
- `compose.yml`: image `ghcr.io/njfamirm/vault-sync:${VAULT_SYNC_IMAGE_TAG:-latest}` (deploy pins the commit SHA tag), `container_name: vault-sync`, `init: true`, `restart: unless-stopped`, `read_only: true`, `tmpfs /tmp`, `cap_drop: ALL`, `no-new-privileges`, non-root user, resource limits, `journald` logging with tag `vault-sync`, named volume `vault_data:/data`, external network `proxy` with aliases `vault-sync.internal`/`vault-sync`, no published ports, container healthcheck and `stop_grace_period: 15s`.
- GitHub Actions workflow (`.github/workflows/ci.yml`):
  - `check` (all pushes/PRs): `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build`, `docker compose config -q`.
  - `publish` (push to `main`/manual): build `linux/amd64` image and push `ghcr.io/njfamirm/vault-sync:latest` and `:<sha>` to GHCR with GHA cache; `packages: write` via `GITHUB_TOKEN`.
  - `docker-smoke` (after publish): pull the exact SHA image, run it read-only/non-root with tmpfs, named volume and bootstrap token, wait for healthy, verify `/healthz`, HTTP MCP `initialize` and `tools/list`.
  - `deploy` (after publish+smoke): runs compose on the runner against the server Docker via `DOCKER_HOST=ssh://$deployUser@$deployHost:$sshPort`; cloudflared `ProxyCommand` carries SSH through the Cloudflare Tunnel; host key is pinned from `PRODUCTION_ENV.sshHostKey`; GHCR login is forwarded per pull; pins `VAULT_SYNC_IMAGE_TAG` to the commit SHA; waits for the container to become healthy; `concurrency: deploy-production`.
  - Secrets (names only): `DEPLOY_SSH_KEY` (per-project passwordless ed25519 private key), `PRODUCTION_ENV` (`deployHost`, `deployUser`, `sshPort`, pinned `sshHostKey`), `VAULT_SYNC_MCP_TOKEN` (64-hex bootstrap/MCP token). No secrets are baked into the image or written to the repo.

## Consequences

- Remote MCP clients use `http://vault-sync.internal:3102/mcp` with `Authorization: Bearer <token>` and `Accept: application/json, text/event-stream`. Stdio remains available for local clients.
- No session state, resumability or server-push SSE in this MVP; every request is independent. Fine for Zed's request/response MCP usage and avoids per-process session caches.
- A single bootstrap token currently grants full vault access (same model as `obsidian-mcp`'s single token); per-device tokens created with `admin device-add` also work on `/mcp` and can be revoked independently.
- Deployment is Docker-only; rollback = redeploy previous SHA tag / `git revert` (state lives in the named volume `vault-sync_vault_data`).
- Cutover from `obsidian-mcp` is intentionally not automatic: initial vault data, remaining tool parity, and alias switch to `mcp.internal` are follow-up work.

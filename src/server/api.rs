use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::clock::unix_now;
use crate::core::hash::{hash_bytes, is_valid_hash};
use crate::core::model::{
    ApiError, BlobInfo, HistoryResponse, LinksResponse, Manifest, OpsResponse, PushRequest,
    PushResponse, RestoreRequest, RestoreResponse, SearchResponse, TrashResponse,
};
use crate::mcp::{McpHandler, protocol};
use crate::server::blobs::BlobStore;
use crate::server::db::{AuthError, AuthInfo, Database, DbError};
use crate::server::mcp::InternalBackend;

pub const DEFAULT_MAX_OPS_PER_BATCH: usize = crate::core::model::MAX_OPS_PER_BATCH;
pub const DEFAULT_MAX_BLOB_BYTES: usize = 64 * 1024 * 1024;
const OPS_BODY_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Database>,
    pub blobs: Arc<BlobStore>,
    pub max_blob_bytes: usize,
    pub max_ops_per_batch: usize,
}

pub struct ApiErr {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiErr {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    fn internal(err: impl std::fmt::Display) -> Self {
        // Log only the metadata-level error; request tokens are never logged.
        eprintln!("vault-sync internal error: {err}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "internal server error",
        )
    }
}

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        let body = ApiError {
            error: self.code.to_string(),
            message: self.message,
        };
        (self.status, Json(body)).into_response()
    }
}

fn db_err(err: DbError) -> ApiErr {
    match err {
        DbError::Invalid(message) => ApiErr::bad_request("invalid_request", message),
        DbError::NotFound(message) => ApiErr::not_found(message),
        DbError::VaultNotFound(_) | DbError::DeviceNotFound(_) | DbError::InvalidVaultId(_) => {
            ApiErr::bad_request("invalid_request", "invalid identifier")
        }
        other => ApiErr::internal(other),
    }
}

fn bearer_token(headers: &HeaderMap) -> Result<&str, ApiErr> {
    let header_value = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            ApiErr::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "missing bearer token",
            )
        })?;
    header_value.strip_prefix("Bearer ").ok_or_else(|| {
        ApiErr::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing bearer token",
        )
    })
}

fn auth_any(state: &AppState, headers: &HeaderMap) -> Result<AuthInfo, ApiErr> {
    let token = bearer_token(headers)?;
    state.db.authenticate_any(token).map_err(|_| {
        ApiErr::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "invalid, revoked, or unknown device token",
        )
    })
}

fn auth(state: &AppState, headers: &HeaderMap, vault_id: &str) -> Result<AuthInfo, ApiErr> {
    let token = bearer_token(headers)?;
    match state.db.authenticate(token, vault_id) {
        Ok(info) => Ok(info),
        Err(AuthError::Unauthorized) => Err(ApiErr::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "invalid, revoked, or unknown device token",
        )),
        Err(AuthError::Forbidden) => Err(ApiErr::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "token is not valid for this vault",
        )),
    }
}

pub fn router(state: AppState) -> Router {
    let max_blob_bytes = state.max_blob_bytes;
    let mcp_body_limit = max_blob_bytes.saturating_add(1024 * 1024);
    Router::new()
        .route("/healthz", get(health))
        .route(
            "/mcp",
            post(mcp_http_post)
                .get(mcp_http_not_allowed)
                .delete(mcp_http_not_allowed)
                .layer(DefaultBodyLimit::max(mcp_body_limit)),
        )
        .route("/v1/vaults/{vault_id}/manifest", get(get_manifest))
        .route(
            "/v1/vaults/{vault_id}/ops",
            get(list_ops)
                .post(post_ops)
                .layer(DefaultBodyLimit::max(OPS_BODY_LIMIT)),
        )
        .route("/v1/vaults/{vault_id}/history", get(get_history))
        .route("/v1/vaults/{vault_id}/trash", get(get_trash))
        .route(
            "/v1/vaults/{vault_id}/restore",
            post(post_restore).layer(DefaultBodyLimit::max(OPS_BODY_LIMIT)),
        )
        .route("/v1/vaults/{vault_id}/search", get(get_search))
        .route("/v1/vaults/{vault_id}/links", get(get_links))
        .route(
            "/v1/vaults/{vault_id}/blobs/{hash}",
            get(get_blob)
                .head(head_blob)
                .put(put_blob)
                .layer(DefaultBodyLimit::max(max_blob_bytes)),
        )
        .layer(DefaultBodyLimit::max(max_blob_bytes))
        .layer(axum::middleware::from_fn(cors_middleware))
        .with_state(state)
}

const CORS_ALLOW_METHODS: &str = "GET, POST, PUT, HEAD, DELETE, OPTIONS";
const CORS_ALLOW_HEADERS: &str =
    "Authorization, Content-Type, Accept, MCP-Protocol-Version, Mcp-Session-Id";
const CORS_EXPOSE_HEADERS: &str = "Content-Type, Content-Length";

fn apply_cors_headers(headers: &mut HeaderMap) {
    // Auth is Bearer-token based (no cookies/ambient credentials), so a wildcard
    // origin is safe and lets Obsidian desktop (app://obsidian.md) and mobile
    // webviews call the hub directly. Tokens stay in the Authorization header.
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(CORS_ALLOW_METHODS),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(CORS_ALLOW_HEADERS),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static(CORS_EXPOSE_HEADERS),
    );
}

/// CORS for the Obsidian plugin (desktop renderer and mobile WebViews):
/// answers preflight OPTIONS requests with 204 and adds permissive headers to
/// every response, including JSON errors and `/mcp`.
async fn cors_middleware(request: Request, next: Next) -> Response {
    if request.method() == Method::OPTIONS {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NO_CONTENT;
        apply_cors_headers(response.headers_mut());
        return response;
    }
    let mut response = next.run(request).await;
    apply_cors_headers(response.headers_mut());
    response
}

async fn health() -> Json<serde_json::Value> {
    Json(json!({
        "status": "ok",
        "service": "vault-sync",
        "version": env!("CARGO_PKG_VERSION")
    }))
}

async fn get_manifest(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<String>,
) -> Result<Json<Manifest>, ApiErr> {
    let _auth = auth(&state, &headers, &vault_id)?;
    state.db.manifest(&vault_id).map(Json).map_err(db_err)
}

#[derive(Deserialize)]
struct OpsQuery {
    after: Option<u64>,
    limit: Option<u32>,
}

async fn list_ops(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<String>,
    Query(query): Query<OpsQuery>,
) -> Result<Json<OpsResponse>, ApiErr> {
    let _auth = auth(&state, &headers, &vault_id)?;
    let after = query.after.unwrap_or(0);
    let limit = query.limit.unwrap_or(200).clamp(1, 1000) as usize;
    let (ops, last_seq) = state.db.list_ops(&vault_id, after, limit).map_err(db_err)?;
    Ok(Json(OpsResponse { ops, last_seq }))
}

async fn post_ops(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<String>,
    Json(request): Json<PushRequest>,
) -> Result<Response, ApiErr> {
    let auth = auth(&state, &headers, &vault_id)?;
    if request.ops.is_empty() {
        return Err(ApiErr::bad_request(
            "invalid_batch",
            "ops must not be empty",
        ));
    }
    if request.ops.len() > state.max_ops_per_batch {
        return Err(ApiErr::bad_request(
            "invalid_batch",
            format!("at most {} ops per batch", state.max_ops_per_batch),
        ));
    }
    let results = state
        .db
        .push_ops(
            &vault_id,
            &auth.device_id,
            &request.ops,
            &state.blobs,
            unix_now(),
        )
        .map_err(db_err)?;
    let has_conflict = results
        .iter()
        .any(|result| matches!(result, crate::core::model::OpResult::Conflict { .. }));
    let has_error = results
        .iter()
        .any(|result| matches!(result, crate::core::model::OpResult::Error { .. }));
    let status = if has_conflict {
        StatusCode::CONFLICT
    } else if has_error {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    Ok((status, Json(PushResponse { results })).into_response())
}

async fn put_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((vault_id, hash)): AxumPath<(String, String)>,
    body: Bytes,
) -> Result<Json<BlobInfo>, ApiErr> {
    let _auth = auth(&state, &headers, &vault_id)?;
    if !is_valid_hash(&hash) {
        return Err(ApiErr::bad_request(
            "invalid_hash",
            "hash must be 64 lowercase hex characters (BLAKE3)",
        ));
    }
    if body.len() > state.max_blob_bytes {
        return Err(ApiErr::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "blob_too_large",
            format!("blob exceeds the {} byte limit", state.max_blob_bytes),
        ));
    }
    if hash_bytes(&body) != hash {
        return Err(ApiErr::bad_request(
            "hash_mismatch",
            "request body does not match the URL hash",
        ));
    }
    state
        .blobs
        .put(&vault_id, &hash, &body)
        .map_err(ApiErr::internal)?;
    state
        .db
        .record_blob(&vault_id, &hash, body.len() as u64)
        .map_err(db_err)?;
    Ok(Json(BlobInfo {
        hash,
        size: body.len() as u64,
    }))
}

async fn head_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((vault_id, hash)): AxumPath<(String, String)>,
) -> Result<StatusCode, ApiErr> {
    let _auth = auth(&state, &headers, &vault_id)?;
    if !is_valid_hash(&hash) {
        return Err(ApiErr::bad_request("invalid_hash", "invalid blob hash"));
    }
    let available = state
        .db
        .blob_available(&vault_id, &hash, &state.blobs)
        .map_err(db_err)?;
    Ok(if available {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    })
}

async fn get_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((vault_id, hash)): AxumPath<(String, String)>,
) -> Result<Response, ApiErr> {
    let _auth = auth(&state, &headers, &vault_id)?;
    if !is_valid_hash(&hash) {
        return Err(ApiErr::bad_request("invalid_hash", "invalid blob hash"));
    }
    let available = state
        .db
        .blob_available(&vault_id, &hash, &state.blobs)
        .map_err(db_err)?;
    if !available {
        return Err(ApiErr::not_found("blob not found"));
    }
    let bytes = state
        .blobs
        .read(&vault_id, &hash)
        .map_err(ApiErr::internal)?;
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    Ok(response)
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
}

async fn get_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<HistoryResponse>, ApiErr> {
    let _auth = auth(&state, &headers, &vault_id)?;
    state
        .db
        .history(&vault_id, &query.path)
        .map(Json)
        .map_err(db_err)
}

async fn get_trash(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<String>,
) -> Result<Json<TrashResponse>, ApiErr> {
    let _auth = auth(&state, &headers, &vault_id)?;
    state.db.trash(&vault_id).map(Json).map_err(db_err)
}

async fn post_restore(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<String>,
    Json(request): Json<RestoreRequest>,
) -> Result<Json<RestoreResponse>, ApiErr> {
    let auth = auth(&state, &headers, &vault_id)?;
    state
        .db
        .restore(
            &vault_id,
            &auth.device_id,
            &request.path,
            request.version_id,
            &state.blobs,
            unix_now(),
        )
        .map(Json)
        .map_err(db_err)
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    limit: Option<u32>,
}

async fn get_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<String>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SearchResponse>, ApiErr> {
    let _auth = auth(&state, &headers, &vault_id)?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100) as usize;
    state
        .db
        .search(&vault_id, &query.q, limit)
        .map(Json)
        .map_err(|err| match err {
            DbError::Sqlite(_) => ApiErr::bad_request("invalid_query", "search query failed"),
            other => db_err(other),
        })
}

async fn get_links(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<LinksResponse>, ApiErr> {
    let _auth = auth(&state, &headers, &vault_id)?;
    let links = state
        .db
        .links(&vault_id, &query.path, &state.blobs)
        .map_err(db_err)?;
    match links {
        Some(links) => Ok(Json(links)),
        None => Err(ApiErr::not_found("file not found")),
    }
}

async fn mcp_http_not_allowed() -> (StatusCode, Json<ApiError>) {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(ApiError {
            error: "method_not_allowed".to_string(),
            message:
                "Streamable HTTP MCP is stateless: use POST /mcp; GET/DELETE are not supported"
                    .to_string(),
        }),
    )
}

/// Stateless MCP Streamable HTTP endpoint (`POST /mcp`).
///
/// Authentication reuses per-device tokens (including a bootstrap device
/// provisioned from environment). Each request is handled independently and
/// answered with `application/json`; notifications return HTTP 202 with an
/// empty body as required by the MCP Streamable HTTP transport.
async fn mcp_http_post(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let auth = match auth_any(&state, &headers) {
        Ok(auth) => auth,
        Err(err) => return err.into_response(),
    };
    let message: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(err) => {
            let response = protocol::error_response(None, -32700, &format!("Parse error: {err}"));
            return (StatusCode::BAD_REQUEST, Json(response)).into_response();
        }
    };
    let vault_id = auth.vault_id.clone();
    let backend = InternalBackend::new(
        state.db.clone(),
        state.blobs.clone(),
        auth.vault_id,
        auth.device_id,
        state.max_blob_bytes,
    );
    let handler = McpHandler::new(backend, vault_id);
    let response = match tokio::task::spawn_blocking(move || handler.handle_message(&message)).await
    {
        Ok(response) => response,
        Err(err) => {
            eprintln!("vault-sync internal error (mcp task): {err}");
            let response = protocol::error_response(None, -32603, "Internal error");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(response)).into_response();
        }
    };
    match response {
        Some(response) => (StatusCode::OK, Json(response)).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

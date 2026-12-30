use std::sync::Arc;

use crate::client::http::ApiError;
use crate::clock::unix_now;
use crate::core::hash::{hash_bytes, is_valid_hash};
use crate::core::model::{LinksResponse, Manifest, OpInput, PushResponse, SearchResponse};
use crate::mcp::backend::VaultBackend;
use crate::server::blobs::BlobStore;
use crate::server::db::{Database, DbError};

/// In-process [`VaultBackend`] used by the hub's Streamable HTTP `/mcp`
/// endpoint. It applies the same validation and conflict semantics as the
/// HTTP API while avoiding a self-HTTP loop and token re-parsing.
pub struct InternalBackend {
    db: Arc<Database>,
    blobs: Arc<BlobStore>,
    vault_id: String,
    device_id: String,
    max_blob_bytes: usize,
}

impl InternalBackend {
    pub fn new(
        db: Arc<Database>,
        blobs: Arc<BlobStore>,
        vault_id: String,
        device_id: String,
        max_blob_bytes: usize,
    ) -> Self {
        Self {
            db,
            blobs,
            vault_id,
            device_id,
            max_blob_bytes,
        }
    }
}

fn server_error(status: u16, code: &str, message: impl Into<String>) -> ApiError {
    ApiError::Server {
        status,
        code: code.to_string(),
        message: message.into(),
    }
}

fn internal(err: impl std::fmt::Display) -> ApiError {
    // Metadata-level logging only; request tokens are never logged.
    eprintln!("vault-sync internal error (mcp): {err}");
    server_error(500, "internal_error", "internal server error")
}

fn map_db(err: DbError) -> ApiError {
    match err {
        DbError::Invalid(message) => server_error(400, "invalid_request", message),
        DbError::NotFound(message) => server_error(404, "not_found", message),
        other => internal(other),
    }
}

impl VaultBackend for InternalBackend {
    fn manifest(&self) -> Result<Manifest, ApiError> {
        self.db.manifest(&self.vault_id).map_err(map_db)
    }

    fn get_blob(&self, hash: &str) -> Result<Vec<u8>, ApiError> {
        if !is_valid_hash(hash) {
            return Err(server_error(400, "invalid_hash", "invalid blob hash"));
        }
        let available = self
            .db
            .blob_available(&self.vault_id, hash, &self.blobs)
            .map_err(map_db)?;
        if !available {
            return Err(server_error(404, "not_found", "blob not found"));
        }
        let bytes = self.blobs.read(&self.vault_id, hash).map_err(internal)?;
        let actual = hash_bytes(&bytes);
        if actual != hash {
            return Err(server_error(
                500,
                "blob_corrupt",
                format!("stored blob hash mismatch: expected {hash}, got {actual}"),
            ));
        }
        Ok(bytes)
    }

    fn head_blob(&self, hash: &str) -> Result<bool, ApiError> {
        if !is_valid_hash(hash) {
            return Err(server_error(400, "invalid_hash", "invalid blob hash"));
        }
        self.db
            .blob_available(&self.vault_id, hash, &self.blobs)
            .map_err(map_db)
    }

    fn put_blob(&self, hash: &str, bytes: &[u8]) -> Result<(), ApiError> {
        if !is_valid_hash(hash) {
            return Err(server_error(400, "invalid_hash", "invalid blob hash"));
        }
        if bytes.len() > self.max_blob_bytes {
            return Err(server_error(
                413,
                "blob_too_large",
                "blob exceeds the configured size limit",
            ));
        }
        if hash_bytes(bytes) != hash {
            return Err(server_error(
                400,
                "hash_mismatch",
                "request body does not match the URL hash",
            ));
        }
        self.blobs
            .put(&self.vault_id, hash, bytes)
            .map_err(internal)?;
        self.db
            .record_blob(&self.vault_id, hash, bytes.len() as u64)
            .map_err(map_db)?;
        Ok(())
    }

    fn push_ops(&self, ops: &[OpInput]) -> Result<PushResponse, ApiError> {
        let results = self
            .db
            .push_ops(
                &self.vault_id,
                &self.device_id,
                ops,
                &self.blobs,
                unix_now(),
            )
            .map_err(map_db)?;
        Ok(PushResponse { results })
    }

    fn search(&self, query: &str, limit: u32) -> Result<SearchResponse, ApiError> {
        let limit = limit.clamp(1, 100) as usize;
        self.db
            .search(&self.vault_id, query, limit)
            .map_err(|err| match err {
                DbError::Sqlite(_) => server_error(400, "invalid_query", "search query failed"),
                other => map_db(other),
            })
    }

    fn links(&self, path: &str) -> Result<LinksResponse, ApiError> {
        match self
            .db
            .links(&self.vault_id, path, &self.blobs)
            .map_err(map_db)?
        {
            Some(links) => Ok(links),
            None => Err(server_error(404, "not_found", "file not found")),
        }
    }
}

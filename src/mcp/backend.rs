//! Vault operations needed by MCP tools.
//!
//! The stdio MCP server talks to the hub over HTTP (`ApiClient`), while the
//! hub's Streamable HTTP `/mcp` endpoint uses an in-process backend over the
//! same database and blob store. Both share the exact tool implementations
//! and conflict rules.

use crate::client::http::{ApiClient, ApiError};
use crate::core::model::{LinksResponse, Manifest, OpInput, PushResponse, SearchResponse};

pub trait VaultBackend: Send + Sync {
    fn manifest(&self) -> Result<Manifest, ApiError>;
    fn get_blob(&self, hash: &str) -> Result<Vec<u8>, ApiError>;
    fn head_blob(&self, hash: &str) -> Result<bool, ApiError>;
    fn put_blob(&self, hash: &str, bytes: &[u8]) -> Result<(), ApiError>;
    fn push_ops(&self, ops: &[OpInput]) -> Result<PushResponse, ApiError>;
    fn search(&self, query: &str, limit: u32) -> Result<SearchResponse, ApiError>;
    fn links(&self, path: &str) -> Result<LinksResponse, ApiError>;
}

impl VaultBackend for ApiClient {
    fn manifest(&self) -> Result<Manifest, ApiError> {
        ApiClient::manifest(self)
    }

    fn get_blob(&self, hash: &str) -> Result<Vec<u8>, ApiError> {
        ApiClient::get_blob(self, hash)
    }

    fn head_blob(&self, hash: &str) -> Result<bool, ApiError> {
        ApiClient::head_blob(self, hash)
    }

    fn put_blob(&self, hash: &str, bytes: &[u8]) -> Result<(), ApiError> {
        ApiClient::put_blob(self, hash, bytes).map(|_| ())
    }

    fn push_ops(&self, ops: &[OpInput]) -> Result<PushResponse, ApiError> {
        ApiClient::push_ops(self, ops)
    }

    fn search(&self, query: &str, limit: u32) -> Result<SearchResponse, ApiError> {
        ApiClient::search(self, query, limit)
    }

    fn links(&self, path: &str) -> Result<LinksResponse, ApiError> {
        ApiClient::links(self, path)
    }
}

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use thiserror::Error;

use crate::core::hash::is_valid_hash;
use crate::core::links::{extract_wikilink_targets, resolve_link_target};
use crate::core::model::{
    HistoryResponse, LinkRef, LinksResponse, Manifest, ManifestFile, OpInput, OpKind, OpRecord,
    OpResult, RemoteState, RestoreResponse, SearchResponse, SearchResult, Tombstone, TrashItem,
    TrashResponse, VersionInfo,
};
use crate::core::path::{is_valid_vault_id, validate_user_path};
use crate::core::search::{build_fts_query, title_from_path};
use crate::core::text::normalize_persian;
use crate::server::blobs::BlobStore;

pub const MAX_CLIENT_OP_ID_LEN: usize = 128;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("vault not found: {0}")]
    VaultNotFound(String),
    #[error("device not found: {0}")]
    DeviceNotFound(String),
    #[error("invalid vault id: {0}")]
    InvalidVaultId(String),
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("not found: {0}")]
    NotFound(String),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("missing or invalid token")]
    Unauthorized,
    #[error("forbidden")]
    Forbidden,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthInfo {
    pub device_id: String,
    pub vault_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRow {
    pub id: String,
    pub vault_id: String,
    pub name: String,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
}

struct FileRow {
    blob_hash: Option<String>,
    size: u64,
    rev: u64,
    deleted: bool,
}

fn remote_state(row: Option<&FileRow>) -> RemoteState {
    match row {
        Some(row) if !row.deleted => RemoteState {
            exists: true,
            hash: row.blob_hash.clone(),
            size: Some(row.size),
            rev: row.rev,
        },
        Some(row) => RemoteState {
            exists: false,
            hash: None,
            size: None,
            rev: row.rev,
        },
        None => RemoteState {
            exists: false,
            hash: None,
            size: None,
            rev: 0,
        },
    }
}

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("vs_{}", to_hex(&bytes))
}

pub fn hash_token(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

fn now_secs() -> i64 {
    crate::clock::unix_now()
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS vaults (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS devices (
    id TEXT PRIMARY KEY,
    vault_id TEXT NOT NULL REFERENCES vaults(id),
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    revoked_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_devices_vault ON devices(vault_id);
CREATE TABLE IF NOT EXISTS vault_state (
    vault_id TEXT PRIMARY KEY REFERENCES vaults(id),
    last_seq INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS blobs (
    vault_id TEXT NOT NULL REFERENCES vaults(id),
    hash TEXT NOT NULL,
    size INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (vault_id, hash)
);
CREATE TABLE IF NOT EXISTS files (
    vault_id TEXT NOT NULL REFERENCES vaults(id),
    path TEXT NOT NULL,
    blob_hash TEXT,
    size INTEGER NOT NULL DEFAULT 0,
    rev INTEGER NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0,
    updated_by TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (vault_id, path)
);
CREATE TABLE IF NOT EXISTS file_versions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    vault_id TEXT NOT NULL REFERENCES vaults(id),
    path TEXT NOT NULL,
    blob_hash TEXT NOT NULL,
    size INTEGER NOT NULL,
    rev INTEGER NOT NULL,
    op_seq INTEGER NOT NULL,
    actor TEXT NOT NULL,
    reason TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_versions_path ON file_versions(vault_id, path, id);
CREATE TABLE IF NOT EXISTS ops (
    vault_id TEXT NOT NULL REFERENCES vaults(id),
    seq INTEGER NOT NULL,
    device_id TEXT NOT NULL,
    client_op_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    path TEXT NOT NULL,
    blob_hash TEXT,
    size INTEGER,
    base_rev INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (vault_id, seq),
    UNIQUE (vault_id, client_op_id)
);
CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
    vault_id UNINDEXED,
    path UNINDEXED,
    title,
    body,
    tokenize = 'unicode61 remove_diacritics 2'
);
"#;

/// `PRAGMA user_version` of the database layout/index format.
/// Version 1 (implicit, never set) was the initial raw FTS index.
/// Version 2 indexes Persian-normalized text; opening an older database
/// rebuilds `notes_fts` from live `.md` blobs in one transaction.
const SCHEMA_VERSION: i64 = 2;

pub struct Database {
    conn: Mutex<Connection>,
}

impl Database {
    pub fn open(data_dir: &Path) -> Result<Self, DbError> {
        std::fs::create_dir_all(data_dir)?;
        let mut conn = Connection::open(data_dir.join("vault.db"))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(DbError::Invalid(format!(
                "database schema version {version} is newer than supported version {SCHEMA_VERSION}"
            )));
        }
        conn.execute_batch(SCHEMA)?;
        if version < SCHEMA_VERSION {
            rebuild_fts(&mut conn, data_dir)?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // ---------------------------------------------------------------- admin

    pub fn vault_exists(&self, vault_id: &str) -> Result<bool, DbError> {
        let conn = self.lock();
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM vaults WHERE id = ?1",
                params![vault_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Create a vault. Returns `true` when it was created, `false` if it
    /// already existed (so `admin init` is safely re-runnable).
    pub fn create_vault(&self, vault_id: &str, name: &str) -> Result<bool, DbError> {
        if !is_valid_vault_id(vault_id) {
            return Err(DbError::InvalidVaultId(vault_id.to_string()));
        }
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM vaults WHERE id = ?1",
                params![vault_id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_some() {
            tx.commit()?;
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO vaults (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![vault_id, name, now_secs()],
        )?;
        tx.execute(
            "INSERT INTO vault_state (vault_id, last_seq) VALUES (?1, 0)",
            params![vault_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Create a device token for a vault. The raw token is returned once and
    /// only its BLAKE3 hash is stored.
    pub fn add_device(&self, vault_id: &str, name: &str) -> Result<(String, String), DbError> {
        if !self.vault_exists(vault_id)? {
            return Err(DbError::VaultNotFound(vault_id.to_string()));
        }
        let name = name.trim();
        if name.is_empty() || name.len() > 64 || name.chars().any(|c| c.is_control()) {
            return Err(DbError::Invalid(
                "device name must be 1-64 printable chars".into(),
            ));
        }
        let device_id = uuid::Uuid::new_v4().to_string();
        let token = generate_token();
        let token_hash = hash_token(&token);
        let conn = self.lock();
        conn.execute(
            "INSERT INTO devices (id, vault_id, name, token_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![device_id, vault_id, name, token_hash, now_secs()],
        )?;
        Ok((device_id, token))
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<bool, DbError> {
        let conn = self.lock();
        let changed = conn.execute(
            "UPDATE devices SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![now_secs(), device_id],
        )?;
        Ok(changed > 0)
    }

    pub fn list_devices(&self, vault_id: Option<&str>) -> Result<Vec<DeviceRow>, DbError> {
        let conn = self.lock();
        let mut rows = Vec::new();
        match vault_id {
            Some(vault) => {
                let mut stmt = conn.prepare(
                    "SELECT id, vault_id, name, created_at, revoked_at FROM devices WHERE vault_id = ?1 ORDER BY created_at, id",
                )?;
                let iter = stmt.query_map(params![vault], |row| {
                    Ok(DeviceRow {
                        id: row.get(0)?,
                        vault_id: row.get(1)?,
                        name: row.get(2)?,
                        created_at: row.get(3)?,
                        revoked_at: row.get(4)?,
                    })
                })?;
                for row in iter {
                    rows.push(row?);
                }
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT id, vault_id, name, created_at, revoked_at FROM devices ORDER BY vault_id, created_at, id",
                )?;
                let iter = stmt.query_map([], |row| {
                    Ok(DeviceRow {
                        id: row.get(0)?,
                        vault_id: row.get(1)?,
                        name: row.get(2)?,
                        created_at: row.get(3)?,
                        revoked_at: row.get(4)?,
                    })
                })?;
                for row in iter {
                    rows.push(row?);
                }
            }
        }
        Ok(rows)
    }

    pub fn authenticate(&self, token: &str, vault_id: &str) -> Result<AuthInfo, AuthError> {
        if token.is_empty() || token.len() > 256 || !is_valid_vault_id(vault_id) {
            return Err(AuthError::Unauthorized);
        }
        let token_hash = hash_token(token);
        let conn = self.lock();
        let row: Option<(String, String, Option<i64>)> = conn
            .query_row(
                "SELECT id, vault_id, revoked_at FROM devices WHERE token_hash = ?1",
                params![token_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|_| AuthError::Unauthorized)?;
        match row {
            None => Err(AuthError::Unauthorized),
            Some((_, _, Some(_))) => Err(AuthError::Unauthorized),
            Some((device_id, token_vault, None)) => {
                if token_vault != vault_id {
                    return Err(AuthError::Forbidden);
                }
                let vault_exists: Option<i64> = conn
                    .query_row(
                        "SELECT 1 FROM vaults WHERE id = ?1",
                        params![vault_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|_| AuthError::Unauthorized)?;
                if vault_exists.is_none() {
                    return Err(AuthError::Forbidden);
                }
                Ok(AuthInfo {
                    device_id,
                    vault_id: vault_id.to_string(),
                })
            }
        }
    }

    /// Resolve a device token without a vault id in the URL (used by `/mcp`).
    pub fn authenticate_any(&self, token: &str) -> Result<AuthInfo, AuthError> {
        if token.is_empty() || token.len() > 256 {
            return Err(AuthError::Unauthorized);
        }
        let token_hash = hash_token(token);
        let conn = self.lock();
        let row: Option<(String, String, Option<i64>)> = conn
            .query_row(
                "SELECT id, vault_id, revoked_at FROM devices WHERE token_hash = ?1",
                params![token_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|_| AuthError::Unauthorized)?;
        let Some((device_id, vault_id, None)) = row else {
            return Err(AuthError::Unauthorized);
        };
        let vault_exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM vaults WHERE id = ?1",
                params![vault_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| AuthError::Unauthorized)?;
        if vault_exists.is_none() {
            return Err(AuthError::Unauthorized);
        }
        Ok(AuthInfo {
            device_id,
            vault_id,
        })
    }

    /// Provision or rotate a deployment-provided bootstrap device token.
    ///
    /// The raw token comes from an environment variable and is never stored or
    /// logged; only its hash is persisted.
    /// * Existing token hash in the same vault: reuse that device (if an admin
    ///   revoked it, it stays revoked).
    /// * Token hash belonging to another vault: fail closed, never cross-wire.
    /// * New token: create the vault if missing, then rotate the named
    ///   bootstrap device's hash (re-enabling it) or insert a new device.
    pub fn ensure_bootstrap_device(
        &self,
        vault_id: &str,
        device_name: &str,
        token: &str,
    ) -> Result<String, DbError> {
        if !is_valid_vault_id(vault_id) {
            return Err(DbError::InvalidVaultId(vault_id.to_string()));
        }
        let device_name = device_name.trim();
        if device_name.is_empty()
            || device_name.len() > 64
            || device_name.chars().any(|c| c.is_control())
        {
            return Err(DbError::Invalid(
                "bootstrap device name must be 1-64 printable chars".into(),
            ));
        }
        if token.len() < 32
            || token.len() > 256
            || token.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(DbError::Invalid(
                "bootstrap token must be 32-256 non-whitespace characters".into(),
            ));
        }
        let token_hash = hash_token(token);
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let by_token: Option<(String, String, Option<i64>)> = tx
            .query_row(
                "SELECT id, vault_id, revoked_at FROM devices WHERE token_hash = ?1",
                params![token_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((device_id, token_vault, _revoked)) = by_token {
            if token_vault != vault_id {
                return Err(DbError::Invalid(
                    "bootstrap token is already registered to another vault".into(),
                ));
            }
            tx.commit()?;
            return Ok(device_id);
        }
        let vault_exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM vaults WHERE id = ?1",
                params![vault_id],
                |row| row.get(0),
            )
            .optional()?;
        if vault_exists.is_none() {
            tx.execute(
                "INSERT INTO vaults (id, name, created_at) VALUES (?1, ?2, ?3)",
                params![vault_id, vault_id, now_secs()],
            )?;
            tx.execute(
                "INSERT INTO vault_state (vault_id, last_seq) VALUES (?1, 0)",
                params![vault_id],
            )?;
        }
        let by_name: Option<String> = tx
            .query_row(
                "SELECT id FROM devices WHERE vault_id = ?1 AND name = ?2 ORDER BY created_at, id LIMIT 1",
                params![vault_id, device_name],
                |row| row.get(0),
            )
            .optional()?;
        let device_id = if let Some(id) = by_name {
            tx.execute(
                "UPDATE devices SET token_hash = ?1, revoked_at = NULL WHERE id = ?2",
                params![token_hash, id],
            )?;
            id
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO devices (id, vault_id, name, token_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, vault_id, device_name, token_hash, now_secs()],
            )?;
            id
        };
        tx.commit()?;
        Ok(device_id)
    }

    // --------------------------------------------------------------- blobs

    pub fn record_blob(&self, vault_id: &str, hash: &str, size: u64) -> Result<(), DbError> {
        let conn = self.lock();
        conn.execute(
            "INSERT OR IGNORE INTO blobs (vault_id, hash, size, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![vault_id, hash, size as i64, now_secs()],
        )?;
        Ok(())
    }

    /// Blob metadata exists and the on-disk file is present.
    pub fn blob_available(
        &self,
        vault_id: &str,
        hash: &str,
        blobs: &BlobStore,
    ) -> Result<bool, DbError> {
        if !is_valid_hash(hash) {
            return Ok(false);
        }
        let conn = self.lock();
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM blobs WHERE vault_id = ?1 AND hash = ?2",
                params![vault_id, hash],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some() && blobs.exists(vault_id, hash))
    }

    // ------------------------------------------------------------ read side

    pub fn manifest(&self, vault_id: &str) -> Result<Manifest, DbError> {
        let conn = self.lock();
        let rev = last_seq(&conn, vault_id)?;
        let mut stmt = conn.prepare(
            "SELECT path, blob_hash, size, rev FROM files WHERE vault_id = ?1 AND deleted = 0 ORDER BY path",
        )?;
        let files = stmt
            .query_map(params![vault_id], |row| {
                Ok(ManifestFile {
                    path: row.get(0)?,
                    hash: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    size: row.get::<_, i64>(2)? as u64,
                    rev: row.get::<_, i64>(3)? as u64,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut stmt = conn.prepare(
            "SELECT path, rev FROM files WHERE vault_id = ?1 AND deleted = 1 ORDER BY path",
        )?;
        let tombstones = stmt
            .query_map(params![vault_id], |row| {
                Ok(Tombstone {
                    path: row.get(0)?,
                    rev: row.get::<_, i64>(1)? as u64,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Manifest {
            vault_id: vault_id.to_string(),
            rev,
            files,
            tombstones,
        })
    }

    pub fn list_ops(
        &self,
        vault_id: &str,
        after: u64,
        limit: usize,
    ) -> Result<(Vec<OpRecord>, u64), DbError> {
        let conn = self.lock();
        let last = last_seq(&conn, vault_id)?;
        let mut stmt = conn.prepare(
            "SELECT seq, client_op_id, kind, path, blob_hash, size, base_rev, device_id, created_at
             FROM ops WHERE vault_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        let ops = stmt
            .query_map(params![vault_id, after as i64, limit as i64], |row| {
                let kind_str: String = row.get(2)?;
                Ok(OpRecord {
                    seq: row.get::<_, i64>(0)? as u64,
                    client_op_id: row.get(1)?,
                    kind: OpKind::parse(&kind_str).unwrap_or(OpKind::Put),
                    path: row.get(3)?,
                    blob_hash: row.get(4)?,
                    size: row.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                    base_rev: row.get::<_, i64>(6)? as u64,
                    device_id: row.get(7)?,
                    created_at: row.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((ops, last))
    }

    pub fn history(&self, vault_id: &str, path: &str) -> Result<HistoryResponse, DbError> {
        let path = validate_user_path(path).map_err(|e| DbError::Invalid(e.to_string()))?;
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, path, blob_hash, size, rev, op_seq, actor, reason, created_at
             FROM file_versions WHERE vault_id = ?1 AND path = ?2 ORDER BY id DESC",
        )?;
        let versions = stmt
            .query_map(params![vault_id, path], |row| {
                Ok(VersionInfo {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    hash: row.get(2)?,
                    size: row.get::<_, i64>(3)? as u64,
                    rev: row.get::<_, i64>(4)? as u64,
                    op_seq: row.get::<_, i64>(5)? as u64,
                    actor: row.get(6)?,
                    reason: row.get(7)?,
                    created_at: row.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(HistoryResponse { path, versions })
    }

    pub fn trash(&self, vault_id: &str) -> Result<TrashResponse, DbError> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT f.path, f.rev, f.updated_at,
                    (SELECT v.id FROM file_versions v WHERE v.vault_id = f.vault_id AND v.path = f.path ORDER BY v.id DESC LIMIT 1),
                    (SELECT v.blob_hash FROM file_versions v WHERE v.vault_id = f.vault_id AND v.path = f.path ORDER BY v.id DESC LIMIT 1),
                    (SELECT v.size FROM file_versions v WHERE v.vault_id = f.vault_id AND v.path = f.path ORDER BY v.id DESC LIMIT 1)
             FROM files f WHERE f.vault_id = ?1 AND f.deleted = 1 ORDER BY f.path",
        )?;
        let items = stmt
            .query_map(params![vault_id], |row| {
                Ok(TrashItem {
                    path: row.get(0)?,
                    rev: row.get::<_, i64>(1)? as u64,
                    deleted_at: row.get(2)?,
                    last_version_id: row.get(3)?,
                    last_hash: row.get(4)?,
                    last_size: row.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(TrashResponse { items })
    }

    pub fn search(
        &self,
        vault_id: &str,
        raw_query: &str,
        limit: usize,
    ) -> Result<SearchResponse, DbError> {
        let Some(fts_query) = build_fts_query(raw_query) else {
            return Ok(SearchResponse {
                query: raw_query.to_string(),
                results: Vec::new(),
            });
        };
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT path, title, snippet(notes_fts, 3, '[', ']', '…', 12)
             FROM notes_fts WHERE vault_id = ?1 AND notes_fts MATCH ?2 ORDER BY rank LIMIT ?3",
        )?;
        let results = stmt
            .query_map(params![vault_id, fts_query, limit as i64], |row| {
                Ok(SearchResult {
                    path: row.get(0)?,
                    title: row.get(1)?,
                    snippet: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SearchResponse {
            query: raw_query.to_string(),
            results,
        })
    }

    pub fn links(
        &self,
        vault_id: &str,
        path: &str,
        blobs: &BlobStore,
    ) -> Result<Option<LinksResponse>, DbError> {
        let path = validate_user_path(path).map_err(|e| DbError::Invalid(e.to_string()))?;
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT path, blob_hash FROM files WHERE vault_id = ?1 AND deleted = 0 ORDER BY path",
        )?;
        let rows = stmt
            .query_map(params![vault_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let live_hashes: BTreeMap<String, String> = rows
            .into_iter()
            .filter_map(|(p, h)| h.map(|h| (p, h)))
            .collect();
        if !live_hashes.contains_key(&path) {
            return Ok(None);
        }
        let live_set: BTreeSet<String> = live_hashes.keys().cloned().collect();
        let read_md = |p: &str| -> Option<String> {
            if !p.ends_with(".md") {
                return None;
            }
            let hash = live_hashes.get(p)?;
            let bytes = blobs.read(vault_id, hash).ok()?;
            String::from_utf8(bytes).ok()
        };

        let mut links = Vec::new();
        let mut unresolved = Vec::new();
        if let Some(text) = read_md(&path) {
            for target in extract_wikilink_targets(&text) {
                let resolved = resolve_link_target(&target, &live_set);
                if resolved.is_none() {
                    unresolved.push(target.clone());
                }
                links.push(LinkRef {
                    raw: target.clone(),
                    target,
                    resolved,
                });
            }
        }

        let mut backlinks = Vec::new();
        for candidate in live_hashes.keys() {
            if candidate == &path || !candidate.ends_with(".md") {
                continue;
            }
            let Some(text) = read_md(candidate) else {
                continue;
            };
            let links_to_path = extract_wikilink_targets(&text).iter().any(|target| {
                resolve_link_target(target, &live_set).as_deref() == Some(path.as_str())
            });
            if links_to_path {
                backlinks.push(candidate.clone());
            }
        }

        Ok(Some(LinksResponse {
            path,
            links,
            unresolved,
            backlinks,
        }))
    }

    // ----------------------------------------------------------- write side

    /// Apply a batch of ops atomically. Per-op validation problems are
    /// returned as `OpResult::Error`/`Conflict`; only infrastructure failures
    /// abort the whole transaction.
    pub fn push_ops(
        &self,
        vault_id: &str,
        device_id: &str,
        ops: &[OpInput],
        blobs: &BlobStore,
        now: i64,
    ) -> Result<Vec<OpResult>, DbError> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut results = Vec::with_capacity(ops.len());
        for op in ops {
            let result = process_op(&tx, vault_id, device_id, op, blobs, now)?;
            results.push(result);
        }
        tx.commit()?;
        Ok(results)
    }

    pub fn restore(
        &self,
        vault_id: &str,
        device_id: &str,
        path: &str,
        version_id: Option<i64>,
        blobs: &BlobStore,
        now: i64,
    ) -> Result<RestoreResponse, DbError> {
        let path = validate_user_path(path).map_err(|e| DbError::Invalid(e.to_string()))?;
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let version: Option<(i64, String, i64)> = match version_id {
            Some(id) => tx
                .query_row(
                    "SELECT id, blob_hash, size FROM file_versions WHERE id = ?1 AND vault_id = ?2 AND path = ?3",
                    params![id, vault_id, path],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)?)),
                )
                .optional()?,
            None => tx
                .query_row(
                    "SELECT id, blob_hash, size FROM file_versions WHERE vault_id = ?1 AND path = ?2 ORDER BY id DESC LIMIT 1",
                    params![vault_id, path],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)?)),
                )
                .optional()?,
        };
        let Some((version_id, hash, size)) = version else {
            return Err(DbError::NotFound(format!("no version for path {path}")));
        };
        let current = current_file(&tx, vault_id, &path)?;
        let cur_live = current.as_ref().map(|r| !r.deleted).unwrap_or(false);
        let cur_rev = current.as_ref().map(|r| r.rev).unwrap_or(0);
        if cur_live && current.as_ref().and_then(|r| r.blob_hash.as_deref()) == Some(hash.as_str())
        {
            tx.commit()?;
            return Ok(RestoreResponse {
                path,
                seq: cur_rev,
                rev: cur_rev,
                hash,
                size: size as u64,
                noop: true,
            });
        }
        let op = OpInput {
            client_op_id: format!("restore:{version_id}:{}", uuid::Uuid::new_v4()),
            kind: OpKind::Put,
            path: path.clone(),
            blob_hash: Some(hash.clone()),
            base_rev: cur_rev,
        };
        match process_op(&tx, vault_id, device_id, &op, blobs, now)? {
            OpResult::Ok { seq, rev, .. } => {
                tx.commit()?;
                Ok(RestoreResponse {
                    path,
                    seq,
                    rev,
                    hash,
                    size: size as u64,
                    noop: false,
                })
            }
            OpResult::Error { message, .. } => Err(DbError::Invalid(message)),
            OpResult::Conflict { remote, .. } => Err(DbError::Invalid(format!(
                "unexpected restore conflict at rev {}",
                remote.rev
            ))),
        }
    }
}

fn last_seq(conn: &Connection, vault_id: &str) -> Result<u64, DbError> {
    let seq: Option<i64> = conn
        .query_row(
            "SELECT last_seq FROM vault_state WHERE vault_id = ?1",
            params![vault_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(seq.unwrap_or(0) as u64)
}

fn current_file(
    tx: &Transaction<'_>,
    vault_id: &str,
    path: &str,
) -> Result<Option<FileRow>, DbError> {
    let row = tx
        .query_row(
            "SELECT blob_hash, size, rev, deleted FROM files WHERE vault_id = ?1 AND path = ?2",
            params![vault_id, path],
            |row| {
                Ok(FileRow {
                    blob_hash: row.get(0)?,
                    size: row.get::<_, i64>(1)? as u64,
                    rev: row.get::<_, i64>(2)? as u64,
                    deleted: row.get::<_, i64>(3)? != 0,
                })
            },
        )
        .optional()?;
    Ok(row)
}

fn next_seq(tx: &Transaction<'_>, vault_id: &str) -> Result<u64, DbError> {
    let seq: i64 = tx.query_row(
        "UPDATE vault_state SET last_seq = last_seq + 1 WHERE vault_id = ?1 RETURNING last_seq",
        params![vault_id],
        |row| row.get(0),
    )?;
    Ok(seq as u64)
}

fn insert_fts_row(
    tx: &Transaction<'_>,
    vault_id: &str,
    path: &str,
    text: &str,
) -> Result<(), DbError> {
    let title = normalize_persian(&title_from_path(path));
    let body = normalize_persian(text);
    tx.execute(
        "INSERT INTO notes_fts (vault_id, path, title, body) VALUES (?1, ?2, ?3, ?4)",
        params![vault_id, path, title, body],
    )?;
    Ok(())
}

/// Rebuild `notes_fts` from live `.md` blobs using normalized Persian text.
/// Runs inside one immediate transaction together with the `user_version`
/// bump, so a crash leaves the old index/version and the migration reruns.
fn rebuild_fts(conn: &mut Connection, data_dir: &Path) -> Result<(), DbError> {
    let blobs = BlobStore::new(data_dir)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM notes_fts", [])?;
    let rows: Vec<(String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT vault_id, path, blob_hash FROM files
             WHERE deleted = 0 AND blob_hash IS NOT NULL
             ORDER BY vault_id, path",
        )?;
        let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        mapped.collect::<Result<Vec<_>, _>>()?
    };
    for (vault_id, path, blob_hash) in rows {
        if !path.ends_with(".md") {
            continue;
        }
        // A missing or non-UTF-8 blob cannot be indexed; the file row itself
        // is left untouched so it can be repaired/re-uploaded separately.
        let Ok(bytes) = blobs.read(&vault_id, &blob_hash) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        insert_fts_row(&tx, &vault_id, &path, &text)?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}

fn update_fts_for_put(
    tx: &Transaction<'_>,
    vault_id: &str,
    blobs: &BlobStore,
    path: &str,
    hash: &str,
) -> Result<(), DbError> {
    tx.execute(
        "DELETE FROM notes_fts WHERE vault_id = ?1 AND path = ?2",
        params![vault_id, path],
    )?;
    if !path.ends_with(".md") {
        return Ok(());
    }
    let bytes = match blobs.read(vault_id, hash) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(()),
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(());
    };
    insert_fts_row(tx, vault_id, path, &text)?;
    Ok(())
}

fn process_op(
    tx: &Transaction<'_>,
    vault_id: &str,
    device_id: &str,
    op: &OpInput,
    blobs: &BlobStore,
    now: i64,
) -> Result<OpResult, DbError> {
    let cid = op.client_op_id.clone();
    let error = |message: &str| OpResult::Error {
        client_op_id: cid.clone(),
        message: message.to_string(),
    };
    if cid.is_empty() || cid.len() > MAX_CLIENT_OP_ID_LEN || cid.chars().any(|c| c.is_control()) {
        return Ok(error("client_op_id must be 1-128 printable characters"));
    }

    // Idempotent replay: return the original seq without re-validating.
    let existing: Option<i64> = tx
        .query_row(
            "SELECT seq FROM ops WHERE vault_id = ?1 AND client_op_id = ?2",
            params![vault_id, cid],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(seq) = existing {
        return Ok(OpResult::Ok {
            client_op_id: cid,
            seq: seq as u64,
            rev: seq as u64,
        });
    }

    let path = match validate_user_path(&op.path) {
        Ok(path) => path,
        Err(err) => return Ok(error(&format!("invalid path: {err}"))),
    };
    let current = current_file(tx, vault_id, &path)?;
    let cur_live = current.as_ref().map(|r| !r.deleted).unwrap_or(false);
    let cur_rev = current.as_ref().map(|r| r.rev).unwrap_or(0);
    let remote = remote_state(current.as_ref());

    match op.kind {
        OpKind::Put => {
            let Some(blob_hash) = op.blob_hash.as_deref() else {
                return Ok(error("put requires blob_hash"));
            };
            if !is_valid_hash(blob_hash) {
                return Ok(error("invalid blob_hash"));
            }
            let blob_size: Option<i64> = tx
                .query_row(
                    "SELECT size FROM blobs WHERE vault_id = ?1 AND hash = ?2",
                    params![vault_id, blob_hash],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(blob_size) = blob_size else {
                return Ok(error("unknown blob: upload the blob first"));
            };
            if !blobs.exists(vault_id, blob_hash) {
                return Ok(error("blob metadata exists but content is missing"));
            }
            // A live file can only be replaced at the exact revision the
            // client saw. An absent or tombstoned path accepts either the
            // current revision or 0 (a client that never knew the path).
            let accepted = if cur_live {
                op.base_rev == cur_rev
            } else {
                op.base_rev == 0 || op.base_rev == cur_rev
            };
            if !accepted {
                return Ok(OpResult::Conflict {
                    client_op_id: cid,
                    remote,
                });
            }
            let seq = next_seq(tx, vault_id)?;
            tx.execute(
                "INSERT INTO ops (vault_id, seq, device_id, client_op_id, kind, path, blob_hash, size, base_rev, created_at)
                 VALUES (?1, ?2, ?3, ?4, 'put', ?5, ?6, ?7, ?8, ?9)",
                params![
                    vault_id,
                    seq as i64,
                    device_id,
                    cid,
                    path,
                    blob_hash,
                    blob_size,
                    op.base_rev as i64,
                    now
                ],
            )?;
            tx.execute(
                "INSERT INTO files (vault_id, path, blob_hash, size, rev, deleted, updated_by, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7)
                 ON CONFLICT(vault_id, path) DO UPDATE SET
                    blob_hash = excluded.blob_hash,
                    size = excluded.size,
                    rev = excluded.rev,
                    deleted = 0,
                    updated_by = excluded.updated_by,
                    updated_at = excluded.updated_at",
                params![vault_id, path, blob_hash, blob_size, seq as i64, device_id, now],
            )?;
            let reason = if cid.starts_with("restore:") {
                "restore"
            } else {
                "put"
            };
            tx.execute(
                "INSERT INTO file_versions (vault_id, path, blob_hash, size, rev, op_seq, actor, reason, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    vault_id,
                    path,
                    blob_hash,
                    blob_size,
                    seq as i64,
                    seq as i64,
                    device_id,
                    reason,
                    now
                ],
            )?;
            update_fts_for_put(tx, vault_id, blobs, &path, blob_hash)?;
            Ok(OpResult::Ok {
                client_op_id: cid,
                seq,
                rev: seq,
            })
        }
        OpKind::Delete => {
            if !(cur_live && op.base_rev == cur_rev) {
                return Ok(OpResult::Conflict {
                    client_op_id: cid,
                    remote,
                });
            }
            let seq = next_seq(tx, vault_id)?;
            tx.execute(
                "INSERT INTO ops (vault_id, seq, device_id, client_op_id, kind, path, blob_hash, size, base_rev, created_at)
                 VALUES (?1, ?2, ?3, ?4, 'delete', ?5, NULL, NULL, ?6, ?7)",
                params![
                    vault_id,
                    seq as i64,
                    device_id,
                    cid,
                    path,
                    op.base_rev as i64,
                    now
                ],
            )?;
            tx.execute(
                "UPDATE files SET deleted = 1, blob_hash = NULL, size = 0, rev = ?1, updated_by = ?2, updated_at = ?3
                 WHERE vault_id = ?4 AND path = ?5",
                params![seq as i64, device_id, now, vault_id, path],
            )?;
            tx.execute(
                "DELETE FROM notes_fts WHERE vault_id = ?1 AND path = ?2",
                params![vault_id, path],
            )?;
            Ok(OpResult::Ok {
                client_op_id: cid,
                seq,
                rev: seq,
            })
        }
    }
}

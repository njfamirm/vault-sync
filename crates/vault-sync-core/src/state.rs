use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{OpInput, OpKind};

/// What we last synchronized with the server for one path.
///
/// Deleted entries keep the server tombstone `rev` so a later local re-create
/// can be based on the correct revision instead of triggering a false conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BaseEntry {
    Live { hash: String, size: u64, rev: u64 },
    Deleted { rev: u64 },
}

/// Apply an accepted server op to the base file map. Shared by the CLI
/// client and the WASM plugin so both record accepted ops identically.
pub fn apply_op_success(
    files: &mut BTreeMap<String, BaseEntry>,
    kind: &OpKind,
    path: &str,
    blob_hash: Option<&str>,
    size: Option<u64>,
    rev: u64,
) {
    match kind {
        OpKind::Put => {
            files.insert(
                path.to_string(),
                BaseEntry::Live {
                    hash: blob_hash.unwrap_or_default().to_string(),
                    size: size.unwrap_or(0),
                    rev,
                },
            );
        }
        OpKind::Delete => {
            files.insert(path.to_string(), BaseEntry::Deleted { rev });
        }
    }
}

impl BaseEntry {
    pub fn rev(&self) -> u64 {
        match self {
            BaseEntry::Live { rev, .. } | BaseEntry::Deleted { rev } => *rev,
        }
    }
}

/// A durable outbox operation. `client_op_id` is stable across retries so the
/// server can deduplicate replays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingOp {
    pub client_op_id: String,
    pub kind: OpKind,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    pub base_rev: u64,
}

impl PendingOp {
    pub fn to_input(&self) -> OpInput {
        OpInput {
            client_op_id: self.client_op_id.clone(),
            kind: self.kind.clone(),
            path: self.path.clone(),
            blob_hash: self.blob_hash.clone(),
            base_rev: self.base_rev,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalState {
    pub version: u32,
    #[serde(default)]
    pub cursor: u64,
    #[serde(default)]
    pub files: BTreeMap<String, BaseEntry>,
    #[serde(default)]
    pub outbox: Vec<PendingOp>,
}

impl Default for LocalState {
    fn default() -> Self {
        Self {
            version: 1,
            cursor: 0,
            files: BTreeMap::new(),
            outbox: Vec::new(),
        }
    }
}

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::core::hash::is_valid_hash;
use crate::core::path::is_valid_vault_id;

/// Content-addressed blob storage on local disk:
/// `<data_dir>/blobs/<vault>/<hash[0..2]>/<hash>`.
///
/// Blobs are scoped per vault so identical content in two tenants never shares
/// a file or leaks existence across vaults. Writes go to a temp file, are
/// fsynced, then atomically renamed into place; concurrent identical uploads
/// are harmless because the destination content is identical.
pub struct BlobStore {
    root: PathBuf,
    tmp_dir: PathBuf,
}

impl BlobStore {
    pub fn new(data_dir: &Path) -> io::Result<Self> {
        let root = data_dir.join("blobs");
        let tmp_dir = root.join("tmp");
        fs::create_dir_all(&tmp_dir)?;
        Ok(Self { root, tmp_dir })
    }

    pub fn path(&self, vault_id: &str, hash: &str) -> io::Result<PathBuf> {
        if !is_valid_vault_id(vault_id) || !is_valid_hash(hash) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid vault id or blob hash",
            ));
        }
        Ok(self.root.join(vault_id).join(&hash[..2]).join(hash))
    }

    pub fn exists(&self, vault_id: &str, hash: &str) -> bool {
        self.path(vault_id, hash)
            .map(|p| p.is_file())
            .unwrap_or(false)
    }

    /// Store bytes that were already verified against `hash` (BLAKE3 hex).
    pub fn put(&self, vault_id: &str, hash: &str, bytes: &[u8]) -> io::Result<()> {
        let dest = self.path(vault_id, hash)?;
        if dest.is_file() {
            return Ok(());
        }
        let parent = dest
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad blob path"))?;
        fs::create_dir_all(parent)?;
        let tmp = self
            .tmp_dir
            .join(format!("{}-{}", hash, uuid::Uuid::new_v4()));
        {
            let mut file = File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        // rename over an existing identical file is safe on Unix; on Windows
        // it can fail if a concurrent writer won, in which case dest exists.
        match fs::rename(&tmp, &dest) {
            Ok(()) => Ok(()),
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                if dest.is_file() { Ok(()) } else { Err(err) }
            }
        }
    }

    pub fn read(&self, vault_id: &str, hash: &str) -> io::Result<Vec<u8>> {
        let path = self.path(vault_id, hash)?;
        let mut file = File::open(path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

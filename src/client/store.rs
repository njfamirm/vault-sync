use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::hash::{hash_bytes, hash_file_with_size};
use crate::core::path::{is_ignored_component, normalize_rel_path, safe_join, validate_user_path};
use crate::core::reconcile::LocalFile;
use crate::core::state::LocalState;
use crate::core::time::format_timestamp_compact;
use crate::error::{AppError, AppResult};

pub const META_DIR: &str = ".vault-sync";
pub const CONFIG_FILE: &str = "config.json";
pub const STATE_FILE: &str = "state.json";
pub const OUTBOX_BLOBS_DIR: &str = "outbox-blobs";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub url: String,
    pub vault_id: String,
    pub token: String,
    #[serde(default = "default_device_label")]
    pub device: String,
}

fn default_device_label() -> String {
    "device".to_string()
}

pub fn meta_dir(root: &Path) -> PathBuf {
    root.join(META_DIR)
}

pub fn config_path(root: &Path) -> PathBuf {
    meta_dir(root).join(CONFIG_FILE)
}

pub fn state_path(root: &Path) -> PathBuf {
    meta_dir(root).join(STATE_FILE)
}

pub fn outbox_blobs_dir(root: &Path) -> PathBuf {
    meta_dir(root).join(OUTBOX_BLOBS_DIR)
}

pub fn outbox_blob_path(root: &Path, hash: &str) -> PathBuf {
    outbox_blobs_dir(root).join(hash)
}

/// Create the local `.vault-sync` directory and an empty state if missing.
pub fn init_vault(root: &Path) -> AppResult<()> {
    fs::create_dir_all(root)?;
    fs::create_dir_all(meta_dir(root))?;
    fs::create_dir_all(outbox_blobs_dir(root))?;
    if !state_path(root).exists() {
        save_state(root, &LocalState::default())?;
    }
    Ok(())
}

pub fn load_state(root: &Path) -> AppResult<LocalState> {
    let path = state_path(root);
    let data = fs::read(&path).map_err(|err| {
        AppError::msg(format!(
            "cannot read {} ({err}); run `vault-sync init` in the vault first",
            path.display()
        ))
    })?;
    let state: LocalState = serde_json::from_slice(&data)
        .map_err(|err| AppError::msg(format!("corrupt state file {}: {err}", path.display())))?;
    Ok(state)
}

pub fn save_state(root: &Path, state: &LocalState) -> AppResult<()> {
    fs::create_dir_all(meta_dir(root))?;
    let bytes = serde_json::to_vec_pretty(state)?;
    atomic_write(&state_path(root), &bytes, None)
}

pub fn load_config(root: &Path) -> AppResult<Config> {
    let path = config_path(root);
    let data = fs::read(&path).map_err(|err| {
        AppError::msg(format!(
            "cannot read {} ({err}); run `vault-sync connect` first",
            path.display()
        ))
    })?;
    let config: Config = serde_json::from_slice(&data)
        .map_err(|err| AppError::msg(format!("corrupt config file {}: {err}", path.display())))?;
    Ok(config)
}

pub fn save_config(root: &Path, config: &Config) -> AppResult<()> {
    fs::create_dir_all(meta_dir(root))?;
    let bytes = serde_json::to_vec_pretty(config)?;
    atomic_write(&config_path(root), &bytes, Some(0o600))
}

/// Write `bytes` to a temp file next to `target`, fsync it, then atomically
/// rename it into place. Creates parent directories as needed. When `mode` is
/// set the file is created with those Unix permissions (e.g. 0600 for tokens).
pub fn atomic_write(target: &Path, bytes: &[u8], mode: Option<u32>) -> AppResult<()> {
    let parent = target
        .parent()
        .ok_or_else(|| AppError::msg("target path has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| AppError::msg("target path has no valid file name"))?;
    let tmp = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    sync_dir_best_effort(parent);
    Ok(())
}

fn sync_dir_best_effort(dir: &Path) {
    #[cfg(unix)]
    {
        if let Ok(handle) = File::open(dir) {
            let _ = handle.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Recursively hash regular files under `root` into a logical-path map.
/// Symlinks, reserved/internal names, and non-regular files are skipped.
pub fn scan_local(root: &Path) -> AppResult<BTreeMap<String, LocalFile>> {
    if !root.is_dir() {
        return Err(AppError::msg(format!(
            "vault directory does not exist: {}",
            root.display()
        )));
    }
    let mut files = BTreeMap::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(|err| AppError::msg(format!("cannot read {}: {err}", dir.display())))?;
        for entry in entries {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                return Err(AppError::msg(format!(
                    "unsupported non-UTF-8 file name under {}",
                    dir.display()
                )));
            };
            if is_ignored_component(name) {
                continue;
            }
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                stack.push(entry.path());
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let entry_path = entry.path();
            let rel_os = entry_path
                .strip_prefix(root)
                .map_err(|_| AppError::msg("internal error: entry escaped the vault root"))?;
            let rel_joined = rel_os
                .to_str()
                .ok_or_else(|| AppError::msg("unsupported non-UTF-8 path"))?
                .replace(std::path::MAIN_SEPARATOR, "/");
            let rel = normalize_rel_path(&rel_joined)?;
            if files.contains_key(&rel) {
                return Err(AppError::msg(format!(
                    "two local files map to the same normalized path: {rel}"
                )));
            }
            let (hash, size) = hash_file_with_size(&entry.path()).map_err(|err| {
                AppError::msg(format!("cannot read {}: {err}", entry.path().display()))
            })?;
            files.insert(rel, LocalFile { hash, size });
        }
    }
    Ok(files)
}

pub fn read_local_bytes(root: &Path, rel: &str) -> AppResult<Vec<u8>> {
    let path = safe_join(root, rel)?;
    Ok(fs::read(path)?)
}

/// Write a downloaded/restored file atomically (temp + fsync + rename) after
/// verifying its content hash and refusing paths that traverse symlinks.
pub fn write_local_atomic(
    root: &Path,
    rel: &str,
    bytes: &[u8],
    expected_hash: &str,
) -> AppResult<()> {
    let normalized = validate_user_path(rel)?;
    let actual = hash_bytes(bytes);
    if actual != expected_hash {
        return Err(AppError::msg(format!(
            "refusing to write {normalized}: content hash {actual} does not match expected {expected_hash}"
        )));
    }
    let dest = safe_join(root, &normalized)?;
    let parent = dest
        .parent()
        .ok_or_else(|| AppError::msg("target has no parent directory"))?
        .to_path_buf();
    fs::create_dir_all(&parent)?;
    // Re-check now that parent directories exist.
    let dest = safe_join(root, &normalized)?;
    let tmp = parent.join(format!(
        ".vault-sync-tmp-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    if dest.is_dir() {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::msg(format!(
            "cannot write {normalized}: a directory exists at that path"
        )));
    }
    if let Err(err) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    sync_dir_best_effort(&parent);
    Ok(())
}

/// Move a local file to its conflict-copy name. Refuses to overwrite.
pub fn move_to_conflict(root: &Path, from: &str, to: &str) -> AppResult<()> {
    let from_path = safe_join(root, from)?;
    let to_path = safe_join(root, to)?;
    if to_path.exists() {
        return Err(AppError::msg(format!(
            "conflict copy target already exists: {to}"
        )));
    }
    if let Some(parent) = to_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&from_path, &to_path)
        .map_err(|err| AppError::msg(format!("cannot move {from} to conflict copy {to}: {err}")))?;
    Ok(())
}

/// Move a locally deleted file into `.trash/<timestamp>[-n]/<path>`.
/// Returns true when a file was moved.
pub fn move_to_trash(root: &Path, rel: &str, now_unix: i64) -> AppResult<bool> {
    let src = safe_join(root, rel)?;
    if !src.exists() {
        return Ok(false);
    }
    let stamp = format_timestamp_compact(now_unix);
    let trash_root = root.join(".trash");
    let mut attempt = 1u32;
    loop {
        let dir_name = if attempt == 1 {
            stamp.clone()
        } else {
            format!("{stamp}-{attempt}")
        };
        let dest = trash_root.join(&dir_name).join(rel);
        if !dest.exists() {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(&src, &dest).map_err(|err| {
                AppError::msg(format!("cannot move {rel} to {}: {err}", dest.display()))
            })?;
            return Ok(true);
        }
        attempt += 1;
        if attempt > 10_000 {
            return Err(AppError::msg(format!(
                "could not find a free trash path for {rel}"
            )));
        }
    }
}

/// Persist blob bytes in the outbox object directory (content-addressed).
pub fn stash_outbox_bytes(root: &Path, hash: &str, bytes: &[u8]) -> AppResult<()> {
    let actual = hash_bytes(bytes);
    if actual != hash {
        return Err(AppError::msg(format!(
            "outbox blob hash mismatch: expected {hash}, got {actual}"
        )));
    }
    let path = outbox_blob_path(root, hash);
    if path.is_file() {
        return Ok(());
    }
    atomic_write(&path, bytes, None)
}

/// Remove outbox blobs that are no longer referenced by pending put ops.
pub fn cleanup_outbox_blobs(root: &Path, state: &LocalState) -> AppResult<()> {
    let keep: std::collections::BTreeSet<&str> = state
        .outbox
        .iter()
        .filter_map(|op| op.blob_hash.as_deref())
        .collect();
    let dir = outbox_blobs_dir(root);
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !keep.contains(name) {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

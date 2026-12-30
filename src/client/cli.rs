use std::path::Path;
use std::time::Duration;

use crate::client::http::ApiClient;
use crate::client::store::{Config, init_vault, load_config, load_state, save_config, scan_local};
use crate::client::sync::{SyncReport, run_sync};
use crate::core::path::is_valid_vault_id;
use crate::core::reconcile::SyncMode;
use crate::core::state::BaseEntry;
use crate::error::{AppError, AppResult};
use crate::server::blobs::BlobStore;
use crate::server::db::Database;

fn short_hash(hash: &str) -> &str {
    hash.get(..12).unwrap_or(hash)
}

pub fn cmd_init(vault: &Path) -> AppResult<()> {
    init_vault(vault)?;
    println!("initialized vault directory: {}", vault.display());
    println!(
        "next: vault-sync --vault {} connect --url <URL> --vault-id <ID> --token <TOKEN>",
        vault.display()
    );
    Ok(())
}

pub fn cmd_connect(
    vault: &Path,
    url: &str,
    token: &str,
    vault_id: &str,
    device: &str,
) -> AppResult<()> {
    if !is_valid_vault_id(vault_id) {
        return Err(AppError::msg(format!(
            "invalid vault id '{vault_id}' (use lowercase letters, digits, '_' or '-')"
        )));
    }
    if token.trim().is_empty() {
        return Err(AppError::msg("token must not be empty"));
    }
    let device = normalize_device_label(device)?;
    // Requires an initialized local state file, so `init` stays explicit.
    let _state = load_state(vault)?;
    let url = url.trim_end_matches('/').to_string();
    let api = ApiClient::new(&url, vault_id, token);
    let manifest = api
        .manifest()
        .map_err(|err| AppError::msg(format!("cannot connect to server: {err}")))?;
    save_config(
        vault,
        &Config {
            url,
            vault_id: vault_id.to_string(),
            token: token.to_string(),
            device,
        },
    )?;
    println!(
        "connected to vault '{vault_id}' at rev {} ({} live files)",
        manifest.rev,
        manifest.files.len()
    );
    Ok(())
}

fn normalize_device_label(device: &str) -> AppResult<String> {
    let trimmed = device.trim();
    let label = if trimmed.is_empty() {
        "device"
    } else {
        trimmed
    };
    if label.len() > 48 || label.chars().any(|c| c.is_control()) {
        return Err(AppError::msg(
            "device label must be at most 48 printable characters",
        ));
    }
    Ok(label.to_string())
}

pub fn cmd_sync(vault: &Path, mode: SyncMode) -> AppResult<()> {
    let report = run_sync(vault, mode)?;
    print_report(mode, &report);
    if report.errors.is_empty() {
        Ok(())
    } else {
        Err(AppError::msg(
            "sync finished with errors; failed ops were kept in the outbox",
        ))
    }
}

fn print_report(mode: SyncMode, report: &SyncReport) {
    let direction = match mode {
        SyncMode::Both => "sync",
        SyncMode::Push => "push",
        SyncMode::Pull => "pull",
    };
    if report.online {
        println!(
            "{direction}: pushed {} ops, pulled {} files, trashed {}, conflicts {}, pending outbox {} (server rev {})",
            report.pushed_ops,
            report.pulled_files,
            report.trashed_files,
            report.conflicts.len(),
            report.pending,
            report
                .server_rev
                .map(|rev| rev.to_string())
                .unwrap_or_else(|| "?".into())
        );
    } else {
        println!(
            "{direction} (offline): server unreachable; {} pending outbox ops saved for next time",
            report.pending
        );
    }
    for conflict in &report.conflicts {
        println!("conflict: {conflict}");
    }
    for error in &report.errors {
        println!("error: {error}");
    }
}

pub fn cmd_status(vault: &Path) -> AppResult<()> {
    let state = load_state(vault)?;
    let local = scan_local(vault)?;
    let local_bytes: u64 = local.values().map(|file| file.size).sum();
    let tracked_live = state
        .files
        .values()
        .filter(|entry| matches!(entry, BaseEntry::Live { .. }))
        .count();
    let tombstones = state
        .files
        .values()
        .filter(|entry| matches!(entry, BaseEntry::Deleted { .. }))
        .count();

    let config = load_config(vault).ok();
    println!("vault: {}", vault.display());
    match &config {
        Some(config) => println!(
            "server: {} (vault '{}', device '{}')",
            config.url, config.vault_id, config.device
        ),
        None => println!("server: not connected (run `vault-sync connect`)"),
    }
    println!(
        "local files: {} ({local_bytes} bytes), tracked live: {tracked_live}, tombstones: {tombstones}",
        local.len()
    );

    let mut added = 0usize;
    let mut modified = 0usize;
    let mut deleted = 0usize;
    for (path, file) in &local {
        match state.files.get(path) {
            Some(BaseEntry::Live { hash, .. }) if hash == &file.hash => {}
            Some(BaseEntry::Live { .. }) => modified += 1,
            _ => added += 1,
        }
    }
    for (path, entry) in &state.files {
        if matches!(entry, BaseEntry::Live { .. }) && !local.contains_key(path) {
            deleted += 1;
        }
    }
    println!(
        "local changes vs base: {modified} modified, {added} new, {deleted} deleted; pending outbox ops: {}; cursor: {}",
        state.outbox.len(),
        state.cursor
    );

    if let Some(config) = config {
        let api = ApiClient::new(&config.url, &config.vault_id, &config.token);
        match api.manifest() {
            Ok(manifest) => {
                let server_bytes: u64 = manifest.files.iter().map(|file| file.size).sum();
                let behind = manifest
                    .files
                    .iter()
                    .filter(|file| {
                        !matches!(
                            local.get(&file.path),
                            Some(local_file) if local_file.hash == file.hash
                        )
                    })
                    .count();
                println!(
                    "connection: online; server rev {}; server live files: {} ({server_bytes} bytes); not in sync locally: {}",
                    manifest.rev,
                    manifest.files.len(),
                    behind
                );
            }
            Err(err) => println!("connection: offline ({err})"),
        }
    }
    Ok(())
}

pub fn cmd_history(vault: &Path, path: &str) -> AppResult<()> {
    let config = load_config(vault)?;
    let api = ApiClient::new(&config.url, &config.vault_id, &config.token);
    let history = api.history(path)?;
    if history.versions.is_empty() {
        println!("no versions recorded for {}", history.path);
        return Ok(());
    }
    println!(
        "history for {} ({} versions):",
        history.path,
        history.versions.len()
    );
    for version in &history.versions {
        println!(
            "  #{}  rev={}  size={}  hash={}  reason={}  at={}",
            version.id,
            version.rev,
            version.size,
            short_hash(&version.hash),
            version.reason,
            version.created_at
        );
    }
    Ok(())
}

pub fn cmd_trash(vault: &Path) -> AppResult<()> {
    let config = load_config(vault)?;
    let api = ApiClient::new(&config.url, &config.vault_id, &config.token);
    let trash = api.trash()?;
    if trash.items.is_empty() {
        println!("server trash is empty");
        return Ok(());
    }
    println!("deleted files on server ({}):", trash.items.len());
    for item in &trash.items {
        println!(
            "  {}  rev={}  deleted_at={}  last_version={}",
            item.path,
            item.rev,
            item.deleted_at,
            item.last_version_id
                .map(|id| format!("#{id}"))
                .unwrap_or_else(|| "-".into())
        );
    }
    Ok(())
}

pub fn cmd_restore(vault: &Path, path: &str, version: Option<i64>) -> AppResult<()> {
    let config = load_config(vault)?;
    let api = ApiClient::new(&config.url, &config.vault_id, &config.token);
    let response = api.restore(path, version)?;
    if response.noop {
        println!(
            "{} already has the content of the requested version (rev {})",
            response.path, response.rev
        );
        return Ok(());
    }
    println!(
        "restored {} from history: rev {} hash {} ({} bytes)",
        response.path,
        response.rev,
        short_hash(&response.hash),
        response.size
    );
    let report = run_sync(vault, SyncMode::Pull)?;
    print_report(SyncMode::Pull, &report);
    Ok(())
}

// ------------------------------------------------------------------ admin

pub fn cmd_admin_init(data_dir: &Path, vault_id: &str, device_name: &str) -> AppResult<()> {
    if !is_valid_vault_id(vault_id) {
        return Err(AppError::msg(format!(
            "invalid vault id '{vault_id}' (use lowercase letters, digits, '_' or '-')"
        )));
    }
    let db = Database::open(data_dir)?;
    let _blobs = BlobStore::new(data_dir)?;
    let created = db.create_vault(vault_id, vault_id)?;
    let (device_id, token) = db.add_device(vault_id, device_name)?;
    println!("data dir: {}", data_dir.display());
    println!(
        "vault '{vault_id}': {}",
        if created {
            "created"
        } else {
            "already existed"
        }
    );
    println!("device id: {device_id}");
    println!("device name: {device_name}");
    println!("token (shown once, store it securely): {token}");
    Ok(())
}

pub fn cmd_admin_device_add(data_dir: &Path, vault_id: &str, name: &str) -> AppResult<()> {
    let db = Database::open(data_dir)?;
    let _blobs = BlobStore::new(data_dir)?;
    let (device_id, token) = db.add_device(vault_id, name)?;
    println!("device id: {device_id}");
    println!("vault: {vault_id}");
    println!("device name: {name}");
    println!("token (shown once, store it securely): {token}");
    Ok(())
}

pub fn cmd_admin_device_revoke(data_dir: &Path, device_id: &str) -> AppResult<()> {
    let db = Database::open(data_dir)?;
    if db.revoke_device(device_id)? {
        println!("revoked device {device_id}");
        Ok(())
    } else {
        Err(AppError::msg(format!(
            "no active device found with id {device_id}"
        )))
    }
}

pub fn cmd_admin_device_list(data_dir: &Path, vault_id: Option<&str>) -> AppResult<()> {
    let db = Database::open(data_dir)?;
    let devices = db.list_devices(vault_id)?;
    if devices.is_empty() {
        println!("no devices");
        return Ok(());
    }
    for device in devices {
        let status = match device.revoked_at {
            Some(at) => format!("revoked at {at}"),
            None => "active".to_string(),
        };
        println!(
            "{}  vault={}  name={}  created={}  {}",
            device.id, device.vault_id, device.name, device.created_at, status
        );
    }
    Ok(())
}

/// Container/local health probe: GET the hub's `/healthz` and require
/// `status == "ok"`. Uses the binary itself so images do not need curl/node.
pub fn cmd_healthcheck(url: &str) -> AppResult<()> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|err| AppError::msg(format!("healthcheck failed: {err}")))?;
    if response.status() != 200 {
        return Err(AppError::msg(format!(
            "healthcheck returned HTTP {}",
            response.status()
        )));
    }
    let body = response
        .into_string()
        .map_err(|err| AppError::msg(format!("healthcheck read failed: {err}")))?;
    let value: serde_json::Value = serde_json::from_str(&body)
        .map_err(|err| AppError::msg(format!("healthcheck returned invalid JSON: {err}")))?;
    if value.get("status").and_then(|status| status.as_str()) == Some("ok") {
        Ok(())
    } else {
        Err(AppError::msg(format!(
            "healthcheck returned unexpected status: {body}"
        )))
    }
}

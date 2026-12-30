use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use uuid::Uuid;

use crate::client::http::ApiClient;
use crate::client::store::{
    Config, cleanup_outbox_blobs, cleanup_tmp_dir, load_config, load_state, move_to_conflict,
    move_to_trash, outbox_blob_path, read_local_bytes, save_state, scan_local, stash_outbox_bytes,
    write_local_atomic,
};
use crate::clock::unix_now;
use crate::core::hash::hash_bytes;
use crate::core::model::{
    FileMeta, MAX_OPS_PER_BATCH, Manifest, OpInput, OpKind, OpResult, RemoteState,
};
use crate::core::reconcile::{
    Download, LocalMove, ReconcileCtx, SyncMode, conflict_copy_path, reconcile, reconcile_offline,
};
use crate::core::state::{BaseEntry, LocalState, PendingOp};
use crate::error::{AppError, AppResult};

const MAX_ROUNDS: usize = 8;

#[derive(Debug, Default)]
pub struct SyncReport {
    pub online: bool,
    pub pushed_ops: usize,
    pub pulled_files: usize,
    pub trashed_files: usize,
    pub conflicts: Vec<String>,
    pub errors: Vec<String>,
    pub pending: usize,
    pub server_rev: Option<u64>,
}

pub fn run_sync(root: &Path, mode: SyncMode) -> AppResult<SyncReport> {
    // Remove staging temp files left behind by an interrupted earlier sync.
    // They live under `.vault-sync/tmp` and are never scanned as vault files.
    let _ = cleanup_tmp_dir(root);
    let config = load_config(root)?;
    let mut state = load_state(root)?;
    let api = ApiClient::new(&config.url, &config.vault_id, &config.token);
    let now = unix_now();
    let ctx = ReconcileCtx {
        mode,
        device: &config.device,
        now_unix: now,
    };
    let report = SyncReport {
        online: true,
        ..Default::default()
    };

    let mut manifest = match api.manifest() {
        Ok(manifest) => manifest,
        Err(err) if err.is_offline() => return enqueue_offline(root, &mut state, mode, report),
        Err(err) => return Err(err.into()),
    };
    state.cursor = manifest.rev;

    let mut report = report;
    for _round in 0..MAX_ROUNDS {
        if mode != SyncMode::Pull && !state.outbox.is_empty() {
            match push_outbox(root, &api, &mut state, &config, &mut report)? {
                PushOutcome::Done => {
                    save_state(root, &state)?;
                    cleanup_outbox_blobs(root, &state)?;
                    if !state.outbox.is_empty() {
                        // Some ops returned per-op errors; keep them for a
                        // later retry and surface the errors now.
                        break;
                    }
                }
                PushOutcome::Offline => {
                    report.online = false;
                    report.pending = state.outbox.len();
                    report.server_rev = Some(state.cursor);
                    save_state(root, &state)?;
                    cleanup_outbox_blobs(root, &state)?;
                    return Ok(report);
                }
            }
        }

        manifest = match api.manifest() {
            Ok(manifest) => manifest,
            Err(err) if err.is_offline() => {
                report.online = false;
                report.pending = state.outbox.len();
                report.server_rev = Some(state.cursor);
                save_state(root, &state)?;
                return Ok(report);
            }
            Err(err) => return Err(err.into()),
        };
        state.cursor = manifest.rev;

        let local = scan_local(root)?;
        let plan = reconcile(&local, &state.files, &manifest, &ctx);
        report.conflicts.extend(plan.conflicts.iter().cloned());

        // Phase 1: stash blobs for new put ops from the current local files
        // (before any local move renames those files).
        let mut new_ops: Vec<PendingOp> = Vec::new();
        for planned in &plan.ops {
            if planned.kind == OpKind::Put {
                let blob_hash = planned
                    .blob_hash
                    .clone()
                    .ok_or_else(|| AppError::msg("internal error: put op without blob hash"))?;
                let bytes = read_local_bytes(root, &planned.source_path)?;
                stash_outbox_bytes(root, &blob_hash, &bytes)?;
            }
            new_ops.push(PendingOp {
                client_op_id: Uuid::new_v4().to_string(),
                kind: planned.kind.clone(),
                path: planned.path.clone(),
                blob_hash: planned.blob_hash.clone(),
                size: planned.size,
                base_rev: planned.base_rev,
            });
        }

        // Phase 2: fetch all remote blobs into memory before mutating local
        // disk. An offline failure here leaves the working tree untouched.
        let mut downloads: Vec<(Download, Vec<u8>)> = Vec::new();
        for download in &plan.downloads {
            match api.get_blob(&download.hash) {
                Ok(bytes) => downloads.push((download.clone(), bytes)),
                Err(err) if err.is_offline() => {
                    report.online = false;
                    report.pending = state.outbox.len();
                    report.server_rev = Some(state.cursor);
                    save_state(root, &state)?;
                    return Ok(report);
                }
                Err(err) => return Err(err.into()),
            }
        }

        // Phase 3: apply local moves and downloads.
        for local_move in &plan.moves {
            match local_move {
                LocalMove::ToConflict { from, to } => move_to_conflict(root, from, to)?,
                LocalMove::ToTrash { path } => {
                    if move_to_trash(root, path, now)? {
                        report.trashed_files += 1;
                    }
                }
            }
        }
        for (download, bytes) in &downloads {
            write_local_atomic(root, &download.path, bytes, &download.hash)?;
        }

        // Phase 4: persist the new state atomically.
        for (path, entry) in &plan.state_updates {
            state.files.insert(path.clone(), entry.clone());
        }
        state.outbox.extend(new_ops);
        save_state(root, &state)?;
        cleanup_outbox_blobs(root, &state)?;
        report.pulled_files += downloads.len();

        if !plan.has_work() {
            break;
        }
    }

    report.pending = state.outbox.len();
    report.server_rev = Some(state.cursor);
    Ok(report)
}

fn enqueue_offline(
    root: &Path,
    state: &mut LocalState,
    mode: SyncMode,
    mut report: SyncReport,
) -> AppResult<SyncReport> {
    report.online = false;
    if mode != SyncMode::Pull {
        let local = scan_local(root)?;
        let pending: BTreeSet<String> = state.outbox.iter().map(|op| op.path.clone()).collect();
        let planned = reconcile_offline(&local, &state.files, &pending);
        for planned_op in planned {
            if planned_op.kind == OpKind::Put {
                let blob_hash = planned_op
                    .blob_hash
                    .clone()
                    .ok_or_else(|| AppError::msg("internal error: put op without blob hash"))?;
                let bytes = read_local_bytes(root, &planned_op.source_path)?;
                stash_outbox_bytes(root, &blob_hash, &bytes)?;
            }
            state.outbox.push(PendingOp {
                client_op_id: Uuid::new_v4().to_string(),
                kind: planned_op.kind,
                path: planned_op.path,
                blob_hash: planned_op.blob_hash,
                size: planned_op.size,
                base_rev: planned_op.base_rev,
            });
        }
        save_state(root, state)?;
        cleanup_outbox_blobs(root, state)?;
    }
    report.pending = state.outbox.len();
    Ok(report)
}

enum PushOutcome {
    Done,
    Offline,
}

fn push_outbox(
    root: &Path,
    api: &ApiClient,
    state: &mut LocalState,
    config: &Config,
    report: &mut SyncReport,
) -> AppResult<PushOutcome> {
    // Upload any missing blobs referenced by the outbox. The server is
    // content-addressed and idempotent, so re-checking with HEAD is cheap.
    for op in &state.outbox {
        let Some(hash) = op.blob_hash.as_deref() else {
            continue;
        };
        let blob_path = outbox_blob_path(root, hash);
        let bytes = std::fs::read(&blob_path).map_err(|err| {
            AppError::msg(format!(
                "outbox blob {hash} is missing at {}: {err}",
                blob_path.display()
            ))
        })?;
        let actual = hash_bytes(&bytes);
        if actual != hash {
            return Err(AppError::msg(format!(
                "outbox blob {hash} is corrupt (actual hash {actual})"
            )));
        }
        match api.head_blob(hash) {
            Ok(true) => {}
            Ok(false) => match api.put_blob(hash, &bytes) {
                Ok(_) => {}
                Err(err) if err.is_offline() => return Ok(PushOutcome::Offline),
                Err(err) => return Err(err.into()),
            },
            Err(err) if err.is_offline() => return Ok(PushOutcome::Offline),
            Err(err) => return Err(err.into()),
        }
    }

    // Push the outbox in server-safe batches (initial sync can easily exceed the
    // per-request ops limit). Each batch is drained on a stack buffer; on any
    // error/offline path the unprocessed remainder is restored before returning.
    let mut pending = std::mem::take(&mut state.outbox);
    let mut remaining: Vec<PendingOp> = Vec::new();
    let mut offline = false;

    while !pending.is_empty() && !offline {
        let chunk_size = pending.len().min(MAX_OPS_PER_BATCH);
        let chunk: Vec<PendingOp> = pending.drain(..chunk_size).collect();
        let inputs: Vec<OpInput> = chunk.iter().map(PendingOp::to_input).collect();
        let response = match api.push_ops(&inputs) {
            Ok(response) => response,
            Err(err) if err.is_offline() => {
                remaining.extend(chunk);
                offline = true;
                break;
            }
            Err(err) => return Err(err.into()),
        };

        let mut ops_by_id: BTreeMap<String, PendingOp> = chunk
            .into_iter()
            .map(|op| (op.client_op_id.clone(), op))
            .collect();
        for result in response.results {
            let client_op_id = result.client_op_id().to_string();
            let Some(op) = ops_by_id.remove(&client_op_id) else {
                continue;
            };
            match result {
                OpResult::Ok { rev, .. } => {
                    apply_op_success(state, &op, rev);
                    report.pushed_ops += 1;
                }
                OpResult::Conflict { remote, .. } => {
                    if offline {
                        remaining.push(op);
                        continue;
                    }
                    let manifest = match api.manifest() {
                        Ok(manifest) => manifest,
                        Err(err) if err.is_offline() => {
                            remaining.push(op);
                            offline = true;
                            continue;
                        }
                        Err(err) => return Err(err.into()),
                    };
                    let push_ctx = PushContext { api, config };
                    match resolve_conflict(root, &push_ctx, state, &op, &remote, &manifest, report)
                    {
                        Ok(()) => {}
                        Err(ResolveError::Offline) => {
                            remaining.push(op);
                            offline = true;
                        }
                        Err(ResolveError::Fatal(err)) => return Err(err),
                    }
                }
                OpResult::Error { message, .. } => {
                    report.errors.push(format!("{}: {message}", op.path));
                    remaining.push(op);
                }
            }
        }
        remaining.extend(ops_by_id.into_values());
    }
    remaining.extend(pending);
    state.outbox = remaining;
    if offline {
        Ok(PushOutcome::Offline)
    } else {
        Ok(PushOutcome::Done)
    }
}

fn apply_op_success(state: &mut LocalState, op: &PendingOp, rev: u64) {
    crate::core::state::apply_op_success(
        &mut state.files,
        &op.kind,
        &op.path,
        op.blob_hash.as_deref(),
        op.size,
        rev,
    );
}

enum ResolveError {
    Offline,
    Fatal(AppError),
}

fn build_taken(
    local: &BTreeMap<String, crate::core::reconcile::LocalFile>,
    state: &LocalState,
    manifest: &Manifest,
) -> BTreeSet<String> {
    let mut taken = BTreeSet::new();
    taken.extend(local.keys().cloned());
    taken.extend(state.files.keys().cloned());
    taken.extend(manifest.files.iter().map(|file| file.path.clone()));
    taken.extend(manifest.tombstones.iter().map(|t| t.path.clone()));
    taken
}

struct PushContext<'a> {
    api: &'a ApiClient,
    config: &'a Config,
}

/// Resolve a single rejected op. Network fetches happen before local mutation
/// so an offline failure leaves local files and state untouched.
fn resolve_conflict(
    root: &Path,
    ctx: &PushContext<'_>,
    state: &mut LocalState,
    op: &PendingOp,
    remote: &RemoteState,
    manifest: &Manifest,
    report: &mut SyncReport,
) -> Result<(), ResolveError> {
    let path = &op.path;
    let local = scan_local(root).map_err(ResolveError::Fatal)?;

    if remote.exists {
        let remote_meta = FileMeta {
            hash: remote.hash.clone().unwrap_or_default(),
            size: remote.size.unwrap_or(0),
            rev: remote.rev,
        };
        match local.get(path) {
            Some(local_file) if local_file.hash == remote_meta.hash => {
                state.files.insert(
                    path.clone(),
                    BaseEntry::Live {
                        hash: remote_meta.hash.clone(),
                        size: remote_meta.size,
                        rev: remote_meta.rev,
                    },
                );
                report.conflicts.push(format!(
                    "{path}: already at server content (rev {})",
                    remote_meta.rev
                ));
            }
            Some(_) => {
                let bytes = match ctx.api.get_blob(&remote_meta.hash) {
                    Ok(bytes) => bytes,
                    Err(err) if err.is_offline() => return Err(ResolveError::Offline),
                    Err(err) => return Err(ResolveError::Fatal(err.into())),
                };
                let taken = build_taken(&local, state, manifest);
                let conflict_name =
                    conflict_copy_path(path, &ctx.config.device, unix_now(), &taken);
                move_to_conflict(root, path, &conflict_name).map_err(ResolveError::Fatal)?;
                write_local_atomic(root, path, &bytes, &remote_meta.hash)
                    .map_err(ResolveError::Fatal)?;
                state.files.insert(
                    path.clone(),
                    BaseEntry::Live {
                        hash: remote_meta.hash.clone(),
                        size: remote_meta.size,
                        rev: remote_meta.rev,
                    },
                );
                report.conflicts.push(format!(
                    "{path}: concurrent change; remote kept, local copy saved as {conflict_name}"
                ));
            }
            None => {
                state.files.insert(
                    path.clone(),
                    BaseEntry::Live {
                        hash: remote_meta.hash.clone(),
                        size: remote_meta.size,
                        rev: remote_meta.rev,
                    },
                );
                report.conflicts.push(format!(
                    "{path}: local deletion discarded; remote kept at rev {}",
                    remote_meta.rev
                ));
            }
        }
    } else {
        if remote.rev > 0 {
            state
                .files
                .insert(path.clone(), BaseEntry::Deleted { rev: remote.rev });
        } else {
            state.files.remove(path);
        }
        if local.contains_key(path) {
            report.conflicts.push(format!(
                "{path}: remote deleted; local content kept and re-queued"
            ));
        } else {
            report
                .conflicts
                .push(format!("{path}: already deleted on the server"));
        }
    }
    Ok(())
}

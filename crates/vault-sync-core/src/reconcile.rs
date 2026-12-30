//! The pure reconciliation engine.
//!
//! Inputs are three snapshots plus a context: what is on local disk, what we
//! last synchronized with the server, and the server manifest. Output is a
//! declarative plan of local moves, downloads, state updates and ops to push.
//! All I/O (reading blobs, writing files, HTTP) is done by the caller.
//!
//! Invariants:
//! * Remote content is never silently overwritten by local content, and local
//!   content is never silently overwritten by remote content. Whenever both
//!   sides changed the same path differently, the local bytes are preserved
//!   under a conflict-copy name and the remote version stays at the path (or,
//!   if the remote was deleted, the local bytes are moved to the copy).
//! * An op is only proposed when the local side changed relative to the base.
//!   Clean remote changes are applied locally instead of being echoed back.
//! * Server `rev` (not client clocks) is the base for every push.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::model::{FileMeta, Manifest, OpKind};
use crate::state::BaseEntry;
use crate::time::format_timestamp_compact;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    /// Push local changes; remote-only changes are left for a later pull/sync.
    Push,
    /// Pull remote changes; local-only changes are left for a later push/sync.
    Pull,
    /// Both directions.
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalFile {
    pub hash: String,
    pub size: u64,
}

/// An op the caller should persist in the outbox and push. `source_path` is
/// where the bytes currently live on local disk (for conflict copies this is
/// the original path, before the move is applied).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedOp {
    pub kind: OpKind,
    pub path: String,
    pub blob_hash: Option<String>,
    pub size: Option<u64>,
    pub base_rev: u64,
    pub source_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    pub path: String,
    pub hash: String,
    pub size: u64,
    pub rev: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "move", rename_all = "snake_case")]
pub enum LocalMove {
    /// Rename a modified local file out of the way to preserve it.
    ToConflict { from: String, to: String },
    /// Remote deletion: move the unchanged local file to the device trash.
    ToTrash { path: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub ops: Vec<PlannedOp>,
    pub downloads: Vec<Download>,
    pub moves: Vec<LocalMove>,
    pub state_updates: Vec<(String, BaseEntry)>,
    pub conflicts: Vec<String>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
            && self.downloads.is_empty()
            && self.moves.is_empty()
            && self.state_updates.is_empty()
            && self.conflicts.is_empty()
    }

    pub fn has_work(&self) -> bool {
        !self.ops.is_empty() || !self.downloads.is_empty() || !self.moves.is_empty()
    }
}

pub struct ReconcileCtx<'a> {
    pub mode: SyncMode,
    pub device: &'a str,
    pub now_unix: i64,
}

impl ReconcileCtx<'_> {
    fn do_push(&self) -> bool {
        matches!(self.mode, SyncMode::Push | SyncMode::Both)
    }

    fn do_pull(&self) -> bool {
        matches!(self.mode, SyncMode::Pull | SyncMode::Both)
    }
}

fn sanitize_device(device: &str) -> String {
    let cleaned: String = device
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "device".to_string()
    } else {
        trimmed.chars().take(24).collect()
    }
}

/// Pick a conflict-copy path that is not in `taken`:
/// `dir/name (conflict <device> <YYYYMMDD-HHMMSS>).ext`, then `... 2).ext` etc.
pub fn conflict_copy_path(
    path: &str,
    device: &str,
    now_unix: i64,
    taken: &BTreeSet<String>,
) -> String {
    let (dir, file_name) = match path.rsplit_once('/') {
        Some((dir, name)) => (format!("{dir}/"), name),
        None => (String::new(), path),
    };
    let (stem, ext) = match file_name.rfind('.') {
        Some(idx) if idx > 0 => (&file_name[..idx], &file_name[idx..]),
        _ => (file_name, ""),
    };
    let device = sanitize_device(device);
    let stamp = format_timestamp_compact(now_unix);
    let mut counter = 1u32;
    loop {
        let suffix = if counter == 1 {
            format!("conflict {device} {stamp}")
        } else {
            format!("conflict {device} {stamp} {counter}")
        };
        let candidate = format!("{dir}{stem} ({suffix}){ext}");
        if !taken.contains(&candidate) {
            return candidate;
        }
        counter += 1;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalChange {
    None,
    Deleted,
    Content,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteChange {
    None,
    Deleted,
    Content,
}

fn local_change(base: Option<&BaseEntry>, local: Option<&LocalFile>) -> LocalChange {
    match (base, local) {
        (Some(BaseEntry::Live { hash, .. }), Some(file)) => {
            if &file.hash == hash {
                LocalChange::None
            } else {
                LocalChange::Content
            }
        }
        (Some(BaseEntry::Live { .. }), None) => LocalChange::Deleted,
        (Some(BaseEntry::Deleted { .. }) | None, Some(_)) => LocalChange::Content,
        (Some(BaseEntry::Deleted { .. }) | None, None) => LocalChange::None,
    }
}

fn remote_change(
    base: Option<&BaseEntry>,
    remote_live: Option<&FileMeta>,
    remote_tomb: Option<u64>,
) -> RemoteChange {
    match base {
        Some(BaseEntry::Live { hash, .. }) => match remote_live {
            Some(meta) if &meta.hash == hash => RemoteChange::None,
            Some(_) => RemoteChange::Content,
            None => RemoteChange::Deleted,
        },
        Some(BaseEntry::Deleted { .. }) => {
            if remote_live.is_some() {
                RemoteChange::Content
            } else {
                // Still absent; a changed tombstone rev is metadata only.
                let _ = remote_tomb;
                RemoteChange::None
            }
        }
        None => {
            if remote_live.is_some() {
                RemoteChange::Content
            } else {
                RemoteChange::None
            }
        }
    }
}

/// Reconcile local disk, base state and the server manifest.
pub fn reconcile(
    local: &BTreeMap<String, LocalFile>,
    state: &BTreeMap<String, BaseEntry>,
    manifest: &Manifest,
    ctx: &ReconcileCtx<'_>,
) -> Plan {
    let (live, tombstones) = remote_view(manifest);
    reconcile_with_view(local, state, &live, &tombstones, ctx)
}

fn remote_view(manifest: &Manifest) -> (BTreeMap<String, FileMeta>, BTreeMap<String, u64>) {
    let live = manifest
        .files
        .iter()
        .map(|f| {
            (
                f.path.clone(),
                FileMeta {
                    hash: f.hash.clone(),
                    size: f.size,
                    rev: f.rev,
                },
            )
        })
        .collect();
    let tombstones = manifest
        .tombstones
        .iter()
        .map(|t| (t.path.clone(), t.rev))
        .collect();
    (live, tombstones)
}

fn reconcile_with_view(
    local: &BTreeMap<String, LocalFile>,
    state: &BTreeMap<String, BaseEntry>,
    live: &BTreeMap<String, FileMeta>,
    tombstones: &BTreeMap<String, u64>,
    ctx: &ReconcileCtx<'_>,
) -> Plan {
    let mut plan = Plan::default();
    let mut paths: BTreeSet<&str> = BTreeSet::new();
    paths.extend(local.keys().map(String::as_str));
    paths.extend(state.keys().map(String::as_str));
    paths.extend(live.keys().map(String::as_str));
    paths.extend(tombstones.keys().map(String::as_str));

    // Names already occupied locally, remotely, or known in state. Updated as
    // conflict copies are planned so two conflicts never choose the same name.
    let mut taken: BTreeSet<String> = BTreeSet::new();
    taken.extend(local.keys().cloned());
    taken.extend(state.keys().cloned());
    taken.extend(live.keys().cloned());
    taken.extend(tombstones.keys().cloned());

    let do_push = ctx.do_push();
    let do_pull = ctx.do_pull();

    for path in paths {
        let local_file = local.get(path);
        let base = state.get(path);
        let remote_live = live.get(path);
        let remote_tomb = tombstones.get(path).copied();
        let remote_rev = remote_live.map(|m| m.rev).or(remote_tomb).unwrap_or(0);

        let lc = local_change(base, local_file);
        let rc = remote_change(base, remote_live, remote_tomb);

        match (lc, rc) {
            (LocalChange::None, RemoteChange::None) => {
                // Metadata-only convergence: adopt the server rev for the same
                // content so future pushes use the right base_rev.
                match (base, remote_live, remote_tomb) {
                    (Some(BaseEntry::Live { rev, .. }), Some(meta), _) => {
                        if *rev != meta.rev {
                            plan.state_updates.push((
                                path.to_string(),
                                BaseEntry::Live {
                                    hash: meta.hash.clone(),
                                    size: meta.size,
                                    rev: meta.rev,
                                },
                            ));
                        }
                    }
                    (Some(BaseEntry::Deleted { rev }), None, Some(tomb)) => {
                        if *rev != tomb {
                            plan.state_updates
                                .push((path.to_string(), BaseEntry::Deleted { rev: tomb }));
                        }
                    }
                    (None, None, Some(tomb)) => {
                        // Record a remote tombstone so re-creating this path
                        // later uses the matching base_rev.
                        plan.state_updates
                            .push((path.to_string(), BaseEntry::Deleted { rev: tomb }));
                    }
                    _ => {}
                }
            }

            (LocalChange::None, RemoteChange::Content) => {
                let Some(meta) = remote_live else { continue };
                if !do_pull {
                    continue;
                }
                plan.downloads.push(Download {
                    path: path.to_string(),
                    hash: meta.hash.clone(),
                    size: meta.size,
                    rev: meta.rev,
                });
                plan.state_updates.push((
                    path.to_string(),
                    BaseEntry::Live {
                        hash: meta.hash.clone(),
                        size: meta.size,
                        rev: meta.rev,
                    },
                ));
            }

            (LocalChange::None, RemoteChange::Deleted) => {
                if !do_pull {
                    continue;
                }
                plan.moves.push(LocalMove::ToTrash {
                    path: path.to_string(),
                });
                plan.state_updates
                    .push((path.to_string(), BaseEntry::Deleted { rev: remote_rev }));
            }

            (LocalChange::Deleted, RemoteChange::None) => {
                if !do_push {
                    continue;
                }
                plan.ops.push(PlannedOp {
                    kind: OpKind::Delete,
                    path: path.to_string(),
                    blob_hash: None,
                    size: None,
                    base_rev: remote_rev,
                    source_path: path.to_string(),
                });
            }

            (LocalChange::Deleted, RemoteChange::Content) => {
                // Local deleted, remote modified: never drop the remote change.
                let Some(meta) = remote_live else { continue };
                if do_push {
                    plan.downloads.push(Download {
                        path: path.to_string(),
                        hash: meta.hash.clone(),
                        size: meta.size,
                        rev: meta.rev,
                    });
                    plan.state_updates.push((
                        path.to_string(),
                        BaseEntry::Live {
                            hash: meta.hash.clone(),
                            size: meta.size,
                            rev: meta.rev,
                        },
                    ));
                    plan.conflicts.push(format!(
                        "{path}: local deletion discarded because the server copy changed"
                    ));
                } else {
                    plan.conflicts.push(format!(
                        "{path}: diverged (local deletion vs remote change); run sync"
                    ));
                }
            }

            (LocalChange::Deleted, RemoteChange::Deleted) => {
                plan.state_updates
                    .push((path.to_string(), BaseEntry::Deleted { rev: remote_rev }));
            }

            (LocalChange::Content, RemoteChange::None) => {
                let Some(file) = local_file else { continue };
                if !do_push {
                    continue;
                }
                plan.ops.push(PlannedOp {
                    kind: OpKind::Put,
                    path: path.to_string(),
                    blob_hash: Some(file.hash.clone()),
                    size: Some(file.size),
                    base_rev: remote_rev,
                    source_path: path.to_string(),
                });
            }

            (LocalChange::Content, RemoteChange::Deleted) => {
                // Remote deleted, local changed: keep local bytes as a copy.
                let Some(file) = local_file else { continue };
                if !do_push {
                    plan.conflicts.push(format!(
                        "{path}: diverged (remote deletion vs local change); run sync"
                    ));
                    continue;
                }
                let conflict_name = conflict_copy_path(path, ctx.device, ctx.now_unix, &taken);
                taken.insert(conflict_name.clone());
                plan.moves.push(LocalMove::ToConflict {
                    from: path.to_string(),
                    to: conflict_name.clone(),
                });
                plan.ops.push(PlannedOp {
                    kind: OpKind::Put,
                    path: conflict_name.clone(),
                    blob_hash: Some(file.hash.clone()),
                    size: Some(file.size),
                    base_rev: 0,
                    source_path: path.to_string(),
                });
                plan.state_updates
                    .push((path.to_string(), BaseEntry::Deleted { rev: remote_rev }));
                plan.conflicts.push(format!(
                    "{path}: remote deleted while local changed; local copy saved as {conflict_name}"
                ));
            }

            (LocalChange::Content, RemoteChange::Content) => {
                let Some(file) = local_file else { continue };
                let Some(meta) = remote_live else { continue };
                if file.hash == meta.hash {
                    // Both sides converged on identical content.
                    plan.state_updates.push((
                        path.to_string(),
                        BaseEntry::Live {
                            hash: meta.hash.clone(),
                            size: meta.size,
                            rev: meta.rev,
                        },
                    ));
                    continue;
                }
                if !do_push {
                    plan.conflicts.push(format!(
                        "{path}: diverged (local and remote both changed); run sync"
                    ));
                    continue;
                }
                let conflict_name = conflict_copy_path(path, ctx.device, ctx.now_unix, &taken);
                taken.insert(conflict_name.clone());
                plan.moves.push(LocalMove::ToConflict {
                    from: path.to_string(),
                    to: conflict_name.clone(),
                });
                plan.downloads.push(Download {
                    path: path.to_string(),
                    hash: meta.hash.clone(),
                    size: meta.size,
                    rev: meta.rev,
                });
                plan.ops.push(PlannedOp {
                    kind: OpKind::Put,
                    path: conflict_name.clone(),
                    blob_hash: Some(file.hash.clone()),
                    size: Some(file.size),
                    base_rev: 0,
                    source_path: path.to_string(),
                });
                plan.state_updates.push((
                    path.to_string(),
                    BaseEntry::Live {
                        hash: meta.hash.clone(),
                        size: meta.size,
                        rev: meta.rev,
                    },
                ));
                plan.conflicts.push(format!(
                    "{path}: both sides changed; remote kept, local copy saved as {conflict_name}"
                ));
            }
        }
    }

    plan
}

/// Offline reconciliation: compare local disk only against base state and
/// enqueue puts/deletes with the last known revision. Paths that already have
/// a pending outbox op are skipped (their op is immutable until resolved).
pub fn reconcile_offline(
    local: &BTreeMap<String, LocalFile>,
    state: &BTreeMap<String, BaseEntry>,
    pending_paths: &BTreeSet<String>,
) -> Vec<PlannedOp> {
    let mut ops = Vec::new();
    let mut paths: BTreeSet<&str> = BTreeSet::new();
    paths.extend(local.keys().map(String::as_str));
    paths.extend(state.keys().map(String::as_str));
    for path in paths {
        if pending_paths.contains(path) {
            continue;
        }
        let local_file = local.get(path);
        match (state.get(path), local_file) {
            (Some(BaseEntry::Live { hash, rev, .. }), Some(file)) => {
                if &file.hash != hash {
                    ops.push(PlannedOp {
                        kind: OpKind::Put,
                        path: path.to_string(),
                        blob_hash: Some(file.hash.clone()),
                        size: Some(file.size),
                        base_rev: *rev,
                        source_path: path.to_string(),
                    });
                }
            }
            (Some(BaseEntry::Live { rev, .. }), None) => {
                ops.push(PlannedOp {
                    kind: OpKind::Delete,
                    path: path.to_string(),
                    blob_hash: None,
                    size: None,
                    base_rev: *rev,
                    source_path: path.to_string(),
                });
            }
            (Some(BaseEntry::Deleted { rev }), Some(file)) => {
                ops.push(PlannedOp {
                    kind: OpKind::Put,
                    path: path.to_string(),
                    blob_hash: Some(file.hash.clone()),
                    size: Some(file.size),
                    base_rev: *rev,
                    source_path: path.to_string(),
                });
            }
            (None, Some(file)) => {
                ops.push(PlannedOp {
                    kind: OpKind::Put,
                    path: path.to_string(),
                    blob_hash: Some(file.hash.clone()),
                    size: Some(file.size),
                    base_rev: 0,
                    source_path: path.to_string(),
                });
            }
            _ => {}
        }
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ManifestFile, Tombstone};

    fn lf(hash: &str) -> LocalFile {
        LocalFile {
            hash: hash.to_string(),
            size: hash.len() as u64,
        }
    }

    fn live(path: &str, hash: &str, rev: u64) -> ManifestFile {
        ManifestFile {
            path: path.to_string(),
            hash: hash.to_string(),
            size: hash.len() as u64,
            rev,
        }
    }

    fn base_live(hash: &str, rev: u64) -> BaseEntry {
        BaseEntry::Live {
            hash: hash.to_string(),
            size: hash.len() as u64,
            rev,
        }
    }

    fn manifest(files: Vec<ManifestFile>, tombstones: Vec<(&str, u64)>) -> Manifest {
        Manifest {
            vault_id: "main".into(),
            rev: 10,
            files,
            tombstones: tombstones
                .into_iter()
                .map(|(path, rev)| Tombstone {
                    path: path.to_string(),
                    rev,
                })
                .collect(),
        }
    }

    fn ctx(mode: SyncMode) -> ReconcileCtx<'static> {
        ReconcileCtx {
            mode,
            device: "laptop",
            now_unix: 1_767_225_600,
        }
    }

    fn map(pairs: &[(&str, LocalFile)]) -> BTreeMap<String, LocalFile> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    fn st(pairs: &[(&str, BaseEntry)]) -> BTreeMap<String, BaseEntry> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn fresh_upload_and_fresh_download() {
        let m = manifest(vec![live("remote.md", "R", 3)], vec![]);
        let local = map(&[("local.md", lf("L"))]);
        let plan = reconcile(&local, &BTreeMap::new(), &m, &ctx(SyncMode::Both));
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(plan.ops[0].path, "local.md");
        assert_eq!(plan.ops[0].base_rev, 0);
        assert_eq!(plan.downloads.len(), 1);
        assert_eq!(plan.downloads[0].path, "remote.md");
        assert!(
            plan.state_updates
                .contains(&("remote.md".into(), base_live("R", 3)))
        );
    }

    #[test]
    fn unchanged_same_hash_updates_rev_without_transfer() {
        let m = manifest(vec![live("a.md", "A", 9)], vec![]);
        let local = map(&[("a.md", lf("A"))]);
        let state = st(&[("a.md", base_live("A", 4))]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));
        assert!(plan.ops.is_empty() && plan.downloads.is_empty());
        assert_eq!(plan.state_updates, vec![("a.md".into(), base_live("A", 9))]);
    }

    #[test]
    fn remote_update_applies_when_local_unchanged() {
        let m = manifest(vec![live("a.md", "A2", 5)], vec![]);
        let local = map(&[("a.md", lf("A1"))]);
        let state = st(&[("a.md", base_live("A1", 2))]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));
        assert_eq!(plan.downloads.len(), 1);
        assert_eq!(plan.downloads[0].hash, "A2");
        assert!(plan.ops.is_empty());
    }

    #[test]
    fn remote_delete_moves_local_to_trash_and_records_tombstone() {
        let m = manifest(vec![], vec![("a.md", 7)]);
        let local = map(&[("a.md", lf("A1"))]);
        let state = st(&[("a.md", base_live("A1", 2))]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));
        assert_eq!(
            plan.moves,
            vec![LocalMove::ToTrash {
                path: "a.md".into()
            }]
        );
        assert!(plan.ops.is_empty());
        assert_eq!(
            plan.state_updates,
            vec![("a.md".into(), BaseEntry::Deleted { rev: 7 })]
        );
    }

    #[test]
    fn local_delete_pushes_delete_with_base_rev() {
        let m = manifest(vec![live("a.md", "A1", 2)], vec![]);
        let local = BTreeMap::new();
        let state = st(&[("a.md", base_live("A1", 2))]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(plan.ops[0].kind, OpKind::Delete);
        assert_eq!(plan.ops[0].base_rev, 2);
    }

    #[test]
    fn local_edit_pushes_put_with_remote_rev() {
        let m = manifest(vec![live("a.md", "A1", 6)], vec![]);
        let local = map(&[("a.md", lf("A2"))]);
        let state = st(&[("a.md", base_live("A1", 2))]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(plan.ops[0].path, "a.md");
        assert_eq!(plan.ops[0].blob_hash.as_deref(), Some("A2"));
        assert_eq!(plan.ops[0].base_rev, 6);
    }

    #[test]
    fn both_changed_keeps_remote_and_saves_local_conflict_copy() {
        let m = manifest(vec![live("dir/note.md", "R2", 5)], vec![]);
        let local = map(&[("dir/note.md", lf("L2"))]);
        let state = st(&[("dir/note.md", base_live("L1", 2))]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));

        let conflict = "dir/note (conflict laptop 20260101-000000).md";
        assert!(plan.conflicts[0].contains(conflict));
        assert_eq!(
            plan.moves,
            vec![LocalMove::ToConflict {
                from: "dir/note.md".into(),
                to: conflict.into()
            }]
        );
        assert_eq!(plan.downloads[0].hash, "R2");
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(plan.ops[0].path, conflict);
        assert_eq!(plan.ops[0].source_path, "dir/note.md");
        assert_eq!(plan.ops[0].base_rev, 0);
        assert!(
            plan.state_updates
                .contains(&("dir/note.md".into(), base_live("R2", 5)))
        );
    }

    #[test]
    fn conflict_name_avoids_existing_files_and_repeats() {
        let mut taken = BTreeSet::new();
        let first = conflict_copy_path("a.md", "laptop", 1_767_225_600, &taken);
        assert_eq!(first, "a (conflict laptop 20260101-000000).md");
        taken.insert(first);
        let second = conflict_copy_path("a.md", "laptop", 1_767_225_600, &taken);
        assert_eq!(second, "a (conflict laptop 20260101-000000 2).md");
        taken.insert(second);
        let third = conflict_copy_path("a.md", "laptop", 1_767_225_600, &taken);
        assert_eq!(third, "a (conflict laptop 20260101-000000 3).md");
        assert_eq!(
            conflict_copy_path("dir/x.tar.gz", "My Phone!", 0, &BTreeSet::new()),
            "dir/x.tar (conflict my-phone 19700101-000000).gz"
        );
        assert_eq!(
            conflict_copy_path(".env", "dev", 0, &BTreeSet::new()),
            ".env (conflict dev 19700101-000000)"
        );
    }

    #[test]
    fn remote_deleted_local_modified_moves_local_to_conflict_copy() {
        let m = manifest(vec![], vec![("a.md", 7)]);
        let local = map(&[("a.md", lf("L2"))]);
        let state = st(&[("a.md", base_live("L1", 2))]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));
        let conflict = "a (conflict laptop 20260101-000000).md";
        assert_eq!(
            plan.moves,
            vec![LocalMove::ToConflict {
                from: "a.md".into(),
                to: conflict.into()
            }]
        );
        assert!(plan.downloads.is_empty());
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(plan.ops[0].path, conflict);
        assert_eq!(plan.ops[0].base_rev, 0);
        assert!(
            plan.state_updates
                .contains(&("a.md".into(), BaseEntry::Deleted { rev: 7 }))
        );
    }

    #[test]
    fn local_deleted_remote_modified_restores_remote_and_reports_conflict() {
        let m = manifest(vec![live("a.md", "R2", 5)], vec![]);
        let local = BTreeMap::new();
        let state = st(&[("a.md", base_live("L1", 2))]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));
        assert_eq!(plan.downloads.len(), 1);
        assert!(plan.ops.is_empty());
        assert_eq!(plan.conflicts.len(), 1);
        assert!(
            plan.state_updates
                .contains(&("a.md".into(), base_live("R2", 5)))
        );
    }

    #[test]
    fn identical_both_sides_converge_without_ops() {
        let m = manifest(vec![live("a.md", "SAME", 5)], vec![]);
        let local = map(&[("a.md", lf("SAME"))]);
        let state = st(&[("a.md", base_live("OLD", 2))]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));
        assert!(plan.ops.is_empty());
        assert!(plan.downloads.is_empty());
        assert_eq!(
            plan.state_updates,
            vec![("a.md".into(), base_live("SAME", 5))]
        );
    }

    #[test]
    fn push_mode_skips_remote_only_changes() {
        let m = manifest(
            vec![live("a.md", "A2", 5), live("new.md", "N", 6)],
            vec![("gone.md", 7)],
        );
        let local = map(&[("a.md", lf("A1")), ("gone.md", lf("G1"))]);
        let state = st(&[
            ("a.md", base_live("A1", 2)),
            ("gone.md", base_live("G1", 3)),
        ]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Push));
        assert!(plan.ops.is_empty());
        assert!(plan.downloads.is_empty());
        assert!(plan.moves.is_empty());
        assert!(plan.state_updates.is_empty());
    }

    #[test]
    fn pull_mode_skips_local_only_changes_and_reports_divergence() {
        let m = manifest(
            vec![live("a.md", "R2", 5), live("b.md", "B1", 2)],
            vec![("del.md", 7)],
        );
        let local = map(&[
            ("a.md", lf("L2")),
            ("b.md", lf("B1")),
            ("new.md", lf("NEW")),
        ]);
        let state = st(&[
            ("a.md", base_live("L1", 1)),
            ("b.md", base_live("B1", 1)),
            ("del.md", base_live("D1", 1)),
        ]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Pull));
        // a.md diverged: left untouched in pull-only mode.
        assert!(plan.conflicts.iter().any(|c| c.contains("a.md")));
        assert!(plan.downloads.iter().all(|d| d.path != "a.md"));
        // b.md rev change is metadata-only and safe to adopt; del.md was
        // deleted on both sides, so only the tombstone state is recorded.
        assert_eq!(
            plan.state_updates,
            vec![
                ("b.md".into(), base_live("B1", 2)),
                ("del.md".into(), BaseEntry::Deleted { rev: 7 }),
            ]
        );
        assert!(plan.ops.is_empty());
        assert!(plan.moves.is_empty() && plan.downloads.is_empty());
        // new.md local-only not pushed.
        assert!(plan.ops.is_empty());
    }

    #[test]
    fn new_local_file_on_tombstoned_path_uses_tombstone_rev() {
        let m = manifest(vec![], vec![("a.md", 9)]);
        let local = map(&[("a.md", lf("NEW"))]);
        let state = st(&[("a.md", BaseEntry::Deleted { rev: 9 })]);
        let plan = reconcile(&local, &state, &m, &ctx(SyncMode::Both));
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(plan.ops[0].base_rev, 9);
    }

    #[test]
    fn fresh_client_creating_file_over_tombstone_is_allowed_by_push_rule() {
        let m = manifest(vec![], vec![("a.md", 9)]);
        let local = map(&[("a.md", lf("NEW"))]);
        let plan = reconcile(&local, &BTreeMap::new(), &m, &ctx(SyncMode::Both));
        assert_eq!(plan.ops.len(), 1);
        // Manifest tombstone is adopted as base_rev when known.
        assert_eq!(plan.ops[0].base_rev, 9);
    }

    #[test]
    fn offline_reconcile_enqueues_local_changes_and_skips_pending() {
        let local = map(&[
            ("mod.md", lf("M2")),
            ("new.md", lf("N")),
            ("pending.md", lf("P2")),
        ]);
        let state = st(&[
            ("mod.md", base_live("M1", 3)),
            ("gone.md", base_live("G1", 4)),
            ("pending.md", base_live("P1", 5)),
            ("same.md", base_live("S", 6)),
        ]);
        let mut local = local;
        local.insert("same.md".into(), lf("S"));
        let pending: BTreeSet<String> = ["pending.md".to_string()].into_iter().collect();
        let ops = reconcile_offline(&local, &state, &pending);
        let by_path: BTreeMap<_, _> = ops.iter().map(|o| (o.path.as_str(), o)).collect();
        assert_eq!(ops.len(), 3);
        assert_eq!(by_path["mod.md"].kind, OpKind::Put);
        assert_eq!(by_path["mod.md"].base_rev, 3);
        assert_eq!(by_path["new.md"].kind, OpKind::Put);
        assert_eq!(by_path["new.md"].base_rev, 0);
        assert_eq!(by_path["gone.md"].kind, OpKind::Delete);
        assert_eq!(by_path["gone.md"].base_rev, 4);
        assert!(!by_path.contains_key("pending.md"));
        assert!(!by_path.contains_key("same.md"));
    }

    #[test]
    fn offline_reconcile_recreate_after_tombstone_uses_tombstone_rev() {
        let local = map(&[("a.md", lf("NEW"))]);
        let state = st(&[("a.md", BaseEntry::Deleted { rev: 8 })]);
        let ops = reconcile_offline(&local, &state, &BTreeSet::new());
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].base_rev, 8);
    }
}

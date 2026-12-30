//! WebAssembly (wasm-bindgen) facade over `vault-sync-core`.
//!
//! The Obsidian plugin consumes these exports directly; no sync, hashing,
//! path, link, frontmatter, or Persian normalization logic is reimplemented
//! in TypeScript. Data crosses the boundary as JSON strings/bytes so the
//! same serde types used by the CLI and server are exercised end to end.
//!
//! Each export is a thin wrapper over a plain Rust `*_impl` function, which is
//! unit-tested natively; the plugin tests execute the real WASM build.

use std::collections::{BTreeMap, BTreeSet};

use wasm_bindgen::prelude::*;

use vault_sync_core::frontmatter::{
    parse_frontmatter, set_frontmatter_field as core_set_frontmatter_field,
};
use vault_sync_core::hash::{hash_bytes as core_hash_bytes, is_valid_hash as core_is_valid_hash};
use vault_sync_core::links::{
    extract_markdown_links as core_extract_markdown_links,
    extract_wikilink_targets as core_extract_wikilink_targets,
    resolve_link_target as core_resolve_link_target,
    resolve_markdown_link as core_resolve_markdown_link, rewrite_links as core_rewrite_links,
};
use vault_sync_core::model::{Manifest, OpKind};
use vault_sync_core::path::{
    is_ignored_component as core_is_ignored_component, is_reserved_path as core_is_reserved_path,
    normalize_rel_path as core_normalize_rel_path, validate_user_path as core_validate_user_path,
};
use vault_sync_core::reconcile::{
    LocalFile, ReconcileCtx, SyncMode, conflict_copy_path as core_conflict_copy_path,
    reconcile as core_reconcile, reconcile_offline as core_reconcile_offline,
};
use vault_sync_core::search::{
    build_fts_query as core_build_fts_query, title_from_path as core_title_from_path,
};
use vault_sync_core::state::{BaseEntry, apply_op_success as core_apply_op_success};
use vault_sync_core::text::normalize_persian as core_normalize_persian;
use vault_sync_core::time::format_timestamp_compact as core_format_timestamp_compact;

fn js_err(err: impl std::fmt::Display) -> JsError {
    JsError::new(&err.to_string())
}

fn parse_json<T: serde::de::DeserializeOwned>(value: &str, label: &str) -> Result<T, String> {
    serde_json::from_str(value).map_err(|err| format!("invalid {label} JSON: {err}"))
}

fn stringify<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|err| err.to_string())
}

// ------------------------------------------------------------ impl functions

fn normalize_rel_path_impl(input: &str) -> Result<String, String> {
    core_normalize_rel_path(input).map_err(|err| err.to_string())
}

fn validate_user_path_impl(input: &str) -> Result<String, String> {
    core_validate_user_path(input).map_err(|err| err.to_string())
}

fn extract_wikilink_targets_impl(text: &str) -> Result<String, String> {
    stringify(&core_extract_wikilink_targets(text))
}

fn resolve_link_target_impl(target: &str, live_paths_json: &str) -> Result<Option<String>, String> {
    let live: BTreeSet<String> = parse_json(live_paths_json, "live_paths")?;
    Ok(core_resolve_link_target(target, &live))
}

fn extract_markdown_links_impl(text: &str) -> Result<String, String> {
    stringify(&core_extract_markdown_links(text))
}

fn resolve_markdown_link_impl(
    target: &str,
    from_path: &str,
    live_paths_json: &str,
) -> Result<Option<String>, String> {
    let live: BTreeSet<String> = parse_json(live_paths_json, "live_paths")?;
    Ok(core_resolve_markdown_link(target, from_path, &live))
}

fn rewrite_links_impl(
    text: &str,
    from_path: &str,
    old_path: &str,
    new_path: &str,
    live_paths_json: &str,
) -> Result<String, String> {
    let live: BTreeSet<String> = parse_json(live_paths_json, "live_paths")?;
    Ok(core_rewrite_links(
        text, from_path, old_path, new_path, &live,
    ))
}

fn parse_frontmatter_impl(text: &str) -> Result<String, String> {
    stringify(&parse_frontmatter(text))
}

fn apply_op_success_impl(
    files_json: &str,
    kind: &str,
    path: &str,
    blob_hash: Option<&str>,
    size: Option<f64>,
    rev: f64,
) -> Result<String, String> {
    let mut files: BTreeMap<String, BaseEntry> = parse_json(files_json, "files")?;
    let kind = OpKind::parse(kind).ok_or_else(|| "kind must be 'put' or 'delete'".to_string())?;
    core_apply_op_success(
        &mut files,
        &kind,
        path,
        blob_hash,
        size.map(|value| value as u64),
        rev as u64,
    );
    stringify(&files)
}

fn reconcile_impl(
    local_json: &str,
    state_json: &str,
    manifest_json: &str,
    mode: &str,
    device: &str,
    now_unix: f64,
) -> Result<String, String> {
    let local: BTreeMap<String, LocalFile> = parse_json(local_json, "local")?;
    let state: BTreeMap<String, BaseEntry> = parse_json(state_json, "state")?;
    let manifest: Manifest = parse_json(manifest_json, "manifest")?;
    let mode = match mode {
        "push" => SyncMode::Push,
        "pull" => SyncMode::Pull,
        "both" => SyncMode::Both,
        other => return Err(format!("invalid sync mode: {other}")),
    };
    let ctx = ReconcileCtx {
        mode,
        device,
        now_unix: now_unix as i64,
    };
    stringify(&core_reconcile(&local, &state, &manifest, &ctx))
}

fn reconcile_offline_impl(
    local_json: &str,
    state_json: &str,
    pending_paths_json: &str,
) -> Result<String, String> {
    let local: BTreeMap<String, LocalFile> = parse_json(local_json, "local")?;
    let state: BTreeMap<String, BaseEntry> = parse_json(state_json, "state")?;
    let pending: BTreeSet<String> = parse_json(pending_paths_json, "pending_paths")?;
    stringify(&core_reconcile_offline(&local, &state, &pending))
}

fn conflict_copy_path_impl(
    path: &str,
    device: &str,
    now_unix: f64,
    taken_json: &str,
) -> Result<String, String> {
    let taken: BTreeSet<String> = parse_json(taken_json, "taken")?;
    Ok(core_conflict_copy_path(
        path,
        device,
        now_unix as i64,
        &taken,
    ))
}

// -------------------------------------------------------------------- hash

#[wasm_bindgen(js_name = hashBytes)]
pub fn hash_bytes(bytes: &[u8]) -> String {
    core_hash_bytes(bytes)
}

#[wasm_bindgen(js_name = isValidHash)]
pub fn is_valid_hash(value: &str) -> bool {
    core_is_valid_hash(value)
}

// -------------------------------------------------------------------- path

#[wasm_bindgen(js_name = normalizeRelPath)]
pub fn normalize_rel_path(input: &str) -> Result<String, JsError> {
    normalize_rel_path_impl(input).map_err(js_err)
}

#[wasm_bindgen(js_name = validateUserPath)]
pub fn validate_user_path(input: &str) -> Result<String, JsError> {
    validate_user_path_impl(input).map_err(js_err)
}

#[wasm_bindgen(js_name = isReservedPath)]
pub fn is_reserved_path(normalized: &str) -> bool {
    core_is_reserved_path(normalized)
}

#[wasm_bindgen(js_name = isIgnoredComponent)]
pub fn is_ignored_component(name: &str) -> bool {
    core_is_ignored_component(name)
}

// ------------------------------------------------------- search / Persian

#[wasm_bindgen(js_name = normalizePersian)]
pub fn normalize_persian(input: &str) -> String {
    core_normalize_persian(input)
}

#[wasm_bindgen(js_name = buildFtsQuery)]
pub fn build_fts_query(raw: &str) -> Option<String> {
    core_build_fts_query(raw)
}

#[wasm_bindgen(js_name = titleFromPath)]
pub fn title_from_path(path: &str) -> String {
    core_title_from_path(path)
}

// ------------------------------------------------------------------- links

#[wasm_bindgen(js_name = extractWikilinkTargets)]
pub fn extract_wikilink_targets(text: &str) -> Result<String, JsError> {
    extract_wikilink_targets_impl(text).map_err(js_err)
}

#[wasm_bindgen(js_name = resolveLinkTarget)]
pub fn resolve_link_target(target: &str, live_paths_json: &str) -> Result<Option<String>, JsError> {
    resolve_link_target_impl(target, live_paths_json).map_err(js_err)
}

#[wasm_bindgen(js_name = extractMarkdownLinks)]
pub fn extract_markdown_links(text: &str) -> Result<String, JsError> {
    extract_markdown_links_impl(text).map_err(js_err)
}

#[wasm_bindgen(js_name = resolveMarkdownLink)]
pub fn resolve_markdown_link(
    target: &str,
    from_path: &str,
    live_paths_json: &str,
) -> Result<Option<String>, JsError> {
    resolve_markdown_link_impl(target, from_path, live_paths_json).map_err(js_err)
}

#[wasm_bindgen(js_name = rewriteLinks)]
pub fn rewrite_links(
    text: &str,
    from_path: &str,
    old_path: &str,
    new_path: &str,
    live_paths_json: &str,
) -> Result<String, JsError> {
    rewrite_links_impl(text, from_path, old_path, new_path, live_paths_json).map_err(js_err)
}

// ------------------------------------------------------------- frontmatter

#[wasm_bindgen(js_name = parseFrontmatter)]
pub fn parse_frontmatter_json(text: &str) -> Result<String, JsError> {
    parse_frontmatter_impl(text).map_err(js_err)
}

#[wasm_bindgen(js_name = setFrontmatterField)]
pub fn set_frontmatter_field(text: &str, key: &str, value: &str) -> Option<String> {
    core_set_frontmatter_field(text, key, value)
}

// ------------------------------------------------------------------- state

#[wasm_bindgen(js_name = applyOpSuccess)]
pub fn apply_op_success_json(
    files_json: &str,
    kind: &str,
    path: &str,
    blob_hash: Option<String>,
    size: Option<f64>,
    rev: f64,
) -> Result<String, JsError> {
    apply_op_success_impl(files_json, kind, path, blob_hash.as_deref(), size, rev).map_err(js_err)
}

// --------------------------------------------------------------- reconcile

#[wasm_bindgen(js_name = reconcile)]
pub fn reconcile_json(
    local_json: &str,
    state_json: &str,
    manifest_json: &str,
    mode: &str,
    device: &str,
    now_unix: f64,
) -> Result<String, JsError> {
    reconcile_impl(
        local_json,
        state_json,
        manifest_json,
        mode,
        device,
        now_unix,
    )
    .map_err(js_err)
}

#[wasm_bindgen(js_name = reconcileOffline)]
pub fn reconcile_offline_json(
    local_json: &str,
    state_json: &str,
    pending_paths_json: &str,
) -> Result<String, JsError> {
    reconcile_offline_impl(local_json, state_json, pending_paths_json).map_err(js_err)
}

#[wasm_bindgen(js_name = conflictCopyPath)]
pub fn conflict_copy_path_json(
    path: &str,
    device: &str,
    now_unix: f64,
    taken_json: &str,
) -> Result<String, JsError> {
    conflict_copy_path_impl(path, device, now_unix, taken_json).map_err(js_err)
}

// -------------------------------------------------------------------- time

#[wasm_bindgen(js_name = formatTimestampCompact)]
pub fn format_timestamp_compact(unix_secs: f64) -> String {
    core_format_timestamp_compact(unix_secs as i64)
}

/// Maximum ops accepted in one `POST /ops` request; clients chunk to this.
#[wasm_bindgen(js_name = maxOpsPerBatch)]
pub fn max_ops_per_batch() -> u32 {
    vault_sync_core::model::MAX_OPS_PER_BATCH as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn hash_path_and_persian_helpers() {
        let hash = hash_bytes(b"hello");
        assert!(is_valid_hash(&hash));
        assert_eq!(hash, vault_sync_core::hash::hash_bytes(b"hello"));

        assert!(normalize_rel_path_impl("a/./b").is_err());
        assert_eq!(validate_user_path_impl("notes/a.md").unwrap(), "notes/a.md");
        assert!(validate_user_path_impl("../escape").is_err());
        assert!(is_reserved_path(".trash/x"));
        assert!(is_ignored_component(".git"));

        assert_eq!(normalize_persian("كتاب علي"), "کتاب علی");
        assert_eq!(build_fts_query("می‌رود").as_deref(), Some("\"میرود\"*"));
        assert_eq!(title_from_path("notes/daily.md"), "daily");
        assert_eq!(format_timestamp_compact(1_767_225_600.0), "20260101-000000");
        assert_eq!(max_ops_per_batch(), 500);
    }

    #[test]
    fn link_rewrite_markdown_and_frontmatter() {
        let live = json!(["Alpha.md", "archive/Alpha.md", "index.md"]).to_string();
        let targets = extract_wikilink_targets_impl("[[Alpha]] and [[archive/Alpha|A]]").unwrap();
        assert_eq!(targets, r#"["Alpha","archive/Alpha"]"#);
        assert_eq!(
            resolve_link_target_impl("Alpha", &live).unwrap().as_deref(),
            Some("Alpha.md")
        );
        let md = extract_markdown_links_impl("[x](Alpha.md) ![i](img.png)").unwrap();
        let parsed: Value = serde_json::from_str(&md).unwrap();
        assert_eq!(parsed[0]["target"], "Alpha.md");
        assert_eq!(parsed[1]["is_image"], true);
        assert_eq!(
            resolve_markdown_link_impl("Alpha.md", "index.md", &live)
                .unwrap()
                .as_deref(),
            Some("Alpha.md")
        );
        let rewritten = rewrite_links_impl(
            "[[Alpha]] [x](Alpha.md)",
            "index.md",
            "Alpha.md",
            "archive/Alpha.md",
            &live,
        )
        .unwrap();
        assert_eq!(rewritten, "[[archive/Alpha]] [x](archive/Alpha.md)");

        let info = parse_frontmatter_impl("---\ntitle: T\ntags: [a]\n---\nbody").unwrap();
        let value: Value = serde_json::from_str(&info).unwrap();
        assert_eq!(value["present"], true);
        assert_eq!(value["title"], "T");
        assert_eq!(value["tags"], json!(["a"]));
        let updated = core_set_frontmatter_field("body", "title", "New").unwrap();
        assert_eq!(updated, "---\ntitle: New\n---\nbody");
        assert_eq!(core_set_frontmatter_field("body", "bad key", "x"), None);
    }

    #[test]
    fn reconcile_and_offline_plans_as_cli_compatible_json() {
        let local = json!({
            "new.md": {"hash": hash_bytes(b"N"), "size": 1},
            "remote.md": {"hash": hash_bytes(b"R"), "size": 1}
        })
        .to_string();
        let state = json!({
            "remote.md": {"state": "live", "hash": hash_bytes(b"R"), "size": 1, "rev": 1}
        })
        .to_string();
        let manifest = json!({
            "vault_id": "main",
            "rev": 3,
            "files": [],
            "tombstones": [{"path": "remote.md", "rev": 3}]
        })
        .to_string();

        let plan_json =
            reconcile_impl(&local, &state, &manifest, "both", "laptop", 1_767_225_600.0).unwrap();
        let plan: Value = serde_json::from_str(&plan_json).unwrap();
        let ops = plan["ops"].as_array().unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0]["kind"], "put");
        assert_eq!(ops[0]["path"], "new.md");
        assert_eq!(ops[0]["base_rev"], 0);
        assert_eq!(ops[0]["source_path"], "new.md");
        assert_eq!(ops[0]["size"], 1);
        let moves = plan["moves"].as_array().unwrap();
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[0]["move"], "to_trash");
        assert_eq!(moves[0]["path"], "remote.md");
        let updates = plan["state_updates"].as_array().unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0][0], "remote.md");
        assert_eq!(updates[0][1]["state"], "deleted");
        assert_eq!(updates[0][1]["rev"], 3);
        assert_eq!(plan["conflicts"], json!([]));
        assert_eq!(plan["downloads"], json!([]));

        // Conflict naming is deterministic and comes from the same core.
        let taken = json!(["a.md"]).to_string();
        assert_eq!(
            conflict_copy_path_impl("a.md", "laptop", 1_767_225_600.0, &taken).unwrap(),
            "a (conflict laptop 20260101-000000).md"
        );

        // Offline reconciliation.
        let offline_local = json!({
            "new.md": {"hash": hash_bytes(b"N2"), "size": 2},
            "deleted.md": {"hash": hash_bytes(b"D"), "size": 1},
            "pending.md": {"hash": hash_bytes(b"P2"), "size": 2}
        })
        .to_string();
        let offline_state = json!({
            "new.md": {"state": "deleted", "rev": 3},
            "gone.md": {"state": "live", "hash": hash_bytes(b"G"), "size": 1, "rev": 4},
            "pending.md": {"state": "live", "hash": hash_bytes(b"P"), "size": 1, "rev": 5}
        })
        .to_string();
        let offline = reconcile_offline_impl(
            &offline_local,
            &offline_state,
            &json!(["pending.md"]).to_string(),
        )
        .unwrap();
        let offline_ops: Value = serde_json::from_str(&offline).unwrap();
        let offline_ops = offline_ops.as_array().unwrap();
        let find = |path: &str| {
            offline_ops
                .iter()
                .find(|op| op["path"] == path)
                .unwrap_or_else(|| panic!("missing offline op for {path}: {offline_ops:?}"))
        };
        assert_eq!(offline_ops.len(), 3);
        assert_eq!(find("new.md")["kind"], "put");
        assert_eq!(find("new.md")["base_rev"], 3);
        assert_eq!(find("deleted.md")["kind"], "put");
        assert_eq!(find("deleted.md")["base_rev"], 0);
        assert_eq!(find("gone.md")["kind"], "delete");
        assert_eq!(find("gone.md")["base_rev"], 4);

        // Accepted-op state transition.
        let files =
            apply_op_success_impl("{}", "put", "a.md", Some(&hash_bytes(b"A")), Some(1.0), 7.0)
                .unwrap();
        let files: Value = serde_json::from_str(&files).unwrap();
        assert_eq!(files["a.md"]["state"], "live");
        assert_eq!(files["a.md"]["rev"], 7);
        let files =
            apply_op_success_impl(&files.to_string(), "delete", "a.md", None, None, 8.0).unwrap();
        let files: Value = serde_json::from_str(&files).unwrap();
        assert_eq!(files["a.md"], json!({"state": "deleted", "rev": 8}));

        // Invalid inputs fail loudly instead of guessing.
        assert!(reconcile_impl("not json", "{}", "{}", "both", "d", 0.0).is_err());
        assert!(reconcile_impl("{}", "{}", "{}", "sideways", "d", 0.0).is_err());
        assert!(apply_op_success_impl("{}", "rename", "a.md", None, None, 1.0).is_err());
    }
}

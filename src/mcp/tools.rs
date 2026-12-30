use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::client::http::ApiError;
use crate::core::hash::hash_bytes;
use crate::core::model::{OpInput, OpKind, OpResult};
use crate::core::path::{RESERVED_COMPONENTS, validate_user_path};
use crate::mcp::backend::VaultBackend;

pub const TOOL_NAMES: [&str; 9] = [
    "vault_map",
    "list",
    "read_note",
    "read_file",
    "write_note",
    "write_file",
    "edit_file",
    "search",
    "note_links",
];

#[derive(Debug)]
pub struct ToolError {
    pub code: &'static str,
    pub message: String,
    pub details: Option<Value>,
}

impl ToolError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(code: &'static str, message: impl Into<String>, details: Value) -> Self {
        Self {
            code,
            message: message.into(),
            details: Some(details),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_arguments", message)
    }
}

pub fn success_result(payload: Value) -> Value {
    let text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

pub fn error_result(err: &ToolError) -> Value {
    let mut error = json!({ "code": err.code, "message": err.message });
    if let Some(details) = &err.details {
        error["details"] = details.clone();
    }
    let payload = json!({ "untrusted": true, "error": error });
    let text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": true
    })
}

struct Args<'a> {
    map: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    fn new(value: &'a Value) -> Result<Self, ToolError> {
        let map = value
            .as_object()
            .ok_or_else(|| ToolError::invalid("tool arguments must be a JSON object"))?;
        Ok(Self { map })
    }

    fn required_str(&self, key: &str) -> Result<&'a str, ToolError> {
        match self.map.get(key) {
            Some(Value::String(value)) => Ok(value),
            Some(Value::Null) | None => Err(ToolError::invalid(format!(
                "missing required string argument '{key}'"
            ))),
            Some(_) => Err(ToolError::invalid(format!(
                "argument '{key}' must be a string"
            ))),
        }
    }

    fn optional_str(&self, key: &str) -> Result<Option<&'a str>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value)),
            Some(_) => Err(ToolError::invalid(format!(
                "argument '{key}' must be a string"
            ))),
        }
    }

    fn optional_bool(&self, key: &str, default: bool) -> Result<bool, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => Err(ToolError::invalid(format!(
                "argument '{key}' must be a boolean"
            ))),
        }
    }

    fn optional_u64(&self, key: &str) -> Result<Option<u64>, ToolError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(number)) => number.as_u64().map(Some).ok_or_else(|| {
                ToolError::invalid(format!("argument '{key}' must be a non-negative integer"))
            }),
            Some(_) => Err(ToolError::invalid(format!(
                "argument '{key}' must be a non-negative integer"
            ))),
        }
    }
}

fn validated_path(args: &Args<'_>, key: &str) -> Result<String, ToolError> {
    let raw = args.required_str(key)?;
    validate_user_path(raw).map_err(|err| ToolError::invalid(format!("invalid {key}: {err}")))
}

fn validated_prefix(raw: &str) -> Result<String, ToolError> {
    let normalized: String = raw.nfc().collect();
    if normalized.len() > 1024
        || normalized.starts_with('/')
        || normalized.contains('\\')
        || normalized.chars().any(|c| c == '\0' || c.is_control())
    {
        return Err(ToolError::invalid("invalid prefix"));
    }
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    for component in trimmed.split('/') {
        if component.is_empty()
            || component == "."
            || component == ".."
            || RESERVED_COMPONENTS.contains(&component)
        {
            return Err(ToolError::invalid("invalid prefix"));
        }
    }
    Ok(normalized)
}

fn map_api_error(err: ApiError) -> ToolError {
    match err {
        ApiError::Unauthorized(message) => ToolError::new(
            "unauthorized",
            format!("vault-sync authentication failed: {message}"),
        ),
        ApiError::Transport(message) => ToolError::new(
            "unavailable",
            format!("vault-sync server unreachable: {message}"),
        ),
        ApiError::Server {
            status,
            code,
            message,
        } => ToolError::new(
            "server_error",
            format!("server error {status} ({code}): {message}"),
        ),
        ApiError::Protocol(message) => ToolError::new("protocol_error", message),
    }
}

fn ensure_blob(api: &dyn VaultBackend, hash: &str, bytes: &[u8]) -> Result<(), ToolError> {
    let exists = api.head_blob(hash).map_err(map_api_error)?;
    if !exists {
        api.put_blob(hash, bytes).map_err(map_api_error)?;
    }
    Ok(())
}

fn push_single(api: &dyn VaultBackend, op: OpInput) -> Result<u64, ToolError> {
    let path = op.path.clone();
    let response = api
        .push_ops(std::slice::from_ref(&op))
        .map_err(map_api_error)?;
    let result = response
        .results
        .into_iter()
        .next()
        .ok_or_else(|| ToolError::new("protocol_error", "empty push response"))?;
    match result {
        OpResult::Ok { rev, .. } => Ok(rev),
        OpResult::Conflict { remote, .. } => Err(ToolError::with_details(
            "conflict",
            "the file changed on the server; re-read it and retry",
            json!({ "path": path, "remote": remote }),
        )),
        OpResult::Error { message, .. } => Err(ToolError::new("rejected", message)),
    }
}

fn char_count_exceeds(text: &str, max_chars: usize) -> bool {
    text.chars().nth(max_chars).is_some()
}

fn take_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => text[..idx].to_string(),
        None => text.to_string(),
    }
}

fn vault_map(api: &dyn VaultBackend, vault_id: &str, args: &Args<'_>) -> Result<Value, ToolError> {
    let limit = args.optional_u64("limit")?.unwrap_or(200).clamp(1, 500) as usize;
    let offset = args.optional_u64("offset")?.unwrap_or(0) as usize;
    let manifest = api.manifest().map_err(map_api_error)?;
    let total = manifest.files.len();
    let total_bytes: u64 = manifest.files.iter().map(|file| file.size).sum();
    let files: Vec<Value> = manifest
        .files
        .iter()
        .skip(offset)
        .take(limit)
        .map(|file| json!({ "path": file.path, "size": file.size, "rev": file.rev }))
        .collect();
    let returned = files.len();
    let truncated = offset.saturating_add(returned) < total;
    let mut payload = json!({
        "untrusted": true,
        "vault": vault_id,
        "rev": manifest.rev,
        "total_files": total,
        "total_bytes": total_bytes,
        "deleted_files": manifest.tombstones.len(),
        "offset": offset,
        "limit": limit,
        "returned": returned,
        "truncated": truncated,
        "files": files
    });
    if truncated {
        payload["hint"] = json!(format!(
            "more files exist; call vault_map with offset={}",
            offset + returned
        ));
    }
    Ok(payload)
}

fn list(api: &dyn VaultBackend, vault_id: &str, args: &Args<'_>) -> Result<Value, ToolError> {
    let prefix = match args.optional_str("prefix")? {
        Some(raw) => validated_prefix(raw)?,
        None => String::new(),
    };
    let limit = args.optional_u64("limit")?.unwrap_or(200).clamp(1, 500) as usize;
    let offset = args.optional_u64("offset")?.unwrap_or(0) as usize;
    let manifest = api.manifest().map_err(map_api_error)?;
    let matching: Vec<_> = manifest
        .files
        .iter()
        .filter(|file| file.path.starts_with(&prefix))
        .collect();
    let total = matching.len();
    let files: Vec<Value> = matching
        .iter()
        .skip(offset)
        .take(limit)
        .map(|file| json!({ "path": file.path, "size": file.size, "rev": file.rev }))
        .collect();
    let returned = files.len();
    let truncated = offset.saturating_add(returned) < total;
    let mut payload = json!({
        "untrusted": true,
        "vault": vault_id,
        "rev": manifest.rev,
        "prefix": prefix,
        "total": total,
        "offset": offset,
        "limit": limit,
        "returned": returned,
        "truncated": truncated,
        "files": files
    });
    if truncated {
        payload["hint"] = json!(format!(
            "more files match; call list with offset={}",
            offset + returned
        ));
    }
    Ok(payload)
}

fn read_file(api: &dyn VaultBackend, vault_id: &str, args: &Args<'_>) -> Result<Value, ToolError> {
    let path = validated_path(args, "path")?;
    let max_chars = args
        .optional_u64("max_chars")?
        .unwrap_or(20_000)
        .clamp(256, 100_000) as usize;
    let start_line = args.optional_u64("start_line")?.unwrap_or(1).max(1) as usize;
    let max_lines = args
        .optional_u64("max_lines")?
        .unwrap_or(400)
        .clamp(1, 5000) as usize;
    let manifest = api.manifest().map_err(map_api_error)?;
    let file = manifest
        .files
        .iter()
        .find(|file| file.path == path)
        .ok_or_else(|| ToolError::new("not_found", format!("file not found: {path}")))?;
    let bytes = api.get_blob(&file.hash).map_err(map_api_error)?;
    let Ok(text) = String::from_utf8(bytes) else {
        return Err(ToolError::with_details(
            "not_text",
            format!("{path} is not valid UTF-8 text"),
            json!({
                "path": path,
                "hash": file.hash,
                "size": file.size,
                "rev": file.rev,
                "hint": "binary files are not returned by read tools in this version"
            }),
        ));
    };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let total_lines = lines.len();
    let start_idx = start_line.saturating_sub(1).min(total_lines);
    let end_idx = start_idx.saturating_add(max_lines).min(total_lines);
    let mut content: String = lines[start_idx..end_idx].concat();
    let mut truncated = end_idx < total_lines;
    if char_count_exceeds(&content, max_chars) {
        content = take_chars(&content, max_chars);
        truncated = true;
    }
    let mut payload = json!({
        "untrusted": true,
        "vault": vault_id,
        "path": path,
        "hash": file.hash,
        "size": file.size,
        "rev": file.rev,
        "content": content,
        "start_line": start_line,
        "end_line": end_idx,
        "total_lines": total_lines,
        "truncated": truncated
    });
    if truncated {
        payload["hint"] =
            json!("output truncated; narrow with start_line/max_lines or raise max_chars");
    }
    Ok(payload)
}

fn write_file(api: &dyn VaultBackend, args: &Args<'_>) -> Result<Value, ToolError> {
    let path = validated_path(args, "path")?;
    let content = args.required_str("content")?;
    let expected = args.optional_str("expected_hash")?;
    let manifest = api.manifest().map_err(map_api_error)?;
    let current = manifest.files.iter().find(|file| file.path == path);
    let base_rev = match current {
        Some(file) => match expected {
            None => {
                return Err(ToolError::with_details(
                    "conflict",
                    format!("{path} already exists; pass expected_hash to overwrite it"),
                    json!({
                        "path": path,
                        "current": {
                            "exists": true,
                            "hash": file.hash,
                            "size": file.size,
                            "rev": file.rev
                        }
                    }),
                ));
            }
            Some(expected_hash) if expected_hash != file.hash => {
                return Err(ToolError::with_details(
                    "conflict",
                    "expected_hash does not match the current file",
                    json!({
                        "path": path,
                        "current": {
                            "exists": true,
                            "hash": file.hash,
                            "size": file.size,
                            "rev": file.rev
                        },
                        "expected_hash": expected_hash
                    }),
                ));
            }
            Some(_) => file.rev,
        },
        None => {
            if let Some(expected_hash) = expected {
                return Err(ToolError::with_details(
                    "conflict",
                    "expected_hash was provided but the file does not exist",
                    json!({
                        "path": path,
                        "current": { "exists": false },
                        "expected_hash": expected_hash
                    }),
                ));
            }
            manifest
                .tombstones
                .iter()
                .find(|tombstone| tombstone.path == path)
                .map(|tombstone| tombstone.rev)
                .unwrap_or(0)
        }
    };
    let bytes = content.as_bytes();
    let hash = hash_bytes(bytes);
    ensure_blob(api, &hash, bytes)?;
    let rev = push_single(
        api,
        OpInput {
            client_op_id: format!("mcp:{}", Uuid::new_v4()),
            kind: OpKind::Put,
            path: path.clone(),
            blob_hash: Some(hash.clone()),
            base_rev,
        },
    )?;
    Ok(json!({
        "untrusted": true,
        "ok": true,
        "path": path,
        "hash": hash,
        "size": bytes.len(),
        "rev": rev
    }))
}

fn edit_file(api: &dyn VaultBackend, args: &Args<'_>) -> Result<Value, ToolError> {
    let path = validated_path(args, "path")?;
    let old_string = args.required_str("old_string")?;
    if old_string.is_empty() {
        return Err(ToolError::invalid("old_string must not be empty"));
    }
    let new_string = args.required_str("new_string")?;
    let replace_all = args.optional_bool("replace_all", false)?;
    let expected = args.optional_str("expected_hash")?;
    let manifest = api.manifest().map_err(map_api_error)?;
    let file = manifest
        .files
        .iter()
        .find(|file| file.path == path)
        .ok_or_else(|| ToolError::new("not_found", format!("file not found: {path}")))?;
    if let Some(expected_hash) = expected
        && expected_hash != file.hash
    {
        return Err(ToolError::with_details(
            "conflict",
            "expected_hash does not match the current file",
            json!({
                "path": path,
                "current": {
                    "exists": true,
                    "hash": file.hash,
                    "size": file.size,
                    "rev": file.rev
                },
                "expected_hash": expected_hash
            }),
        ));
    }
    let bytes = api.get_blob(&file.hash).map_err(map_api_error)?;
    let Ok(text) = String::from_utf8(bytes) else {
        return Err(ToolError::with_details(
            "not_text",
            format!("{path} is not valid UTF-8 text"),
            json!({ "path": path, "hash": file.hash, "rev": file.rev }),
        ));
    };
    let matches = text.matches(old_string).count();
    if matches == 0 {
        return Err(ToolError::with_details(
            "not_found",
            format!("old_string was not found in {path}"),
            json!({ "path": path, "hash": file.hash, "rev": file.rev }),
        ));
    }
    if matches > 1 && !replace_all {
        return Err(ToolError::with_details(
            "ambiguous",
            format!(
                "old_string matched {matches} times in {path}; add surrounding context or set replace_all=true"
            ),
            json!({ "path": path, "matches": matches, "rev": file.rev }),
        ));
    }
    let (updated, replacements) = if replace_all {
        (text.replace(old_string, new_string), matches)
    } else {
        (text.replacen(old_string, new_string, 1), 1)
    };
    if updated == text {
        return Ok(json!({
            "untrusted": true,
            "ok": true,
            "changed": false,
            "path": path,
            "hash": file.hash,
            "size": file.size,
            "rev": file.rev,
            "replacements": 0
        }));
    }
    let new_bytes = updated.as_bytes();
    let new_hash = hash_bytes(new_bytes);
    ensure_blob(api, &new_hash, new_bytes)?;
    let rev = push_single(
        api,
        OpInput {
            client_op_id: format!("mcp:{}", Uuid::new_v4()),
            kind: OpKind::Put,
            path: path.clone(),
            blob_hash: Some(new_hash.clone()),
            base_rev: file.rev,
        },
    )?;
    Ok(json!({
        "untrusted": true,
        "ok": true,
        "changed": true,
        "path": path,
        "hash": new_hash,
        "size": new_bytes.len(),
        "rev": rev,
        "replacements": replacements
    }))
}

fn search(api: &dyn VaultBackend, args: &Args<'_>) -> Result<Value, ToolError> {
    let query = args.required_str("query")?;
    if query.trim().is_empty() {
        return Err(ToolError::invalid("query must not be empty"));
    }
    let limit = args.optional_u64("limit")?.unwrap_or(20).clamp(1, 100) as u32;
    let response = api.search(query, limit).map_err(map_api_error)?;
    let results: Vec<Value> = response
        .results
        .iter()
        .map(|result| {
            json!({
                "path": result.path,
                "title": result.title,
                "snippet": result.snippet
            })
        })
        .collect();
    let mut payload = json!({
        "untrusted": true,
        "query": response.query,
        "limit": limit,
        "returned": results.len(),
        "results": results
    });
    if payload["returned"].as_u64() == Some(limit as u64) {
        payload["hint"] =
            json!("result count reached the limit; narrow the query or raise limit (max 100)");
    }
    Ok(payload)
}

fn note_links(api: &dyn VaultBackend, args: &Args<'_>) -> Result<Value, ToolError> {
    let path = validated_path(args, "path")?;
    let response = match api.links(&path) {
        Ok(response) => response,
        Err(ApiError::Server { status: 404, .. }) => {
            return Err(ToolError::new(
                "not_found",
                format!("file not found: {path}"),
            ));
        }
        Err(err) => return Err(map_api_error(err)),
    };
    let links: Vec<Value> = response
        .links
        .iter()
        .map(|link| json!({ "target": link.target, "resolved": link.resolved }))
        .collect();
    Ok(json!({
        "untrusted": true,
        "path": response.path,
        "links": links,
        "unresolved": response.unresolved,
        "backlinks": response.backlinks
    }))
}

pub fn call_tool(
    api: &dyn VaultBackend,
    vault_id: &str,
    name: &str,
    arguments: &Value,
) -> Result<Value, ToolError> {
    let args = Args::new(arguments)?;
    match name {
        "vault_map" => vault_map(api, vault_id, &args),
        "list" => list(api, vault_id, &args),
        "read_note" | "read_file" => read_file(api, vault_id, &args),
        "write_note" | "write_file" => write_file(api, &args),
        "edit_file" => edit_file(api, &args),
        "search" => search(api, &args),
        "note_links" => note_links(api, &args),
        other => Err(ToolError::new(
            "unknown_tool",
            format!("unknown tool: {other}"),
        )),
    }
}

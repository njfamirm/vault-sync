pub mod backend;
pub mod protocol;
pub mod tools;

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::Value;

use crate::client::http::ApiClient;
use crate::client::store::load_config;
use crate::error::{AppError, AppResult};
use crate::mcp::backend::VaultBackend;

#[derive(Debug, Default, Clone)]
pub struct McpOptions {
    pub url: Option<String>,
    pub token: Option<String>,
    pub vault_id: Option<String>,
    pub vault_dir: Option<PathBuf>,
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Resolve MCP connection settings with precedence: CLI flags, environment
/// (`VAULT_SYNC_URL`, `VAULT_SYNC_TOKEN`, `VAULT_SYNC_VAULT_ID`), then the
/// `.vault-sync/config.json` of `--vault-dir`.
pub fn resolve_options(options: McpOptions) -> AppResult<(String, String, String)> {
    let config = match &options.vault_dir {
        Some(dir) => Some(load_config(dir)?),
        None => None,
    };
    let url = options
        .url
        .or_else(|| non_empty_env("VAULT_SYNC_URL"))
        .or_else(|| config.as_ref().map(|config| config.url.clone()));
    let token = options
        .token
        .or_else(|| non_empty_env("VAULT_SYNC_TOKEN"))
        .or_else(|| config.as_ref().map(|config| config.token.clone()));
    let vault_id = options
        .vault_id
        .or_else(|| non_empty_env("VAULT_SYNC_VAULT_ID"))
        .or_else(|| config.as_ref().map(|config| config.vault_id.clone()));
    match (url, token, vault_id) {
        (Some(url), Some(token), Some(vault_id)) => Ok((url, token, vault_id)),
        _ => Err(AppError::msg(
            "missing MCP connection settings: pass --url/--token/--vault-id, set VAULT_SYNC_URL/VAULT_SYNC_TOKEN/VAULT_SYNC_VAULT_ID, or pass --vault-dir",
        )),
    }
}

pub struct McpHandler {
    api: Box<dyn VaultBackend>,
    vault_id: String,
}

impl McpHandler {
    pub fn new(api: impl VaultBackend + 'static, vault_id: String) -> Self {
        Self {
            api: Box::new(api),
            vault_id,
        }
    }

    /// Handle one JSON-RPC message. Returns `None` for notifications (no reply).
    pub fn handle_message(&self, message: &Value) -> Option<Value> {
        if !message.is_object() {
            return Some(protocol::error_response(
                None,
                -32600,
                "Invalid Request: expected a JSON object",
            ));
        }
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return if message.get("id").is_some() {
                Some(protocol::error_response(
                    message.get("id").cloned(),
                    -32600,
                    "Invalid Request: missing method",
                ))
            } else {
                None
            };
        };
        let is_notification = message.get("id").is_none() || method.starts_with("notifications/");
        if is_notification {
            return None;
        }
        let id = message.get("id").cloned();
        let response = match method {
            "initialize" => Ok(protocol::initialize_result(message)),
            "ping" => Ok(serde_json::json!({})),
            "tools/list" => Ok(serde_json::json!({
                "tools": protocol::tool_definitions()
            })),
            "tools/call" => self.handle_tools_call(message),
            other => Err((-32601, format!("Method not found: {other}"))),
        };
        Some(match response {
            Ok(result) => protocol::success_response(id, result),
            Err((code, msg)) => protocol::error_response(id, code, &msg),
        })
    }

    fn handle_tools_call(&self, message: &Value) -> Result<Value, (i64, String)> {
        let params = message.get("params").and_then(Value::as_object).ok_or((
            -32602,
            "Invalid params: params must be an object".to_string(),
        ))?;
        let name = params.get("name").and_then(Value::as_str).ok_or((
            -32602,
            "Invalid params: params.name is required".to_string(),
        ))?;
        if !tools::TOOL_NAMES.contains(&name) {
            return Err((-32602, format!("Unknown tool: {name}")));
        }
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        Ok(
            match tools::call_tool(self.api.as_ref(), &self.vault_id, name, &arguments) {
                Ok(payload) => tools::success_result(payload),
                Err(err) => tools::error_result(&err),
            },
        )
    }
}

/// Run the MCP server over stdio using newline-delimited JSON-RPC 2.0.
/// Only JSON-RPC responses are written to stdout; diagnostics never go there.
pub fn run_stdio(options: McpOptions) -> AppResult<()> {
    let (url, token, vault_id) = resolve_options(options)?;
    let api = ApiClient::new(&url, &vault_id, &token);
    let handler = McpHandler::new(api, vault_id);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(message) => handler.handle_message(&message),
            Err(err) => Some(protocol::error_response(
                None,
                -32700,
                &format!("Parse error: {err}"),
            )),
        };
        if let Some(response) = response {
            let serialized = serde_json::to_string(&response)?;
            writeln!(out, "{serialized}")?;
            out.flush()?;
        }
    }
    Ok(())
}

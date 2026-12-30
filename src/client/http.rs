use std::io::Read;
use std::time::Duration;

use serde::de::DeserializeOwned;
use thiserror::Error;

use crate::core::hash::hash_bytes;
use crate::core::model::{
    BlobInfo, HistoryResponse, LinksResponse, Manifest, OpInput, OpsResponse, PushRequest,
    PushResponse, RestoreRequest, RestoreResponse, SearchResponse, TrashResponse,
};

#[derive(Debug, Error)]
pub enum ApiError {
    #[error("network error: {0}")]
    Transport(String),
    #[error("server error ({status}): {code}: {message}")]
    Server {
        status: u16,
        code: String,
        message: String,
    },
    #[error("authentication failed: {0}")]
    Unauthorized(String),
    #[error("protocol error: {0}")]
    Protocol(String),
}

impl ApiError {
    /// True when the request never got an HTTP response (connection refused,
    /// timeout, DNS, ...). Used to switch into offline/outbox mode.
    pub fn is_offline(&self) -> bool {
        matches!(self, ApiError::Transport(_))
    }
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[derive(serde::Deserialize)]
struct ErrorBody {
    error: String,
    #[serde(default)]
    message: String,
}

fn handle_ureq_error(err: ureq::Error) -> ApiError {
    match err {
        ureq::Error::Status(status, response) => {
            let text = response.into_string().unwrap_or_default();
            let parsed: Option<ErrorBody> = serde_json::from_str(&text).ok();
            let (code, message) = match parsed {
                Some(body) => (body.error, body.message),
                None => (
                    "http_error".to_string(),
                    text.chars().take(200).collect::<String>(),
                ),
            };
            if status == 401 || status == 403 {
                ApiError::Unauthorized(format!("{code}: {message}"))
            } else {
                ApiError::Server {
                    status,
                    code,
                    message,
                }
            }
        }
        ureq::Error::Transport(transport) => ApiError::Transport(transport.to_string()),
    }
}

fn parse_json<T: DeserializeOwned>(text: &str) -> Result<T, ApiError> {
    serde_json::from_str(text)
        .map_err(|err| ApiError::Protocol(format!("invalid JSON response: {err}")))
}

/// Synchronous HTTP client for the vault-sync API. Used by the CLI and by the
/// native MCP server; both share the same device token and vault scope.
pub struct ApiClient {
    base: String,
    vault_id: String,
    auth: String,
    agent: ureq::Agent,
}

impl ApiClient {
    pub fn new(base_url: &str, vault_id: &str, token: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .build();
        Self {
            base: base_url.trim_end_matches('/').to_string(),
            vault_id: vault_id.to_string(),
            auth: format!("Bearer {token}"),
            agent,
        }
    }

    fn url(&self, suffix: &str) -> String {
        format!("{}/v1/vaults/{}/{}", self.base, self.vault_id, suffix)
    }

    fn get_text(&self, url: &str) -> Result<String, ApiError> {
        let response = self
            .agent
            .get(url)
            .set("Authorization", &self.auth)
            .call()
            .map_err(handle_ureq_error)?;
        response
            .into_string()
            .map_err(|err| ApiError::Protocol(format!("failed to read response: {err}")))
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T, ApiError> {
        parse_json(&self.get_text(url)?)
    }

    pub fn health_check(&self) -> Result<(), ApiError> {
        let response = self
            .agent
            .get(&format!("{}/healthz", self.base))
            .call()
            .map_err(handle_ureq_error)?;
        let text = response
            .into_string()
            .map_err(|err| ApiError::Protocol(err.to_string()))?;
        let _: serde_json::Value = parse_json(&text)?;
        Ok(())
    }

    pub fn manifest(&self) -> Result<Manifest, ApiError> {
        self.get_json(&self.url("manifest"))
    }

    pub fn list_ops(&self, after: u64, limit: u32) -> Result<OpsResponse, ApiError> {
        self.get_json(&format!("{}?after={after}&limit={limit}", self.url("ops")))
    }

    pub fn push_ops(&self, ops: &[OpInput]) -> Result<PushResponse, ApiError> {
        let body = serde_json::to_string(&PushRequest { ops: ops.to_vec() })
            .map_err(|err| ApiError::Protocol(err.to_string()))?;
        let result = self
            .agent
            .post(&self.url("ops"))
            .set("Authorization", &self.auth)
            .set("Content-Type", "application/json")
            .send_string(&body);
        let response = match result {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) if status == 409 || status == 422 => {
                response
            }
            Err(err) => return Err(handle_ureq_error(err)),
        };
        let text = response
            .into_string()
            .map_err(|err| ApiError::Protocol(format!("failed to read response: {err}")))?;
        parse_json(&text)
    }

    pub fn head_blob(&self, hash: &str) -> Result<bool, ApiError> {
        match self
            .agent
            .head(&self.url(&format!("blobs/{hash}")))
            .set("Authorization", &self.auth)
            .call()
        {
            Ok(_) => Ok(true),
            Err(ureq::Error::Status(404, _)) => Ok(false),
            Err(err) => Err(handle_ureq_error(err)),
        }
    }

    pub fn put_blob(&self, hash: &str, bytes: &[u8]) -> Result<BlobInfo, ApiError> {
        let response = self
            .agent
            .put(&self.url(&format!("blobs/{hash}")))
            .set("Authorization", &self.auth)
            .set("Content-Type", "application/octet-stream")
            .send_bytes(bytes)
            .map_err(handle_ureq_error)?;
        let text = response
            .into_string()
            .map_err(|err| ApiError::Protocol(err.to_string()))?;
        parse_json(&text)
    }

    pub fn get_blob(&self, hash: &str) -> Result<Vec<u8>, ApiError> {
        let response = self
            .agent
            .get(&self.url(&format!("blobs/{hash}")))
            .set("Authorization", &self.auth)
            .call()
            .map_err(handle_ureq_error)?;
        let mut bytes = Vec::new();
        let reader = response.into_reader();
        reader
            .take(256 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|err| ApiError::Transport(err.to_string()))?;
        let actual = hash_bytes(&bytes);
        if actual != hash {
            return Err(ApiError::Protocol(format!(
                "downloaded blob hash mismatch: expected {hash}, got {actual}"
            )));
        }
        Ok(bytes)
    }

    pub fn history(&self, path: &str) -> Result<HistoryResponse, ApiError> {
        self.get_json(&format!(
            "{}?path={}",
            self.url("history"),
            percent_encode(path)
        ))
    }

    pub fn trash(&self) -> Result<TrashResponse, ApiError> {
        self.get_json(&self.url("trash"))
    }

    pub fn restore(
        &self,
        path: &str,
        version_id: Option<i64>,
    ) -> Result<RestoreResponse, ApiError> {
        let body = serde_json::to_string(&RestoreRequest {
            path: path.to_string(),
            version_id,
        })
        .map_err(|err| ApiError::Protocol(err.to_string()))?;
        let response = self
            .agent
            .post(&self.url("restore"))
            .set("Authorization", &self.auth)
            .set("Content-Type", "application/json")
            .send_string(&body)
            .map_err(handle_ureq_error)?;
        let text = response
            .into_string()
            .map_err(|err| ApiError::Protocol(err.to_string()))?;
        parse_json(&text)
    }

    pub fn search(&self, query: &str, limit: u32) -> Result<SearchResponse, ApiError> {
        self.get_json(&format!(
            "{}?q={}&limit={limit}",
            self.url("search"),
            percent_encode(query)
        ))
    }

    pub fn links(&self, path: &str) -> Result<LinksResponse, ApiError> {
        self.get_json(&format!(
            "{}?path={}",
            self.url("links"),
            percent_encode(path)
        ))
    }
}

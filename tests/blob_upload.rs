use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::Method;
use axum::middleware::{self, Next};
use axum::response::Response;
use serde_json::{Value, json};
use tempfile::TempDir;

use vault_sync::client::http::ApiClient;
use vault_sync::client::store::{Config, init_vault, save_config};
use vault_sync::client::sync::{SyncReport, run_sync};
use vault_sync::core::hash::hash_bytes;
use vault_sync::core::reconcile::SyncMode;
use vault_sync::mcp::McpHandler;
use vault_sync::server::api::{AppState, DEFAULT_MAX_OPS_PER_BATCH, router};
use vault_sync::server::blobs::BlobStore;
use vault_sync::server::db::Database;

#[derive(Clone, Default)]
struct Counters {
    inner: Arc<Mutex<HashMap<String, HashMap<&'static str, usize>>>>,
}

impl Counters {
    fn record(&self, method: &str, hash: &str) {
        let key = if method == "PUT" { "put" } else { "head" };
        let mut inner = self.inner.lock().unwrap();
        *inner
            .entry(hash.to_string())
            .or_default()
            .entry(key)
            .or_insert(0) += 1;
    }

    fn puts(&self, hash: &str) -> usize {
        self.inner
            .lock()
            .unwrap()
            .get(hash)
            .and_then(|counts| counts.get("put"))
            .copied()
            .unwrap_or(0)
    }

    fn heads(&self, hash: &str) -> usize {
        self.inner
            .lock()
            .unwrap()
            .get(hash)
            .and_then(|counts| counts.get("head"))
            .copied()
            .unwrap_or(0)
    }

    fn total_puts(&self) -> usize {
        self.inner
            .lock()
            .unwrap()
            .values()
            .map(|counts| counts.get("put").copied().unwrap_or(0))
            .sum()
    }
}

async fn count_blob_requests(
    State(counters): State<Counters>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    if (method == Method::PUT || method == Method::HEAD)
        && path.contains("/blobs/")
        && let Some(hash) = path.rsplit('/').next()
    {
        counters.record(method.as_str(), hash);
    }
    next.run(request).await
}

async fn start_server(data_dir: &Path) -> (String, String, Counters) {
    let db = Arc::new(Database::open(data_dir).unwrap());
    db.create_vault("main", "main").unwrap();
    let (_device_id, token) = db.add_device("main", "bootstrap").unwrap();
    let blobs = Arc::new(BlobStore::new(data_dir).unwrap());
    let state = AppState {
        db,
        blobs,
        max_blob_bytes: 64 * 1024 * 1024,
        max_ops_per_batch: DEFAULT_MAX_OPS_PER_BATCH,
    };
    let counters = Counters::default();
    let app = router(state).layer(middleware::from_fn_with_state(
        counters.clone(),
        count_blob_requests,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), token, counters)
}

fn setup_vault(dir: &Path, url: &str, token: &str, device: &str) {
    fs::create_dir_all(dir).unwrap();
    init_vault(dir).unwrap();
    save_config(
        dir,
        &Config {
            url: url.to_string(),
            vault_id: "main".to_string(),
            token: token.to_string(),
            device: device.to_string(),
        },
    )
    .unwrap();
}

async fn sync(vault: &Path, mode: SyncMode) -> SyncReport {
    let vault = vault.to_path_buf();
    tokio::task::spawn_blocking(move || run_sync(&vault, mode))
        .await
        .unwrap()
        .unwrap()
}

async fn manifest(url: &str, token: &str) -> Value {
    let url = url.to_string();
    let token = token.to_string();
    tokio::task::spawn_blocking(move || {
        let api = ApiClient::new(&url, "main", &token);
        serde_json::to_value(api.manifest().unwrap()).unwrap()
    })
    .await
    .unwrap()
}

async fn mcp_tool(url: &str, token: &str, name: &str, arguments: Value) -> (bool, Value) {
    let url = url.to_string();
    let token = token.to_string();
    let name = name.to_string();
    tokio::task::spawn_blocking(move || {
        let handler = McpHandler::new(ApiClient::new(&url, "main", &token), "main".to_string());
        let response = handler
            .handle_message(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }))
            .unwrap();
        let result = &response["result"];
        let is_error = result["isError"].as_bool().unwrap();
        let text = result["content"][0]["text"].as_str().unwrap();
        (is_error, serde_json::from_str(text).unwrap())
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn existing_blobs_are_never_reuploaded_for_renames_duplicates_mcp_or_resume() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("server");
    let (url, token, counters) = start_server(&data_dir).await;
    let vault_a = tmp.path().join("vault-a");
    setup_vault(&vault_a, &url, &token, "laptop");

    // Initial upload: HEAD misses, one PUT.
    let content_x = b"# Shared note\nsame bytes across paths\n";
    let hash_x = hash_bytes(content_x);
    fs::write(vault_a.join("a.md"), content_x).unwrap();
    let report = sync(&vault_a, SyncMode::Both).await;
    assert_eq!(report.pushed_ops, 1);
    assert_eq!(counters.puts(&hash_x), 1);
    assert_eq!(counters.heads(&hash_x), 1);

    // Local rename becomes delete(a.md) + put(renamed.md) with the same blob
    // hash: the client HEADs first, sees it exists, and never PUTs it again.
    fs::rename(vault_a.join("a.md"), vault_a.join("renamed.md")).unwrap();
    let heads_before = counters.heads(&hash_x);
    let report = sync(&vault_a, SyncMode::Both).await;
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert_eq!(
        report.pushed_ops, 2,
        "rename = delete old path + put new path"
    );
    assert_eq!(
        counters.puts(&hash_x),
        1,
        "rename must not re-upload the blob"
    );
    assert!(
        counters.heads(&hash_x) > heads_before,
        "client must HEAD the blob before deciding to skip PUT"
    );
    let remote = manifest(&url, &token).await;
    let files = remote["files"].as_array().unwrap();
    assert!(files.iter().any(|file| file["path"] == "renamed.md"));
    assert!(!files.iter().any(|file| file["path"] == "a.md"));
    assert!(
        remote["tombstones"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tombstone| tombstone["path"] == "a.md")
    );

    // Two new files with duplicate content: both ops push, but only HEADs.
    fs::write(vault_a.join("dup1.md"), content_x).unwrap();
    fs::write(vault_a.join("dup2.md"), content_x).unwrap();
    let report = sync(&vault_a, SyncMode::Both).await;
    assert_eq!(report.pushed_ops, 2);
    assert_eq!(
        counters.puts(&hash_x),
        1,
        "duplicate content must not be PUT again"
    );
    let remote = manifest(&url, &token).await;
    assert_eq!(remote["files"].as_array().unwrap().len(), 3);

    // A brand-new device with empty state and the same content (different
    // path) HEADs and reuses the existing blob instead of uploading it.
    let vault_b = tmp.path().join("vault-b");
    setup_vault(&vault_b, &url, &token, "desktop");
    fs::write(vault_b.join("fresh-device.md"), content_x).unwrap();
    let report = sync(&vault_b, SyncMode::Both).await;
    assert_eq!(report.pushed_ops, 1);
    assert_eq!(report.pulled_files, 3);
    assert_eq!(
        counters.puts(&hash_x),
        1,
        "fresh device must reuse the existing blob"
    );

    // MCP write tools share the same HEAD-before-PUT rule.
    let content_y = b"mcp content\n";
    let hash_y = hash_bytes(content_y);
    let (is_error, created) = mcp_tool(
        &url,
        &token,
        "write_file",
        json!({ "path": "notes/mcp.md", "content": "mcp content\n" }),
    )
    .await;
    assert!(!is_error, "{created}");
    assert_eq!(counters.puts(&hash_y), 1);
    let (is_error, copied) = mcp_tool(
        &url,
        &token,
        "write_file",
        json!({ "path": "notes/mcp-copy.md", "content": "mcp content\n" }),
    )
    .await;
    assert!(!is_error, "{copied}");
    assert_eq!(
        counters.puts(&hash_y),
        1,
        "MCP duplicate content must not PUT again"
    );

    // edit_file produces new content -> one PUT; reusing that content skips PUT.
    let (is_error, edited) = mcp_tool(
        &url,
        &token,
        "edit_file",
        json!({ "path": "notes/mcp.md", "old_string": "mcp", "new_string": "edited mcp" }),
    )
    .await;
    assert!(!is_error, "{edited}");
    let hash_z = hash_bytes(b"edited mcp content\n");
    assert_eq!(counters.puts(&hash_z), 1);
    let (is_error, third) = mcp_tool(
        &url,
        &token,
        "write_file",
        json!({ "path": "notes/mcp-third.md", "content": "edited mcp content\n" }),
    )
    .await;
    assert!(!is_error, "{third}");
    assert_eq!(counters.puts(&hash_z), 1);

    // Resume a sync that crashed after one of two blobs was uploaded: the
    // pre-uploaded blob is detected by HEAD and not uploaded a second time.
    let vault_c = tmp.path().join("vault-c");
    setup_vault(&vault_c, &url, &token, "resume");
    let content_p: &[u8] = b"pending P\n";
    let content_q: &[u8] = b"pending Q\n";
    let hash_p = hash_bytes(content_p);
    let hash_q = hash_bytes(content_q);
    let upload_url = url.clone();
    let upload_token = token.clone();
    let upload_hash = hash_p.clone();
    tokio::task::spawn_blocking(move || {
        ApiClient::new(&upload_url, "main", &upload_token)
            .put_blob(&upload_hash, content_p)
            .unwrap();
    })
    .await
    .unwrap();
    assert_eq!(counters.puts(&hash_p), 1);
    fs::write(vault_c.join("p.md"), content_p).unwrap();
    fs::write(vault_c.join("q.md"), content_q).unwrap();
    let report = sync(&vault_c, SyncMode::Both).await;
    assert_eq!(report.pushed_ops, 2);
    assert_eq!(
        counters.puts(&hash_p),
        1,
        "already-uploaded blob must not be PUT again after a resume"
    );
    assert_eq!(counters.puts(&hash_q), 1);
    let remote = manifest(&url, &token).await;
    let files = remote["files"].as_array().unwrap();
    assert!(files.iter().any(|file| file["path"] == "p.md"));
    assert!(files.iter().any(|file| file["path"] == "q.md"));

    // Exactly five blobs were ever PUT: X, Y, Z, P and Q.
    assert_eq!(counters.total_puts(), 5);
}

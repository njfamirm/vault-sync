use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

use vault_sync::core::hash::hash_bytes;
use vault_sync::server::api::{AppState, DEFAULT_MAX_OPS_PER_BATCH, router};
use vault_sync::server::blobs::BlobStore;
use vault_sync::server::db::Database;

struct TestApp {
    app: Router,
    state: AppState,
    _dir: TempDir,
    token_alpha: String,
    token_alpha_2: String,
    token_beta: String,
    device_alpha: String,
}

fn test_app(max_blob_bytes: usize) -> TestApp {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(dir.path()).unwrap());
    db.create_vault("alpha", "alpha").unwrap();
    db.create_vault("beta", "beta").unwrap();
    let (device_alpha, token_alpha) = db.add_device("alpha", "laptop").unwrap();
    let (_device_alpha_2, token_alpha_2) = db.add_device("alpha", "desktop").unwrap();
    let (_device_beta, token_beta) = db.add_device("beta", "phone").unwrap();
    let blobs = Arc::new(BlobStore::new(dir.path()).unwrap());
    let state = AppState {
        db,
        blobs,
        max_blob_bytes,
        max_ops_per_batch: DEFAULT_MAX_OPS_PER_BATCH,
    };
    let app = router(state.clone());
    TestApp {
        app,
        state,
        _dir: dir,
        token_alpha,
        token_alpha_2,
        token_beta,
        device_alpha,
    }
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Body,
    content_type: Option<&str>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }
    let request = builder.body(body).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, bytes)
}

async fn call_with_headers(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Body,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder.body(body).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, headers, bytes)
}

async fn get_json(app: &Router, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
    let (status, bytes) = call(app, Method::GET, uri, token, Body::empty(), None).await;
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn post_json(
    app: &Router,
    uri: &str,
    token: Option<&str>,
    body: &Value,
) -> (StatusCode, Value) {
    let (status, bytes) = call(
        app,
        Method::POST,
        uri,
        token,
        Body::from(serde_json::to_vec(body).unwrap()),
        Some("application/json"),
    )
    .await;
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn put_blob(app: &Router, vault_id: &str, token: &str, data: &[u8]) -> (StatusCode, Value) {
    let hash = hash_bytes(data);
    let (status, bytes) = call(
        app,
        Method::PUT,
        &format!("/v1/vaults/{vault_id}/blobs/{hash}"),
        Some(token),
        Body::from(data.to_vec()),
        Some("application/octet-stream"),
    )
    .await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn op(client_op_id: &str, kind: &str, path: &str, blob_hash: Option<&str>, base_rev: u64) -> Value {
    let mut value = json!({
        "client_op_id": client_op_id,
        "kind": kind,
        "path": path,
        "base_rev": base_rev
    });
    if let Some(hash) = blob_hash {
        value["blob_hash"] = json!(hash);
    }
    value
}

async fn push_ops(
    app: &Router,
    vault_id: &str,
    token: &str,
    ops: Vec<Value>,
) -> (StatusCode, Value) {
    post_json(
        app,
        &format!("/v1/vaults/{vault_id}/ops"),
        Some(token),
        &json!({ "ops": ops }),
    )
    .await
}

async fn put_file(
    app: &Router,
    vault_id: &str,
    token: &str,
    path: &str,
    data: &[u8],
    base_rev: u64,
    client_op_id: &str,
) -> (StatusCode, Value) {
    let (status, _) = put_blob(app, vault_id, token, data).await;
    assert_eq!(status, StatusCode::OK, "blob upload failed");
    let hash = hash_bytes(data);
    let response = push_ops(
        app,
        vault_id,
        token,
        vec![op(client_op_id, "put", path, Some(&hash), base_rev)],
    )
    .await;
    assert_eq!(
        response.0,
        StatusCode::OK,
        "put_file {path} failed: {}",
        response.1
    );
    response
}

#[tokio::test]
async fn health_is_public_and_reports_version() {
    let t = test_app(1024);
    let (status, body) = get_json(&t.app, "/healthz", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["service"], "vault-sync");
}

#[tokio::test]
async fn auth_rejects_missing_bad_wrong_vault_and_revoked_tokens() {
    let t = test_app(1024);
    let (status, _) = get_json(&t.app, "/v1/vaults/alpha/manifest", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some("vs_not-a-token")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Valid beta token cannot read alpha (tenant isolation).
    let (status, body) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some(&t.token_beta)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden");

    // Token is not valid for a nonexistent vault either.
    let (status, _) = get_json(&t.app, "/v1/vaults/ghost/manifest", Some(&t.token_alpha)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Revocation takes effect immediately.
    assert!(t.state.db.revoke_device(&t.device_alpha).unwrap());
    let (status, _) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some(&t.token_alpha)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Other devices of the same vault are unaffected.
    let (status, _) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some(&t.token_alpha_2)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn blob_upload_verifies_hash_and_size_limit() {
    let t = test_app(16);
    let data = b"hello blob";

    // Wrong hash in URL is rejected.
    let (status, body) = call(
        &t.app,
        Method::PUT,
        &format!("/v1/vaults/alpha/blobs/{}", "0".repeat(64)),
        Some(&t.token_alpha),
        Body::from(data.to_vec()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["error"], "hash_mismatch");

    // Oversized body hits the limit.
    let big = vec![b'x'; 32];
    let hash = hash_bytes(&big);
    let (status, _) = call(
        &t.app,
        Method::PUT,
        &format!("/v1/vaults/alpha/blobs/{hash}"),
        Some(&t.token_alpha),
        Body::from(big),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    // Valid upload then HEAD + GET + idempotent re-upload.
    let (status, body) = put_blob(&t.app, "alpha", &t.token_alpha, data).await;
    assert_eq!(status, StatusCode::OK);
    let hash = hash_bytes(data);
    assert_eq!(body["hash"], hash);
    assert_eq!(body["size"], data.len());

    let (status, _) = call(
        &t.app,
        Method::HEAD,
        &format!("/v1/vaults/alpha/blobs/{hash}"),
        Some(&t.token_alpha),
        Body::empty(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, bytes) = call(
        &t.app,
        Method::GET,
        &format!("/v1/vaults/alpha/blobs/{hash}"),
        Some(&t.token_alpha),
        Body::empty(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, data);

    let (status, _) = put_blob(&t.app, "alpha", &t.token_alpha, data).await;
    assert_eq!(status, StatusCode::OK);

    // Same hash is not visible in the other vault (per-vault blob scope).
    let (status, _) = call(
        &t.app,
        Method::HEAD,
        &format!("/v1/vaults/beta/blobs/{hash}"),
        Some(&t.token_beta),
        Body::empty(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &t.app,
        Method::GET,
        &format!("/v1/vaults/beta/blobs/{hash}"),
        Some(&t.token_beta),
        Body::empty(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ops_apply_idempotently_and_reject_stale_revisions() {
    let t = test_app(1024);
    let data = b"note v1";
    let hash = hash_bytes(data);
    let (status, _) = put_blob(&t.app, "alpha", &t.token_alpha, data).await;
    assert_eq!(status, StatusCode::OK);

    // Unknown blob -> per-op error, HTTP 422.
    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-missing", "put", "a.md", Some(&"a".repeat(64)), 0)],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["results"][0]["status"], "error");
    assert!(
        body["results"][0]["message"]
            .as_str()
            .unwrap()
            .contains("unknown blob")
    );

    // Empty batch rejected.
    let (status, _) = push_ops(&t.app, "alpha", &t.token_alpha, vec![]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // First put succeeds.
    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-1", "put", "notes/a.md", Some(&hash), 0)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["status"], "ok");
    assert_eq!(body["results"][0]["seq"], 1);
    assert_eq!(body["results"][0]["rev"], 1);

    // Replay with the same client_op_id returns the same seq, no new op.
    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-1", "put", "notes/a.md", Some(&hash), 0)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["seq"], 1);
    let (_, manifest) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some(&t.token_alpha)).await;
    assert_eq!(manifest["rev"], 1);
    assert_eq!(manifest["files"].as_array().unwrap().len(), 1);
    assert_eq!(manifest["files"][0]["path"], "notes/a.md");
    assert_eq!(manifest["files"][0]["hash"], hash);

    // Second device updates with correct base_rev -> rev 2.
    let data2 = b"note v2";
    let hash2 = hash_bytes(data2);
    let (status, _) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha_2,
        vec![op("op-2", "put", "notes/a.md", Some(&hash2), 1)],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY); // blob not uploaded yet
    let (status, _) = put_blob(&t.app, "alpha", &t.token_alpha_2, data2).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha_2,
        vec![op("op-2", "put", "notes/a.md", Some(&hash2), 1)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["seq"], 2);

    // Stale base_rev -> 409 conflict, no overwrite, remote state returned.
    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-3", "put", "notes/a.md", Some(&hash), 1)],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["results"][0]["status"], "conflict");
    assert_eq!(body["results"][0]["remote"]["exists"], true);
    assert_eq!(body["results"][0]["remote"]["hash"], hash2);
    assert_eq!(body["results"][0]["remote"]["rev"], 2);
    let (_, manifest) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some(&t.token_alpha)).await;
    assert_eq!(manifest["rev"], 2);
    assert_eq!(manifest["files"][0]["hash"], hash2);

    // Delete with stale rev conflicts; with the right rev it tombstones.
    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-4", "delete", "notes/a.md", None, 1)],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["results"][0]["remote"]["rev"], 2);

    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-4", "delete", "notes/a.md", None, 2)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["rev"], 3);
    let (_, manifest) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some(&t.token_alpha)).await;
    assert!(manifest["files"].as_array().unwrap().is_empty());
    assert_eq!(manifest["tombstones"][0]["path"], "notes/a.md");
    assert_eq!(manifest["tombstones"][0]["rev"], 3);

    // Re-creating over a tombstone: base_rev 0 and base_rev == tombstone rev work,
    // while a stale positive rev conflicts.
    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-5", "put", "notes/a.md", Some(&hash), 2)],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["results"][0]["remote"]["exists"], false);
    assert_eq!(body["results"][0]["remote"]["rev"], 3);

    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-6", "put", "notes/a.md", Some(&hash), 3)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["rev"], 4);

    let (status, _) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-7", "delete", "notes/a.md", None, 4)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("op-8", "put", "notes/a.md", Some(&hash), 0)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["rev"], 6);
}

#[tokio::test]
async fn ops_validation_rejects_traversal_reserved_paths_and_bad_ids() {
    let t = test_app(1024);
    let data = b"x";
    let hash = hash_bytes(data);
    put_blob(&t.app, "alpha", &t.token_alpha, data).await;

    for bad_path in [
        "../escape.md",
        "/abs.md",
        "a/../b.md",
        ".vault-sync/state.json",
        ".trash/x.md",
        ".git/config",
        "a\\b.md",
    ] {
        let (status, body) = push_ops(
            &t.app,
            "alpha",
            &t.token_alpha,
            vec![op("bad-path", "put", bad_path, Some(&hash), 0)],
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "path {bad_path}");
        assert_eq!(body["results"][0]["status"], "error", "path {bad_path}");
        assert!(
            body["results"][0]["message"]
                .as_str()
                .unwrap()
                .contains("invalid path"),
            "path {bad_path}: {body}"
        );
    }

    let (status, body) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("", "put", "a.md", Some(&hash), 0)],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["results"][0]["status"], "error");

    // Idempotency key is scoped per vault: the same client_op_id in beta is independent.
    let (status, _) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("shared-id", "put", "a.md", Some(&hash), 0)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    put_blob(&t.app, "beta", &t.token_beta, data).await;
    let (status, body) = push_ops(
        &t.app,
        "beta",
        &t.token_beta,
        vec![op("shared-id", "put", "b.md", Some(&hash), 0)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["seq"], 1);
}

#[tokio::test]
async fn history_trash_and_restore_are_forward_only() {
    let t = test_app(1024);
    let v1 = b"version one";
    let v2 = b"version two";
    let (status, body) = put_file(&t.app, "alpha", &t.token_alpha, "note.md", v1, 0, "h1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["rev"], 1);
    let (status, _) = put_file(&t.app, "alpha", &t.token_alpha, "note.md", v2, 1, "h2").await;
    assert_eq!(status, StatusCode::OK);

    let (status, history) = get_json(
        &t.app,
        "/v1/vaults/alpha/history?path=note.md",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let versions = history["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["hash"], hash_bytes(v2));
    assert_eq!(versions[1]["hash"], hash_bytes(v1));
    let v1_id = versions[1]["id"].as_i64().unwrap();

    // Other tenant sees no history for alpha's path.
    let (status, history) = get_json(
        &t.app,
        "/v1/vaults/beta/history?path=note.md",
        Some(&t.token_beta),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(history["versions"].as_array().unwrap().is_empty());

    // Restore v1 -> new forward revision with v1 content; history keeps all.
    let (status, body) = post_json(
        &t.app,
        "/v1/vaults/alpha/restore",
        Some(&t.token_alpha),
        &json!({ "path": "note.md", "version_id": v1_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rev"], 3);
    assert_eq!(body["hash"], hash_bytes(v1));
    assert_eq!(body["noop"], false);

    let (_, manifest) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some(&t.token_alpha)).await;
    assert_eq!(manifest["rev"], 3);
    assert_eq!(manifest["files"][0]["hash"], hash_bytes(v1));

    // Restoring the same version again is a no-op.
    let (status, body) = post_json(
        &t.app,
        "/v1/vaults/alpha/restore",
        Some(&t.token_alpha),
        &json!({ "path": "note.md", "version_id": v1_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["noop"], true);
    assert_eq!(body["rev"], 3);

    let (_, history) = get_json(
        &t.app,
        "/v1/vaults/alpha/history?path=note.md",
        Some(&t.token_alpha),
    )
    .await;
    let versions = history["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 3);
    assert_eq!(versions[0]["reason"], "restore");

    // Unknown version / unknown path -> 404.
    let (status, _) = post_json(
        &t.app,
        "/v1/vaults/alpha/restore",
        Some(&t.token_alpha),
        &json!({ "path": "note.md", "version_id": 9999 }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = post_json(
        &t.app,
        "/v1/vaults/alpha/restore",
        Some(&t.token_alpha),
        &json!({ "path": "missing.md" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Delete -> trash lists it with last version; restore without version
    // brings back the latest content.
    let (status, _) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("h-del", "delete", "note.md", None, 3)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, trash) = get_json(&t.app, "/v1/vaults/alpha/trash", Some(&t.token_alpha)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(trash["items"].as_array().unwrap().len(), 1);
    assert_eq!(trash["items"][0]["path"], "note.md");
    assert_eq!(trash["items"][0]["last_hash"], hash_bytes(v1));
    let (_, beta_trash) = get_json(&t.app, "/v1/vaults/beta/trash", Some(&t.token_beta)).await;
    assert!(beta_trash["items"].as_array().unwrap().is_empty());

    let (status, body) = post_json(
        &t.app,
        "/v1/vaults/alpha/restore",
        Some(&t.token_alpha),
        &json!({ "path": "note.md" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["hash"], hash_bytes(v1));
    let (_, manifest) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some(&t.token_alpha)).await;
    assert_eq!(manifest["files"][0]["path"], "note.md");
    let (_, trash) = get_json(&t.app, "/v1/vaults/alpha/trash", Some(&t.token_alpha)).await;
    assert!(trash["items"].as_array().unwrap().is_empty());

    // Ops feed exposes the full history in seq order.
    let (status, ops) = get_json(
        &t.app,
        "/v1/vaults/alpha/ops?after=0&limit=100",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let seqs: Vec<u64> = ops["ops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
    // after=3 only returns newer ops.
    let (_, ops) = get_json(&t.app, "/v1/vaults/alpha/ops?after=3", Some(&t.token_alpha)).await;
    assert_eq!(ops["ops"].as_array().unwrap().len(), 2);
    assert_eq!(ops["last_seq"], 5);
}

#[tokio::test]
async fn search_uses_fts5_and_is_vault_scoped() {
    let t = test_app(64 * 1024);
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "notes/rust.md",
        "Learning Rust ownership and borrowing".as_bytes(),
        0,
        "s1",
    )
    .await;
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "notes/persian.md",
        "یادداشت درباره همگام‌سازی فایل‌ها".as_bytes(),
        0,
        "s2",
    )
    .await;
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "notes/image.png",
        &[0xff, 0xfe, 0x00, 0x01],
        0,
        "s3",
    )
    .await;
    put_file(
        &t.app,
        "beta",
        &t.token_beta,
        "secret.md",
        "Rust secret of beta tenant".as_bytes(),
        0,
        "b1",
    )
    .await;

    let (status, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=rust",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["path"], "notes/rust.md");
    assert!(results[0]["snippet"].as_str().unwrap().contains("[Rust]"));

    // Prefix match and case folding.
    let (_, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=owner",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(body["results"][0]["path"], "notes/rust.md");

    // Beta cannot see alpha notes and alpha cannot see beta notes.
    let (_, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=secret",
        Some(&t.token_alpha),
    )
    .await;
    assert!(body["results"].as_array().unwrap().is_empty());
    let (_, body) = get_json(
        &t.app,
        "/v1/vaults/beta/search?q=ownership",
        Some(&t.token_beta),
    )
    .await;
    assert!(body["results"].as_array().unwrap().is_empty());

    // Persian term search.
    let (status, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=%D9%87%D9%85%DA%AF%D8%A7%D9%85%E2%80%8C%D8%B3%D8%A7%D8%B2%DB%8C",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // FTS tokenizes around ZWNJ; searching the joined word should still match
    // via prefix/unicode61 tokenization of "همگام" and "سازی".
    let (_, body2) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=%DB%8C%D8%A7%D8%AF%D8%AF%D8%A7%D8%B4%D8%AA",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(body2["results"][0]["path"], "notes/persian.md", "{body}");

    // Punctuation-only query returns empty instead of an FTS syntax error.
    let (status, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=%22%2A%28%29",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["results"].as_array().unwrap().is_empty());

    // Binary/non-markdown files are not indexed.
    let (_, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=image",
        Some(&t.token_alpha),
    )
    .await;
    assert!(body["results"].as_array().unwrap().is_empty());

    // Updating a note reindexes it; deleting removes it from search.
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "notes/rust.md",
        "Now about memory safety".as_bytes(),
        1,
        "s4",
    )
    .await;
    let (_, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=ownership",
        Some(&t.token_alpha),
    )
    .await;
    assert!(body["results"].as_array().unwrap().is_empty());
    let (_, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=memory",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(body["results"][0]["path"], "notes/rust.md");

    let (status, _) = push_ops(
        &t.app,
        "alpha",
        &t.token_alpha,
        vec![op("s-del", "delete", "notes/rust.md", None, 4)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/search?q=memory",
        Some(&t.token_alpha),
    )
    .await;
    assert!(body["results"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn links_resolve_outbound_and_backlinks_without_guessing() {
    let t = test_app(64 * 1024);
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "alpha.md",
        b"Links: [[beta]], [[dir/gamma|G]], [[missing]], [[dup]], [[alpha#Top]]\n```\n[[in-code]]\n```\n",
        0,
        "l1",
    )
    .await;
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "beta.md",
        b"Back to [[alpha]] only.\n",
        0,
        "l2",
    )
    .await;
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "dir/gamma.md",
        b"Gamma content\n",
        0,
        "l3",
    )
    .await;
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "x/dup.md",
        b"dup one\n",
        0,
        "l4",
    )
    .await;
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "y/dup.md",
        b"dup two\n",
        0,
        "l5",
    )
    .await;

    let (status, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/links?path=alpha.md",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["path"], "alpha.md");
    let links = body["links"].as_array().unwrap();
    assert_eq!(links.len(), 5);
    assert_eq!(links[0]["target"], "beta");
    assert_eq!(links[0]["resolved"], "beta.md");
    assert_eq!(links[1]["resolved"], "dir/gamma.md");
    assert_eq!(links[2]["resolved"], Value::Null);
    // Ambiguous basename "dup" stays unresolved.
    assert_eq!(links[3]["resolved"], Value::Null);
    // Self link resolves through path-without-.md rule.
    assert_eq!(links[4]["resolved"], "alpha.md");
    let unresolved: Vec<&str> = body["unresolved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(unresolved, vec!["missing", "dup"]);
    let backlinks: Vec<&str> = body["backlinks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(backlinks, vec!["beta.md"]);

    let (status, body) = get_json(
        &t.app,
        "/v1/vaults/alpha/links?path=beta.md",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["links"][0]["resolved"], "alpha.md");
    let backlinks: Vec<&str> = body["backlinks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(backlinks, vec!["alpha.md"]);

    let (status, _) = get_json(
        &t.app,
        "/v1/vaults/alpha/links?path=nope.md",
        Some(&t.token_alpha),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = get_json(
        &t.app,
        "/v1/vaults/beta/links?path=alpha.md",
        Some(&t.token_beta),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn admin_helpers_create_devices_and_never_store_raw_tokens() {
    let t = test_app(1024);
    let conn = rusqlite::Connection::open(t._dir.path().join("vault.db")).unwrap();
    let stored: Vec<String> = conn
        .prepare("SELECT token_hash FROM devices")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(stored.len(), 3);
    for token in [&t.token_alpha, &t.token_alpha_2, &t.token_beta] {
        assert!(!stored.iter().any(|hash| hash == token));
        assert!(
            stored
                .iter()
                .any(|hash| hash == &hash_bytes(token.as_bytes()))
        );
    }
    let devices = t.state.db.list_devices(Some("alpha")).unwrap();
    assert_eq!(devices.len(), 2);
    assert!(devices.iter().all(|device| device.revoked_at.is_none()));
    // Invalid vault ids and names are rejected.
    assert!(t.state.db.create_vault("Bad ID", "x").is_err());
    assert!(t.state.db.create_vault("../escape", "x").is_err());
    assert!(t.state.db.add_device("missing", "x").is_err());
    assert!(t.state.db.add_device("alpha", "").is_err());
    assert!(!t.state.db.revoke_device("not-a-device").unwrap());
    // Creating an existing vault reports false and keeps its data.
    assert!(!t.state.db.create_vault("alpha", "alpha").unwrap());
}

#[tokio::test]
async fn concurrent_ops_with_same_base_rev_one_wins_one_conflicts() {
    let t = test_app(1024);
    let base = b"base";
    put_file(
        &t.app,
        "alpha",
        &t.token_alpha,
        "race.md",
        base,
        0,
        "race-base",
    )
    .await;
    let left: &[u8] = b"left version";
    let right: &[u8] = b"right version";
    put_blob(&t.app, "alpha", &t.token_alpha, left).await;
    put_blob(&t.app, "alpha", &t.token_alpha_2, right).await;
    let left_op = op("race-left", "put", "race.md", Some(&hash_bytes(left)), 1);
    let right_op = op("race-right", "put", "race.md", Some(&hash_bytes(right)), 1);
    let (left_result, right_result) = tokio::join!(
        push_ops(&t.app, "alpha", &t.token_alpha, vec![left_op]),
        push_ops(&t.app, "alpha", &t.token_alpha_2, vec![right_op]),
    );
    let statuses = [left_result.0, right_result.0];
    assert!(statuses.contains(&StatusCode::OK));
    assert!(statuses.contains(&StatusCode::CONFLICT));
    let (_, manifest) = get_json(&t.app, "/v1/vaults/alpha/manifest", Some(&t.token_alpha)).await;
    assert_eq!(manifest["rev"], 2);
    let winner_hash = manifest["files"][0]["hash"].as_str().unwrap().to_string();
    let winner = if left_result.0 == StatusCode::OK {
        left
    } else {
        right
    };
    assert_eq!(winner_hash, hash_bytes(winner));
}

fn uri_encode(value: &str) -> String {
    let mut out = String::new();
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

async fn search(app: &Router, vault_id: &str, token: &str, query: &str) -> Vec<String> {
    let (status, body) = get_json(
        app,
        &format!("/v1/vaults/{vault_id}/search?q={}", uri_encode(query)),
        Some(token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "search {query:?} failed: {body}");
    body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| result["path"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn search_normalizes_persian_letters_zwnj_diacritics_digits_and_phrases() {
    let t = test_app(64 * 1024);
    let files: &[(&str, &str)] = &[
        // Title contains Arabic kaf; body does not contain the word at all.
        ("notes/كتاب.md", "متن دیگر"),
        ("notes/arabic.md", "علي به مدرسة رفت و كتاب خواند"),
        ("notes/zwnj.md", "او می‌رود به خانه"),
        ("notes/joined.md", "میرود"),
        ("notes/tatweel.md", "كـــتاب خواندني است"),
        ("notes/digits.md", "سال ۱۴۰۵"),
        ("notes/phrase.md", "alpha beta gamma delta"),
        ("notes/mixed.md", "سلام دنیای بزرگ"),
    ];
    for (index, (path, content)) in files.iter().enumerate() {
        put_file(
            &t.app,
            "alpha",
            &t.token_alpha,
            path,
            content.as_bytes(),
            0,
            &format!("fa-{index}"),
        )
        .await;
    }

    // Arabic kaf/yeh/teh marbuta match Persian spellings, including the title.
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "کتاب")
            .await
            .contains(&"notes/كتاب.md".to_string())
    );
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "كتاب")
            .await
            .contains(&"notes/arabic.md".to_string())
    );
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "علی")
            .await
            .contains(&"notes/arabic.md".to_string())
    );
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "علي")
            .await
            .contains(&"notes/arabic.md".to_string())
    );
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "مدرسه")
            .await
            .contains(&"notes/arabic.md".to_string())
    );
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "مدرسة")
            .await
            .contains(&"notes/arabic.md".to_string())
    );

    // ZWNJ note is found by joined, ZWNJ, and spaced queries.
    for query in ["میرود", "می‌رود", "می رود", "می‌رود خانه"] {
        let results = search(&t.app, "alpha", &t.token_alpha, query).await;
        assert!(
            results.contains(&"notes/zwnj.md".to_string()),
            "query {query:?} did not find notes/zwnj.md: {results:?}"
        );
    }
    // A note spelled without ZWNJ is found by ZWNJ and spaced queries too.
    for query in ["میرود", "می‌رود", "می رود"] {
        let results = search(&t.app, "alpha", &t.token_alpha, query).await;
        assert!(
            results.contains(&"notes/joined.md".to_string()),
            "query {query:?} did not find notes/joined.md: {results:?}"
        );
    }
    // Highlighted snippet uses the normalized token.
    let (_, body) = get_json(
        &t.app,
        &format!("/v1/vaults/alpha/search?q={}", uri_encode("میرود")),
        Some(&t.token_alpha),
    )
    .await;
    let zwnj_result = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|result| result["path"] == "notes/zwnj.md")
        .unwrap();
    assert!(
        zwnj_result["snippet"].as_str().unwrap().contains("[میرود]"),
        "{}",
        zwnj_result
    );

    // Tatweel/diacritics removal and Arabic yeh in the middle of a word.
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "کتاب")
            .await
            .contains(&"notes/tatweel.md".to_string())
    );
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "خواندنی")
            .await
            .contains(&"notes/tatweel.md".to_string())
    );

    // Persian and ASCII digits are interchangeable in both directions.
    assert_eq!(
        search(&t.app, "alpha", &t.token_alpha, "1405").await,
        vec!["notes/digits.md"]
    );
    assert_eq!(
        search(&t.app, "alpha", &t.token_alpha, "۱۴۰۵").await,
        vec!["notes/digits.md"]
    );

    // Exact phrase search: order matters for quoted phrases.
    assert_eq!(
        search(&t.app, "alpha", &t.token_alpha, "\"beta gamma\"").await,
        vec!["notes/phrase.md"]
    );
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "\"gamma beta\"")
            .await
            .is_empty()
    );
    assert_eq!(
        search(&t.app, "alpha", &t.token_alpha, "beta \"gamma delta\"").await,
        vec!["notes/phrase.md"]
    );
    assert_eq!(
        search(&t.app, "alpha", &t.token_alpha, "سلام \"دنیای بزرگ\"").await,
        vec!["notes/mixed.md"]
    );
    // Persian phrase with ZWNJ normalizes to the same tokens.
    assert!(
        search(&t.app, "alpha", &t.token_alpha, "\"می‌رود به\"")
            .await
            .contains(&"notes/zwnj.md".to_string())
    );

    // Vault scoping still holds for normalized queries.
    assert!(
        search(&t.app, "beta", &t.token_beta, "میرود")
            .await
            .is_empty()
    );
}

#[test]
fn legacy_raw_fts_database_is_reindexed_with_normalized_persian_on_open() {
    use vault_sync::core::model::{OpInput, OpKind};

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path();
    let blobs = BlobStore::new(data_dir).unwrap();
    {
        let db = Database::open(data_dir).unwrap();
        db.create_vault("main", "main").unwrap();
        let raw = "كتاب علي".as_bytes().to_vec();
        let hash = hash_bytes(&raw);
        blobs.put("main", &hash, &raw).unwrap();
        db.record_blob("main", &hash, raw.len() as u64).unwrap();
        let op = OpInput {
            client_op_id: "legacy-1".into(),
            kind: OpKind::Put,
            path: "legacy.md".into(),
            blob_hash: Some(hash.clone()),
            base_rev: 0,
        };
        let results = db
            .push_ops("main", "legacy-device", &[op], &blobs, 1)
            .unwrap();
        assert!(matches!(
            results.as_slice(),
            [vault_sync::core::model::OpResult::Ok { .. }]
        ));
        // A legacy row whose blob is missing must not block the migration.
        let missing_hash = "f".repeat(64);
        let conn = rusqlite::Connection::open(data_dir.join("vault.db")).unwrap();
        conn.execute(
            "INSERT INTO blobs (vault_id, hash, size, created_at) VALUES ('main', ?1, 1, 1)",
            rusqlite::params![missing_hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO files (vault_id, path, blob_hash, size, rev, deleted, updated_by, updated_at)
             VALUES ('main', 'broken.md', ?1, 1, 99, 0, 'legacy-device', 1)",
            rusqlite::params![missing_hash],
        )
        .unwrap();
    }

    // Downgrade the FTS table to the old raw (unnormalized) layout and mark
    // the database as the previous schema version.
    {
        let conn = rusqlite::Connection::open(data_dir.join("vault.db")).unwrap();
        conn.execute("DELETE FROM notes_fts", []).unwrap();
        conn.execute(
            "INSERT INTO notes_fts (vault_id, path, title, body) VALUES ('main', 'legacy.md', 'legacy', 'كتاب علي')",
            [],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 0).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 0);
    }

    // Reopening migrates forward: rebuilds from live .md blobs using
    // normalized text, bumps user_version, and is idempotent on next open.
    {
        let db = Database::open(data_dir).unwrap();
        let found = db.search("main", "کتاب", 10).unwrap();
        assert_eq!(found.results.len(), 1);
        assert_eq!(found.results[0].path, "legacy.md");
        // Persian-yeh query with ASCII digits-agnostic normalization finds the
        // row that was raw-indexed with Arabic yeh before migration.
        let found = db.search("main", "علی", 10).unwrap();
        assert_eq!(found.results.len(), 1);
        assert_eq!(found.results[0].path, "legacy.md");
        let conn = rusqlite::Connection::open(data_dir.join("vault.db")).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 2);
        let fts_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM notes_fts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(fts_rows, 1);
    }
    {
        let db = Database::open(data_dir).unwrap();
        let found = db.search("main", "علی", 10).unwrap();
        assert_eq!(found.results.len(), 1);
        let conn = rusqlite::Connection::open(data_dir.join("vault.db")).unwrap();
        let fts_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM notes_fts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(fts_rows, 1);
    }
}

#[test]
fn bootstrap_device_provisioning_is_hashed_rotated_and_vault_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    let t1 = "a".repeat(64);
    let t2 = "b".repeat(64);
    let t3 = "c".repeat(64);

    // Short/weak tokens are rejected.
    assert!(
        db.ensure_bootstrap_device("alpha", "bootstrap", "short")
            .is_err()
    );
    assert!(
        db.ensure_bootstrap_device("alpha", "bootstrap", "has space".repeat(4).as_str())
            .is_err()
    );

    // Creates the vault if missing and provisions the named device.
    let id1 = db
        .ensure_bootstrap_device("alpha", "bootstrap", &t1)
        .unwrap();
    assert!(db.vault_exists("alpha").unwrap());
    let auth = db.authenticate_any(&t1).unwrap();
    assert_eq!(auth.device_id, id1);
    assert_eq!(auth.vault_id, "alpha");

    // Same token + same vault is idempotent.
    assert_eq!(
        db.ensure_bootstrap_device("alpha", "bootstrap", &t1)
            .unwrap(),
        id1
    );

    // A token bound to one vault can never be re-used for another vault.
    assert!(
        db.ensure_bootstrap_device("beta", "bootstrap", &t1)
            .is_err()
    );
    assert!(!db.vault_exists("beta").unwrap());
    assert!(db.authenticate_any(&t1).unwrap().vault_id == "alpha");

    // Rotating the token keeps the same device row and invalidates the old token.
    let id2 = db
        .ensure_bootstrap_device("alpha", "bootstrap", &t2)
        .unwrap();
    assert_eq!(id2, id1);
    assert!(db.authenticate_any(&t1).is_err());
    assert_eq!(db.authenticate_any(&t2).unwrap().device_id, id1);
    assert_eq!(db.list_devices(Some("alpha")).unwrap().len(), 1);

    // Re-running with the same (revoked) token must NOT silently un-revoke it.
    assert!(db.revoke_device(&id1).unwrap());
    assert!(db.authenticate_any(&t2).is_err());
    assert_eq!(
        db.ensure_bootstrap_device("alpha", "bootstrap", &t2)
            .unwrap(),
        id1
    );
    assert!(db.authenticate_any(&t2).is_err());

    // A new deployment token re-enables the named bootstrap device.
    assert_eq!(
        db.ensure_bootstrap_device("alpha", "bootstrap", &t3)
            .unwrap(),
        id1
    );
    assert_eq!(db.authenticate_any(&t3).unwrap().device_id, id1);
    assert!(db.authenticate_any(&t2).is_err());

    // Invalid vault ids / device names are rejected.
    assert!(
        db.ensure_bootstrap_device("Bad ID", "bootstrap", &t3)
            .is_err()
    );
    assert!(db.ensure_bootstrap_device("alpha", "", &t3).is_err());

    // Only the BLAKE3 hash is stored, never the raw token.
    let conn = rusqlite::Connection::open(dir.path().join("vault.db")).unwrap();
    let stored: String = conn
        .query_row(
            "SELECT token_hash FROM devices WHERE id = ?1",
            rusqlite::params![id1],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, vault_sync::server::db::hash_token(&t3));
    assert_ne!(stored, t3);
}

#[tokio::test]
async fn cors_preflight_and_headers_allow_obsidian_plugin_clients() {
    let t = test_app(1024);

    // Preflight for a sync API request from an Obsidian origin.
    let (status, headers, body) = call_with_headers(
        &t.app,
        Method::OPTIONS,
        "/v1/vaults/alpha/ops",
        &[
            ("origin", "app://obsidian.md"),
            ("access-control-request-method", "POST"),
            (
                "access-control-request-headers",
                "authorization, content-type",
            ),
        ],
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_empty());
    assert_eq!(headers.get("access-control-allow-origin").unwrap(), "*");
    let methods = headers
        .get("access-control-allow-methods")
        .unwrap()
        .to_str()
        .unwrap();
    for method in ["GET", "POST", "PUT", "HEAD", "DELETE", "OPTIONS"] {
        assert!(methods.contains(method), "missing {method}: {methods}");
    }
    let allowed_headers = headers
        .get("access-control-allow-headers")
        .unwrap()
        .to_str()
        .unwrap();
    for name in ["Authorization", "Content-Type", "MCP-Protocol-Version"] {
        assert!(
            allowed_headers.contains(name),
            "missing {name}: {allowed_headers}"
        );
    }
    assert_eq!(headers.get("access-control-max-age").unwrap(), "600");

    // Preflight for HTTP MCP (mobile/desktop webview) also succeeds.
    let (status, headers, _) = call_with_headers(
        &t.app,
        Method::OPTIONS,
        "/mcp",
        &[
            ("origin", "capacitor://localhost"),
            ("access-control-request-method", "POST"),
            (
                "access-control-request-headers",
                "authorization, mcp-protocol-version",
            ),
        ],
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(headers.get("access-control-allow-origin").unwrap(), "*");

    // Actual responses (public, error and authenticated) carry CORS headers.
    let (_, headers, _) = call_with_headers(
        &t.app,
        Method::GET,
        "/healthz",
        &[("origin", "app://obsidian.md")],
        Body::empty(),
    )
    .await;
    assert_eq!(headers.get("access-control-allow-origin").unwrap(), "*");

    let (status, headers, _) = call_with_headers(
        &t.app,
        Method::GET,
        "/v1/vaults/alpha/manifest",
        &[("origin", "app://obsidian.md")],
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(headers.get("access-control-allow-origin").unwrap(), "*");

    let (status, headers, _) = call_with_headers(
        &t.app,
        Method::GET,
        "/v1/vaults/alpha/manifest",
        &[
            ("origin", "app://obsidian.md"),
            ("authorization", &format!("Bearer {}", t.token_alpha)),
        ],
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("access-control-allow-origin").unwrap(), "*");
    assert_eq!(
        headers.get("access-control-expose-headers").unwrap(),
        "Content-Type, Content-Length"
    );
}

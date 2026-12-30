use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_vault-sync");

fn run(args: &[&str]) -> std::process::Output {
    Command::new(BIN).args(args).output().expect("spawn binary")
}

fn ok(args: &[&str]) -> String {
    let out = run(args);
    assert!(
        out.status.success(),
        "command failed: {args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn token_from_output(output: &str) -> String {
    output
        .lines()
        .find_map(|line| {
            line.split_once(": ")
                .map(|(_, value)| value.trim())
                .filter(|value| value.starts_with("vs_"))
                .map(str::to_string)
        })
        .unwrap_or_else(|| panic!("no token in output:\n{output}"))
}

struct Server {
    child: Option<Child>,
    url: String,
}

impl Server {
    fn start(data_dir: &Path, envs: &[(&str, &str)]) -> Self {
        let mut command = Command::new(BIN);
        command
            .args([
                "serve",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--bind",
                "127.0.0.1:0",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn server");
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read banner");
        let url = line
            .trim()
            .strip_prefix("listening on ")
            .unwrap_or_else(|| panic!("unexpected banner: {line:?}"))
            .to_string();
        Self {
            child: Some(child),
            url,
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn mcp_url(&self) -> String {
        format!("{}/mcp", self.url)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn http_post(url: &str, token: Option<&str>, body: &str) -> (u16, String) {
    let mut request = ureq::post(url)
        .set("Content-Type", "application/json")
        .set("Accept", "application/json, text/event-stream");
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    match request.send_string(body) {
        Ok(response) => {
            let status = response.status();
            (status, response.into_string().unwrap_or_default())
        }
        Err(ureq::Error::Status(status, response)) => {
            (status, response.into_string().unwrap_or_default())
        }
        Err(err) => panic!("transport error: {err}"),
    }
}

fn rpc(url: &str, token: &str, message: &Value) -> (u16, Value) {
    let (status, text) = http_post(url, Some(token), &message.to_string());
    let parsed = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|err| panic!("invalid JSON: {err}: {text}"))
    };
    (status, parsed)
}

fn mcp_request(url: &str, token: &str, id: u64, method: &str, params: Value) -> (u16, Value) {
    rpc(
        url,
        token,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }),
    )
}

fn tool_call(url: &str, token: &str, id: u64, name: &str, arguments: Value) -> (bool, Value) {
    let (status, response) = mcp_request(
        url,
        token,
        id,
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    );
    assert_eq!(status, 200, "unexpected HTTP status: {response}");
    let result = response
        .get("result")
        .unwrap_or_else(|| panic!("expected tool result, got {response}"));
    let is_error = result["isError"].as_bool().unwrap_or(false);
    let text = result["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text)
        .unwrap_or_else(|err| panic!("tool payload is not JSON: {err}: {text}"));
    (is_error, payload)
}

fn initialize(url: &str, token: &str) -> Value {
    let (status, response) = mcp_request(
        url,
        token,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "http-test", "version": "1.0" }
        }),
    );
    assert_eq!(status, 200, "initialize failed: {response}");
    response["result"].clone()
}

fn device_count_and_hash(data_dir: &Path, name: &str) -> (i64, Option<String>, Option<String>) {
    let conn = rusqlite::Connection::open(data_dir.join("vault.db")).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM devices WHERE name = ?1",
            rusqlite::params![name],
            |row| row.get(0),
        )
        .unwrap();
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT id, token_hash FROM devices WHERE name = ?1 ORDER BY created_at LIMIT 1",
            rusqlite::params![name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    (count, row.as_ref().map(|r| r.0.clone()), row.map(|r| r.1))
}

#[test]
fn http_mcp_streamable_transport_tools_auth_and_bootstrap_token_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("server");
    // Generate a random-looking per-device admin token (sample test data only).
    let admin_token = token_from_output(&ok(&[
        "admin",
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "main",
        "--device",
        "admin-cli",
    ]));
    let token1 = "0123456789abcdef".repeat(4);
    let token2 = "fedcba9876543210".repeat(4);
    let mut server = Server::start(
        &data_dir,
        &[
            ("VAULT_SYNC_BOOTSTRAP_TOKEN", &token1),
            ("VAULT_SYNC_VAULT_ID", "main"),
            ("VAULT_SYNC_BOOTSTRAP_DEVICE", "mcp"),
        ],
    );
    let url = server.mcp_url();

    // --- Auth and method constraints.
    let initialize_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "http-test", "version": "1.0" }
        }
    });
    let (status, body) = http_post(&url, None, &initialize_body.to_string());
    assert_eq!(status, 401, "{body}");
    let (status, _) = http_post(&url, Some("wrong-token"), &initialize_body.to_string());
    assert_eq!(status, 401);
    let get = ureq::get(&url).call();
    assert!(matches!(get, Err(ureq::Error::Status(405, _))));
    let delete = ureq::delete(&url)
        .set("Authorization", &format!("Bearer {token1}"))
        .call();
    assert!(matches!(delete, Err(ureq::Error::Status(405, _))));

    // --- Handshake works with both a per-device DB token and the bootstrap token.
    for (idx, token) in [&admin_token, &token1].iter().enumerate() {
        let init = initialize(&url, token);
        assert_eq!(init["protocolVersion"], "2025-06-18");
        assert_eq!(init["serverInfo"]["name"], "vault-sync");
        assert!(init["capabilities"]["tools"].is_object());
        assert!(init["instructions"].as_str().unwrap().contains("untrusted"));
        let (status, body) = http_post(
            &url,
            Some(token),
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
        );
        assert_eq!(status, 202, "notification response {idx}: {body}");
        assert!(
            body.trim().is_empty(),
            "202 must have an empty body: {body:?}"
        );
        let (status, pong) = mcp_request(&url, token, 2, "ping", json!({}));
        assert_eq!(status, 200);
        assert_eq!(pong["result"], json!({}));

        let (status, listed) = mcp_request(&url, token, 3, "tools/list", json!({}));
        assert_eq!(status, 200);
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        for expected in [
            "vault_map",
            "list",
            "read_note",
            "read_file",
            "write_note",
            "write_file",
            "edit_file",
            "search",
            "note_links",
        ] {
            assert!(names.contains(&expected), "missing {expected}: {names:?}");
        }
    }

    // --- Tools over HTTP: create, conflict, update, read, links, search, edit.
    let (is_error, created) = tool_call(
        &url,
        &token1,
        10,
        "write_note",
        json!({ "path": "notes/http.md", "content": "# HTTP MCP\nسلام [[other]]\n" }),
    );
    assert!(!is_error, "{created}");
    assert_eq!(created["ok"], true);
    let hash1 = created["hash"].as_str().unwrap().to_string();
    let (is_error, conflict) = tool_call(
        &url,
        &token1,
        11,
        "write_note",
        json!({ "path": "notes/http.md", "content": "overwrite" }),
    );
    assert!(is_error);
    assert_eq!(conflict["error"]["code"], "conflict");
    assert_eq!(conflict["error"]["details"]["current"]["hash"], hash1);

    let updated_content = "# HTTP MCP\nسلام دنیا [[other]]\n";
    let (is_error, updated) = tool_call(
        &url,
        &token1,
        12,
        "write_note",
        json!({
            "path": "notes/http.md",
            "content": updated_content,
            "expected_hash": hash1
        }),
    );
    assert!(!is_error, "{updated}");
    let hash2 = updated["hash"].as_str().unwrap().to_string();
    assert_ne!(hash2, hash1);

    let (is_error, read) = tool_call(
        &url,
        &token1,
        13,
        "read_note",
        json!({ "path": "notes/http.md" }),
    );
    assert!(!is_error, "{read}");
    assert_eq!(read["untrusted"], true);
    assert_eq!(read["content"], updated_content);
    assert_eq!(read["hash"], hash2);

    let (is_error, other) = tool_call(
        &url,
        &token1,
        14,
        "write_file",
        json!({ "path": "other.md", "content": "Back to [[http]] and [[missing]]\n" }),
    );
    assert!(!is_error, "{other}");

    let (is_error, links) = tool_call(
        &url,
        &token1,
        15,
        "note_links",
        json!({ "path": "notes/http.md" }),
    );
    assert!(!is_error, "{links}");
    assert_eq!(links["untrusted"], true);
    assert_eq!(links["links"][0]["target"], "other");
    assert_eq!(links["links"][0]["resolved"], "other.md");
    assert_eq!(links["links"][1]["resolved"], Value::Null);
    assert_eq!(links["backlinks"], json!(["other.md"]));

    let (is_error, search) = tool_call(&url, &token1, 16, "search", json!({ "query": "سلام" }));
    assert!(!is_error, "{search}");
    assert_eq!(search["untrusted"], true);
    assert!(
        search["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|result| result["path"] == "notes/http.md")
    );

    let (is_error, edited) = tool_call(
        &url,
        &token1,
        17,
        "edit_file",
        json!({ "path": "notes/http.md", "old_string": "دنیا", "new_string": "جهان" }),
    );
    assert!(!is_error, "{edited}");
    assert_eq!(edited["replacements"], 1);
    let (is_error, read) = tool_call(
        &url,
        &token1,
        18,
        "read_file",
        json!({ "path": "notes/http.md" }),
    );
    assert!(!is_error, "{read}");
    assert!(read["content"].as_str().unwrap().contains("سلام جهان"));

    let (is_error, map) = tool_call(&url, &token1, 19, "vault_map", json!({}));
    assert!(!is_error, "{map}");
    assert_eq!(map["total_files"], 2);
    let (is_error, listed) = tool_call(&url, &token1, 20, "list", json!({ "prefix": "notes/" }));
    assert!(!is_error, "{listed}");
    assert_eq!(listed["total"], 1);

    // --- JSON-RPC / HTTP errors.
    let (status, body) = http_post(&url, Some(&token1), "{not json");
    assert_eq!(status, 400);
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["error"]["code"], -32700);

    let (status, response) = mcp_request(&url, &token1, 30, "does/not/exist", json!({}));
    assert_eq!(status, 200);
    assert_eq!(response["error"]["code"], -32601);

    let (status, response) =
        mcp_request(&url, &token1, 31, "tools/call", json!({ "name": "nope" }));
    assert_eq!(status, 200);
    assert_eq!(response["error"]["code"], -32602);

    let (status, response) = rpc(
        &url,
        &token1,
        &json!([{ "jsonrpc": "2.0", "id": 1, "method": "ping" }]),
    );
    assert_eq!(status, 200);
    assert_eq!(response["error"]["code"], -32600);

    // --- Same vault, same data: a CLI sync device pulls what HTTP MCP wrote.
    let vault_dir = tmp.path().join("vault-cli");
    fs::create_dir_all(&vault_dir).unwrap();
    ok(&["--vault", vault_dir.to_str().unwrap(), "init"]);
    ok(&[
        "--vault",
        vault_dir.to_str().unwrap(),
        "connect",
        "--url",
        &server.url,
        "--token",
        &admin_token,
        "--vault-id",
        "main",
        "--device",
        "cli-laptop",
    ]);
    let out = ok(&["--vault", vault_dir.to_str().unwrap(), "sync"]);
    assert!(out.contains("pulled 2 files"), "{out}");
    let local_http = fs::read_to_string(vault_dir.join("notes/http.md")).unwrap();
    assert!(local_http.contains("سلام جهان"), "{local_http}");
    assert!(vault_dir.join("other.md").is_file());

    // Changes synced from the CLI device are immediately visible to HTTP MCP.
    fs::write(vault_dir.join("notes/from-sync.md"), "از دستگاه همگام‌شده\n").unwrap();
    ok(&["--vault", vault_dir.to_str().unwrap(), "sync"]);
    let (is_error, read) = tool_call(
        &url,
        &token1,
        40,
        "read_note",
        json!({ "path": "notes/from-sync.md" }),
    );
    assert!(!is_error, "{read}");
    assert_eq!(read["content"], "از دستگاه همگام‌شده\n");

    // --- Raw bootstrap token must never be stored; only its BLAKE3 hash.
    let (count, device_id, stored_hash) = device_count_and_hash(&data_dir, "mcp");
    assert_eq!(count, 1);
    let stored_hash = stored_hash.unwrap();
    assert_ne!(stored_hash, token1);
    assert_eq!(
        stored_hash,
        vault_sync::core::hash::hash_bytes(token1.as_bytes())
    );
    let conn = rusqlite::Connection::open(data_dir.join("vault.db")).unwrap();
    let raw_leak: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM devices WHERE token_hash = ?1",
            rusqlite::params![token1],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(raw_leak, 0);

    // --- Restart with the same token: idempotent, same device, data persists.
    server.stop();
    let mut server = Server::start(
        &data_dir,
        &[
            ("VAULT_SYNC_BOOTSTRAP_TOKEN", &token1),
            ("VAULT_SYNC_VAULT_ID", "main"),
            ("VAULT_SYNC_BOOTSTRAP_DEVICE", "mcp"),
        ],
    );
    let (count, device_id_again, _) = device_count_and_hash(&data_dir, "mcp");
    assert_eq!(count, 1);
    assert_eq!(device_id_again.as_deref(), device_id.as_deref());
    let init = initialize(&server.mcp_url(), &token1);
    assert_eq!(init["serverInfo"]["name"], "vault-sync");
    let (is_error, read) = tool_call(
        &server.mcp_url(),
        &token1,
        41,
        "read_note",
        json!({ "path": "notes/http.md" }),
    );
    assert!(!is_error, "{read}");
    assert!(read["content"].as_str().unwrap().contains("سلام جهان"));

    // --- Rotating the bootstrap token revokes the old one (same device row).
    server.stop();
    let server = Server::start(
        &data_dir,
        &[
            ("VAULT_SYNC_BOOTSTRAP_TOKEN", &token2),
            ("VAULT_SYNC_VAULT_ID", "main"),
            ("VAULT_SYNC_BOOTSTRAP_DEVICE", "mcp"),
        ],
    );
    let (status, _) = http_post(
        &server.mcp_url(),
        Some(&token1),
        &initialize_body.to_string(),
    );
    assert_eq!(
        status, 401,
        "old bootstrap token must stop working after rotation"
    );
    let init = initialize(&server.mcp_url(), &token2);
    assert_eq!(init["protocolVersion"], "2025-06-18");
    let (count, device_id_rotated, rotated_hash) = device_count_and_hash(&data_dir, "mcp");
    assert_eq!(count, 1);
    assert_eq!(device_id_rotated.as_deref(), device_id.as_deref());
    assert_eq!(
        rotated_hash.unwrap(),
        vault_sync::core::hash::hash_bytes(token2.as_bytes())
    );
    // Admin-created per-device tokens remain valid independently of bootstrap rotation.
    let (status, response) = mcp_request(&server.mcp_url(), &admin_token, 50, "ping", json!({}));
    assert_eq!(status, 200, "{response}");
}

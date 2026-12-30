use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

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
    fn start(data_dir: &Path) -> Self {
        let mut child = Command::new(BIN)
            .args([
                "serve",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--bind",
                "127.0.0.1:0",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn server");
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let url = line
            .trim()
            .strip_prefix("listening on ")
            .unwrap_or_else(|| panic!("bad server banner: {line:?}"))
            .to_string();
        Self {
            child: Some(child),
            url,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn admin_init(data_dir: &Path, vault_id: &str, device: &str) -> String {
    token_from_output(&ok(&[
        "admin",
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        vault_id,
        "--device",
        device,
    ]))
}

fn cli_vault(vault: &Path, url: &str, token: &str, vault_id: &str) {
    fs::create_dir_all(vault).unwrap();
    ok(&["--vault", vault.to_str().unwrap(), "init"]);
    ok(&[
        "--vault",
        vault.to_str().unwrap(),
        "connect",
        "--url",
        url,
        "--token",
        token,
        "--vault-id",
        vault_id,
        "--device",
        "cli-laptop",
    ]);
}

struct ToolOutcome {
    is_error: bool,
    payload: Value,
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn start(args: &[&str]) -> Self {
        Self::start_with_env(args, &[])
    }

    fn start_with_env(args: &[&str], envs: &[(&str, &str)]) -> Self {
        let mut command = Command::new(BIN);
        command.arg("mcp").args(args);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        Self {
            child,
            stdin,
            reader: BufReader::new(stdout),
            next_id: 1,
        }
    }

    fn write_raw(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn send(&mut self, message: &Value) {
        self.write_raw(&serde_json::to_string(message).unwrap());
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).expect("read mcp output");
        assert!(n > 0, "mcp server closed stdout unexpectedly");
        serde_json::from_str(&line)
            .unwrap_or_else(|err| panic!("invalid JSON from mcp: {err}: {line:?}"))
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }));
        let response = self.recv();
        assert_eq!(response["id"], json!(id), "unexpected response: {response}");
        response
    }

    fn notify(&mut self, method: &str) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method }));
    }

    fn initialize(&mut self) -> Value {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0" }
            }),
        );
        self.notify("notifications/initialized");
        assert!(response.get("result").is_some(), "{response}");
        response["result"].clone()
    }

    fn tool(&mut self, name: &str, arguments: Value) -> ToolOutcome {
        let response = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("expected tool result, got {response}"));
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text)
            .unwrap_or_else(|err| panic!("tool text is not valid JSON: {err}: {text}"));
        ToolOutcome { is_error, payload }
    }

    fn tool_ok(&mut self, name: &str, arguments: Value) -> Value {
        let outcome = self.tool(name, arguments);
        assert!(
            !outcome.is_error,
            "tool {name} failed unexpectedly: {}",
            outcome.payload
        );
        outcome.payload
    }

    fn tool_err(&mut self, name: &str, arguments: Value) -> Value {
        let outcome = self.tool(name, arguments);
        assert!(
            outcome.is_error,
            "tool {name} unexpectedly succeeded: {}",
            outcome.payload
        );
        outcome.payload
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn payload_hash(payload: &Value) -> String {
    payload["hash"]
        .as_str()
        .expect("hash in payload")
        .to_string()
}

#[test]
fn mcp_stdio_tools_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("server");
    let token = admin_init(&data_dir, "main", "bootstrap");
    let server = Server::start(&data_dir);
    let vault = tmp.path().join("vault");
    cli_vault(&vault, &server.url, &token, "main");

    let mut mcp = McpClient::start(&[
        "--url",
        &server.url,
        "--token",
        &token,
        "--vault-id",
        "main",
    ]);

    // --- Handshake and protocol basics.
    let init = mcp.initialize();
    assert_eq!(init["protocolVersion"], "2025-06-18");
    assert_eq!(init["serverInfo"]["name"], "vault-sync");
    assert!(init["capabilities"]["tools"].is_object());
    let instructions = init["instructions"].as_str().unwrap();
    assert!(instructions.contains("untrusted"), "{instructions}");

    // Unsupported protocol version negotiates down to our latest.
    let response = mcp.request("initialize", json!({ "protocolVersion": "1999-01-01" }));
    assert_eq!(response["result"]["protocolVersion"], "2025-06-18");

    // Notification produced no response; the next answer is for ping.
    let response = mcp.request("ping", json!({}));
    assert_eq!(response["result"], json!({}));
    let response = mcp.request("tools/list", json!({}));
    let tools = response["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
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
        assert!(
            names.contains(&expected),
            "missing tool {expected}: {names:?}"
        );
    }
    for tool in tools {
        assert!(tool["description"].as_str().unwrap().contains("untrusted"));
        assert!(tool["inputSchema"]["type"] == "object");
        let read_only = tool["annotations"]["readOnlyHint"].as_bool().unwrap();
        match tool["name"].as_str().unwrap() {
            "vault_map" | "list" | "read_note" | "read_file" | "search" | "note_links" => {
                assert!(read_only);
                assert_eq!(tool["annotations"]["destructiveHint"], false);
            }
            "write_note" | "write_file" | "edit_file" => {
                assert!(!read_only);
                assert_eq!(tool["annotations"]["destructiveHint"], true);
            }
            other => panic!("unexpected tool {other}"),
        }
    }

    // --- Read tools on an empty vault.
    let map = mcp.tool_ok("vault_map", json!({}));
    assert_eq!(map["untrusted"], true);
    assert_eq!(map["total_files"], 0);
    assert_eq!(map["files"], json!([]));
    let err = mcp.tool_err("read_note", json!({ "path": "notes/test.md" }));
    assert_eq!(err["error"]["code"], "not_found");

    // --- write_note create / overwrite protections / conflict semantics.
    let content_v1 = "# Updated\nHello [[other]] and [[missing]]\n";
    let created = mcp.tool_ok(
        "write_note",
        json!({ "path": "notes/test.md", "content": content_v1 }),
    );
    assert_eq!(created["ok"], true);
    assert_eq!(created["untrusted"], true);
    let hash1 = payload_hash(&created);
    let rev1 = created["rev"].as_u64().unwrap();
    assert_eq!(
        hash1,
        vault_sync::core::hash::hash_bytes(content_v1.as_bytes())
    );

    // Existing file without expected_hash -> conflict, no overwrite.
    let err = mcp.tool_err(
        "write_note",
        json!({ "path": "notes/test.md", "content": "would overwrite" }),
    );
    assert_eq!(err["error"]["code"], "conflict");
    assert_eq!(err["error"]["details"]["current"]["hash"], hash1);
    assert_eq!(err["error"]["details"]["current"]["rev"], rev1);

    // Wrong expected_hash -> conflict with current details.
    let err = mcp.tool_err(
        "write_note",
        json!({
            "path": "notes/test.md",
            "content": "would overwrite",
            "expected_hash": "0".repeat(64)
        }),
    );
    assert_eq!(err["error"]["code"], "conflict");
    assert_eq!(err["error"]["details"]["current"]["hash"], hash1);

    // expected_hash on a missing file -> conflict (caller expected it to exist).
    let err = mcp.tool_err(
        "write_note",
        json!({ "path": "missing.md", "content": "x", "expected_hash": hash1 }),
    );
    assert_eq!(err["error"]["code"], "conflict");
    assert_eq!(err["error"]["details"]["current"]["exists"], false);

    // Correct expected_hash updates the file.
    let content_v2 = "# Updated twice\nHello [[other]] and [[missing]]\n";
    let updated = mcp.tool_ok(
        "write_note",
        json!({
            "path": "notes/test.md",
            "content": content_v2,
            "expected_hash": hash1
        }),
    );
    let hash2 = payload_hash(&updated);
    assert_ne!(hash2, hash1);
    assert!(updated["rev"].as_u64().unwrap() > rev1);

    // --- read_note / read_file return untrusted envelopes with hash and rev.
    for tool in ["read_note", "read_file"] {
        let read = mcp.tool_ok(tool, json!({ "path": "notes/test.md" }));
        assert_eq!(read["untrusted"], true);
        assert_eq!(read["content"], content_v2);
        assert_eq!(read["hash"], hash2);
        assert_eq!(read["rev"], updated["rev"]);
        assert_eq!(read["truncated"], false);
        assert_eq!(read["total_lines"], 2);
    }
    // Line and char pagination.
    let page = mcp.tool_ok(
        "read_file",
        json!({ "path": "notes/test.md", "start_line": 1, "max_lines": 1 }),
    );
    assert_eq!(page["content"], "# Updated twice\n");
    assert_eq!(page["start_line"], 1);
    assert_eq!(page["end_line"], 1);
    assert_eq!(page["truncated"], true);
    assert!(page["hint"].as_str().unwrap().contains("truncated"));
    let page = mcp.tool_ok(
        "read_file",
        json!({ "path": "notes/test.md", "start_line": 2, "max_lines": 1 }),
    );
    assert_eq!(page["content"], "Hello [[other]] and [[missing]]\n");
    assert_eq!(page["truncated"], false);
    let page = mcp.tool_ok(
        "read_file",
        json!({ "path": "notes/test.md", "max_chars": 256 }),
    );
    // Clamped to the minimum 256 chars; the short note fits entirely.
    assert_eq!(page["content"], content_v2);
    assert_eq!(page["truncated"], false);

    // --- Argument and path validation.
    for bad_path in [
        "../secret.md",
        "/etc/passwd",
        ".trash/notes/test.md",
        ".vault-sync/state.json",
        "a\\b",
    ] {
        let err = mcp.tool_err("read_note", json!({ "path": bad_path }));
        assert_eq!(err["error"]["code"], "invalid_arguments", "path {bad_path}");
    }
    let err = mcp.tool_err(
        "read_note",
        json!({ "path": "notes/test.md", "start_line": "two" }),
    );
    assert_eq!(err["error"]["code"], "invalid_arguments");
    let err = mcp.tool_err("write_note", json!({ "path": "notes/x.md" }));
    assert_eq!(err["error"]["code"], "invalid_arguments");
    let err = mcp.tool_err("list", json!({ "prefix": "../" }));
    assert_eq!(err["error"]["code"], "invalid_arguments");
    let err = mcp.tool_err("search", json!({ "query": "   " }));
    assert_eq!(err["error"]["code"], "invalid_arguments");

    // --- write_file and note_links / backlinks.
    let other = mcp.tool_ok(
        "write_file",
        json!({ "path": "notes/other.md", "content": "Other body\n" }),
    );
    let other_hash = payload_hash(&other);
    mcp.tool_ok(
        "write_file",
        json!({
            "path": "notes/other.md",
            "content": "Back to [[test]] and [[nowhere]]\n",
            "expected_hash": other_hash
        }),
    );
    let links = mcp.tool_ok("note_links", json!({ "path": "notes/test.md" }));
    assert_eq!(links["untrusted"], true);
    assert_eq!(links["links"][0]["target"], "other");
    assert_eq!(links["links"][0]["resolved"], "notes/other.md");
    assert_eq!(links["links"][1]["resolved"], Value::Null);
    assert_eq!(links["unresolved"], json!(["missing"]));
    assert_eq!(links["backlinks"], json!(["notes/other.md"]));
    let err = mcp.tool_err("note_links", json!({ "path": "notes/absent.md" }));
    assert_eq!(err["error"]["code"], "not_found");

    // --- search (FTS5) including Persian text.
    let search = mcp.tool_ok("search", json!({ "query": "Updated" }));
    assert_eq!(search["untrusted"], true);
    assert_eq!(search["results"][0]["path"], "notes/test.md");
    assert!(
        search["results"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("[Updated]")
    );
    mcp.tool_ok(
        "write_note",
        json!({ "path": "notes/fa.md", "content": "سلام دنیا و همگام‌سازی فایل‌ها\n" }),
    );
    let search = mcp.tool_ok("search", json!({ "query": "سلام" }));
    assert_eq!(search["results"][0]["path"], "notes/fa.md");
    let search = mcp.tool_ok("search", json!({ "query": "!!! ((( )))" }));
    assert_eq!(search["results"], json!([]));

    // --- edit_file exact replacement semantics.
    let edited = mcp.tool_ok(
        "edit_file",
        json!({
            "path": "notes/test.md",
            "old_string": "Hello",
            "new_string": "Hi",
            "expected_hash": hash2
        }),
    );
    assert_eq!(edited["changed"], true);
    assert_eq!(edited["replacements"], 1);
    let hash3 = payload_hash(&edited);
    assert!(edited["rev"].as_u64().unwrap() > updated["rev"].as_u64().unwrap());

    // Stale expected_hash -> conflict.
    let err = mcp.tool_err(
        "edit_file",
        json!({
            "path": "notes/test.md",
            "old_string": "Hi",
            "new_string": "Yo",
            "expected_hash": hash2
        }),
    );
    assert_eq!(err["error"]["code"], "conflict");
    assert_eq!(err["error"]["details"]["current"]["hash"], hash3);

    // Missing old_string -> not_found, file unchanged.
    let err = mcp.tool_err(
        "edit_file",
        json!({ "path": "notes/test.md", "old_string": "NOPE", "new_string": "x" }),
    );
    assert_eq!(err["error"]["code"], "not_found");

    // Ambiguous replacement requires replace_all.
    mcp.tool_ok(
        "write_file",
        json!({ "path": "notes/amb.md", "content": "x and x and x\n" }),
    );
    let err = mcp.tool_err(
        "edit_file",
        json!({ "path": "notes/amb.md", "old_string": "x", "new_string": "y" }),
    );
    assert_eq!(err["error"]["code"], "ambiguous");
    assert_eq!(err["error"]["details"]["matches"], 3);
    let replaced = mcp.tool_ok(
        "edit_file",
        json!({
            "path": "notes/amb.md",
            "old_string": "x",
            "new_string": "y",
            "replace_all": true
        }),
    );
    assert_eq!(replaced["replacements"], 3);
    let read = mcp.tool_ok("read_file", json!({ "path": "notes/amb.md" }));
    assert_eq!(read["content"], "y and y and y\n");
    // No-op edit reports changed=false without a new revision.
    let noop = mcp.tool_ok(
        "edit_file",
        json!({ "path": "notes/amb.md", "old_string": "y", "new_string": "y", "replace_all": true }),
    );
    assert_eq!(noop["changed"], false);
    assert_eq!(noop["replacements"], 0);

    // --- vault_map and list pagination.
    let map = mcp.tool_ok("vault_map", json!({ "limit": 2, "offset": 0 }));
    assert_eq!(map["untrusted"], true);
    assert_eq!(map["total_files"], 4);
    assert_eq!(map["returned"], 2);
    assert_eq!(map["truncated"], true);
    assert!(map["hint"].as_str().unwrap().contains("offset=2"));
    let page2 = mcp.tool_ok("vault_map", json!({ "limit": 2, "offset": 2 }));
    assert_eq!(page2["returned"], 2);
    assert_eq!(page2["truncated"], false);
    let page1_paths: Vec<&str> = map["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    let page2_paths: Vec<&str> = page2["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_ne!(page1_paths, page2_paths);

    let listed = mcp.tool_ok("list", json!({ "prefix": "notes/", "limit": 2 }));
    assert_eq!(listed["total"], 4);
    assert_eq!(listed["returned"], 2);
    assert_eq!(listed["truncated"], true);
    let listed = mcp.tool_ok("list", json!({ "prefix": "notes/fa" }));
    assert_eq!(listed["returned"], 1);
    assert_eq!(listed["files"][0]["path"], "notes/fa.md");

    // Character truncation kicks in for content longer than max_chars.
    let long_content = "a".repeat(400);
    mcp.tool_ok(
        "write_file",
        json!({ "path": "notes/long.md", "content": long_content }),
    );
    let page = mcp.tool_ok(
        "read_file",
        json!({ "path": "notes/long.md", "max_chars": 256 }),
    );
    assert_eq!(page["content"].as_str().unwrap().chars().count(), 256);
    assert_eq!(page["truncated"], true);
    assert!(page["hint"].as_str().unwrap().contains("truncated"));

    // --- Protocol-level errors.
    mcp.write_raw("{not valid json");
    let response = mcp.recv();
    assert_eq!(response["id"], Value::Null);
    assert_eq!(response["error"]["code"], -32700);

    let response = mcp.request("does/not/exist", json!({}));
    assert_eq!(response["error"]["code"], -32601);

    let response = mcp.request(
        "tools/call",
        json!({ "name": "no_such_tool", "arguments": {} }),
    );
    assert_eq!(response["error"]["code"], -32602);

    let response = mcp.request("tools/call", json!({ "arguments": {} }));
    assert_eq!(response["error"]["code"], -32602);

    // --- Binary file via the CLI sync path is not returned as text.
    fs::write(vault.join("image.bin"), [0u8, 1, 2, 255, 254]).unwrap();
    fs::write(vault.join("from-cli.md"), "pushed by cli\n").unwrap();
    ok(&["--vault", vault.to_str().unwrap(), "sync"]);
    let err = mcp.tool_err("read_file", json!({ "path": "image.bin" }));
    assert_eq!(err["error"]["code"], "not_text");
    let read = mcp.tool_ok("read_note", json!({ "path": "from-cli.md" }));
    assert_eq!(read["content"], "pushed by cli\n");

    // --- MCP writes are visible to the CLI client through sync.
    ok(&["--vault", vault.to_str().unwrap(), "sync"]);
    let local_test = fs::read_to_string(vault.join("notes/test.md")).unwrap();
    assert!(
        local_test.contains("Hi [[other]] and [[missing]]"),
        "{local_test}"
    );
}

#[test]
fn mcp_uses_vault_dir_config_env_and_enforces_vault_scope() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("server");
    let alpha_token = admin_init(&data_dir, "alpha", "alpha-device");
    let beta_token = token_from_output(&ok(&[
        "admin",
        "device-add",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "alpha",
        "--name",
        "alpha-extra",
    ]));
    let _ = beta_token;
    let beta_token = token_from_output(&ok(&[
        "admin",
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "beta",
        "--device",
        "beta-device",
    ]));
    let server = Server::start(&data_dir);
    let alpha_vault = tmp.path().join("alpha-vault");
    let beta_vault = tmp.path().join("beta-vault");
    cli_vault(&alpha_vault, &server.url, &alpha_token, "alpha");
    cli_vault(&beta_vault, &server.url, &beta_token, "beta");
    fs::write(
        alpha_vault.join("alpha-only.md"),
        "unique alphaword content\n",
    )
    .unwrap();
    fs::write(beta_vault.join("beta-only.md"), "beta content\n").unwrap();
    ok(&["--vault", alpha_vault.to_str().unwrap(), "sync"]);
    ok(&["--vault", beta_vault.to_str().unwrap(), "sync"]);

    // --- MCP configured through --vault-dir (reads .vault-sync/config.json).
    let mut mcp_alpha = McpClient::start(&["--vault-dir", alpha_vault.to_str().unwrap()]);
    mcp_alpha.initialize();
    let read = mcp_alpha.tool_ok("read_note", json!({ "path": "alpha-only.md" }));
    assert_eq!(read["content"], "unique alphaword content\n");

    // --- MCP configured through environment variables.
    let mut mcp_beta = McpClient::start_with_env(
        &[],
        &[
            ("VAULT_SYNC_URL", &server.url),
            ("VAULT_SYNC_TOKEN", &beta_token),
            ("VAULT_SYNC_VAULT_ID", "beta"),
        ],
    );
    mcp_beta.initialize();

    // Beta cannot read or search alpha's data.
    let err = mcp_beta.tool_err("read_note", json!({ "path": "alpha-only.md" }));
    assert_eq!(err["error"]["code"], "not_found");
    let search = mcp_beta.tool_ok("search", json!({ "query": "alphaword" }));
    assert_eq!(search["results"], json!([]));
    let listed = mcp_beta.tool_ok("list", json!({}));
    let paths: Vec<&str> = listed["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["beta-only.md"]);

    // Beta writes stay inside beta.
    mcp_beta.tool_ok(
        "write_note",
        json!({ "path": "beta-note.md", "content": "beta only note\n" }),
    );
    let err = mcp_alpha.tool_err("read_note", json!({ "path": "beta-note.md" }));
    assert_eq!(err["error"]["code"], "not_found");
    let search = mcp_alpha.tool_ok("search", json!({ "query": "beta" }));
    assert_eq!(search["results"], json!([]));

    // An invalid token surfaces as an unauthorized tool error, not a crash.
    let mut mcp_bad = McpClient::start(&[
        "--url",
        &server.url,
        "--token",
        "vs_invalid",
        "--vault-id",
        "alpha",
    ]);
    mcp_bad.initialize();
    let err = mcp_bad.tool_err("vault_map", json!({}));
    assert_eq!(err["error"]["code"], "unauthorized");

    // Missing connection settings fail fast with a clear error.
    let out = Command::new(BIN)
        .arg("mcp")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("missing MCP connection settings"));
}

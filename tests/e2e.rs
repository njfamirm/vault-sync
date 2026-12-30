use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_vault-sync");

struct CmdResult {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_args(args: &[&str]) -> CmdResult {
    let output = Command::new(BIN).args(args).output().expect("spawn binary");
    CmdResult {
        status: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn ok(args: &[&str]) -> String {
    let result = run_args(args);
    assert_eq!(
        result.status,
        Some(0),
        "command failed: {args:?}\nstdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    result.stdout
}

fn run_vault(vault: &Path, args: &[&str]) -> CmdResult {
    let output = Command::new(BIN)
        .arg("--vault")
        .arg(vault)
        .args(args)
        .output()
        .expect("spawn binary");
    CmdResult {
        status: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn vault_ok(vault: &Path, args: &[&str]) -> String {
    let result = run_vault(vault, args);
    assert_eq!(
        result.status,
        Some(0),
        "vault command failed: {args:?}\nstdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    result.stdout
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
    port: u16,
    data_dir: PathBuf,
}

impl Server {
    fn start(data_dir: &Path, port: Option<u16>) -> Self {
        let bind = match port {
            Some(port) => format!("127.0.0.1:{port}"),
            None => "127.0.0.1:0".to_string(),
        };
        let mut child = Command::new(BIN)
            .args([
                "serve",
                "--data-dir",
                data_dir.to_str().unwrap(),
                "--bind",
                &bind,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn server");
        let stdout = child.stdout.take().expect("server stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read server banner");
        let url = line
            .trim()
            .strip_prefix("listening on ")
            .unwrap_or_else(|| panic!("unexpected server banner: {line:?}"))
            .to_string();
        let port = url
            .rsplit(':')
            .next()
            .unwrap()
            .parse::<u16>()
            .expect("parse port");
        Self {
            child: Some(child),
            url,
            port,
            data_dir: data_dir.to_path_buf(),
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn restart(&mut self) -> Server {
        self.stop();
        Server::start(&self.data_dir, Some(self.port))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn init_connect(vault: &Path, url: &str, token: &str, vault_id: &str, device: &str) {
    fs::create_dir_all(vault).unwrap();
    vault_ok(vault, &["init"]);
    vault_ok(
        vault,
        &[
            "connect",
            "--url",
            url,
            "--token",
            token,
            "--vault-id",
            vault_id,
            "--device",
            device,
        ],
    );
}

fn manifest(url: &str, token: &str, vault_id: &str) -> Value {
    let response = ureq::get(&format!("{url}/v1/vaults/{vault_id}/manifest"))
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .expect("manifest request");
    response.into_json().expect("manifest json")
}

fn manifest_paths(manifest: &Value) -> Vec<String> {
    let mut paths: Vec<String> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_string())
        .collect();
    paths.sort();
    paths
}

fn list_tree(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut out = Vec::new();
    if root.is_dir() {
        walk(root, root, &mut out);
    }
    out.sort();
    out
}

fn find_conflict_file(dir: &Path, contains: &str) -> PathBuf {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains("(conflict ") && name.contains(contains) {
            found.push(entry.path());
        }
    }
    assert_eq!(
        found.len(),
        1,
        "expected exactly one conflict file, got {found:?}"
    );
    found.pop().unwrap()
}

fn test_payload() -> Vec<u8> {
    (0..100_000u32)
        .map(|i| ((i * 37 + 11) % 251) as u8)
        .collect()
}

#[test]
fn two_devices_sync_conflict_trash_history_restore_and_ignores() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("server");
    let token_a = {
        let out = ok(&[
            "admin",
            "init",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-id",
            "main",
            "--device",
            "bootstrap",
        ]);
        token_from_output(&out)
    };
    let token_b = {
        let out = ok(&[
            "admin",
            "device-add",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-id",
            "main",
            "--name",
            "desktop",
        ]);
        token_from_output(&out)
    };
    let server = Server::start(&data_dir, None);
    let vault_a = tmp.path().join("vault-a");
    let vault_b = tmp.path().join("vault-b");
    init_connect(&vault_a, &server.url, &token_a, "main", "laptop");
    init_connect(&vault_b, &server.url, &token_b, "main", "desktop");

    // --- Initial upload from A with attachments, hidden config, ignored
    // files and a symlink that must never be followed or uploaded.
    fs::create_dir_all(vault_a.join("notes")).unwrap();
    fs::create_dir_all(vault_a.join(".obsidian")).unwrap();
    fs::create_dir_all(vault_a.join(".git")).unwrap();
    fs::write(vault_a.join("notes/a.md"), "# Hello from A\n").unwrap();
    let binary = test_payload();
    fs::write(vault_a.join("attach.bin"), &binary).unwrap();
    fs::write(vault_a.join(".obsidian/app.json"), "{\"safe\":true}\n").unwrap();
    fs::write(vault_a.join(".DS_Store"), "junk").unwrap();
    fs::write(vault_a.join(".git/config"), "[core]\n").unwrap();
    let outside = tmp.path().join("outside-secret.txt");
    fs::write(&outside, "must not be synced").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, vault_a.join("link-out.md")).unwrap();

    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("pushed 3 ops"), "{out}");
    assert!(out.contains("conflicts 0"), "{out}");
    let remote = manifest(&server.url, &token_a, "main");
    assert_eq!(
        manifest_paths(&remote),
        vec![".obsidian/app.json", "attach.bin", "notes/a.md"]
    );

    // B pulls the initial vault.
    let out = vault_ok(&vault_b, &["sync"]);
    assert!(out.contains("pulled 3 files"), "{out}");
    assert_eq!(fs::read(vault_b.join("attach.bin")).unwrap(), binary);
    assert_eq!(
        fs::read_to_string(vault_b.join("notes/a.md")).unwrap(),
        "# Hello from A\n"
    );
    assert!(vault_b.join(".obsidian/app.json").is_file());
    assert!(!vault_b.join("link-out.md").exists());
    assert!(!vault_b.join(".DS_Store").exists());
    assert!(!vault_b.join(".git").exists());
    assert!(!vault_b.join(".trash").exists());

    // --- B updates the note and adds a new note; A pulls.
    fs::write(vault_b.join("notes/a.md"), "B version\n").unwrap();
    fs::write(vault_b.join("notes/new.md"), "from desktop\n").unwrap();
    vault_ok(&vault_b, &["sync"]);
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("pulled 2 files"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("notes/a.md")).unwrap(),
        "B version\n"
    );
    assert_eq!(
        fs::read_to_string(vault_a.join("notes/new.md")).unwrap(),
        "from desktop\n"
    );

    // --- Binary attachment update round trip.
    let binary2: Vec<u8> = test_payload().into_iter().rev().collect();
    fs::write(vault_b.join("attach.bin"), &binary2).unwrap();
    vault_ok(&vault_b, &["sync"]);
    vault_ok(&vault_a, &["sync"]);
    assert_eq!(fs::read(vault_a.join("attach.bin")).unwrap(), binary2);

    // --- Concurrent edit: A edits locally, B pushes first, A syncs.
    fs::write(vault_a.join("notes/a.md"), "A concurrent edit\n").unwrap();
    fs::write(vault_b.join("notes/a.md"), "B wins\n").unwrap();
    vault_ok(&vault_b, &["sync"]);
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("conflict"), "{out}");
    assert!(out.contains("both sides changed"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("notes/a.md")).unwrap(),
        "B wins\n"
    );
    let conflict_path = find_conflict_file(&vault_a.join("notes"), "laptop");
    assert_eq!(
        fs::read_to_string(&conflict_path).unwrap(),
        "A concurrent edit\n"
    );
    let conflict_name = conflict_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(conflict_name.starts_with("a (conflict laptop "));
    assert!(conflict_name.ends_with(").md"));
    // The conflict copy is uploaded as a new file in the same sync loop.
    let out = vault_ok(&vault_b, &["sync"]);
    assert!(out.contains("pulled 1 files"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_b.join("notes").join(&conflict_name)).unwrap(),
        "A concurrent edit\n"
    );

    // --- Local deletion on B propagates; A moves its copy to .trash.
    fs::remove_file(vault_b.join("notes/a.md")).unwrap();
    vault_ok(&vault_b, &["sync"]);
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("trashed 1"), "{out}");
    assert!(!vault_a.join("notes/a.md").exists());
    let trash_files = list_tree(&vault_a.join(".trash"));
    assert_eq!(trash_files.len(), 1, "{trash_files:?}");
    assert!(trash_files[0].ends_with("notes/a.md"), "{trash_files:?}");
    assert_eq!(
        fs::read_to_string(vault_a.join(".trash").join(&trash_files[0])).unwrap(),
        "B wins\n"
    );
    // Trash is local-only: not synced as a vault file.
    let remote = manifest(&server.url, &token_a, "main");
    assert!(
        !manifest_paths(&remote)
            .iter()
            .any(|p| p.starts_with(".trash"))
    );

    // --- Server trash listing + history + restore specific older version.
    let out = vault_ok(&vault_a, &["trash"]);
    assert!(out.contains("notes/a.md"), "{out}");
    let history = vault_ok(&vault_a, &["history", "notes/a.md"]);
    assert!(history.contains("3 versions"), "{history}");
    let version_ids: Vec<i64> = history
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix('#')
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|id| id.parse::<i64>().ok())
        })
        .collect();
    assert_eq!(version_ids.len(), 3, "{history}");
    let oldest_version = *version_ids.last().unwrap();
    let out = vault_ok(
        &vault_a,
        &[
            "restore",
            "notes/a.md",
            "--version",
            &oldest_version.to_string(),
        ],
    );
    assert!(out.contains("restored notes/a.md"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("notes/a.md")).unwrap(),
        "# Hello from A\n"
    );
    vault_ok(&vault_b, &["sync"]);
    assert_eq!(
        fs::read_to_string(vault_b.join("notes/a.md")).unwrap(),
        "# Hello from A\n"
    );

    // `restore` without --version targets the latest recorded version, which
    // is now the restore we just made, so it is a no-op.
    let out = vault_ok(&vault_a, &["restore", "notes/a.md"]);
    assert!(out.contains("already has the content"), "{out}");
    // Restoring the version that held "B wins" creates another forward
    // revision and pulls it into the local vault on both devices.
    let b_wins_version = version_ids[0].to_string();
    let out = vault_ok(
        &vault_a,
        &["restore", "notes/a.md", "--version", &b_wins_version],
    );
    assert!(out.contains("restored notes/a.md"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("notes/a.md")).unwrap(),
        "B wins\n"
    );
    vault_ok(&vault_b, &["sync"]);
    assert_eq!(
        fs::read_to_string(vault_b.join("notes/a.md")).unwrap(),
        "B wins\n"
    );

    // Status reports a clean, online vault.
    let status = vault_ok(&vault_a, &["status"]);
    assert!(status.contains("connection: online"), "{status}");
    assert!(status.contains("not in sync locally: 0"), "{status}");
    assert!(
        !status.contains("vs_"),
        "status must never print tokens: {status}"
    );

    // Direct fetch still has no ignored/secret files.
    let remote = manifest(&server.url, &token_a, "main");
    let paths = manifest_paths(&remote);
    assert!(!paths.iter().any(|p| p.contains("link-out")));
    assert!(!paths.iter().any(|p| p.contains("outside-secret")));
    assert!(!paths.iter().any(|p| p.starts_with(".git")));
}

#[test]
fn offline_outbox_push_pull_modes_and_crash_replay() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("server");
    let token_a = token_from_output(&ok(&[
        "admin",
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "main",
        "--device",
        "laptop",
    ]));
    let token_b = token_from_output(&ok(&[
        "admin",
        "device-add",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "main",
        "--name",
        "desktop",
    ]));
    let mut server = Server::start(&data_dir, None);
    let vault_a = tmp.path().join("vault-a");
    let vault_b = tmp.path().join("vault-b");
    init_connect(&vault_a, &server.url, &token_a, "main", "laptop");
    init_connect(&vault_b, &server.url, &token_b, "main", "desktop");

    fs::write(vault_a.join("shared.md"), "shared base\n").unwrap();
    fs::write(vault_a.join("remove-me.md"), "to be removed\n").unwrap();
    vault_ok(&vault_a, &["sync"]);
    vault_ok(&vault_b, &["sync"]);
    assert!(vault_b.join("remove-me.md").is_file());

    // --- Offline changes are queued in the durable outbox.
    server.stop();
    fs::write(vault_a.join("shared.md"), "A offline edit\n").unwrap();
    fs::write(vault_a.join("offline-note.md"), "offline first draft\n").unwrap();
    fs::remove_file(vault_a.join("remove-me.md")).unwrap();
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("offline"), "{out}");
    assert!(out.contains("3 pending outbox ops"), "{out}");

    // Editing a path that already has a pending op does not duplicate the op.
    fs::write(vault_a.join("offline-note.md"), "offline second draft\n").unwrap();
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("3 pending outbox ops"), "{out}");
    let state: Value =
        serde_json::from_str(&fs::read_to_string(vault_a.join(".vault-sync/state.json")).unwrap())
            .unwrap();
    assert_eq!(state["outbox"].as_array().unwrap().len(), 3);

    // Pull mode while offline just reports offline and does not enqueue.
    let before = fs::read_to_string(vault_a.join(".vault-sync/state.json")).unwrap();
    let out = vault_ok(&vault_a, &["pull"]);
    assert!(out.contains("offline"), "{out}");
    let after = fs::read_to_string(vault_a.join(".vault-sync/state.json")).unwrap();
    assert_eq!(before, after);

    // --- While A is offline, B updates shared.md and pushes it.
    let mut server = server.restart();
    fs::write(vault_b.join("shared.md"), "B wins remotely\n").unwrap();
    vault_ok(&vault_b, &["sync"]);

    // --- A reconnects: outbox is pushed; conflict is resolved by keeping the
    // remote file and saving A's local edit as a conflict copy.
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("conflict"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("shared.md")).unwrap(),
        "B wins remotely\n"
    );
    let conflict_path = find_conflict_file(&vault_a, "laptop");
    assert_eq!(
        fs::read_to_string(&conflict_path).unwrap(),
        "A offline edit\n"
    );
    assert!(!vault_a.join("remove-me.md").exists());
    assert_eq!(
        fs::read_to_string(vault_a.join("offline-note.md")).unwrap(),
        "offline second draft\n"
    );
    // Final server state has the latest offline draft, not the stale pending one.
    let remote = manifest(&server.url, &token_a, "main");
    let remote_shared = remote["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "shared.md")
        .unwrap();
    assert_eq!(
        remote_shared["hash"],
        vault_sync::core::hash::hash_bytes(b"B wins remotely\n")
    );
    let remote_note = remote["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "offline-note.md")
        .unwrap();
    assert_eq!(
        remote_note["hash"],
        vault_sync::core::hash::hash_bytes(b"offline second draft\n")
    );
    // The conflict copy got uploaded as a new file during the same sync.
    let conflict_name = conflict_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(manifest_paths(&remote).iter().any(|p| p == &conflict_name));

    // B pulls everything and trashes remove-me.md.
    let out = vault_ok(&vault_b, &["sync"]);
    assert!(out.contains("trashed 1"), "{out}");
    assert!(!vault_b.join("remove-me.md").exists());
    assert_eq!(
        fs::read_to_string(vault_b.join("offline-note.md")).unwrap(),
        "offline second draft\n"
    );
    assert_eq!(
        fs::read_to_string(vault_b.join(&conflict_name)).unwrap(),
        "A offline edit\n"
    );

    // --- push mode uploads local changes without downloading remote ones.
    fs::write(vault_a.join("push-only.md"), "pushed from A\n").unwrap();
    fs::write(vault_b.join("remote-only.md"), "lives on B\n").unwrap();
    vault_ok(&vault_b, &["sync"]);
    let out = vault_ok(&vault_a, &["push"]);
    assert!(out.contains("push:"), "{out}");
    assert!(out.contains("pushed 1 ops"), "{out}");
    assert!(!vault_a.join("remote-only.md").exists());
    let remote = manifest(&server.url, &token_a, "main");
    let paths = manifest_paths(&remote);
    assert!(paths.contains(&"push-only.md".to_string()));
    assert!(paths.contains(&"remote-only.md".to_string()));

    // --- pull mode downloads remote-only changes and leaves local changes alone.
    let out = vault_ok(&vault_a, &["pull"]);
    assert!(out.contains("pull:"), "{out}");
    assert!(out.contains("pulled 1 files"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("remote-only.md")).unwrap(),
        "lives on B\n"
    );

    // Diverge shared.md: local edit on A, remote edit pushed by B.
    fs::write(vault_a.join("shared.md"), "A local unpushed\n").unwrap();
    fs::write(vault_b.join("shared.md"), "B remote again\n").unwrap();
    vault_ok(&vault_b, &["sync"]);
    let out = vault_ok(&vault_a, &["pull"]);
    assert!(out.contains("diverged"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("shared.md")).unwrap(),
        "A local unpushed\n"
    );
    // Full sync resolves it with a conflict copy; local edit is preserved.
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("both sides changed"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("shared.md")).unwrap(),
        "B remote again\n"
    );
    let conflicts: Vec<PathBuf> = fs::read_dir(&vault_a)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().contains("(conflict laptop"))
                .unwrap_or(false)
        })
        .collect();
    assert!(!conflicts.is_empty());
    assert!(
        conflicts
            .iter()
            .any(|path| fs::read_to_string(path).unwrap() == "A local unpushed\n")
    );

    // --- Crash replay: simulate a client crash after the server accepted ops
    // but before the client persisted the post-push state. Restoring the old
    // state + outbox blobs makes the client resend the same client_op_id; the
    // server must dedupe so no extra revision/op is created.
    server.stop();
    fs::write(vault_a.join("crash-replay.md"), "crash content\n").unwrap();
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("offline"), "{out}");
    let state_before = fs::read(vault_a.join(".vault-sync/state.json")).unwrap();
    let blob_dir = vault_a.join(".vault-sync/outbox-blobs");
    let blob_hashes: Vec<(String, Vec<u8>)> = if blob_dir.is_dir() {
        fs::read_dir(&blob_dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read(entry.path()).unwrap(),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let server = server.restart();
    vault_ok(&vault_a, &["sync"]);
    let remote_after_push = manifest(&server.url, &token_a, "main");
    let crash_file = remote_after_push["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "crash-replay.md")
        .unwrap();
    let crash_rev = crash_file["rev"].as_u64().unwrap();
    let crash_hash = crash_file["hash"].as_str().unwrap().to_string();

    // Restore the pre-push state and outbox blob, as if the process died
    // right after the server committed the op.
    fs::write(vault_a.join(".vault-sync/state.json"), &state_before).unwrap();
    fs::create_dir_all(&blob_dir).unwrap();
    for (name, bytes) in &blob_hashes {
        fs::write(blob_dir.join(name), bytes).unwrap();
    }
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(
        !out.contains("conflict:") && out.contains("conflicts 0"),
        "replay must be idempotent: {out}"
    );
    let remote_after_replay = manifest(&server.url, &token_a, "main");
    let replay_file = remote_after_replay["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "crash-replay.md")
        .unwrap();
    assert_eq!(replay_file["rev"].as_u64().unwrap(), crash_rev);
    assert_eq!(replay_file["hash"].as_str().unwrap(), crash_hash);
    let conn = rusqlite::Connection::open(data_dir.join("vault.db")).unwrap();
    let op_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM ops WHERE vault_id = 'main' AND path = 'crash-replay.md'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        op_count, 1,
        "replayed client_op_id must not create a second op"
    );
    // State after replay matches the server again.
    let status = vault_ok(&vault_a, &["status"]);
    assert!(status.contains("not in sync locally: 0"), "{status}");
}

#[test]
fn tenant_isolation_and_token_revocation_over_cli() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("server");
    let alpha_token = token_from_output(&ok(&[
        "admin",
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "alpha",
        "--device",
        "alpha-laptop",
    ]));
    ok(&[
        "admin",
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "beta",
        "--device",
        "beta-phone",
    ]);
    let beta_token = {
        // Create a fresh beta token to capture it (the init above printed one
        // too, but we want a deterministic capture here).
        let out = ok(&[
            "admin",
            "device-add",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--vault-id",
            "beta",
            "--name",
            "beta-desktop",
        ]);
        token_from_output(&out)
    };
    let server = Server::start(&data_dir, None);
    let vault_a = tmp.path().join("alpha-vault");
    let vault_b = tmp.path().join("beta-vault");
    init_connect(&vault_a, &server.url, &alpha_token, "alpha", "alpha-laptop");
    init_connect(&vault_b, &server.url, &beta_token, "beta", "beta-desktop");
    fs::write(vault_a.join("secret-plan.md"), "alpha only\n").unwrap();
    vault_ok(&vault_a, &["sync"]);
    vault_ok(&vault_b, &["sync"]);
    assert!(!vault_b.join("secret-plan.md").exists());

    // Wrong vault binding is rejected by `connect` (and by the server).
    let vault_wrong = tmp.path().join("wrong-vault");
    fs::create_dir_all(&vault_wrong).unwrap();
    vault_ok(&vault_wrong, &["init"]);
    let result = run_vault(
        &vault_wrong,
        &[
            "connect",
            "--url",
            &server.url,
            "--token",
            &beta_token,
            "--vault-id",
            "alpha",
            "--device",
            "intruder",
        ],
    );
    assert_ne!(result.status, Some(0));
    assert!(
        result.stderr.to_lowercase().contains("forbidden"),
        "{}",
        result.stderr
    );
    assert!(!vault_wrong.join(".vault-sync/config.json").exists());

    // Device listing never exposes token material.
    let listed = ok(&[
        "admin",
        "device-list",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "alpha",
    ]);
    assert!(listed.contains("alpha-laptop"), "{listed}");
    assert!(!listed.contains("vs_"), "{listed}");
    assert!(!listed.contains(&alpha_token), "{listed}");

    // Revoke alpha's device: sync fails with an auth error; beta still works.
    let listed_rows: Vec<String> = listed
        .lines()
        .filter(|line| line.contains("alpha-laptop"))
        .map(str::to_string)
        .collect();
    assert_eq!(listed_rows.len(), 1);
    let device_id = listed_rows[0]
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let out = ok(&[
        "admin",
        "device-revoke",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--device-id",
        &device_id,
    ]);
    assert!(out.contains("revoked"), "{out}");

    fs::write(vault_a.join("secret-plan.md"), "changed after revoke\n").unwrap();
    let result = run_vault(&vault_a, &["sync"]);
    assert_ne!(result.status, Some(0));
    assert!(
        result
            .stderr
            .to_lowercase()
            .contains("authentication failed")
            || result.stderr.to_lowercase().contains("unauthorized"),
        "{}",
        result.stderr
    );
    // The revoked client did not mutate the server; beta still syncs fine.
    fs::write(vault_b.join("beta-note.md"), "beta content\n").unwrap();
    vault_ok(&vault_b, &["sync"]);
    let remote = manifest(
        &server.url,
        &alpha_token_for_test(&server, &data_dir),
        "alpha",
    );
    assert_eq!(manifest_paths(&remote), vec!["secret-plan.md"]);
    let alpha_file = remote["files"][0]["hash"].as_str().unwrap();
    assert_eq!(
        alpha_file,
        vault_sync::core::hash::hash_bytes(b"alpha only\n")
    );

    // A newly issued device token can reconnect.
    let new_token = token_from_output(&ok(&[
        "admin",
        "device-add",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "alpha",
        "--name",
        "alpha-new",
    ]));
    let vault_new = tmp.path().join("alpha-vault-new");
    init_connect(&vault_new, &server.url, &new_token, "alpha", "alpha-new");
    vault_ok(&vault_new, &["sync"]);
    assert_eq!(
        fs::read_to_string(vault_new.join("secret-plan.md")).unwrap(),
        "alpha only\n"
    );
}

/// Helper for the isolation test: minting a separate alpha token after the
/// original was revoked, so the test can inspect the alpha manifest.
fn alpha_token_for_test(server: &Server, data_dir: &Path) -> String {
    let out = ok(&[
        "admin",
        "device-add",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "alpha",
        "--name",
        "inspector",
    ]);
    let token = token_from_output(&out);
    let _ = server;
    token
}

#[test]
fn crash_cut_points_between_file_apply_and_state_save_converge_without_loss() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("server");
    let token_a = token_from_output(&ok(&[
        "admin",
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "main",
        "--device",
        "laptop",
    ]));
    let token_b = token_from_output(&ok(&[
        "admin",
        "device-add",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "main",
        "--name",
        "desktop",
    ]));
    let mut server = Server::start(&data_dir, None);
    let vault_a = tmp.path().join("vault-a");
    let vault_b = tmp.path().join("vault-b");
    init_connect(&vault_a, &server.url, &token_a, "main", "laptop");
    init_connect(&vault_b, &server.url, &token_b, "main", "desktop");

    let state_path_a = vault_a.join(".vault-sync/state.json");
    let snapshot_state = |vault: &Path| fs::read(vault.join(".vault-sync/state.json")).unwrap();
    let restore_state = |vault: &Path, bytes: &[u8]| {
        fs::write(vault.join(".vault-sync/state.json"), bytes).unwrap()
    };

    // --- Cut 1: remote downloads partially applied / fully applied, state stale.
    fs::write(vault_a.join("p1.md"), "base p1\n").unwrap();
    fs::write(vault_a.join("p2.md"), "base p2\n").unwrap();
    vault_ok(&vault_a, &["sync"]);
    vault_ok(&vault_b, &["sync"]);
    fs::write(vault_b.join("p1.md"), "remote p1\n").unwrap();
    fs::write(vault_b.join("p2.md"), "remote p2\n").unwrap();
    vault_ok(&vault_b, &["sync"]);
    let rev_before = manifest(&server.url, &token_a, "main")["rev"]
        .as_u64()
        .unwrap();

    // As if the process died after writing p1.md but before p2.md and state.
    fs::write(vault_a.join("p1.md"), "remote p1\n").unwrap();
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("pushed 0 ops"), "{out}");
    assert!(out.contains("pulled 1 files"), "{out}");
    assert!(out.contains("conflicts 0"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("p1.md")).unwrap(),
        "remote p1\n"
    );
    assert_eq!(
        fs::read_to_string(vault_a.join("p2.md")).unwrap(),
        "remote p2\n"
    );
    assert_eq!(
        manifest(&server.url, &token_a, "main")["rev"]
            .as_u64()
            .unwrap(),
        rev_before
    );

    // Both files written locally, crash before state.json rename.
    fs::write(vault_b.join("p1.md"), "remote p1b\n").unwrap();
    fs::write(vault_b.join("p2.md"), "remote p2b\n").unwrap();
    vault_ok(&vault_b, &["sync"]);
    let rev_before = manifest(&server.url, &token_a, "main")["rev"]
        .as_u64()
        .unwrap();
    let old_state = snapshot_state(&vault_a);
    vault_ok(&vault_a, &["sync"]);
    assert_eq!(
        fs::read_to_string(vault_a.join("p1.md")).unwrap(),
        "remote p1b\n"
    );
    assert_eq!(
        fs::read_to_string(vault_a.join("p2.md")).unwrap(),
        "remote p2b\n"
    );
    restore_state(&vault_a, &old_state);
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("pushed 0 ops"), "{out}");
    assert!(out.contains("pulled 0 files"), "{out}");
    assert!(out.contains("conflicts 0"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("p1.md")).unwrap(),
        "remote p1b\n"
    );
    assert_eq!(
        fs::read_to_string(vault_a.join("p2.md")).unwrap(),
        "remote p2b\n"
    );
    assert_eq!(
        manifest(&server.url, &token_a, "main")["rev"]
            .as_u64()
            .unwrap(),
        rev_before
    );

    // --- Cut 2: conflict copy moved + remote written + conflict copy uploaded,
    // crash before state.json rename (old state restored).
    fs::write(vault_a.join("shared.md"), "base shared\n").unwrap();
    vault_ok(&vault_a, &["sync"]);
    vault_ok(&vault_b, &["sync"]);
    fs::write(vault_a.join("shared.md"), "A local edit\n").unwrap();
    fs::write(vault_b.join("shared.md"), "B remote edit\n").unwrap();
    vault_ok(&vault_b, &["sync"]);
    let old_state = snapshot_state(&vault_a);
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("both sides changed"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("shared.md")).unwrap(),
        "B remote edit\n"
    );
    let conflict_path = find_conflict_file(&vault_a, "laptop");
    let conflict_name = conflict_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        fs::read_to_string(&conflict_path).unwrap(),
        "A local edit\n"
    );
    let server_before = manifest(&server.url, &token_a, "main");
    let rev_before = server_before["rev"].as_u64().unwrap();
    let paths_before = manifest_paths(&server_before);
    assert!(paths_before.contains(&conflict_name));

    restore_state(&vault_a, &old_state);
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("pushed 0 ops"), "{out}");
    assert!(out.contains("pulled 0 files"), "{out}");
    assert!(out.contains("conflicts 0"), "{out}");
    assert_eq!(
        fs::read_to_string(vault_a.join("shared.md")).unwrap(),
        "B remote edit\n"
    );
    assert_eq!(
        fs::read_to_string(&conflict_path).unwrap(),
        "A local edit\n"
    );
    let conflict_files: Vec<PathBuf> = fs::read_dir(&vault_a)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().contains("(conflict laptop"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(conflict_files.len(), 1, "{conflict_files:?}");
    let server_after = manifest(&server.url, &token_a, "main");
    assert_eq!(server_after["rev"].as_u64().unwrap(), rev_before);
    assert_eq!(manifest_paths(&server_after), paths_before);

    // --- Cut 3: remote deletion applied to .trash, crash before state save.
    fs::write(vault_a.join("gone.md"), "to be deleted\n").unwrap();
    vault_ok(&vault_a, &["sync"]);
    vault_ok(&vault_b, &["sync"]);
    fs::remove_file(vault_b.join("gone.md")).unwrap();
    vault_ok(&vault_b, &["sync"]);
    let old_state = snapshot_state(&vault_a);
    let rev_before = manifest(&server.url, &token_a, "main")["rev"]
        .as_u64()
        .unwrap();
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("trashed 1"), "{out}");
    assert!(!vault_a.join("gone.md").exists());
    let trash_files = list_tree(&vault_a.join(".trash"));
    assert_eq!(trash_files.len(), 1, "{trash_files:?}");
    assert!(trash_files[0].ends_with("gone.md"), "{trash_files:?}");
    assert_eq!(
        fs::read_to_string(vault_a.join(".trash").join(&trash_files[0])).unwrap(),
        "to be deleted\n"
    );
    restore_state(&vault_a, &old_state);
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("pushed 0 ops"), "{out}");
    assert!(out.contains("pulled 0 files"), "{out}");
    assert!(out.contains("conflicts 0"), "{out}");
    assert!(!vault_a.join("gone.md").exists());
    assert_eq!(list_tree(&vault_a.join(".trash")).len(), 1);
    assert_eq!(
        manifest(&server.url, &token_a, "main")["rev"]
            .as_u64()
            .unwrap(),
        rev_before
    );

    // --- Cut 4: outbox ops persisted offline, crash between blob uploads.
    server.stop();
    fs::write(vault_a.join("pending-a.md"), "pending A\n").unwrap();
    fs::write(vault_a.join("pending-b.md"), "pending B\n").unwrap();
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("2 pending outbox ops"), "{out}");
    let server = server.restart();
    // Simulate that the first blob upload completed before the crash.
    let pending_a_hash = vault_sync::core::hash::hash_bytes(b"pending A\n");
    ureq::put(&format!(
        "{}/v1/vaults/main/blobs/{pending_a_hash}",
        server.url
    ))
    .set("Authorization", &format!("Bearer {token_a}"))
    .send_bytes(b"pending A\n")
    .unwrap();
    // A leftover staging temp from an interrupted write must be ignored and cleaned.
    let staging = vault_a.join(".vault-sync/tmp");
    fs::create_dir_all(&staging).unwrap();
    let leftover = staging.join("file-dead.tmp");
    fs::write(&leftover, "partial").unwrap();
    let rev_before = manifest(&server.url, &token_a, "main")["rev"]
        .as_u64()
        .unwrap();
    let out = vault_ok(&vault_a, &["sync"]);
    assert!(out.contains("pushed 2 ops"), "{out}");
    assert!(out.contains("pending outbox 0"), "{out}");
    assert!(!leftover.exists(), "staging temp should be cleaned on sync");
    let remote = manifest(&server.url, &token_a, "main");
    assert_eq!(remote["rev"].as_u64().unwrap(), rev_before + 2);
    let paths = manifest_paths(&remote);
    assert!(paths.contains(&"pending-a.md".to_string()));
    assert!(paths.contains(&"pending-b.md".to_string()));
    assert!(!paths.iter().any(|path| path.contains("tmp")));
    let status = vault_ok(&vault_a, &["status"]);
    assert!(status.contains("not in sync locally: 0"), "{status}");
    assert!(status.contains("pending outbox ops: 0"), "{status}");

    // Atomic state/config writes never leave temp files in `.vault-sync`.
    let meta_entries: Vec<String> = fs::read_dir(vault_a.join(".vault-sync"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !meta_entries.iter().any(|name| name.contains(".tmp-")),
        "{meta_entries:?}"
    );
    assert!(state_path_a.is_file());
}

#[test]
fn initial_sync_batches_outbox_beyond_500_ops() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("server");
    let token = token_from_output(&ok(&[
        "admin",
        "init",
        "--data-dir",
        data_dir.to_str().unwrap(),
        "--vault-id",
        "main",
        "--device",
        "laptop",
    ]));
    let server = Server::start(&data_dir, None);
    let vault = tmp.path().join("vault-bulk");
    init_connect(&vault, &server.url, &token, "main", "laptop");
    fs::create_dir_all(vault.join("notes")).unwrap();
    for index in 0..520 {
        fs::write(
            vault.join(format!("notes/bulk-{index:03}.md")),
            format!("# Bulk note {index}\n"),
        )
        .unwrap();
    }

    let out = vault_ok(&vault, &["sync"]);
    assert!(out.contains("pushed 520 ops"), "{out}");
    assert!(out.contains("pending outbox 0"), "{out}");
    let remote = manifest(&server.url, &token, "main");
    assert_eq!(remote["rev"], 520);
    assert_eq!(manifest_paths(&remote).len(), 520);

    // Second sync is idempotent and creates no further ops.
    let out = vault_ok(&vault, &["sync"]);
    assert!(out.contains("pushed 0 ops"), "{out}");
    assert!(out.contains("pulled 0 files"), "{out}");
    let remote_again = manifest(&server.url, &token, "main");
    assert_eq!(remote_again["rev"], 520);
}

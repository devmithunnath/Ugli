//! `LITE-43`: in-place stdio MCP hot reload (same PID, same pipes) after an engine upgrade.
#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use ugli_core::{
    agent_server::{
        McpProfile, handle_jsonrpc_with_profile,
        hot_reload::{self, ResumeState, take_resume_state_in, write_resume_file_in},
    },
    lifecycle,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ugli-lite43-{tag}-{}",
        uuid::Uuid::now_v7().simple()
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn install_engine_copy(dest: &Path) {
    let staged = dest.with_file_name(".ugli-mcp.staged");
    fs::copy(env!("CARGO_BIN_EXE_ugli-mcp"), &staged).unwrap();
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).unwrap();
    // Atomic rename onto the running path, exactly like the `.app` bundle swap (new inode).
    fs::rename(&staged, dest).unwrap();
}

struct StdioPeer {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
}

impl StdioPeer {
    fn spawn(exe: &Path, worker_dir: &Path) -> Self {
        let mut child = Command::new(exe)
            .args(["--product", "lite"])
            .env(lifecycle::WORKER_DIR_ENV, worker_dir)
            .env(hot_reload::POLL_MS_ENV, "40")
            .env_remove(hot_reload::DISABLE_ENV)
            .env("UGLI_DISABLE_OS_BROWSER_OPEN", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines: rx,
        }
    }

    fn send(&mut self, v: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }

    /// Reads lines until the reply with `id`, returning (reply, notifications seen before it).
    fn reply(&self, id: u64) -> (Value, Vec<Value>) {
        let mut notes = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .expect("stdio reply timed out");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == json!(id) {
                return (v, notes);
            }
            notes.push(v);
        }
    }
}

#[test]
fn stdio_server_hot_reloads_in_place_and_announces_list_changed() {
    let root = temp_dir("e2e");
    let bin_dir = root.join("tools/bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let exe = bin_dir.join("ugli-mcp");
    install_engine_copy(&exe);
    let workers = root.join("workers");

    let mut peer = StdioPeer::spawn(&exe, &workers);
    let pid = peer.child.id();
    peer.send(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "lite43-test", "version": "1"}}
    }));
    let (init, _) = peer.reply(1);
    assert_eq!(
        init["result"]["capabilities"]["tools"]["listChanged"],
        json!(true)
    );

    // Simulate the self-updater swapping in a newly installed engine build.
    std::thread::sleep(Duration::from_millis(150));
    install_engine_copy(&exe);

    let mut reloaded = false;
    let mut id = 10u64;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        id += 1;
        peer.send(&json!({"jsonrpc": "2.0", "id": id, "method": "ping"}));
        let (reply, notes) = peer.reply(id);
        assert_eq!(
            reply["result"],
            json!({}),
            "ping must keep answering across the swap"
        );
        if notes
            .iter()
            .any(|n| n["method"] == "notifications/tools/list_changed")
        {
            reloaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        reloaded,
        "server never hot reloaded onto the new engine build"
    );
    assert!(
        peer.child.try_wait().unwrap().is_none(),
        "same process must still be running"
    );
    assert_eq!(peer.child.id(), pid);

    // The resumed image keeps serving the session normally.
    id += 1;
    peer.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/list", "params": {}}));
    let (tools, _) = peer.reply(id);
    assert!(
        tools["result"]["tools"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
    );

    // Resume files are private and consumed by the new image.
    let leftovers: Vec<_> = fs::read_dir(&workers)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("resume-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "resume file must be deleted after resume"
    );

    // Closing stdin still shuts the server down cleanly.
    drop(peer.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = peer.child.try_wait().unwrap() {
            break s;
        }
        assert!(
            Instant::now() < deadline,
            "server did not exit on stdin EOF"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hot_reload_can_be_disabled_by_env() {
    let root = temp_dir("disabled");
    let exe = root.join("ugli-mcp");
    install_engine_copy(&exe);
    let workers = root.join("workers");
    let mut child = Command::new(&exe)
        .args(["--product", "lite"])
        .env(lifecycle::WORKER_DIR_ENV, &workers)
        .env(hot_reload::POLL_MS_ENV, "40")
        .env(hot_reload::DISABLE_ENV, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{{}}}}}}"#
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    install_engine_copy(&exe);
    std::thread::sleep(Duration::from_millis(600));
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"ping"}}"#).unwrap();
    stdin.flush().unwrap();
    line.clear();
    out.read_line(&mut line).unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        v["id"],
        json!(2),
        "no list_changed notification when disabled"
    );
    drop(stdin);
    let _ = child.wait();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn watcher_detects_verified_new_build_and_rejects_broken_ones() {
    let root = temp_dir("watcher");
    let exe = root.join("ugli-mcp");
    install_engine_copy(&exe);
    let watcher = hot_reload::spawn_watcher_for(exe.clone(), Duration::from_millis(20)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        watcher.ready().is_none(),
        "unchanged binary is never a candidate"
    );

    // A broken "build" that cannot report its version is ignored.
    let staged = root.join(".broken");
    fs::write(&staged, "#!/bin/sh\necho not-an-engine\n").unwrap();
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&staged, &exe).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        watcher.ready().is_none(),
        "broken build must not be adopted"
    );

    install_engine_copy(&exe);
    let deadline = Instant::now() + Duration::from_secs(15);
    let candidate = loop {
        if let Some(c) = watcher.ready() {
            break c;
        }
        assert!(
            Instant::now() < deadline,
            "watcher never adopted the new build"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(candidate.exe, exe);
    assert_eq!(candidate.new_version, ugli_core::release_version());

    // A failed exec makes the current binary the new baseline (no retry storm).
    watcher.mark_failed();
    std::thread::sleep(Duration::from_millis(200));
    assert!(watcher.ready().is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn smoke_test_reports_engine_version() {
    let v = hot_reload::smoke_test_engine(Path::new(env!("CARGO_BIN_EXE_ugli-mcp"))).unwrap();
    assert_eq!(v, ugli_core::release_version());
    assert!(hot_reload::smoke_test_engine(Path::new("/nonexistent/ugli-mcp")).is_err());
}

#[test]
fn resume_files_are_private_single_use_and_confined() {
    let dir = temp_dir("resume");
    let state = ResumeState {
        format: 1,
        from_version: "1.1.1".into(),
        profile: "lite".into(),
        initialize_params: Some(json!({"capabilities": {}})),
        active_project: None,
        project_paths: vec![],
        worker_started_at: Some("2026-12-10T00:00:00Z".into()),
        host_ppid: Some(4242),
    };
    let path = write_resume_file_in(&dir, &state).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(take_resume_state_in(&dir, &path), Some(state.clone()));
    assert!(!path.exists(), "resume file is single-use");
    assert!(take_resume_state_in(&dir, &path).is_none());

    // Group/world-readable files are rejected (and still deleted).
    let loose = write_resume_file_in(&dir, &state).unwrap();
    fs::set_permissions(&loose, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(take_resume_state_in(&dir, &loose).is_none());
    assert!(!loose.exists());

    // Files outside the private runtime dir or with the wrong name are ignored and left alone.
    let other = temp_dir("resume-other");
    let outside = write_resume_file_in(&other, &state).unwrap();
    assert!(take_resume_state_in(&dir, &outside).is_none());
    assert!(outside.exists());
    let misnamed = dir.join("state.json");
    fs::write(&misnamed, serde_json::to_vec(&state).unwrap()).unwrap();
    fs::set_permissions(&misnamed, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(take_resume_state_in(&dir, &misnamed).is_none());
    assert!(misnamed.exists());

    // Symlinked resume paths are never followed.
    let real = write_resume_file_in(&dir, &state).unwrap();
    let link = dir.join("resume-link.json");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(take_resume_state_in(&dir, &link).is_none());
    assert!(real.exists(), "symlink target untouched");
    let _ = fs::remove_file(&real);

    // Unknown formats are rejected.
    let mut future = state;
    future.format = 99;
    let fut = write_resume_file_in(&dir, &future).unwrap();
    assert!(take_resume_state_in(&dir, &fut).is_none());
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&other);
}

#[test]
fn worker_runtime_dir_is_blocked_for_mcp_file_tools() {
    let err = ugli_core::tools::security::validate_safe_local_path(
        "/Users/someone/Library/Application Support/Ugli Core/mcp-workers/resume-1-abc.json",
    );
    assert!(
        err.is_err(),
        "resume files must be unreadable by MCP file tools"
    );
}

#[test]
fn busy_jobs_defer_reload_and_initialize_declares_list_changed() {
    let guard = lifecycle::busy_guard("movie_export");
    assert!(!hot_reload::reload_is_safe());
    drop(guard);

    for profile in [McpProfile::Lite, McpProfile::Compact, McpProfile::Full] {
        let r = handle_jsonrpc_with_profile(
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}),
            profile,
        )
        .unwrap();
        assert_eq!(
            r["result"]["capabilities"]["tools"]["listChanged"],
            json!(true)
        );
    }
    let captured = hot_reload::capture_resume_state(McpProfile::Lite);
    assert!(captured.initialize_params.is_some());
    assert_eq!(captured.from_version, ugli_core::release_version());
}

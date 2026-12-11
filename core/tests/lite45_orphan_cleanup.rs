//! `LITE-45`: orphan hygiene (exit when the AI host dies) and helper-process cleanup.
#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use ugli_core::{agent_server::hot_reload, lifecycle};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ugli-lite45-{tag}-{}",
        uuid::Uuid::now_v7().simple()
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn stdio_server_exits_when_its_host_process_dies_even_if_stdin_stays_open() {
    let root = temp_dir("orphan");
    let workers = root.join("workers");
    // `sh` plays the AI host: it launches the server with an inherited stdin pipe (which this
    // test keeps open), prints the server pid, then exits without closing the pipe.
    let mut host = Command::new("/bin/sh")
        .args([
            "-c",
            // Wait until the server is inside its serve loop (heartbeat written), then exit.
            r#"exec 3<&0
"$1" --product lite <&3 3<&- & pid=$!
echo "$pid"
tries=0
while [ ! -f "$2/worker-$pid.json" ]; do
    kill -0 "$pid" 2>/dev/null || exit 1
    tries=$((tries + 1))
    if [ "$tries" -ge 200 ]; then kill "$pid"; exit 1; fi
    sleep 0.05
done"#,
            "sh",
            env!("CARGO_BIN_EXE_ugli-mcp"),
        ])
        .arg(&workers)
        .env(lifecycle::WORKER_DIR_ENV, &workers)
        .env(hot_reload::POLL_MS_ENV, "40")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let held_stdin = host.stdin.take().unwrap();
    let mut out = BufReader::new(host.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let server_pid: u32 = line.trim().parse().expect("server pid");
    assert!(
        host.wait().unwrap().success(),
        "server never registered its heartbeat"
    );

    wait_until("orphaned server to exit", Duration::from_secs(15), || {
        !lifecycle::pid_is_alive(server_pid)
    });
    assert!(
        !workers.join(format!("worker-{server_pid}.json")).exists(),
        "heartbeat removed when the orphaned server shuts down"
    );
    drop(held_stdin);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tracked_helpers_and_their_process_groups_are_terminated() {
    // A helper that spawns its own grandchild (like HyperFrames → headless browser).
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 60 & echo $!; wait"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let isolated = lifecycle::isolate_process_group(&mut cmd);
    assert!(isolated);
    let mut child = cmd.spawn().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let grandchild: u32 = line.trim().parse().unwrap();
    let guard = lifecycle::track_child(child.id(), "test_helper", isolated);
    assert!(
        lifecycle::tracked_children()
            .iter()
            .any(|(pid, kind)| *pid == child.id() && *kind == "test_helper")
    );

    let signalled = lifecycle::terminate_tracked_children(Duration::from_secs(3));
    assert_eq!(signalled, vec![child.id()]);
    let status = child.wait().unwrap();
    assert!(!status.success(), "helper was terminated");
    wait_until("grandchild to exit", Duration::from_secs(5), || {
        !lifecycle::pid_is_alive(grandchild)
    });
    assert!(lifecycle::tracked_children().is_empty());
    drop(guard);

    // Dropping a guard unregisters the helper without signalling it.
    let mut quick = Command::new("/bin/sleep").arg("0").spawn().unwrap();
    let g = lifecycle::track_child(quick.id(), "quick", false);
    quick.wait().unwrap();
    drop(g);
    assert!(lifecycle::tracked_children().is_empty());
}

#[test]
fn parent_watch_reports_live_parent() {
    let watch = lifecycle::ParentWatch::new();
    assert!(!watch.parent_exited());
    assert_eq!(watch.host_pid(), std::os::unix::process::parent_id());

    // A resumed image watching the original host pid notices it is no longer our parent
    // (the host died across the `exec` boundary and we were re-parented).
    let resumed = lifecycle::ParentWatch::for_host(std::os::unix::process::parent_id() + 100_000);
    assert!(resumed.parent_exited());
}

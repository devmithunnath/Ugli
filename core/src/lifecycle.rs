//! Process lifecycle helpers shared by the stdio MCP server, the self-updater and long-running
//! background jobs (`LITE-43`).
//!
//! * [`busy_guard`] marks in-flight background work (exports, transcription, renders, model
//!   installs) so an in-place hot reload never interrupts it.
//! * [`worker_runtime_dir`] is the private per-user directory used for hot-reload resume files
//!   and MCP worker heartbeats.
//! * [`WorkerHeartbeat`] files (`worker-<pid>.json`) let the self-updater and the Settings window
//!   see which AI-host engines are running, which version they run, and whether they can hot
//!   reload (`LITE-44`).

use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

/// Create the work directory for a single background job.
pub(crate) fn create_job_dir(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path)
    }
}

static BUSY_JOBS: AtomicUsize = AtomicUsize::new(0);

/// RAII marker held by long-running background work. While any guard is alive, the stdio MCP
/// server defers in-place hot reloads so an upgrade never interrupts exports or transcription.
#[must_use = "dropping the guard immediately ends the busy window"]
#[derive(Debug)]
pub struct BusyGuard {
    kind: &'static str,
}

impl BusyGuard {
    /// Short machine label for the kind of work being protected (for diagnostics).
    pub fn kind(&self) -> &'static str {
        self.kind
    }
}

/// Marks the start of long-running background work until the returned guard is dropped.
pub fn busy_guard(kind: &'static str) -> BusyGuard {
    BUSY_JOBS.fetch_add(1, Ordering::SeqCst);
    BusyGuard { kind }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY_JOBS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Number of background jobs currently holding a [`BusyGuard`].
pub fn busy_job_count() -> usize {
    BUSY_JOBS.load(Ordering::SeqCst)
}

static TRACKED_CHILDREN: Mutex<Vec<TrackedChild>> = Mutex::new(Vec::new());

#[derive(Clone, Copy, Debug)]
struct TrackedChild {
    pid: u32,
    kind: &'static str,
    #[cfg_attr(not(unix), allow(dead_code))]
    group_leader: bool,
}

/// Puts a helper process in its own process group (Unix) so [`terminate_tracked_children`] can
/// stop its whole tree (for example the HyperFrames sandbox and its headless browser). No-op on
/// other platforms. Call before `spawn()` and pass `true` to [`track_child`] afterwards.
pub fn isolate_process_group(cmd: &mut Command) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        true
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
        false
    }
}

/// RAII registration of a running helper process (FFmpeg export, movie-export worker,
/// HyperFrames render). Dropping the guard (after the child is waited on) unregisters it.
#[must_use = "dropping the guard immediately unregisters the child"]
#[derive(Debug)]
pub struct ChildGuard {
    pid: u32,
}

impl ChildGuard {
    pub fn pid(&self) -> u32 {
        self.pid
    }
}

/// Registers `pid` so it is terminated if the MCP server shuts down while it is still running.
pub fn track_child(pid: u32, kind: &'static str, group_leader: bool) -> ChildGuard {
    if let Ok(mut list) = TRACKED_CHILDREN.lock() {
        list.push(TrackedChild {
            pid,
            kind,
            group_leader,
        });
    }
    ChildGuard { pid }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Ok(mut list) = TRACKED_CHILDREN.lock() {
            list.retain(|c| c.pid != self.pid);
        }
    }
}

/// `(pid, kind)` of helper processes currently registered with [`track_child`].
pub fn tracked_children() -> Vec<(u32, &'static str)> {
    TRACKED_CHILDREN
        .lock()
        .map(|l| l.iter().map(|c| (c.pid, c.kind)).collect())
        .unwrap_or_default()
}

/// Sends `SIGTERM` to every registered helper (its whole process group when isolated), waits up
/// to `grace`, then `SIGKILL`s survivors. Returns the pids that were signalled. Used when the
/// stdio MCP server shuts down so exports and renders never keep running as orphans (`LITE-45`).
pub fn terminate_tracked_children(grace: Duration) -> Vec<u32> {
    let children: Vec<TrackedChild> = TRACKED_CHILDREN
        .lock()
        .map(|mut l| std::mem::take(&mut *l))
        .unwrap_or_default();
    #[cfg(unix)]
    {
        use nix::{
            sys::signal::{Signal, kill, killpg},
            unistd::Pid,
        };
        let my_pid = std::process::id();
        let my_pgid = nix::unistd::getpgrp().as_raw();
        let signal_all = |sig: Signal| {
            for c in &children {
                let Ok(raw) = i32::try_from(c.pid) else {
                    continue;
                };
                // Never signal init, our own process, or our own process group.
                if raw <= 1 || c.pid == my_pid || raw == my_pgid {
                    continue;
                }
                if c.group_leader {
                    let _ = killpg(Pid::from_raw(raw), sig);
                }
                let _ = kill(Pid::from_raw(raw), sig);
            }
        };
        if children.is_empty() {
            return Vec::new();
        }
        signal_all(Signal::SIGTERM);
        let deadline = std::time::Instant::now() + grace;
        while std::time::Instant::now() < deadline && children.iter().any(|c| pid_is_alive(c.pid)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        signal_all(Signal::SIGKILL);
    }
    #[cfg(windows)]
    {
        let _ = grace;
        for c in &children {
            // Skip the System Idle / System pseudo-processes and ourselves.
            if c.pid <= 4 || c.pid == std::process::id() {
                continue;
            }
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &c.pid.to_string()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = grace;
    }
    children.iter().map(|c| c.pid).collect()
}

/// Watches for the AI host that launched this stdio server going away. Hosts normally close
/// stdin, but if the host crashes while a grandchild still holds the pipe open, the server is
/// re-parented; the original parent pid no longer matches (`LITE-45`).
#[derive(Clone, Copy, Debug)]
pub struct ParentWatch {
    #[cfg_attr(not(unix), allow(dead_code))]
    original_ppid: u32,
}

impl ParentWatch {
    pub fn new() -> Self {
        Self {
            original_ppid: current_parent_pid(),
        }
    }

    /// Watches a specific host pid (carried across an in-place hot reload so a host that died
    /// right at the `exec` boundary is still detected).
    pub fn for_host(host_ppid: u32) -> Self {
        Self {
            original_ppid: host_ppid,
        }
    }

    /// The host pid being watched.
    pub fn host_pid(&self) -> u32 {
        self.original_ppid
    }

    /// `true` once the launching host process has exited.
    pub fn parent_exited(&self) -> bool {
        #[cfg(unix)]
        {
            self.original_ppid > 1 && current_parent_pid() != self.original_ppid
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

impl Default for ParentWatch {
    fn default() -> Self {
        Self::new()
    }
}

fn current_parent_pid() -> u32 {
    #[cfg(unix)]
    {
        std::os::unix::process::parent_id()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Environment override for the worker runtime directory (tests and sandboxed hosts).
pub const WORKER_DIR_ENV: &str = "UGLI_MCP_WORKER_DIR";

/// Returns (and creates with `0o700` on Unix) the private per-user directory used for MCP worker
/// heartbeats and hot-reload resume files: `<app_data_dir>/mcp-workers`.
pub fn worker_runtime_dir() -> io::Result<PathBuf> {
    let dir = match std::env::var_os(WORKER_DIR_ENV).filter(|v| !v.is_empty()) {
        Some(explicit) => PathBuf::from(explicit),
        None => crate::settings::paths::OsPaths::resolve()
            .map(|p| p.app_data_dir.join("mcp-workers"))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing app data directory"))?,
    };
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

const MAX_HEARTBEAT_BYTES: u64 = 64 * 1024;

/// Liveness + version record each stdio MCP worker keeps in `worker-<pid>.json` (`LITE-44`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerHeartbeat {
    pub pid: u32,
    pub version: String,
    pub profile: String,
    /// Executable path the worker runs from (used to match `Ugli Core.app` bundle workers).
    pub exe: String,
    /// MCP host name from `initialize.clientInfo.name` (for example `claude-ai`).
    #[serde(default)]
    pub host: Option<String>,
    pub started_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub busy_jobs: usize,
    /// `true` when this worker swaps itself onto a newly installed build (`LITE-43`).
    #[serde(default)]
    pub hot_reload: bool,
    /// A newly installed version detected but deferred until running jobs finish.
    #[serde(default)]
    pub pending_version: Option<String>,
}

fn heartbeat_name(pid: u32) -> String {
    format!("worker-{pid}.json")
}

/// Atomically writes `hb` as a private (`0600`) `worker-<pid>.json` inside `dir`.
pub fn write_worker_heartbeat_in(dir: &Path, hb: &WorkerHeartbeat) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(hb).map_err(io::Error::other)?;
    let tmp = dir.join(format!(
        ".worker-{}.{}.tmp",
        hb.pid,
        uuid::Uuid::now_v7().simple()
    ));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = opts.open(&tmp).and_then(|mut f| f.write_all(&bytes));
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, dir.join(heartbeat_name(hb.pid))).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Writes this worker's heartbeat into [`worker_runtime_dir`].
pub fn write_worker_heartbeat(hb: &WorkerHeartbeat) -> io::Result<()> {
    write_worker_heartbeat_in(&worker_runtime_dir()?, hb)
}

/// Removes `worker-<pid>.json` from `dir` (ignores missing files).
pub fn remove_worker_heartbeat_in(dir: &Path, pid: u32) {
    let _ = fs::remove_file(dir.join(heartbeat_name(pid)));
}

/// Removes this process's heartbeat from [`worker_runtime_dir`].
pub fn remove_worker_heartbeat(pid: u32) {
    if let Ok(dir) = worker_runtime_dir() {
        remove_worker_heartbeat_in(&dir, pid);
    }
}

/// `true` when `pid` refers to a running process (Unix `kill(pid, 0)`; `EPERM` counts as alive).
pub fn pid_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        if raw <= 0 {
            return false;
        }
        #[cfg(target_os = "linux")]
        if fs::read_to_string(format!("/proc/{raw}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(") ")
                .is_some_and(|(_, fields)| matches!(fields.as_bytes().first(), Some(b'Z' | b'X')))
        }) {
            return false;
        }
        matches!(kill(Pid::from_raw(raw), None), Ok(()) | Err(Errno::EPERM))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// Reads every live worker heartbeat in `dir`, deleting files whose process has exited.
pub fn read_worker_heartbeats_in(dir: &Path) -> Vec<WorkerHeartbeat> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten().take(512) {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(pid) = name
            .strip_prefix("worker-")
            .and_then(|r| r.strip_suffix(".json"))
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        let path = entry.path();
        if !pid_is_alive(pid) {
            let _ = fs::remove_file(&path);
            continue;
        }
        let too_big = entry
            .metadata()
            .map(|m| !m.is_file() || m.len() > MAX_HEARTBEAT_BYTES)
            .unwrap_or(true);
        if too_big {
            continue;
        }
        if let Ok(bytes) = fs::read(&path)
            && let Ok(hb) = serde_json::from_slice::<WorkerHeartbeat>(&bytes)
            && hb.pid == pid
        {
            out.push(hb);
        }
    }
    out.sort_by_key(|h| h.pid);
    out
}

/// Reads every live worker heartbeat in [`worker_runtime_dir`].
pub fn read_worker_heartbeats() -> Vec<WorkerHeartbeat> {
    worker_runtime_dir()
        .map(|d| read_worker_heartbeats_in(&d))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_guard_counts_nested_jobs() {
        let base = busy_job_count();
        let a = busy_guard("export");
        let b = busy_guard("speech");
        assert_eq!(busy_job_count(), base + 2);
        assert_eq!(a.kind(), "export");
        drop(a);
        assert_eq!(busy_job_count(), base + 1);
        drop(b);
        assert_eq!(busy_job_count(), base);
    }
}

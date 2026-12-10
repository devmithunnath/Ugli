//! In-place hot reload for stdio MCP servers (`LITE-43`).
//!
//! AI hosts (Claude Desktop, Codex, Cursor, …) keep one `ugli-mcp` stdio process alive for as
//! long as the host app runs; closing a window or starting a new chat does not restart it. When
//! Ugli Core is upgraded in place, that process keeps executing the old code from memory.
//! Killing it leaves the host's connector "failed" until the user restarts the host app.
//!
//! Instead, the server watches its own executable. Once a new build is installed and passes a
//! `--version` smoke test, the server `exec`s it **between requests** (no partial stdin line, no
//! busy background job, no in-flight loopback HTTP request): same PID, same stdin/stdout pipes,
//! same browser-editor port and token. Session state (negotiated `initialize` params, active
//! project, project keys, media ids) is carried in a private `0600` resume file passed as
//! `--mcp-resume <file>`. The new image then emits `notifications/tools/list_changed` so the
//! host re-fetches tool schemas. The host never sees a disconnect.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use super::{McpProfile, http, lite};
use crate::{
    lifecycle,
    settings::{agents::ActiveProjectHint, paths},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

/// CLI flag carrying the private resume-state file into the re-executed image.
pub const RESUME_ARG: &str = "--mcp-resume";
/// Set to `1` to disable hot reload (the server then behaves exactly like the legacy loop).
pub const DISABLE_ENV: &str = "UGLI_MCP_DISABLE_HOT_RELOAD";
/// Overrides the executable poll interval in milliseconds (tests).
pub const POLL_MS_ENV: &str = "UGLI_MCP_HOT_RELOAD_POLL_MS";

const RESUME_FORMAT: u32 = 1;
const MAX_RESUME_FILE_BYTES: u64 = 4 * 1024 * 1024;
const STALE_RESUME_FILE_AGE: Duration = Duration::from_secs(600);
const SMOKE_TEST_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_POLL: Duration = Duration::from_millis(2000);

static INITIALIZE_PARAMS: Mutex<Option<Value>> = Mutex::new(None);

/// Records the host's `initialize` params so a hot-reloaded image can resume the session
/// without a second handshake.
pub fn record_initialize_params(params: &Value) {
    if let Ok(mut guard) = INITIALIZE_PARAMS.lock() {
        *guard = Some(params.clone());
    }
}

fn recorded_initialize_params() -> Option<Value> {
    INITIALIZE_PARAMS.lock().ok().and_then(|g| g.clone())
}

/// Session state carried across an in-place `exec` (`--mcp-resume <file>`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeState {
    pub format: u32,
    pub from_version: String,
    pub profile: String,
    #[serde(default)]
    pub initialize_params: Option<Value>,
    #[serde(default)]
    pub active_project: Option<ActiveProjectHint>,
    #[serde(default)]
    pub project_paths: Vec<PathBuf>,
    /// RFC 3339 time the worker first started (preserved across hot reloads).
    #[serde(default)]
    pub worker_started_at: Option<String>,
    /// PID of the AI host that launched this worker (kept across `exec`; `LITE-45`).
    #[serde(default)]
    pub host_ppid: Option<u32>,
}

fn profile_label(profile: McpProfile) -> &'static str {
    match profile {
        McpProfile::Lite => "lite",
        McpProfile::Compact => "compact",
        McpProfile::Full => "full",
    }
}

/// Snapshots this process's session state for the next image.
pub fn capture_resume_state(profile: McpProfile) -> ResumeState {
    ResumeState {
        format: RESUME_FORMAT,
        from_version: crate::release_version().to_owned(),
        profile: profile_label(profile).to_owned(),
        initialize_params: recorded_initialize_params(),
        active_project: paths::lite_process_active_project(),
        project_paths: lite::session_project_key_paths(),
        worker_started_at: Some(worker_started_at()),
        host_ppid: Some(host_parent_watch().host_pid()),
    }
}

static HOST_PARENT_WATCH: Mutex<Option<lifecycle::ParentWatch>> = Mutex::new(None);

/// The host-process watch for this worker lineage (first image samples its parent; resumed
/// images reuse the original host pid from the resume state).
fn host_parent_watch() -> lifecycle::ParentWatch {
    let mut guard = match HOST_PARENT_WATCH.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    *guard.get_or_insert_with(lifecycle::ParentWatch::new)
}

static WORKER_STARTED_AT: Mutex<Option<String>> = Mutex::new(None);

fn worker_started_at() -> String {
    let mut guard = match WORKER_STARTED_AT.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard
        .get_or_insert_with(|| chrono::Utc::now().to_rfc3339())
        .clone()
}

fn host_display_name() -> Option<String> {
    let params = recorded_initialize_params()?;
    let name = params["clientInfo"]["name"].as_str()?;
    let clean: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
    let clean = clean.trim().to_owned();
    (!clean.is_empty()).then_some(clean)
}

/// Publishes this worker's `worker-<pid>.json` heartbeat on start, whenever host / busy /
/// pending-version state changes, and at least every 30 s (`LITE-44`).
struct HeartbeatPublisher {
    pid: u32,
    profile: &'static str,
    exe: String,
    hot_reload: bool,
    last_key: Option<(Option<String>, usize, Option<String>)>,
    last_write: Instant,
}

impl HeartbeatPublisher {
    const REFRESH: Duration = Duration::from_secs(30);

    fn new(profile: McpProfile, hot_reload: bool) -> Self {
        Self {
            pid: std::process::id(),
            profile: profile_label(profile),
            exe: std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            hot_reload,
            last_key: None,
            last_write: Instant::now(),
        }
    }

    fn publish(&mut self, pending_version: Option<String>) {
        let key = (
            host_display_name(),
            lifecycle::busy_job_count(),
            pending_version,
        );
        if self.last_key.as_ref() == Some(&key) && self.last_write.elapsed() < Self::REFRESH {
            return;
        }
        let hb = lifecycle::WorkerHeartbeat {
            pid: self.pid,
            version: crate::release_version().to_owned(),
            profile: self.profile.to_owned(),
            exe: self.exe.clone(),
            host: key.0.clone(),
            started_at: worker_started_at(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            busy_jobs: key.1,
            hot_reload: self.hot_reload,
            pending_version: key.2.clone(),
        };
        let _ = lifecycle::write_worker_heartbeat(&hb);
        self.last_key = Some(key);
        self.last_write = Instant::now();
    }

    fn remove(&self) {
        lifecycle::remove_worker_heartbeat(self.pid);
    }
}

/// Restores session state in a freshly re-executed image. Returns `true` when the host had
/// completed `initialize` (so `notifications/tools/list_changed` should be emitted).
pub fn apply_resume_state(state: &ResumeState, _profile: McpProfile) -> bool {
    if let Some(started) = state.worker_started_at.as_ref()
        && let Ok(mut guard) = WORKER_STARTED_AT.lock()
    {
        *guard = Some(started.clone());
    }
    if let Some(host) = state.host_ppid.filter(|&p| p > 1)
        && let Ok(mut guard) = HOST_PARENT_WATCH.lock()
    {
        *guard = Some(lifecycle::ParentWatch::for_host(host));
    }
    if let Some(params) = &state.initialize_params {
        record_initialize_params(params);
    }
    if let Some(hint) = state.active_project.clone() {
        paths::restore_lite_process_active_project(hint);
    }
    for path in &state.project_paths {
        if path.is_dir() {
            lite::register_session_project_key(path);
        }
    }
    state.initialize_params.is_some()
}

/// Writes `state` to a new private (`0600`, `create_new`) resume file in the worker runtime dir.
pub fn write_resume_file(state: &ResumeState) -> io::Result<PathBuf> {
    write_resume_file_in(&lifecycle::worker_runtime_dir()?, state)
}

/// Writes `state` to a new private (`0600`, `create_new`) resume file inside `dir`.
pub fn write_resume_file_in(dir: &Path, state: &ResumeState) -> io::Result<PathBuf> {
    let path = dir.join(format!(
        "resume-{}-{}.json",
        std::process::id(),
        Uuid::now_v7().simple()
    ));
    let bytes = serde_json::to_vec(state).map_err(io::Error::other)?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(path)
}

/// Reads and deletes a resume file. Only files named `resume-*.json` directly inside the private
/// worker runtime dir (and, on Unix, not group/world accessible) are accepted.
pub fn take_resume_state(path: &Path) -> Option<ResumeState> {
    take_resume_state_in(&lifecycle::worker_runtime_dir().ok()?, path)
}

/// Same as [`take_resume_state`] for an explicit private runtime `dir`.
pub fn take_resume_state_in(dir: &Path, path: &Path) -> Option<ResumeState> {
    // Never follow a symlinked resume path (it could point at another private file).
    if fs::symlink_metadata(path).ok()?.file_type().is_symlink() {
        return None;
    }
    let dir = fs::canonicalize(dir).ok()?;
    let canon = fs::canonicalize(path).ok()?;
    let name_ok = canon
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("resume-") && n.ends_with(".json"));
    if !name_ok || canon.parent() != Some(dir.as_path()) {
        return None;
    }
    let meta = fs::symlink_metadata(&canon).ok();
    let bytes = fs::read(&canon).ok();
    let _ = fs::remove_file(&canon);
    let meta = meta?;
    if !meta.is_file() || meta.len() > MAX_RESUME_FILE_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return None;
        }
    }
    let state: ResumeState = serde_json::from_slice(&bytes?).ok()?;
    (state.format == RESUME_FORMAT).then_some(state)
}

fn prune_stale_resume_files() {
    let Ok(dir) = lifecycle::worker_runtime_dir() else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten().take(256) {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !(name.starts_with("resume-") && name.ends_with(".json")) {
            continue;
        }
        let old = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > STALE_RESUME_FILE_AGE);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Runs `<exe> --version` with a timeout and returns the reported engine version. Guards against
/// swapping a live host connection onto a binary that cannot even start.
pub fn smoke_test_engine(exe: &Path) -> Result<String, String> {
    let mut child = Command::new(exe)
        .arg("--version")
        .env(DISABLE_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start `{}`: {e}", exe.display()))?;
    let deadline = Instant::now() + SMOKE_TEST_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("`--version` smoke test timed out".into());
            }
            Err(e) => return Err(format!("could not wait for smoke test: {e}")),
        }
    };
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    if !status.success() {
        return Err(format!("`--version` exited with {status}"));
    }
    let version = out
        .trim()
        .strip_prefix("ugli-mcp ")
        .and_then(|rest| rest.split_whitespace().next())
        .ok_or_else(|| format!("unexpected `--version` output `{}`", out.trim()))?;
    semver::Version::parse(version).map_err(|e| e.to_string())?;
    Ok(version.to_owned())
}

/// A verified newly installed engine build ready to be `exec`ed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadCandidate {
    pub exe: PathBuf,
    pub new_version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExeIdentity {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
    mtime_nsec: i64,
}

#[cfg(unix)]
fn exe_identity(path: &Path) -> Option<ExeIdentity> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    Some(ExeIdentity {
        dev: m.dev(),
        ino: m.ino(),
        len: m.len(),
        mtime: m.mtime(),
        mtime_nsec: m.mtime_nsec(),
    })
}

#[derive(Default)]
struct WatchState {
    ready: Option<ReloadCandidate>,
    failed: bool,
}

/// Background watcher that detects a newly installed engine binary at the running executable's
/// path, waits until it is stable across two polls, smoke-tests it, then marks it ready.
pub struct HotReloadWatcher {
    shared: Arc<Mutex<WatchState>>,
}

impl HotReloadWatcher {
    /// The verified candidate, if a new build is installed and ready.
    pub fn ready(&self) -> Option<ReloadCandidate> {
        self.shared.lock().ok().and_then(|s| s.ready.clone())
    }

    /// Records a failed `exec`; the watcher adopts the current binary as its new baseline so it
    /// never retries in a tight loop, and resumes watching for the next install.
    pub fn mark_failed(&self) {
        if let Ok(mut s) = self.shared.lock() {
            s.ready = None;
            s.failed = true;
        }
    }
}

fn hot_reload_disabled() -> bool {
    std::env::var(DISABLE_ENV).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
}

fn configured_poll_interval() -> Duration {
    std::env::var(POLL_MS_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|ms| Duration::from_millis(ms.clamp(20, 60_000)))
        .unwrap_or(DEFAULT_POLL)
}

/// Starts watching the running executable (`std::env::current_exe`). Returns `None` when hot
/// reload is disabled or the executable cannot be inspected.
#[cfg(unix)]
pub fn spawn_watcher() -> Option<HotReloadWatcher> {
    if hot_reload_disabled() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    prune_stale_resume_files();
    spawn_watcher_for(exe, configured_poll_interval())
}

/// Starts watching `exe` every `poll` (exposed for tests).
#[cfg(unix)]
pub fn spawn_watcher_for(exe: PathBuf, poll: Duration) -> Option<HotReloadWatcher> {
    let mut baseline = exe_identity(&exe)?;
    let shared = Arc::new(Mutex::new(WatchState::default()));
    let thread_shared = Arc::clone(&shared);
    std::thread::Builder::new()
        .name("ugli-mcp-hot-reload".into())
        .spawn(move || {
            let mut pending: Option<ExeIdentity> = None;
            loop {
                std::thread::sleep(poll);
                {
                    let Ok(mut s) = thread_shared.lock() else {
                        return;
                    };
                    if s.failed {
                        s.failed = false;
                        if let Some(cur) = exe_identity(&exe) {
                            baseline = cur;
                        }
                        pending = None;
                        continue;
                    }
                    if s.ready.is_some() {
                        continue;
                    }
                }
                let Some(cur) = exe_identity(&exe) else {
                    pending = None;
                    continue;
                };
                if cur == baseline {
                    pending = None;
                    continue;
                }
                if pending.as_ref() != Some(&cur) {
                    pending = Some(cur);
                    continue;
                }
                match smoke_test_engine(&exe) {
                    Ok(new_version) => {
                        if let Ok(mut s) = thread_shared.lock() {
                            s.ready = Some(ReloadCandidate {
                                exe: exe.clone(),
                                new_version,
                            });
                        }
                    }
                    Err(e) => {
                        eprintln!(
                            "ugli-mcp: ignoring updated engine at `{}`: {e}",
                            exe.display()
                        );
                        baseline = cur;
                    }
                }
                pending = None;
            }
        })
        .ok()?;
    Some(HotReloadWatcher { shared })
}

/// `true` when no background job and no loopback HTTP request is in flight.
pub fn reload_is_safe() -> bool {
    lifecycle::busy_job_count() == 0 && http::active_http_request_count() == 0
}

/// Original `argv[0]` plus arguments with any previous `--mcp-resume <file>` stripped.
fn reload_argv() -> (std::ffi::OsString, Vec<std::ffi::OsString>) {
    let mut it = std::env::args_os();
    let arg0 = it.next().unwrap_or_default();
    let mut args = Vec::new();
    let mut skip_value = false;
    for a in it {
        if skip_value {
            skip_value = false;
            continue;
        }
        if a == RESUME_ARG {
            skip_value = true;
            continue;
        }
        if a.to_str().is_some_and(|s| s.starts_with("--mcp-resume=")) {
            continue;
        }
        args.push(a);
    }
    (arg0, args)
}

/// Replaces the current process image with `candidate` (same PID, same stdio pipes). Only
/// returns on failure, after removing the resume file.
#[cfg(unix)]
pub fn exec_reload(candidate: &ReloadCandidate, state: &ResumeState) -> io::Error {
    use std::os::unix::process::CommandExt;
    let resume_path = match write_resume_file(state) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let (arg0, args) = reload_argv();
    let err = Command::new(&candidate.exe)
        .arg0(arg0)
        .args(args)
        .arg(RESUME_ARG)
        .arg(&resume_path)
        .exec();
    let _ = fs::remove_file(&resume_path);
    err
}

const LIST_CHANGED_NOTIFICATION: &str =
    r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
const MAX_LINE_BYTES: usize = 1_048_576;

/// Unix stdio loop: polls stdin with a short timeout so the server can hot reload at an idle
/// point. Reads from a duplicated unbuffered stdin descriptor and only `exec`s when no partial
/// line is buffered, so no host bytes are ever lost across the swap.
#[cfg(unix)]
pub fn serve_stdio_unix(profile: McpProfile, resume_path: Option<&Path>) -> io::Result<()> {
    use nix::{
        errno::Errno,
        poll::{PollFd, PollFlags, PollTimeout, poll},
    };
    use std::os::fd::AsFd;

    // Lock stdout only around each message write so no background thread can ever block on
    // the global stdout lock while this loop waits in `poll()`.
    let write_line = |line: &str| -> io::Result<()> {
        let mut out = io::stdout().lock();
        writeln!(out, "{line}")?;
        out.flush()
    };
    if let Some(state) = resume_path.and_then(take_resume_state)
        && apply_resume_state(&state, profile)
    {
        write_line(LIST_CHANGED_NOTIFICATION)?;
    }

    let watcher = spawn_watcher();
    let parent = host_parent_watch();
    let mut heartbeat = HeartbeatPublisher::new(profile, watcher.is_some());
    heartbeat.publish(None);
    let tick_ms = u16::try_from(configured_poll_interval().as_millis().min(1000)).unwrap_or(1000);
    let mut input = fs::File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut chunk = vec![0u8; 64 * 1024];

    let result = 'serve: loop {
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if pos > MAX_LINE_BYTES {
                break 'serve Ok(());
            }
            let line: Vec<u8> = buf.drain(..=pos).collect();
            if let Some(reply) = super::reply_for_stdio_line(&line, profile) {
                write_line(&reply.to_string())?;
            }
        }
        if buf.len() > MAX_LINE_BYTES {
            break Ok(());
        }

        if buf.is_empty()
            && let Some(w) = watcher.as_ref()
            && let Some(candidate) = w.ready()
        {
            if !reload_is_safe() {
                heartbeat.publish(Some(candidate.new_version.clone()));
            } else {
                io::stdout().lock().flush()?;
                let state = capture_resume_state(profile);
                super::shutdown_stdio_server_resources();
                let err = exec_reload(&candidate, &state);
                eprintln!(
                    "ugli-mcp: hot reload to v{} failed ({err}); continuing on v{}",
                    candidate.new_version,
                    crate::release_version()
                );
                w.mark_failed();
                continue;
            }
        } else {
            heartbeat.publish(None);
        }

        if parent.parent_exited() {
            eprintln!("ugli-mcp: AI host process exited; shutting down");
            break Ok(());
        }

        let ready = {
            let mut fds = [PollFd::new(input.as_fd(), PollFlags::POLLIN)];
            match poll(&mut fds, PollTimeout::from(tick_ms)) {
                Ok(n) => n > 0,
                Err(Errno::EINTR) => false,
                Err(e) => break Err(io::Error::from(e)),
            }
        };
        if !ready {
            continue;
        }
        match input.read(&mut chunk) {
            Ok(0) => break Ok(()),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => break Err(e),
        }
    };
    heartbeat.remove();
    super::shutdown_stdio_server_on_exit();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_argv_strips_previous_resume_flag() {
        // `reload_argv` reads the real process args; just ensure it never yields the flag.
        let (_, args) = reload_argv();
        assert!(!args.iter().any(|a| a == RESUME_ARG));
    }

    #[test]
    fn resume_state_round_trips_with_defaults() {
        let state: ResumeState =
            serde_json::from_str(r#"{"format":1,"fromVersion":"1.1.1","profile":"lite"}"#).unwrap();
        assert_eq!(state.format, 1);
        assert!(state.initialize_params.is_none());
        assert!(state.project_paths.is_empty());
    }
}

//! Sandboxed headless CLI transport for opt-in Claude Code & Codex CLI providers (D34).
//! Security invariants:
//! - Direct `Command::new(absolute_binary)` (never a shell).
//! - Prompt piped strictly via `stdin` (never in argv).
//! - Built-in tools, user MCP configs, and disk session persistence disabled.
//! - Isolated empty read-only working directory cleaned up on Drop.
//! - API key env vars scrubbed in subscription mode to prevent surprise API billing.
//! - Process-group teardown on cancellation/timeout; bounded 2 MiB output capture.
//! - Raw stdout/stderr never logged or returned to callers.
use super::{
    agents::AgentPaths,
    job_client::{JobAudit, Recipient},
    model_policy::{MIN_REASONING_EFFORT, enforce_flagship_cli_model},
};
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use uuid::Uuid;

const CLI_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_CLI_BYTES: u64 = 2 * 1024 * 1024;

pub const QUOTA_PREFIX: &str = "QUOTA_EXCEEDED::";
pub const AUTH_PREFIX: &str = "AUTH_EXPIRED::";

pub(super) fn repaired_path(cli: &Path) -> OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = cli.parent() {
        dirs.push(parent.to_path_buf());
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        if let Some(home) = env::home_dir() {
            dirs.push(home.join(".local/bin"));
        }
    }
    if let Some(existing) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&existing));
    }
    env::join_paths(dirs).unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default())
}

struct ScopedTempDir(PathBuf);
impl ScopedTempDir {
    fn create(prefix: &str) -> Result<Self, String> {
        let dir = env::temp_dir().join(format!("ugli-{prefix}-{}", Uuid::now_v7()));
        fs::create_dir(&dir).map_err(|_| "Could not prepare isolated workspace.".to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        Ok(Self(dir))
    }
    fn empty_readonly_cwd(&self) -> Result<PathBuf, String> {
        let cwd = self.0.join("cwd");
        fs::create_dir(&cwd).map_err(|_| "Could not prepare isolated workspace.".to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&cwd, fs::Permissions::from_mode(0o500));
        }
        Ok(cwd)
    }
}
impl Drop for ScopedTempDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let cwd = self.0.join("cwd");
            if cwd.exists() {
                let _ = fs::set_permissions(&cwd, fs::Permissions::from_mode(0o700));
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn is_quota_text(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "weekly limit",
        "usage limit",
        "hit your limit",
        "limit reached",
        "rate limit",
        "rate_limit",
        "too many requests",
        "quota exceeded",
        "insufficient_quota",
        "credit balance",
        "out of credits",
        "0% left",
        "status 429",
        "http 429",
        "error 429",
        "limit resets",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_auth_text(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "not logged in",
        "login required",
        "please log in",
        "sign in",
        "unauthorized",
        "authentication failed",
        "expired token",
        "invalid_token",
        "status 401",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn provider_display(provider: &str) -> &'static str {
    match provider {
        "cli_claude" => "Claude Code",
        "cli_codex" => "Codex",
        "cli_antigravity" => "Antigravity",
        _ => "Local AI CLI",
    }
}

fn classify_cli_failure(provider: &str, stdout: &str, stderr: &str) -> String {
    let name = provider_display(provider);
    let combined = format!("{stdout}\n{stderr}");
    if is_quota_text(&combined) {
        return format!(
            "{QUOTA_PREFIX}{name} reached its subscription usage or weekly limit. Pick another AI provider or your backup option to continue."
        );
    }
    if is_auth_text(&combined) {
        let hint = match provider {
            "cli_claude" => "claude auth login",
            "cli_antigravity" => "agy",
            _ => "codex login",
        };
        return format!(
            "{AUTH_PREFIX}{name} is signed out. Run `{hint}` in Terminal or pick another AI provider."
        );
    }
    format!(
        "{name} couldn’t complete this request. Try again or pick another AI provider in Configure."
    )
}

fn terminate_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child.id().to_string();
        let pgid_arg = format!("-{pid}");
        let _ = Command::new("/bin/kill")
            .args(["-TERM", "--", &pgid_arg])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let deadline = Instant::now() + Duration::from_millis(350);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &pgid_arg])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

struct CliRunResult {
    success: bool,
    stdout: String,
    stderr: String,
    oversized: bool,
}

fn spawn_and_collect(
    mut cmd: Command,
    stdin_payload: &str,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<CliRunResult, String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = {
        // Dispatch worker threads block SIGCHLD. Restore the calling thread immediately
        // after spawn; the independent CLI needs this signal to reap its credential helpers.
        #[cfg(target_os = "macos")]
        let _restore = {
            use nix::sys::signal::{SigSet, SigmaskHow, Signal};
            struct RestoreMask(SigSet);
            impl Drop for RestoreMask {
                fn drop(&mut self) {
                    let _ = self.0.thread_set_mask();
                }
            }
            let mut child_signal = SigSet::empty();
            child_signal.add(Signal::SIGCHLD);
            RestoreMask(
                child_signal
                    .thread_swap_mask(SigmaskHow::SIG_UNBLOCK)
                    .map_err(|_| "Couldn’t initialize the AI CLI process.".to_string())?,
            )
        };
        cmd.spawn()
    };
    let mut child = started.map_err(|_| "Couldn’t start the installed AI CLI.".to_string())?;

    let mut out_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "CLI stdout unavailable.".to_string())?;
    let mut err_pipe = child
        .stderr
        .take()
        .ok_or_else(|| "CLI stderr unavailable.".to_string())?;

    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe
            .by_ref()
            .take(MAX_CLI_BYTES + 1)
            .read_to_end(&mut buf);
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe
            .by_ref()
            .take(MAX_CLI_BYTES + 1)
            .read_to_end(&mut buf);
        buf
    });

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_payload.as_bytes());
        let _ = stdin.flush();
    }

    let start = Instant::now();
    let status = loop {
        if cancel.load(Ordering::Acquire) {
            terminate_process_group(&mut child);
            let _ = out_thread.join();
            let _ = err_thread.join();
            return Err("Cancelled.".to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() > timeout => {
                terminate_process_group(&mut child);
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(
                    "The local AI CLI timed out. Try again or switch AI providers.".to_string(),
                );
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => {
                terminate_process_group(&mut child);
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err("The local AI CLI stopped unexpectedly.".to_string());
            }
        }
    };

    let out_bytes = out_thread.join().unwrap_or_default();
    let err_bytes = err_thread.join().unwrap_or_default();
    let oversized =
        out_bytes.len() as u64 > MAX_CLI_BYTES || err_bytes.len() as u64 > MAX_CLI_BYTES;
    Ok(CliRunResult {
        success: status.success(),
        stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
        oversized,
    })
}

fn parse_json_text(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    // Strip ```json ... ``` fences if a CLI wraps structured text
    if let Some(stripped) = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        && let Some(end) = stripped.rfind("```")
        && let Ok(v) = serde_json::from_str::<Value>(stripped[..end].trim())
    {
        return Some(v);
    }
    if let (Some(a), Some(b)) = (trimmed.find('{'), trimmed.rfind('}'))
        && a < b
        && let Ok(v) = serde_json::from_str::<Value>(&trimmed[a..=b])
    {
        return Some(v);
    }
    None
}

pub(super) fn complete_cli(
    who: &Recipient,
    system: &str,
    payload: &str,
    schema: &Value,
    cancel: &AtomicBool,
    audit: &mut JobAudit<'_>,
) -> Result<Value, String> {
    let paths =
        AgentPaths::current().map_err(|_| "Could not locate installed AI CLIs.".to_string())?;
    let cli_id = match who.provider.as_str() {
        "cli_codex" => "codex",
        "cli_antigravity" => "antigravity",
        _ => "claude",
    };
    let binary = paths.cli(cli_id).ok_or_else(|| {
        format!(
            "{} is not installed on this Mac. Reinstall it or pick another AI provider in Configure.",
            provider_display(&who.provider)
        )
    })?;
    complete_cli_with_binary(
        who,
        &binary,
        system,
        payload,
        schema,
        cancel,
        audit,
        CLI_TIMEOUT,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn complete_cli_with_binary(
    who: &Recipient,
    binary: &Path,
    system: &str,
    payload: &str,
    schema: &Value,
    cancel: &AtomicBool,
    audit: &mut JobAudit<'_>,
    timeout: Duration,
) -> Result<Value, String> {
    let work = ScopedTempDir::create(match who.provider.as_str() {
        "cli_codex" => "codex",
        "cli_antigravity" => "antigravity",
        _ => "claude",
    })?;
    let cwd = work.empty_readonly_cwd()?;

    let animation_job = audit.job == "clip_animation";
    if who.provider == "cli_claude" {
        let schema_str =
            serde_json::to_string(schema).map_err(|_| "Invalid output schema.".to_string())?;
        let flagship_model = enforce_flagship_cli_model("cli_claude", &who.model);
        let mut cmd = Command::new(binary);
        cmd.args([
            "-p",
            "--output-format",
            if audit.frame.is_some() {
                "stream-json"
            } else {
                "json"
            },
            "--json-schema",
            &schema_str,
            "--system-prompt",
            system,
            "--tools",
            "",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--no-chrome",
            "--no-session-persistence",
            "--model",
            &flagship_model,
            "--effort",
            MIN_REASONING_EFFORT,
        ]);
        cmd.current_dir(&cwd)
            .env("PATH", repaired_path(binary))
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_AUTH_TOKEN");

        let input;
        let image_input = audit.frame.is_some();
        let stdin = if let Some(frame) = audit.frame.as_ref() {
            use base64::{Engine as _, engine::general_purpose::STANDARD};
            cmd.args(["--input-format", "stream-json", "--verbose"]);
            input=serde_json::json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":payload},{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":STANDARD.encode(frame)}}]}}).to_string()+"\n";
            &input
        } else {
            payload
        };
        let res = spawn_and_collect(cmd, stdin, cancel, timeout)?;
        if res.oversized {
            return Err("Provider response too large.".to_string());
        }
        if !res.success {
            return Err(classify_cli_failure("cli_claude", &res.stdout, &res.stderr));
        }
        let result_text = if image_input {
            res.stdout
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("")
        } else {
            res.stdout.trim()
        };
        let envelope: Value = serde_json::from_str(result_text)
            .map_err(|_| "Invalid structured response from Claude Code.".to_string())?;
        audit.count(&envelope);
        if envelope["is_error"].as_bool() == Some(true) {
            let msg = envelope["result"].as_str().unwrap_or_default();
            return Err(classify_cli_failure("cli_claude", msg, &res.stderr));
        }
        if envelope["structured_output"].is_object() {
            return Ok(envelope["structured_output"].clone());
        }
        if let Some(result_str) = envelope["result"].as_str()
            && let Some(parsed) = parse_json_text(result_str)
        {
            return Ok(parsed);
        }
        if envelope.is_object() && envelope.get("type").is_none() {
            return Ok(envelope);
        }
        return Err("Invalid structured response from Claude Code.".to_string());
    }

    if who.provider == "cli_antigravity" {
        let schema_path = work.0.join("schema.json");
        let schema_bytes =
            serde_json::to_vec(schema).map_err(|_| "Invalid output schema.".to_string())?;
        fs::write(&schema_path, schema_bytes)
            .map_err(|_| "Could not write output schema.".to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&schema_path, fs::Permissions::from_mode(0o600));
        }

        let flagship_model = enforce_flagship_cli_model("cli_antigravity", &who.model);
        let timeout_arg = format!("{}s", timeout.as_secs().max(10));
        let mut cmd = Command::new(binary);
        cmd.args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--disable-slash-commands",
            "--sandbox",
            "--model",
            &flagship_model,
            "--effort",
            MIN_REASONING_EFFORT,
            "--print-timeout",
            &timeout_arg,
            "--json-schema",
        ])
        .arg(&schema_path)
        .current_dir(&cwd)
        .env("PATH", repaired_path(binary))
        .env_remove("GEMINI_API_KEY")
        .env_remove("GOOGLE_API_KEY");

        let combined_prompt = format!("{system}\n\n{payload}");
        let ndjson_input = serde_json::json!({
            "event": "user",
            "message": { "content": combined_prompt }
        })
        .to_string()
            + "\n";
        let res = spawn_and_collect(cmd, &ndjson_input, cancel, timeout)?;
        if res.oversized {
            return Err("Provider response too large.".to_string());
        }
        if !res.success {
            return Err(classify_cli_failure(
                "cli_antigravity",
                &res.stdout,
                &res.stderr,
            ));
        }
        // Scan NDJSON lines from the end for the terminal `{"event":"result","result":{...}}` envelope.
        let mut result_envelope: Option<Value> = None;
        for line in res.stdout.lines().rev() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(obj) = serde_json::from_str::<Value>(trimmed) {
                if obj["event"].as_str() == Some("result") && obj["result"].is_object() {
                    result_envelope = Some(obj["result"].clone());
                    break;
                }
                if obj.get("structured_output").is_some() || obj.get("status").is_some() {
                    result_envelope = Some(obj);
                    break;
                }
            }
        }
        let envelope = result_envelope
            .ok_or_else(|| "Invalid structured response from Antigravity.".to_string())?;
        audit.count(&envelope);
        if envelope["status"]
            .as_str()
            .is_some_and(|st| !st.eq_ignore_ascii_case("SUCCESS"))
        {
            let err_msg = envelope["error"].as_str().unwrap_or_default();
            return Err(classify_cli_failure(
                "cli_antigravity",
                err_msg,
                &res.stderr,
            ));
        }
        if envelope["structured_output"].is_object() {
            return Ok(envelope["structured_output"].clone());
        }
        if let Some(resp_str) = envelope["response"].as_str()
            && let Some(parsed) = parse_json_text(resp_str)
        {
            return Ok(parsed);
        }
        return Err("Invalid structured response from Antigravity.".to_string());
    }

    // cli_codex
    let schema_path = work.0.join("schema.json");
    let out_path = work.0.join("out.json");
    let schema_bytes =
        serde_json::to_vec(schema).map_err(|_| "Invalid output schema.".to_string())?;
    fs::write(&schema_path, schema_bytes)
        .map_err(|_| "Could not write output schema.".to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&schema_path, fs::Permissions::from_mode(0o600));
    }

    // Non-negotiable high reasoning effort for all Codex editing & director calls (Ugli 0.8.0).
    let reasoning_effort = format!("model_reasoning_effort=\"{MIN_REASONING_EFFORT}\"");
    let flagship_model = enforce_flagship_cli_model("cli_codex", &who.model);
    let mut cmd = Command::new(binary);
    cmd.args([
        "exec",
        "--ephemeral",
        "--ignore-user-config",
        "--ignore-rules",
        "--skip-git-repo-check",
        "--color",
        "never",
        "-c",
        &reasoning_effort,
        "-m",
        &flagship_model,
        "-C",
    ])
    .arg(&cwd)
    .arg("--output-schema")
    .arg(&schema_path)
    .arg("-o")
    .arg(&out_path);
    if animation_job {
        // The app may be launched under Xcode. Its injected libraries belong to the host,
        // not the separately installed CLI or its credential helpers.
        #[cfg(target_os = "macos")]
        for (name, _) in
            env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("DYLD_"))
        {
            cmd.env_remove(name);
        }
        // Deny file access outside an empty workspace. The host attaches JPEG bytes before
        // inference. Neither the project nor the original recording is an input path.
        cmd.args([
            "--strict-config",
            "-c",
            "default_permissions='clip'",
            "-c",
            "permissions.clip.filesystem={ ':minimal'='read', ':workspace_roots'='read' }",
            "-c",
            "permissions.clip.network.enabled=false",
            "-c",
            "approval_policy='never'",
            "-c",
            "web_search='disabled'",
            "-c",
            "project_doc_max_bytes=0",
        ]);
        for feature in [
            "apps",
            "plugins",
            "remote_plugin",
            "hooks",
            "shell_tool",
            "unified_exec",
            "view_image",
            "computer_use",
            "browser_use",
            "multi_agent",
            "multi_agent_v2",
            "skill_search",
        ] {
            cmd.args(["--disable", feature]);
        }
        cmd.args(["--enable", "skip_host_skill_discovery"]);
        if let Some(frame) = audit.frame.as_ref() {
            let path = work.0.join("frame.jpg");
            fs::write(&path, frame).map_err(|_| "Could not prepare selected thumbnail.")?;
            cmd.arg("--image").arg(path);
        }
    } else {
        cmd.args(["--sandbox", "read-only"]);
    }
    cmd.arg("-")
        .current_dir(&cwd)
        .env("PATH", repaired_path(binary))
        .env_remove("OPENAI_API_KEY");

    let combined_prompt = format!("{system}\n\n{payload}");
    let res = spawn_and_collect(cmd, &combined_prompt, cancel, timeout)?;
    if res.oversized {
        return Err("Provider response too large.".to_string());
    }
    if !res.success {
        return Err(classify_cli_failure("cli_codex", &res.stdout, &res.stderr));
    }
    if let Ok(raw) = fs::read_to_string(&out_path)
        && let Some(parsed) = parse_json_text(&raw)
    {
        return Ok(parsed);
    }
    if let Some(parsed) = parse_json_text(&res.stdout) {
        return Ok(parsed);
    }
    Err("Invalid structured response from Codex.".to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn make_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        p
    }

    #[test]
    fn claude_cli_locks_tools_scrubs_api_key_and_parses_structured_output() {
        let dir = env::temp_dir().join(Uuid::now_v7().to_string());
        fs::create_dir(&dir).unwrap();
        let args_log = dir.join("args.txt");
        let env_log = dir.join("env.txt");
        let stdin_log = dir.join("stdin.txt");
        let script = make_script(
            &dir,
            "claude",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf 'KEY=%s\\n' \"${{ANTHROPIC_API_KEY:-NONE}}\" > '{}'\ncat > '{}'\necho '{{\"type\":\"result\",\"is_error\":false,\"structured_output\":{{\"keep\":[]}},\"usage\":{{\"input_tokens\":120,\"output_tokens\":25}}}}'\n",
                args_log.display(),
                env_log.display(),
                stdin_log.display()
            ),
        );
        let who = Recipient {
            provider: "cli_claude".into(),
            model: "sonnet".into(),
            base: String::new(),
        };
        let cancel = AtomicBool::new(false);
        let mut audit = JobAudit::new("cut_review", &who);
        let out = complete_cli_with_binary(
            &who,
            &script,
            "System instructions",
            "<recording_data_json>{\"hi\":1}</recording_data_json>",
            &json!({"type":"object"}),
            &cancel,
            &mut audit,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(out, json!({"keep": []}));
        let args = fs::read_to_string(&args_log).unwrap();
        assert!(args.contains("--tools"));
        assert!(args.contains("--strict-mcp-config"));
        assert!(args.contains("--no-session-persistence"));
        assert!(args.contains("--disable-slash-commands"));
        assert!(args.contains("--effort\nhigh"));
        assert!(args.contains("--model\nopus"));
        assert_eq!(fs::read_to_string(&env_log).unwrap().trim(), "KEY=NONE");
        assert!(
            fs::read_to_string(&stdin_log)
                .unwrap()
                .contains("recording_data_json")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_cli_runs_ephemeral_read_only_and_classifies_weekly_limit() {
        let dir = env::temp_dir().join(Uuid::now_v7().to_string());
        fs::create_dir(&dir).unwrap();
        let args_log = dir.join("args.txt");
        let ok_script = make_script(
            &dir,
            "codex-ok",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nOUT=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then OUT=\"$2\"; shift 2; continue; fi\n  shift\ndone\ncat >/dev/null\nprintf '{{\"keep\":[{{\"from\":\"#0\",\"to\":\"#2\",\"reason\":\"clean\"}}]}}' > \"$OUT\"\n",
                args_log.display()
            ),
        );
        let who = Recipient {
            provider: "cli_codex".into(),
            model: "default".into(),
            base: String::new(),
        };
        let cancel = AtomicBool::new(false);
        let mut audit = JobAudit::new("cut_review", &who);
        let out = complete_cli_with_binary(
            &who,
            &ok_script,
            "System",
            "<recording_data_json>{}</recording_data_json>",
            &json!({"type":"object"}),
            &cancel,
            &mut audit,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(out["keep"][0]["from"], "#0");
        let args = fs::read_to_string(&args_log).unwrap();
        assert!(args.contains("--ephemeral"));
        assert!(args.contains("--ignore-user-config"));
        assert!(args.contains("--sandbox"));
        assert!(args.contains("read-only"));
        assert!(args.contains("model_reasoning_effort=\"high\""));
        assert!(args.contains("-m\ngpt-6.2-astra"));

        let quota_script = make_script(
            &dir,
            "codex-quota",
            "#!/bin/sh\necho 'Error: You have reached your weekly limit (0% left).' >&2\nexit 1\n",
        );
        let mut audit2 = JobAudit::new("cut_review", &who);
        let err = complete_cli_with_binary(
            &who,
            &quota_script,
            "System",
            "{}",
            &json!({"type":"object"}),
            &cancel,
            &mut audit2,
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.starts_with(QUOTA_PREFIX), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelling_cli_terminates_quickly() {
        let dir = env::temp_dir().join(Uuid::now_v7().to_string());
        fs::create_dir(&dir).unwrap();
        let slow = make_script(&dir, "claude-slow", "#!/bin/sh\nsleep 20\n");
        let who = Recipient {
            provider: "cli_claude".into(),
            model: "sonnet".into(),
            base: String::new(),
        };
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let cancel_clone = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            cancel_clone.store(true, Ordering::Release);
        });
        let start = Instant::now();
        let mut audit = JobAudit::new("cut_review", &who);
        let err = complete_cli_with_binary(
            &who,
            &slow,
            "System",
            "{}",
            &json!({"type":"object"}),
            &cancel,
            &mut audit,
            Duration::from_secs(10),
        )
        .unwrap_err();
        assert_eq!(err, "Cancelled.");
        assert!(start.elapsed() < Duration::from_secs(3));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn antigravity_cli_enforces_flagship_neon_high_reasoning_and_stream_json() {
        let dir = env::temp_dir().join(Uuid::now_v7().to_string());
        fs::create_dir(&dir).unwrap();
        let args_log = dir.join("args.txt");
        let env_log = dir.join("env.txt");
        let stdin_log = dir.join("stdin.txt");
        let script = make_script(
            &dir,
            "agy",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf 'KEY=%s\\n' \"${{GEMINI_API_KEY:-NONE}}\" > '{}'\ncat > '{}'\necho '{{\"event\":\"init\",\"conversation_id\":\"c1\",\"init\":{{\"model\":\"gemini-4-neon-high\"}}}}'\necho '{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"structured_output\":{{\"keep\":[]}},\"usage\":{{\"input_tokens\":210,\"output_tokens\":45,\"thinking_tokens\":180}}}}}}'\n",
                args_log.display(),
                env_log.display(),
                stdin_log.display()
            ),
        );
        // Passing a low-tier model must automatically upgrade to flagship gemini-4-neon-high at high effort!
        let who = Recipient {
            provider: "cli_antigravity".into(),
            model: "gemini-4-neon-low".into(),
            base: String::new(),
        };
        let cancel = AtomicBool::new(false);
        let mut audit = JobAudit::new("agent_turn", &who);
        let out = complete_cli_with_binary(
            &who,
            &script,
            "System director",
            "<recording_data_json>{\"clip\":1}</recording_data_json>",
            &json!({"type":"object"}),
            &cancel,
            &mut audit,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(out, json!({"keep": []}));
        let args = fs::read_to_string(&args_log).unwrap();
        assert!(args.contains("--input-format\nstream-json"));
        assert!(args.contains("--output-format\nstream-json"));
        assert!(args.contains("--disable-slash-commands"));
        assert!(args.contains("--sandbox"));
        assert!(args.contains("--model\ngemini-4-neon-high"));
        assert!(args.contains("--effort\nhigh"));
        assert_eq!(fs::read_to_string(&env_log).unwrap().trim(), "KEY=NONE");
        let stdin_raw = fs::read_to_string(&stdin_log).unwrap();
        let stdin_msg: Value = serde_json::from_str(stdin_raw.trim()).unwrap();
        assert_eq!(stdin_msg["event"], "user");
        assert!(
            stdin_msg["message"]["content"]
                .as_str()
                .unwrap()
                .contains("recording_data_json")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "live local CLI smoke test against installed agy/claude binaries"]
    fn live_installed_cli_high_reasoning_smoke_test() {
        let paths = AgentPaths::current().expect("agent paths");
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["ok"],
            "properties": {
                "ok": { "type": "boolean" }
            }
        });
        let cancel = AtomicBool::new(false);

        let mut succeeded = 0usize;
        for (cli_id, provider, model) in [
            ("antigravity", "cli_antigravity", "gemini-4-neon-high"),
            ("codex", "cli_codex", "gpt-6.2-astra"),
            ("claude", "cli_claude", "opus"),
        ] {
            let Some(bin) = paths.cli(cli_id) else {
                continue;
            };
            let who = Recipient {
                provider: provider.into(),
                model: model.into(),
                base: String::new(),
            };
            let mut audit = JobAudit::new("agent_turn", &who);
            match complete_cli_with_binary(
                &who,
                &bin,
                "Return strictly JSON matching the schema with ok=true.",
                "Respond with {\"ok\":true}.",
                &schema,
                &cancel,
                &mut audit,
                Duration::from_secs(60),
            ) {
                Ok(out) => {
                    eprintln!("[Live {provider} {model} @ high] out={out}");
                    assert_eq!(out["ok"], json!(true));
                    succeeded += 1;
                }
                Err(e) if e.starts_with(AUTH_PREFIX) || e.starts_with(QUOTA_PREFIX) => {
                    eprintln!("[Live {provider} {model} @ high] skipped (auth/quota): {e}");
                }
                Err(e) => panic!("live {provider} {model} @ high failed unexpectedly: {e}"),
            }
        }
        assert!(
            succeeded >= 1,
            "expected at least one signed-in local CLI to succeed"
        );
    }
}

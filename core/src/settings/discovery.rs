//! Local AI server & installed CLI discovery (D34).
//! Strictly read-only: probes loopback model servers and invokes only public CLI status
//! subcommands (`claude auth status --json`, `codex login status`). Never reads OAuth tokens.
use super::{
    Result, SetupConnection,
    agents::AgentPaths,
    cli_transport, invalid,
    model_policy::{
        DEFAULT_ANTIGRAVITY_MODEL, DEFAULT_CLAUDE_CLI_MODEL, DEFAULT_CODEX_MODEL,
        antigravity_cli_default_models, claude_cli_flagship_models, codex_cli_flagship_models,
        filter_flagship_antigravity_models,
    },
};
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::Value;
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const OLLAMA_DEFAULT_BASE: &str = "http://127.0.0.1:11434";
pub const LMSTUDIO_DEFAULT_BASE: &str = "http://127.0.0.1:1234";
const LOCAL_HTTP_TIMEOUT: Duration = Duration::from_millis(900);
const CLI_PROBE_TIMEOUT: Duration = Duration::from_millis(3000);
const MAX_PROBE_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct DetectedLocalAi {
    pub id: String,
    pub kind: String,
    pub provider: String,
    pub name: String,
    pub found: bool,
    pub ready: bool,
    pub source_label: String,
    pub version: String,
    pub account_label: String,
    pub privacy_label: String,
    pub models: Vec<String>,
    pub default_model: Option<String>,
    pub endpoint: Option<String>,
    pub status_message: String,
}

pub(crate) fn is_loopback_endpoint(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint.trim())
        .is_ok_and(|u| matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}

pub(crate) fn model_looks_remote_routed(model: &str) -> bool {
    let lower = model.trim().to_lowercase();
    lower.ends_with(":cloud")
        || lower.ends_with("-cloud")
        || lower.contains(":cloud-")
        || lower.contains("@lm-link")
        || lower.contains("lm-link/")
}

fn ollama_entry_is_cloud(entry: &Value, name: &str) -> bool {
    entry["remote_model"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
        || entry["remote_host"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        || model_looks_remote_routed(name)
}

fn lmstudio_entry_is_remote(entry: &Value, id: &str) -> bool {
    let str_has_link = |v: &Value| {
        v.as_str().is_some_and(|s| {
            let l = s.to_lowercase();
            l.contains("lm-link") || l.contains("lmlink") || l.contains("remote")
        })
    };
    entry["remote"].as_bool() == Some(true)
        || entry["is_remote"].as_bool() == Some(true)
        || entry["remote_host"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        || entry["device_id"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("local"))
        || str_has_link(&entry["instance_reference"])
        || str_has_link(&entry["device"])
        || str_has_link(&entry["origin"])
        || str_has_link(&entry["location"])
        || model_looks_remote_routed(id)
}

/// Single provenance-aware locality labeling rule shared across discovery, Onboarding, Configure,
/// Backup selection, and the native recovery switcher.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn ai_provider_privacy_label(
    provider: String,
    endpoint: Option<String>,
    model: Option<String>,
) -> String {
    match provider.as_str() {
        "gemini" | "claude" | "openai" => "Cloud API".into(),
        "cli_claude" => "Transcript sent via Claude Code".into(),
        "cli_codex" => "Transcript sent via Codex".into(),
        "cli_antigravity" => "Transcript sent via Antigravity".into(),
        "compatible" => {
            let ep = endpoint.as_deref().unwrap_or("").trim();
            if ep.is_empty() || !is_loopback_endpoint(ep) {
                return "Remote server".into();
            }
            if model.as_deref().is_some_and(model_looks_remote_routed) {
                return "Remote via local server".into();
            }
            "Local server (check model host)".into()
        }
        _ => "External provider".into(),
    }
}

pub(super) fn claude_cli_models() -> Vec<String> {
    claude_cli_flagship_models()
}

pub(super) fn codex_cli_models() -> Vec<String> {
    codex_cli_flagship_models()
}

pub(super) fn antigravity_cli_models() -> Vec<String> {
    antigravity_cli_default_models()
}

fn source_tag(path: &Path) -> String {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let s = canonical.to_string_lossy();
    let raw = path.to_string_lossy();
    if s.contains("/Applications/ChatGPT.app/") || raw.contains("/Applications/ChatGPT.app/") {
        "ChatGPT app".into()
    } else if s.contains("/opt/homebrew/")
        || s.contains("/usr/local/Cellar/")
        || raw.contains("/opt/homebrew/")
    {
        "Homebrew".into()
    } else if s.contains("/.local/bin/") || raw.contains("/.local/bin/") {
        "Local install".into()
    } else {
        "Installed CLI".into()
    }
}

fn clean_version(raw: &str) -> String {
    for tok in raw.split_whitespace() {
        let trimmed = tok
            .trim_start_matches('v')
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
        if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) && trimmed.contains('.') {
            return format!("v{trimmed}");
        }
    }
    String::new()
}

fn run_probe(cli: &Path, args: &[&str], scrub_env: &[&str]) -> Option<(bool, String, String)> {
    let mut cmd = Command::new(cli);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PATH", cli_transport::repaired_path(cli));
    for key in scrub_env {
        cmd.env_remove(key);
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let mut err = child.stderr.take()?;
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.by_ref().take(MAX_PROBE_BYTES).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err.by_ref().take(MAX_PROBE_BYTES).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });
    let start = Instant::now();
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if start.elapsed() > CLI_PROBE_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Some((success, stdout, stderr))
}

fn fetch_local_json(url: &str) -> Option<Value> {
    let client = Client::builder()
        .timeout(LOCAL_HTTP_TIMEOUT)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .ok()?;
    let resp = client.get(url).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let mut buf = Vec::new();
    resp.take(MAX_PROBE_BYTES + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_PROBE_BYTES {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

pub(super) fn probe_ollama(base: &str) -> DetectedLocalAi {
    let base = base.trim_end_matches('/');
    let endpoint = format!("{base}/v1");
    let tags = fetch_local_json(&format!("{base}/api/tags"));
    let Some(data) = tags else {
        return DetectedLocalAi {
            id: "ollama".into(),
            kind: "local_http".into(),
            provider: "compatible".into(),
            name: "Ollama".into(),
            found: false,
            ready: false,
            source_label: endpoint.clone(),
            version: String::new(),
            account_label: String::new(),
            privacy_label: "On this Mac".into(),
            models: vec![],
            default_model: None,
            endpoint: Some(endpoint),
            status_message: "Not running on this Mac.".into(),
        };
    };
    let version = fetch_local_json(&format!("{base}/api/version"))
        .and_then(|v| v["version"].as_str().map(clean_version))
        .unwrap_or_default();
    let mut verified_local = true;
    let mut local_models: Vec<String> = Vec::new();
    let mut cloud_models: Vec<String> = Vec::new();
    for entry in data["models"].as_array().into_iter().flatten() {
        let Some(name) = entry["name"]
            .as_str()
            .or_else(|| entry["model"].as_str())
            .map(str::trim)
            .filter(|m| !m.is_empty() && !m.to_lowercase().contains("embed"))
        else {
            continue;
        };
        if ollama_entry_is_cloud(entry, name) {
            cloud_models.push(name.to_owned());
        } else {
            verified_local &= entry["size"].as_u64().is_some_and(|size| size > 0)
                && entry["details"]["format"].as_str() == Some("gguf");
            local_models.push(name.to_owned());
        }
    }
    local_models.sort();
    local_models.dedup();
    cloud_models.sort();
    cloud_models.dedup();

    // Prefer genuinely local models first so default selection stays on-device when available.
    let mut models = local_models.clone();
    models.extend(cloud_models.iter().cloned());
    let ready = !models.is_empty();
    let count = models.len();
    let account_label = if count == 1 {
        "1 model".into()
    } else if count > 1 {
        format!("{count} models")
    } else {
        "No models pulled yet".into()
    };
    let privacy_label = match (local_models.is_empty(), cloud_models.is_empty()) {
        (false, true) if verified_local => "On this Mac".into(),
        (false, true) => "Local server (check model host)".into(),
        (true, false) => "Ollama Cloud (remote)".into(),
        (false, false) => "Local server + Ollama Cloud".into(),
        (true, true) => "Local server (check model host)".into(),
    };
    DetectedLocalAi {
        id: "ollama".into(),
        kind: "local_http".into(),
        provider: "compatible".into(),
        name: "Ollama".into(),
        found: true,
        ready,
        source_label: endpoint.clone(),
        version,
        account_label,
        privacy_label,
        default_model: models.first().cloned(),
        models,
        endpoint: Some(endpoint),
        status_message: if ready {
            String::new()
        } else {
            "Ollama is running, but no chat models are installed. Pull a model (for example `ollama pull llama3.1`) and click Rescan.".into()
        },
    }
}

pub(super) fn probe_lmstudio(base: &str) -> DetectedLocalAi {
    let base = base.trim_end_matches('/');
    let endpoint = format!("{base}/v1");
    // Prefer LM Studio's richer `/api/v0/models` metadata when available so we can inspect
    // locality/LM Link fields; fall back to OpenAI-compatible `/v1/models` with honest disclosure.
    let rich = fetch_local_json(&format!("{base}/api/v0/models"));
    let (entries, provenance_verified) = if let Some(ref data) = rich {
        if let Some(arr) = data["data"].as_array() {
            (arr.clone(), true)
        } else {
            (vec![], false)
        }
    } else {
        let Some(data) = fetch_local_json(&format!("{endpoint}/models")) else {
            return DetectedLocalAi {
                id: "lmstudio".into(),
                kind: "local_http".into(),
                provider: "compatible".into(),
                name: "LM Studio".into(),
                found: false,
                ready: false,
                source_label: endpoint.clone(),
                version: String::new(),
                account_label: String::new(),
                privacy_label: "Local server (check model host)".into(),
                models: vec![],
                default_model: None,
                endpoint: Some(endpoint),
                status_message: "Not running on this Mac.".into(),
            };
        };
        (data["data"].as_array().cloned().unwrap_or_default(), false)
    };

    let mut local_models: Vec<String> = Vec::new();
    let mut remote_models: Vec<String> = Vec::new();
    for entry in &entries {
        let Some(id) = entry["id"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty() && !m.to_lowercase().contains("embed"))
        else {
            continue;
        };
        if lmstudio_entry_is_remote(entry, id) {
            remote_models.push(id.to_owned());
        } else {
            local_models.push(id.to_owned());
        }
    }
    local_models.sort();
    local_models.dedup();
    remote_models.sort();
    remote_models.dedup();

    let mut models = local_models.clone();
    models.extend(remote_models.iter().cloned());
    let ready = !models.is_empty();
    let count = models.len();
    let account_label = if count == 1 {
        "1 model".into()
    } else if count > 1 {
        format!("{count} models")
    } else {
        "No model loaded".into()
    };
    let privacy_label = if !remote_models.is_empty() {
        if local_models.is_empty() {
            "Remote via LM Link".into()
        } else {
            "Local + LM Link (remote)".into()
        }
    } else if provenance_verified
        && !local_models.is_empty()
        && entries.iter().all(|m| {
            m["is_remote"].as_bool() == Some(false) || m["device_id"].as_str() == Some("local")
        })
    {
        "On this Mac".into()
    } else {
        "Local server (check model host)".into()
    };
    DetectedLocalAi {
        id: "lmstudio".into(),
        kind: "local_http".into(),
        provider: "compatible".into(),
        name: "LM Studio".into(),
        found: true,
        ready,
        source_label: endpoint.clone(),
        version: String::new(),
        account_label,
        privacy_label,
        default_model: models.first().cloned(),
        models,
        endpoint: Some(endpoint),
        status_message: if ready {
            String::new()
        } else {
            "LM Studio server is running, but no model is loaded. Load a model in LM Studio and click Rescan.".into()
        },
    }
}

pub(super) fn probe_claude_binary(cli: Option<&Path>) -> DetectedLocalAi {
    let Some(cli) = cli else {
        return DetectedLocalAi {
            id: "cli_claude".into(),
            kind: "local_cli".into(),
            provider: "cli_claude".into(),
            name: "Claude Code".into(),
            found: false,
            ready: false,
            source_label: String::new(),
            version: String::new(),
            account_label: String::new(),
            privacy_label: "Transcript sent via Claude Code".into(),
            models: claude_cli_models(),
            default_model: Some(DEFAULT_CLAUDE_CLI_MODEL.into()),
            endpoint: None,
            status_message: "Not installed on this Mac.".into(),
        };
    };
    let source_label = source_tag(cli);
    let version = run_probe(cli, &["--version"], &[])
        .map(|(_, out, err)| clean_version(&format!("{out} {err}")))
        .unwrap_or_default();
    let (ready, account_label, status_message) = match run_probe(
        cli,
        &["auth", "status", "--json"],
        &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"],
    ) {
        Some((ok, out, _)) => {
            if let Ok(doc) = serde_json::from_str::<Value>(out.trim()) {
                let logged = doc["loggedIn"].as_bool().unwrap_or(false);
                if logged {
                    let email = doc["email"].as_str().unwrap_or_default().trim();
                    let sub = doc["subscriptionType"]
                        .as_str()
                        .or_else(|| doc["authMethod"].as_str())
                        .unwrap_or_default()
                        .trim();
                    let label = match (email.is_empty(), sub.is_empty()) {
                        (false, false) => format!("{email} · {sub}"),
                        (false, true) => email.to_string(),
                        (true, false) => format!("Signed in ({sub})"),
                        (true, true) => "Signed in".to_string(),
                    };
                    (true, label, String::new())
                } else {
                    (
                        false,
                        "Not signed in".into(),
                        "Run `claude auth login` in Terminal, then click Rescan.".into(),
                    )
                }
            } else if ok && out.to_lowercase().contains("logged in") {
                (true, "Signed in".into(), String::new())
            } else {
                (
                    false,
                    "Not signed in".into(),
                    "Run `claude auth login` in Terminal, then click Rescan.".into(),
                )
            }
        }
        None => (
            false,
            "Status unavailable".into(),
            "Couldn’t check Claude Code login status. Run `claude auth status` in Terminal.".into(),
        ),
    };
    DetectedLocalAi {
        id: "cli_claude".into(),
        kind: "local_cli".into(),
        provider: "cli_claude".into(),
        name: "Claude Code".into(),
        found: true,
        ready,
        source_label,
        version,
        account_label,
        privacy_label: "Transcript sent via Claude Code".into(),
        models: claude_cli_models(),
        default_model: Some(DEFAULT_CLAUDE_CLI_MODEL.into()),
        endpoint: None,
        status_message,
    }
}

pub(super) fn probe_codex_binary(cli: Option<&Path>) -> DetectedLocalAi {
    let Some(cli) = cli else {
        return DetectedLocalAi {
            id: "cli_codex".into(),
            kind: "local_cli".into(),
            provider: "cli_codex".into(),
            name: "Codex".into(),
            found: false,
            ready: false,
            source_label: String::new(),
            version: String::new(),
            account_label: String::new(),
            privacy_label: "Transcript sent via Codex".into(),
            models: codex_cli_models(),
            default_model: Some(DEFAULT_CODEX_MODEL.into()),
            endpoint: None,
            status_message: "Not installed on this Mac.".into(),
        };
    };
    let source_label = source_tag(cli);
    let version = run_probe(cli, &["--version"], &[])
        .map(|(_, out, err)| clean_version(&format!("{out} {err}")))
        .unwrap_or_default();
    let (ready, account_label, status_message) =
        match run_probe(cli, &["login", "status"], &["OPENAI_API_KEY"]) {
            Some((ok, out, err)) => {
                let combined = format!("{out}\n{err}");
                let lower = combined.to_lowercase();
                let logged = ok
                    && (lower.contains("logged in") || lower.contains("chatgpt"))
                    && !lower.contains("not logged in");
                if logged {
                    let label = if lower.contains("chatgpt") {
                        "ChatGPT subscription".into()
                    } else {
                        "Signed in".into()
                    };
                    (true, label, String::new())
                } else {
                    (
                        false,
                        "Not signed in".into(),
                        "Run `codex login` (or sign into the ChatGPT app), then click Rescan."
                            .into(),
                    )
                }
            }
            None => (
                false,
                "Status unavailable".into(),
                "Couldn’t check Codex login status. Run `codex login status` in Terminal.".into(),
            ),
        };
    DetectedLocalAi {
        id: "cli_codex".into(),
        kind: "local_cli".into(),
        provider: "cli_codex".into(),
        name: "Codex".into(),
        found: true,
        ready,
        source_label,
        version,
        account_label,
        privacy_label: "Transcript sent via Codex".into(),
        models: codex_cli_models(),
        default_model: Some(DEFAULT_CODEX_MODEL.into()),
        endpoint: None,
        status_message,
    }
}

pub(super) fn probe_antigravity_binary(cli: Option<&Path>) -> DetectedLocalAi {
    let Some(cli) = cli else {
        return DetectedLocalAi {
            id: "cli_antigravity".into(),
            kind: "local_cli".into(),
            provider: "cli_antigravity".into(),
            name: "Antigravity".into(),
            found: false,
            ready: false,
            source_label: String::new(),
            version: String::new(),
            account_label: String::new(),
            privacy_label: "Transcript sent via Antigravity".into(),
            models: antigravity_cli_models(),
            default_model: Some(DEFAULT_ANTIGRAVITY_MODEL.into()),
            endpoint: None,
            status_message: "Not installed on this Mac.".into(),
        };
    };
    let source_label = source_tag(cli);
    let version = run_probe(cli, &["--version"], &[])
        .map(|(_, out, err)| clean_version(&format!("{out} {err}")))
        .unwrap_or_default();
    let (ready, models, account_label, status_message) =
        match run_probe(cli, &["models"], &["GEMINI_API_KEY", "GOOGLE_API_KEY"]) {
            Some((ok, out, err)) => {
                let combined = format!("{out}\n{err}");
                let lower = combined.to_lowercase();
                let auth_missing = lower.contains("not logged in")
                    || lower.contains("authentication required")
                    || lower.contains("sign in")
                    || lower.contains("login required");
                let mut raw_ids = Vec::new();
                for line in out.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty()
                        || trimmed.to_lowercase().starts_with("fetching ")
                        || trimmed.starts_with("Usage")
                    {
                        continue;
                    }
                    if let Some(id) = trimmed.split_whitespace().next()
                        && id
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                        && id.contains('-')
                    {
                        raw_ids.push(id.to_owned());
                    }
                }
                if ok && !auth_missing && !raw_ids.is_empty() {
                    let flagship = filter_flagship_antigravity_models(&raw_ids);
                    (true, flagship, "Signed in".into(), String::new())
                } else {
                    (
                        false,
                        antigravity_cli_models(),
                        "Not signed in".into(),
                        "Run `agy` in Terminal to sign in, then click Rescan.".into(),
                    )
                }
            }
            None => (
                false,
                antigravity_cli_models(),
                "Status unavailable".into(),
                "Couldn’t check Antigravity status. Run `agy models` in Terminal.".into(),
            ),
        };
    let default_model = models
        .first()
        .cloned()
        .or_else(|| Some(DEFAULT_ANTIGRAVITY_MODEL.into()));
    DetectedLocalAi {
        id: "cli_antigravity".into(),
        kind: "local_cli".into(),
        provider: "cli_antigravity".into(),
        name: "Antigravity".into(),
        found: true,
        ready,
        source_label,
        version,
        account_label,
        privacy_label: "Transcript sent via Antigravity".into(),
        models,
        default_model,
        endpoint: None,
        status_message,
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn discover_local_ai() -> Vec<DetectedLocalAi> {
    let paths = AgentPaths::current().ok();
    let claude_bin = paths.as_ref().and_then(|p| p.cli("claude"));
    let codex_bin = paths.as_ref().and_then(|p| p.cli("codex"));
    let agy_bin = paths.as_ref().and_then(|p| p.cli("antigravity"));

    std::thread::scope(|s| {
        let t_claude = s.spawn(|| probe_claude_binary(claude_bin.as_deref()));
        let t_codex = s.spawn(|| probe_codex_binary(codex_bin.as_deref()));
        let t_agy = s.spawn(|| probe_antigravity_binary(agy_bin.as_deref()));
        let t_ollama = s.spawn(|| probe_ollama(OLLAMA_DEFAULT_BASE));
        let t_lms = s.spawn(|| probe_lmstudio(LMSTUDIO_DEFAULT_BASE));
        vec![
            t_claude
                .join()
                .unwrap_or_else(|_| probe_claude_binary(None)),
            t_codex.join().unwrap_or_else(|_| probe_codex_binary(None)),
            t_agy
                .join()
                .unwrap_or_else(|_| probe_antigravity_binary(None)),
            t_ollama
                .join()
                .unwrap_or_else(|_| probe_ollama("http://127.0.0.1:0")),
            t_lms
                .join()
                .unwrap_or_else(|_| probe_lmstudio("http://127.0.0.1:0")),
        ]
    })
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn check_local_cli_provider(provider: String) -> Result<SetupConnection> {
    let paths = AgentPaths::current()?;
    let info = match provider.as_str() {
        "cli_claude" => probe_claude_binary(paths.cli("claude").as_deref()),
        "cli_codex" => probe_codex_binary(paths.cli("codex").as_deref()),
        "cli_antigravity" => probe_antigravity_binary(paths.cli("antigravity").as_deref()),
        _ => return Err(invalid("provider")),
    };
    let status = if !info.found {
        "notInstalled"
    } else if info.ready {
        "connected"
    } else {
        "notSignedIn"
    };
    Ok(SetupConnection {
        status: status.into(),
        selected: info.default_model,
        models: info.models,
        has_key: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::fs;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    #[cfg(unix)]
    use uuid::Uuid;

    #[test]
    fn probes_mock_ollama_and_lmstudio_loopback_servers() {
        let ollama = TcpListener::bind("127.0.0.1:0").unwrap();
        let ollama_addr = ollama.local_addr().unwrap();
        let t1 = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = ollama.accept().unwrap();
                let mut buf = [0u8; 512];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("/api/version") {
                    r#"{"version":"0.6.4"}"#
                } else {
                    r#"{"models":[{"name":"qwen2.5:14b","size":1024,"details":{"format":"gguf"}},{"name":"nomic-embed-text"}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                s.write_all(resp.as_bytes()).unwrap();
            }
        });
        let found = probe_ollama(&format!("http://{ollama_addr}"));
        t1.join().unwrap();
        assert!(found.found && found.ready);
        assert_eq!(found.models, vec!["qwen2.5:14b"]);
        assert_eq!(found.version, "v0.6.4");
        assert_eq!(found.privacy_label, "On this Mac");

        let lms = TcpListener::bind("127.0.0.1:0").unwrap();
        let lms_addr = lms.local_addr().unwrap();
        let t2 = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = lms.accept().unwrap();
                let mut buf = [0u8; 512];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("/api/v0/models") {
                    let body = r#"{"data":[{"id":"llama-3.3-8b","state":"loaded"},{"id":"text-embedding-ada"}]}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into()
                };
                s.write_all(resp.as_bytes()).unwrap();
                if req.contains("/api/v0/models") {
                    break;
                }
            }
        });
        let found_lms = probe_lmstudio(&format!("http://{lms_addr}"));
        t2.join().unwrap();
        assert!(found_lms.found && found_lms.ready);
        assert_eq!(found_lms.models, vec!["llama-3.3-8b"]);
        assert_eq!(found_lms.privacy_label, "Local server (check model host)");
    }

    #[test]
    fn distinguishes_remote_https_ollama_cloud_and_lm_link_provenance() {
        assert_eq!(
            ai_provider_privacy_label(
                "compatible".into(),
                Some("https://model.example/v1".into()),
                Some("fixture".into()),
            ),
            "Remote server"
        );
        assert_eq!(
            ai_provider_privacy_label(
                "compatible".into(),
                Some("http://127.0.0.1:11434/v1".into()),
                Some("deepseek-v3.1:671b-cloud".into()),
            ),
            "Remote via local server"
        );
        assert_eq!(
            ai_provider_privacy_label(
                "compatible".into(),
                Some("http://127.0.0.1:11434/v1".into()),
                Some("qwen3:14b".into()),
            ),
            "Local server (check model host)"
        );
        assert_eq!(
            ai_provider_privacy_label("cli_claude".into(), None, Some("sonnet".into())),
            "Transcript sent via Claude Code"
        );
        assert_eq!(
            ai_provider_privacy_label("cli_codex".into(), None, Some("default".into())),
            "Transcript sent via Codex"
        );

        let cloud_ollama = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = cloud_ollama.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = cloud_ollama.accept().unwrap();
                let mut buf = [0u8; 512];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("/api/version") {
                    r#"{"version":"0.12.0"}"#
                } else {
                    r#"{"models":[{"name":"gpt-oss:120b-cloud","remote_model":"gpt-oss:120b","remote_host":"https://ollama.com:443"}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                s.write_all(resp.as_bytes()).unwrap();
            }
        });
        let found = probe_ollama(&format!("http://{addr}"));
        t.join().unwrap();
        assert_eq!(found.privacy_label, "Ollama Cloud (remote)");

        let lmlink = TcpListener::bind("127.0.0.1:0").unwrap();
        let laddr = lmlink.local_addr().unwrap();
        let t2 = std::thread::spawn(move || {
            let (mut s, _) = lmlink.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf);
            let body =
                r#"{"data":[{"id":"qwen2.5-32b","instance_reference":"lm-link/desktop-gpu"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            s.write_all(resp.as_bytes()).unwrap();
        });
        let found_link = probe_lmstudio(&format!("http://{laddr}"));
        t2.join().unwrap();
        assert_eq!(found_link.privacy_label, "Remote via LM Link");
    }

    #[cfg(unix)]
    #[test]
    fn probes_mock_claude_and_codex_cli_status_without_token_reads() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(Uuid::now_v7().to_string());
        fs::create_dir(&dir).unwrap();

        let claude = dir.join("claude");
        fs::write(
            &claude,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.119 (Claude Code)'; exit 0; fi\nif [ \"$1\" = \"auth\" ]; then echo '{\"loggedIn\":true,\"email\":\"creator@example.com\",\"subscriptionType\":\"max\"}'; exit 0; fi\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();

        let codex = dir.join("codex");
        fs::write(
            &codex,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'codex-cli 0.171.0-alpha.13'; exit 0; fi\nif [ \"$1\" = \"login\" ]; then echo 'Logged in using ChatGPT'; exit 0; fi\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();

        let agy = dir.join("agy");
        fs::write(
            &agy,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '1.5.18'; exit 0; fi\nif [ \"$1\" = \"models\" ]; then printf 'Fetching available models...\\ngemini-4-neon-low\\tLow\\ngemini-4-neon-high\\tGemini 4 Neon (High)\\ngemini-4-neon-xhigh\\tGemini 4 Neon (XHigh)\\nclaude-opus-5-5-high\\tOpus High\\n'; exit 0; fi\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&agy, fs::Permissions::from_mode(0o700)).unwrap();

        let c_info = probe_claude_binary(Some(&claude));
        assert!(c_info.found && c_info.ready);
        assert_eq!(c_info.version, "v2.1.119");
        assert_eq!(c_info.account_label, "creator@example.com · max");
        assert_eq!(c_info.default_model.as_deref(), Some("opus"));

        let x_info = probe_codex_binary(Some(&codex));
        assert!(x_info.found && x_info.ready);
        assert_eq!(x_info.version, "v0.171.0-alpha.13");
        assert_eq!(x_info.account_label, "ChatGPT subscription");
        assert_eq!(x_info.default_model.as_deref(), Some("gpt-6.2-astra"));

        let a_info = probe_antigravity_binary(Some(&agy));
        assert!(a_info.found && a_info.ready);
        assert_eq!(a_info.version, "v1.5.18");
        assert_eq!(a_info.default_model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(
            a_info.models,
            vec![
                "gemini-4-neon-high",
                "gemini-4-neon-xhigh",
                "claude-opus-5-5-high"
            ]
        );
        assert_eq!(
            ai_provider_privacy_label(
                "cli_antigravity".into(),
                None,
                Some("gemini-4-neon-high".into())
            ),
            "Transcript sent via Antigravity"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

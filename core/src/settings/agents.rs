use super::*;
use std::{
    env,
    ffi::OsStr,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use toml_edit::{DocumentMut, Item, Table, value};
const SKILL: &str = include_str!("../../skills/ugli/SKILL.md");
pub(crate) const BUNDLED_SKILLS: &[(&str, &str)] = &[
    ("ugli", SKILL),
    (
        "ugli-clean",
        include_str!("../../skills/ugli-clean/SKILL.md"),
    ),
    (
        "ugli-polish",
        include_str!("../../skills/ugli-polish/SKILL.md"),
    ),
    (
        "ugli-shorts",
        include_str!("../../skills/ugli-shorts/SKILL.md"),
    ),
    (
        "ugli-templates",
        include_str!("../../skills/ugli-templates/SKILL.md"),
    ),
    (
        "ugli-video",
        include_str!("../../skills/ugli-video/SKILL.md"),
    ),
    (
        "ugli-composite",
        include_str!("../../skills/ugli-composite/SKILL.md"),
    ),
];

/// Progressive-disclosure companion files synced alongside `BUNDLED_SKILLS` (`GFX-11`).
pub(crate) const BUNDLED_SKILL_COMPANION_FILES: &[(&str, &str, &str)] = &[
    (
        "ugli-video",
        "NOTICE.md",
        include_str!("../../skills/ugli-video/NOTICE.md"),
    ),
    (
        "ugli-video",
        "references/editing-workflow.md",
        include_str!("../../skills/ugli-video/references/editing-workflow.md"),
    ),
    (
        "ugli-video",
        "references/creative-direction.md",
        include_str!("../../skills/ugli-video/references/creative-direction.md"),
    ),
    (
        "ugli-video",
        "references/graphics-selection.md",
        include_str!("../../skills/ugli-video/references/graphics-selection.md"),
    ),
    (
        "ugli-video",
        "references/captions.md",
        include_str!("../../skills/ugli-video/references/captions.md"),
    ),
    (
        "ugli-video",
        "references/audio-and-sfx.md",
        include_str!("../../skills/ugli-video/references/audio-and-sfx.md"),
    ),
    (
        "ugli-video",
        "references/visual-effects.md",
        include_str!("../../skills/ugli-video/references/visual-effects.md"),
    ),
    (
        "ugli-video",
        "references/hyperframes.md",
        include_str!("../../skills/ugli-video/references/hyperframes.md"),
    ),
    (
        "ugli-video",
        "references/remotion.md",
        include_str!("../../skills/ugli-video/references/remotion.md"),
    ),
    (
        "ugli-video",
        "references/manim.md",
        include_str!("../../skills/ugli-video/references/manim.md"),
    ),
    (
        "ugli-video",
        "references/rendering.md",
        include_str!("../../skills/ugli-video/references/rendering.md"),
    ),
    (
        "ugli-video",
        "references/quality-verification.md",
        include_str!("../../skills/ugli-video/references/quality-verification.md"),
    ),
];

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActiveProjectHint {
    pub path: String,
    pub title: String,
    pub updated_at: String,
}

static ACTIVE_PROJECT_FILE_OVERRIDE: std::sync::Mutex<Option<PathBuf>> =
    std::sync::Mutex::new(None);

/// Override the active-project hint file path (used by tests to stay isolated from user state).
pub fn set_active_project_hint_file_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = ACTIVE_PROJECT_FILE_OVERRIDE.lock() {
        *guard = path;
    }
}

pub(crate) fn active_project_hint_file() -> Option<PathBuf> {
    if let Ok(guard) = ACTIVE_PROJECT_FILE_OVERRIDE.lock()
        && let Some(explicit) = guard.as_ref()
    {
        return Some(explicit.clone());
    }
    if let Some(explicit) = env::var_os("UGLI_ACTIVE_PROJECT_FILE") {
        let p = PathBuf::from(explicit);
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = env::home_dir()?;
        Some(home.join("Library/Application Support/Ugli/active_project.json"))
    }
    #[cfg(target_os = "windows")]
    {
        let base =
            dirs::data_dir().or_else(|| env::home_dir().map(|h| h.join("AppData/Roaming")))?;
        Some(base.join("Ugli/active_project.json"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let home = env::home_dir()?;
        Some(home.join(".config/ugli/active_project.json"))
    }
}

/// Record or clear the currently open Ugli project so `ugli-mcp` (`get_active_project` and MCP
/// Prompts) automatically targets the project open in the Studio window.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn set_active_project_hint(path: Option<String>, title: Option<String>) {
    let Some(file) = active_project_hint_file() else {
        return;
    };
    let clean_path = path.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let Some(project_path) = clean_path else {
        let _ = fs::remove_file(&file);
        return;
    };
    let fallback_title = Path::new(&project_path)
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("Ugli Project")
        .to_string();
    let hint = ActiveProjectHint {
        path: project_path,
        title: title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_title),
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    if let (Some(parent), Some(name), Ok(bytes)) = (
        file.parent(),
        file.file_name().and_then(OsStr::to_str),
        serde_json::to_vec_pretty(&hint),
    ) && fs::create_dir_all(parent).is_ok()
    {
        let _ = atomic(parent, name, &bytes);
    }
}

/// Read the active project hint written by the running Ugli app, if the package still exists.
pub fn read_active_project_hint() -> Option<ActiveProjectHint> {
    let file = active_project_hint_file()?;
    let bytes = fs::read(file).ok()?;
    let hint: ActiveProjectHint = serde_json::from_slice(&bytes).ok()?;
    let p = Path::new(&hint.path);
    if p.is_absolute()
        && p.exists()
        && p.extension()
            .is_some_and(|e| e == "ugli" || e == "roughcut")
    {
        Some(hint)
    } else {
        None
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedEditorElement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedEditorRange {
    pub edited_start_ms: f64,
    pub edited_end_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_start_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_end_ms: Option<f64>,
}

/// Lightweight live Studio playhead & selection snapshot published for natural-language MCP edits.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorContextSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_version_id: Option<String>,
    #[serde(default)]
    pub playhead_edited_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playhead_source_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_source_id: Option<String>,
    #[serde(default)]
    pub selected_element: SelectedEditorElement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_range: Option<SelectedEditorRange>,
    #[serde(default)]
    pub updated_at: String,
}

static EDITOR_CONTEXT_FILE_OVERRIDE: std::sync::Mutex<Option<PathBuf>> =
    std::sync::Mutex::new(None);

/// Override the live editor-context file path (used by tests to stay isolated from user state).
pub fn set_editor_context_file_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = EDITOR_CONTEXT_FILE_OVERRIDE.lock() {
        *guard = path;
    }
}

pub(crate) fn editor_context_file() -> Option<PathBuf> {
    if let Ok(guard) = EDITOR_CONTEXT_FILE_OVERRIDE.lock()
        && let Some(explicit) = guard.as_ref()
    {
        return Some(explicit.clone());
    }
    if let Some(explicit) = env::var_os("UGLI_EDITOR_CONTEXT_FILE") {
        let p = PathBuf::from(explicit);
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = env::home_dir()?;
        Some(home.join("Library/Application Support/Ugli/editor_context.json"))
    }
    #[cfg(target_os = "windows")]
    {
        let base =
            dirs::data_dir().or_else(|| env::home_dir().map(|h| h.join("AppData/Roaming")))?;
        Some(base.join("Ugli/editor_context.json"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let home = env::home_dir()?;
        Some(home.join(".config/ugli/editor_context.json"))
    }
}

/// Publish or clear live Studio playhead & selection state so `get_editor_context` in `ugli-mcp`
/// can resolve natural-language feedback ("fix this graphic", "make the music quieter here").
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn set_editor_context(context_json: Option<String>) {
    let Some(file) = editor_context_file() else {
        return;
    };
    let Some(raw) = context_json
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        let _ = fs::remove_file(&file);
        return;
    };
    let Ok(mut snap) = serde_json::from_str::<EditorContextSnapshot>(&raw) else {
        return;
    };
    if snap.updated_at.trim().is_empty() {
        snap.updated_at = chrono::Utc::now().to_rfc3339();
    }
    if let (Some(parent), Some(name), Ok(bytes)) = (
        file.parent(),
        file.file_name().and_then(OsStr::to_str),
        serde_json::to_vec_pretty(&snap),
    ) && fs::create_dir_all(parent).is_ok()
    {
        let _ = atomic(parent, name, &bytes);
    }
}

/// Read the latest live Studio playhead & selection snapshot if available.
pub fn read_editor_context() -> Option<EditorContextSnapshot> {
    let file = editor_context_file()?;
    let bytes = fs::read(file).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn canonical_path_for_match(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Read live Studio editor context ONLY if it belongs to `project_path` (canonicalized comparison).
/// Prevents leaking playhead/selection state from a different open project in Studio.
pub fn read_editor_context_for_project(
    project_path: Option<&Path>,
) -> Option<EditorContextSnapshot> {
    let snap = read_editor_context()?;
    match (snap.project_path.as_deref(), project_path) {
        (Some(snap_path), Some(target_path)) => {
            if canonical_path_for_match(Path::new(snap_path))
                == canonical_path_for_match(target_path)
            {
                Some(snap)
            } else {
                None
            }
        }
        (None, None) => Some(snap),
        _ => None,
    }
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SetupAgent {
    pub id: String,
    pub found: bool,
    pub registered: bool,
    pub message: String,
}
pub(super) struct AgentPaths {
    pub(super) home: PathBuf,
    codex: PathBuf,
    claude: PathBuf,
    antigravity: PathBuf,
    antigravity_apps: Vec<PathBuf>,
    pub(super) search: Vec<PathBuf>,
}
impl AgentPaths {
    pub(super) fn current() -> Result<Self> {
        let home = env::home_dir().ok_or(SettingsError::Storage)?;
        let search = env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>();
        #[cfg(target_os = "macos")]
        let search = search
            .into_iter()
            .chain([
                home.join(".local/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
                PathBuf::from(
                    "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS",
                ),
            ])
            .collect();
        #[cfg(target_os = "macos")]
        let antigravity_apps = vec![
            PathBuf::from("/Applications/Antigravity.app"),
            home.join("Applications/Antigravity.app"),
        ];
        #[cfg(not(target_os = "macos"))]
        let antigravity_apps = Vec::new();
        Ok(Self {
            codex: env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex")),
            claude: env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".claude")),
            antigravity: home.join(".gemini/config"),
            antigravity_apps,
            home,
            search,
        })
    }
    fn skills_root(&self, id: &str) -> PathBuf {
        match id {
            "codex" => self.home.join(".agents/skills"),
            "antigravity" => self.antigravity.join("skills"),
            _ => self.claude.join("skills"),
        }
    }
    fn skill_named(&self, id: &str, name: &str) -> PathBuf {
        self.skills_root(id).join(name).join("SKILL.md")
    }
    fn skill_companion(&self, id: &str, skill_name: &str, rel_path: &str) -> PathBuf {
        let mut p = self.skills_root(id).join(skill_name);
        for seg in rel_path.split('/') {
            p.push(seg);
        }
        p
    }
    fn config(&self, id: &str) -> PathBuf {
        match id {
            "codex" => self.codex.join("config.toml"),
            "antigravity" => self.antigravity.join("mcp_config.json"),
            _ => self.claude.with_extension("json"),
        }
    }
    pub(super) fn cli(&self, id: &str) -> Option<PathBuf> {
        let name = match id {
            "codex" => "codex",
            "antigravity" => "agy",
            _ => "claude",
        };
        self.search
            .iter()
            .map(|dir| dir.join(format!("{name}{}", env::consts::EXE_SUFFIX)))
            .find(|p| executable(p))
    }
    fn found(&self, id: &str) -> bool {
        match id {
            "antigravity" => {
                self.cli("antigravity").is_some()
                    || self.antigravity_apps.iter().any(|p| p.exists())
                    || self.antigravity.is_dir()
                    || self.home.join(".gemini/antigravity").is_dir()
            }
            _ => self.cli(id).is_some(),
        }
    }
}
pub(super) fn executable(p: &Path) -> bool {
    let Ok(meta) = p.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}
fn read_optional(p: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(p) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn write_owned(p: &Path, bytes: &[u8]) -> Result<()> {
    let parent = p.parent().ok_or(SettingsError::Storage)?;
    let name = p
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or(SettingsError::Storage)?;
    let old = read_optional(p)?;
    if old.as_deref() == Some(bytes) {
        return Ok(());
    }
    fs::create_dir_all(parent)?;
    if let Some(previous) = old {
        atomic(parent, &format!("{name}.ugli-bak"), &previous)?;
    }
    atomic(parent, name, bytes)
}
fn codex_doc(config: &Path) -> Result<DocumentMut> {
    String::from_utf8(read_optional(config)?.unwrap_or_default())
        .map_err(|_| invalid("Codex configuration"))?
        .parse()
        .map_err(|_| invalid("Codex configuration"))
}
fn registered(paths: &AgentPaths, id: &str, server: &str) -> Result<bool> {
    for (name, content) in BUNDLED_SKILLS {
        if read_optional(&paths.skill_named(id, name))?.as_deref() != Some(content.as_bytes()) {
            return Ok(false);
        }
    }
    for (skill_name, rel_path, content) in BUNDLED_SKILL_COMPANION_FILES {
        if read_optional(&paths.skill_companion(id, skill_name, rel_path))?.as_deref()
            != Some(content.as_bytes())
        {
            return Ok(false);
        }
    }
    let cfg = paths.config(id);
    if id == "codex" {
        let doc = codex_doc(&cfg)?;
        return Ok(doc
            .get("mcp_servers")
            .and_then(|v| v.get("ugli"))
            .and_then(|v| v.get("command"))
            .and_then(Item::as_str)
            == Some(server));
    }
    let Some(bytes) = read_optional(&cfg)? else {
        return Ok(false);
    };
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(false);
    }
    let label = if id == "antigravity" {
        "Antigravity configuration"
    } else {
        "Claude configuration"
    };
    let doc: Value = serde_json::from_slice(&bytes).map_err(|_| invalid(label))?;
    Ok(doc
        .pointer("/mcpServers/ugli/command")
        .and_then(Value::as_str)
        == Some(server))
}
fn cli_ok(cli: &Path, args: &[&str]) -> Result<()> {
    let mut child = Command::new(cli)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(SettingsError::Storage)
            };
        }
        if start.elapsed() > Duration::from_secs(12) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SettingsError::Storage);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}
fn install(paths: &AgentPaths, id: &str, cli: Option<&Path>, server: &str) -> Result<()> {
    if registered(paths, id, server)? {
        return Ok(());
    }
    let cfg = paths.config(id);
    if id == "codex" {
        let mut doc = codex_doc(&cfg)?;
        if doc.get("mcp_servers").is_none() {
            doc["mcp_servers"] = Item::Table(Table::new());
        }
        let servers = doc
            .get_mut("mcp_servers")
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| invalid("Codex configuration"))?;
        let mut ours = Table::new();
        ours["command"] = value(server);
        let mut arr = toml_edit::Array::new();
        arr.push("--profile");
        arr.push("compact");
        ours["args"] = Item::Value(toml_edit::Value::Array(arr));
        servers.insert("ugli", Item::Table(ours));
        write_owned(&cfg, doc.to_string().as_bytes())?;
    } else if id == "antigravity" {
        let mut root: Value = match read_optional(&cfg)? {
            Some(bytes) if !bytes.iter().all(|b| b.is_ascii_whitespace()) => {
                serde_json::from_slice(&bytes).map_err(|_| invalid("Antigravity configuration"))?
            }
            _ => json!({}),
        };
        let obj = root
            .as_object_mut()
            .ok_or_else(|| invalid("Antigravity configuration"))?;
        let servers = obj.entry("mcpServers").or_insert_with(|| json!({}));
        let servers_map = servers
            .as_object_mut()
            .ok_or_else(|| invalid("Antigravity configuration"))?;
        servers_map.insert(
            "ugli".into(),
            json!({ "command": server, "args": ["--profile", "compact"] }),
        );
        let mut bytes = serde_json::to_vec_pretty(&root).map_err(|_| SettingsError::Storage)?;
        bytes.push(b'\n');
        write_owned(&cfg, &bytes)?;
    } else {
        let cli = cli.ok_or(SettingsError::Storage)?;
        if let Some(bytes) = read_optional(&cfg)? {
            let doc: Value =
                serde_json::from_slice(&bytes).map_err(|_| invalid("Claude configuration"))?;
            let dir = cfg.parent().ok_or(SettingsError::Storage)?;
            let name = cfg
                .file_name()
                .and_then(OsStr::to_str)
                .ok_or(SettingsError::Storage)?;
            atomic(dir, &format!("{name}.ugli-bak"), &bytes)?;
            if let Some(old) = doc.pointer("/mcpServers/ugli")
                && old["command"] != server
            {
                cli_ok(cli, &["mcp", "remove", "--scope", "user", "ugli"])?;
            }
            if doc
                .pointer("/mcpServers/ugli/command")
                .and_then(Value::as_str)
                != Some(server)
                && let Err(error) = cli_ok(
                    cli,
                    &[
                        "mcp",
                        "add",
                        "--scope",
                        "user",
                        "--transport",
                        "stdio",
                        "ugli",
                        "--",
                        server,
                        "--profile",
                        "compact",
                    ],
                )
            {
                if let Some(old) = doc.pointer("/mcpServers/ugli") {
                    let mut current: Value = serde_json::from_slice(&fs::read(&cfg)?)
                        .map_err(|_| invalid("Claude configuration"))?;
                    if current.pointer("/mcpServers/ugli").is_none() {
                        current["mcpServers"]["ugli"] = old.clone();
                        atomic(dir, name, &encoded(&current)?)?;
                    }
                }
                return Err(error);
            }
        } else {
            cli_ok(
                cli,
                &[
                    "mcp",
                    "add",
                    "--scope",
                    "user",
                    "--transport",
                    "stdio",
                    "ugli",
                    "--",
                    server,
                    "--profile",
                    "compact",
                ],
            )?;
        }
    }
    sync_bundled_skills_to_dir(&paths.skills_root(id))?;
    Ok(())
}

/// Atomically syncs all bundled Ugli `SKILL.md` files and progressive-disclosure companion
/// reference/notice files into `skills_dir` across macOS, Windows, and Linux (`GFX-11`).
pub fn sync_bundled_skills_to_dir(skills_dir: &Path) -> Result<()> {
    for (name, content) in BUNDLED_SKILLS {
        let skill_path = skills_dir.join(name).join("SKILL.md");
        if let Some(parent) = skill_path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_owned(&skill_path, content.as_bytes())?;
    }
    for (skill_name, rel_path, content) in BUNDLED_SKILL_COMPANION_FILES {
        let mut target = skills_dir.join(skill_name);
        for seg in rel_path.split('/') {
            target.push(seg);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        write_owned(&target, content.as_bytes())?;
    }
    Ok(())
}
fn inspect(paths: &AgentPaths, server: &str, add: bool) -> Vec<SetupAgent> {
    ["claude", "codex", "antigravity"]
        .into_iter()
        .map(|id| {
            let found = paths.found(id);
            let cli = paths.cli(id);
            let installed = found
                && (!add || install(paths, id, cli.as_deref(), server).is_ok())
                && registered(paths, id, server).unwrap_or(false);
            let message = if add && found && !installed {
                match id {
                    "codex" => format!(
                        "Your Codex config couldn’t be updated. Add a [mcp_servers.ugli] table with command = {} and args = [\"--profile\", \"compact\"] (or \"full\") in config.toml.",
                        json!(server)
                    ),
                    "antigravity" => format!(
                        "Your Antigravity config couldn’t be updated. Add \"ugli\": {{\"command\": {}, \"args\": [\"--profile\", \"compact\"]}} under mcpServers in ~/.gemini/config/mcp_config.json (pass \"full\" for all granular tools).",
                        json!(server)
                    ),
                    _ => format!(
                        "Claude Code couldn’t register the tools. Use claude mcp add --scope user ugli -- {} --profile compact (or --profile full).",
                        json!(server)
                    ),
                }
            } else {
                String::new()
            };
            SetupAgent {
                id: id.into(),
                found,
                registered: installed,
                message,
            }
        })
        .collect()
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn setup_agents(server: String, register: bool) -> Result<Vec<SetupAgent>> {
    if !Path::new(&server).is_absolute() || !executable(Path::new(&server)) {
        return Err(invalid("Ugli tools"));
    }
    Ok(inspect(&AgentPaths::current()?, &server, register))
}

/// Host operating system family for cross-platform MCP host config resolution (`LITE-19`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostOsKind {
    MacOs,
    Windows,
    Linux,
}

impl HostOsKind {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    pub fn as_slug(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }
}

/// Supported external MCP clients for 1-click ecosystem registration (AGT-11, LITE-19).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpClientTarget {
    ClaudeCode,
    ClaudeDesktop,
    Codex,
    Antigravity,
    Cursor,
    OpenCode,
}

impl McpClientTarget {
    pub const ALL: [Self; 6] = [
        Self::ClaudeCode,
        Self::ClaudeDesktop,
        Self::Codex,
        Self::Antigravity,
        Self::Cursor,
        Self::OpenCode,
    ];

    pub fn as_slug(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::ClaudeDesktop => "claude_desktop",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Cursor => "cursor",
            Self::OpenCode => "opencode",
        }
    }

    pub fn from_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "claude_code" | "claudecode" | "claude" => Some(Self::ClaudeCode),
            "claude_desktop" | "claudedesktop" => Some(Self::ClaudeDesktop),
            "codex" => Some(Self::Codex),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "cursor" => Some(Self::Cursor),
            "opencode" | "open_code" => Some(Self::OpenCode),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Cursor => "Cursor",
            Self::OpenCode => "OpenCode",
        }
    }

    pub fn config_path(self, home: &Path) -> PathBuf {
        self.config_path_for_os(home, HostOsKind::current())
    }

    pub fn config_path_for_os(self, home: &Path, os: HostOsKind) -> PathBuf {
        match self {
            Self::ClaudeCode => home.join(".claude.json"),
            Self::ClaudeDesktop => {
                if os == HostOsKind::current()
                    && let Some(explicit) = env::var_os("UGLI_CLAUDE_DESKTOP_CONFIG")
                    && !explicit.is_empty()
                {
                    return PathBuf::from(explicit);
                }
                match os {
                    HostOsKind::MacOs => {
                        home.join("Library/Application Support/Claude/claude_desktop_config.json")
                    }
                    HostOsKind::Windows => {
                        home.join("AppData/Roaming/Claude/claude_desktop_config.json")
                    }
                    HostOsKind::Linux => home.join(".config/Claude/claude_desktop_config.json"),
                }
            }
            Self::Codex => home.join(".codex/config.toml"),
            Self::Antigravity => home.join(".gemini/config/mcp_config.json"),
            Self::Cursor => home.join(".cursor/mcp.json"),
            Self::OpenCode => home.join(".config/opencode/opencode.json"),
        }
    }

    pub fn skills_root(self, home: &Path) -> Option<PathBuf> {
        match self {
            Self::ClaudeCode | Self::ClaudeDesktop => Some(home.join(".claude/skills")),
            Self::Codex | Self::Cursor | Self::OpenCode => Some(home.join(".agents/skills")),
            Self::Antigravity => Some(home.join(".gemini/config/skills")),
        }
    }

    pub fn skill_path(self, home: &Path) -> Option<PathBuf> {
        self.skills_root(home).map(|dir| dir.join("ugli/SKILL.md"))
    }
}

/// Generate a copy-pasteable MCP client configuration snippet for `client`.
pub fn generate_mcp_config_snippet(client: McpClientTarget, binary_path: &Path) -> Value {
    let cmd = binary_path.to_string_lossy().to_string();
    match client {
        McpClientTarget::OpenCode => json!({
            "mcp": {
                "ugli": {
                    "type": "local",
                    "command": [cmd],
                    "enabled": true
                }
            }
        }),
        _ => json!({
            "mcpServers": {
                "ugli": {
                    "command": cmd,
                    "args": []
                }
            }
        }),
    }
}

/// Atomically register Ugli's MCP server + official `SKILL.md` for `client` under `home`.
pub fn register_mcp_client_at(
    client: McpClientTarget,
    home: &Path,
    binary_path: &Path,
) -> Result<PathBuf> {
    let cfg_path = client.config_path(home);
    if let Some(parent) = cfg_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let cmd = binary_path.to_string_lossy().to_string();

    if client == McpClientTarget::Codex {
        let existing = read_optional(&cfg_path)?
            .map(|b| String::from_utf8(b).map_err(|_| SettingsError::Storage))
            .transpose()?
            .unwrap_or_default();
        let mut doc = existing
            .parse::<DocumentMut>()
            .map_err(|_| invalid("codex config.toml"))?;
        if !doc.contains_key("mcp_servers") {
            doc["mcp_servers"] = Item::Table(Table::new());
        }
        let mut tbl = Table::new();
        tbl["command"] = value(cmd);
        doc["mcp_servers"]["ugli"] = Item::Table(tbl);
        write_owned(&cfg_path, doc.to_string().as_bytes())?;
    } else {
        let mut root: Value = match read_optional(&cfg_path)? {
            Some(bytes) if !bytes.iter().all(|b| b.is_ascii_whitespace()) => {
                serde_json::from_slice(&bytes).map_err(|_| invalid("client JSON config"))?
            }
            _ => json!({}),
        };
        let obj = root
            .as_object_mut()
            .ok_or_else(|| invalid("client JSON root"))?;
        if client == McpClientTarget::OpenCode {
            let mcp = obj.entry("mcp").or_insert_with(|| json!({}));
            if let Some(map) = mcp.as_object_mut() {
                map.insert(
                    "ugli".into(),
                    json!({ "type": "local", "command": [cmd], "enabled": true }),
                );
            }
        } else {
            let servers = obj.entry("mcpServers").or_insert_with(|| json!({}));
            if let Some(map) = servers.as_object_mut() {
                map.insert("ugli".into(), json!({ "command": cmd, "args": [] }));
            }
        }
        let bytes = serde_json::to_vec_pretty(&root).map_err(|_| SettingsError::Storage)?;
        write_owned(&cfg_path, &bytes)?;
    }

    if let Some(skills_dir) = client.skills_root(home) {
        sync_bundled_skills_to_dir(&skills_dir)?;
    }
    Ok(cfg_path)
}

pub const LITE_MCP_SERVER_KEY: &str = "ugli-core";

/// Generate a copy-pasteable `--product lite` MCP client configuration snippet for `client`.
pub fn generate_lite_mcp_config_snippet(client: McpClientTarget, binary_path: &Path) -> Value {
    let cmd = binary_path.to_string_lossy().to_string();
    match client {
        McpClientTarget::OpenCode => json!({
            "mcp": {
                (LITE_MCP_SERVER_KEY): {
                    "type": "local",
                    "command": [cmd, "--profile", "composite"],
                    "enabled": true
                }
            }
        }),
        _ => json!({
            "mcpServers": {
                (LITE_MCP_SERVER_KEY): {
                    "command": cmd,
                    "args": ["--profile", "composite"]
                }
            }
        }),
    }
}

/// Checks whether `ugli-lite` (`--product lite`) is registered in `client`'s config for `os`.
pub fn is_lite_mcp_client_registered_at(
    client: McpClientTarget,
    home: &Path,
    os: HostOsKind,
) -> Result<bool> {
    let cfg_path = client.config_path_for_os(home, os);
    let Some(bytes) = read_optional(&cfg_path)? else {
        return Ok(false);
    };
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(false);
    }
    if client == McpClientTarget::Codex {
        let doc = codex_doc(&cfg_path)?;
        return Ok(doc
            .get("mcp_servers")
            .and_then(|v| v.get(LITE_MCP_SERVER_KEY))
            .and_then(|v| v.get("command"))
            .and_then(Item::as_str)
            .is_some_and(|s| !s.trim().is_empty()));
    }
    let doc: Value = serde_json::from_slice(&bytes).map_err(|_| invalid(client.display_name()))?;
    if client == McpClientTarget::OpenCode {
        Ok(doc
            .pointer(&format!("/mcp/{LITE_MCP_SERVER_KEY}/command/0"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty()))
    } else {
        Ok(doc
            .pointer(&format!("/mcpServers/{LITE_MCP_SERVER_KEY}/command"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty()))
    }
}

/// Atomically registers `ugli-lite` (`--product lite`) + bundled `ugli-lite` / `ugli-video` skills
/// for `client` under `home` on `os` (backing up any existing config to `<name>.ugli-bak` and
/// preserving all other MCP servers and settings).
pub fn register_lite_mcp_client_at(
    client: McpClientTarget,
    home: &Path,
    os: HostOsKind,
    binary_path: &Path,
    extra_env: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<PathBuf> {
    let cfg_path = client.config_path_for_os(home, os);
    if let Some(parent) = cfg_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let cmd = binary_path.to_string_lossy().to_string();

    if client == McpClientTarget::Codex {
        let mut doc = codex_doc(&cfg_path)?;
        if doc.get("mcp_servers").is_none() {
            doc["mcp_servers"] = Item::Table(Table::new());
        }
        let servers = doc
            .get_mut("mcp_servers")
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| invalid("codex config.toml"))?;
        let mut tbl = Table::new();
        tbl["command"] = value(cmd);
        let mut arr = toml_edit::Array::new();
        arr.push("--profile");
        arr.push("composite");
        tbl["args"] = Item::Value(toml_edit::Value::Array(arr));
        if let Some(env_map) = extra_env
            && !env_map.is_empty()
        {
            let mut env_tbl = Table::new();
            for (k, v) in env_map {
                env_tbl[k.as_str()] = value(v.as_str());
            }
            tbl["env"] = Item::Table(env_tbl);
        }
        servers.insert(LITE_MCP_SERVER_KEY, Item::Table(tbl));
        write_owned(&cfg_path, doc.to_string().as_bytes())?;
    } else {
        let mut root: Value = match read_optional(&cfg_path)? {
            Some(bytes) if !bytes.iter().all(|b| b.is_ascii_whitespace()) => {
                serde_json::from_slice(&bytes).map_err(|_| invalid(client.display_name()))?
            }
            _ => json!({}),
        };
        let obj = root
            .as_object_mut()
            .ok_or_else(|| invalid(client.display_name()))?;
        if client == McpClientTarget::OpenCode {
            let mcp = obj.entry("mcp").or_insert_with(|| json!({}));
            let map = mcp
                .as_object_mut()
                .ok_or_else(|| invalid("OpenCode mcp table"))?;
            let mut entry = json!({
                "type": "local",
                "command": [cmd, "--profile", "composite"],
                "enabled": true
            });
            if let Some(env_map) = extra_env
                && !env_map.is_empty()
            {
                entry["environment"] = json!(env_map);
            }
            map.insert(LITE_MCP_SERVER_KEY.into(), entry);
        } else {
            let servers = obj.entry("mcpServers").or_insert_with(|| json!({}));
            let map = servers
                .as_object_mut()
                .ok_or_else(|| invalid("mcpServers object"))?;
            let mut entry = json!({
                "command": cmd,
                "args": ["--profile", "composite"]
            });
            if let Some(env_map) = extra_env
                && !env_map.is_empty()
            {
                entry["env"] = json!(env_map);
            }
            map.insert(LITE_MCP_SERVER_KEY.into(), entry);
        }
        let mut bytes = serde_json::to_vec_pretty(&root).map_err(|_| SettingsError::Storage)?;
        bytes.push(b'\n');
        write_owned(&cfg_path, &bytes)?;
    }

    // Install the headless edition in its own namespace alongside other hosts' skills.
    if let Some(skills_dir) = client.skills_root(home) {
        sync_bundled_skills_to_dir(&skills_dir.join("ugli-core"))?;
    }
    Ok(cfg_path)
}

/// Removes the `ugli-lite` entry from `client`'s config under `home` on `os`, preserving all
/// sibling servers and settings.
pub fn unregister_lite_mcp_client_at(
    client: McpClientTarget,
    home: &Path,
    os: HostOsKind,
) -> Result<bool> {
    let cfg_path = client.config_path_for_os(home, os);
    let Some(bytes) = read_optional(&cfg_path)? else {
        return Ok(false);
    };
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(false);
    }
    if client == McpClientTarget::Codex {
        let mut doc = codex_doc(&cfg_path)?;
        let removed = doc
            .get_mut("mcp_servers")
            .and_then(Item::as_table_like_mut)
            .map(|t| t.remove(LITE_MCP_SERVER_KEY).is_some())
            .unwrap_or(false);
        if removed {
            write_owned(&cfg_path, doc.to_string().as_bytes())?;
        }
        return Ok(removed);
    }
    let mut root: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid(client.display_name()))?;
    let key_container = if client == McpClientTarget::OpenCode {
        "mcp"
    } else {
        "mcpServers"
    };
    let removed = root
        .get_mut(key_container)
        .and_then(Value::as_object_mut)
        .map(|m| m.remove(LITE_MCP_SERVER_KEY).is_some())
        .unwrap_or(false);
    if removed {
        let mut out = serde_json::to_vec_pretty(&root).map_err(|_| SettingsError::Storage)?;
        out.push(b'\n');
        write_owned(&cfg_path, &out)?;
    }
    Ok(removed)
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn partial_installation_preserves_config_and_invalid_toml() {
        use std::os::unix::fs::PermissionsExt;
        let home = env::temp_dir().join(Uuid::now_v7().to_string());
        fs::create_dir(&home).unwrap();
        let cli = home.join("codex");
        fs::write(&cli, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let paths = AgentPaths {
            codex: home.join(".codex"),
            claude: home.join(".claude"),
            antigravity: home.join(".gemini/config"),
            antigravity_apps: vec![],
            search: vec![home.clone()],
            home: home.clone(),
        };
        let cfg = paths.config("codex");
        fs::create_dir(cfg.parent().unwrap()).unwrap();
        let old = "# Preserve me\n[mcp_servers.other]\ncommand='other'\n";
        fs::write(&cfg, old).unwrap();
        let rows = inspect(&paths, "/tmp/ugli-mcp", true);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id, "claude");
        assert_eq!(rows[1].id, "codex");
        assert_eq!(rows[2].id, "antigravity");
        assert!(!rows[0].found);
        assert!(rows[1].registered);
        assert!(!rows[2].found);
        assert_eq!(
            fs::read_to_string(cfg.with_file_name("config.toml.ugli-bak")).unwrap(),
            old
        );
        let updated = fs::read_to_string(&cfg).unwrap();
        assert!(updated.contains(old));
        inspect(&paths, "/tmp/ugli-mcp", true);
        assert_eq!(fs::read_to_string(&cfg).unwrap(), updated);
        fs::write(&cfg, "[invalid").unwrap();
        let rows = inspect(&paths, "/tmp/ugli-mcp", true);
        assert!(!rows[1].registered);
        assert!(!rows[1].message.is_empty());
        assert_eq!(fs::read_to_string(&cfg).unwrap(), "[invalid");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn antigravity_registration_handles_empty_json_preserves_servers_and_installs_skill() {
        let home = env::temp_dir().join(Uuid::now_v7().to_string());
        let app_bundle = home.join("Applications/Antigravity.app");
        fs::create_dir_all(&app_bundle).unwrap();
        let paths = AgentPaths {
            codex: home.join(".codex"),
            claude: home.join(".claude"),
            antigravity: home.join(".gemini/config"),
            antigravity_apps: vec![app_bundle],
            search: vec![home.clone()],
            home: home.clone(),
        };
        let cfg = paths.config("antigravity");
        fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        // Fresh Antigravity installs often start with a 0-byte mcp_config.json.
        fs::write(&cfg, "").unwrap();

        let before = inspect(&paths, "/tmp/ugli-mcp", false);
        assert!(before[2].found);
        assert!(!before[2].registered);

        let after = inspect(&paths, "/tmp/ugli-mcp", true);
        assert!(after[2].found);
        assert!(after[2].registered);
        assert!(after[2].message.is_empty());

        let parsed: Value = serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
        assert_eq!(parsed["mcpServers"]["ugli"]["command"], "/tmp/ugli-mcp");
        assert_eq!(
            parsed["mcpServers"]["ugli"]["args"],
            json!(["--profile", "compact"])
        );
        for (name, content) in BUNDLED_SKILLS {
            assert_eq!(
                fs::read_to_string(paths.skill_named("antigravity", name)).unwrap(),
                *content
            );
        }

        // Pre-existing servers are preserved and backed up on server path updates.
        let existing = json!({
            "mcpServers": {
                "other": { "command": "/usr/local/bin/other", "args": ["--flag"] }
            },
            "keepMe": true
        });
        let existing_bytes = serde_json::to_vec_pretty(&existing).unwrap();
        fs::write(&cfg, &existing_bytes).unwrap();
        let updated = inspect(&paths, "/opt/other-host/bin/ugli-mcp", true);
        assert!(updated[2].registered);
        assert_eq!(
            fs::read(cfg.with_file_name("mcp_config.json.ugli-bak")).unwrap(),
            existing_bytes
        );
        let parsed: Value = serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
        assert_eq!(parsed["keepMe"], true);
        assert_eq!(
            parsed["mcpServers"]["other"]["command"],
            "/usr/local/bin/other"
        );
        assert_eq!(
            parsed["mcpServers"]["ugli"]["command"],
            "/opt/other-host/bin/ugli-mcp"
        );

        // Corrupt JSON is preserved untouched and returns an actionable error message.
        fs::write(&cfg, "{bad json").unwrap();
        let failed = inspect(&paths, "/opt/other-host/bin/ugli-mcp", true);
        assert!(failed[2].found);
        assert!(!failed[2].registered);
        assert!(failed[2].message.contains("mcp_config.json"));
        assert_eq!(fs::read_to_string(&cfg).unwrap(), "{bad json");

        fs::remove_dir_all(home).unwrap();
    }
}

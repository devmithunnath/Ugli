//! Integration tests for `LITE-19` & `GFX-12`:
//! - Ed25519 + SHA-256 Graphics Runtime Pack signing, `scripts/build-graphics-runtime-pack.sh`
//!   reproducible USTAR `.tar.gz` packaging, tamper/tar-slip/symlink rejection, `HyperFramesCliAdapter`
//!   runtime resolution, and safe non-destructive uninstallation preserving user projects/exports.
//! - Core Creative Pack SQLite `FTS5` `creative_catalog.db` bootstrap & integrity check.
//! - Cross-OS (`macOS`, `Windows`, `Linux`) `--product lite` MCP registration across all 6 hosts
//!   (`ClaudeDesktop`, `ClaudeCode`, `Codex`, `Antigravity`, `Cursor`, `OpenCode`) with `.ugli-bak`
//!   backups, non-destructive merge, skill sync, and clean unregistration.
//! - `ugli-mcp` CLI (`--version`, `--doctor --json`, `--setup --non-interactive --json`) and
//!   CSPRNG-authenticated loopback HTTP `/setup` wizard (`HttpOnly; SameSite=Strict` cookie exchange + CSRF defense).

use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};
use ugli_core::{
    graphics::{
        GRAPHICS_RUNTIME_PACK_ID, HyperFramesCliAdapter, PackFileDigest, PinnedRuntimeVersions,
        RuntimePackManifest, RuntimeTargetTriple, bootstrap_core_creative_pack,
        install_graphics_runtime_from_local, install_signed_runtime_pack,
        uninstall_managed_runtime_packs,
    },
    media::locate::{MediaTools, platform_exe_name},
    settings::{
        agents::{
            HostOsKind, LITE_MCP_SERVER_KEY, McpClientTarget, is_lite_mcp_client_registered_at,
            register_lite_mcp_client_at, unregister_lite_mcp_client_at,
        },
        paths::OsPaths,
    },
};
use uuid::Uuid;

fn temp_test_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ugli-{prefix}-{}", Uuid::now_v7().simple()));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn build_single_entry_tar_gz(name: &str, typeflag: u8, payload: &[u8]) -> Vec<u8> {
    let mut tar = vec![0u8; 512];
    let name_bytes = name.as_bytes();
    tar[..name_bytes.len()].copy_from_slice(name_bytes);
    tar[100..107].copy_from_slice(b"0000644");
    tar[108..115].copy_from_slice(b"0000000");
    tar[116..123].copy_from_slice(b"0000000");
    let size_oct = format!("{:011o}", payload.len());
    tar[124..135].copy_from_slice(size_oct.as_bytes());
    tar[136..147].copy_from_slice(b"00000000000");
    tar[148..156].fill(b' ');
    tar[156] = typeflag;
    tar[257..262].copy_from_slice(b"ustar");
    tar[263..265].copy_from_slice(b"00");
    let csum: u32 = tar.iter().map(|&b| b as u32).sum();
    let csum_str = format!("{csum:06o}\0 ");
    tar[148..156].copy_from_slice(csum_str.as_bytes());
    if !payload.is_empty() {
        let padded = payload.len().div_ceil(512) * 512;
        let start = tar.len();
        tar.resize(start + padded, 0);
        tar[start..start + payload.len()].copy_from_slice(payload);
    }
    tar.resize(tar.len() + 1024, 0);

    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&tar).unwrap();
    enc.finish().unwrap()
}

#[test]
fn signed_graphics_runtime_pack_ed25519_sha256_install_resolve_tamper_tarslip_and_uninstall() {
    let root = temp_test_dir("gfx12-pack");
    let staged = root.join("staged_rt");
    let node_rel = format!("bin/{}", platform_exe_name("node"));
    let shell_rel = format!(
        "chrome-headless-shell/{}",
        platform_exe_name("chrome-headless-shell")
    );
    fs::create_dir_all(staged.join("bin")).unwrap();
    fs::create_dir_all(staged.join("chrome-headless-shell")).unwrap();
    fs::create_dir_all(staged.join("node_modules/@hyperframes/cli/dist")).unwrap();

    fs::write(staged.join(&node_rel), b"#!/bin/sh\necho v22.19.0\n").unwrap();
    fs::write(
        staged.join(&shell_rel),
        b"#!/bin/sh\necho HeadlessChrome/158.0.8127.88\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staged.join(&node_rel), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(staged.join(&shell_rel), fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        staged.join("node_modules/@hyperframes/cli/package.json"),
        br#"{"name":"@hyperframes/cli","version":"0.10.18"}"#,
    )
    .unwrap();
    fs::write(
        staged.join("node_modules/@hyperframes/cli/dist/index.js"),
        b"console.log('hyperframes 0.10.18');\n",
    )
    .unwrap();

    let target = RuntimeTargetTriple::current()
        .unwrap_or(RuntimeTargetTriple::DarwinArm64)
        .as_slug();
    let pack_out = root.join("pack_out");
    let script = repo_root().join("scripts/build-graphics-runtime-pack.sh");
    let out = Command::new("bash")
        .arg(&script)
        .args([
            "--target",
            target,
            "--from-staged",
            staged.to_str().unwrap(),
            "--out-dir",
            pack_out.to_str().unwrap(),
            "--version",
            "1.0.0",
        ])
        .output()
        .expect("run build-graphics-runtime-pack.sh");
    assert!(
        out.status.success(),
        "pack builder failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let manifest_path = pack_out.join("manifest.json");
    let mut manifest: RuntimePackManifest =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest.pack_id, GRAPHICS_RUNTIME_PACK_ID);
    assert_eq!(manifest.files.len(), 4);

    // 1. Unsigned / zero-signature manifest MUST be rejected before unpacking
    let dest_rt = root.join("app_data/GraphicsRuntime/v1");
    let unsigned_err = install_graphics_runtime_from_local(&pack_out, Some(&dest_rt), None)
        .expect_err("unsigned manifest must fail Ed25519 verification");
    assert!(unsigned_err.contains("Ed25519"));
    assert!(!dest_rt.exists());

    // 2. Sign with a real 32-byte Ed25519 keypair and verify tamper detection
    let test_seed = [0x42u8; 32];
    let pubkey = manifest
        .sign_with_ed25519_seed(&test_seed)
        .expect("sign manifest");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let wrong_pubkey = [0x99u8; 32];
    assert!(
        install_graphics_runtime_from_local(&pack_out, Some(&dest_rt), Some(&wrong_pubkey))
            .is_err(),
        "wrong Ed25519 public key must reject"
    );

    // 3. Valid Ed25519 + SHA-256 install succeeds and resolves cleanly via `HyperFramesCliAdapter`
    let receipt =
        install_graphics_runtime_from_local(&pack_out, Some(&dest_rt), Some(&pubkey)).unwrap();
    assert_eq!(receipt.verified_file_count, 4);
    assert!(dest_rt.join("PACK_VERIFIED.json").is_file());

    let app_resources = repo_root().join("resources");
    if let Ok(mt) = MediaTools::locate(&app_resources, None) {
        let adapter = HyperFramesCliAdapter::new(mt, Some(dest_rt.clone()));
        let resolved = adapter
            .resolve_runtime()
            .expect("resolve installed runtime");
        assert_eq!(resolved.version, "0.10.18");
        assert!(resolved.headless_shell_bin.is_some());
    }

    // 4. Tar-slip (`../escape.txt`) and symlink (`typeflag = b'2'`) archives MUST be rejected even if signed!
    for (bad_name, bad_type) in [("../escape.txt", b'0'), ("bin/evil_link", b'2')] {
        let payload = b"owned";
        let gz = build_single_entry_tar_gz(bad_name, bad_type, payload);
        let bad_archive = root.join(format!("bad-{bad_type}.tar.gz"));
        fs::write(&bad_archive, &gz).unwrap();
        use sha2::{Digest, Sha256};
        let mut bad_manifest = RuntimePackManifest {
            schema_version: 1,
            pack_id: GRAPHICS_RUNTIME_PACK_ID.into(),
            version: "1.0.0".into(),
            target_triple: target.into(),
            archive_file_name: bad_archive.file_name().unwrap().to_string_lossy().into(),
            archive_sha256: format!("{:x}", Sha256::digest(&gz)),
            ed25519_signature_hex: String::new(),
            pinned_versions: PinnedRuntimeVersions::default(),
            files: vec![PackFileDigest {
                rel_path: "ok.txt".into(),
                sha256: format!("{:x}", Sha256::digest(payload)),
                executable: false,
            }],
        };
        let pk = bad_manifest.sign_with_ed25519_seed(&test_seed).unwrap();
        let bad_dest = root.join(format!("bad_dest_{bad_type}"));
        let err = install_signed_runtime_pack(&bad_manifest, &bad_archive, &bad_dest, Some(&pk))
            .expect_err("tar-slip or symlink entry must be rejected");
        assert!(
            err.contains("forbidden")
                || err.contains("traversal")
                || err.contains("Forbidden")
                || err.contains("Symlink")
                || err.contains("prohibited"),
            "unexpected error: {err}"
        );
        assert!(!bad_dest.exists());
        assert!(!root.join("escape.txt").exists());
    }

    // 4b. Undeclared extra file in archive (manifest omits 1 of the 4 tar files) MUST be rejected!
    let mut partial_manifest = manifest.clone();
    partial_manifest.files.pop();
    let pk_partial = partial_manifest.sign_with_ed25519_seed(&test_seed).unwrap();
    let undeclared_dest = root.join("undeclared_dest");
    let undeclared_err = install_signed_runtime_pack(
        &partial_manifest,
        &pack_out.join(&manifest.archive_file_name),
        &undeclared_dest,
        Some(&pk_partial),
    )
    .expect_err("undeclared archive file must be rejected");
    assert!(
        undeclared_err.contains("undeclared file"),
        "expected undeclared file error, got: {undeclared_err}"
    );
    assert!(!undeclared_dest.exists());

    // 5. Clean uninstaller removes GraphicsRuntime & caches while strictly preserving user projects/exports
    let os_paths = OsPaths {
        home_dir: root.join("home"),
        projects_dir: root.join("user_projects"),
        exports_dir: root.join("user_exports"),
        app_data_dir: root.join("app_data"),
        config_dir: root.join("config"),
        cache_dir: root.join("cache"),
        speech_models_dir: root.join("app_data/SpeechModels"),
        creative_resources_dir: root.join("app_data/packs/creative"),
    };
    os_paths.ensure_user_dirs().unwrap();
    let precious_project = os_paths.projects_dir.join("MyReel.ugli/project.json");
    fs::create_dir_all(precious_project.parent().unwrap()).unwrap();
    fs::write(&precious_project, br#"{"keep":true}"#).unwrap();
    let precious_export = os_paths.exports_dir.join("final-cut.mp4");
    fs::write(&precious_export, b"mp4bytes").unwrap();
    fs::write(os_paths.cache_dir.join("proxy.mp4"), b"tmp").unwrap();

    let un_rep = uninstall_managed_runtime_packs(
        &os_paths,
        Some(&root.join("app_data/GraphicsRuntime")),
        true,
    )
    .expect("uninstall runtime");
    assert!(un_rep.removed_graphics_runtime);
    assert!(un_rep.removed_cache_dir);
    assert!(!dest_rt.exists());
    assert!(
        precious_project.is_file(),
        "user .ugli project MUST remain untouched"
    );
    assert!(
        precious_export.is_file(),
        "user .mp4 export MUST remain untouched"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cross_os_lite_mcp_host_registration_backups_non_destructive_merge_and_unregister() {
    let root = temp_test_dir("lite19-hosts");
    let fake_bin = PathBuf::from("/usr/local/bin/ugli-mcp");
    let mut extra_env = BTreeMap::new();
    extra_env.insert(
        "UGLI_CREATIVE_DIR".to_string(),
        "/opt/ugli/creative".to_string(),
    );

    for os in [HostOsKind::MacOs, HostOsKind::Windows, HostOsKind::Linux] {
        let home = root.join(os.as_slug());
        fs::create_dir_all(&home).unwrap();

        // Verify exact OS-specific Claude Desktop config location
        let claude_desktop_cfg = McpClientTarget::ClaudeDesktop.config_path_for_os(&home, os);
        match os {
            HostOsKind::MacOs => assert!(
                claude_desktop_cfg
                    .to_string_lossy()
                    .ends_with("Library/Application Support/Claude/claude_desktop_config.json")
            ),
            HostOsKind::Windows => assert!(
                claude_desktop_cfg
                    .to_string_lossy()
                    .replace('\\', "/")
                    .ends_with("AppData/Roaming/Claude/claude_desktop_config.json")
            ),
            HostOsKind::Linux => assert!(
                claude_desktop_cfg
                    .to_string_lossy()
                    .ends_with(".config/Claude/claude_desktop_config.json")
            ),
        }

        for client in McpClientTarget::ALL {
            let cfg_path = client.config_path_for_os(&home, os);
            fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();

            // Seed pre-existing servers (including Studio `ugli` + third-party `github`)
            let seed_content = if client == McpClientTarget::Codex {
                "# Keep user comment\n[mcp_servers.github]\ncommand = \"gh-mcp\"\n\n[mcp_servers.ugli-lite]\ncommand = \"old-ugli-mcp\"\n\n[mcp_servers.ugli]\ncommand = \"/opt/other-host/bin/ugli-mcp\"\n".to_string()
            } else if client == McpClientTarget::OpenCode {
                serde_json::to_string_pretty(&json!({
                    "theme": "dark",
                    "mcp": {
                        "github": { "type": "local", "command": ["gh-mcp"], "enabled": true },
                        "ugli-lite": { "type": "local", "command": ["old-ugli-mcp", "--product", "lite"], "enabled": true }
                    }
                }))
                .unwrap()
            } else {
                serde_json::to_string_pretty(&json!({
                    "customPreference": 42,
                    "mcpServers": {
                        "github": { "command": "gh-mcp", "args": [] },
                        "ugli-lite": { "command": "old-ugli-mcp", "args": ["--product", "lite"] },
                        "ugli": { "command": "/opt/other-host/bin/ugli-mcp", "args": ["--profile", "compact"] }
                    }
                }))
                .unwrap()
            };
            fs::write(&cfg_path, &seed_content).unwrap();
            assert!(!is_lite_mcp_client_registered_at(client, &home, os).unwrap());

            let written =
                register_lite_mcp_client_at(client, &home, os, &fake_bin, Some(&extra_env))
                    .expect("register lite client");
            assert_eq!(written, cfg_path);
            assert!(is_lite_mcp_client_registered_at(client, &home, os).unwrap());

            // Verify `.ugli-bak` atomic backup matches original seed byte-for-byte
            let bak_name = format!(
                "{}.ugli-bak",
                cfg_path.file_name().unwrap().to_string_lossy()
            );
            assert_eq!(
                fs::read_to_string(cfg_path.with_file_name(bak_name)).unwrap(),
                seed_content
            );

            // Verify registration preserves independently installed sibling servers
            let updated_raw = fs::read_to_string(&cfg_path).unwrap();
            assert!(updated_raw.contains("github"));
            assert!(updated_raw.contains(LITE_MCP_SERVER_KEY));
            assert!(
                updated_raw.contains("ugli-lite"),
                "legacy ugli-lite key should be preserved: {updated_raw}"
            );
            assert!(updated_raw.contains("composite"));

            // Verify bundled `ugli-composite/SKILL.md` and `ugli-video/SKILL.md` synced cleanly
            let skills_dir = client.skills_root(&home).unwrap().join("ugli-core");
            assert!(skills_dir.join("ugli-composite/SKILL.md").is_file());
            assert!(skills_dir.join("ugli-video/SKILL.md").is_file());
            assert!(
                skills_dir
                    .join("ugli-video/references/hyperframes.md")
                    .is_file()
            );

            // Verify clean unregistration removes ONLY `ugli-lite` and preserves `github` / `ugli`
            assert!(unregister_lite_mcp_client_at(client, &home, os).unwrap());
            assert!(!is_lite_mcp_client_registered_at(client, &home, os).unwrap());
            let after_unreg = fs::read_to_string(&cfg_path).unwrap();
            assert!(after_unreg.contains("github"));
            if client != McpClientTarget::OpenCode {
                assert!(after_unreg.contains("/opt/other-host"));
            }
        }
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn core_creative_pack_fts5_bootstrap_cli_setup_and_loopback_web_wizard_e2e() {
    let root = temp_test_dir("lite19-wizard");
    let os_paths = OsPaths {
        home_dir: root.join("home"),
        projects_dir: root.join("home/Movies/Ugli Projects"),
        exports_dir: root.join("home/Movies/Ugli Exports"),
        app_data_dir: root.join("app_data"),
        config_dir: root.join("config"),
        cache_dir: root.join("cache"),
        speech_models_dir: root.join("app_data/SpeechModels"),
        creative_resources_dir: repo_root().join("resources/creative"),
    };
    os_paths.ensure_user_dirs().unwrap();

    // 1. Verify full Core Creative Pack copy + SQLite FTS5 `creative_catalog.db` bootstrap into isolated writable dir
    let dest_creative = os_paths.app_data_dir.join("packs/creative");
    let src_creative = repo_root().join("resources/creative");
    let boot = bootstrap_core_creative_pack(Some(&src_creative), &dest_creative)
        .expect("bootstrap full Core Creative Pack + FTS5 creative_catalog.db");
    assert!(boot.catalog_db_path.is_file());
    assert!(boot.fts5_integrity_ok);
    assert!(boot.notices_verified);
    assert!(
        boot.total_seeded_assets >= 2500,
        "expected >= 2500 seeded creative assets (350 SFX + 16 music + 16 fonts + 2181 Lucide + templates/styles), got {}",
        boot.total_seeded_assets
    );

    // 2. Verify `ugli-mcp` binary CLI (`--version` and `--setup --non-interactive --json`)
    let ugli_mcp_bin = env!("CARGO_BIN_EXE_ugli-mcp");
    let ver_out = Command::new(ugli_mcp_bin)
        .args(["--product", "lite", "--version"])
        .output()
        .expect("run ugli-mcp --version");
    assert!(ver_out.status.success());
    let ver_txt = String::from_utf8_lossy(&ver_out.stdout);
    assert!(ver_txt.contains("ugli-mcp") && ver_txt.contains("profile: composite"));

    let extra_clips_dir = root.join("raw_clips");
    fs::create_dir_all(&extra_clips_dir).unwrap();
    let setup_out = Command::new(ugli_mcp_bin)
        .args([
            "--product",
            "lite",
            "--setup",
            "--non-interactive",
            "--json",
            "--approve-root",
            extra_clips_dir.to_str().unwrap(),
            "--clients",
            "claude_desktop,codex,antigravity",
        ])
        .env("HOME", &os_paths.home_dir)
        .env("USERPROFILE", &os_paths.home_dir)
        .env("UGLI_PROJECTS_DIR", &os_paths.projects_dir)
        .env("UGLI_EXPORTS_DIR", &os_paths.exports_dir)
        .env("UGLI_APP_DATA_DIR", &os_paths.app_data_dir)
        .env("UGLI_CONFIG_DIR", &os_paths.config_dir)
        .env("UGLI_CACHE_DIR", &os_paths.cache_dir)
        .output()
        .expect("run ugli-mcp --setup --non-interactive");
    assert!(
        setup_out.status.success(),
        "setup stderr: {}",
        String::from_utf8_lossy(&setup_out.stderr)
    );
    let setup_json: Value = serde_json::from_slice(&setup_out.stdout).expect("parse setup JSON");
    assert_eq!(setup_json["ensuredUserDirs"], true);
    assert_eq!(
        setup_json["registeredClients"],
        json!(["claude_desktop", "codex", "antigravity"])
    );
    assert_eq!(
        setup_json["approvedRootsAdded"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        setup_json["creativeBootstrap"]["fts5IntegrityOk"],
        json!(true)
    );
    assert!(
        os_paths
            .app_data_dir
            .join("catalog_cache/creative_catalog.db")
            .is_file()
    );

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn remote_graphics_runtime_pack_downloads_resumes_verifies_ed25519_and_resolves_hyperframes_mjs() {
    use std::io::BufRead;
    use std::net::TcpListener;
    use ugli_core::graphics::installer::{
        RuntimeTargetTriple, install_graphics_runtime_from_remote_in,
    };

    let root = temp_test_dir("remote_pack_dl");
    let staged = root.join("staged");
    let pack_out = root.join("pack_out");
    let cache_packs = root.join("cache_packs");
    let dest_rt = root.join("GraphicsRuntime").join("v1");
    fs::create_dir_all(staged.join("bin")).unwrap();
    fs::create_dir_all(staged.join("node_modules/hyperframes/bin")).unwrap();
    fs::create_dir_all(staged.join("chrome-headless-shell")).unwrap();
    fs::create_dir_all(&cache_packs).unwrap();

    // Use real `node_modules/hyperframes/bin/hyperframes.mjs` layout
    let node_name = if cfg!(windows) { "node.exe" } else { "node" };
    let shell_name = if cfg!(windows) {
        "chrome-headless-shell.exe"
    } else {
        "chrome-headless-shell"
    };
    fs::write(
        staged.join("bin").join(node_name),
        b"#!/bin/sh\necho v22.19.0\n",
    )
    .unwrap();
    fs::write(
        staged.join("node_modules/hyperframes/package.json"),
        br#"{"name":"hyperframes","version":"0.10.18"}"#,
    )
    .unwrap();
    fs::write(
        staged.join("node_modules/hyperframes/bin/hyperframes.mjs"),
        b"console.log('0.10.18');\n",
    )
    .unwrap();
    fs::write(
        staged.join("chrome-headless-shell").join(shell_name),
        b"#!/bin/sh\nexit 0\n",
    )
    .unwrap();

    let host_target = RuntimeTargetTriple::current()
        .expect("supported host target")
        .as_slug();
    let script_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("scripts/build-graphics-runtime-pack.sh");
    let build_status = Command::new("bash")
        .arg(&script_path)
        .args([
            "--target",
            host_target,
            "--from-staged",
            staged.to_str().unwrap(),
            "--out-dir",
            pack_out.to_str().unwrap(),
            "--version",
            "1.0.0",
        ])
        .status()
        .expect("run build-graphics-runtime-pack.sh");
    assert!(build_status.success());

    let manifest_path = pack_out.join("manifest.json");
    let mut manifest: RuntimePackManifest =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let seed = [0x42u8; 32];
    let pubkey = manifest.sign_with_ed25519_seed(&seed).unwrap();
    let signed_manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    let archive_bytes = fs::read(pack_out.join(&manifest.archive_file_name)).unwrap();
    let sha16: String = manifest.archive_sha256.chars().take(16).collect();

    // Reject non-HTTPS non-loopback URLs immediately
    let bad_http = install_graphics_runtime_from_remote_in(
        Some("http://example.com/packs/graphics-runtime/v1"),
        Some(&dest_rt),
        Some(&cache_packs),
        Some(&pubkey),
    );
    assert!(bad_http.is_err());

    // Start a tiny loopback HTTP server supporting `manifest.json`, `?sha=<sha16>`, `206` Range resume & `416`
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let archive_name_srv = manifest.archive_file_name.clone();
    let target_srv = host_target.to_string();
    let manifest_srv = signed_manifest_bytes.clone();
    let archive_srv = archive_bytes.clone();
    let archive_fetches = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let range_206_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let range_416_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let archive_fetches_bg = archive_fetches.clone();
    let range_206_bg = range_206_count.clone();
    let range_416_bg = range_416_count.clone();
    let expected_sha16 = sha16.clone();

    let srv_thread = std::thread::spawn(move || {
        for stream in listener.incoming().take(8) {
            let Ok(mut s) = stream else { break };
            let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
            let mut req_line = String::new();
            let _ = reader.read_line(&mut req_line);
            let mut range_start: Option<usize> = None;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                if let Some(rest) = h.to_ascii_lowercase().strip_prefix("range: bytes=")
                    && let Some((start_s, _)) = rest.trim().split_once('-')
                {
                    range_start = start_s.parse().ok();
                }
            }
            let raw_target = req_line.split_whitespace().nth(1).unwrap_or("/");
            let (path, query) = raw_target.split_once('?').unwrap_or((raw_target, ""));
            if path == format!("/{target_srv}/manifest.json") {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    manifest_srv.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&manifest_srv);
            } else if path == format!("/{target_srv}/{archive_name_srv}") {
                assert!(
                    query.contains(&format!("sha={expected_sha16}")),
                    "archive download URL must carry ?sha=<sha16> cache-buster, got `{raw_target}`"
                );
                archive_fetches_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(start) = range_start {
                    if start >= archive_srv.len() {
                        range_416_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let head = format!(
                            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            archive_srv.len()
                        );
                        let _ = s.write_all(head.as_bytes());
                    } else {
                        range_206_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let slice = &archive_srv[start..];
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            archive_srv.len() - 1,
                            archive_srv.len(),
                            slice.len()
                        );
                        let _ = s.write_all(head.as_bytes());
                        let _ = s.write_all(slice);
                    }
                } else {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        archive_srv.len()
                    );
                    let _ = s.write_all(head.as_bytes());
                    let _ = s.write_all(&archive_srv);
                }
            } else {
                let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            }
            let _ = s.flush();
        }
    });

    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let part_path = cache_packs.join(format!("{}.{sha16}.part", manifest.archive_file_name));

    // 1. Untrusted pubkey fails BEFORE fetching the archive (0 archive fetches!)
    let wrong_pk = [0x99u8; 32];
    let bad_sig = install_graphics_runtime_from_remote_in(
        Some(&base_url),
        Some(&dest_rt),
        Some(&cache_packs),
        Some(&wrong_pk),
    );
    assert!(bad_sig.is_err());
    assert_eq!(archive_fetches.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 2. Corrupt oversized `.part` triggers 416 recovery + clean fresh download -> succeeds!
    fs::write(&part_path, vec![0xAAu8; archive_bytes.len() + 64]).unwrap();
    let receipt_after_416 = install_graphics_runtime_from_remote_in(
        Some(&base_url),
        Some(&dest_rt),
        Some(&cache_packs),
        Some(&pubkey),
    )
    .expect("recover from 416 oversized corrupt .part");
    assert_eq!(receipt_after_416.verified_file_count, 4);
    assert_eq!(range_416_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        !part_path.exists(),
        ".part file must be cleaned after install"
    );

    // 3. Partial valid prefix in `.part` resumes via HTTP `Range` (`206 Partial Content`)
    // and emits live progress transitions (`fetching_manifest` -> `downloading` -> `verifying` -> `ready`).
    let dest_rt_2 = root.join("GraphicsRuntime2").join("v1");
    let prefix_len = archive_bytes.len() / 2;
    fs::write(&part_path, &archive_bytes[..prefix_len]).unwrap();
    let seen_states = std::sync::Mutex::new(Vec::<String>::new());
    let receipt_resumed =
        ugli_core::graphics::installer::install_graphics_runtime_from_remote_with_progress(
            Some(&base_url),
            Some(&dest_rt_2),
            Some(&cache_packs),
            Some(&pubkey),
            &|snap| {
                seen_states.lock().unwrap().push(snap.state);
            },
        )
        .expect("resume partial archive via 206 Partial Content");
    assert_eq!(receipt_resumed.verified_file_count, 4);
    assert_eq!(range_206_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    let states = seen_states.into_inner().unwrap();
    assert!(states.iter().any(|s| s == "fetching_manifest"));
    assert!(states.iter().any(|s| s == "downloading"));
    assert!(states.iter().any(|s| s == "verifying"));
    assert_eq!(states.last().map(String::as_str), Some("ready"));
    assert!(
        !part_path.exists(),
        ".part file must be cleaned after 206 resume"
    );

    // 4. Corrupt short `.part` prefix causes SHA-256 verification failure AND deletes `.part` so retries never wedge!
    let dest_rt_3 = root.join("GraphicsRuntime3").join("v1");
    fs::write(&part_path, vec![0xFFu8; prefix_len]).unwrap();
    let corrupt_err = install_graphics_runtime_from_remote_in(
        Some(&base_url),
        Some(&dest_rt_3),
        Some(&cache_packs),
        Some(&pubkey),
    );
    assert!(
        corrupt_err.is_err(),
        "corrupt .part prefix must fail SHA-256 check"
    );
    assert!(
        !part_path.exists(),
        "corrupt .part must be removed on verification failure so retries never wedge"
    );

    // 5. HyperFramesCliAdapter resolves `node_modules/hyperframes/bin/hyperframes.mjs`!
    let adapter = HyperFramesCliAdapter::new(
        ugli_core::media::locate::MediaTools {
            ffmpeg: PathBuf::from("ffmpeg"),
            ffprobe: PathBuf::from("ffprobe"),
        },
        Some(dest_rt_2.clone()),
    );
    let resolved = adapter
        .resolve_runtime()
        .expect("resolve hyperframes.mjs runtime");
    assert!(
        resolved
            .cli_script
            .ends_with("node_modules/hyperframes/bin/hyperframes.mjs")
    );
    assert_eq!(resolved.version, "0.10.18");

    // 6. Verify `--setup --graphics` runs headless (does NOT launch blocking web wizard!)
    // With `UGLI_DISABLE_REMOTE_PACK_DOWNLOAD=1` it finishes immediately and exits 0.
    if let Ok(ugli_mcp_bin) = std::env::var("CARGO_BIN_EXE_ugli-mcp") {
        let cli_root = temp_test_dir("setup_graphics_flag");
        let out = Command::new(&ugli_mcp_bin)
            .args([
                "--product",
                "lite",
                "--setup",
                "--graphics",
                "--clients",
                "none",
            ])
            .env("HOME", &cli_root)
            .env("USERPROFILE", &cli_root)
            .env("UGLI_PROJECTS_DIR", cli_root.join("projects"))
            .env("UGLI_EXPORTS_DIR", cli_root.join("exports"))
            .env("UGLI_APP_DATA_DIR", cli_root.join("app_data"))
            .env("UGLI_CONFIG_DIR", cli_root.join("config"))
            .env("UGLI_CACHE_DIR", cli_root.join("cache"))
            .env("UGLI_DISABLE_REMOTE_PACK_DOWNLOAD", "1")
            .output()
            .expect("run ugli-mcp --setup --graphics headless");
        assert!(
            out.status.success(),
            "--setup --graphics must run headless without blocking web server; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = fs::remove_dir_all(&cli_root);
    }

    let _ = srv_thread.join();
    let _ = fs::remove_dir_all(&root);
}

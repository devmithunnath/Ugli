//! Cross-platform multi-clip primary import, expanded container probing (`.mp4`, `.mkv`,
//! `.flac`, `.m4a`, `.pam`), `display_path` serialization, and transactional rollback (`LITE-03`).

use serde_json::json;
use std::{fs, path::PathBuf, process::Command};
use ugli_core::{
    media::locate::platform_exe_name,
    model::project::{Project, ProjectCanvas},
    project::{self, Document},
    tools::{ToolContext, execute_with_context},
};
use uuid::Uuid;

fn resolve_test_ffmpeg_and_resources() -> (PathBuf, Option<PathBuf>) {
    (
        ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
            .unwrap()
            .ffmpeg,
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources")),
    )
}

#[test]
fn import_media_primary_appends_multi_clip_sources_and_normalizes_sequence_instances() {
    let dir = std::env::temp_dir().join(format!("ugli-lite03b-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let (ffmpeg, res_dir) = resolve_test_ffmpeg_and_resources();
    // Unsafe-free scoped fixture: also allow UGLI_FFMPEG_PATH discovery when ffmpeg lives on PATH.
    let has_bin_res = res_dir.is_some();

    let clip1 = dir.join("take_01.mp4");
    let clip2 = dir.join("take_02.mkv");
    let sfx_flac = dir.join("pop_hit.flac");
    let img_pam = dir.join(format!("untrusted_<tag>_{}.pam", "x".repeat(140)));
    let bad_clip = dir.join("corrupt.mp4");
    let bad_txt = dir.join("notes.txt");

    assert!(
        Command::new(&ffmpeg)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=#12141B:s=540x960:r=30:d=1.5",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1.5",
                "-c:v",
                "mpeg4",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                clip1.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(&ffmpeg)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=#FF5500:s=540x960:r=30:d=2.0",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=660:sample_rate=48000:duration=2.0",
                "-c:v",
                "mpeg4",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                clip2.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(&ffmpeg)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000:duration=0.4",
                "-c:a",
                "flac",
                sfx_flac.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(&ffmpeg)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=#FF5500@1.0:s=120x80:r=1:d=1,format=rgba",
                "-frames:v",
                "1",
                img_pam.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    fs::write(&bad_clip, b"not-a-valid-mp4").unwrap();
    fs::write(&bad_txt, b"plain text").unwrap();

    let proj = Project::with_canvas(
        "Multi-Clip Lite Reel".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let mut doc = Document::empty(proj);
    // When ffmpeg came from PATH without a `<res>/bin` parent, create a temporary `<res>/bin` copy
    // so `ToolContext::resources` exercises cross-platform `<res>/bin/ffmpeg[.exe]` + `ffprobe[.exe]`.
    let staged_res = if has_bin_res {
        res_dir.unwrap()
    } else {
        let shim_res = dir.join("resources");
        let shim_bin = shim_res.join("bin");
        fs::create_dir_all(&shim_bin).unwrap();
        fs::copy(&ffmpeg, shim_bin.join(platform_exe_name("ffmpeg"))).unwrap();
        let probe_src = ffmpeg.with_file_name(platform_exe_name("ffprobe"));
        if probe_src.is_file() {
            fs::copy(&probe_src, shim_bin.join(platform_exe_name("ffprobe"))).unwrap();
        }
        shim_res
    };
    let ctx = ToolContext {
        resources: Some(staged_res.as_path()),
        ..ToolContext::default()
    };

    // 1. Import primary MP4 -> adds Source #0 and initializes single-clock SequenceInstances
    let out1 = execute_with_context(
        &mut doc,
        0,
        "import_media",
        &json!({ "path": clip1.to_string_lossy(), "role": "primary" }),
        &ctx,
    )
    .expect("primary MP4 import must succeed");
    assert_eq!(out1.payload["role"], "primary");
    assert_eq!(out1.payload["width"], 540);
    assert_eq!(out1.payload["height"], 960);
    assert_eq!(doc.project.sources().len(), 1);
    assert_eq!(doc.project.sequence_instances.len(), 1);

    // 2. Import second primary MKV -> appends Source #1 and SequenceInstance #2
    let out2 = execute_with_context(
        &mut doc,
        1,
        "import_media",
        &json!({ "path": clip2.to_string_lossy(), "role": "primary" }),
        &ctx,
    )
    .expect("primary MKV import must succeed");
    assert_eq!(out2.payload["role"], "primary");
    assert_eq!(doc.project.sources().len(), 2);
    assert_eq!(doc.project.sequence_instances.len(), 2);
    assert_eq!(doc.project.sources()[1].order, 1);

    // 3. Import FLAC SFX & RGBA PAM image -> probed metadata attached
    let sfx_out = execute_with_context(
        &mut doc,
        2,
        "import_media",
        &json!({ "path": sfx_flac.to_string_lossy(), "role": "sfx" }),
        &ctx,
    )
    .expect("FLAC SFX import must succeed");
    assert_eq!(sfx_out.payload["media"]["sampleRate"], 48000);

    let img_out = execute_with_context(
        &mut doc,
        3,
        "import_media",
        &json!({ "path": img_pam.to_string_lossy(), "role": "image" }),
        &ctx,
    )
    .expect("PAM RGBA image import must succeed");
    assert_eq!(img_out.payload["media"]["width"], 120);
    assert_eq!(img_out.payload["media"]["hasAlpha"], true);
    let sanitized_label = img_out.payload["media"]["label"].as_str().unwrap();
    assert!(sanitized_label.chars().count() <= 120);
    assert!(!sanitized_label.contains('<') && !sanitized_label.contains('>'));

    // 4. Transactional rollback: corrupt primary MP4 and unsupported .txt leave `doc` untouched
    let snapshot_before = doc.clone();
    assert!(
        execute_with_context(
            &mut doc,
            4,
            "import_media",
            &json!({ "path": bad_clip.to_string_lossy(), "role": "primary" }),
            &ctx,
        )
        .is_err()
    );
    assert!(
        execute_with_context(
            &mut doc,
            4,
            "import_media",
            &json!({ "path": bad_txt.to_string_lossy(), "role": "sfx" }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project, snapshot_before.project);
    assert_eq!(doc.cuts, snapshot_before.cuts);

    // 5. Save & reopen .ugli package -> verify portable `display_path` roundtrips cleanly
    let pkg = dir.join("multi-clip.ugli");
    project::save(&pkg, &doc).unwrap();
    let reloaded = project::read_committed(&pkg).unwrap();
    assert_eq!(reloaded.project.sources().len(), 2);
    assert!(!reloaded.project.sources()[0].display_path().contains('\\'));
    let src_json = serde_json::to_value(&reloaded.project.sources()[0]).unwrap();
    assert!(src_json.get("orientation_warning").is_none());

    // 6. Verify MCP exposure & plain-English step label (AGENTS.md 6-step capability rule)
    let mcp_tools = ugli_core::agent_server::mcp_tools();
    let import_spec = mcp_tools
        .iter()
        .find(|t| t["name"] == "import_media")
        .expect("import_media must be published in mcp_tools()");
    assert!(
        import_spec["inputSchema"]["properties"]["role"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "primary")
    );
    assert_eq!(
        ugli_core::settings::agent_loop::plain_english_step_label(
            "import_media",
            &json!({ "role": "primary" }),
            None
        ),
        "Imported video clip"
    );

    let _ = fs::remove_dir_all(&dir);
}

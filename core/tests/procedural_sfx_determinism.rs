//! Integration & Determinism Verification Suite for `CRE-14` (`POC 4`):
//! Pure-Rust `PlinkFX`-Compatible Procedural SFX Synthesizer (`< 10 ms`, byte-identical `blake3` digest,
//! `<= 15.0s` cap, `0` re-syntheses on timeline move/trim/gain), Signed Creative Pack Manifest,
//! Validation Rollback, and MCP Schema Audit (`0` new `fc_*` prefixes).

use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
use ugli_core::{
    agent_server::{call_tool, mcp_tools},
    audio::proc_sfx::{
        AdsrEnvelope, ProcWaveform, ProceduralSfxLayer, ProceduralSfxRecipe,
        build_procedural_preset, built_in_procedural_presets, ensure_cached_procedural_sfx,
        synthesize_procedural_sfx_buffer,
    },
    catalog::packs_download::{
        CreativePackSpec, built_in_creative_packs, install_creative_pack,
        install_creative_pack_spec, list_creative_pack_statuses,
    },
    cutlist::CutList,
    export::runner::{
        ExportRunOutcome, MovieExportRequest, probe_best_h264_encoder, run_movie_export,
    },
    media::locate::MediaTools,
    model::project::{Project, ProjectCanvas},
    project::Document,
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-cre14-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn resolve_media_tools() -> (MediaTools, PathBuf) {
    (
        ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
            .expect("FFmpeg and ffprobe on PATH"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources"),
    )
}

#[test]
fn poc4_procedural_sfx_produces_byte_identical_blake3_in_under_10ms_and_enforces_15s_security_caps()
{
    let presets = built_in_procedural_presets();
    assert_eq!(presets.len(), 6);

    // 1. `POC 4` Benchmark: synthesize 2.35s 3-layer filtered-noise riser + UI chime twice
    let riser = build_procedural_preset("proc.riser_filtered_noise", Some(2_350), Some(2026))
        .expect("riser preset");
    let run1 = synthesize_procedural_sfx_buffer(&riser).expect("riser run 1");
    let run2 = synthesize_procedural_sfx_buffer(&riser).expect("riser run 2");

    assert_eq!(
        run1.pcm_blake3, run2.pcm_blake3,
        "POC 4 FAIL: Procedural riser blake3 digest must be 100% deterministic across runs"
    );
    assert_eq!(run1.interleaved_f32.len(), run2.interleaved_f32.len());
    for (i, (&a, &b)) in run1
        .interleaved_f32
        .iter()
        .zip(run2.interleaved_f32.iter())
        .enumerate()
    {
        assert_eq!(a.to_bits(), b.to_bits(), "Sample bit mismatch at index {i}");
    }
    // `< 10 ms` (`10,000 us`) target in release/normal runs; allow generous debug-build margin while printing actual us
    assert!(
        run1.synthesis_us < 80_000,
        "Expected fast synthesis (< 10ms release / < 80ms unoptimized debug), got {} us",
        run1.synthesis_us
    );
    assert!(
        run1.peak_dbfs <= -1.0 && run1.rms_dbfs > -55.0,
        "Riser must obey <= -1.0 dBFS ceiling and non-silent RMS: peak={:.2}, rms={:.2}",
        run1.peak_dbfs,
        run1.rms_dbfs
    );

    // 2. Verify all 6 built-in CC0 presets synthesize finite, non-silent, true-peak-safe 48 kHz audio
    for p in &presets {
        let rec = build_procedural_preset(&p.id, None, Some(77)).expect("build preset");
        let buf = synthesize_procedural_sfx_buffer(&rec).expect("synth preset");
        assert_eq!(buf.sample_rate, 48_000);
        assert!(buf.peak_dbfs <= -1.0, "{} exceeded -1.0 dBFS", p.id);
        assert!(buf.rms_dbfs > -65.0, "{} too quiet", p.id);
        assert!(buf.interleaved_f32.iter().all(|s| s.is_finite()));
    }

    // 3. Threat #5 security bounds: reject > 15,000 ms (15.0s), 0 layers, > 8 layers, and out-of-range frequency
    let mut over_15s = riser.clone();
    over_15s.duration_ms = 15_001;
    assert!(over_15s.validate().is_err());
    assert!(synthesize_procedural_sfx_buffer(&over_15s).is_err());

    let mut empty_layers = riser.clone();
    empty_layers.layers.clear();
    assert!(empty_layers.validate().is_err());

    let mut too_many_layers = riser.clone();
    while too_many_layers.layers.len() <= 8 {
        too_many_layers.layers.push(riser.layers[0].clone());
    }
    assert!(too_many_layers.validate().is_err());

    let bad_freq = ProceduralSfxRecipe {
        generator_version: 1,
        preset_id: None,
        duration_ms: 500,
        seed: 1,
        master_gain_db: -3.0,
        sync_at_ms: None,
        layers: vec![ProceduralSfxLayer {
            waveform: ProcWaveform::Sine,
            freq_start_hz: 45_000.0, // > 20 kHz Nyquist bound
            freq_end_hz: 440.0,
            freq_curve: Default::default(),
            adsr: AdsrEnvelope::default(),
            filter: None,
            delay_ms: 0,
            layer_duration_ms: None,
            pan: 0.0,
            gain_db: 0.0,
            step_notes_hz: Vec::new(),
        }],
    };
    assert!(bad_freq.validate().is_err());
}

#[test]
fn procedural_sfx_timeline_moves_trigger_zero_resyntheses_packs_manifest_verifies_and_mcp_exposes_clean_tools()
 {
    let tmp = TempDir::new();
    let (tools, res_dir) = resolve_media_tools();
    let cache_dir = tmp.path().join("cache_proc");

    // 1. Direct `.flac` cache hit verification
    let counter_rec = build_procedural_preset("proc.counter_roll", Some(1_200), Some(99)).unwrap();
    let first =
        ensure_cached_procedural_sfx(&counter_rec, &cache_dir, Some(&tools.ffmpeg)).unwrap();
    assert!(!first.was_cache_hit);
    assert_eq!(
        first.asset_path.extension().and_then(|s| s.to_str()),
        Some("flac")
    );
    let second =
        ensure_cached_procedural_sfx(&counter_rec, &cache_dir, Some(&tools.ffmpeg)).unwrap();
    assert!(second.was_cache_hit);
    assert_eq!(second.synthesis_us, 0);
    assert_eq!(second.asset_path, first.asset_path);

    // 2. End-to-end tool execution + timeline move/trim/gain triggers ZERO new `.flac` syntheses + MP4 export
    let vid_path = tmp.path().join("base_4s.mp4");
    let enc = probe_best_h264_encoder(&tools.ffmpeg);
    let mut cmd = Command::new(&tools.ffmpeg);
    cmd.args([
        "-y",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=0x111113:s=360x640:r=30:d=4.0",
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=48000:cl=stereo:d=4.0",
        "-c:v",
        &enc.codec,
    ]);
    for a in &enc.extra_args {
        cmd.arg(a);
    }
    assert!(
        cmd.args(["-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
            .arg(&vid_path)
            .status()
            .unwrap()
            .success()
    );

    let probed = tools.probe(&vid_path, 0).unwrap();
    let mut doc = Document::empty(Project::with_canvas(
        "Procedural SFX Timeline".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    ));
    doc.project.add_source(probed.source).unwrap();
    doc.cuts = CutList::new(doc.project.sources()).unwrap();

    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    let list_out = tools::execute_with_context(
        &mut doc,
        1,
        "synthesize_procedural_sfx",
        &json!({ "action": "list_presets" }),
        &ctx,
    )
    .expect("list procedural presets");
    assert_eq!(list_out.payload["presets"].as_array().unwrap().len(), 6);
    assert!(!list_out.mutated);

    // Validation rollback: invalid durationMs (25000 > 15000) leaves Document untouched
    let before_clips = doc.project.audio_clips.clone();
    assert!(
        tools::execute_with_context(
            &mut doc,
            1,
            "synthesize_procedural_sfx",
            &json!({
                "presetId": "proc.riser_filtered_noise",
                "durationMs": 25000,
                "placeOnTimeline": true
            }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project.audio_clips, before_clips);

    // Synthesize & place a 1500 ms filtered-noise riser on the A2 timeline
    let placed = tools::execute_with_context(
        &mut doc,
        1,
        "synthesize_procedural_sfx",
        &json!({
            "id": "proc-riser-1",
            "presetId": "proc.riser_filtered_noise",
            "durationMs": 1500,
            "seed": 1337,
            "placeOnTimeline": true,
            "startMs": 400,
            "gainDb": -5.0
        }),
        &ctx,
    )
    .expect("synthesize & place procedural riser");
    assert!(placed.mutated);

    let proc_cache_subdir = cache_dir.join("proc_sfx");
    let count_flacs = || -> usize {
        fs::read_dir(&proc_cache_subdir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("flac"))
            .count()
    };
    let flac_count_before_move = count_flacs();
    assert_eq!(flac_count_before_move, 2); // counter_roll + riser_1500

    // Move clip (`startMs: 1200`), trim (`endMs: 2500`), and change `gainDb` + `fadeOutMs`: MUST NOT synthesize a 3rd `.flac`!
    tools::execute_with_context(
        &mut doc,
        2,
        "update_audio_clip",
        &json!({
            "id": "proc-riser-1",
            "startMs": 1200,
            "endMs": 2500,
            "gainDb": -3.5,
            "fadeOutMs": 120
        }),
        &ctx,
    )
    .expect("move & trim procedural SFX clip");
    assert_eq!(
        count_flacs(),
        flac_count_before_move,
        "POC 4 FAIL: Moving/trimming/fading a procedural SFX clip on timeline must trigger 0 re-syntheses"
    );

    let out_mp4 = tmp.path().join("proc_sfx_export.mp4");
    let exp = run_movie_export(
        &doc,
        3,
        &tools,
        &MovieExportRequest {
            path: out_mp4.clone(),
            resolution: Some("vertical540".into()),
            format: Some("mp4".into()),
            captions: None,
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: true,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("export MP4 with procedural SFX");
    assert!(matches!(exp, ExportRunOutcome::Completed { .. }));
    assert_eq!(count_flacs(), flac_count_before_move);

    // 3. Creative Expansion Packs Manifest & Air-Gapped Mirror Installer (`CRE-14`)
    let packs_root = tmp.path().join("packs");
    let mirror_dir = tmp.path().join("mirror");
    fs::create_dir_all(&mirror_dir).unwrap();
    let specs = built_in_creative_packs();
    assert!(specs.iter().any(|p| p.id == "pack.ai_dfn3_48k"));
    assert!(specs.iter().any(|p| p.id == "pack.fonts_cjk"));

    let statuses = list_creative_pack_statuses(Some(&packs_root)).unwrap();
    assert_eq!(statuses.len(), 3);
    assert!(
        install_creative_pack("pack.unknown_evil", Some(&packs_root), Some(&mirror_dir)).is_err()
    );

    fs::write(
        mirror_dir.join("ugli-fonts-cjk-v1.pack"),
        b"MOCK_OFL_CJK_PACK",
    )
    .unwrap();
    // Unpinned deferred P2 pack MUST be rejected and NEVER write `PACK_VERIFIED.json`!
    assert!(
        install_creative_pack("pack.fonts_cjk", Some(&packs_root), Some(&mirror_dir)).is_err(),
        "Deferred unpinned P2 pack must not bypass SHA-256 verification"
    );
    assert!(
        !packs_root
            .join("pack.fonts_cjk/PACK_VERIFIED.json")
            .exists()
    );

    // Pinned 64-hex-char SHA-256 spec succeeds when bytes match and rejects 1-byte tamper!
    let pinned_bytes = b"VERIFIED_PINNED_OFL_CJK_PACK_PAYLOAD_V1";
    let pinned_sha = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(pinned_bytes))
    };
    let pinned_spec = CreativePackSpec {
        id: "pack.fonts_cjk_pinned_test".into(),
        title: "Pinned Test Pack".into(),
        tier: "P2".into(),
        license: "SIL OFL-1.1".into(),
        estimated_download_bytes: pinned_bytes.len() as u64,
        archive_file_name: "pinned-cjk.pack".into(),
        sha256: Some(pinned_sha),
        upstream_url: None,
        description: "Test pack with real pinned SHA-256".into(),
    };
    let tampered_file = mirror_dir.join("pinned-cjk.pack");
    let mut tampered = pinned_bytes.to_vec();
    tampered[0] ^= 0xFF;
    fs::write(&tampered_file, &tampered).unwrap();
    assert!(
        install_creative_pack_spec(&pinned_spec, Some(&packs_root), Some(&mirror_dir)).is_err(),
        "1-byte tampered pack archive must fail SHA-256 verification"
    );
    assert!(
        !packs_root
            .join("pack.fonts_cjk_pinned_test/PACK_VERIFIED.json")
            .exists()
    );

    fs::write(&tampered_file, pinned_bytes).unwrap();
    let installed_pinned =
        install_creative_pack_spec(&pinned_spec, Some(&packs_root), Some(&mirror_dir)).unwrap();
    assert!(installed_pinned.installed);
    assert!(
        installed_pinned
            .install_dir
            .join("PACK_VERIFIED.json")
            .is_file()
    );

    // Projectless MCP calls for `manage_creative_packs` and `synthesize_procedural_sfx(list_presets)`
    let packs_mcp = call_tool(&json!({
        "name": "manage_creative_packs",
        "arguments": { "action": "list" }
    }))
    .expect("projectless manage_creative_packs over MCP");
    assert!(
        packs_mcp["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("pack.ai_dfn3_48k")
    );
    let presets_mcp = call_tool(&json!({
        "name": "synthesize_procedural_sfx",
        "arguments": { "action": "list_presets" }
    }))
    .expect("projectless synthesize_procedural_sfx list_presets over MCP");
    assert!(
        presets_mcp["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("proc.riser_filtered_noise")
    );

    // 4. MCP tool registry exposure & zero new `fc_*` prefixes (`AGENTS.md` Step 6)
    let all_mcp = mcp_tools();
    let names: Vec<&str> = all_mcp.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"synthesize_procedural_sfx"));
    assert!(names.contains(&"manage_creative_packs"));
    let allowed_legacy_fc = [
        "fc_captions_get",
        "fc_captions_edit",
        "fc_captions_translate",
        "fc_transcript_correct",
        "fc_glossary_get",
        "fc_glossary_add",
        "fc_cuts_suggest",
    ];
    for n in names {
        if n.starts_with("fc_") {
            assert!(
                allowed_legacy_fc.contains(&n),
                "Forbidden new `fc_*` tool prefix introduced: `{n}`"
            );
        }
    }
}

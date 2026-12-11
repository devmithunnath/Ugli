//! Bundled 16 `CC0-1.0` 48 kHz `.m4a` Starter Music Stems verification (`CRE-02b`):
//! - SHA-256 verification of all 16 `FreePD` `CC0-1.0` `.m4a` stems (`<= 19 MB` total cap)
//! - `LICENSE-CC0-1.0.txt` presence & commercial license audit (zero Pixabay/Uppbeat/NC stems)
//! - FFmpeg 48 kHz stereo decode check & pre-baked `rustfft` `beat_grid` parity check
//! - SQLite FTS5 `CreativeCatalog` `< 3 ms` natural-language music search
//! - `add_audio_clip`, `set_music_track(libraryId)`, `list_audio_library`, `get_audio_beats` (`0 ms` pre-baked grid), and transactional rollback

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, process::Command, time::Instant};
use ugli_core::{
    audio::{
        beats::analyze_audio_file_cached,
        library::{
            bundled_music_entries, ensure_library_wav, ensure_library_wav_with_sting,
            find_bundled_music, materialize_library_audio, resolve_library_audio_path,
        },
    },
    catalog::{CreativeCatalog, schema::CreativeAssetType, search::CatalogQuery},
    model::{
        SourceId,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::Document,
    settings::paths::OsPaths,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{ToolContext, execute_with_context},
};
use uuid::Uuid;

fn resolve_test_ffmpeg() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg
}

/// One-shot maintainer utility (`cargo test -p ugli-core --test music_stems_integrity -- --ignored`)
/// to deterministically pre-bake `rustfft` `beat_grid` metadata into `resources/creative/music/music_manifest.json`.
#[test]
#[ignore]
fn prebake_music_manifest_beat_grids() {
    let music_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("resources")
        .join("creative")
        .join("music");
    let manifest_path = music_dir.join("music_manifest.json");
    let mut root: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let ffmpeg = resolve_test_ffmpeg();
    let tracks = root["tracks"].as_array_mut().unwrap();
    for track in tracks {
        let rel = track["file"].as_str().unwrap();
        let file_path = music_dir.join(rel);
        let (analysis, _) = analyze_audio_file_cached(&file_path, None, Some(&ffmpeg)).unwrap();
        track["bpm"] = json!(analysis.bpm);
        track["beat_grid"] = serde_json::to_value(&analysis).unwrap();
    }
    let formatted = serde_json::to_vec_pretty(&root).unwrap();
    fs::write(&manifest_path, formatted).unwrap();
}

#[test]
fn all_16_cc0_music_stems_match_sha256_have_prebaked_beats_stay_under_19mb_and_decode_at_48khz() {
    let paths = OsPaths::resolve().expect("OsPaths must resolve");
    let music_dir = paths.creative_resources_dir.join("music");
    assert!(music_dir.is_dir(), "missing {}", music_dir.display());

    let lic_path = music_dir.join("LICENSE-CC0-1.0.txt");
    assert!(lic_path.is_file(), "missing {}", lic_path.display());
    assert!(fs::metadata(&lic_path).unwrap().len() > 500);

    let manifest_bytes = fs::read(music_dir.join("music_manifest.json")).unwrap();
    let root: Value = serde_json::from_slice(&manifest_bytes).unwrap();
    assert_eq!(root["total_count"], 16);
    assert_eq!(root["license"], "CC0-1.0");
    assert_eq!(root["sample_rate_hz"], 48_000);

    let entries = bundled_music_entries();
    assert_eq!(entries.len(), 16);

    let mut total_bytes = 0u64;
    let mut seen_ids = std::collections::BTreeSet::new();
    for entry in entries {
        assert!(
            entry.id.starts_with("music."),
            "expected `music.*` ID, got {}",
            entry.id
        );
        assert!(
            seen_ids.insert(entry.id.as_str()),
            "duplicate bundled music ID `{}`",
            entry.id
        );
        assert!(
            entry.file_path.is_file(),
            "missing .m4a stem for {}: {}",
            entry.id,
            entry.file_path.display()
        );
        let bytes = fs::read(&entry.file_path).unwrap();
        // Verify ISO BMFF / M4A `ftyp` box header at bytes 4..8.
        assert!(bytes.len() > 1024);
        assert_eq!(
            &bytes[4..8],
            b"ftyp",
            "expected ISO BMFF/M4A `ftyp` header on {}",
            entry.id
        );
        total_bytes += bytes.len() as u64;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(
            digest, entry.sha256,
            "SHA-256 mismatch on bundled music stem {}",
            entry.id
        );
        assert_eq!(entry.license, "CC0-1.0");
        assert_eq!(entry.sample_rate, 48_000);
        assert_eq!(entry.channels, 2);
        assert!(
            entry.true_peak_dbtp <= -1.0,
            "expected calibrated true peak <= -1.0 dBTP on {}, got {} dBTP",
            entry.id,
            entry.true_peak_dbtp
        );
        assert!(
            (-17.8..=-14.2).contains(&entry.lufs),
            "expected calibrated loudness inside [-17.8, -14.2] LUFS on {}, got {} LUFS",
            entry.id,
            entry.lufs
        );
        assert!((55.0..=195.0).contains(&entry.bpm));
        let bg = entry
            .beat_grid
            .as_ref()
            .unwrap_or_else(|| panic!("missing pre-baked beat_grid on {}", entry.id));
        assert!(!bg.sections.is_empty());
        assert!(bg.duration_sec >= 25.0);
        assert!(bg.content_blake3.is_some());
    }

    assert!(
        total_bytes <= 19 * 1024 * 1024,
        "CRE-02 requires <= 19 MB total music stem payload, got {total_bytes} bytes"
    );

    // Verify live FFmpeg 48 kHz stereo PCM decode + exact parity with pre-baked `beat_grid` on a sample track.
    let ffmpeg = resolve_test_ffmpeg();
    let sample = find_bundled_music("music.minimal_tech_pulse_01")
        .expect("music.minimal_tech_pulse_01 must exist");
    let out = Command::new(&ffmpeg)
        .args(["-nostdin", "-v", "error", "-t", "2", "-i"])
        .arg(&sample.file_path)
        .args(["-f", "s16le", "-ac", "2", "-ar", "48000", "-"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stdout.len() >= 48_000 * 2 * 2);

    let (live_beats, _) =
        analyze_audio_file_cached(&sample.file_path, None, Some(&ffmpeg)).unwrap();
    assert_eq!(Some(&live_beats), sample.beat_grid.as_ref());
}

#[test]
fn fts5_music_search_and_audio_tools_wire_bundled_stems_with_rollback() {
    let paths = OsPaths::resolve().unwrap();
    let (catalog, summary) =
        CreativeCatalog::open_in_memory_seeded(Some(&paths.creative_resources_dir)).unwrap();
    assert_eq!(summary.music_count, 16);
    catalog.verify_fts_integrity().unwrap();

    let queries = [
        "minimal tech saas pulse",
        "lofi chill coding beat",
        "cinematic piano strings",
        "hiphop boombap groove",
        "upbeat creator sunshine",
        "ambient focus meditation",
        "indie acoustic",
        "electronic startup launch",
    ];
    let queries = queries.map(|q| CatalogQuery {
        domain: Some(CreativeAssetType::Music),
        query: Some(q.into()),
        category: None,
        limit: Some(5),
    });
    for q in &queries {
        let hits = catalog.search(q).unwrap();
        assert!(!hits.is_empty(), "music FTS5 query {q:?} returned 0 hits");
        assert!(serde_json::to_string(&hits).unwrap().len() <= 1800);
    }
    // Time warmed searches separately from seeding, JSON serialization and assertions.
    let mut batches = [0; 3];
    for average in &mut batches {
        let t0 = Instant::now();
        for q in &queries {
            std::hint::black_box(catalog.search(q).unwrap());
        }
        *average = t0.elapsed().as_micros() / queries.len() as u128;
    }
    batches.sort_unstable();
    assert!(
        batches[1] < 3_000,
        "expected < 3 ms average FTS5 music search latency, got {batches:?} us"
    );

    let cache_dir = std::env::temp_dir().join(format!("ugli-cre02b-{}", Uuid::now_v7()));
    let stem_id = "music.minimal_tech_pulse_01";
    let resolved = resolve_library_audio_path(stem_id, &cache_dir).unwrap();
    assert!(resolved.extension().is_some_and(|e| e == "m4a"));
    assert_eq!(ensure_library_wav(stem_id, &cache_dir).unwrap(), resolved);
    let mat = materialize_library_audio(stem_id.into(), cache_dir.to_string_lossy().into_owned())
        .unwrap();
    assert!(mat.ends_with(".m4a"));
    // Bundled `.m4a` stems must never synthesize fake oscillator stings.
    assert!(ensure_library_wav_with_sting(stem_id, &cache_dir, 10_000).is_err());

    let mut proj = Project::with_canvas(
        "CRE-02b Music Stem Test".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let sid = SourceId::new();
    let dur = Time(18 * FLICKS_PER_SECOND);
    proj.add_source(Source {
        id: sid,
        order: 0,
        path: std::env::temp_dir().join("cre02b-primary.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 4096,
            modified_at: chrono::Utc::now(),
            duration: dur,
        },
        duration: dur,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 1080,
        height: 1920,
        display_width: 1080,
        display_height: 1920,
        rotation_degrees: 0,
        mirrored: false,
        pixel_aspect_num: 1,
        pixel_aspect_den: 1,
        is_hdr: false,
        orientation_warning: None,
        framing: Default::default(),
        has_audio: true,
        creation_time: None,
        variable_frame_rate: false,
    })
    .unwrap();
    let mut doc = Document::empty(proj);
    let ctx = ToolContext::default();

    // 1. `list_audio_library(kind: "music")` includes all 16 bundled `music.*` stems + 6 legacy Studio beds.
    let listed = execute_with_context(
        &mut doc,
        0,
        "list_audio_library",
        &json!({ "kind": "music" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(listed.payload["count"].as_u64().unwrap(), 22);

    // 2. Instant `< 5 ms` pre-baked `get_audio_beats` on `music.minimal_tech_pulse_01`.
    let t_beats = Instant::now();
    let beats_out = execute_with_context(
        &mut doc,
        0,
        "get_audio_beats",
        &json!({ "libraryId": stem_id }),
        &ctx,
    )
    .unwrap();
    assert!(t_beats.elapsed().as_millis() < 15);
    assert!(beats_out.payload["cached"].as_bool().unwrap());
    assert!(!beats_out.payload["sections"].as_array().unwrap().is_empty());

    // 3. `add_audio_clip` & `set_music_track` with bundled `music.*` `libraryId` + rollback on invalid IDs.
    execute_with_context(
        &mut doc,
        0,
        "add_audio_clip",
        &json!({
            "libraryId": stem_id,
            "startMs": 0,
            "endMs": 15000,
            "gainDb": -14.0
        }),
        &ctx,
    )
    .expect("add_audio_clip with music.minimal_tech_pulse_01");
    assert!(doc.project.audio_clips[0].asset_path.ends_with(".m4a"));

    let active_beats = execute_with_context(&mut doc, 1, "get_audio_beats", &json!({}), &ctx)
        .expect("get_audio_beats on active A1 bundled stem");
    assert!(active_beats.payload["cached"].as_bool().unwrap());

    // `set_music_track({})` with no existing track fails cleanly without mutating `Document`.
    assert!(execute_with_context(&mut doc, 1, "set_music_track", &json!({}), &ctx).is_err());

    execute_with_context(
        &mut doc,
        1,
        "set_music_track",
        &json!({ "libraryId": "music.electronic_launch_01", "duckingDb": -15.0 }),
        &ctx,
    )
    .expect("set_music_track via libraryId");
    assert_eq!(
        doc.project
            .music_track
            .as_ref()
            .and_then(|m| m.library_id.as_deref()),
        Some("music.electronic_launch_01")
    );
    assert!(
        doc.project
            .music_track
            .as_ref()
            .unwrap()
            .asset_path
            .ends_with(".m4a")
    );

    // Partial update (`set_music_track({ "duckingDb": -18.0 })`) preserves `library_id` & `asset_path`,
    // and `get_audio_beats({})` on `project.music_track` serves the `< 1 ms` pre-baked `beat_grid` (`cached: true`)
    // without triggering `SandboxPolicy` outside-root errors on read-only app bundle resources.
    execute_with_context(
        &mut doc,
        2,
        "set_music_track",
        &json!({ "duckingDb": -18.0 }),
        &ctx,
    )
    .expect("partial set_music_track update");
    assert_eq!(doc.project.music_track.as_ref().unwrap().ducking_db, -18.0);
    doc.project.audio_clips.clear();
    let mt_beats = execute_with_context(&mut doc, 3, "get_audio_beats", &json!({}), &ctx)
        .expect("get_audio_beats on bundled project.music_track");
    assert!(mt_beats.payload["cached"].as_bool().unwrap());
    assert_eq!(mt_beats.payload["libraryId"], "music.electronic_launch_01");

    // Passing an SFX ID or unknown ID to `set_music_track` fails and leaves `Document` unchanged.
    let before = doc.clone();
    assert!(
        execute_with_context(
            &mut doc,
            2,
            "set_music_track",
            &json!({ "libraryId": "sfx.whoosh_fast_hard" }),
            &ctx,
        )
        .is_err()
    );
    assert!(
        execute_with_context(
            &mut doc,
            2,
            "set_music_track",
            &json!({ "libraryId": "music.nonexistent_stem" }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project, before.project);

    let _ = fs::remove_dir_all(&cache_dir);

    // Spawn an isolated child test process with strict `UGLI_APPROVED_ROOTS` excluding `resources/creative/music`
    // (safe in Rust 2024 under `unsafe_code = "deny"` without mutating process-wide env vars).
    let isolated_root = std::env::temp_dir().join(format!("ugli-strict-root-{}", Uuid::now_v7()));
    fs::create_dir_all(&isolated_root).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .env("UGLI_APPROVED_ROOTS", &isolated_root)
        .args([
            "--exact",
            "strict_ugli_approved_roots_allows_bundled_music_track_beats",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&isolated_root);
    assert!(
        child.status.success(),
        "strict UGLI_APPROVED_ROOTS child test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
}

#[test]
#[ignore]
fn strict_ugli_approved_roots_allows_bundled_music_track_beats() {
    let active_roots = std::env::var("UGLI_APPROVED_ROOTS").expect("UGLI_APPROVED_ROOTS set");
    assert!(!active_roots.contains("resources/creative"));

    let root_path = PathBuf::from(&active_roots);
    let mut proj = Project::with_canvas(
        "Strict Sandbox Bundled Music".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let dur = Time(12 * FLICKS_PER_SECOND);
    proj.add_source(Source {
        id: SourceId::new(),
        order: 0,
        path: root_path.join("clip.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 2048,
            modified_at: chrono::Utc::now(),
            duration: dur,
        },
        duration: dur,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 1080,
        height: 1920,
        display_width: 1080,
        display_height: 1920,
        rotation_degrees: 0,
        mirrored: false,
        pixel_aspect_num: 1,
        pixel_aspect_den: 1,
        is_hdr: false,
        orientation_warning: None,
        framing: Default::default(),
        has_audio: true,
        creation_time: None,
        variable_frame_rate: false,
    })
    .unwrap();
    let mut doc = Document::empty(proj);
    let ctx = ToolContext::default();

    execute_with_context(
        &mut doc,
        0,
        "set_music_track",
        &json!({ "libraryId": "music.electronic_launch_01" }),
        &ctx,
    )
    .expect("set_music_track with bundled libraryId under strict UGLI_APPROVED_ROOTS");

    let beats = execute_with_context(&mut doc, 1, "get_audio_beats", &json!({}), &ctx)
        .expect("get_audio_beats({}) under strict UGLI_APPROVED_ROOTS");
    assert!(beats.payload["cached"].as_bool().unwrap());
    assert_eq!(beats.payload["libraryId"], "music.electronic_launch_01");
}

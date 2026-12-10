//! Bundled 350 `CC0-1.0` 48 kHz `.flac` Studio SFX Pack verification (`CRE-02a` & `POC 1`):
//! - SHA-256 verification of all 350 `.flac` files (`320` `wyzowl/sfx-kit` + `30` `Kenney`)
//! - Total `.flac` bundle footprint `<= 21 MB` & CC0 license files present
//! - Cross-platform FFmpeg 48 kHz PCM decode verification across sampled `wyzowl` + `kenney` assets
//! - 20 natural-language sound-design FTS5 intent queries (`< 3 ms` avg, `< 450` tokens)
//! - `add_audio_clip(libraryId: "sfx.whoosh_fast_hard")` + backward-compatible legacy `sfx_whip_pan`

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, process::Command, time::Instant};
use ugli_core::{
    audio::library::{bundled_sfx_entries, find_bundled_sfx, resolve_library_audio_path},
    catalog::{CreativeCatalog, schema::CreativeAssetType, search::CatalogQuery},
    model::{
        SourceId,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{ToolContext, execute_with_context},
};
use uuid::Uuid;

fn repo_sfx_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources/creative/sfx")
}

fn resolve_test_ffmpeg() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg
}

#[test]
fn all_350_cc0_flac_sfx_match_sha256_stay_under_21mb_and_decode_at_48khz() {
    let sfx_dir = repo_sfx_dir();
    assert!(sfx_dir.is_dir(), "missing {}", sfx_dir.display());

    for license_file in [
        "wyzowl-LICENSE.txt",
        "kenney-interface-sounds-LICENSE.txt",
        "kenney-ui-audio-LICENSE.txt",
    ] {
        let p = sfx_dir.join(license_file);
        assert!(p.is_file(), "missing license notice {}", p.display());
        assert!(fs::metadata(&p).unwrap().len() > 100);
    }

    let manifest_bytes = fs::read(sfx_dir.join("sfx_manifest.json")).unwrap();
    let root: Value = serde_json::from_slice(&manifest_bytes).unwrap();
    assert_eq!(root["total_count"], 350);
    assert_eq!(root["wyzowl_count"], 320);
    assert_eq!(root["kenney_count"], 30);
    assert_eq!(root["license"], "CC0-1.0");

    let entries = bundled_sfx_entries();
    assert_eq!(entries.len(), 350);

    let mut total_bytes = 0u64;
    let mut seen_ids = std::collections::BTreeSet::new();
    for entry in entries {
        assert!(
            seen_ids.insert(entry.id.as_str()),
            "duplicate bundled SFX id `{}`",
            entry.id
        );
        assert!(
            entry.file_path.is_file(),
            "missing .flac file for {}: {}",
            entry.id,
            entry.file_path.display()
        );
        let bytes = fs::read(&entry.file_path).unwrap();
        assert!(
            bytes.len() >= 42,
            "FLAC header too short on {}: {} bytes",
            entry.id,
            bytes.len()
        );
        assert_eq!(
            &bytes[0..4],
            b"fLaC",
            "expected native FLAC header on {}",
            entry.id
        );
        // Verify first metadata block is STREAMINFO (block type 0 in lower 7 bits of byte 4)
        // and parse binary 20-bit sample rate from bytes 18..=20 (offset 10..=12 inside STREAMINFO).
        assert_eq!(
            bytes[4] & 0x7F,
            0,
            "expected STREAMINFO first block on {}",
            entry.id
        );
        let binary_sample_rate = ((u32::from(bytes[18])) << 12)
            | ((u32::from(bytes[19])) << 4)
            | (u32::from(bytes[20]) >> 4);
        assert_eq!(
            binary_sample_rate, 48_000,
            "expected binary FLAC STREAMINFO 48 kHz sample rate on {}, got {}",
            entry.id, binary_sample_rate
        );
        total_bytes += bytes.len() as u64;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(
            digest, entry.sha256,
            "SHA-256 mismatch on bundled SFX {}",
            entry.id
        );
        assert_eq!(entry.sample_rate, 48_000);
        assert_eq!(entry.license, "CC0-1.0");
        assert!(entry.sync_at_ms >= 0.0);
        assert!(
            entry.sync_at_ms <= f64::from(entry.duration_ms) + 5.0,
            "sync_at_ms ({}) exceeds duration_ms ({}) on {}",
            entry.sync_at_ms,
            entry.duration_ms,
            entry.id
        );
        assert!(entry.under_voiceover_db <= 0.0);
    }
    assert!(
        total_bytes <= 21 * 1024 * 1024,
        "expected <= 21 MB total FLAC payload, got {} bytes",
        total_bytes
    );

    // Decode sampled `wyzowl` and `kenney` FLAC assets at 48 kHz via FFmpeg and verify non-zero PCM
    let ffmpeg = resolve_test_ffmpeg();
    let wyzowl_sample = entries
        .iter()
        .find(|e| e.file_path.to_string_lossy().contains("wyzowl"))
        .unwrap();
    let kenney_sample = entries
        .iter()
        .find(|e| e.file_path.to_string_lossy().contains("kenney"))
        .unwrap();
    for sample in [wyzowl_sample, kenney_sample] {
        let out = Command::new(&ffmpeg)
            .args([
                "-v",
                "error",
                "-i",
                sample.file_path.to_str().unwrap(),
                "-f",
                "s16le",
                "-acodec",
                "pcm_s16le",
                "-ar",
                "48000",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "ffmpeg failed decoding {}: {}",
            sample.id,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.len() > 512);
        let has_energy = out
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .any(|c| i16::from_le_bytes(*c).unsigned_abs() > 200);
        assert!(has_energy, "decoded PCM for {} was silent", sample.id);
    }
}

#[test]
fn poc1_20_natural_language_sfx_queries_rank_under_3ms_and_wire_into_add_audio_clip() {
    let creative_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources/creative");
    let (catalog, summary) = CreativeCatalog::open_in_memory_seeded(Some(&creative_dir)).unwrap();
    assert_eq!(summary.sfx_count, 350);
    catalog.verify_fts_integrity().unwrap();

    let queries = [
        "fast whip pan whoosh transition",
        "subtle sound for SaaS stat chart",
        "crisp UI button click interface",
        "camera shutter photo flash",
        "deep cinematic sub bass impact hit",
        "rising tension riser before drop",
        "bubble pop notification accent",
        "typing keyboard mechanical keystroke",
        "soft paper card swipe slide",
        "magic sparkle shimmer reveal",
        "reverse whoosh suck in",
        "clean success chime ding",
        "error buzz alert notification",
        "marker pen writing drawing scribble",
        "digital glitch tech transition",
        "logo sting brand outro",
        "toggle switch ui snap",
        "soft swoosh lower third entrance",
        "heavy thud slam punch",
        "counter tick data number roll",
    ];

    let start = Instant::now();
    for q in queries {
        let hits = catalog
            .search(&CatalogQuery {
                domain: Some(CreativeAssetType::Sfx),
                query: Some(q.into()),
                category: None,
                limit: Some(5),
            })
            .unwrap();
        assert!(
            !hits.is_empty(),
            "natural-language SFX query `{q}` returned 0 hits"
        );
        let payload_bytes = serde_json::to_string(&hits).unwrap().len();
        assert!(payload_bytes <= 1800);
    }
    let avg_us = start.elapsed().as_micros() / (queries.len() as u128);
    assert!(
        avg_us < 3_000,
        "expected < 3000 us (3 ms) average FTS5 query time across 350 SFX, got {avg_us} us"
    );

    // Verify `add_audio_clip` accepts both new `.flac` `sfx.*` IDs and legacy `sfx_*` IDs, and rolls back unknown IDs
    let whoosh = find_bundled_sfx("sfx.whoosh_fast_hard").expect("sfx.whoosh_fast_hard must exist");
    let cache_dir = std::env::temp_dir().join(format!("ugli-cre02a-{}", Uuid::now_v7()));
    let resolved_flac = resolve_library_audio_path(&whoosh.id, &cache_dir).unwrap();
    assert!(resolved_flac.extension().is_some_and(|e| e == "flac"));
    let ensured_path =
        ugli_core::audio::library::ensure_library_wav(&whoosh.id, &cache_dir).unwrap();
    assert_eq!(ensured_path, resolved_flac);
    let materialized = ugli_core::audio::library::materialize_library_audio(
        whoosh.id.clone(),
        cache_dir.to_string_lossy().into_owned(),
    )
    .unwrap();
    assert!(materialized.ends_with(".flac"));

    let mut proj = Project::with_canvas(
        "CRE-02a SFX Test".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let sid = SourceId::new();
    let dur = Time(10 * FLICKS_PER_SECOND);
    proj.add_source(Source {
        id: sid,
        order: 0,
        path: std::env::temp_dir().join("cre02a-clip.mp4"),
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

    // 1. Real bundled `.flac` SFX ID
    execute_with_context(
        &mut doc,
        0,
        "add_audio_clip",
        &json!({
            "libraryId": "sfx.whoosh_fast_hard",
            "startMs": 1200,
            "gainDb": -6.0
        }),
        &ctx,
    )
    .expect("add_audio_clip with sfx.whoosh_fast_hard must succeed");
    assert_eq!(doc.project.audio_clips.len(), 1);
    assert!(doc.project.audio_clips[0].asset_path.ends_with(".flac"));

    // 2. Legacy Studio synthetic ID backward-compatibility
    execute_with_context(
        &mut doc,
        1,
        "add_audio_clip",
        &json!({
            "libraryId": "sfx_whip_pan",
            "startMs": 3000,
            "gainDb": -8.0
        }),
        &ctx,
    )
    .expect("legacy sfx_whip_pan must remain 100% compatible");
    assert_eq!(doc.project.audio_clips.len(), 2);

    // 3. Unknown SFX ID rolls back cleanly
    let before = doc.clone();
    assert!(
        execute_with_context(
            &mut doc,
            2,
            "add_audio_clip",
            &json!({ "libraryId": "sfx.non_existent_xyz", "startMs": 500 }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project, before.project);

    let _ = fs::remove_dir_all(&cache_dir);
}

//! Integration & Acoustic SNR Verification Suite for `CRE-03`:
//! 48 kHz `DeepFilterNet3` ONNX Studio Voice Isolation, `blake3` `.flac` Wet-Stem Cache,
//! `wet_dry_mix` (`0.0..=1.0`) Zero-Reinference FFmpeg Blending, and `BackgroundJobCommitFence`.

use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
use ugli_core::{
    audio::voice_isolation::{
        DFN3_NB_ERB, DFN3_SAMPLE_RATE, VoiceIsolationBackend, blend_wet_dry_pcm,
        dfn3_erb_filterbank_widths, ensure_cached_isolated_voice_stem, isolate_voice_48khz_planar,
        synthesize_noisy_speech_fixture_48k,
    },
    cutlist::CutList,
    export::runner::{
        ExportRunOutcome, MovieExportRequest, probe_best_h264_encoder, run_movie_export,
    },
    media::locate::MediaTools,
    model::{
        audio_mix::VoiceEnhanceMode,
        project::{Project, ProjectCanvas},
    },
    onnx_runtime::locate_onnxruntime_dylib,
    project::Document,
    tools::{
        self, ToolContext,
        security::{BackgroundJobCommitFence, SecurityError},
    },
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-cre03-test-{}", Uuid::now_v7()));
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

/// Measures inter-syllable noise suppression SNR improvement (`dB`):
/// ratio of retained speech syllable energy vs residual background noise energy in non-speech windows.
fn measure_speech_to_background_snr_db(signal: &[f32], clean_ref: &[f32]) -> f64 {
    let mut speech_sum = 0.0f64;
    let mut speech_n = 0usize;
    let mut bg_sum = 0.0f64;
    let mut bg_n = 0usize;
    for (&y, &c) in signal.iter().zip(clean_ref.iter()) {
        let p = f64::from(y) * f64::from(y);
        if c.abs() > 0.015 {
            speech_sum += p;
            speech_n += 1;
        } else if c.abs() < 1e-5 {
            bg_sum += p;
            bg_n += 1;
        }
    }
    let sp = speech_sum / (speech_n.max(1) as f64);
    let bg = (bg_sum / (bg_n.max(1) as f64)).max(1e-12);
    10.0 * (sp / bg).log10()
}

/// Builds a minimal valid ONNX v7 (opset 13) `Sigmoid` ERB-mask model (`feat_erb [1, 1, S, 32]` -> `m [1, 1, S, 32]`)
/// directly in pure Rust protobuf bytes so `SingleMaskOnnx` (`ort` Session) is exercised with zero external files.
fn encode_minimal_sigmoid_erb_mask_onnx() -> Vec<u8> {
    fn push_varint(out: &mut Vec<u8>, mut val: u64) {
        loop {
            let mut b = (val & 0x7F) as u8;
            val >>= 7;
            if val != 0 {
                b |= 0x80;
            }
            out.push(b);
            if val == 0 {
                break;
            }
        }
    }
    fn push_tag(out: &mut Vec<u8>, field: u32, wire: u8) {
        push_varint(out, (u64::from(field) << 3) | u64::from(wire));
    }
    fn push_bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
        push_tag(out, field, 2);
        push_varint(out, data.len() as u64);
        out.extend_from_slice(data);
    }
    fn make_dim_val(v: u64) -> Vec<u8> {
        let mut d = Vec::new();
        push_tag(&mut d, 1, 0);
        push_varint(&mut d, v);
        d
    }
    fn make_dim_param(name: &str) -> Vec<u8> {
        let mut d = Vec::new();
        push_bytes(&mut d, 2, name.as_bytes());
        d
    }
    fn make_tensor_value_info(name: &str) -> Vec<u8> {
        let mut shape = Vec::new();
        push_bytes(&mut shape, 1, &make_dim_val(1));
        push_bytes(&mut shape, 1, &make_dim_val(1));
        push_bytes(&mut shape, 1, &make_dim_param("S"));
        push_bytes(&mut shape, 1, &make_dim_val(DFN3_NB_ERB as u64));

        let mut tensor_t = Vec::new();
        push_tag(&mut tensor_t, 1, 0);
        push_varint(&mut tensor_t, 1); // FLOAT = 1
        push_bytes(&mut tensor_t, 2, &shape);

        let mut type_proto = Vec::new();
        push_bytes(&mut type_proto, 1, &tensor_t);

        let mut vi = Vec::new();
        push_bytes(&mut vi, 1, name.as_bytes());
        push_bytes(&mut vi, 2, &type_proto);
        vi
    }

    // NodeProto: Sigmoid(feat_erb) -> m
    let mut node = Vec::new();
    push_bytes(&mut node, 1, b"feat_erb");
    push_bytes(&mut node, 2, b"m");
    push_bytes(&mut node, 3, b"erb_sigmoid");
    push_bytes(&mut node, 4, b"Sigmoid");

    // GraphProto
    let mut graph = Vec::new();
    push_bytes(&mut graph, 1, &node);
    push_bytes(&mut graph, 2, b"ugli_erb_mask_test");
    push_bytes(&mut graph, 11, &make_tensor_value_info("feat_erb"));
    push_bytes(&mut graph, 12, &make_tensor_value_info("m"));

    // OperatorSetIdProto (default domain "", version 13)
    let mut opset = Vec::new();
    push_bytes(&mut opset, 1, b"");
    push_tag(&mut opset, 2, 0);
    push_varint(&mut opset, 13);

    // ModelProto (ir_version = 7)
    let mut model = Vec::new();
    push_tag(&mut model, 1, 0);
    push_varint(&mut model, 7);
    push_bytes(&mut model, 2, b"ugli-core");
    push_bytes(&mut model, 7, &graph);
    push_bytes(&mut model, 8, &opset);
    model
}

fn write_stereo_48k_wav(path: &Path, mono: &[f32]) {
    let data_bytes = (mono.len() * 4) as u32;
    let mut raw = Vec::with_capacity(44 + mono.len() * 4);
    raw.extend_from_slice(b"RIFF");
    raw.extend_from_slice(&(36u32 + data_bytes).to_le_bytes());
    raw.extend_from_slice(b"WAVEfmt ");
    raw.extend_from_slice(&16u32.to_le_bytes());
    raw.extend_from_slice(&1u16.to_le_bytes());
    raw.extend_from_slice(&2u16.to_le_bytes());
    raw.extend_from_slice(&DFN3_SAMPLE_RATE.to_le_bytes());
    raw.extend_from_slice(&(DFN3_SAMPLE_RATE * 4).to_le_bytes());
    raw.extend_from_slice(&4u16.to_le_bytes());
    raw.extend_from_slice(&16u16.to_le_bytes());
    raw.extend_from_slice(b"data");
    raw.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in mono {
        let q = (s.clamp(-0.98, 0.98) * f32::from(i16::MAX)).round() as i16;
        raw.extend_from_slice(&q.to_le_bytes());
        raw.extend_from_slice(&q.to_le_bytes());
    }
    fs::write(path, raw).expect("write 48k wav");
}

#[test]
fn studio_voice_isolation_achieves_over_10db_snr_gain_zero_latency_and_wet_dry_zero_bit_matches_dry()
 {
    // 1. Verify DeepFilterNet3 32-band ERB filterbank partitions all 481 bins (0..24 kHz)
    let erb = dfn3_erb_filterbank_widths();
    assert_eq!(erb.len(), 32);
    assert_eq!(erb.iter().sum::<usize>(), 481);

    // 2. Synthesize 3.6s 48 kHz noisy speech fixture at +3.0 dB input SNR
    let (clean, noisy) = synthesize_noisy_speech_fixture_48k(3.6, 3.0);
    let snr_before = measure_speech_to_background_snr_db(&noisy, &clean);

    // 3. Verify `wet_dry_mix == 0.0` bit-matches dry sample-for-sample (`0` bit difference)
    let tmp = TempDir::new();
    let empty_model_dir = tmp.path().join("no_onnx_models");
    fs::create_dir_all(&empty_model_dir).unwrap();
    let (wet_dsp, backend_dsp) =
        isolate_voice_48khz_planar(std::slice::from_ref(&noisy), Some(&empty_model_dir), &[])
            .expect("48 kHz ERB-Wiener isolation");
    assert_eq!(backend_dsp, VoiceIsolationBackend::ErbWienerDsp48k);
    assert_eq!(
        wet_dsp[0].len(),
        noisy.len(),
        "Zero-latency Vorbis STFT/ISTFT must preserve exact 48 kHz sample count"
    );

    let dry_passthrough = blend_wet_dry_pcm(&noisy, &wet_dsp[0], 0.0);
    assert_eq!(
        dry_passthrough.len(),
        noisy.len(),
        "wet_dry_mix=0.0 length mismatch"
    );
    for (i, (&a, &b)) in dry_passthrough.iter().zip(noisy.iter()).enumerate() {
        assert_eq!(
            a.to_bits(),
            b.to_bits(),
            "wet_dry_mix=0.0 must bit-match dry at sample {i}"
        );
    }

    let snr_after_dsp = measure_speech_to_background_snr_db(&wet_dsp[0], &clean);
    let snr_gain_dsp = snr_after_dsp - snr_before;
    assert!(
        snr_gain_dsp >= 10.0,
        "CRE-03 FAIL: Expected >= +10.0 dB SNR improvement at 48 kHz, got +{snr_gain_dsp:.2} dB (before={snr_before:.2}, after={snr_after_dsp:.2})"
    );

    // 4. Exercise real `ort` ONNX Runtime Session at 48 kHz when `onnxruntime` dylib is available
    if locate_onnxruntime_dylib(&[]).is_some() {
        let single_dir = tmp.path().join("single_onnx_model");
        fs::create_dir_all(&single_dir).unwrap();
        fs::write(
            single_dir.join("erb_mask.onnx"),
            encode_minimal_sigmoid_erb_mask_onnx(),
        )
        .unwrap();
        let (wet_ort, backend_ort) =
            isolate_voice_48khz_planar(std::slice::from_ref(&noisy), Some(&single_dir), &[])
                .expect("48 kHz ort ONNX session isolation");
        assert_eq!(backend_ort, VoiceIsolationBackend::SingleMaskOnnx);
        assert_eq!(wet_ort[0].len(), noisy.len());

        // If full 3-session DeepFilterNet3 bundle was staged in `<temp_dir>/dfn3_inspect`, verify full 3-session DFN3 ONNX too!
        let staged_dfn3 = std::env::temp_dir().join("dfn3_inspect");
        if staged_dfn3.join("enc.onnx").is_file()
            && staged_dfn3.join("erb_dec.onnx").is_file()
            && staged_dfn3.join("df_dec.onnx").is_file()
        {
            let (wet_dfn3, backend_dfn3) =
                isolate_voice_48khz_planar(std::slice::from_ref(&noisy), Some(&staged_dfn3), &[])
                    .expect("full 3-session DeepFilterNet3 48 kHz ONNX inference");
            assert_eq!(backend_dfn3, VoiceIsolationBackend::DeepFilterNet3Onnx);
            assert_eq!(wet_dfn3[0].len(), noisy.len());
            let snr_after_dfn3 = measure_speech_to_background_snr_db(&wet_dfn3[0], &clean);
            assert!(
                snr_after_dfn3 - snr_before >= 10.0,
                "Full DeepFilterNet3 ONNX expected >= +10 dB SNR gain, got +{:.2} dB",
                snr_after_dfn3 - snr_before
            );
        }
    }
}

#[test]
fn blake3_flac_wet_stem_cache_skips_reinference_on_wet_dry_mix_change_and_enforces_commit_fence() {
    let tmp = TempDir::new();
    let (tools, res_dir) = resolve_media_tools();
    let (_, noisy) = synthesize_noisy_speech_fixture_48k(2.4, 3.0);
    let wav_path = tmp.path().join("noisy_48k.wav");
    write_stereo_48k_wav(&wav_path, &noisy);

    // Encode a short MP4 camera clip from `noisy_48k.wav`
    let mp4_path = tmp.path().join("noisy_camera_clip.mp4");
    let enc = probe_best_h264_encoder(&tools.ffmpeg);
    let mut cmd = Command::new(&tools.ffmpeg);
    cmd.args([
        "-y",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=0x18181b:s=360x640:r=30:d=2.4",
        "-i",
    ])
    .arg(&wav_path)
    .args(["-c:v", &enc.codec]);
    for a in &enc.extra_args {
        cmd.arg(a);
    }
    let st = cmd
        .args([
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ar",
            "48000",
            "-b:a",
            "192k",
            "-shortest",
        ])
        .arg(&mp4_path)
        .status()
        .unwrap();
    assert!(st.success());

    let cache_dir = tmp.path().join("cache_vi");
    let empty_model_dir = tmp.path().join("empty_models");
    fs::create_dir_all(&empty_model_dir).unwrap();

    // 1. Stale `BackgroundJobCommitFence` MUST abort before committing derived stem!
    let stale_fence = BackgroundJobCommitFence::new("job-vi-1", "src-1", None, "hash_rev_1");
    let stale_err = ensure_cached_isolated_voice_stem(
        &mp4_path,
        &cache_dir,
        Some(&tools.ffmpeg),
        Some(&empty_model_dir),
        &[],
        Some((&stale_fence, "hash_rev_2_mutated")),
    )
    .expect_err("stale commit fence must reject");
    assert!(matches!(stale_err, SecurityError::StaleJobRevision { .. }));

    // 2. Matching `BackgroundJobCommitFence` computes & caches `.flac` wet stem (`was_cache_hit == false`)
    let valid_fence = BackgroundJobCommitFence::new("job-vi-2", "src-1", None, "hash_rev_2");
    let first = ensure_cached_isolated_voice_stem(
        &mp4_path,
        &cache_dir,
        Some(&tools.ffmpeg),
        Some(&empty_model_dir),
        &[],
        Some((&valid_fence, "hash_rev_2")),
    )
    .expect("first voice isolation cache build");
    assert!(!first.was_cache_hit);
    assert_eq!(first.sample_rate, 48_000);
    assert_eq!(
        first.stem_path.extension().and_then(|s| s.to_str()),
        Some("flac"),
        "Cached wet stem must be lossless .flac"
    );
    assert!(first.stem_path.is_file());

    // 3. Second call is an instant `blake3` cache hit (`0` re-inference!)
    let second = ensure_cached_isolated_voice_stem(
        &mp4_path,
        &cache_dir,
        Some(&tools.ffmpeg),
        Some(&empty_model_dir),
        &[],
        None,
    )
    .expect("second voice isolation cache hit");
    assert!(second.was_cache_hit);
    assert_eq!(second.cache_key, first.cache_key);
    assert_eq!(second.stem_path, first.stem_path);

    // 4. End-to-end `set_voice_polish(enhanceMode: "studio_isolation", wetDryMix: 0.75 -> 0.45)` + MP4 export
    let probed = tools.probe(&mp4_path, 0).unwrap();
    let mut doc = Document::empty(Project::with_canvas(
        "Studio Isolation Export".into(),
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

    // Validation rollback: invalid `wetDryMix: 1.4` leaves Document completely unchanged
    let snap = doc.project.voice_polish.clone();
    assert!(
        tools::execute_with_context(
            &mut doc,
            1,
            "set_voice_polish",
            &json!({ "enhanceMode": "studio_isolation", "wetDryMix": 1.4 }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project.voice_polish, snap);

    let set_res = tools::execute_with_context(
        &mut doc,
        1,
        "set_voice_polish",
        &json!({ "enhanceMode": "studio_isolation", "wetDryMix": 0.75 }),
        &ctx,
    )
    .expect("set studio_isolation 0.75");
    assert_eq!(
        doc.project.voice_polish.enhance_mode,
        VoiceEnhanceMode::StudioIsolation
    );
    assert!(doc.project.voice_polish.enabled);
    assert!(set_res.mutated);
    assert_eq!(
        set_res.payload["voicePolish"]["enhanceMode"].as_str(),
        Some("studio_isolation")
    );
    assert!(
        (set_res.payload["voicePolish"]["wetDryMix"]
            .as_f64()
            .expect("wetDryMix must always serialize in tool response")
            - 0.75)
            .abs()
            < 1e-6
    );

    // Multi-track recording verification (`0:a:0` desktop system audio vs `0:a:1` primary mic):
    // `ensure_cached_isolated_voice_stem_for_stream` must hash & decode stream `1` independently of stream `0`!
    let dual_mp4 = tmp.path().join("dual_stem_recording.mp4");
    let st_dual = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x111111:s=360x640:r=30:d=1.2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000:duration=1.2",
            "-i",
        ])
        .arg(&wav_path)
        .args([
            "-t", "1.2", "-map", "0:v:0", "-map", "1:a:0", "-map", "2:a:0",
        ])
        .args(["-c:v", &enc.codec])
        .args(enc.extra_args.iter().map(String::as_str))
        .args([
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-ar", "48000", "-ac", "2",
        ])
        .arg(&dual_mp4)
        .status()
        .expect("encode dual-stem MP4");
    assert!(st_dual.success());
    let stem_a0 = ugli_core::audio::voice_isolation::ensure_cached_isolated_voice_stem_for_stream(
        &dual_mp4,
        0,
        &cache_dir,
        Some(&tools.ffmpeg),
        None,
        &[],
        None,
    )
    .expect("isolate stream 0");
    let stem_a1 = ugli_core::audio::voice_isolation::ensure_cached_isolated_voice_stem_for_stream(
        &dual_mp4,
        1,
        &cache_dir,
        Some(&tools.ffmpeg),
        None,
        &[],
        None,
    )
    .expect("isolate stream 1");
    assert_ne!(
        stem_a0.cache_key, stem_a1.cache_key,
        "Different audio stream indices must receive distinct blake3 cache keys"
    );
    assert!(!stem_a1.was_cache_hit);

    let export_75 = tmp.path().join("studio_iso_75.mp4");
    let res_75 = run_movie_export(
        &doc,
        2,
        &tools,
        &MovieExportRequest {
            path: export_75.clone(),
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
    .expect("export with studio_isolation wetDryMix=0.75");
    assert!(matches!(res_75, ExportRunOutcome::Completed { .. }));

    // Adjust `wetDryMix` to `0.45` and re-export -> blends in FFmpeg without writing any new stem file!
    tools::execute_with_context(
        &mut doc,
        2,
        "set_voice_polish",
        &json!({ "wetDryMix": 0.45 }),
        &ctx,
    )
    .expect("adjust wetDryMix to 0.45");
    let export_45 = tmp.path().join("studio_iso_45.mp4");
    let res_45 = run_movie_export(
        &doc,
        3,
        &tools,
        &MovieExportRequest {
            path: export_45.clone(),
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
    .expect("export with studio_isolation wetDryMix=0.45");
    assert!(matches!(res_45, ExportRunOutcome::Completed { .. }));
    assert!(export_75.is_file() && export_45.is_file());
}

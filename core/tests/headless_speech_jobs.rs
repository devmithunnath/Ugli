//! Integration tests for `LITE-05` — Cross-Platform `whisper-rs` (`Large-v3-Turbo` +
//! `CrisperWhisper`) & Headless `transcribe_media` Job Runner:
//! 1. Speech model catalog (`list_models`), commercial-license classification, and `auto` /
//!    explicit locale routing across `parakeet_tdt`, `whisper_turbo`, and `crisper_whisper`.
//! 2. Crash-resumable `.part` `file://` GGML download, SHA-256 tamper rejection, and explicit
//!    `acceptNonCommercialLicense` gate for `crisper_whisper`.
//! 3. `-60 dBFS` silent-track fast-path (`anullsrc` MP4 -> `RCPK` `peaks.bin` + `silence.json` ->
//!    `0` words without loading any 600 MB+ ASR model).
//! 4. End-to-end multi-container (`.mp4` + `.webm`) headless transcription pipeline using real
//!    FFmpeg audio extraction, `RCPK` peaks, Silero VAD, real ONNX Runtime `ParakeetSpeechModel`,
//!    `stitch_pieces`, `10 ms` acoustic rising-edge onset snapping, `<untrusted_project_data>`
//!    fencing, background `.ugli` package commit, and 1-click `undo`/`redo`.
//! 5. `BackgroundJobCommitFence` stale-source rejection, job cancellation, validation rollback,
//!    plain-English step labels, and `agent_server::mcp_tools()` schema verification.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use ugli_core::{
    agent_server,
    audio::{
        cache::ProjectCache,
        peaks::Peaks,
        silence::{SilenceMap, WINDOW_FLICKS},
    },
    export::runner::probe_best_h264_encoder,
    media::locate::MediaTools,
    model::{
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        word::Word,
    },
    onnx_runtime::locate_onnxruntime_dylib,
    project::{self, Document},
    settings::agent_loop::plain_english_step_label,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
    tools::{self, ToolContext, security::BackgroundJobCommitFence},
    transcribe::{
        TranscribeError, TranscribeRequest, WordTiming,
        headless::{
            CRISPER_WHISPER_TURBO_FP16_SHA, GgmlArtifactSpec, HeadlessSpeechBackend,
            SpeechEngineSelector, SpeechJobCancelHandle, SpeechModelId, StagedHeadlessTranscript,
            WHISPER_TURBO_FP16_SHA, WHISPER_TURBO_Q5_0_SHA, apply_staged_transcript_to_document,
            install_or_verify_ggml_model, is_silent_audio_envelope, list_speech_models,
            resolve_speech_engine, set_custom_speech_backend_hook, snap_words_to_acoustic_onsets,
            sources_fingerprint_hash,
        },
        parakeet::PARAKEET_BUNDLE_SUBDIR,
        whisper::{WhisperTranscriber, is_crisper_whisper_path},
    },
};
use uuid::Uuid;

static ENV_SERIAL_LOCK: Mutex<()> = Mutex::new(());

fn repo_resources_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources")
}

fn locate_test_media_tools() -> MediaTools {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .expect("FFmpeg and ffprobe on PATH")
}

fn make_temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ugli-{prefix}-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn synthesize_video_clip(ffmpeg: &Path, out: &Path, duration_sec: f64, audible_tone: bool) {
    let enc = probe_best_h264_encoder(ffmpeg);
    let dur = format!("{duration_sec:.2}");
    let audio_src = if audible_tone {
        // Two clear audible speech-band bursts (0.2s..0.9s and 1.2s..1.9s) with -12 dBFS amplitude
        format!(
            "aevalsrc='if(between(t,0.20,0.90)+between(t,1.20,1.90),0.25*sin(2*PI*220*t)+0.12*sin(2*PI*440*t),0)':s=16000:d={dur}"
        )
    } else {
        format!("anullsrc=r=16000:cl=mono:d={dur}")
    };

    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=#141416:s=360x640:r=30:d={dur}"),
        "-f",
        "lavfi",
        "-i",
        &audio_src,
        "-c:v",
        &enc.codec,
    ]);
    cmd.args(&enc.extra_args);
    cmd.args([
        "-b:v", "400k", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k",
    ]);
    let status = cmd
        .arg(out)
        .status()
        .expect("spawn ffmpeg test clip generator");
    assert!(
        status.success(),
        "ffmpeg test clip generation must succeed for {}",
        out.display()
    );
}

// Minimal ONNX protobuf synthesizer for an authentic ONNX Runtime `ParakeetSpeechModel` bundle.
mod onnx_proto {
    pub const ELEM_FLOAT: u64 = 1;
    pub const ELEM_INT32: u64 = 6;
    pub const ELEM_INT64: u64 = 7;

    fn push_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    pub fn field_varint(out: &mut Vec<u8>, field_no: u32, val: u64) {
        push_varint(out, u64::from(field_no) << 3);
        push_varint(out, val);
    }

    pub fn field_bytes(out: &mut Vec<u8>, field_no: u32, payload: &[u8]) {
        push_varint(out, (u64::from(field_no) << 3) | 2);
        push_varint(out, payload.len() as u64);
        out.extend_from_slice(payload);
    }

    pub fn field_str(out: &mut Vec<u8>, field_no: u32, s: &str) {
        field_bytes(out, field_no, s.as_bytes());
    }

    pub enum Dim<'a> {
        Fixed(u64),
        Param(&'a str),
    }

    pub fn value_info(name: &str, elem_type: u64, dims: &[Dim<'_>]) -> Vec<u8> {
        let mut shape = Vec::new();
        for d in dims {
            let mut dim_msg = Vec::new();
            match d {
                Dim::Fixed(n) => field_varint(&mut dim_msg, 1, *n),
                Dim::Param(s) => field_str(&mut dim_msg, 2, s),
            }
            field_bytes(&mut shape, 1, &dim_msg);
        }
        let mut tensor_type = Vec::new();
        field_varint(&mut tensor_type, 1, elem_type);
        field_bytes(&mut tensor_type, 2, &shape);
        let mut type_proto = Vec::new();
        field_bytes(&mut type_proto, 1, &tensor_type);
        let mut vi = Vec::new();
        field_str(&mut vi, 1, name);
        field_bytes(&mut vi, 2, &type_proto);
        vi
    }

    pub fn tensor_raw(name: &str, elem_type: u64, dims: &[u64], raw: &[u8]) -> Vec<u8> {
        let mut t = Vec::new();
        for &d in dims {
            field_varint(&mut t, 1, d);
        }
        field_varint(&mut t, 2, elem_type);
        field_str(&mut t, 8, name);
        field_bytes(&mut t, 9, raw);
        t
    }

    pub fn tensor_f32(name: &str, dims: &[u64], vals: &[f32]) -> Vec<u8> {
        let mut raw = Vec::with_capacity(vals.len() * 4);
        for v in vals {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        tensor_raw(name, ELEM_FLOAT, dims, &raw)
    }

    pub fn tensor_i64(name: &str, dims: &[u64], vals: &[i64]) -> Vec<u8> {
        let mut raw = Vec::with_capacity(vals.len() * 8);
        for v in vals {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        tensor_raw(name, ELEM_INT64, dims, &raw)
    }

    pub fn attr_int(name: &str, val: i64) -> Vec<u8> {
        let mut a = Vec::new();
        field_str(&mut a, 1, name);
        field_varint(&mut a, 2, val as u64);
        field_varint(&mut a, 20, 2);
        a
    }

    pub fn node(op_type: &str, inputs: &[&str], outputs: &[&str], attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut n = Vec::new();
        for i in inputs {
            field_str(&mut n, 1, i);
        }
        for o in outputs {
            field_str(&mut n, 2, o);
        }
        field_str(&mut n, 4, op_type);
        for a in attrs {
            field_bytes(&mut n, 5, a);
        }
        n
    }

    pub fn model(
        graph_name: &str,
        nodes: &[Vec<u8>],
        initializers: &[Vec<u8>],
        inputs: &[Vec<u8>],
        outputs: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut g = Vec::new();
        for n in nodes {
            field_bytes(&mut g, 1, n);
        }
        field_str(&mut g, 2, graph_name);
        for init in initializers {
            field_bytes(&mut g, 5, init);
        }
        for i in inputs {
            field_bytes(&mut g, 11, i);
        }
        for o in outputs {
            field_bytes(&mut g, 12, o);
        }

        let mut opset = Vec::new();
        field_str(&mut opset, 1, "");
        field_varint(&mut opset, 2, 17);

        let mut m = Vec::new();
        field_varint(&mut m, 1, 8);
        field_bytes(&mut m, 7, &g);
        field_bytes(&mut m, 8, &opset);
        m
    }
}

fn write_synthetic_parakeet_bundle(bundle_dir: &Path) {
    use onnx_proto::*;
    fs::create_dir_all(bundle_dir).expect("create synthetic parakeet bundle dir");

    // Vocab: 0="▁Ship", 1="▁Ugli", 2="▁um", 3="▁now.", 4="<blk>"
    let vocab = "▁Ship 0\n▁Ugli 1\n▁um 2\n▁now. 3\n<blk> 4\n";
    fs::write(bundle_dir.join("vocab.txt"), vocab).unwrap();

    // Encoder: [1, 128, T] -> subsampled 8x [1, 4, T_sub]
    let mut w_enc = vec![0.0f32; 4 * 128];
    w_enc[0] = 0.01;
    let enc_inits = vec![
        tensor_f32("w_enc", &[4, 128, 1], &w_enc),
        tensor_i64("step8", &[1], &[8]),
        tensor_i64("zero1", &[1], &[0]),
        tensor_i64("huge1", &[1], &[1_000_000]),
        tensor_i64("ax2", &[1], &[2]),
        tensor_i64("div8", &[1], &[8]),
    ];
    let enc_nodes = vec![
        node("Conv", &["audio_signal", "w_enc"], &["conv_out"], &[]),
        node(
            "Slice",
            &["conv_out", "zero1", "huge1", "ax2", "step8"],
            &["outputs"],
            &[],
        ),
        node("Div", &["length", "div8"], &["encoded_lengths"], &[]),
    ];
    let enc_bytes = model(
        "parakeet_enc_test",
        &enc_nodes,
        &enc_inits,
        &[
            value_info(
                "audio_signal",
                ELEM_FLOAT,
                &[Dim::Fixed(1), Dim::Fixed(128), Dim::Param("T")],
            ),
            value_info("length", ELEM_INT64, &[Dim::Fixed(1)]),
        ],
        &[
            value_info(
                "outputs",
                ELEM_FLOAT,
                &[Dim::Fixed(1), Dim::Fixed(4), Dim::Param("T_sub")],
            ),
            value_info("encoded_lengths", ELEM_INT64, &[Dim::Fixed(1)]),
        ],
    );
    fs::write(bundle_dir.join("encoder-model.int8.onnx"), enc_bytes).unwrap();

    // Decoder-Joint: 5 vocab tokens + 5 TDT durations = 10 logits (`[1, 1, 1, 10]`).
    // Based on previous token (`targets`):
    //   blank (4) -> emit 0 ("▁Ship"), dur=2 (dur idx 7)
    //   0 -> emit 2 ("▁um"), dur=1 (dur idx 6)
    //   2 -> emit 1 ("▁Ugli"), dur=2 (dur idx 7)
    //   1 -> emit 3 ("▁now."), dur=2 (dur idx 7)
    //   3 -> emit blank (4), dur=4 (dur idx 9)
    let mut table = vec![-5.0f32; 5 * 10];
    let set_row = |tbl: &mut [f32], prev_tok: usize, emit_tok: usize, dur_step: usize| {
        tbl[prev_tok * 10 + emit_tok] = 10.0;
        tbl[prev_tok * 10 + 5 + dur_step] = 10.0;
    };
    set_row(&mut table, 4, 0, 2);
    set_row(&mut table, 0, 2, 1);
    set_row(&mut table, 2, 1, 2);
    set_row(&mut table, 1, 3, 2);
    set_row(&mut table, 3, 4, 4);

    let dec_inits = vec![
        tensor_f32("logit_table", &[5, 10], &table),
        tensor_f32("zero_enc_proj", &[1, 4, 1], &[0.0; 4]),
        tensor_i64("out_shape", &[4], &[1, 1, 1, 10]),
    ];
    let dec_nodes = vec![
        node(
            "Gather",
            &["logit_table", "targets"],
            &["gathered"],
            &[attr_int("axis", 0)],
        ),
        node("Reshape", &["gathered", "out_shape"], &["base_logits"], &[]),
        node(
            "Conv",
            &["encoder_outputs", "zero_enc_proj"],
            &["enc_zero"],
            &[],
        ),
        node(
            "ReduceSum",
            &["enc_zero"],
            &["enc_scalar"],
            &[attr_int("keepdims", 1)],
        ),
        node("Add", &["base_logits", "enc_scalar"], &["outputs"], &[]),
        node("Identity", &["target_length"], &["prednet_lengths"], &[]),
        node("Identity", &["input_states_1"], &["output_states_1"], &[]),
        node("Identity", &["input_states_2"], &["output_states_2"], &[]),
    ];
    let dec_bytes = model(
        "parakeet_dec_test",
        &dec_nodes,
        &dec_inits,
        &[
            value_info(
                "encoder_outputs",
                ELEM_FLOAT,
                &[Dim::Fixed(1), Dim::Fixed(4), Dim::Fixed(1)],
            ),
            value_info("targets", ELEM_INT32, &[Dim::Fixed(1), Dim::Fixed(1)]),
            value_info("target_length", ELEM_INT32, &[Dim::Fixed(1)]),
            value_info(
                "input_states_1",
                ELEM_FLOAT,
                &[Dim::Fixed(2), Dim::Fixed(1), Dim::Fixed(8)],
            ),
            value_info(
                "input_states_2",
                ELEM_FLOAT,
                &[Dim::Fixed(2), Dim::Fixed(1), Dim::Fixed(8)],
            ),
        ],
        &[
            value_info(
                "outputs",
                ELEM_FLOAT,
                &[Dim::Fixed(1), Dim::Fixed(1), Dim::Fixed(1), Dim::Fixed(10)],
            ),
            value_info("prednet_lengths", ELEM_INT32, &[Dim::Fixed(1)]),
            value_info(
                "output_states_1",
                ELEM_FLOAT,
                &[Dim::Fixed(2), Dim::Fixed(1), Dim::Fixed(8)],
            ),
            value_info(
                "output_states_2",
                ELEM_FLOAT,
                &[Dim::Fixed(2), Dim::Fixed(1), Dim::Fixed(8)],
            ),
        ],
    );
    fs::write(bundle_dir.join("decoder_joint-model.int8.onnx"), dec_bytes).unwrap();
}

#[test]
fn speech_catalog_locale_router_and_dtw_presets_cover_all_models() {
    let _guard = ENV_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = make_temp_dir("lite05-catalog");
    let models = list_speech_models(&tmp);
    assert_eq!(models.len(), 4);

    let parakeet = models.iter().find(|m| m.id == "parakeet_tdt").unwrap();
    assert_eq!(parakeet.license, "CC-BY-4.0");
    assert!(parakeet.commercial_use);
    assert_eq!(parakeet.language_count, 25);
    assert!(!parakeet.installed);

    let q5 = models.iter().find(|m| m.id == "whisper_turbo").unwrap();
    assert_eq!(q5.license, "MIT");
    assert!(q5.commercial_use);
    assert_eq!(q5.language_count, 99);
    assert_eq!(q5.sha256, WHISPER_TURBO_Q5_0_SHA);

    let fp16 = models
        .iter()
        .find(|m| m.id == "whisper_turbo_fp16")
        .unwrap();
    assert_eq!(fp16.sha256, WHISPER_TURBO_FP16_SHA);
    assert!(fp16.commercial_use);

    let crisper = models.iter().find(|m| m.id == "crisper_whisper").unwrap();
    assert_eq!(crisper.sha256, CRISPER_WHISPER_TURBO_FP16_SHA);
    assert!(!crisper.commercial_use);

    // Default `auto` routing: Whisper Large-v3-Turbo is the universal default across all locales
    // (including English/European) so Setup Wizard's single pre-installed model is used by default.
    assert_eq!(
        resolve_speech_engine(SpeechEngineSelector::Auto, "en-US", &tmp).unwrap(),
        SpeechModelId::WhisperTurbo
    );
    assert_eq!(
        resolve_speech_engine(SpeechEngineSelector::Auto, "fr-FR", &tmp).unwrap(),
        SpeechModelId::WhisperTurbo
    );
    assert_eq!(
        SpeechModelId::parse_download_target(Some("auto")).unwrap(),
        SpeechModelId::WhisperTurbo
    );
    assert_eq!(
        resolve_speech_engine(SpeechEngineSelector::Auto, "ja", &tmp).unwrap(),
        SpeechModelId::WhisperTurbo
    );
    assert_eq!(
        resolve_speech_engine(SpeechEngineSelector::Auto, "hi-IN", &tmp).unwrap(),
        SpeechModelId::WhisperTurbo
    );

    // If Whisper q5_0 is installed on disk, `Auto` selects WhisperTurbo even if Parakeet is also present.
    fs::write(tmp.join("ggml-large-v3-turbo-q5_0.bin"), b"stub").unwrap();
    assert_eq!(
        resolve_speech_engine(SpeechEngineSelector::Auto, "en", &tmp).unwrap(),
        SpeechModelId::WhisperTurbo
    );

    // Explicit engine rejects incompatible languages cleanly
    assert!(resolve_speech_engine(SpeechEngineSelector::ParakeetTdt, "ja", &tmp).is_err());
    assert!(resolve_speech_engine(SpeechEngineSelector::CrisperWhisper, "ja", &tmp).is_err());
    assert_eq!(
        resolve_speech_engine(SpeechEngineSelector::CrisperWhisper, "en", &tmp).unwrap(),
        SpeechModelId::CrisperWhisper
    );

    assert!(is_crisper_whisper_path(Path::new(
        "/tmp/ggml-crisperwhisper-turbo-f16.bin"
    )));

    // `runnable_speech_model_status_at` confirms ready once Whisper q5_0 is present, and
    // `ParakeetSpeechModel::open_with_ort_dirs_detailed` never masks missing ORT/files behind
    // the misleading "Activate the offline speech model before transcribing." error.
    let (ready, summary) =
        ugli_core::transcribe::headless::runnable_speech_model_status_at(&tmp, false);
    assert!(ready, "expected ready with Whisper q5_0 present: {summary}");
    let empty_dir = make_temp_dir("lite30-empty-speech");
    let (empty_ready, _) =
        ugli_core::transcribe::headless::runnable_speech_model_status_at(&empty_dir, false);
    assert!(!empty_ready);
    let parakeet_err =
        ugli_core::transcribe::parakeet::ParakeetSpeechModel::open_with_ort_dirs_detailed(
            &empty_dir,
            &[],
        )
        .err()
        .expect("empty dir must fail");
    assert!(
        !parakeet_err.contains("Activate the offline speech model"),
        "must never swallow real diagnostic into ModelMissing: {parakeet_err}"
    );
    let _ = fs::remove_dir_all(&empty_dir);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn ggml_downloader_resumes_verifies_sha256_and_enforces_non_commercial_consent() {
    let tmp = make_temp_dir("lite05-ggml-dl");
    let mirror_dir = tmp.join("mirror");
    let dest_dir = tmp.join("SpeechModels");
    fs::create_dir_all(&mirror_dir).unwrap();

    let payload: Vec<u8> = (0..65_536u32).map(|i| (i % 251) as u8).collect();
    let sha = format!("{:x}", Sha256::digest(&payload));
    let src_file = mirror_dir.join("ggml-test-turbo.bin");
    fs::write(&src_file, &payload).unwrap();

    let cancel = AtomicBool::new(false);

    // 1. Non-commercial model without `accept_non_commercial_license` is blocked immediately.
    let nc_spec = GgmlArtifactSpec {
        model_id: SpeechModelId::CrisperWhisper,
        filename: "ggml-test-turbo.bin".into(),
        bytes: payload.len() as u64,
        sha256: sha.clone(),
        url: format!("file://{}", src_file.display()),
        license: "nyra-health-non-commercial-research",
        commercial_use: false,
        allow_english_only: true,
    };
    let rejected =
        install_or_verify_ggml_model(&dest_dir, &nc_spec, false, false, &cancel, |_, _| {});
    assert!(rejected.is_err());

    // 2. Partial `.part` resume + SHA-256 verification succeeds when consented.
    fs::create_dir_all(&dest_dir).unwrap();
    fs::write(
        dest_dir.join("ggml-test-turbo.bin.part"),
        &payload[..12_345],
    )
    .unwrap();
    let mut last_progress = (0u64, 0u64);
    let installed =
        install_or_verify_ggml_model(&dest_dir, &nc_spec, true, false, &cancel, |r, t| {
            last_progress = (r, t);
        })
        .expect("resumable verified GGML install");
    assert_eq!(last_progress, (payload.len() as u64, payload.len() as u64));
    assert_eq!(fs::read(&installed).unwrap(), payload);
    assert!(!dest_dir.join("ggml-test-turbo.bin.part").exists());
    assert!(dest_dir.join("ggml-test-turbo.bin.lock").is_file());

    // 3. Tampered mirror fails SHA-256 verification and cleans up `.part`.
    let bad_dest = tmp.join("TamperedModels");
    let mut bad_spec = nc_spec.clone();
    bad_spec.sha256 = "0000000000000000000000000000000000000000000000000000000000000000".into();
    let tamper_res =
        install_or_verify_ggml_model(&bad_dest, &bad_spec, true, false, &cancel, |_, _| {});
    assert!(tamper_res.is_err());
    assert!(!bad_dest.join("ggml-test-turbo.bin").exists());
    assert!(!bad_dest.join("ggml-test-turbo.bin.part").exists());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn silent_60dbfs_video_fast_paths_without_loading_asr_model() {
    let _guard = ENV_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = make_temp_dir("lite05-silent");
    let tools_bin = locate_test_media_tools();
    let silent_mp4 = tmp.join("silent_clip.mp4");
    synthesize_video_clip(&tools_bin.ffmpeg, &silent_mp4, 1.5, false);

    let probed = tools_bin.probe(&silent_mp4, 0).expect("probe silent mp4");
    assert!(probed.source.has_audio);

    let mut project = Project::new("Silent Fast Path".into(), "en".into());
    project.canvas = ProjectCanvas::Vertical9x16;
    let src_id = probed.source.id;
    let src_fp = probed.source.file_fingerprint.clone();
    project.add_source(probed.source).unwrap();
    let mut doc = Document::empty(project);

    let cache_dir = tmp.join("Caches");
    let empty_models_dir = tmp.join("EmptySpeechModels");
    fs::create_dir_all(&empty_models_dir).unwrap();

    let res_root = repo_resources_dir();
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_root),
        speech_models_dir: Some(&empty_models_dir),
        ..ToolContext::default()
    };

    let outcome = tools::execute_with_context(
        &mut doc,
        0,
        "transcribe_media",
        &json!({
            "action": "start",
            "engine": "auto",
            "wait": true
        }),
        &ctx,
    )
    .expect("silent clip must fast-path without requiring ASR weights");

    assert!(outcome.mutated);
    assert_eq!(outcome.payload["state"], "completed");
    assert_eq!(outcome.payload["engineUsed"], "silent_fast_path");
    assert_eq!(outcome.payload["wordCount"], 0);
    assert_eq!(outcome.payload["silentSources"], 1);
    assert!(doc.words.is_empty());
    assert_eq!(doc.checkpoints.len(), 1);
    assert!(doc.checkpoints[0].complete);
    doc.validate()
        .expect("silent fast-path document must validate");

    // Verify `RCPK` peaks.bin and `silence.json` were generated and cached
    let p_cache = ProjectCache::new(&cache_dir, doc.project.id).unwrap();
    let entry = p_cache.source(src_id, &src_fp).unwrap();
    assert!(entry.peaks.is_file());
    assert!(entry.silence.is_file());
    let peaks = Peaks::read_cached(&entry.peaks, 0).expect("read cached RCPK v2 peaks");
    assert!(peaks.duration_flicks() > 0);
    let smap = SilenceMap::read_cached(&entry.silence).expect("read cached silence.json");
    assert!(is_silent_audio_envelope(&smap));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn acoustic_onset_snapper_adds_10ms_rising_edge_cushion_without_word_overlap() {
    let src_id = ugli_core::model::SourceId::new();
    let dur = Time(2 * FLICKS_PER_SECOND);
    let addr = PieceAddress {
        source_order: 0,
        index: 0,
    };

    // 200 windows (2.0s @ 10ms/window): quiet -80 dBFS except word 1 audible at 200ms..500ms (wins 20..50)
    // and word 2 audible at 520ms..800ms (wins 52..80).
    let mut loudness = vec![-80.0f32; 200];
    let mut vad = vec![0.02f32; 200];
    for i in 20..50 {
        loudness[i] = -16.0;
        vad[i] = 0.92;
    }
    for i in 52..80 {
        loudness[i] = -15.0;
        vad[i] = 0.95;
    }
    let map = SilenceMap {
        duration: dur,
        loudness_dbfs: loudness,
        vad_speech_prob: vad,
        speech_level_dbfs: -15.5,
        ranges: vec![],
    };

    // Word 1 ASR timestamp landed 20ms late at 220ms (win 22); Word 2 starts right after at 525ms.
    let w1 = Word::new(
        "Ship".into(),
        TimeRange::new(
            Time(22 * WINDOW_FLICKS),
            Time(515 * FLICKS_PER_SECOND / 1000),
        )
        .unwrap(),
        src_id,
        addr,
    );
    let w2 = Word::new(
        "fast.".into(),
        TimeRange::new(
            Time(525 * FLICKS_PER_SECOND / 1000),
            Time(800 * FLICKS_PER_SECOND / 1000),
        )
        .unwrap(),
        src_id,
        addr,
    );

    let snapped = snap_words_to_acoustic_onsets(&[w1, w2], src_id, dur, &map);
    assert_eq!(snapped.len(), 2);
    // Word 1 scans back from win 22 -> onset win 20 (200ms), plus -10ms cushion -> 190ms (win 19)!
    assert_eq!(snapped[0].range.start().0, 19 * WINDOW_FLICKS);
    // Word 2 scans back to win 52 (520ms), -10ms cushion would be 510ms, which MUST clamp to w1.end (515ms)!
    assert_eq!(snapped[1].range.start().0, snapped[0].range.end().0);
    assert!(snapped[1].range.end() > snapped[1].range.start());
}

#[test]
fn multi_container_mp4_and_webm_background_parakeet_job_commits_and_undoes() {
    let _guard = ENV_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if locate_onnxruntime_dylib(&[]).is_none() {
        eprintln!("Skipping real ORT Parakeet headless job test: ONNX Runtime dylib not present");
        return;
    }

    let tmp = make_temp_dir("lite05-e2e");
    let tools_bin = locate_test_media_tools();
    let clip1_mp4 = tmp.join("intro.mp4");
    let clip2_mkv = tmp.join("second.mkv");
    synthesize_video_clip(&tools_bin.ffmpeg, &clip1_mp4, 2.2, true);
    synthesize_video_clip(&tools_bin.ffmpeg, &clip2_mkv, 2.2, true);

    let p1 = tools_bin.probe(&clip1_mp4, 0).expect("probe mp4");
    let p2 = tools_bin.probe(&clip2_mkv, 1).expect("probe mkv");

    let mut proj = Project::new("Headless Multi-Clip".into(), "en".into());
    proj.canvas = ProjectCanvas::Vertical9x16;
    proj.add_source(p1.source).unwrap();
    proj.add_source(p2.source).unwrap();
    let doc = Document::empty(proj);

    let pkg_path = tmp.join("HeadlessE2E.ugli");
    project::save(&pkg_path, &doc).expect("save initial .ugli package");

    let models_dir = tmp.join("SpeechModels");
    write_synthetic_parakeet_bundle(&models_dir.join(PARAKEET_BUNDLE_SUBDIR));
    let cache_dir = tmp.join("Caches");
    fs::create_dir_all(&cache_dir).unwrap();
    let res_root = repo_resources_dir();
    let mcp_bin = PathBuf::from(env!("CARGO_BIN_EXE_ugli-mcp"));

    let call_mcp_raw = |tool_name: &str, arguments: Value| -> Value {
        use std::io::Write as _;
        use std::process::Stdio;
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments,
            }
        });
        let mut child = Command::new(&mcp_bin)
            .env("UGLI_SPEECH_MODELS_DIR", &models_dir)
            .env("UGLI_CACHE_DIR", &cache_dir)
            .env("UGLI_RESOURCES_DIR", &res_root)
            .env(
                "UGLI_ACTIVE_PROJECT_FILE",
                tmp.join("nonexistent_active_project.json"),
            )
            .env(
                "UGLI_LITE_ACTIVE_PROJECT_FILE",
                tmp.join("nonexistent_lite_active_project.json"),
            )
            .env(
                "UGLI_APPROVED_ROOTS",
                ugli_core::settings::paths::normalize_display_path(&tmp),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ugli-mcp");
        {
            let stdin = child.stdin.as_mut().unwrap();
            writeln!(stdin, "{req}").unwrap();
        }
        let out = child.wait_with_output().expect("wait ugli-mcp");
        assert!(out.status.success(), "ugli-mcp exited non-zero");
        let stdout = String::from_utf8(out.stdout).unwrap();
        let line = stdout
            .lines()
            .find(|l| !l.trim().is_empty())
            .expect("jsonrpc response line");
        serde_json::from_str(line).expect("parse jsonrpc")
    };

    let call_mcp_subprocess = |tool_name: &str, arguments: Value| -> Value {
        let rpc = call_mcp_raw(tool_name, arguments);
        if let Some(err) = rpc.get("error") {
            panic!("MCP error calling {tool_name}: {err}");
        }
        let text = rpc["result"]["content"][0]["text"]
            .as_str()
            .expect("mcp content text");
        serde_json::from_str(text).expect("parse tool payload json")
    };

    // First run `start` + `status` loop via `ToolContext` with `project_path: Some(&pkg_path)` so background
    // thread runs in-process and commits atomically to `HeadlessE2E.ugli`!
    let mut live_doc = project::read_committed(&pkg_path).unwrap();
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_root),
        project_path: Some(&pkg_path),
        speech_models_dir: Some(&models_dir),
        ..ToolContext::default()
    };
    let start_out = tools::execute_with_context(
        &mut live_doc,
        0,
        "transcribe_media",
        &json!({
            "action": "start",
            "engine": "parakeet_tdt",
            "language": "en"
        }),
        &ctx,
    )
    .expect("start headless speech job");
    assert_eq!(start_out.payload["state"], "running");
    let job_id = start_out.payload["jobId"].as_str().unwrap().to_owned();

    // Poll `transcribe_media(action: "status")` across process boundary via real `ugli-mcp` binary!
    let deadline = Instant::now() + Duration::from_secs(20);
    let final_status = loop {
        let parsed = call_mcp_subprocess(
            "transcribe_media",
            json!({
                "project": pkg_path.to_string_lossy(),
                "action": "status",
                "jobId": job_id
            }),
        );
        if parsed["state"] == "completed" {
            break parsed;
        }
        assert_ne!(
            parsed["state"], "failed",
            "background speech job failed: {parsed}"
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for background Parakeet job: {parsed}"
        );
        std::thread::sleep(Duration::from_millis(40));
    };

    assert_eq!(final_status["engineUsed"], "parakeet-tdt-0.6b-v3-int8");
    assert_eq!(final_status["totalSources"], 2);
    let word_count = final_status["wordCount"].as_u64().unwrap_or(0);
    assert!(
        word_count >= 4,
        "expected recognized words across both MP4 and WebM clips"
    );
    // Preview text is prompt-injection fenced via `_fence: "<untrusted_project_data/>"`
    assert_eq!(final_status["_fence"], "<untrusted_project_data/>");
    let preview_str = final_status["previewText"].as_str().unwrap_or("");
    assert!(preview_str.contains("Ship"));

    // Committed `.ugli` package on disk has bumped revision, words, sentences, and captions enabled
    let committed = project::read_committed(&pkg_path).expect("read committed .ugli");
    assert_eq!(committed.captions.agent_revision, 1);
    assert!(committed.captions.enabled);
    assert_eq!(committed.words.len() as u64, word_count);
    assert!(!committed.sentences.is_empty());
    assert!(committed.words.iter().any(|w| w.text == "um"));

    // 1-click stateless `undo` via real `ugli-mcp` subprocess reverts the transcription back to 0 words,
    // and `redo` restores it across separate MCP process invocations!
    call_mcp_subprocess("undo", json!({ "project": pkg_path.to_string_lossy() }));
    let after_undo = project::read_committed(&pkg_path).unwrap();
    assert!(after_undo.words.is_empty());

    call_mcp_subprocess("redo", json!({ "project": pkg_path.to_string_lossy() }));
    let after_redo = project::read_committed(&pkg_path).unwrap();
    assert_eq!(after_redo.words.len() as u64, word_count);

    // Also verify `list_models` without a `project` argument over `ugli-mcp` stdio
    let listed = call_mcp_subprocess("transcribe_media", json!({ "action": "list_models" }));
    assert_eq!(listed["models"].as_array().unwrap().len(), 4);

    // Omitting `project` on `start` when no active project hint exists rejects cleanly with `"Select an Ugli project."`
    let missing_proj_rpc = call_mcp_raw(
        "transcribe_media",
        json!({
            "action": "start"
        }),
    );
    let err_msg = missing_proj_rpc["error"]["message"]
        .as_str()
        .or_else(|| missing_proj_rpc["result"]["content"][0]["text"].as_str())
        .unwrap_or("");
    assert!(
        err_msg.contains("Select an Ugli project"),
        "expected Select an Ugli project, got: {missing_proj_rpc}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

struct SlowCancellableBackend {
    started: Arc<AtomicBool>,
}

impl HeadlessSpeechBackend for SlowCancellableBackend {
    fn engine_id(&self) -> String {
        "custom-test-asr".into()
    }

    fn transcribe_piece(
        &self,
        request: TranscribeRequest,
        cancel: &SpeechJobCancelHandle,
    ) -> Result<(String, Vec<WordTiming>), TranscribeError> {
        self.started.store(true, Ordering::Release);
        for _ in 0..100 {
            if cancel.is_cancelled() {
                return Err(TranscribeError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok((
            "en".into(),
            vec![WordTiming {
                speaker: None,
                confidence_permille: Some(980),
                text: "Hello.".into(),
                start_flicks: request.start_flicks + 10_000_000,
                end_flicks: (request.start_flicks + 120_000_000).min(request.end_flicks),
            }],
        ))
    }
}

#[test]
fn fence_rejects_stale_source_commit_and_cancel_validation_and_mcp_schema_pass() {
    let _guard = ENV_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = make_temp_dir("lite05-fence-cancel");
    let tools_bin = locate_test_media_tools();
    let clip_a = tmp.join("a.mp4");
    let clip_b = tmp.join("b.mp4");
    synthesize_video_clip(&tools_bin.ffmpeg, &clip_a, 1.5, true);
    synthesize_video_clip(&tools_bin.ffmpeg, &clip_b, 1.5, true);

    let pa = tools_bin.probe(&clip_a, 0).unwrap();
    let pb = tools_bin.probe(&clip_b, 1).unwrap();

    let mut proj = Project::new("Fence & Cancel".into(), "en".into());
    proj.add_source(pa.source.clone()).unwrap();
    let mut doc = Document::empty(proj);

    // 1. BackgroundJobCommitFence rejects staged transcript when project sources changed!
    let initial_hash = sources_fingerprint_hash(&doc);
    let staged = StagedHeadlessTranscript {
        fence: BackgroundJobCommitFence::new(
            Uuid::now_v7().to_string(),
            doc.project.id.as_uuid().to_string(),
            Some(0),
            &initial_hash,
        ),
        engine_used: "parakeet-tdt-0.6b-v3-int8".into(),
        detected_language: "en".into(),
        silent_sources: 0,
        total_sources: 1,
        words: vec![],
        checkpoints: vec![],
    };
    doc.cuts.add_source(&pb.source).unwrap();
    doc.project.add_source(pb.source).unwrap();
    let stale_err = apply_staged_transcript_to_document(&mut doc, 1, &staged, false)
        .expect_err("stale source hash must reject background commit");
    assert_eq!(stale_err.code, "stale_revision");
    assert!(doc.words.is_empty());

    // 2. Validation rollback: invalid arguments leave `doc` completely untouched.
    let snapshot_before = format!("{:?}", doc);
    let bad_err = tools::execute_on_document(
        &mut doc,
        1,
        "transcribe_media",
        &json!({
            "action": "start",
            "engine": "nonexistent_engine"
        }),
    )
    .expect_err("unknown engine must fail validation");
    assert_eq!(bad_err.code, "invalid_arguments");
    assert_eq!(format!("{:?}", doc), snapshot_before);

    // 3. Cancellation aborts an in-flight background job cleanly.
    let started = Arc::new(AtomicBool::new(false));
    let started_clone = Arc::clone(&started);
    set_custom_speech_backend_hook(Some(Arc::new(move || {
        Ok(Arc::new(SlowCancellableBackend {
            started: Arc::clone(&started_clone),
        }))
    })));
    let cache_dir = tmp.join("Caches");
    let res_root = repo_resources_dir();
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_root),
        ..ToolContext::default()
    };
    let launched = tools::execute_with_context(
        &mut doc,
        1,
        "transcribe_media",
        &json!({ "action": "start", "engine": "parakeet_tdt" }),
        &ctx,
    )
    .expect("launch cancellable job");
    let cancel_job_id = launched.payload["jobId"].as_str().unwrap().to_owned();

    let wait_start = Instant::now() + Duration::from_secs(10);
    while !started.load(Ordering::Acquire) && Instant::now() < wait_start {
        std::thread::sleep(Duration::from_millis(20));
    }
    let cancel_out = tools::execute_with_context(
        &mut doc,
        1,
        "transcribe_media",
        &json!({ "action": "cancel", "jobId": cancel_job_id }),
        &ctx,
    )
    .expect("request job cancellation");
    assert_eq!(cancel_out.payload["state"], "cancelling");

    let wait_done = Instant::now() + Duration::from_secs(5);
    let final_cancel = loop {
        let st = tools::execute_with_context(
            &mut doc,
            1,
            "transcribe_media",
            &json!({ "action": "status", "jobId": cancel_job_id }),
            &ctx,
        )
        .unwrap();
        if st.payload["state"] == "cancelled" {
            break st.payload;
        }
        assert!(
            Instant::now() < wait_done,
            "job did not transition to cancelled"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(final_cancel["state"], "cancelled");
    set_custom_speech_backend_hook(None);

    // 4. Plain-English step labels & WhisperTranscriber construction
    assert_eq!(
        plain_english_step_label("transcribe_media", &json!({"action": "start"}), None),
        "Transcribed media audio"
    );
    assert_eq!(
        plain_english_step_label("transcribe_media", &json!({"action": "list_models"}), None),
        "Checked offline speech models"
    );
    let _ = std::any::type_name::<WhisperTranscriber>();

    // 5. Security: `baseUrl` is rejected as an unknown argument (no LLM SSRF/exfiltration vector)
    let ssrf_attempt = tools::execute_on_document(
        &mut doc,
        1,
        "transcribe_media",
        &json!({
            "action": "download_model",
            "engine": "whisper_turbo",
            "baseUrl": "https://attacker.example.com/exfil"
        }),
    )
    .expect_err("LLM-supplied baseUrl must be rejected");
    assert_eq!(ssrf_attempt.code, "invalid_arguments");

    // 6. Chained `import_media` -> `transcribe_media(silent)` -> `undo` -> `undo` restores checkpoints & sources
    let mut chain_proj = Project::new("Chained Undo".into(), "en".into());
    chain_proj.add_source(pa.source.clone()).unwrap();
    let mut chain_doc = Document::empty(chain_proj);
    let clip_c = tmp.join("silent_c.mp4");
    synthesize_video_clip(&tools_bin.ffmpeg, &clip_c, 1.2, false);
    tools::execute_with_context(
        &mut chain_doc,
        0,
        "import_media",
        &json!({
            "path": clip_c.to_string_lossy(),
            "role": "primary"
        }),
        &ctx,
    )
    .expect("import second primary clip");
    assert_eq!(chain_doc.project.sources().len(), 2);

    // Make clip_a silent too by running custom 0-word backend so transcription populates checkpoints for both clips
    set_custom_speech_backend_hook(Some(Arc::new(|| {
        struct EmptyBackend;
        impl HeadlessSpeechBackend for EmptyBackend {
            fn engine_id(&self) -> String {
                "empty-test".into()
            }
            fn transcribe_piece(
                &self,
                _: TranscribeRequest,
                _: &SpeechJobCancelHandle,
            ) -> Result<(String, Vec<WordTiming>), TranscribeError> {
                Ok(("en".into(), vec![]))
            }
        }
        Ok(Arc::new(EmptyBackend))
    })));
    tools::execute_with_context(
        &mut chain_doc,
        1,
        "transcribe_media",
        &json!({ "action": "start", "engine": "parakeet_tdt", "wait": true }),
        &ctx,
    )
    .expect("transcribe 2-source project");
    set_custom_speech_backend_hook(None);
    assert_eq!(chain_doc.checkpoints.len(), 2);

    tools::execute_with_context(&mut chain_doc, 2, "undo", &json!({}), &ctx)
        .expect("undo transcription");
    assert!(chain_doc.checkpoints.is_empty());

    tools::execute_with_context(&mut chain_doc, 3, "undo", &json!({}), &ctx)
        .expect("undo import_media after undoing transcription");
    assert_eq!(chain_doc.project.sources().len(), 1);
    chain_doc.validate().unwrap();

    // 7. MCP tool schema exposure, zero `baseUrl`, & zero new `fc_*` prefixes
    let mcp = agent_server::mcp_tools();
    let spec = mcp
        .iter()
        .find(|t| t["name"] == "transcribe_media")
        .expect("transcribe_media must be published in agent_server::mcp_tools()");
    assert_eq!(spec["inputSchema"]["type"], "object");
    assert!(spec["inputSchema"]["properties"].get("baseUrl").is_none());
    let fc_tools: Vec<&str> = mcp
        .iter()
        .filter_map(|t| t["name"].as_str())
        .filter(|n| n.starts_with("fc_"))
        .collect();
    // Only the 7 historical legacy caption tools exist; zero new `fc_*` prefixes added.
    assert_eq!(fc_tools.len(), 7);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn lite34_async_start_fail_fast_and_status_wait_true() {
    let _guard = ENV_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_custom_speech_backend_hook(None);

    let tools_bin = locate_test_media_tools();
    let tmp = make_temp_dir("lite34-failfast-wait");
    let clip_path = tmp.join("spoken.mp4");
    synthesize_video_clip(&tools_bin.ffmpeg, &clip_path, 1.5, true);
    let probed = tools_bin.probe(&clip_path, 0).expect("probe spoken clip");
    let mut project = Project::new("FailFast Wait Test".into(), "en".into());
    project.add_source(probed.source).unwrap();
    let mut doc = Document::empty(project);

    let cache_dir = tmp.join("Caches");
    let empty_models_dir = tmp.join("EmptyModels");
    fs::create_dir_all(&empty_models_dir).unwrap();
    let res_root = repo_resources_dir();
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_root),
        speech_models_dir: Some(&empty_models_dir),
        ..ToolContext::default()
    };

    // 1. Issue #1 polish: async `start` (`wait: false`) fails fast with `conflict` when no
    // runnable offline speech model is installed instead of returning `state: "running"`.
    let fail_fast = tools::execute_with_context(
        &mut doc,
        0,
        "transcribe_media",
        &json!({ "action": "start", "engine": "auto", "wait": false }),
        &ctx,
    )
    .expect_err("async start without installed model must fail fast");
    assert_eq!(fail_fast.code, "conflict");

    // 2. Issue #13: `status` with `wait: true` blocks until the background worker completes and
    // returns `state: "completed"` on the very first call!
    set_custom_speech_backend_hook(Some(Arc::new(|| {
        struct DelayedBackend;
        impl HeadlessSpeechBackend for DelayedBackend {
            fn engine_id(&self) -> String {
                "delayed-test".into()
            }
            fn transcribe_piece(
                &self,
                _: TranscribeRequest,
                _: &SpeechJobCancelHandle,
            ) -> Result<(String, Vec<WordTiming>), TranscribeError> {
                std::thread::sleep(std::time::Duration::from_millis(250));
                Ok((
                    "en".into(),
                    vec![WordTiming {
                        text: "Ready".into(),
                        start_flicks: FLICKS_PER_SECOND / 5,
                        end_flicks: (FLICKS_PER_SECOND * 3) / 5,
                        confidence_permille: Some(990),
                        speaker: Some(0),
                    }],
                ))
            }
        }
        Ok(Arc::new(DelayedBackend))
    })));

    let started = tools::execute_with_context(
        &mut doc,
        0,
        "transcribe_media",
        &json!({ "action": "start", "engine": "auto", "wait": false }),
        &ctx,
    )
    .expect("start delayed job");
    assert_eq!(started.payload["state"], "running");
    let job_id = started.payload["jobId"].as_str().unwrap().to_owned();

    let waited = tools::execute_with_context(
        &mut doc,
        0,
        "transcribe_media",
        &json!({
            "action": "status",
            "jobId": job_id,
            "wait": true,
            "waitUpToMs": 10_000
        }),
        &ctx,
    )
    .expect("status with wait: true");
    assert_eq!(
        waited.payload["state"], "completed",
        "status(wait: true) must wait for completion instead of returning running: {}",
        waited.payload
    );
    assert_eq!(waited.payload["wordCount"], 1);

    set_custom_speech_backend_hook(None);
    let _ = fs::remove_dir_all(&tmp);
}

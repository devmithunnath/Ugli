//! Integration tests for `LITE-04` — NVIDIA `Parakeet-TDT-0.6B-v3` Cross-Platform Speech Engine (`ort`):
//! 1. 25-language locale routing (`supports_parakeet_locale`), Windows/POSIX `file://` URI handling,
//!    immutable upstream commit manifest (`8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce`), and `<= 30s`
//!    FastConformer window capping (`speech_windows_16k`).
//! 2. Pure-Rust `128`-bin Slaney Log-Mel spectrogram extraction (`[1, 128, 6000]` for 60s @ 16 kHz).
//! 3. Crash-resumable `.part` download + SHA-256 verification + tamper rejection (`install_or_verify_parakeet_bundle`).
//! 4. End-to-end real ONNX Runtime (`ort::session::Session`) `128`-bin encoder + name-bound 4-output
//!    TDT `decoder_joint` (with `"prednet_lengths"` at output index `1` and stateful `"output_states_1"` /
//!    `"output_states_2"` at indices `2`/`3`) over a 60-second `16 kHz` WAV fixture in `< 3.0s` on CPU
//!    via `TranscriptionHost`, plus async `TranscriptionCancellation::cancel()` propagation.

use futures_executor::block_on;
use std::{
    f32::consts::PI,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::Instant,
};
use ugli_core::{
    onnx_runtime::locate_onnxruntime_dylib,
    time::FLICKS_PER_SECOND,
    transcribe::{
        TranscribeError, TranscribeRequest, Transcriber, TranscriptionCancellation,
        TranscriptionHost,
        parakeet::{
            DEFAULT_PARAKEET_MEL_BINS, MAX_PARAKEET_WINDOW_SAMPLES, PARAKEET_ENCODER_FRAME_FLICKS,
            PARAKEET_ENGINE_ID, PARAKEET_SUPPORTED_LANGUAGES, PARAKEET_UPSTREAM_REVISION,
            ParakeetArtifactFile, ParakeetBundleSpec, ParakeetInstallError, ParakeetSpeechModel,
            ParakeetTranscriber, TdtTokenSpan, cap_conformer_windows_16k,
            extract_parakeet_log_mel_128, file_url_to_local_path,
            install_or_verify_parakeet_bundle, is_spoken_filler_word, sha256_file_hex,
            speech_windows_16k, supports_parakeet_locale, tdt_tokens_to_word_timings,
            verify_parakeet_bundle,
        },
    },
};
use uuid::Uuid;

// Minimal zero-dependency protobuf helpers to synthesize valid ONNX `ModelProto` graphs (`ir_version = 8`, `opset = 17`)
// matching the exact `128`-Mel + 4-output NeMo TDT signature (`outputs`, `prednet_lengths`, `output_states_1`, `output_states_2`).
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
        let mut tensor_ty = Vec::new();
        field_varint(&mut tensor_ty, 1, elem_type);
        field_bytes(&mut tensor_ty, 2, &shape);
        let mut ty_proto = Vec::new();
        field_bytes(&mut ty_proto, 1, &tensor_ty);
        let mut vi = Vec::new();
        field_str(&mut vi, 1, name);
        field_bytes(&mut vi, 2, &ty_proto);
        vi
    }

    pub fn tensor_i64(name: &str, dims: &[u64], values: &[i64]) -> Vec<u8> {
        let mut t = Vec::new();
        for &d in dims {
            field_varint(&mut t, 1, d);
        }
        field_varint(&mut t, 2, ELEM_INT64);
        field_str(&mut t, 8, name);
        let mut raw = Vec::with_capacity(values.len() * 8);
        for &v in values {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        field_bytes(&mut t, 9, &raw);
        t
    }

    pub fn tensor_f32(name: &str, dims: &[u64], values: &[f32]) -> Vec<u8> {
        let mut t = Vec::new();
        for &d in dims {
            field_varint(&mut t, 1, d);
        }
        field_varint(&mut t, 2, ELEM_FLOAT);
        field_str(&mut t, 8, name);
        let mut raw = Vec::with_capacity(values.len() * 4);
        for &v in values {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        field_bytes(&mut t, 9, &raw);
        t
    }

    pub fn node(op_type: &str, name: &str, inputs: &[&str], outputs: &[&str]) -> Vec<u8> {
        let mut n = Vec::new();
        for &inp in inputs {
            field_str(&mut n, 1, inp);
        }
        for &out in outputs {
            field_str(&mut n, 2, out);
        }
        field_str(&mut n, 3, name);
        field_str(&mut n, 4, op_type);
        n
    }

    pub fn build_model(
        graph_name: &str,
        inputs: &[Vec<u8>],
        outputs: &[Vec<u8>],
        initializers: &[Vec<u8>],
        nodes: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut g = Vec::new();
        for n in nodes {
            field_bytes(&mut g, 1, n);
        }
        field_str(&mut g, 2, graph_name);
        for init in initializers {
            field_bytes(&mut g, 5, init);
        }
        for inp in inputs {
            field_bytes(&mut g, 11, inp);
        }
        for out in outputs {
            field_bytes(&mut g, 12, out);
        }

        let mut opset = Vec::new();
        field_str(&mut opset, 1, "");
        field_varint(&mut opset, 2, 17);

        let mut m = Vec::new();
        field_varint(&mut m, 1, 8); // ir_version = 8
        field_bytes(&mut m, 7, &g);
        field_bytes(&mut m, 8, &opset);
        m
    }
}

/// Synthesizes a `128`-Mel FastConformer-compatible ONNX encoder:
/// `audio_signal: [1, 128, T]`, `length: [1]` -> `outputs: [1, 128, ceil(T/8)]`, `encoded_lengths: [1]`.
fn synthesize_test_parakeet_encoder_onnx() -> Vec<u8> {
    use onnx_proto::*;
    let inputs = vec![
        value_info(
            "audio_signal",
            ELEM_FLOAT,
            &[Dim::Fixed(1), Dim::Fixed(128), Dim::Param("T")],
        ),
        value_info("length", ELEM_INT64, &[Dim::Fixed(1)]),
    ];
    let outputs = vec![
        value_info(
            "outputs",
            ELEM_FLOAT,
            &[Dim::Fixed(1), Dim::Fixed(128), Dim::Param("T_enc")],
        ),
        value_info("encoded_lengths", ELEM_INT64, &[Dim::Fixed(1)]),
    ];
    let inits = vec![
        tensor_i64("slice_starts", &[1], &[0]),
        tensor_i64("slice_ends", &[1], &[99_999_999]),
        tensor_i64("slice_axes", &[1], &[2]),
        tensor_i64("slice_steps", &[1], &[8]),
        tensor_i64("seven", &[1], &[7]),
        tensor_i64("eight", &[1], &[8]),
    ];
    let nodes = vec![
        node(
            "Slice",
            "subsample_8x",
            &[
                "audio_signal",
                "slice_starts",
                "slice_ends",
                "slice_axes",
                "slice_steps",
            ],
            &["outputs"],
        ),
        node("Add", "len_plus_7", &["length", "seven"], &["len_padded"]),
        node(
            "Div",
            "len_div_8",
            &["len_padded", "eight"],
            &["encoded_lengths"],
        ),
    ];
    build_model(
        "parakeet_encoder_128_test",
        &inputs,
        &outputs,
        &inits,
        &nodes,
    )
}

/// Synthesizes a stateful 4-output NeMo TDT `decoder_joint` ONNX model matching upstream
/// `decoder_joint-model.int8.onnx`:
/// - Inputs: `encoder_outputs` (`[1, 128, 1]`), `targets` (`[1, 1]`, `INT32`),
///   `target_length` (`[1]`, `INT32`), `input_states_1` (`[1, 1, 1]`), `input_states_2` (`[1, 1, 1]`)
/// - Outputs: `[0] "outputs"` (`[1, 1, 1, 14]`), **`[1] "prednet_lengths"` (`INT32` `[1]`)**,
///   `[2] "output_states_1"` (`[1, 1, 1]`), `[3] "output_states_2"` (`[1, 1, 1]`).
/// - Step progression is driven directly by `Cast(input_states_1 -> INT32)` indexing `logit_table`!
///   If `"output_states_1"` at output index `2` were ever misread from index `1` (`prednet_lengths`),
///   `state1` would freeze at `0` and loop forever instead of advancing through tokens `0..7 -> <blk>`!
fn synthesize_test_parakeet_decoder_joint_onnx() -> (Vec<u8>, String) {
    use onnx_proto::*;
    let vocab_lines = [
        "▁Hello, 0",
        "▁um, 1",
        "▁this 2",
        "▁is 3",
        "▁uh 4",
        "▁Ugli 5",
        "▁Lite 6",
        "! 7",
        "<blk> 8",
    ]
    .join("\n");

    let inputs = vec![
        value_info(
            "encoder_outputs",
            ELEM_FLOAT,
            &[Dim::Fixed(1), Dim::Fixed(128), Dim::Fixed(1)],
        ),
        value_info("targets", ELEM_INT32, &[Dim::Fixed(1), Dim::Fixed(1)]),
        value_info("target_length", ELEM_INT32, &[Dim::Fixed(1)]),
        value_info(
            "input_states_1",
            ELEM_FLOAT,
            &[Dim::Fixed(1), Dim::Fixed(1), Dim::Fixed(1)],
        ),
        value_info(
            "input_states_2",
            ELEM_FLOAT,
            &[Dim::Fixed(1), Dim::Fixed(1), Dim::Fixed(1)],
        ),
    ];
    let outputs = vec![
        value_info(
            "outputs",
            ELEM_FLOAT,
            &[Dim::Fixed(1), Dim::Fixed(1), Dim::Fixed(1), Dim::Fixed(14)],
        ),
        value_info("prednet_lengths", ELEM_INT32, &[Dim::Fixed(1)]),
        value_info(
            "output_states_1",
            ELEM_FLOAT,
            &[Dim::Fixed(1), Dim::Fixed(1), Dim::Fixed(1)],
        ),
        value_info(
            "output_states_2",
            ELEM_FLOAT,
            &[Dim::Fixed(1), Dim::Fixed(1), Dim::Fixed(1)],
        ),
    ];
    let mut expected_s1_for_target = vec![0.0_f32; 9];
    // When `targets == 8` (initial `<blk>`), `input_states_1` MUST be `0.0`.
    // When `targets == 0`, `input_states_1` MUST be `1.0` (`output_states_1` from step 0!).
    // When `targets == k` (`0..=7`), `input_states_1` MUST be `(k + 1) as f32`!
    for (k, slot) in expected_s1_for_target.iter_mut().enumerate().take(8) {
        *slot = (k + 1) as f32;
    }
    expected_s1_for_target[8] = 0.0;

    let mut target_table = vec![-6.0_f32; 9 * 14];
    let by_target: [(usize, usize); 9] = [
        (1, 2), // target 0 -> emit 1 (dur 2)
        (2, 1), // target 1 -> emit 2 (dur 1)
        (3, 1), // target 2 -> emit 3 (dur 1)
        (4, 2), // target 3 -> emit 4 (dur 2)
        (5, 2), // target 4 -> emit 5 (dur 2)
        (6, 1), // target 5 -> emit 6 (dur 1)
        (7, 2), // target 6 -> emit 7 (dur 2)
        (8, 4), // target 7 -> emit 8 `<blk>` (dur 4)
        (0, 2), // target 8 `<blk>` -> emit 0 (dur 2)
    ];
    for (tgt, (next_tok, dur_idx)) in by_target.into_iter().enumerate() {
        let base = tgt * 14;
        target_table[base + next_tok] = 9.5;
        target_table[base + 9 + dur_idx] = 8.0;
    }
    // Penalty mask `[1, 1, 1, 14]`: `+100.0` on token `8` (`<blk>`) and `dur=4` (`index 13`) whenever `(state1 - expected_s1)^2 > 0`!
    let mut blank_boost = vec![0.0_f32; 14];
    blank_boost[8] = 100.0;
    blank_boost[13] = 100.0;

    let inits = vec![
        tensor_f32("target_table", &[9, 1, 14], &target_table),
        tensor_f32("expected_s1_table", &[9], &expected_s1_for_target),
        tensor_f32("blank_boost", &[1, 1, 1, 14], &blank_boost),
        tensor_f32("one_step", &[1, 1, 1], &[1.0]),
        tensor_i64("zero_start", &[1], &[0]),
        tensor_i64("one_end", &[1], &[1]),
        tensor_i64("ch_axis", &[1], &[1]),
        tensor_f32("zero_scale", &[1, 1, 1], &[0.0]),
    ];
    let nodes = vec![
        node(
            "Gather",
            "lookup_logits",
            &["target_table", "targets"],
            &["base_logits"],
        ),
        node(
            "Gather",
            "lookup_expected_s1",
            &["expected_s1_table", "targets"],
            &["exp_s1_2d"],
        ),
        node(
            "Sub",
            "s1_diff",
            &["input_states_1", "exp_s1_2d"],
            &["s1_err"],
        ),
        node("Mul", "s1_err_sq", &["s1_err", "s1_err"], &["s1_sq"]),
        node(
            "Mul",
            "s2_check",
            &["input_states_2", "input_states_2"],
            &["s2_sq"],
        ),
        node("Add", "tot_err", &["s1_sq", "s2_sq"], &["state_err"]),
        node(
            "Mul",
            "penalty_vec",
            &["blank_boost", "state_err"],
            &["state_penalty"],
        ),
        node(
            "Slice",
            "enc_ch0",
            &["encoder_outputs", "zero_start", "one_end", "ch_axis"],
            &["enc_first"],
        ),
        node(
            "Mul",
            "enc_zero",
            &["enc_first", "zero_scale"],
            &["enc_bias"],
        ),
        node(
            "Add",
            "logits_plus_pen",
            &["base_logits", "state_penalty"],
            &["penalized_logits"],
        ),
        node(
            "Add",
            "combine_enc",
            &["penalized_logits", "enc_bias"],
            &["outputs"],
        ),
        node(
            "Identity",
            "copy_pred_len",
            &["target_length"],
            &["prednet_lengths"],
        ),
        node(
            "Add",
            "advance_s1",
            &["input_states_1", "one_step"],
            &["output_states_1"],
        ),
        node(
            "Identity",
            "copy_s2",
            &["input_states_2"],
            &["output_states_2"],
        ),
    ];
    let onnx = build_model(
        "parakeet_decoder_joint_4out_test",
        &inputs,
        &outputs,
        &inits,
        &nodes,
    );
    (onnx, vocab_lines)
}

fn write_16k_mono_wav(path: &Path, samples: &[i16]) {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let mut f = File::create(path).expect("create wav");
    f.write_all(b"RIFF").unwrap();
    f.write_all(&riff_size.to_le_bytes()).unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16_u32.to_le_bytes()).unwrap();
    f.write_all(&1_u16.to_le_bytes()).unwrap();
    f.write_all(&1_u16.to_le_bytes()).unwrap();
    f.write_all(&16_000_u32.to_le_bytes()).unwrap();
    f.write_all(&32_000_u32.to_le_bytes()).unwrap();
    f.write_all(&2_u16.to_le_bytes()).unwrap();
    f.write_all(&16_u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data_bytes.to_le_bytes()).unwrap();
    let mut raw = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        raw.extend_from_slice(&s.to_le_bytes());
    }
    f.write_all(&raw).unwrap();
}

#[test]
fn locale_routing_manifest_hashes_windows_file_uri_30s_window_cap_and_128_bin_log_mel() {
    assert_eq!(PARAKEET_SUPPORTED_LANGUAGES.len(), 25);
    for supported in [
        "en", "en-US", "de-DE", "fr_FR", "es", "uk", "nb-NO", "auto", "",
    ] {
        assert!(supports_parakeet_locale(supported));
    }
    for whisper_only in ["ja", "ja-JP", "zh-CN", "ko", "hi-IN", "ar"] {
        assert!(!supports_parakeet_locale(whisper_only));
    }
    assert!(is_spoken_filler_word("um,"));
    assert!(is_spoken_filler_word("Uh"));
    assert!(!is_spoken_filler_word("umbrella"));

    // Verify immutable upstream commit SHA & 4 verified files (`encoder`, `decoder_joint`, `nemo128`, `vocab`)
    let default_spec = ParakeetBundleSpec::default_int8();
    assert_eq!(default_spec.files.len(), 4);
    for f in &default_spec.files {
        assert!(
            f.url.contains(PARAKEET_UPSTREAM_REVISION),
            "expected immutable commit SHA in URL `{}`",
            f.url
        );
        assert_eq!(f.sha256.len(), 64);
    }
    assert_eq!(default_spec.files[0].size_bytes, 652_183_999);
    assert_eq!(default_spec.files[1].size_bytes, 18_202_004);
    assert_eq!(default_spec.files[2].file_name, "nemo128.onnx");
    assert_eq!(default_spec.files[2].size_bytes, 139_764);
    assert_eq!(default_spec.files[3].size_bytes, 93_939);

    // Verify Windows `file:///C:/...` vs POSIX `file:///tmp/...` URI conversion
    assert_eq!(
        file_url_to_local_path("file:///C:/Users/Creator/model.onnx"),
        Some(PathBuf::from("C:/Users/Creator/model.onnx"))
    );
    assert_eq!(
        file_url_to_local_path("file:///tmp/parakeet/vocab.txt"),
        Some(PathBuf::from("/tmp/parakeet/vocab.txt"))
    );
    assert_eq!(file_url_to_local_path("https://huggingface.co/x"), None);

    // Verify `cap_conformer_windows_16k` & `speech_windows_16k` hard `<= 30s` cap on 75s of continuous audio (zero `O(T^2)` OOM!)
    let sr = 16_000_usize;
    let continuous_75s: Vec<f32> = (0..(75 * sr))
        .map(|i| 0.20 * (2.0 * PI * 440.0 * (i as f32 / sr as f32)).sin())
        .collect();
    let single_span = std::iter::once(0..continuous_75s.len()).collect();
    let capped_windows = cap_conformer_windows_16k(&continuous_75s, single_span);
    assert_eq!(
        capped_windows.len(),
        3,
        "expected 3 bounded <=30s windows for 75s continuous span, got {capped_windows:?}"
    );
    assert_eq!(capped_windows[0].start, 0);
    assert_eq!(capped_windows[2].end, continuous_75s.len());
    for w in capped_windows
        .iter()
        .chain(speech_windows_16k(&continuous_75s).iter())
    {
        assert!(
            w.len() <= MAX_PARAKEET_WINDOW_SAMPLES,
            "window {w:?} exceeded 30s MAX_PARAKEET_WINDOW_SAMPLES"
        );
    }

    // Verify 60s @ 16 kHz `128`-bin Log-Mel extraction speed & normalization
    let pcm_60s = &continuous_75s[..(60 * sr)];
    let t0 = Instant::now();
    let (mel, frames) = extract_parakeet_log_mel_128(pcm_60s);
    let mel_ms = t0.elapsed().as_millis();
    assert_eq!(frames, 6000);
    assert_eq!(mel.len(), DEFAULT_PARAKEET_MEL_BINS * 6000);
    assert!(mel.iter().all(|v| v.is_finite()));
    assert!(
        mel_ms < 1500,
        "expected 60s 128-bin Log-Mel extraction in < 1500ms, took {mel_ms}ms"
    );

    let row20 = &mel[20 * frames..21 * frames];
    let mean20 = row20.iter().sum::<f32>() / (frames as f32);
    assert!(mean20.abs() < 1e-3);

    // Verify SentencePiece `▁` subword joining + filler & punctuation retention
    let vocab: Vec<String> = ["▁Ship", "ping", ",", "▁um,", "▁fast", "!", "<blk>"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let spans = vec![
        TdtTokenSpan {
            token_id: 0,
            start_frame: 1,
            end_frame: 3,
            confidence_permille: 920,
        },
        TdtTokenSpan {
            token_id: 1,
            start_frame: 3,
            end_frame: 5,
            confidence_permille: 940,
        },
        TdtTokenSpan {
            token_id: 2,
            start_frame: 5,
            end_frame: 6,
            confidence_permille: 960,
        },
        TdtTokenSpan {
            token_id: 3,
            start_frame: 7,
            end_frame: 9,
            confidence_permille: 890,
        },
        TdtTokenSpan {
            token_id: 4,
            start_frame: 10,
            end_frame: 12,
            confidence_permille: 950,
        },
        TdtTokenSpan {
            token_id: 5,
            start_frame: 12,
            end_frame: 13,
            confidence_permille: 970,
        },
    ];
    let words = tdt_tokens_to_word_timings(&spans, &vocab, 6, 0, 5 * FLICKS_PER_SECOND);
    let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(texts, vec!["Shipping,", "um,", "fast!"]);
    assert_eq!(words[0].start_flicks, PARAKEET_ENCODER_FRAME_FLICKS);
}

#[test]
fn resumable_sha256_installer_4output_tdt_ort_60s_transcription_and_cancellation() {
    let work_dir = std::env::temp_dir().join(format!("ugli-lite04-parakeet-{}", Uuid::now_v7()));
    let mirror_dir = work_dir.join("mirror");
    let install_dir = work_dir.join("SpeechModels/parakeet-tdt-0.6b-v3-int8");
    fs::create_dir_all(&mirror_dir).unwrap();

    let enc_bytes = synthesize_test_parakeet_encoder_onnx();
    let (dec_bytes, vocab_text) = synthesize_test_parakeet_decoder_joint_onnx();

    let mirror_enc = mirror_dir.join("encoder-model.int8.onnx");
    let mirror_dec = mirror_dir.join("decoder_joint-model.int8.onnx");
    let mirror_voc = mirror_dir.join("vocab.txt");
    fs::write(&mirror_enc, &enc_bytes).unwrap();
    fs::write(&mirror_dec, &dec_bytes).unwrap();
    fs::write(&mirror_voc, vocab_text.as_bytes()).unwrap();

    let (enc_sha, enc_len) = sha256_file_hex(&mirror_enc).unwrap();
    let (dec_sha, dec_len) = sha256_file_hex(&mirror_dec).unwrap();
    let (voc_sha, voc_len) = sha256_file_hex(&mirror_voc).unwrap();

    let spec = ParakeetBundleSpec {
        model_id: PARAKEET_ENGINE_ID.to_owned(),
        files: vec![
            ParakeetArtifactFile {
                file_name: "encoder-model.int8.onnx".into(),
                url: format!("file://{}", mirror_enc.display()),
                sha256: enc_sha.clone(),
                size_bytes: enc_len,
            },
            ParakeetArtifactFile {
                file_name: "decoder_joint-model.int8.onnx".into(),
                url: format!("file://{}", mirror_dec.display()),
                sha256: dec_sha,
                size_bytes: dec_len,
            },
            ParakeetArtifactFile {
                file_name: "vocab.txt".into(),
                url: format!("file://{}", mirror_voc.display()),
                sha256: voc_sha,
                size_bytes: voc_len,
            },
        ],
    };

    // 1. Pre-populate a partial `.part` file (first 48 bytes) to verify crash-resumable download!
    fs::create_dir_all(&install_dir).unwrap();
    let partial_part = install_dir.join(format!("encoder-model.int8.onnx.{}.part", &enc_sha[..12]));
    fs::write(&partial_part, &enc_bytes[..48]).unwrap();

    let mut progress_events = Vec::new();
    let mut cb = |done: u64, total: u64| progress_events.push((done, total));
    install_or_verify_parakeet_bundle(&install_dir, &spec, None, Some(&mut cb))
        .expect("resumable SHA-256 install succeeds");
    assert!(!partial_part.exists());
    assert!(install_dir.join("parakeet-active.json").is_file());
    verify_parakeet_bundle(&install_dir, &spec).expect("bundle passes SHA-256 verification");

    // 2. Verify tampered SHA-256 fails closed without clobbering existing verified file!
    let corrupt_src = mirror_dir.join("corrupt-encoder.onnx");
    let mut bad_bytes = enc_bytes.clone();
    bad_bytes[10] ^= 0xFF;
    fs::write(&corrupt_src, &bad_bytes).unwrap();
    let mut tampered_spec = spec.clone();
    tampered_spec.files[0].url = format!("file://{}", corrupt_src.display());
    tampered_spec.files[0].sha256 =
        "0000000000000000000000000000000000000000000000000000000000000000".into();
    let err = install_or_verify_parakeet_bundle(&install_dir, &tampered_spec, None, None)
        .expect_err("tampered download must fail SHA-256 verification");
    assert!(matches!(
        err,
        ParakeetInstallError::VerificationFailed { .. }
    ));
    verify_parakeet_bundle(&install_dir, &spec)
        .expect("existing active bundle preserved after failed verification");

    // 3. Execute real ONNX Runtime (`ort`) end-to-end transcription on a 60-second `16 kHz` WAV fixture!
    assert!(locate_onnxruntime_dylib(&[]).is_some());
    let model = ParakeetSpeechModel::open(&install_dir).expect("Parakeet ONNX sessions open");
    let transcriber = ParakeetTranscriber::new(model.clone());
    assert_eq!(transcriber.engine_id(), PARAKEET_ENGINE_ID);

    // Pure digital silence (`4s`) MUST emit 0 hallucinated words
    let silent_wav = work_dir.join("silent_4s.wav");
    write_16k_mono_wav(&silent_wav, &vec![0_i16; 4 * 16_000]);
    let silent_words = model
        .transcribe_request(
            &TranscribeRequest {
                audio_path: silent_wav.to_string_lossy().into_owned(),
                start_flicks: 0,
                end_flicks: 4 * FLICKS_PER_SECOND,
                locale: "en-US".into(),
            },
            None,
        )
        .unwrap();
    assert!(silent_words.is_empty());

    // Synthesize 60-second `16 kHz` steady 440 Hz tone fixture (Silero VAD peak < 0.45 -> falls back to
    // continuous windowing and splits into `2` bounded `<= 30s` windows, testing full 4-output stateful TDT!)
    let sr = 16_000_usize;
    let samples_60s: Vec<i16> = (0..(60 * sr))
        .map(|idx| {
            let sec = idx as f32 / sr as f32;
            (0.30 * (2.0 * PI * 440.0 * sec).sin() * 24_000.0) as i16
        })
        .collect();
    let speech_60s_wav = work_dir.join("talking_head_60s.wav");
    write_16k_mono_wav(&speech_60s_wav, &samples_60s);

    let host = TranscriptionHost::default();
    host.register(transcriber)
        .expect("register ParakeetTranscriber");

    // Verify pre-cancelled `TranscriptionCancellation` aborts immediately
    let pre_cancelled = TranscriptionCancellation::new();
    pre_cancelled.cancel();
    let cancelled_res = block_on(host.transcribe(
        TranscribeRequest {
            audio_path: speech_60s_wav.to_string_lossy().into_owned(),
            start_flicks: 0,
            end_flicks: 60 * FLICKS_PER_SECOND,
            locale: "en-US".into(),
        },
        &pre_cancelled,
    ));
    assert_eq!(cancelled_res, Err(TranscribeError::Cancelled));

    let cancel = TranscriptionCancellation::new();
    let started = Instant::now();
    let words = block_on(host.transcribe(
        TranscribeRequest {
            audio_path: speech_60s_wav.to_string_lossy().into_owned(),
            start_flicks: 0,
            end_flicks: 60 * FLICKS_PER_SECOND,
            locale: "en-US".into(),
        },
        &cancel,
    ))
    .expect("TranscriptionHost validates monotonic flick bounds on 60s Parakeet output");
    let elapsed = started.elapsed();

    assert!(
        elapsed.as_secs_f64() < 3.0,
        "expected 60s CPU Parakeet transcription in < 3.0s, took {:.3}s",
        elapsed.as_secs_f64()
    );
    // Because 60s continuous speech is split into `>= 2` bounded `<= 30s` windows and each window
    // emits the full 7-word stateful sequence (`Hello, um, this is uh Ugli Core!`) ONLY if `output_states_1`
    // at output index `2` (past `prednet_lengths` at index `1`) advances `+1.0` on every emitted token,
    // `words.len()` MUST be `>= 14`!
    assert!(
        words.len() >= 14,
        "expected >= 14 words across bounded <=30s windows with stateful 4-output TDT progression, got {}: {words:?}",
        words.len()
    );
    let mut prev_end = 0_i64;
    for w in &words {
        assert!(!w.text.trim().is_empty());
        assert!(w.start_flicks >= prev_end);
        assert!(w.end_flicks > w.start_flicks);
        assert!(w.end_flicks <= 60 * FLICKS_PER_SECOND);
        prev_end = w.end_flicks;
    }
    assert_eq!(words[0].text, "Hello,");
    assert_eq!(words[1].text, "um,");
    assert_eq!(words[4].text, "uh");
    assert_eq!(words[6].text, "Lite!");

    let _ = fs::remove_dir_all(&work_dir);
}

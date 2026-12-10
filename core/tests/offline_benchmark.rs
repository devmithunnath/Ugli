#![cfg(target_os = "macos")]
mod common;
use std::{env, path::Path};
use ugli_core::{
    audio::wav::PcmReader,
    pipeline::planner::{PlannerOptions, plan_source},
    transcribe::{
        TranscribeRequest,
        stitch::stitch_pieces,
        whisper::{OfflineSpeechModel, OfflineSpeechRequest},
    },
};

/// Exercises the production range planner, original-language decoder and stitcher.
#[test]
#[ignore = "run scripts/benchmark-offline-speech.py with a verified multilingual model"]
fn decode_fixture() {
    let path = env::var("UGLI_BENCH_AUDIO").unwrap();
    let end = PcmReader::open(Path::new(&path)).unwrap().info.duration().0;
    let silences = ugli_core::audio::silence::detect(
        Path::new(&path),
        Default::default(),
        &Default::default(),
    )
    .unwrap();
    let pieces = plan_source(
        &common::source(0, end),
        &silences.ranges,
        PlannerOptions::default(),
    )
    .unwrap();
    let model = OfflineSpeechModel::open(env::var("UGLI_BENCH_MODEL").unwrap()).unwrap();
    let hint = env::var("UGLI_BENCH_LANGUAGE").unwrap();
    let mut results = vec![];
    let mut languages = vec![];
    for piece in &pieces {
        let out = OfflineSpeechRequest::new()
            .run(
                &model,
                TranscribeRequest {
                    audio_path: path.clone(),
                    locale: hint.clone(),
                    start_flicks: piece.padded.start().0,
                    end_flicks: piece.padded.end().0,
                },
            )
            .unwrap();
        languages.push(out.language);
        results.push((piece, out.words));
    }
    let words = stitch_pieces(
        &results
            .iter()
            .map(|(p, words)| (*p, words.as_slice()))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(
        words
            .windows(2)
            .all(|w| w[0].range.end() <= w[1].range.start())
    );
    let timing: Vec<_> = words
        .iter()
        .map(|w| serde_json::json!([w.text, w.range.start().0, w.range.end().0]))
        .collect();
    std::fs::write(
        env::var("UGLI_BENCH_OUTPUT").unwrap(),
        serde_json::to_vec(&serde_json::json!({"languages":languages,"words":timing})).unwrap(),
    )
    .unwrap();
}

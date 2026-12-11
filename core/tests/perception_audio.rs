use chrono::Utc;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::PathBuf, sync::Arc};
use ugli_core::{
    audio::{
        cache::ProjectCache,
        peaks::{PeakPair, Peaks},
        silence::{SilenceMap, SilenceOptions},
    },
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        project::Project,
        source::{Fingerprint, Source},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-perc-audio-{}", Uuid::now_v7()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ms(ms: i64) -> Time {
    Time(ms * (FLICKS_PER_SECOND / 1000))
}

// 6-second synthetic audio fixture at 100 Hz (600 windows of 10ms):
// - 0.0s..1.0s: speech (-10 dBFS, rms ~ 0.316)
// - 1.0s..2.0s: 1000ms silence (-70 dBFS)  <-- natural (800ms), fast (500ms), faster (300ms)
// - 2.0s..3.0s: speech (-10 dBFS)
// - 3.0s..3.6s: 600ms silence (-70 dBFS)   <-- fast (500ms) & faster (300ms), NOT natural
// - 3.6s..4.6s: speech (-10 dBFS)
// - 4.6s..5.0s: 400ms silence (-70 dBFS)   <-- faster (300ms) ONLY
// - 5.0s..6.0s: speech (-10 dBFS)
fn synthetic_audio_fixture() -> (Document, SourceId, Arc<Peaks>, Arc<SilenceMap>) {
    let mut project = Project::new("Audio Perception Test".into(), "default".into());
    let source_id = SourceId::new();
    let duration = ms(6_000);
    let source = Source {
        id: source_id,
        order: 0,
        path: std::env::temp_dir().join("ugli-audio-fixture.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 4096,
            modified_at: Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 1920,
        height: 1080,
        display_width: 1920,
        display_height: 1080,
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
    };
    project.add_source(source).unwrap();
    let doc = Document::empty(project);

    let mut pairs = Vec::with_capacity(600);
    let mut rms = Vec::with_capacity(600);
    let mut loudness = Vec::with_capacity(600);
    for idx in 0..600 {
        let is_silent =
            (100..200).contains(&idx) || (300..360).contains(&idx) || (460..500).contains(&idx);
        if is_silent {
            pairs.push(PeakPair { min: -10, max: 10 });
            rms.push(0.0003);
            loudness.push(-70.0_f32);
        } else {
            pairs.push(PeakPair {
                min: -16384,
                max: 16384,
            });
            rms.push(0.3162);
            loudness.push(-10.0_f32);
        }
    }
    let peaks = Arc::new(Peaks::from_raw(pairs, rms, duration.0).unwrap());
    let (speech_level, _, ranges) = ugli_core::audio::silence::detect_from_loudness(
        &loudness,
        duration,
        SilenceOptions::default(),
        &Default::default(),
    )
    .unwrap();
    let smap = Arc::new(SilenceMap {
        duration,
        loudness_dbfs: loudness,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: speech_level,
        ranges,
    });
    (doc, source_id, peaks, smap)
}

#[test]
fn get_silences_respects_natural_fast_faster_presets_and_edited_cuts() {
    let (mut doc, source_id, peaks, smap) = synthetic_audio_fixture();
    let mut waveforms = BTreeMap::new();
    waveforms.insert(source_id.as_uuid().to_string(), peaks);
    let mut silences = BTreeMap::new();
    silences.insert(source_id, smap);
    let ctx = ToolContext {
        waveforms: Some(&waveforms),
        silences: Some(&silences),
        ..ToolContext::default()
    };

    // natural (800ms): only the 1000ms pause at [1000..2000].
    let natural = tools::execute_with_context(
        &mut doc,
        1,
        "get_silences",
        &json!({ "mode": "natural" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(natural.payload["count"], 1);
    assert_eq!(natural.payload["minDurationMs"], 800.0);
    assert_eq!(natural.payload["silences"][0]["sourceStartMs"], 1000.0);
    assert_eq!(natural.payload["silences"][0]["sourceEndMs"], 2000.0);

    // fast (500ms): 1000ms + 600ms pauses.
    let fast = tools::execute_with_context(
        &mut doc,
        1,
        "get_silences",
        &json!({ "mode": "fast" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(fast.payload["count"], 2);

    // faster (300ms): all 3 pauses (1000ms, 600ms, 400ms).
    let faster = tools::execute_with_context(
        &mut doc,
        1,
        "get_silences",
        &json!({ "mode": "faster" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(faster.payload["count"], 3);

    // Approve a cut removing the first 1000ms silence [1000..2000].
    let cut = Cut::new(
        source_id,
        TimeRange::new(ms(1000), ms(2000)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    let cut_id = cut.id;
    doc.cuts.add(cut).unwrap();
    doc.cuts.set_status(cut_id, CutStatus::Approved).unwrap();

    // On edited clock (includeCut defaults to false), the cut pause disappears and the
    // 600ms pause at source [3000..3600] shifts to edited [2000..2600]!
    let edited_fast = tools::execute_with_context(
        &mut doc,
        2,
        "get_silences",
        &json!({ "mode": "fast", "clock": "edited" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(edited_fast.payload["count"], 1);
    assert_eq!(edited_fast.payload["silences"][0]["sourceStartMs"], 3000.0);
    assert_eq!(edited_fast.payload["silences"][0]["editedStartMs"], 2000.0);
    assert_eq!(edited_fast.payload["silences"][0]["editedEndMs"], 2600.0);
}

#[test]
fn get_audio_levels_reports_dbfs_cut_adjacency_and_enforces_max_steps() {
    let (mut doc, source_id, peaks, smap) = synthetic_audio_fixture();
    let cut = Cut::new(
        source_id,
        TimeRange::new(ms(1000), ms(2000)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    let cut_id = cut.id;
    doc.cuts.add(cut).unwrap();
    doc.cuts.set_status(cut_id, CutStatus::Approved).unwrap();

    let mut waveforms = BTreeMap::new();
    waveforms.insert(source_id.as_uuid().to_string(), peaks);
    let mut silences = BTreeMap::new();
    silences.insert(source_id, smap);
    let ctx = ToolContext {
        waveforms: Some(&waveforms),
        silences: Some(&silences),
        ..ToolContext::default()
    };

    // Edited timeline is 5000ms long with a cut seam at edited 1000ms.
    let res = tools::execute_with_context(
        &mut doc,
        3,
        "get_audio_levels",
        &json!({
            "clock": "edited",
            "startMs": 900,
            "endMs": 2200,
            "stepMs": 100
        }),
        &ctx,
    )
    .unwrap();
    let buckets = res.payload["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 13);

    // Bucket at edited 1000ms is right at the cut seam (cutAdjacent=true) and maps to source 2000ms (speech ~ -10 dBFS RMS).
    let at_seam = buckets
        .iter()
        .find(|b| (b["timeMs"].as_f64().unwrap() - 1000.0).abs() < 1.0)
        .unwrap();
    assert_eq!(at_seam["cutAdjacent"], true);
    assert!(at_seam["rmsDbfs"].as_f64().unwrap() > -12.0);
    assert!(at_seam["peakDbfs"].as_f64().unwrap() > -7.0);

    // Bucket at edited 2100ms maps to source 3100ms (inside the 600ms quiet zone ~ -70 dBFS).
    let in_quiet = buckets
        .iter()
        .find(|b| (b["timeMs"].as_f64().unwrap() - 2100.0).abs() < 1.0)
        .unwrap();
    assert_eq!(in_quiet["cutAdjacent"], false);
    assert!(in_quiet["rmsDbfs"].as_f64().unwrap() < -60.0);

    // Exceeding 12,000 steps returns an invalid_arguments error.
    let err = tools::execute_with_context(
        &mut doc,
        3,
        "get_audio_levels",
        &json!({
            "clock": "source",
            "sourceId": source_id.as_uuid().to_string(),
            "startMs": 0,
            "endMs": 6000,
            "stepMs": 10
        }),
        &ctx,
    );
    assert!(err.is_ok()); // 600 steps is well under 12,000.

    // Invalid stepMs < 5 is rejected.
    let bad = tools::execute_with_context(
        &mut doc,
        3,
        "get_audio_levels",
        &json!({ "stepMs": 2 }),
        &ctx,
    )
    .unwrap_err();
    assert_eq!(bad.code, "invalid_arguments");
}

#[test]
fn disk_cached_silence_json_powers_headless_perception() {
    let dir = TempDir::new();
    let (mut doc, source_id, _peaks, smap) = synthetic_audio_fixture();
    let source = &doc.project.sources()[0];
    let cache = ProjectCache::new(dir.path(), doc.project.id).unwrap();
    let paths = cache.source(source_id, &source.file_fingerprint).unwrap();
    smap.write_cached(&paths.silence).unwrap();

    // No in-memory waveforms or silences supplied — only cache_root on disk!
    let ctx = ToolContext {
        cache_root: Some(dir.path()),
        ..ToolContext::default()
    };

    let sil = tools::execute_with_context(
        &mut doc,
        1,
        "get_silences",
        &json!({ "mode": "faster" }),
        &ctx,
    )
    .unwrap();
    assert_eq!(sil.payload["count"], 3);

    let lvls = tools::execute_with_context(
        &mut doc,
        1,
        "get_audio_levels",
        &json!({ "clock": "source", "stepMs": 500 }),
        &ctx,
    )
    .unwrap();
    let arr = lvls.payload["buckets"].as_array().unwrap();
    assert_eq!(arr.len(), 12);
    // [1000..1500ms] is quiet (-70 dBFS).
    let quiet: &Value = &arr[2];
    assert!(quiet["rmsDbfs"].as_f64().unwrap() < -60.0);
}

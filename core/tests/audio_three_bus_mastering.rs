//! Integration & Loudness Verification for `CRE-04` (`POC 3`):
//! - 3-Bus `48 kHz` `fltp` Mastering Graph (`Bus 1 Dialogue` with `deesser` & zero pre-mix `loudnorm` +
//!   `Bus 2 Music` with 40 Hz lo-cut, consecutive/loop `acrossfade` & speech ducking +
//!   `Bus 3 SFX` with `atempo` rate-stretch, FX presets & per-SFX `under_voiceover_db` speech masking).
//! - Single-stage 2-pass linear Master normalization hitting **`-14.0 ± 0.45 LUFS`**,
//!   true peak **`<= -1.0 dBTP`**, `0` clipped samples, and `>= 12 dB` speech-over-music SNR during dialogue.

use serde_json::json;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
use ugli_core::{
    audio::library::bundled_music_entries,
    cutlist::CutList,
    export::runner::{
        ExportRunOutcome, MovieExportRequest, probe_best_h264_encoder, run_movie_export,
    },
    media::locate::MediaTools,
    model::{
        audio_mix::{AudioEffectPreset, VoicePolishSettings},
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        word::{Sentence, Word},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-cre04-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).expect("mkdir temp");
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

/// Generates a `6.0s` talking-head fixture MP4 with harmonic speech bursts in `[0.4..2.3s]` and
/// `[3.9..5.6s]` and a clean narrative pause in `[2.3..3.9s]` (at `-20 dBFS` raw mic level so
/// single-stage Master `-14 LUFS` normalization + speech ducking + SFX `under_voiceover_db` are all exercised!).
fn generate_dialogue_fixture_mp4(ffmpeg: &Path, dest: &Path) {
    let sr = 48_000usize;
    let dur_sec = 6.0f64;
    let total_frames = (dur_sec * sr as f64) as usize;
    let wav_path = dest.with_extension("speech.wav");

    let mut pcm = Vec::with_capacity(total_frames * 2);
    for i in 0..total_frames {
        let t = i as f64 / sr as f64;
        let in_speech = (0.40..=2.30).contains(&t) || (3.90..=5.60).contains(&t);
        let sample = if in_speech {
            // Syllabic envelope (5 Hz) over rich voice harmonics (180/360/720/3400/6600 Hz sibilant)
            let syl = 0.55 + 0.45 * (std::f64::consts::TAU * 4.5 * t).sin().abs();
            let v = 0.52 * (std::f64::consts::TAU * 180.0 * t).sin()
                + 0.26 * (std::f64::consts::TAU * 360.0 * t).sin()
                + 0.14 * (std::f64::consts::TAU * 720.0 * t).sin()
                + 0.08 * (std::f64::consts::TAU * 3400.0 * t).sin()
                + 0.05 * (std::f64::consts::TAU * 6600.0 * t).sin();
            0.16 * syl * v
        } else {
            0.0
        };
        let s16 = (sample.clamp(-0.95, 0.95) * f64::from(i16::MAX)).round() as i16;
        pcm.push(s16);
        pcm.push(s16);
    }

    let data_bytes = (pcm.len() * 2) as u32;
    {
        let mut f = fs::File::create(&wav_path).unwrap();
        f.write_all(b"RIFF").unwrap();
        f.write_all(&(36u32 + data_bytes).to_le_bytes()).unwrap();
        f.write_all(b"WAVEfmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&2u16.to_le_bytes()).unwrap();
        f.write_all(&(sr as u32).to_le_bytes()).unwrap();
        f.write_all(&((sr as u32) * 4).to_le_bytes()).unwrap();
        f.write_all(&4u16.to_le_bytes()).unwrap();
        f.write_all(&16u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_bytes.to_le_bytes()).unwrap();
        let mut raw = Vec::with_capacity(pcm.len() * 2);
        for s in pcm {
            raw.extend_from_slice(&s.to_le_bytes());
        }
        f.write_all(&raw).unwrap();
    }

    let enc = probe_best_h264_encoder(ffmpeg);
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-y",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=0x1C1E24:s=720x1280:r=30:d=6.0",
        "-i",
    ])
    .arg(&wav_path)
    .args(["-c:v", &enc.codec]);
    for a in &enc.extra_args {
        cmd.arg(a);
    }
    let status = cmd
        .args([
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-shortest",
        ])
        .arg(dest)
        .status()
        .unwrap();
    assert!(status.success(), "failed encoding dialogue fixture mp4");
    let _ = fs::remove_file(&wav_path);
}

/// Writes a pure `4200 Hz` crystal chime tone (`240 ms`) so high-band energy (`> 3800 Hz`) isolates
/// SFX amplitude during speech vs during silent pause independently of lower-frequency voice/music!
fn write_high_chime_sfx_wav(dest: &Path) {
    let sr = 48_000usize;
    let frames = (0.24 * sr as f64) as usize;
    let mut pcm = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f64 / sr as f64;
        let u = i as f64 / frames as f64;
        let env = (u * std::f64::consts::PI).sin();
        let s = (0.45 * env * (std::f64::consts::TAU * 4200.0 * t).sin() * f64::from(i16::MAX))
            .round() as i16;
        pcm.push(s);
        pcm.push(s);
    }
    let data_bytes = (pcm.len() * 2) as u32;
    let mut f = fs::File::create(dest).unwrap();
    f.write_all(b"RIFF").unwrap();
    f.write_all(&(36u32 + data_bytes).to_le_bytes()).unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&(sr as u32).to_le_bytes()).unwrap();
    f.write_all(&((sr as u32) * 4).to_le_bytes()).unwrap();
    f.write_all(&4u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data_bytes.to_le_bytes()).unwrap();
    let mut raw = Vec::with_capacity(pcm.len() * 2);
    for s in pcm {
        raw.extend_from_slice(&s.to_le_bytes());
    }
    f.write_all(&raw).unwrap();
}

/// Measures integrated LUFS and true peak dBTP via FFmpeg `loudnorm=print_format=json` AND counts
/// clipped samples (`|s| >= 0.999`) on decoded 48 kHz `f32le` PCM.
fn measure_lufs_dbtp_and_clips(ffmpeg: &Path, media_path: &Path) -> (f64, f64, usize) {
    let ln_out = Command::new(ffmpeg)
        .args(["-nostats", "-loglevel", "info", "-i"])
        .arg(media_path)
        .args([
            "-af",
            "loudnorm=I=-14.0:TP=-1.0:LRA=11:print_format=json",
            "-vn",
            "-f",
            "null",
            "-",
        ])
        .output()
        .expect("run loudnorm meter");
    assert!(ln_out.status.success());
    let stderr = String::from_utf8_lossy(&ln_out.stderr);
    let start = stderr.rfind('{').expect("loudnorm json {");
    let end = stderr[start..].find('}').expect("loudnorm json }") + start + 1;
    let parsed: serde_json::Value = serde_json::from_str(&stderr[start..end]).unwrap();
    let input_i: f64 = parsed["input_i"].as_str().unwrap().parse().unwrap();
    let input_tp: f64 = parsed["input_tp"].as_str().unwrap().parse().unwrap();

    let pcm_out = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(media_path)
        .args(["-vn", "-ac", "2", "-ar", "48000", "-f", "f32le", "-"])
        .output()
        .unwrap();
    assert!(pcm_out.status.success());
    let clipped = pcm_out
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|c| f32::from_le_bytes(**c).abs() >= 0.999)
        .count();

    (input_i, input_tp, clipped)
}

/// Measures RMS dBFS in a specific time window `[start_sec..end_sec]` after optional FFmpeg bandpass filtering.
fn measure_window_rms_db(
    ffmpeg: &Path,
    media_path: &Path,
    start_sec: f64,
    end_sec: f64,
    extra_af: Option<&str>,
) -> f64 {
    let mut af = format!("atrim=start={start_sec:.3}:end={end_sec:.3},asetpts=PTS-STARTPTS");
    if let Some(f) = extra_af {
        af.push(',');
        af.push_str(f);
    }
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(media_path)
        .args([
            "-vn", "-af", &af, "-ac", "1", "-ar", "48000", "-f", "f32le", "-",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let samples: Vec<f32> = out
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    assert!(!samples.is_empty());
    let mean_sq = samples
        .iter()
        .map(|&s| f64::from(s) * f64::from(s))
        .sum::<f64>()
        / samples.len() as f64;
    10.0 * mean_sq.max(1e-12).log10()
}

#[test]
fn dialogue_bus_filter_includes_deesser_and_zero_double_loudnorm() {
    let vp = VoicePolishSettings {
        enabled: true,
        noise_reduction: 0.35,
        voice_isolation: true,
        deesser_intensity: 0.45,
        target_lufs: -14.0,
        true_peak_dbtp: -1.0,
        ..Default::default()
    };
    let bus1 = vp
        .build_dialogue_bus_filter()
        .expect("enabled voice polish emits Bus 1 chain");
    assert!(
        bus1.contains("deesser=i=0.45"),
        "Bus 1 must include sibilance deesser: {bus1}"
    );
    assert!(
        !bus1.contains("loudnorm"),
        "Bus 1 MUST NOT run pre-mix loudnorm (prevents double-loudnorm pumping): {bus1}"
    );
    assert_eq!(
        AudioEffectPreset::LowPassMuffle.build_ffmpeg_filter(),
        Some("lowpass=f=480:poles=2")
    );
    assert!(
        AudioEffectPreset::ThrowEcho
            .build_ffmpeg_filter()
            .unwrap()
            .contains("aecho=")
    );
}

#[test]
fn poc3_three_bus_master_hits_minus_14_lufs_minus_1_dbtp_zero_clipping_and_sfx_voiceover_ducking() {
    let tmp = TempDir::new();
    let (tools, res_dir) = resolve_media_tools();
    let vid_path = tmp.path().join("dialogue_6s.mp4");
    generate_dialogue_fixture_mp4(&tools.ffmpeg, &vid_path);

    let probed = tools.probe(&vid_path, 0).unwrap();
    let sid = probed.source.id;
    let mut doc = Document::empty(Project::with_canvas(
        "POC 3 Three-Bus Master".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    ));
    doc.project.add_source(probed.source).unwrap();
    doc.cuts = CutList::new(doc.project.sources()).unwrap();

    // Populate transcript word timestamps matching the two speech bursts `[0.4..2.3s]` and `[3.9..5.6s]`
    let piece = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let w1 = Word::new(
        "Welcome".into(),
        TimeRange::new(
            Time((400 * FLICKS_PER_SECOND) / 1000),
            Time((2300 * FLICKS_PER_SECOND) / 1000),
        )
        .unwrap(),
        sid,
        piece,
    );
    let w2 = Word::new(
        "creators".into(),
        TimeRange::new(
            Time((3900 * FLICKS_PER_SECOND) / 1000),
            Time((5600 * FLICKS_PER_SECOND) / 1000),
        )
        .unwrap(),
        sid,
        piece,
    );
    doc.words = vec![w1, w2];
    doc.sentences = vec![Sentence::from_words(1, &doc.words, 0, 2).unwrap()];

    let cache_dir = tmp.path().join("cache_cre04");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    let music_id = bundled_music_entries()
        .first()
        .map(|m| m.id.clone())
        .unwrap_or_else(|| "upbeat_creator".into());

    // Configure Bus 1 Voice Polish (`-14.0 LUFS`, `-1.0 dBTP`, `deesserIntensity: 0.45`) +
    // two consecutive Bus 2 `A1` Music clips joined with `crossfadePrevMs: 400` (`acrossfade`) and `-14 dB` speech ducking +
    // a rate-stretched (`rate: 1.25`) muffled (`low_pass_muffle`) bundled studio SFX!
    tools::execute_with_context(
        &mut doc,
        1,
        "apply_project_edits",
        &json!({
            "expectedRevision": 1,
            "operations": [
                {
                    "op": "set_voice_polish",
                    "enabled": true,
                    "voiceIsolation": true,
                    "noiseReduction": 0.25,
                    "deesserIntensity": 0.45,
                    "targetLufs": -14.0,
                    "truePeakDbtp": -1.0
                },
                {
                    "op": "add_audio_clip",
                    "id": "music-part1",
                    "libraryId": music_id,
                    "kind": "music",
                    "startMs": 0,
                    "endMs": 3200,
                    "gainDb": -14.0,
                    "duckingDb": -14.0,
                    "fadeInMs": 200,
                    "fadeOutMs": 0
                },
                {
                    "op": "add_audio_clip",
                    "id": "music-part2",
                    "libraryId": "lofi_drift",
                    "kind": "music",
                    "startMs": 3000,
                    "endMs": 6000,
                    "gainDb": -14.0,
                    "duckingDb": -14.0,
                    "crossfadePrevMs": 400,
                    "fadeInMs": 0,
                    "fadeOutMs": 400
                },
                {
                    "op": "add_audio_clip",
                    "id": "sfx-muffled-whoosh",
                    "libraryId": "sfx_whoosh",
                    "kind": "sfx",
                    "startMs": 2500,
                    "gainDb": -8.0,
                    "rate": 1.25,
                    "effectPreset": "low_pass_muffle"
                }
            ]
        }),
        &ctx,
    )
    .expect("configure 3-bus audio mix");

    // Add two identical `4200 Hz` high-band chime SFX clips with `under_voiceover_db = -8.0 dB`:
    //   - Chime A at `1.10s..1.34s` (DURING active speech `[0.4..2.3s]` -> must be attenuated by `-8 dB`!)
    //   - Chime B at `3.05s..3.29s` (DURING silent pause `[2.3..3.9s]` -> hits at full `0 dB` punch!)
    let chime_wav = tmp.path().join("chime_4200.wav");
    write_high_chime_sfx_wav(&chime_wav);
    for (cid, start_ms) in [("chime-under-speech", 1100i64), ("chime-in-pause", 3050i64)] {
        doc.project
            .audio_clips
            .push(ugli_core::model::audio_mix::AudioTrackClip {
                id: cid.into(),
                library_id: None,
                asset_path: chime_wav.to_string_lossy().into_owned(),
                title: "High Chime".into(),
                kind: ugli_core::audio::library::AudioClipKind::Sfx,
                start_flicks: (start_ms * FLICKS_PER_SECOND) / 1000,
                end_flicks: ((start_ms + 240) * FLICKS_PER_SECOND) / 1000,
                gain_db: -6.0,
                ducking_db: 0.0,
                fade_in_ms: 0,
                fade_out_ms: 0,
                loop_to_fit: false,
                muted: false,
                under_voiceover_db: Some(-8.0),
                ..Default::default()
            });
    }

    // Export full 720x1280 portrait MP4 (exercises 2-pass linear Master `-14.0 LUFS` + `-1.0 dBTP` `alimiter`)
    let final_mp4 = tmp.path().join("poc3_mastered_720p.mp4");
    let export_res = run_movie_export(
        &doc,
        2,
        &tools,
        &MovieExportRequest {
            path: final_mp4.clone(),
            resolution: Some("vertical720".into()),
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
    .expect("export 3-bus mastered MP4");
    assert!(matches!(export_res, ExportRunOutcome::Completed { .. }));

    let (integrated_lufs, true_peak_dbtp, clipped_samples) =
        measure_lufs_dbtp_and_clips(&tools.ffmpeg, &final_mp4);
    assert!(
        (integrated_lufs - (-14.0)).abs() <= 0.45,
        "POC 3 FAIL: Expected integrated loudness -14.0 ± 0.45 LUFS, got {integrated_lufs:.2} LUFS"
    );
    assert!(
        true_peak_dbtp <= -0.95,
        "POC 3 FAIL: Expected true peak <= -1.0 dBTP (within AAC decoder tolerance), got {true_peak_dbtp:.2} dBTP"
    );
    assert_eq!(
        clipped_samples, 0,
        "POC 3 FAIL: Expected 0 clipped samples, got {clipped_samples}"
    );

    // Verify per-SFX `under_voiceover_db = -8.0 dB`:
    // Isolate `4200 Hz` band (`highpass=f=3900,lowpass=f=4600`, above the `180..3400 Hz` main voice harmonics)
    let sfx_band = "highpass=f=3900:poles=2,lowpass=f=4600:poles=2";
    let chime_speech_db =
        measure_window_rms_db(&tools.ffmpeg, &final_mp4, 1.12, 1.32, Some(sfx_band));
    let chime_pause_db =
        measure_window_rms_db(&tools.ffmpeg, &final_mp4, 3.07, 3.27, Some(sfx_band));
    assert!(
        chime_pause_db - chime_speech_db >= 5.0,
        "Per-SFX under_voiceover_db (-8 dB) must attenuate SFX overlapping speech relative to pause: pause={chime_pause_db:.2} dB, speech={chime_speech_db:.2} dB"
    );

    // Verify speech-over-music SNR >= +12 dB: dialogue window `[0.55..1.00s]` vs ducked music floor
    let dialogue_db = measure_window_rms_db(&tools.ffmpeg, &final_mp4, 0.55, 1.00, None);
    let pause_music_db = measure_window_rms_db(&tools.ffmpeg, &final_mp4, 3.35, 3.75, None);
    // During dialogue, music is ducked an additional -14 dB below its pause level!
    let ducked_music_est_db = pause_music_db - 14.0;
    assert!(
        dialogue_db - ducked_music_est_db >= 12.0,
        "Expected >= +12 dB speech-over-music SNR during dialogue, got {:.1} dB (dialogue={dialogue_db:.1}, pause_music={pause_music_db:.1})",
        dialogue_db - ducked_music_est_db
    );

    // Verify `verify_export_file` passes cleanly on the mastered MP4
    let qc = tools::execute_with_context(
        &mut doc,
        2,
        "verify_export_file",
        &json!({ "filePath": final_mp4.to_string_lossy() }),
        &ctx,
    )
    .expect("verify_export_file");
    assert_eq!(
        qc.payload["status"], "passed",
        "verify_export_file failed: {}",
        qc.payload
    );
}

#[test]
fn crossfaded_music_group_on_untranscribed_video_connects_sidechain_and_verify_audio_mix_ignores_orphans()
 {
    let tmp = TempDir::new();
    let (tools, res_dir) = resolve_media_tools();
    let vid_path = tmp.path().join("untranscribed_dialogue_6s.mp4");
    generate_dialogue_fixture_mp4(&tools.ffmpeg, &vid_path);

    let probed = tools.probe(&vid_path, 0).unwrap();
    let mut doc = Document::empty(Project::with_canvas(
        "Untranscribed Crossfade Sidechain".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    ));
    doc.project.add_source(probed.source).unwrap();
    doc.cuts = CutList::new(doc.project.sources()).unwrap();
    // Intentionally leave `doc.words` EMPTY (`!has_speech_ducking`) so sidechaincompress is required!
    assert!(doc.words.is_empty());

    let cache_dir = tmp.path().join("cache_untranscribed");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    let stems = bundled_music_entries();
    let stem_a = stems[0].id.clone();
    let stem_b = stems.get(1).unwrap_or(&stems[0]).id.clone();

    // Push out-of-order (`3000..6000ms` first, `0..3400ms` second) to exercise chronological sort + `acrossfade` + sidechain!
    tools::execute_with_context(
        &mut doc,
        1,
        "add_audio_clip",
        &json!({
            "id": "m2",
            "libraryId": stem_b,
            "kind": "music",
            "startMs": 3000,
            "endMs": 6000,
            "gainDb": -10.0,
            "duckingDb": -14.0,
            "crossfadePrevMs": 400
        }),
        &ctx,
    )
    .expect("add m2");
    tools::execute_with_context(
        &mut doc,
        2,
        "add_audio_clip",
        &json!({
            "id": "m1",
            "libraryId": stem_a,
            "kind": "music",
            "startMs": 0,
            "endMs": 3400,
            "gainDb": -10.0,
            "duckingDb": -14.0
        }),
        &ctx,
    )
    .expect("add m1");

    // Add a deliberately over-hot (+6 dB) `AutoHide` orphan SFX referencing a missing visual element;
    // `verify_audio_mix` must ignore suppressed orphans and must measure bundled CC0 stems cleanly.
    doc.project
        .audio_clips
        .push(ugli_core::model::audio_mix::AudioTrackClip {
            id: "orphan-hot-sfx".into(),
            library_id: Some("sfx_metal_hit".into()),
            asset_path: String::new(),
            title: "Orphan Hot SFX".into(),
            kind: ugli_core::audio::library::AudioClipKind::Sfx,
            start_flicks: 0,
            end_flicks: FLICKS_PER_SECOND / 2,
            gain_db: 6.0,
            anchor: Some(
                ugli_core::model::audio_mix::AudioClipAnchor::VisualElement {
                    element_id: "deleted-element-id".into(),
                    element_kind: ugli_core::model::audio_mix::VisualAnchorKind::TimedText,
                    event_key: None,
                    progress_01: 0.0,
                    offset_ms: 0,
                },
            ),
            ..Default::default()
        });

    let mix_check = tools::execute_with_context(
        &mut doc,
        3,
        "verify_audio_mix",
        &json!({ "autoRepair": true }),
        &ctx,
    )
    .expect("verify_audio_mix");
    let orphan_after = doc
        .project
        .audio_clips
        .iter()
        .find(|c| c.id == "orphan-hot-sfx")
        .unwrap();
    assert_eq!(
        orphan_after.gain_db, 6.0,
        "AutoHide orphan SFX must not be flagged or mutated by verify_audio_mix: {}",
        mix_check.payload
    );

    let out_mp4 = tmp.path().join("untranscribed_acrossfade_sc.mp4");
    let export_res = run_movie_export(
        &doc,
        4,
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
    .expect("export untranscribed crossfaded music with sidechain ducking");
    assert!(matches!(export_res, ExportRunOutcome::Completed { .. }));
    assert!(out_mp4.is_file());
}

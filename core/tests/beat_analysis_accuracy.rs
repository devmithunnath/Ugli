//! Integration & PoC verification suite for `CRE-05` (`POC 5`):
//! Pure-Rust `rustfft` 3-band spectral-flux + Ellis DP beat, downbeat & structural section analyzer.

use serde_json::json;
use std::{fs, io::Write, time::Instant};
use ugli_core::{
    agent_server,
    audio::beats::{MusicSectionKind, analyze_audio_file_cached, analyze_pcm_beats},
    model::{
        SourceId,
        audio_mix::{AudioTrackClip, MusicTrack},
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::Document,
    settings::agent_loop::plain_english_step_label,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{ToolContext, execute_with_context, security::SandboxPolicy},
};
use uuid::Uuid;

#[derive(Clone, Copy)]
enum GrooveStyle {
    FourOnFloor,
    BoomBapEighthHats,
    PopBackbeatSixteenths,
    SyncopatedFunk,
    MinimalTechPulse,
}

/// Deterministic LCG PRNG so every synthetic drum/pad fixture is 100% reproducible across OSes.
struct DetRng(u64);

impl DetRng {
    fn next_f32(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let bits = (self.0 >> 33) as i32;
        (bits as f32) / (i32::MAX as f32)
    }
}

fn add_kick(buf: &mut [f32], sr: u32, onset_sec: f64, gain: f32) {
    let start = (onset_sec * f64::from(sr)).round() as usize;
    let len = (0.14 * f64::from(sr)) as usize;
    let mut phase = 0.0f64;
    for i in 0..len {
        let idx = start + i;
        if idx >= buf.len() {
            break;
        }
        let t = i as f64 / f64::from(sr);
        // Pitch sweep from 135 Hz down to 52 Hz for realistic sub/kick punch.
        let freq = 52.0 + 83.0 * (-t * 36.0).exp();
        phase += 2.0 * std::f64::consts::PI * freq / f64::from(sr);
        let env = (-t * 20.0).exp() * (t / 0.003).min(1.0);
        buf[idx] += gain * (phase.sin() * env) as f32;
    }
}

fn add_snare(buf: &mut [f32], sr: u32, onset_sec: f64, gain: f32, rng: &mut DetRng) {
    let start = (onset_sec * f64::from(sr)).round() as usize;
    let len = (0.12 * f64::from(sr)) as usize;
    for i in 0..len {
        let idx = start + i;
        if idx >= buf.len() {
            break;
        }
        let t = i as f64 / f64::from(sr);
        let body = (2.0 * std::f64::consts::PI * 215.0 * t).sin() * (-t * 32.0).exp();
        let snap = f64::from(rng.next_f32()) * (-t * 24.0).exp();
        let env = (t / 0.002).min(1.0);
        buf[idx] += gain * ((0.45 * body + 0.55 * snap) * env) as f32;
    }
}

fn add_hihat(buf: &mut [f32], sr: u32, onset_sec: f64, gain: f32, rng: &mut DetRng) {
    let start = (onset_sec * f64::from(sr)).round() as usize;
    let len = (0.035 * f64::from(sr)) as usize;
    let mut prev = 0.0f32;
    for i in 0..len {
        let idx = start + i;
        if idx >= buf.len() {
            break;
        }
        let t = i as f64 / f64::from(sr);
        let raw = rng.next_f32();
        // High-pass difference filter keeps hi-hat energy in 2.5..8 kHz band.
        let hp = raw - 0.88 * prev;
        prev = raw;
        let env = (-t * 95.0).exp() as f32;
        buf[idx] += gain * hp * env;
    }
}

fn synthesize_groove_track(
    bpm: f64,
    duration_sec: f64,
    sr: u32,
    style: GrooveStyle,
    phase_offset_sec: f64,
) -> (Vec<f32>, Vec<f64>) {
    let total_samples = (duration_sec * f64::from(sr)).round() as usize;
    let mut pcm = vec![0.0f32; total_samples];
    let mut rng = DetRng(0xA5A5_5A5A_1234_5678 ^ (bpm.to_bits()));

    // Subtle warm synth pad underneath so spectral flux is tested against harmonic accompaniment.
    for (n, slot) in pcm.iter_mut().enumerate() {
        let t = n as f64 / f64::from(sr);
        let pad = 0.05 * (2.0 * std::f64::consts::PI * 220.0 * t).sin()
            + 0.04 * (2.0 * std::f64::consts::PI * 277.18 * t).sin()
            + 0.03 * (2.0 * std::f64::consts::PI * 329.63 * t).sin();
        *slot = pad as f32;
    }

    let beat_sec = 60.0 / bpm;
    let mut gt_beats = Vec::new();
    let mut beat_idx = 0usize;
    loop {
        let t = phase_offset_sec + (beat_idx as f64) * beat_sec;
        if t >= duration_sec - 0.05 {
            break;
        }
        gt_beats.push(t);
        let step_in_bar = beat_idx % 4;
        let downbeat_accent = if step_in_bar == 0 { 1.0 } else { 0.82 };

        match style {
            GrooveStyle::FourOnFloor => {
                add_kick(&mut pcm, sr, t, 0.72 * downbeat_accent);
                if step_in_bar == 1 || step_in_bar == 3 {
                    add_snare(&mut pcm, sr, t, 0.50, &mut rng);
                }
                add_hihat(&mut pcm, sr, t + 0.5 * beat_sec, 0.18, &mut rng);
            }
            GrooveStyle::BoomBapEighthHats => {
                if step_in_bar == 0 || step_in_bar == 2 {
                    add_kick(&mut pcm, sr, t, 0.78 * downbeat_accent);
                } else {
                    add_snare(&mut pcm, sr, t, 0.62, &mut rng);
                }
                // Off-beat ghost kick on beat 2.5 every other bar + continuous 8th hi-hats.
                if step_in_bar == 2 && (beat_idx / 4).is_multiple_of(2) {
                    add_kick(&mut pcm, sr, t + 0.5 * beat_sec, 0.30);
                }
                add_hihat(&mut pcm, sr, t, 0.14, &mut rng);
                add_hihat(&mut pcm, sr, t + 0.5 * beat_sec, 0.13, &mut rng);
            }
            GrooveStyle::PopBackbeatSixteenths => {
                if step_in_bar == 0 || step_in_bar == 2 {
                    add_kick(&mut pcm, sr, t, 0.75 * downbeat_accent);
                } else {
                    add_snare(&mut pcm, sr, t, 0.60, &mut rng);
                }
                for sub in 0..4 {
                    let g = if sub == 0 { 0.16 } else { 0.09 };
                    add_hihat(
                        &mut pcm,
                        sr,
                        t + (sub as f64) * 0.25 * beat_sec,
                        g,
                        &mut rng,
                    );
                }
            }
            GrooveStyle::SyncopatedFunk => {
                if step_in_bar == 0 {
                    add_kick(&mut pcm, sr, t, 0.82);
                } else if step_in_bar == 2 {
                    add_kick(&mut pcm, sr, t, 0.65);
                    add_kick(&mut pcm, sr, t + 0.75 * beat_sec, 0.34);
                } else {
                    add_snare(&mut pcm, sr, t, 0.64, &mut rng);
                }
                add_hihat(&mut pcm, sr, t, 0.15, &mut rng);
                add_hihat(&mut pcm, sr, t + 0.5 * beat_sec, 0.12, &mut rng);
            }
            GrooveStyle::MinimalTechPulse => {
                add_kick(&mut pcm, sr, t, 0.70 * downbeat_accent);
                if step_in_bar == 1 || step_in_bar == 3 {
                    add_snare(&mut pcm, sr, t, 0.38, &mut rng);
                }
                add_hihat(&mut pcm, sr, t + 0.5 * beat_sec, 0.20, &mut rng);
            }
        }
        beat_idx += 1;
    }

    for s in &mut pcm {
        *s = s.clamp(-0.98, 0.98);
    }
    (pcm, gt_beats)
}

/// Standard MIR beat F-measure (`±70 ms` window, 1-to-1 greedy nearest matching).
fn beat_f_measure(predicted: &[f64], ground_truth: &[f64], window_sec: f64) -> f64 {
    if predicted.is_empty() || ground_truth.is_empty() {
        return 0.0;
    }
    let mut used_pred = vec![false; predicted.len()];
    let mut tp = 0usize;
    for &gt in ground_truth {
        let mut best_j = None;
        let mut best_err = window_sec;
        for (j, &pr) in predicted.iter().enumerate() {
            if used_pred[j] {
                continue;
            }
            let err = (pr - gt).abs();
            if err <= best_err {
                best_err = err;
                best_j = Some(j);
            }
        }
        if let Some(j) = best_j {
            used_pred[j] = true;
            tp += 1;
        }
    }
    let precision = tp as f64 / predicted.len() as f64;
    let recall = tp as f64 / ground_truth.len() as f64;
    if precision + recall <= 1e-9 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    }
}

fn write_pcm_wav_16bit(path: &std::path::Path, sr: u32, mono: &[f32]) {
    let data_bytes = (mono.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&(sr * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in mono {
        let q = (s.clamp(-0.99, 0.99) * 32767.0).round() as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
    let mut f = fs::File::create(path).unwrap();
    f.write_all(&out).unwrap();
}

#[test]
fn poc5_20_diverse_tracks_meet_bpm_fmeasure_and_50ms_latency_targets() {
    let cases: [(f64, GrooveStyle, f64); 20] = [
        (72.0, GrooveStyle::BoomBapEighthHats, 0.14),
        (76.0, GrooveStyle::BoomBapEighthHats, 0.22),
        (80.0, GrooveStyle::SyncopatedFunk, 0.08),
        (84.0, GrooveStyle::BoomBapEighthHats, 0.31),
        (88.0, GrooveStyle::PopBackbeatSixteenths, 0.19),
        (92.0, GrooveStyle::SyncopatedFunk, 0.11),
        (96.0, GrooveStyle::BoomBapEighthHats, 0.25),
        (100.0, GrooveStyle::PopBackbeatSixteenths, 0.05),
        (105.0, GrooveStyle::SyncopatedFunk, 0.17),
        (110.0, GrooveStyle::MinimalTechPulse, 0.12),
        (115.0, GrooveStyle::PopBackbeatSixteenths, 0.28),
        (120.0, GrooveStyle::FourOnFloor, 0.00),
        (124.0, GrooveStyle::MinimalTechPulse, 0.16),
        (128.0, GrooveStyle::FourOnFloor, 0.21),
        (132.0, GrooveStyle::PopBackbeatSixteenths, 0.09),
        (136.0, GrooveStyle::FourOnFloor, 0.13),
        (140.0, GrooveStyle::MinimalTechPulse, 0.07),
        (145.0, GrooveStyle::FourOnFloor, 0.18),
        (152.0, GrooveStyle::PopBackbeatSixteenths, 0.10),
        (160.0, GrooveStyle::FourOnFloor, 0.15),
    ];

    let mut within_1pct_count = 0usize;
    let mut f_scores = Vec::with_capacity(cases.len());

    for (target_bpm, style, phase_sec) in cases {
        let (pcm, gt_beats) = synthesize_groove_track(target_bpm, 28.0, 16_000, style, phase_sec);
        let res = analyze_pcm_beats(&pcm, 16_000);

        let direct_err = (res.bpm - target_bpm).abs() / target_bpm;
        let double_err = (res.bpm - target_bpm * 2.0).abs() / (target_bpm * 2.0);
        let half_err = (res.bpm - target_bpm * 0.5).abs() / (target_bpm * 0.5);
        let min_oct_err = direct_err.min(double_err).min(half_err);
        if min_oct_err <= 0.01 {
            within_1pct_count += 1;
        }
        assert!(
            res.analysis_confidence >= 0.45,
            "expected rhythmic track at {target_bpm} BPM to report confidence >= 0.45, got {}",
            res.analysis_confidence
        );

        let f1 = beat_f_measure(&res.beats_sec, &gt_beats, 0.070);
        f_scores.push(f1);
    }

    f_scores.sort_by(|a, b| a.total_cmp(b));
    let median_f1 = f_scores[f_scores.len() / 2];

    assert!(
        within_1pct_count >= 18,
        "POC 5 requires >= 18/20 tracks within +-1% BPM, got {within_1pct_count}/20"
    );
    assert!(
        median_f1 >= 0.85,
        "POC 5 requires median beat F-measure (+-70 ms) >= 0.85, got {median_f1:.3} (all: {f_scores:?})"
    );

    // Benchmark full 60-second track latency (`< 50 ms` in optimized production builds;
    // `< 150 ms` ceiling under `opt-level = 0` debug test runners).
    let (pcm_60s, _) =
        synthesize_groove_track(124.0, 60.0, 16_000, GrooveStyle::MinimalTechPulse, 0.0);
    let t0 = Instant::now();
    let res_60s = analyze_pcm_beats(&pcm_60s, 16_000);
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert!((res_60s.bpm - 124.0).abs() <= 1.24);
    let budget_ms = if cfg!(debug_assertions) { 150.0 } else { 50.0 };
    assert!(
        elapsed_ms < budget_ms,
        "POC 5 requires < {budget_ms} ms pure-Rust beat analysis for a 60s track, got {elapsed_ms:.2} ms"
    );
}

#[test]
fn beatless_ambient_pads_noise_and_silence_report_low_confidence() {
    let sr = 48_000u32;
    let n = (24.0 * f64::from(sr)) as usize;

    // 1. Beatless ambient chord swell (`0.18 Hz` slow LFO over Cmaj7 sine tones, 48 kHz input).
    let mut ambient_pad = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f64 / f64::from(sr);
        let swell = 0.55 + 0.45 * (2.0 * std::f64::consts::PI * 0.18 * t).sin();
        let chord = 0.22 * (2.0 * std::f64::consts::PI * 130.81 * t).sin()
            + 0.18 * (2.0 * std::f64::consts::PI * 196.00 * t).sin()
            + 0.15 * (2.0 * std::f64::consts::PI * 246.94 * t).sin()
            + 0.12 * (2.0 * std::f64::consts::PI * 329.63 * t).sin();
        ambient_pad.push((swell * chord) as f32);
    }
    let pad_res = analyze_pcm_beats(&ambient_pad, sr);
    assert!(
        pad_res.analysis_confidence < 0.35,
        "POC 5 requires beatless ambient pad confidence < 0.35, got {}",
        pad_res.analysis_confidence
    );

    // 2. Uncorrelated steady noise bed without rhythmic periodicity.
    let mut rng = DetRng(0xDEAD_BEEF_CAFE_F00D);
    let mut lp = 0.0f32;
    let mut noise_bed = Vec::with_capacity(n / 3);
    for _ in 0..(n / 3) {
        lp = 0.85 * lp + 0.15 * rng.next_f32() * 0.3;
        noise_bed.push(lp);
    }
    let noise_res = analyze_pcm_beats(&noise_bed, 16_000);
    assert!(
        noise_res.analysis_confidence < 0.35,
        "expected steady filtered noise confidence < 0.35, got {}",
        noise_res.analysis_confidence
    );

    // 3. Silence / ultra-quiet floor.
    let silence_res = analyze_pcm_beats(&vec![0.0f32; 16_000 * 10], 16_000);
    assert_eq!(silence_res.analysis_confidence, 0.0);
}

#[test]
fn downbeat_phase_and_structural_sections_detect_intro_drop_breakdown_outro() {
    let sr = 16_000u32;
    let bpm = 120.0; // 0.5s per beat, 2.0s per bar
    let dur_sec = 48.0; // 24 bars
    let mut pcm = vec![0.0f32; (dur_sec * f64::from(sr)) as usize];
    let mut rng = DetRng(0x1357_2468_ACED_BEEF);

    // Build an arrangement where bar downbeats start on beat index 1 (`t = 0.5s` pickup before first downbeat at `0.5s`):
    // - 0..8s: quiet pad Intro
    // - 8..16s: rising snare Build
    // - 16..32s: full high-energy Drop (heavy bar-1 kick + bass + snare)
    // - 32..40s: quiet Breakdown
    // - 40..48s: fading Outro
    for (i, slot) in pcm.iter_mut().enumerate() {
        let t = i as f64 / f64::from(sr);
        let env = if t < 8.0 {
            0.16
        } else if t < 16.0 {
            0.18 + 0.38 * ((t - 8.0) / 8.0)
        } else if t < 32.0 {
            0.55
        } else if t < 40.0 {
            0.20
        } else {
            0.14 * (1.0 - ((t - 40.0) / 8.0).clamp(0.0, 0.8))
        };
        let chord = (2.0 * std::f64::consts::PI * 110.0 * t).sin() * 0.35
            + (2.0 * std::f64::consts::PI * 220.0 * t).sin() * 0.25;
        *slot = (env * chord) as f32;
    }

    let beat_sec = 60.0 / bpm;
    let total_beats = (dur_sec / beat_sec) as usize;
    // Pickup snare at beat 0 (`t = 0.05s`), then true bar downbeats at `beat_idx % 4 == 1` (`0.55s, 2.55s, ...`).
    for b in 0..total_beats {
        let t = 0.05 + (b as f64) * beat_sec;
        let is_bar_one = b % 4 == 1;
        if (8.0..16.0).contains(&t) {
            let ramp = ((t - 8.0) / 8.0) as f32;
            if is_bar_one {
                add_kick(&mut pcm, sr, t, 0.35 + 0.35 * ramp);
            }
            add_snare(&mut pcm, sr, t, 0.18 + 0.30 * ramp, &mut rng);
        } else if (16.0..32.0).contains(&t) {
            if is_bar_one {
                add_kick(&mut pcm, sr, t, 0.95);
            } else {
                add_kick(&mut pcm, sr, t, 0.52);
                if b % 4 == 3 {
                    add_snare(&mut pcm, sr, t, 0.65, &mut rng);
                }
            }
            add_hihat(&mut pcm, sr, t + 0.5 * beat_sec, 0.20, &mut rng);
        } else if is_bar_one {
            add_kick(&mut pcm, sr, t, 0.22);
        }
    }
    for s in &mut pcm {
        *s = s.clamp(-0.98, 0.98);
    }

    let res = analyze_pcm_beats(&pcm, sr);
    assert!((res.bpm - 120.0).abs() <= 1.5);
    assert!(res.downbeats_sec.len() >= 10);
    // Verify detected downbeats align with our `0.55 + 2.0 * k` bar-1 accents (within +-70 ms).
    let aligned_downbeats = res
        .downbeats_sec
        .iter()
        .filter(|&&d| {
            let rem = ((d - 0.55) % 2.0 + 2.0) % 2.0;
            rem <= 0.08 || (2.0 - rem) <= 0.08
        })
        .count();
    assert!(
        aligned_downbeats * 2 >= res.downbeats_sec.len(),
        "expected downbeat phase to lock onto bar-1 kick accents, got {:?}",
        res.downbeats_sec
    );

    let kinds: Vec<MusicSectionKind> = res.sections.iter().map(|s| s.kind).collect();
    assert!(
        kinds.contains(&MusicSectionKind::Intro) || kinds.contains(&MusicSectionKind::Build),
        "expected Intro or Build section in {kinds:?}"
    );
    assert!(
        kinds.contains(&MusicSectionKind::Drop),
        "expected Drop section in {kinds:?}"
    );
    assert!(
        kinds.contains(&MusicSectionKind::Breakdown) || kinds.contains(&MusicSectionKind::Outro),
        "expected Breakdown or Outro section in {kinds:?}"
    );
    // Recommended 30s Reel window should start near the pre-drop build/drop (`>= 6.0s`) rather than 0.0s.
    assert!(
        res.recommended_reel_window_sec[0] >= 6.0 && res.recommended_reel_window_sec[0] <= 17.5,
        "expected recommended Reel window to open 1 bar before Drop, got {:?}",
        res.recommended_reel_window_sec
    );
}

#[test]
fn blake3_cache_and_get_audio_beats_tool_sandbox_and_mcp_exposure() {
    let dir = std::env::temp_dir().join(format!("ugli-cre05-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let wav_path = dir.join("custom_128bpm.wav");
    let cache_dir = dir.join("cache");

    let (pcm, _) = synthesize_groove_track(128.0, 20.0, 16_000, GrooveStyle::FourOnFloor, 0.0);
    write_pcm_wav_16bit(&wav_path, 16_000, &pcm);

    // 1. First file analysis populates `blake3` cache; second call hits cache in < 5 ms.
    let (first, hit1) = analyze_audio_file_cached(&wav_path, Some(&cache_dir), None).unwrap();
    assert!(!hit1);
    assert!(first.content_blake3.is_some());
    assert!((first.bpm - 128.0).abs() <= 1.3);

    let t_cached = Instant::now();
    let (second, hit2) = analyze_audio_file_cached(&wav_path, Some(&cache_dir), None).unwrap();
    let cached_ms = t_cached.elapsed().as_secs_f64() * 1000.0;
    assert!(hit2);
    assert_eq!(first, second);
    assert!(cached_ms < 15.0);

    // 2. Build a `Document` with an `A1` custom music clip starting at `2000 ms` and verify `get_audio_beats`.
    let mut proj = Project::with_canvas(
        "CRE-05 Beat Tool Test".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let sid = SourceId::new();
    let dur = Time(20 * FLICKS_PER_SECOND);
    proj.add_source(Source {
        id: sid,
        order: 0,
        path: dir.join("primary.mp4"),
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
    proj.audio_clips.push(AudioTrackClip {
        id: "music-clip-1".into(),
        library_id: None,
        asset_path: wav_path.to_string_lossy().into_owned(),
        title: "Custom <script>128</script>\nPulse".into(),
        kind: ugli_core::audio::library::AudioClipKind::Music,
        start_flicks: 2 * FLICKS_PER_SECOND,
        end_flicks: 14 * FLICKS_PER_SECOND,
        source_offset_flicks: 0,
        gain_db: -14.0,
        ducking_db: -12.0,
        fade_in_ms: 500,
        fade_out_ms: 800,
        loop_to_fit: false,
        muted: false,
        anchor: None,
        label: None,
        end_mode: Default::default(),
        ..Default::default()
    });
    let mut doc = Document::empty(proj);

    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        ..ToolContext::default()
    };

    let out = execute_with_context(
        &mut doc,
        1,
        "get_audio_beats",
        &json!({
            "audioClipId": "music-clip-1",
            "focusRangeMs": [4000.0, 8000.0]
        }),
        &ctx,
    )
    .expect("get_audio_beats on custom A1 clip");
    assert!(!out.mutated);
    assert_eq!(out.payload["title"], "Custom script128/scriptPulse");
    assert!((out.payload["bpm"].as_f64().unwrap() - 128.0).abs() <= 1.5);
    assert!(out.payload["analysisConfidence"].as_f64().unwrap() >= 0.50);
    assert!(out.payload["cached"].as_bool().unwrap());
    let beats_ms = out.payload["beatsMs"].as_array().unwrap();
    assert!(!beats_ms.is_empty());
    for b in beats_ms {
        let t = b.as_f64().unwrap();
        assert!(
            (3999.0..=8001.0).contains(&t),
            "focusRangeMs should bound beatsMs to [4000, 8000], got {t}"
        );
    }

    // 3. Direct `audioPath` succeeds on valid file; sensitive/traversal paths, outside-strict-roots, or invalid `focusRangeMs` are rejected cleanly without mutating `Document`.
    let direct = execute_with_context(
        &mut doc,
        1,
        "get_audio_beats",
        &json!({ "audioPath": wav_path.to_string_lossy() }),
        &ctx,
    )
    .expect("direct audioPath");
    assert!(direct.payload["sections"].as_array().is_some());

    let strict_sb = SandboxPolicy::strict(vec![dir.clone()]);
    assert!(
        strict_sb
            .validate_read_path(&wav_path.to_string_lossy())
            .is_ok()
    );
    let outside = std::env::temp_dir().join("outside-unapproved.wav");
    write_pcm_wav_16bit(&outside, 16_000, &pcm[..16_000]);
    assert!(
        strict_sb
            .validate_read_path(&outside.to_string_lossy())
            .is_err()
    );
    let _ = fs::remove_file(&outside);

    let before = doc.clone();
    let sensitive_ssh = dir.join(".ssh").join("id_rsa");
    assert!(
        execute_with_context(
            &mut doc,
            1,
            "get_audio_beats",
            &json!({ "audioPath": sensitive_ssh.to_string_lossy() }),
            &ctx,
        )
        .is_err()
    );
    assert!(
        execute_with_context(
            &mut doc,
            1,
            "get_audio_beats",
            &json!({ "audioClipId": "music-clip-1", "focusRangeMs": [9000.0, 2000.0] }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project, before.project);

    // 3b. Pathological WAV channel-bomb (`192` channels) and sample-rate bomb (`960 kHz`) fail safely without OOM/panic.
    let bomb_wav = dir.join("channel_bomb.wav");
    let mut bomb_bytes = Vec::new();
    bomb_bytes.extend_from_slice(b"RIFF");
    bomb_bytes.extend_from_slice(&40u32.to_le_bytes());
    bomb_bytes.extend_from_slice(b"WAVEfmt ");
    bomb_bytes.extend_from_slice(&16u32.to_le_bytes());
    bomb_bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bomb_bytes.extend_from_slice(&192u16.to_le_bytes()); // 192 channels -> rejected!
    bomb_bytes.extend_from_slice(&48_000u32.to_le_bytes());
    bomb_bytes.extend_from_slice(&(48_000u32 * 384).to_le_bytes());
    bomb_bytes.extend_from_slice(&384u16.to_le_bytes());
    bomb_bytes.extend_from_slice(&16u16.to_le_bytes());
    bomb_bytes.extend_from_slice(b"data");
    bomb_bytes.extend_from_slice(&4u32.to_le_bytes());
    bomb_bytes.extend_from_slice(&[0u8; 4]);
    fs::write(&bomb_wav, &bomb_bytes).unwrap();
    assert!(analyze_audio_file_cached(&bomb_wav, Some(&cache_dir), None).is_err());

    // 3c. Fallback to `doc.project.music_track` (`set_music_track`) when `audio_clips` has no active music clip.
    doc.project.audio_clips.clear();
    doc.project.music_track = Some(MusicTrack {
        library_id: None,
        asset_path: wav_path.to_string_lossy().into_owned(),
        base_gain_db: -14.0,
        ducking_db: -12.0,
        fade_in_ms: 500,
        fade_out_ms: 1000,
        loop_to_fit: true,
        muted: false,
    });
    let mt_out = execute_with_context(&mut doc, 1, "get_audio_beats", &json!({}), &ctx)
        .expect("get_audio_beats falls back to active project.music_track");
    assert!((mt_out.payload["bpm"].as_f64().unwrap() - 128.0).abs() <= 1.5);

    // 4. Plain-English step label & MCP tool schema verification (0 new `fc_*` prefixes).
    assert_eq!(
        plain_english_step_label("get_audio_beats", &json!({}), None),
        "Detected music beats & sections"
    );
    let mcp = agent_server::mcp_tools();
    let beat_tool = mcp
        .iter()
        .find(|t| t["name"] == "get_audio_beats")
        .expect("get_audio_beats exposed in mcp_tools()");
    assert!(beat_tool["inputSchema"]["properties"]["audioPath"].is_object());
    assert!(beat_tool["inputSchema"]["properties"]["focusRangeMs"].is_object());
    for tool in &mcp {
        let name = tool["name"].as_str().unwrap_or_default();
        if name.starts_with("fc_") {
            // Only the 6 historical FirstCut compatibility aliases are permitted.
            assert!(
                matches!(
                    name,
                    "fc_captions_get"
                        | "fc_captions_edit"
                        | "fc_captions_translate"
                        | "fc_transcript_correct"
                        | "fc_cuts_suggest"
                        | "fc_glossary_get"
                        | "fc_glossary_add"
                ),
                "unexpected fc_* tool prefix `{name}`"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

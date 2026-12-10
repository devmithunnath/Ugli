//! Audio graph for an immutable movie revision. Music runs on the edited sequence clock.
use super::MovieRenderPlan;
use crate::{api::dto::KeptRecord, export::ExportError};

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SpeechSpanSec {
    pub start_sec: f64,
    pub end_sec: f64,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct DuckingRamp {
    pub start_sec: f64,
    pub end_sec: f64,
    pub start_linear: f64,
    pub end_linear: f64,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct A2ClipDuckingPlan {
    /// Piecewise non-overlapping linear volume ramps in clip-local seconds (including fade-in/out).
    pub ramps: Vec<DuckingRamp>,
    /// FFmpeg `volume=eval=frame:volume='<expr>'` expression in clip-local seconds `t` (base gain + ducking).
    pub ffmpeg_volume_expr: String,
    /// True when at least one speech span overlaps the clip and causes time-varying attenuation.
    pub has_speech_ducking: bool,
}

/// Project kept transcript word spans onto post-`xfade` rendered-timeline seconds for speech-aware A2 ducking.
pub(crate) fn compute_edited_speech_spans(doc: &crate::project::Document) -> Vec<SpeechSpanSec> {
    let Ok(clock) = crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
    else {
        return Vec::new();
    };
    if doc.words.is_empty() || clock.segments.is_empty() {
        return Vec::new();
    }
    let fps = crate::time::FLICKS_PER_SECOND as f64;
    let mut raw: Vec<(f64, f64)> = Vec::new();
    for seg in &clock.segments {
        let s0 = seg.source_start_flicks;
        let s1 = seg.source_end_flicks;
        let seg_start_sec = seg.rendered_start_ms / 1000.0;
        let sid_str = seg.source_id.as_uuid().to_string();
        let has_speed = doc
            .project
            .speed_segments
            .iter()
            .any(|sp| sp.source_id == sid_str);
        for w in &doc.words {
            if w.source_id != seg.source_id {
                continue;
            }
            let a = w.range.start().0.max(s0);
            let b = w.range.end().0.min(s1);
            if b <= a {
                continue;
            }
            let (start_sec, end_sec) = if has_speed {
                let da = crate::model::speed::speed_adjusted_duration_ms(
                    &sid_str,
                    s0,
                    a,
                    &doc.project.speed_segments,
                ) / 1000.0;
                let db = crate::model::speed::speed_adjusted_duration_ms(
                    &sid_str,
                    s0,
                    b,
                    &doc.project.speed_segments,
                ) / 1000.0;
                (seg_start_sec + da, seg_start_sec + db)
            } else {
                (
                    seg_start_sec + (a - s0) as f64 / fps,
                    seg_start_sec + (b - s0) as f64 / fps,
                )
            };
            raw.push((start_sec, end_sec));
        }
    }
    if raw.is_empty() {
        return Vec::new();
    }
    raw.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    // Merge inter-word gaps shorter than 0.35s so speech stays smoothly ducked while real pauses (>=0.5s) recover.
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (s, e) in raw {
        if let Some(last) = merged.last_mut()
            && s <= last.1 + 0.35
        {
            last.1 = last.1.max(e);
            continue;
        }
        merged.push((s, e));
    }
    // Cap complexity for very long timelines by iteratively merging the narrowest gap above 40 spans.
    while merged.len() > 40 {
        let mut best_idx = 0usize;
        let mut best_gap = f64::INFINITY;
        for i in 0..(merged.len() - 1) {
            let gap = merged[i + 1].0 - merged[i].1;
            if gap < best_gap {
                best_gap = gap;
                best_idx = i;
            }
        }
        let next_end = merged[best_idx + 1].1;
        merged[best_idx].1 = merged[best_idx].1.max(next_end);
        merged.remove(best_idx + 1);
    }
    merged
        .into_iter()
        .map(|(start_sec, end_sec)| SpeechSpanSec { start_sec, end_sec })
        .collect()
}

fn db_to_linear(db: f64) -> f64 {
    10_f64.powf(db / 20.0).clamp(0.0, 2.0)
}

fn eval_piecewise(knots: &[(f64, f64)], t: f64) -> f64 {
    if knots.is_empty() {
        return 1.0;
    }
    if t <= knots[0].0 {
        return knots[0].1;
    }
    for win in knots.windows(2) {
        let (t0, v0) = win[0];
        let (t1, v1) = win[1];
        if t <= t1 {
            if (t1 - t0).abs() < 1e-6 {
                return v1;
            }
            let frac = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
            return v0 + (v1 - v0) * frac;
        }
    }
    knots.last().map(|k| k.1).unwrap_or(1.0)
}

fn dedup_knots(mut knots: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    knots.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (t, v) in knots {
        if let Some(last) = out.last_mut()
            && (t - last.0).abs() < 1e-4
        {
            last.1 = v;
            continue;
        }
        out.push((t, v));
    }
    out
}

fn build_ffmpeg_volume_expr(knots: &[(f64, f64)], fallback_linear: f64) -> String {
    if knots.len() < 2 {
        return format!("{fallback_linear:.5}");
    }
    let mut segs: Vec<(f64, String)> = Vec::new();
    for win in knots.windows(2) {
        let (t0, v0) = win[0];
        let (t1, v1) = win[1];
        if t1 - t0 < 1e-4 {
            continue;
        }
        let expr = if (v1 - v0).abs() < 1e-4 {
            format!("{v0:.5}")
        } else {
            let slope = (v1 - v0) / (t1 - t0);
            format!("({v0:.5}+({slope:.5})*(t-{t0:.4}))")
        };
        segs.push((t1, expr));
    }
    if segs.is_empty() {
        return format!("{fallback_linear:.5}");
    }
    if segs.len() == 1 {
        return segs[0].1.clone();
    }
    let mut acc = segs.last().unwrap().1.clone();
    for (t_end, expr) in segs[..segs.len() - 1].iter().rev() {
        acc = format!("if(lt(t,{t_end:.4}),{expr},{acc})");
    }
    acc
}

/// Shared Rust speech-aware ducking planner used identically by AVFoundation preview and FFmpeg export.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn plan_a2_clip_ducking(
    clip_start_sec: f64,
    clip_end_sec: f64,
    gain_db: f64,
    ducking_db: f64,
    fade_in_ms: u32,
    fade_out_ms: u32,
    is_sfx: bool,
    speech_spans: Vec<SpeechSpanSec>,
) -> A2ClipDuckingPlan {
    let eff_duck = if is_sfx { 0.0 } else { ducking_db };
    plan_bus_clip_ducking_internal(
        clip_start_sec,
        clip_end_sec,
        gain_db,
        eff_duck,
        fade_in_ms,
        fade_out_ms,
        0.12,
        0.28,
        speech_spans,
    )
}

/// Fast-transient (`25 ms` attack / `80 ms` release) per-SFX voiceover masking planner (`CRE-04`):
/// applies each SFX's catalog `under_voiceover_db` (`-1..-8 dB`) ONLY while overlapping spoken V1 dialogue,
/// hitting at full `0 dB` catalog punch during silent narrative pauses!
pub fn plan_sfx_voiceover_ducking(
    clip_start_sec: f64,
    clip_end_sec: f64,
    gain_db: f64,
    under_voiceover_db: f64,
    fade_in_ms: u32,
    fade_out_ms: u32,
    speech_spans: Vec<SpeechSpanSec>,
) -> A2ClipDuckingPlan {
    plan_bus_clip_ducking_internal(
        clip_start_sec,
        clip_end_sec,
        gain_db,
        under_voiceover_db,
        fade_in_ms,
        fade_out_ms,
        0.025,
        0.080,
        speech_spans,
    )
}

#[allow(clippy::too_many_arguments)]
fn plan_bus_clip_ducking_internal(
    clip_start_sec: f64,
    clip_end_sec: f64,
    gain_db: f64,
    ducking_db: f64,
    fade_in_ms: u32,
    fade_out_ms: u32,
    attack: f64,
    release: f64,
    speech_spans: Vec<SpeechSpanSec>,
) -> A2ClipDuckingPlan {
    let dur = (clip_end_sec - clip_start_sec).max(0.0);
    let base_lin = db_to_linear(gain_db);
    if dur <= 0.001 {
        return A2ClipDuckingPlan {
            ramps: Vec::new(),
            ffmpeg_volume_expr: format!("{base_lin:.5}"),
            has_speech_ducking: false,
        };
    }

    let duck_lin = if ducking_db >= -0.05 {
        base_lin
    } else {
        db_to_linear(gain_db + ducking_db)
    };

    // Clip-local speech intervals
    let mut local_speech: Vec<(f64, f64)> = if ducking_db >= -0.05 {
        Vec::new()
    } else {
        speech_spans
            .into_iter()
            .filter_map(|s| {
                let a = (s.start_sec - clip_start_sec).max(0.0);
                let b = (s.end_sec - clip_start_sec).min(dur);
                (b > a + 0.01).then_some((a, b))
            })
            .collect()
    };
    local_speech.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged_speech: Vec<(f64, f64)> = Vec::new();
    for (a, b) in local_speech {
        if let Some(last) = merged_speech.last_mut()
            && a <= last.1 + 0.35
        {
            last.1 = last.1.max(b);
            continue;
        }
        merged_speech.push((a, b));
    }

    let has_speech_ducking = !merged_speech.is_empty();

    // Build pure ducking knots in clip-local time [0, dur]
    let mut duck_knots: Vec<(f64, f64)> = Vec::new();
    if !has_speech_ducking {
        duck_knots.push((0.0, base_lin));
        duck_knots.push((dur, base_lin));
    } else {
        let mut cursor = 0.0_f64;
        let first_starts_ducked = merged_speech[0].0 <= 0.02;
        duck_knots.push((
            0.0,
            if first_starts_ducked {
                duck_lin
            } else {
                base_lin
            },
        ));
        for (idx, (s, e)) in merged_speech.iter().copied().enumerate() {
            let att_start = (s - attack).max(cursor);
            if att_start > cursor + 0.005 {
                duck_knots.push((att_start, base_lin));
            }
            if s > att_start + 0.005 {
                duck_knots.push((s, duck_lin));
            } else if idx > 0 {
                duck_knots.push((s.max(cursor), duck_lin));
            }
            duck_knots.push((e, duck_lin));
            let next_start = merged_speech
                .get(idx + 1)
                .map(|n| (n.0 - attack).max(e))
                .unwrap_or(dur);
            let rel_end = (e + release).min(next_start).min(dur);
            if rel_end > e + 0.005 {
                duck_knots.push((rel_end, base_lin));
                cursor = rel_end;
            } else {
                cursor = e;
            }
        }
        if cursor < dur - 0.005 {
            let final_val = if merged_speech.last().is_some_and(|l| l.1 >= dur - 0.02) {
                duck_lin
            } else {
                base_lin
            };
            duck_knots.push((dur, final_val));
        }
    }
    let duck_knots = dedup_knots(duck_knots);
    let ffmpeg_volume_expr = build_ffmpeg_volume_expr(&duck_knots, base_lin);

    // Combine ducking knots with fade-in & fade-out for AVFoundation setVolumeRamp
    let fade_in = (f64::from(fade_in_ms) / 1000.0).min(dur * 0.45);
    let fade_out = (f64::from(fade_out_ms) / 1000.0).min(dur * 0.45);
    let mut times: Vec<f64> = duck_knots.iter().map(|k| k.0).collect();
    times.push(0.0);
    times.push(dur);
    if fade_in > 0.005 {
        times.push(fade_in);
    }
    if fade_out > 0.005 {
        times.push((dur - fade_out).max(0.0));
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let mut uniq_times: Vec<f64> = Vec::new();
    for t in times {
        if uniq_times.last().is_none_or(|prev| (t - prev).abs() > 1e-4) {
            uniq_times.push(t);
        }
    }
    let fade_mult = |t: f64| -> f64 {
        let mut m = 1.0_f64;
        if fade_in > 0.005 && t < fade_in {
            m *= (t / fade_in).clamp(0.0, 1.0);
        }
        if fade_out > 0.005 && t > dur - fade_out {
            m *= ((dur - t) / fade_out).clamp(0.0, 1.0);
        }
        m
    };
    let mut ramps = Vec::new();
    for win in uniq_times.windows(2) {
        let t0 = win[0];
        let t1 = win[1];
        if t1 - t0 < 1e-4 {
            continue;
        }
        let v0 = eval_piecewise(&duck_knots, t0) * fade_mult(t0);
        let v1 = eval_piecewise(&duck_knots, t1) * fade_mult(t1);
        ramps.push(DuckingRamp {
            start_sec: t0,
            end_sec: t1,
            start_linear: v0,
            end_linear: v1,
        });
    }

    A2ClipDuckingPlan {
        ramps,
        ffmpeg_volume_expr,
        has_speech_ducking,
    }
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MovieMusicInput {
    pub path: String,
    pub repeat_to_fit: bool,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MovieAudioGraph {
    pub filters: Vec<String>,
    pub output: Option<String>,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl MovieRenderPlan {
    pub fn edited_speech_spans(&self) -> Vec<SpeechSpanSec> {
        self.speech_spans.clone()
    }

    pub fn music_input(&self) -> Option<MovieMusicInput> {
        self.music
            .as_ref()
            .filter(|track| !track.muted)
            .map(|track| MovieMusicInput {
                path: track.asset_path.clone(),
                repeat_to_fit: track.loop_to_fit,
            })
    }

    pub fn delivery_has_audio(&self, kept: Vec<KeptRecord>, overlay_tracks: Vec<u32>) -> bool {
        self.music_input().is_some()
            || self.has_active_a2_audio
            || !overlay_tracks.is_empty()
            || self.facts.as_ref().is_some_and(|facts| {
                facts
                    .sources
                    .iter()
                    .filter(|source| source.has_audio)
                    .any(|source| {
                        let id = source.id.as_uuid().to_string();
                        kept.iter().any(|span| span.source_id == id)
                    })
            })
    }

    pub fn audible_overlays(&self, kept: Vec<KeptRecord>) -> Vec<u32> {
        self.overlays
            .iter()
            .enumerate()
            .filter(|(_, overlay)| {
                !overlay.mute_overlay_audio
                    && kept.iter().any(|span| {
                        span.source_id == overlay.source_id
                            && overlay.start_flicks < span.end_flicks
                            && overlay.end_flicks > span.start_flicks
                    })
            })
            .map(|(index, _)| index as u32)
            .collect()
    }
}
impl MovieRenderPlan {
    fn finish_movie_audio(
        &self,
        primary: Option<String>,
        music_input: u32,
        seconds: f64,
    ) -> Result<MovieAudioGraph, ExportError> {
        if !seconds.is_finite() || seconds <= 0. {
            return Err(ExportError::InvalidEdit);
        }
        let mut filters = vec![];
        let mut output = primary;
        if let Some(track) = self.music.as_ref().filter(|track| !track.muted) {
            let fade_in = (f64::from(track.fade_in_ms) / 1000.).min(seconds);
            let fade_out = (f64::from(track.fade_out_ms) / 1000.).min(seconds);
            let mut music = format!(
                "[{music_input}:a:0]aresample=48000:first_pts=0,aformat=sample_fmts=fltp:channel_layouts=stereo,apad,atrim=duration={seconds},volume={}dB",
                track.base_gain_db
            );
            if fade_in > 0. {
                music.push_str(&format!(",afade=t=in:d={fade_in}"));
            }
            if fade_out > 0. {
                music.push_str(&format!(
                    ",afade=t=out:st={}:d={fade_out}",
                    seconds - fade_out
                ));
            }
            filters.push(format!("{music}[musicbed]"));
            if let Some(label) = output {
                let mut bed = "musicbed";
                let mut dialogue = label.as_str();
                if track.ducking_db < 0. {
                    // Blend compressed and dry music to bound attenuation at the requested dB.
                    let dry = 10_f64.powf(track.ducking_db / 20.);
                    filters.push(format!("[{dialogue}]asplit[dialogue][sidechain];[musicbed]asplit[musicdry][musicwet];[musicwet][sidechain]sidechaincompress=threshold=0.02:ratio=12:attack=25:release=280[compressed];[musicdry][compressed]amix=weights='{dry} {}':normalize=0[ducked]",1.-dry));
                    bed = "ducked";
                    dialogue = "dialogue";
                }
                filters.push(format!("[{dialogue}][{bed}]amix=inputs=2:duration=longest:dropout_transition=0:normalize=0,atrim=duration={seconds}[musicmix]"));
                output = Some("musicmix".into());
            } else {
                output = Some("musicbed".into());
            }
        }
        Ok(MovieAudioGraph { filters, output })
    }
}

#[derive(Clone)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct AudioSlice {
    pub source: String,
    pub input: u32,
    pub start: i64,
    pub end: i64,
    pub primary: Option<u32>,
    pub system: Option<u32>,
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct AudioStemSelection {
    pub primary: Option<u32>,
    pub system: Option<u32>,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn movie_audio_stems(labels: Vec<String>) -> AudioStemSelection {
    let labels: Vec<_> = labels
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    let system = labels
        .iter()
        .position(|s| matches!(s.as_str(), "system audio" | "desktop audio"));
    let primary = labels
        .iter()
        .position(|s| matches!(s.as_str(), "microphone" | "mic"))
        .or_else(|| (0..labels.len()).find(|i| Some(*i) != system));
    AudioStemSelection {
        primary: primary.map(|i| i as u32),
        system: system.map(|i| i as u32),
    }
}

fn seconds(t: i64) -> f64 {
    t as f64 / crate::time::FLICKS_PER_SECOND as f64
}

fn slice_rendered_duration_sec(
    s: &AudioSlice,
    speed_segments: &[crate::model::speed::ClipSpeedSegment],
) -> f64 {
    if speed_segments.iter().any(|sp| sp.source_id == s.source) {
        crate::model::speed::speed_adjusted_duration_ms(&s.source, s.start, s.end, speed_segments)
            / 1000.0
    } else {
        seconds(s.end - s.start)
    }
}

fn resolved_slice_transitions(
    slices: &[AudioSlice],
    transitions: &[crate::model::transition::ClipTransition],
    speed_segments: &[crate::model::speed::ClipSpeedSegment],
) -> (
    std::collections::HashMap<usize, f64>,
    std::collections::HashMap<usize, f64>,
    std::collections::HashMap<usize, f64>,
) {
    let mut overlaps = std::collections::HashMap::new();
    let mut lead_ins = std::collections::HashMap::new();
    let mut trails = std::collections::HashMap::new();
    if slices.len() < 2 || transitions.is_empty() {
        return (overlaps, lead_ins, trails);
    }
    let durations_ms: Vec<i64> = slices
        .iter()
        .map(|s| (slice_rendered_duration_sec(s, speed_segments) * 1000.0).round() as i64)
        .collect();
    for r in crate::model::transition::resolve_effective_transitions(&durations_ms, transitions) {
        overlaps.insert(
            r.seam_index as usize,
            f64::from(r.effective_duration_ms) / 1000.0,
        );
    }
    // J-cuts (`audio_lead_in_ms`) & L-cuts (`audio_trail_ms`), safely clamped to source handles & clip bounds.
    for tr in transitions {
        let seam = tr.seam_index as usize;
        if seam + 1 >= slices.len() {
            continue;
        }
        let left_dur = slice_rendered_duration_sec(&slices[seam], speed_segments);
        let right_dur = slice_rendered_duration_sec(&slices[seam + 1], speed_segments);
        if tr.audio_lead_in_ms > 0 {
            let max_handle = seconds(slices[seam + 1].start).max(0.0);
            let lead_sec = (f64::from(tr.audio_lead_in_ms) / 1000.0)
                .min(max_handle)
                .min(left_dur * 0.45);
            if lead_sec >= 0.02 {
                lead_ins.insert(seam, lead_sec);
                let entry = overlaps.entry(seam).or_insert(0.0);
                *entry = entry.max(lead_sec);
            }
        }
        if tr.audio_trail_ms > 0 {
            let trail_sec = (f64::from(tr.audio_trail_ms) / 1000.0).min(right_dur * 0.45);
            if trail_sec >= 0.02 {
                trails.insert(seam, trail_sec);
                let entry = overlaps.entry(seam).or_insert(0.0);
                *entry = entry.max(trail_sec);
            }
        }
    }
    (overlaps, lead_ins, trails)
}

fn is_contiguous_split_seam(left: &AudioSlice, right: &AudioSlice) -> bool {
    left.source == right.source && left.end == right.start
}

fn slice_primary_or_wet_blend(
    s: &AudioSlice,
    a: u32,
    s0: f64,
    s1: f64,
    tag: &str,
    wet_stems: Option<&std::collections::HashMap<String, (u32, f64)>>,
    filters: &mut Vec<String>,
) -> String {
    if let Some(&(wet_in, raw_mix)) = wet_stems.and_then(|m| m.get(&s.source)) {
        let mix = raw_mix.clamp(0.0, 1.0);
        if mix >= 0.9999 {
            return format!(
                "[{wet_in}:a:0]atrim=start={s0:.9}:end={s1:.9},asetpts=PTS-STARTPTS,aresample=48000:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo"
            );
        }
        if mix > 0.0001 {
            let dry_l = format!("vidry_{tag}");
            let wet_l = format!("viwet_{tag}");
            filters.push(format!(
                "[{}:a:{a}]atrim=start={s0:.9}:end={s1:.9},asetpts=PTS-STARTPTS,aresample=48000:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo[{dry_l}]",
                s.input
            ));
            filters.push(format!(
                "[{wet_in}:a:0]atrim=start={s0:.9}:end={s1:.9},asetpts=PTS-STARTPTS,aresample=48000:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo[{wet_l}]"
            ));
            let dry_w = 1.0 - mix;
            return format!(
                "[{dry_l}][{wet_l}]amix=inputs=2:duration=first:dropout_transition=0:weights='{dry_w:.5} {mix:.5}':normalize=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo"
            );
        }
    }
    format!(
        "[{}:a:{a}]atrim=start={s0:.9}:end={s1:.9},asetpts=PTS-STARTPTS,aresample=48000:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo",
        s.input
    )
}

#[allow(clippy::too_many_arguments)]
fn bus_chain_with_wet_stems(
    slices: &[AudioSlice],
    system: bool,
    speed_segments: &[crate::model::speed::ClipSpeedSegment],
    seam_overlaps_sec: &std::collections::HashMap<usize, f64>,
    seam_lead_in_sec: &std::collections::HashMap<usize, f64>,
    seam_trail_sec: &std::collections::HashMap<usize, f64>,
    wet_stems: Option<&std::collections::HashMap<String, (u32, f64)>>,
    filters: &mut Vec<String>,
) -> String {
    use crate::model::speed::{SpeedAudioMode, build_chained_atempo_filter, partition_speed_spans};

    let eff_wet = if system { None } else { wet_stems };
    let bus = if system { "desktop" } else { "primary" };
    let mut slice_labels = Vec::with_capacity(slices.len());
    let fps = crate::time::FLICKS_PER_SECOND as f64;
    for (i, s) in slices.iter().enumerate() {
        let stream = if system { s.system } else { s.primary };
        let lead_in = if i > 0 {
            seam_lead_in_sec.get(&(i - 1)).copied().unwrap_or(0.0)
        } else {
            0.0
        };
        let trail_out = seam_trail_sec.get(&i).copied().unwrap_or(0.0);
        let eff_start_flk = (s.start - (lead_in * fps).round() as i64).max(0);
        let eff_end_flk = s.end + (trail_out * fps).round() as i64;
        let spans = partition_speed_spans(&s.source, eff_start_flk, eff_end_flk, speed_segments);
        let has_non_unit_speed = spans
            .iter()
            .any(|sp| (sp.rate - 1.0).abs() > 1e-5 || sp.audio_mode == SpeedAudioMode::Mute);

        let (mut trim, duration) = if !has_non_unit_speed || spans.is_empty() {
            let trim_start_sec = (seconds(s.start) - lead_in).max(0.0);
            let trim_end_sec = seconds(s.end) + trail_out;
            let dur = (trim_end_sec - trim_start_sec).max(0.01);
            let mut base = if let Some(a) = stream {
                let prefix = slice_primary_or_wet_blend(
                    s,
                    a,
                    trim_start_sec,
                    trim_end_sec,
                    &format!("{bus}{i}"),
                    eff_wet,
                    filters,
                );
                format!("{prefix},apad")
            } else {
                "anullsrc=r=48000:cl=stereo".into()
            };
            base.push_str(&format!(",atrim=duration={dur:.9},asetpts=PTS-STARTPTS"));
            (base, dur)
        } else if spans.len() == 1 {
            let sp = &spans[0];
            let dur = sp.rendered_duration_sec().max(0.01);
            let base = if let Some(a) = stream
                && (sp.audio_mode == SpeedAudioMode::PitchPreserved
                    || (sp.rate - 1.0).abs() <= 1e-5)
            {
                let s0 = seconds(sp.start_flicks);
                let s1 = seconds(sp.end_flicks);
                let atempo = build_chained_atempo_filter(sp.rate);
                let tempo_part = if atempo.is_empty() {
                    String::new()
                } else {
                    format!(",{atempo}")
                };
                let prefix = slice_primary_or_wet_blend(
                    s,
                    a,
                    s0,
                    s1,
                    &format!("{bus}{i}_0"),
                    eff_wet,
                    filters,
                );
                format!("{prefix}{tempo_part},apad,atrim=duration={dur:.9},asetpts=PTS-STARTPTS")
            } else {
                format!(
                    "anullsrc=r=48000:cl=stereo,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,atrim=duration={dur:.9},asetpts=PTS-STARTPTS"
                )
            };
            (base, dur)
        } else {
            let mut sub_labels = Vec::with_capacity(spans.len());
            let mut total_dur = 0.0f64;
            for (k, sp) in spans.iter().enumerate() {
                let sub_dur = sp.rendered_duration_sec().max(0.005);
                total_dur += sub_dur;
                let sub_lbl = format!("{bus}spd{i}_{k}");
                let sub_chain = if let Some(a) = stream
                    && (sp.audio_mode == SpeedAudioMode::PitchPreserved
                        || (sp.rate - 1.0).abs() <= 1e-5)
                {
                    let s0 = seconds(sp.start_flicks);
                    let s1 = seconds(sp.end_flicks);
                    let atempo = build_chained_atempo_filter(sp.rate);
                    let tempo_part = if atempo.is_empty() {
                        String::new()
                    } else {
                        format!(",{atempo}")
                    };
                    let prefix = slice_primary_or_wet_blend(
                        s,
                        a,
                        s0,
                        s1,
                        &format!("{bus}{i}_{k}"),
                        eff_wet,
                        filters,
                    );
                    format!(
                        "{prefix}{tempo_part},apad,atrim=duration={sub_dur:.9},asetpts=PTS-STARTPTS[{sub_lbl}]"
                    )
                } else {
                    format!(
                        "anullsrc=r=48000:cl=stereo,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,atrim=duration={sub_dur:.9},asetpts=PTS-STARTPTS[{sub_lbl}]"
                    )
                };
                filters.push(sub_chain);
                sub_labels.push(format!("[{sub_lbl}]"));
            }
            let dur = total_dur.max(0.01);
            let joined = format!(
                "{}concat=n={}:v=0:a=1,apad,atrim=duration={dur:.9},asetpts=PTS-STARTPTS",
                sub_labels.join(""),
                sub_labels.len()
            );
            (joined, dur)
        };
        // Only insert 15ms splice micro-fades on hard cut boundaries without an active acrossfade
        // and without a contiguous gapless blade split.
        if duration > 0.04 {
            let incoming_has_transition = i > 0 && seam_overlaps_sec.contains_key(&(i - 1));
            let incoming_is_gapless_split =
                i > 0 && !incoming_has_transition && is_contiguous_split_seam(&slices[i - 1], s);
            if i > 0 && !incoming_has_transition && !incoming_is_gapless_split {
                trim.push_str(",afade=t=in:st=0:d=0.015:curve=qsin");
            }
            let outgoing_has_transition =
                i + 1 < slices.len() && seam_overlaps_sec.contains_key(&i);
            let outgoing_is_gapless_split = i + 1 < slices.len()
                && !outgoing_has_transition
                && is_contiguous_split_seam(s, &slices[i + 1]);
            if i + 1 < slices.len() && !outgoing_has_transition && !outgoing_is_gapless_split {
                trim.push_str(&format!(
                    ",afade=t=out:st={:.9}:d=0.015:curve=qsin",
                    duration - 0.015
                ));
            }
        }
        let label = format!("{bus}slice{i}");
        trim.push_str(&format!("[{label}]"));
        filters.push(trim);
        slice_labels.push(label);
    }
    if slice_labels.len() == 1 {
        filters.push(format!("[{}]anull[{bus}]", slice_labels[0]));
    } else if seam_overlaps_sec.is_empty() {
        let joined: String = slice_labels.iter().map(|l| format!("[{l}]")).collect();
        filters.push(format!(
            "{joined}concat=n={}:v=0:a=1[{bus}]",
            slice_labels.len()
        ));
    } else {
        let mut cur = slice_labels[0].clone();
        for seam in 0..(slice_labels.len() - 1) {
            let next = &slice_labels[seam + 1];
            let out = if seam + 2 == slice_labels.len() {
                bus.to_string()
            } else {
                format!("{bus}tr{seam}")
            };
            if let Some(&eff_sec) = seam_overlaps_sec.get(&seam) {
                filters.push(format!(
                    "[{cur}][{next}]acrossfade=d={eff_sec:.6}:c1=tri:c2=tri[{out}]"
                ));
            } else {
                filters.push(format!("[{cur}][{next}]concat=n=2:v=0:a=1[{out}]"));
            }
            cur = out;
        }
    }
    bus.into()
}

fn bus_chain(
    slices: &[AudioSlice],
    system: bool,
    speed_segments: &[crate::model::speed::ClipSpeedSegment],
    seam_overlaps_sec: &std::collections::HashMap<usize, f64>,
    seam_lead_in_sec: &std::collections::HashMap<usize, f64>,
    seam_trail_sec: &std::collections::HashMap<usize, f64>,
    filters: &mut Vec<String>,
) -> String {
    bus_chain_with_wet_stems(
        slices,
        system,
        speed_segments,
        seam_overlaps_sec,
        seam_lead_in_sec,
        seam_trail_sec,
        None,
        filters,
    )
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl MovieRenderPlan {
    pub fn voice_measurement_graph(&self, slices: Vec<AudioSlice>) -> Option<String> {
        let filter = self.voice.build_ffmpeg_filter(None)?;
        if self.audio_mix.mic_muted || !slices.iter().any(|s| s.primary.is_some()) {
            return None;
        }
        let (seam_overlaps, seam_leads, seam_trails) =
            resolved_slice_transitions(&slices, &self.transitions, &self.speed_segments);
        let mut filters = Vec::new();
        let mic = bus_chain(
            &slices,
            false,
            &self.speed_segments,
            &seam_overlaps,
            &seam_leads,
            &seam_trails,
            &mut filters,
        );
        filters.push(format!("[{mic}]{filter}[measure]"));
        Some(filters.join(";"))
    }
    pub fn timeline_audio(
        &self,
        slices: Vec<AudioSlice>,
        overlay_inputs: Vec<u32>,
        first_overlay: u32,
        measured: Option<String>,
        music_input: u32,
    ) -> Result<MovieAudioGraph, ExportError> {
        self.timeline_audio_inner(
            slices,
            overlay_inputs,
            first_overlay,
            measured,
            music_input,
            false,
            None,
        )
    }
}

impl MovieRenderPlan {
    #[allow(clippy::too_many_arguments)]
    fn timeline_audio_inner(
        &self,
        slices: Vec<AudioSlice>,
        overlay_inputs: Vec<u32>,
        first_overlay: u32,
        measured: Option<String>,
        music_input: u32,
        dialogue_bus_only: bool,
        wet_stems: Option<&std::collections::HashMap<String, (u32, f64)>>,
    ) -> Result<MovieAudioGraph, ExportError> {
        if slices.is_empty() || slices.iter().any(|s| s.start < 0 || s.end <= s.start) {
            return Err(ExportError::InvalidEdit);
        }
        let (seam_overlaps, seam_leads, seam_trails) =
            resolved_slice_transitions(&slices, &self.transitions, &self.speed_segments);
        let fps = crate::time::FLICKS_PER_SECOND as f64;
        let raw_plus_extra: f64 = slices
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let lead_in = if i > 0 {
                    seam_leads.get(&(i - 1)).copied().unwrap_or(0.0)
                } else {
                    0.0
                };
                let trail_out = seam_trails.get(&i).copied().unwrap_or(0.0);
                let eff_s = (s.start - (lead_in * fps).round() as i64).max(0);
                let eff_e = s.end + (trail_out * fps).round() as i64;
                if self
                    .speed_segments
                    .iter()
                    .any(|sp| sp.source_id == s.source)
                {
                    crate::model::speed::speed_adjusted_duration_ms(
                        &s.source,
                        eff_s,
                        eff_e,
                        &self.speed_segments,
                    ) / 1000.0
                } else {
                    seconds(eff_e - eff_s)
                }
            })
            .sum();
        let total_overlap: f64 = seam_overlaps.values().copied().sum();
        let duration: f64 = (raw_plus_extra - total_overlap).max(0.05);
        let with_system = !self.audio_mix.system_muted && slices.iter().any(|s| s.system.is_some());
        let mut filters = Vec::new();
        let mut primary = None;
        if slices
            .iter()
            .any(|s| s.primary.is_some() || s.system.is_some())
        {
            let mut mic = bus_chain_with_wet_stems(
                &slices,
                false,
                &self.speed_segments,
                &seam_overlaps,
                &seam_leads,
                &seam_trails,
                wet_stems,
                &mut filters,
            );
            if dialogue_bus_only {
                if let Some(filter) = self.voice.build_dialogue_bus_filter() {
                    filters.push(format!(
                        "[{mic}]{filter},aresample=48000,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,asetpts=PTS-STARTPTS,apad,atrim=duration={duration:.9},asetpts=PTS-STARTPTS[cleanvoice]"
                    ));
                    mic = "cleanvoice".into();
                }
            } else if let Some(log) = measured {
                let filter = self
                    .voice
                    .build_ffmpeg_filter(parse_measurement(&log).as_ref())
                    .ok_or(ExportError::InvalidEdit)?;
                filters.push(format!(
                    "[{mic}]{filter},aresample=48000,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,asetpts=PTS-STARTPTS,apad,atrim=duration={duration:.9},asetpts=PTS-STARTPTS[cleanvoice]"
                ));
                mic = "cleanvoice".into();
            }
            if with_system {
                bus_chain(
                    &slices,
                    true,
                    &self.speed_segments,
                    &seam_overlaps,
                    &seam_leads,
                    &seam_trails,
                    &mut filters,
                );
            }
            filters.push(
                self.audio_mix
                    .build_ffmpeg_mix_filter(with_system)
                    .replace("[0:a]", &format!("[{mic}]"))
                    .replace("[1:a]", "[desktop]")
                    .replace("[aout]", "[dialoguebus]"),
            );
            primary = Some("dialoguebus".to_string());
        }
        let mut delivery = self.finish_movie_audio(primary, music_input, duration)?;
        filters.append(&mut delivery.filters);
        let mut output = delivery.output;
        let mut offset = 0.;
        for (n, s) in slices.iter().enumerate() {
            for (i, o) in self.overlays.iter().enumerate().filter(|(i, o)| {
                !o.mute_overlay_audio
                    && overlay_inputs.contains(&(*i as u32))
                    && o.source_id == s.source
                    && o.start_flicks < s.end
                    && o.end_flicks > s.start
            }) {
                let a = s.start.max(o.start_flicks);
                let b = s.end.min(o.end_flicks);
                let src_offset = seconds(o.source_offset_flicks);
                let start = seconds(o.source_offset_flicks + (a - o.start_flicks));
                let stop = seconds(o.source_offset_flicks + (b - o.start_flicks));
                let delay = ((offset + seconds(a - s.start)) * 48000.).round() as u64;
                let fade =
                    (f64::from(o.fade_ms) / 1000.).min(seconds(o.end_flicks - o.start_flicks) / 2.);
                let mut chain = format!(
                    "[{}:a:0]aresample=48000,asetpts=PTS-STARTPTS",
                    first_overlay + i as u32
                );
                if fade > 0. {
                    chain.push_str(&format!(
                        ",afade=t=in:st={src_offset:.9}:d={fade},afade=t=out:st={:.9}:d={fade}",
                        src_offset + seconds(o.end_flicks - o.start_flicks) - fade
                    ));
                }
                let label = format!("clipaudio{n}_{i}");
                chain.push_str(&format!(",atrim=start={start:.9}:end={stop:.9},asetpts=PTS-STARTPTS,adelay={delay}S:all=1,apad,atrim=duration={duration:.9}[{label}]"));
                filters.push(chain);
                if let Some(base) = output {
                    let next = format!("overlaymix{n}_{i}");
                    filters.push(format!(
                        "[{base}][{label}]amix=inputs=2:duration=first:normalize=0[{next}]"
                    ));
                    output = Some(next);
                } else {
                    output = Some(label);
                }
            }
            let outgoing_overlap = seam_overlaps.get(&n).copied().unwrap_or(0.0);
            offset = (offset + slice_rendered_duration_sec(s, &self.speed_segments)
                - outgoing_overlap)
                .max(0.0);
        }
        Ok(MovieAudioGraph { filters, output })
    }

    /// Dialogue bus (`Bus 1`) graph for `export::runner`'s 3-Bus Mastering pipeline (`CRE-03` & `CRE-04`),
    /// optionally blending `48 kHz` `DeepFilterNet3` cached wet stems (`wet_stems`: `source_id -> (ffmpeg_input_idx, wet_dry_mix)`)
    /// and applying voice EQ/deesser/afftdn/compressor WITHOUT pre-mix `loudnorm` so master normalization
    /// runs once on the summed 3-bus master output (preventing double-`loudnorm` pumping).
    pub(crate) fn timeline_audio_three_bus_base(
        &self,
        slices: Vec<AudioSlice>,
        overlay_inputs: Vec<u32>,
        first_overlay: u32,
        music_input: u32,
        wet_stems: Option<&std::collections::HashMap<String, (u32, f64)>>,
    ) -> Result<MovieAudioGraph, ExportError> {
        self.timeline_audio_inner(
            slices,
            overlay_inputs,
            first_overlay,
            None,
            music_input,
            true,
            wet_stems,
        )
    }
}

pub(crate) fn parse_measurement(log: &str) -> Option<crate::model::audio_mix::LoudnormMeasurement> {
    let start = log.rfind('{')?;
    let end = log[start..].find('}')? + start + 1;
    let values: serde_json::Value = serde_json::from_str(&log[start..end]).ok()?;
    let get = |k: &str| {
        values[k]
            .as_str()?
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
    };
    Some(crate::model::audio_mix::LoudnormMeasurement {
        measured_i: get("input_i")?,
        measured_tp: get("input_tp")?,
        measured_lra: get("input_lra")?,
        measured_thresh: get("input_thresh")?,
        offset: get("target_offset")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a2_ducking_plan_attenuates_during_speech_and_recovers_in_pause() {
        let plan = plan_a2_clip_ducking(
            0.0,
            8.0,
            -12.0,
            -10.0,
            300,
            400,
            false,
            vec![
                SpeechSpanSec {
                    start_sec: 1.0,
                    end_sec: 3.0,
                },
                SpeechSpanSec {
                    start_sec: 5.5,
                    end_sec: 7.0,
                },
            ],
        );
        assert!(plan.has_speech_ducking);
        assert!(!plan.ramps.is_empty());
        for win in plan.ramps.windows(2) {
            assert!(win[0].end_sec <= win[1].start_sec + 1e-4);
        }
        let at = |t: f64| -> f64 {
            let r = plan
                .ramps
                .iter()
                .find(|r| t >= r.start_sec - 1e-4 && t <= r.end_sec + 1e-4)
                .unwrap();
            let f = ((t - r.start_sec) / (r.end_sec - r.start_sec).max(1e-6)).clamp(0.0, 1.0);
            r.start_linear + (r.end_linear - r.start_linear) * f
        };
        let speech_gain = at(2.0);
        let pause_gain = at(4.2);
        let expected_speech = db_to_linear(-22.0);
        let expected_pause = db_to_linear(-12.0);
        assert!((speech_gain - expected_speech).abs() < 0.005);
        assert!((pause_gain - expected_pause).abs() < 0.005);
        assert!(
            pause_gain > speech_gain * 2.5,
            "pause gain {pause_gain} should recover well above ducked speech gain {speech_gain}"
        );
        assert!(plan.ffmpeg_volume_expr.contains("if(lt(t,"));

        let sfx = plan_a2_clip_ducking(
            0.0,
            1.0,
            -6.0,
            -12.0,
            0,
            0,
            true,
            vec![SpeechSpanSec {
                start_sec: 0.0,
                end_sec: 1.0,
            }],
        );
        assert!(!sfx.has_speech_ducking);
        assert!((sfx.ramps[0].start_linear - db_to_linear(-6.0)).abs() < 0.002);
    }
}

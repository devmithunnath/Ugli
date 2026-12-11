//! In-process Rust visual perception: HSV histogram + Sobel edge-change
//! **ShotBoundary** detection and **64-bit DCT perceptual hash (`pHash`)**
//! frame deduplication.
//!
//! Samples 1 fps low-res RGB24 frames via Ugli's bundled FFmpeg (zero temp
//! image files on disk, ~50 ms per minute of video), collapses consecutive
//! near-identical frames (`hamming_distance <= 6`), and emits sparse shot
//! segments + distinct keyframes ready for on-device macOS Vision OCR and the
//! unified SQLite/FTS5 multimodal index.
use crate::{
    media::locate::MediaTools,
    time::{FLICKS_PER_SECOND, Time},
};
use serde::{Deserialize, Serialize};
use std::{
    f64::consts::PI,
    fs, io,
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

pub const VISUAL_INDEX_SCHEMA_VERSION: u32 = 1;
pub const SAMPLE_WIDTH: usize = 64;
pub const SAMPLE_HEIGHT: usize = 36;
pub const SAMPLE_FRAME_BYTES: usize = SAMPLE_WIDTH * SAMPLE_HEIGHT * 3;
/// Consecutive frames within Hamming distance <= 6 on their 64-bit DCT pHash
/// represent the same visual state and collapse for downstream OCR / VLM work.
pub const DEFAULT_PHASH_DEDUP_HAMMING: u32 = 6;
/// Minimum combined HSV + edge-change score to declare a shot boundary.
pub const DEFAULT_SHOT_MIN_SCORE: f32 = 0.30;
/// Cap sampled frames (4 hours at 1 fps) to bound memory deterministically.
pub const MAX_SAMPLED_FRAMES: usize = 4 * 3600;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualShot {
    pub index: u32,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub keyframe_flicks: i64,
    pub keyframe_phash: u64,
    pub change_score: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DistinctKeyframe {
    pub time_flicks: i64,
    pub phash: u64,
    pub hamming_from_prev: u32,
    pub hsv_distance: f32,
    pub edge_change: f32,
    pub change_score: f32,
    pub is_shot_boundary: bool,
    pub shot_index: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualIndex {
    pub schema_version: u32,
    pub source_id: String,
    pub duration_flicks: i64,
    pub sample_interval_ms: u32,
    pub total_sampled_frames: u32,
    pub distinct_frame_count: u32,
    pub dedup_ratio: f32,
    pub shots: Vec<VisualShot>,
    pub distinct_keyframes: Vec<DistinctKeyframe>,
}

impl VisualIndex {
    pub fn validate(&self) -> io::Result<()> {
        if self.schema_version != VISUAL_INDEX_SCHEMA_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsupported visual index schema version",
            ));
        }
        if self.duration_flicks <= 0 || self.sample_interval_ms == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid visual index metadata",
            ));
        }
        Ok(())
    }

    /// Atomically writes this visual index into `path` (rejecting symlinks).
    pub fn write_cached(&self, path: &Path) -> io::Result<()> {
        self.validate()?;
        if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid visual index cache target",
            ));
        }
        let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7()));
        let write = (|| {
            let bytes = serde_json::to_vec(self)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            fs::write(&temporary, bytes)?;
            fs::rename(&temporary, path)
        })();
        if write.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        write
    }

    /// Reads and validates a cached `visual_index.json` file.
    pub fn read_cached(path: &Path) -> io::Result<Self> {
        if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid visual index cache file",
            ));
        }
        let bytes = fs::read(path)?;
        let parsed: Self = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        parsed.validate()?;
        Ok(parsed)
    }
}

/// Computes the Hamming distance between two 64-bit perceptual hashes.
#[inline]
pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Computes a 64-bit DCT perceptual hash (pHash) from an RGB24 frame.
///
/// Downsamples luminance to 32x32, runs an exact separable 2D Type-II DCT for the
/// top-left 8x8 low-frequency block, and thresholds each coefficient against the
/// median of the 63 AC coefficients (excluding DC `(0,0)` for brightness invariance).
pub fn compute_phash_rgb24(rgb: &[u8], width: usize, height: usize) -> u64 {
    if width == 0 || height == 0 || rgb.len() < width * height * 3 {
        return 0;
    }
    const N: usize = 32;
    let mut grid = [[0.0f64; N]; N];
    for (y, row) in grid.iter_mut().enumerate() {
        let sy = (y * height) / N;
        for (x, cell) in row.iter_mut().enumerate() {
            let sx = (x * width) / N;
            let idx = (sy * width + sx) * 3;
            let r = f64::from(rgb[idx]);
            let g = f64::from(rgb[idx + 1]);
            let b = f64::from(rgb[idx + 2]);
            *cell = 0.299 * r + 0.587 * g + 0.114 * b;
        }
    }

    // Precompute cosine table for top 8 DCT frequencies across N=32 samples.
    let mut cos_tbl = [[0.0f64; N]; 8];
    for (k, row) in cos_tbl.iter_mut().enumerate() {
        for (i, val) in row.iter_mut().enumerate() {
            *val = (PI * (2.0 * i as f64 + 1.0) * k as f64 / (2.0 * N as f64)).cos();
        }
    }

    // 1D horizontal DCT (only first 8 frequencies needed).
    let mut tmp = [[0.0f64; 8]; N];
    for y in 0..N {
        for u in 0..8 {
            let mut sum = 0.0;
            for x in 0..N {
                sum += grid[y][x] * cos_tbl[u][x];
            }
            tmp[y][u] = sum;
        }
    }

    // 1D vertical DCT -> 8x8 low-frequency block.
    let mut dct = [0.0f64; 64];
    for v in 0..8 {
        for u in 0..8 {
            let mut sum = 0.0;
            for y in 0..N {
                sum += tmp[y][u] * cos_tbl[v][y];
            }
            dct[v * 8 + u] = sum;
        }
    }

    // Median of the 63 AC coefficients (skip DC at index 0).
    let mut ac = [0.0f64; 63];
    ac.copy_from_slice(&dct[1..]);
    ac.sort_by(f64::total_cmp);
    let median = ac[31];

    let mut hash = 0u64;
    for (bit, &val) in dct.iter().enumerate() {
        if val > median {
            hash |= 1u64 << bit;
        }
    }
    hash
}

/// Computes a 48-bin normalized HSV histogram (`16 H-high-sat + 16 H-low-sat + 16 V`)
/// for lighting-robust shot boundary comparison.
pub fn compute_hsv_histogram(rgb: &[u8], width: usize, height: usize) -> [f32; 48] {
    let mut hist = [0.0f32; 48];
    let pixels = width * height;
    if pixels == 0 || rgb.len() < pixels * 3 {
        return hist;
    }
    for px in rgb[..pixels * 3].as_chunks::<3>().0 {
        let r = f32::from(px[0]) / 255.0;
        let g = f32::from(px[1]) / 255.0;
        let b = f32::from(px[2]) / 255.0;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let delta = max - min;

        let v_bin = ((max * 15.999) as usize).min(15);
        hist[32 + v_bin] += 1.0;

        let sat = if max > 1e-6 { delta / max } else { 0.0 };
        let hue = if delta < 1e-6 {
            0.0
        } else if (max - r).abs() < 1e-6 {
            ((g - b) / delta).rem_euclid(6.0) / 6.0
        } else if (max - g).abs() < 1e-6 {
            ((b - r) / delta + 2.0) / 6.0
        } else {
            ((r - g) / delta + 4.0) / 6.0
        };
        let h_bin = ((hue * 15.999) as usize).min(15);
        if sat >= 0.25 {
            hist[h_bin] += 1.0;
        } else {
            hist[16 + h_bin] += 1.0;
        }
    }
    let inv = 1.0 / (pixels as f32 * 2.0);
    for bin in &mut hist {
        *bin *= inv;
    }
    hist
}

/// Normalized L1 histogram distance in `[0.0, 1.0]`.
#[inline]
pub fn hsv_histogram_distance(a: &[f32; 48], b: &[f32; 48]) -> f32 {
    let l1: f32 = a.iter().zip(b.iter()).map(|(x, y)| (x - y).abs()).sum();
    (l1 * 0.5).clamp(0.0, 1.0)
}

/// Computes a binary Sobel edge map for a `width x height` RGB24 frame.
pub fn compute_edge_map(rgb: &[u8], width: usize, height: usize) -> Vec<u8> {
    let pixels = width * height;
    if width < 3 || height < 3 || rgb.len() < pixels * 3 {
        return vec![0; pixels];
    }
    let mut luma = Vec::with_capacity(pixels);
    for px in rgb[..pixels * 3].as_chunks::<3>().0 {
        let y = (77u32 * u32::from(px[0]) + 150 * u32::from(px[1]) + 29 * u32::from(px[2])) >> 8;
        luma.push(y as i32);
    }
    let mut edges = vec![0u8; pixels];
    for y in 1..(height - 1) {
        for x in 1..(width - 1) {
            let tl = luma[(y - 1) * width + (x - 1)];
            let tc = luma[(y - 1) * width + x];
            let tr = luma[(y - 1) * width + (x + 1)];
            let ml = luma[y * width + (x - 1)];
            let mr = luma[y * width + (x + 1)];
            let bl = luma[(y + 1) * width + (x - 1)];
            let bc = luma[(y + 1) * width + x];
            let br = luma[(y + 1) * width + (x + 1)];
            let gx = -tl + tr - 2 * ml + 2 * mr - bl + br;
            let gy = -tl - 2 * tc - tr + bl + 2 * bc + br;
            if gx.abs() + gy.abs() >= 110 {
                edges[y * width + x] = 1;
            }
        }
    }
    edges
}

/// Computes the Sobel Edge Change Ratio (ECR) in `[0.0, 1.0]` between two consecutive
/// binary edge maps (max of entering-edge ratio and exiting-edge ratio, with a 1-px
/// dilation tolerance so minor camera micro-jitter doesn't trigger false cuts).
pub fn edge_change_ratio(prev: &[u8], curr: &[u8], width: usize, height: usize) -> f32 {
    if prev.len() != curr.len() || prev.len() != width * height || width < 3 || height < 3 {
        return 0.0;
    }
    let mut prev_count = 0u32;
    let mut curr_count = 0u32;
    let mut exiting = 0u32;
    let mut entering = 0u32;

    let has_neighbor = |map: &[u8], x: usize, y: usize| -> bool {
        for dy in -1isize..=1 {
            for dx in -1isize..=1 {
                let nx = (x as isize + dx) as usize;
                let ny = (y as isize + dy) as usize;
                if map[ny * width + nx] != 0 {
                    return true;
                }
            }
        }
        false
    };

    for y in 1..(height - 1) {
        for x in 1..(width - 1) {
            let idx = y * width + x;
            if prev[idx] != 0 {
                prev_count += 1;
                if !has_neighbor(curr, x, y) {
                    exiting += 1;
                }
            }
            if curr[idx] != 0 {
                curr_count += 1;
                if !has_neighbor(prev, x, y) {
                    entering += 1;
                }
            }
        }
    }
    if prev_count == 0 && curr_count == 0 {
        return 0.0;
    }
    let r_out = if prev_count > 0 {
        exiting as f32 / prev_count as f32
    } else {
        0.0
    };
    let r_in = if curr_count > 0 {
        entering as f32 / curr_count as f32
    } else {
        0.0
    };
    r_out.max(r_in).clamp(0.0, 1.0)
}

/// Pure-Rust visual perception pass over pre-decoded `width x height` RGB24 frames
/// sampled at `sample_interval_ms`.
#[allow(clippy::too_many_arguments)]
pub fn build_visual_index_from_frames(
    source_id: String,
    duration_flicks: i64,
    sample_interval_ms: u32,
    width: usize,
    height: usize,
    frames: &[Vec<u8>],
    phash_hamming_threshold: u32,
    shot_min_score: f32,
) -> VisualIndex {
    let step_flicks = (i64::from(sample_interval_ms) * FLICKS_PER_SECOND) / 1000;
    let mut shots: Vec<VisualShot> = Vec::new();
    let mut distinct_keyframes: Vec<DistinctKeyframe> = Vec::new();
    let mut recent_scores: Vec<f32> = Vec::with_capacity(16);

    let mut prev_hist: Option<[f32; 48]> = None;
    let mut prev_edges: Option<Vec<u8>> = None;
    let mut last_distinct_phash: Option<u64> = None;

    for (idx, rgb) in frames.iter().enumerate() {
        let t_flicks = (idx as i64 * step_flicks).min(duration_flicks.saturating_sub(1).max(0));
        let phash = compute_phash_rgb24(rgb, width, height);
        let hist = compute_hsv_histogram(rgb, width, height);
        let edges = compute_edge_map(rgb, width, height);

        let hsv_dist = prev_hist
            .as_ref()
            .map_or(0.0, |h| hsv_histogram_distance(h, &hist));
        let ecr = prev_edges
            .as_ref()
            .map_or(0.0, |e| edge_change_ratio(e, &edges, width, height));
        let change_score = (0.55 * hsv_dist + 0.45 * ecr).clamp(0.0, 1.0);

        // Adaptive threshold over recent within-shot frames prevents false cuts on
        // smooth motion while clamping <= 0.60 so hard scene cuts always fire.
        let adaptive_threshold = if recent_scores.len() >= 4 {
            let mean = recent_scores.iter().sum::<f32>() / recent_scores.len() as f32;
            let var = recent_scores
                .iter()
                .map(|s| (s - mean) * (s - mean))
                .sum::<f32>()
                / recent_scores.len() as f32;
            (mean + 2.0 * var.sqrt()).clamp(shot_min_score, 0.60)
        } else {
            shot_min_score
        };

        let is_first = idx == 0;
        let is_shot_boundary = !is_first && change_score >= adaptive_threshold;

        if is_first || is_shot_boundary {
            if let Some(prev_shot) = shots.last_mut() {
                prev_shot.end_flicks = t_flicks.max(prev_shot.start_flicks + 1);
            }
            let shot_idx = shots.len() as u32;
            shots.push(VisualShot {
                index: shot_idx,
                start_flicks: t_flicks,
                end_flicks: duration_flicks,
                keyframe_flicks: t_flicks,
                keyframe_phash: phash,
                change_score: if is_first { 1.0 } else { change_score },
            });
        }

        let current_shot = shots.last().map_or(0, |s| s.index);
        let hamming = last_distinct_phash.map_or(64, |p| hamming_distance(p, phash));
        if is_first || is_shot_boundary || hamming > phash_hamming_threshold {
            distinct_keyframes.push(DistinctKeyframe {
                time_flicks: t_flicks,
                phash,
                hamming_from_prev: if is_first { 0 } else { hamming },
                hsv_distance: hsv_dist,
                edge_change: ecr,
                change_score,
                is_shot_boundary,
                shot_index: current_shot,
            });
            last_distinct_phash = Some(phash);
        }

        // Exclude shot-boundary spikes from the rolling within-shot motion baseline
        // so one big scene cut never masks the next scene cut a few seconds later.
        if !is_first && !is_shot_boundary {
            if recent_scores.len() >= 12 {
                recent_scores.remove(0);
            }
            recent_scores.push(change_score);
        }
        prev_hist = Some(hist);
        prev_edges = Some(edges);
    }

    if let Some(last_shot) = shots.last_mut() {
        last_shot.end_flicks = duration_flicks.max(last_shot.start_flicks + 1);
    }

    let total_sampled_frames = frames.len() as u32;
    let distinct_frame_count = distinct_keyframes.len() as u32;
    let dedup_ratio = if total_sampled_frames > 0 {
        (1.0 - distinct_frame_count as f32 / total_sampled_frames as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    VisualIndex {
        schema_version: VISUAL_INDEX_SCHEMA_VERSION,
        source_id,
        duration_flicks: duration_flicks.max(1),
        sample_interval_ms: sample_interval_ms.max(1),
        total_sampled_frames,
        distinct_frame_count,
        dedup_ratio,
        shots,
        distinct_keyframes,
    }
}

/// Decodes 1 fps low-res RGB24 frames directly from `media_path` using bundled
/// FFmpeg (piped in memory, zero temp files) and runs pure-Rust ShotBoundary +
/// 64-bit pHash dedup.
pub fn analyze_media_visual_index(
    tools: &MediaTools,
    source_id: String,
    media_path: &Path,
    duration: Time,
    sample_interval_ms: u32,
) -> io::Result<VisualIndex> {
    if !media_path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Relink the source on this machine.",
        ));
    }
    let interval_ms = sample_interval_ms.clamp(250, 5_000);
    let fps = 1000.0 / f64::from(interval_ms);
    let vf = format!("fps={fps:.4},scale={SAMPLE_WIDTH}:{SAMPLE_HEIGHT}:flags=fast_bilinear");

    let mut child = Command::new(&tools.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(media_path)
        .args([
            "-an", "-sn", "-dn", "-vf", &vf, "-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing FFmpeg stdout pipe"))?;
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut buf = vec![0u8; SAMPLE_FRAME_BYTES];

    while frames.len() < MAX_SAMPLED_FRAMES {
        match read_exact_or_eof(&mut stdout, &mut buf)? {
            true => frames.push(buf.clone()),
            false => break,
        }
    }

    let status = child.wait()?;
    if !status.success() && frames.is_empty() {
        return Err(io::Error::other(format!(
            "FFmpeg visual frame sampling failed with status {status}"
        )));
    }

    Ok(build_visual_index_from_frames(
        source_id,
        duration.0.max(1),
        interval_ms,
        SAMPLE_WIDTH,
        SAMPLE_HEIGHT,
        &frames,
        DEFAULT_PHASH_DEDUP_HAMMING,
        DEFAULT_SHOT_MIN_SCORE,
    ))
}

fn read_exact_or_eof(reader: &mut impl Read, mut buf: &mut [u8]) -> io::Result<bool> {
    let mut read_any = false;
    while !buf.is_empty() {
        match reader.read(buf) {
            Ok(0) => {
                return Ok(false);
            }
            Ok(n) => {
                read_any = true;
                buf = &mut buf[n..];
            }
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(read_any)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_frame(bg: [u8; 3], box_rect: Option<(usize, usize, usize, usize, [u8; 3])>) -> Vec<u8> {
        let mut rgb = vec![0u8; SAMPLE_FRAME_BYTES];
        for y in 0..SAMPLE_HEIGHT {
            for x in 0..SAMPLE_WIDTH {
                let mut c = bg;
                if let Some((x0, y0, x1, y1, fg)) = box_rect
                    && x >= x0
                    && x < x1
                    && y >= y0
                    && y < y1
                {
                    c = fg;
                }
                let idx = (y * SAMPLE_WIDTH + x) * 3;
                rgb[idx] = c[0];
                rgb[idx + 1] = c[1];
                rgb[idx + 2] = c[2];
            }
        }
        rgb
    }

    #[test]
    fn phash_collapses_identical_frames_and_detects_scene_cut() {
        // 5 static blue-slide frames, then 5 orange-white-box frames (hard scene cut at t=5s)
        let slide_a = make_frame([20, 45, 160], Some((6, 6, 30, 18, [240, 240, 240])));
        let slide_b = make_frame([240, 90, 20], Some((34, 16, 60, 32, [15, 15, 15])));
        let mut frames = Vec::new();
        for _ in 0..5 {
            frames.push(slide_a.clone());
        }
        for _ in 0..5 {
            frames.push(slide_b.clone());
        }

        let idx = build_visual_index_from_frames(
            "src-test".into(),
            10 * FLICKS_PER_SECOND,
            1000,
            SAMPLE_WIDTH,
            SAMPLE_HEIGHT,
            &frames,
            DEFAULT_PHASH_DEDUP_HAMMING,
            DEFAULT_SHOT_MIN_SCORE,
        );

        assert_eq!(idx.total_sampled_frames, 10);
        assert_eq!(idx.shots.len(), 2, "must detect exact scene cut at t=5s");
        assert_eq!(idx.shots[0].start_flicks, 0);
        assert_eq!(idx.shots[1].start_flicks, 5 * FLICKS_PER_SECOND);
        assert_eq!(
            idx.distinct_frame_count, 2,
            "8 identical frames must collapse via 64-bit pHash dedup"
        );
        assert!((idx.dedup_ratio - 0.80).abs() < 0.01);
        assert!(idx.distinct_keyframes[1].is_shot_boundary);
        assert!(idx.distinct_keyframes[1].hamming_from_prev > DEFAULT_PHASH_DEDUP_HAMMING);
    }

    #[test]
    fn phash_is_invariant_to_minor_brightness_jitter() {
        let base = make_frame([30, 60, 120], Some((10, 8, 50, 26, [220, 220, 200])));
        let brighter: Vec<u8> = base.iter().map(|&v| v.saturating_add(12)).collect();
        let h1 = compute_phash_rgb24(&base, SAMPLE_WIDTH, SAMPLE_HEIGHT);
        let h2 = compute_phash_rgb24(&brighter, SAMPLE_WIDTH, SAMPLE_HEIGHT);
        assert!(
            hamming_distance(h1, h2) <= DEFAULT_PHASH_DEDUP_HAMMING,
            "minor brightness shift must stay within pHash Hamming dedup threshold (got {})",
            hamming_distance(h1, h2)
        );
    }
}

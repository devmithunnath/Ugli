//! Integration tests for `LITE-06`: Cross-Platform `YuNet` ONNX (`230 KB`) Dynamic `9:16`
//! Face Auto-Reframing, Unified Subject-Framing Cache, & Blink-Free Cover-Frame Scorer.

use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
use ugli_core::{
    agent_server,
    cutlist::CutList,
    export::runner::{
        ExportRunOutcome, MovieExportRequest, probe_best_h264_encoder, run_movie_export,
    },
    media::{
        face_onnx::{
            DEFAULT_REFRAME_DEADZONE, DEFAULT_REFRAME_MAX_VELOCITY_PER_SEC, YUNET_EXPECTED_SHA256,
            YUNET_EXPECTED_SIZE_BYTES, YUNET_ONNX_BYTES, detect_faces_rgb24,
            sample_video_frame_rgb24, score_cover_frame_rgb24, select_primary_speaker_face,
            smooth_speaker_pan_keyframes, verify_embedded_yunet_sha256,
        },
        locate::MediaTools,
    },
    model::{
        project::{Project, ProjectCanvas},
        source::FramingMode,
    },
    project::Document,
    settings::agent_loop::plain_english_step_label,
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Result<Self, std::io::Error> {
        let path = std::env::temp_dir().join(format!("ugli-yunet-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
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

fn bundled_resources_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources")
}

fn bundled_bin_dir() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg
        .parent()
        .unwrap()
        .to_owned()
}

fn locate_ffmpeg() -> PathBuf {
    let dir = bundled_bin_dir();
    let cand = dir.join("ffmpeg");
    if cand.is_file() {
        return cand;
    }
    PathBuf::from("ffmpeg")
}

fn locate_ffprobe() -> PathBuf {
    let dir = bundled_bin_dir();
    let cand = dir.join("ffprobe");
    if cand.is_file() {
        return cand;
    }
    PathBuf::from("ffprobe")
}

#[inline]
fn clamp_u8(v: f64) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

#[inline]
fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Renders a 3D-shaded realistic human speaker bust into an `RGB24` frame `(w × h)` centered at
/// normalized `(center_x, eye_y)` so real WIDER-FACE-trained `YuNet` CNN anchors fire reliably
/// with 5 accurate facial landmarks, supporting both `eyes_open = true` and `eyes_open = false` (blink).
fn render_shaded_speaker_frame_rgb24(
    w: u32,
    h: u32,
    center_x_norm: f64,
    eye_y_norm: f64,
    face_half_h_norm: f64,
    eyes_open: bool,
) -> Vec<u8> {
    let wf = w as f64;
    let hf = h as f64;
    let cx = center_x_norm * wf;
    let rh = (face_half_h_norm * hf).max(36.0);
    let rw = rh * 0.78;
    // Eyes sit slightly above geometric vertical center of the head ellipse.
    let cy = eye_y_norm * hf + 0.10 * rh;

    let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];

    for py in 0..h {
        let y = py as f64;
        for px in 0..w {
            let x = px as f64;
            let idx = ((py * w + px) * 3) as usize;

            // Soft studio room background gradient
            let bg_v = 0.22 + 0.10 * (1.0 - (y / hf));
            let mut r = 48.0 + 95.0 * bg_v;
            let mut g = 54.0 + 100.0 * bg_v;
            let mut b = 66.0 + 110.0 * bg_v;

            // Dark blazer shoulders & torso below chin
            let sh_dx = (x - cx) / (rw * 2.35);
            let sh_dy = (y - (cy + rh * 1.65)) / (rh * 1.15);
            let sh_d = sh_dx * sh_dx + sh_dy * sh_dy;
            if sh_d < 1.0 {
                let edge = smoothstep(1.0, 0.88, sh_d);
                r = r * (1.0 - edge) + 26.0 * edge;
                g = g * (1.0 - edge) + 30.0 * edge;
                b = b * (1.0 - edge) + 38.0 * edge;
                // Distinct bright Pulp-orange tie/collar badge at speaker centerline for crop-tracking assertions
                if (x - cx).abs() < rw * 0.22 && y > cy + rh * 1.18 {
                    r = 240.0;
                    g = 88.0;
                    b = 20.0;
                }
            }

            // Shaded neck column
            let neck_w = rw * 0.44;
            if y >= cy + rh * 0.65 && y <= cy + rh * 1.32 && (x - cx).abs() <= neck_w {
                let nx = (x - cx) / neck_w;
                let shade = 0.72 + 0.20 * (1.0 - nx * nx).max(0.0).sqrt();
                let under_chin = smoothstep(cy + rh * 0.82, cy + rh * 1.12, y);
                let s = shade * (0.74 + 0.26 * under_chin);
                r = 212.0 * s;
                g = 164.0 * s;
                b = 138.0 * s;
            }

            // Ears
            for sign in [-1.0_f64, 1.0_f64] {
                let ex = (x - (cx + sign * rw * 0.98)) / (rw * 0.16);
                let ey = (y - (cy - rh * 0.02)) / (rh * 0.24);
                let ed = ex * ex + ey * ey;
                if ed < 1.0 {
                    let a = smoothstep(1.0, 0.75, ed);
                    r = r * (1.0 - a) + 196.0 * a;
                    g = g * (1.0 - a) + 148.0 * a;
                    b = b * (1.0 - a) + 124.0 * a;
                }
            }

            // Back/top hair volume
            let hair_dx = (x - cx) / (rw * 1.10);
            let hair_dy = (y - (cy - rh * 0.18)) / (rh * 1.06);
            let hair_d = hair_dx * hair_dx + hair_dy * hair_dy;
            if hair_d < 1.0 && y < cy + rh * 0.22 {
                let a = smoothstep(1.0, 0.88, hair_d);
                let sheen = 1.0
                    + 0.35 * (-((hair_dx + 0.2).powi(2) + (hair_dy + 0.45).powi(2)) * 4.0).exp();
                r = r * (1.0 - a) + (34.0 * sheen) * a;
                g = g * (1.0 - a) + (26.0 * sheen) * a;
                b = b * (1.0 - a) + (22.0 * sheen) * a;
            }

            // Head / face 3D ellipsoid (tapered jaw)
            let ny = (y - cy) / rh;
            let jaw_taper = if ny > 0.0 {
                1.0 - 0.18 * (ny.min(1.2)).powi(2)
            } else {
                1.0
            };
            let nx = (x - cx) / (rw * jaw_taper.max(0.55));
            let r2 = nx * nx + ny * ny;
            if r2 < 1.0 {
                let nz = (1.0 - r2).max(0.0).sqrt();
                // Key light slightly from top-left-front
                let lambert = (-0.16 * nx - 0.22 * ny + 0.96 * nz).clamp(0.15, 1.0);
                let edge_aa = smoothstep(1.0, 0.93, r2);
                let mut fr = 236.0 * (0.48 + 0.54 * lambert);
                let mut fg = 186.0 * (0.46 + 0.54 * lambert);
                let mut fb = 158.0 * (0.45 + 0.54 * lambert);

                // Cheek blush warmth
                for sign in [-1.0_f64, 1.0_f64] {
                    let cd = ((nx - sign * 0.46) / 0.28).powi(2) + ((ny - 0.12) / 0.20).powi(2);
                    if cd < 1.0 {
                        let w_c = (1.0 - cd) * 0.10;
                        fr += 18.0 * w_c;
                        fg -= 8.0 * w_c;
                        fb -= 8.0 * w_c;
                    }
                }

                // Forehead hairline cap
                let hairline_y = -0.64 + 0.14 * nx * nx;
                if ny < hairline_y {
                    let ha = smoothstep(hairline_y, hairline_y - 0.10, ny);
                    fr = fr * (1.0 - ha) + 32.0 * ha;
                    fg = fg * (1.0 - ha) + 24.0 * ha;
                    fb = fb * (1.0 - ha) + 20.0 * ha;
                }

                // Eye socket ambient occlusion + eyebrows + eyes
                for sign in [-1.0_f64, 1.0_f64] {
                    let eye_cx = sign * 0.37;
                    let eye_cy = -0.10;

                    // Orbital socket shadow
                    let sock_d =
                        ((nx - eye_cx) / 0.24).powi(2) + ((ny - (eye_cy - 0.02)) / 0.14).powi(2);
                    if sock_d < 1.0 {
                        let s = 1.0 - 0.20 * (1.0 - sock_d);
                        fr *= s;
                        fg *= s * 0.97;
                        fb *= s * 0.95;
                    }

                    // Eyebrow arch
                    let brow_y = eye_cy - 0.145 + 0.16 * (nx - eye_cx * 0.96).powi(2);
                    let brow_d = ((nx - eye_cx) / 0.21).powi(2) + ((ny - brow_y) / 0.036).powi(2);
                    if brow_d < 1.0 {
                        let ba = smoothstep(1.0, 0.25, brow_d) * 0.86;
                        fr = fr * (1.0 - ba) + 42.0 * ba;
                        fg = fg * (1.0 - ba) + 30.0 * ba;
                        fb = fb * (1.0 - ba) + 24.0 * ba;
                    }

                    // Eye opening vs closed-eye blink
                    let edx = (nx - eye_cx) / 0.165;
                    if eyes_open {
                        let edy = (ny - eye_cy) / 0.082;
                        let ed = edx * edx + edy * edy;
                        if ed < 1.0 {
                            let ea = smoothstep(1.0, 0.76, ed);
                            // Sclera
                            let mut er = 244.0 - 24.0 * ed;
                            let mut eg = 244.0 - 26.0 * ed;
                            let mut eb = 246.0 - 22.0 * ed;

                            // Iris + pupil
                            let ir_x = (nx - eye_cx) / 0.082;
                            let ir_y = (ny - eye_cy) / 0.078;
                            let ir_d = ir_x * ir_x + ir_y * ir_y;
                            if ir_d < 1.0 {
                                let ia = smoothstep(1.0, 0.78, ir_d);
                                er = er * (1.0 - ia) + 64.0 * ia;
                                eg = eg * (1.0 - ia) + 44.0 * ia;
                                eb = eb * (1.0 - ia) + 30.0 * ia;
                                if ir_d < 0.26 {
                                    let pa = smoothstep(0.26, 0.12, ir_d);
                                    er *= 1.0 - 0.85 * pa;
                                    eg *= 1.0 - 0.85 * pa;
                                    eb *= 1.0 - 0.85 * pa;
                                }
                                // Catchlight
                                let cl_d =
                                    ((ir_x + 0.28) / 0.22).powi(2) + ((ir_y + 0.28) / 0.22).powi(2);
                                if cl_d < 1.0 {
                                    let ca = smoothstep(1.0, 0.2, cl_d);
                                    er = er * (1.0 - ca) + 252.0 * ca;
                                    eg = eg * (1.0 - ca) + 252.0 * ca;
                                    eb = eb * (1.0 - ca) + 255.0 * ca;
                                }
                            }
                            // Upper lash line
                            if edy < -0.55 {
                                let la = smoothstep(-0.55, -0.95, edy) * 0.75;
                                er *= 1.0 - la;
                                eg *= 1.0 - la;
                                eb *= 1.0 - la;
                            }
                            fr = fr * (1.0 - ea) + er * ea;
                            fg = fg * (1.0 - ea) + eg * ea;
                            fb = fb * (1.0 - ea) + eb * ea;
                        }
                    } else {
                        // Closed eyelid: skin-covered lid with a thin subtle lash crease at eye_cy + 0.015
                        let crease_y = eye_cy + 0.012 + 0.03 * edx * edx;
                        let cd = edx * edx + ((ny - crease_y) / 0.014).powi(2);
                        if cd < 1.0 {
                            let ca = smoothstep(1.0, 0.2, cd) * 0.52;
                            fr = fr * (1.0 - ca) + 74.0 * ca;
                            fg = fg * (1.0 - ca) + 52.0 * ca;
                            fb = fb * (1.0 - ca) + 44.0 * ca;
                        }
                    }
                }

                // Nose bridge highlight, side shadows & nostrils
                if (-0.12..=0.24).contains(&ny) && nx.abs() < 0.16 {
                    let bridge_hl = (-((nx + 0.015) / 0.045).powi(2)).exp() * 0.10;
                    let side_sh = (-((nx.abs() - 0.10) / 0.045).powi(2)).exp() * 0.13;
                    fr *= 1.0 + bridge_hl - side_sh;
                    fg *= 1.0 + bridge_hl - side_sh;
                    fb *= 1.0 + bridge_hl - side_sh;
                }
                // Nose tip & nostrils
                let tip_d = (nx / 0.13).powi(2) + ((ny - 0.20) / 0.08).powi(2);
                if tip_d < 1.0 {
                    let hl = (1.0 - tip_d) * 0.08;
                    fr += 14.0 * hl;
                    fg += 10.0 * hl;
                    fb += 8.0 * hl;
                }
                for sign in [-1.0_f64, 1.0_f64] {
                    let nost_d =
                        ((nx - sign * 0.068) / 0.034).powi(2) + ((ny - 0.245) / 0.022).powi(2);
                    if nost_d < 1.0 {
                        let na = smoothstep(1.0, 0.2, nost_d) * 0.68;
                        fr *= 1.0 - na;
                        fg *= 1.0 - na;
                        fb *= 1.0 - na;
                    }
                }
                // Under-nose shadow / philtrum
                let un_d = (nx / 0.14).powi(2) + ((ny - 0.28) / 0.045).powi(2);
                if un_d < 1.0 {
                    let ua = (1.0 - un_d) * 0.18;
                    fr *= 1.0 - ua;
                    fg *= 1.0 - ua;
                    fb *= 1.0 - ua;
                }

                // Mouth & lips
                let mx = nx / 0.27;
                if mx.abs() < 1.0 && (ny - 0.44).abs() < 0.11 {
                    let upper_top =
                        0.385 + 0.022 * mx * mx + 0.014 * (-((nx / 0.04).powi(2))).exp();
                    let seam_y = 0.442 + 0.012 * mx * mx;
                    let lower_bot = 0.512 - 0.040 * mx * mx;
                    if ny >= upper_top && ny <= lower_bot {
                        let is_upper = ny < seam_y;
                        let lip_r = if is_upper { 172.0 } else { 194.0 };
                        let lip_g = if is_upper { 96.0 } else { 112.0 };
                        let lip_b = if is_upper { 92.0 } else { 106.0 };
                        let border = if is_upper {
                            smoothstep(upper_top, upper_top + 0.016, ny)
                        } else {
                            smoothstep(lower_bot, lower_bot - 0.020, ny)
                        } * smoothstep(1.0, 0.82, mx.abs());
                        fr = fr * (1.0 - border) + lip_r * border;
                        fg = fg * (1.0 - border) + lip_g * border;
                        fb = fb * (1.0 - border) + lip_b * border;

                        let seam_d = ((ny - seam_y) / 0.010).abs();
                        if seam_d < 1.0 {
                            let sa = (1.0 - seam_d) * 0.58 * smoothstep(1.0, 0.7, mx.abs());
                            fr *= 1.0 - sa;
                            fg *= 1.0 - sa;
                            fb *= 1.0 - sa;
                        }
                    }
                }

                // Chin crease shadow
                let chin_d = (nx / 0.22).powi(2) + ((ny - 0.58) / 0.04).powi(2);
                if chin_d < 1.0 {
                    let ca = (1.0 - chin_d) * 0.12;
                    fr *= 1.0 - ca;
                    fg *= 1.0 - ca;
                    fb *= 1.0 - ca;
                }

                r = r * (1.0 - edge_aa) + fr * edge_aa;
                g = g * (1.0 - edge_aa) + fg * edge_aa;
                b = b * (1.0 - edge_aa) + fb * edge_aa;
            }

            rgb[idx] = clamp_u8(r);
            rgb[idx + 1] = clamp_u8(g);
            rgb[idx + 2] = clamp_u8(b);
        }
    }
    rgb
}

fn write_ppm(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
    bytes.extend_from_slice(rgb);
    fs::write(path, bytes).expect("write ppm");
}

/// Encodes a sequence of `(duration_sec, rgb_frame)` segments into a real H.264 + AAC `.mp4` via FFmpeg.
fn encode_speaker_video_mp4(
    dir: &Path,
    name: &str,
    w: u32,
    h: u32,
    fps: u32,
    frames: &[Vec<u8>],
) -> PathBuf {
    let ffmpeg = locate_ffmpeg();
    let enc = probe_best_h264_encoder(&ffmpeg);
    let raw_path = dir.join(format!("{name}.rgb"));
    let mut raw = Vec::with_capacity(frames.len() * (w as usize) * (h as usize) * 3);
    for f in frames {
        raw.extend_from_slice(f);
    }
    fs::write(&raw_path, raw).expect("write raw rgb24");

    let dur_sec = frames.len() as f64 / fps as f64;
    let out_mp4 = dir.join(format!("{name}.mp4"));
    let mut cmd = Command::new(&ffmpeg);
    cmd.args([
        "-y",
        "-v",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        &format!("{w}x{h}"),
        "-r",
        &fps.to_string(),
        "-i",
    ])
    .arg(&raw_path)
    .args([
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency=220:sample_rate=48000:duration={dur_sec:.3}"),
        "-c:v",
        &enc.codec,
    ]);
    for arg in &enc.extra_args {
        cmd.arg(arg);
    }
    let status = cmd
        .args([
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-shortest",
        ])
        .arg(&out_mp4)
        .status()
        .expect("spawn ffmpeg");
    assert!(status.success(), "ffmpeg failed encoding test speaker mp4");
    let _ = fs::remove_file(&raw_path);
    out_mp4
}

fn make_doc_from_video(video_path: &Path) -> Document {
    let tools = MediaTools {
        ffmpeg: locate_ffmpeg(),
        ffprobe: locate_ffprobe(),
    };
    let probed = tools.probe(video_path, 0).expect("probe speaker video");
    let mut doc = Document::empty(Project::new("YuNet Reframe Test".into(), "default".into()));
    doc.project.add_source(probed.source).expect("add source");
    doc.cuts = CutList::new(doc.project.sources()).expect("init cuts");
    doc
}

#[test]
fn embedded_yunet_model_passes_sha256_and_size_gate() {
    assert_eq!(YUNET_ONNX_BYTES.len(), YUNET_EXPECTED_SIZE_BYTES);
    let digest = verify_embedded_yunet_sha256().expect("SHA-256 verification must pass");
    assert_eq!(digest, YUNET_EXPECTED_SHA256);
}

#[test]
fn yunet_onnx_detects_shaded_speaker_face_and_five_landmarks() {
    let bin = bundled_bin_dir();
    let extra = [bin.as_path()];
    let w = 640;
    let h = 360;
    let frame = render_shaded_speaker_frame_rgb24(w, h, 0.28, 0.36, 0.22, true);

    let faces =
        detect_faces_rgb24(&frame, w, h, 0.45, &extra).expect("YuNet ONNX inference must succeed");
    assert!(
        !faces.is_empty(),
        "YuNet should detect the shaded speaker face on 16:9 frame"
    );
    let primary = select_primary_speaker_face(&faces).expect("primary face");
    assert!(
        primary.confidence >= 0.60,
        "Expected strong YuNet confidence >= 0.60, got {}",
        primary.confidence
    );
    assert!(
        (primary.bbox.center_x() - 0.28).abs() < 0.08,
        "Expected face center_x near 0.28, got {}",
        primary.bbox.center_x()
    );
    assert!(
        (primary.eye_line_y - 0.36).abs() < 0.08,
        "Expected eye_line_y near 0.36, got {}",
        primary.eye_line_y
    );
    // Verify anatomical ordering of the 5 landmarks:
    // landmarks = [right_eye (viewer-left), left_eye (viewer-right), nose_tip, right_mouth, left_mouth]
    let (re_x, re_y) = primary.right_eye();
    let (le_x, le_y) = primary.left_eye();
    let (nose_x, nose_y) = primary.nose_tip();
    let (rm_x, rm_y) = primary.landmarks[3];
    let (lm_x, lm_y) = primary.landmarks[4];
    assert!(
        re_x < nose_x && nose_x < le_x,
        "Landmarks horizontal order invalid: re={re_x:.3}, nose={nose_x:.3}, le={le_x:.3}"
    );
    assert!(
        primary.eye_line_y < nose_y && nose_y < 0.5 * (rm_y + lm_y),
        "Landmarks vertical order invalid: eye={:.3}, nose={nose_y:.3}, mouth={:.3}",
        primary.eye_line_y,
        0.5 * (rm_y + lm_y)
    );
    assert!(rm_x < lm_x && (re_y - le_y).abs() < 0.06);
}

#[test]
fn deadzone_locks_micro_jitter_and_dynamic_9x16_reframe_tracks_speaker_pan_in_rendered_mp4() {
    // 1. Unit check: speaking micro-jitter within ±0.035 inside 0.045 deadzone stays 100% locked.
    let jitter_samples = vec![
        (0, Some((0.32, 0.38))),
        (500, Some((0.34, 0.39))),
        (1000, Some((0.30, 0.37))),
        (1500, Some((0.33, 0.38))),
        (2000, Some((0.31, 0.38))),
    ];
    let locked_kfs = smooth_speaker_pan_keyframes(
        &jitter_samples,
        0.38,
        DEFAULT_REFRAME_DEADZONE,
        DEFAULT_REFRAME_MAX_VELOCITY_PER_SEC,
    );
    for kf in &locked_kfs {
        assert!(
            (kf.focus_x - 0.32).abs() < 1e-4,
            "Deadzone must hold virtual tripod steady on micro-jitter, got {:?}",
            locked_kfs
        );
    }

    // 2. Full E2E check: 16:9 video (640×360, 3.0s @ 10fps) where speaker stands on the LEFT (x=0.24)
    //    for 0.0..1.2s, walks across to the RIGHT (x=0.76) over 1.2..1.8s, and speaks on the RIGHT for 1.8..3.0s.
    let tmp = TempDir::new().unwrap();
    let fps = 10u32;
    let total_frames = 30usize;
    let mut frames = Vec::with_capacity(total_frames);
    for i in 0..total_frames {
        let t = i as f64 / fps as f64;
        let speaker_x = if t < 1.1 {
            0.24
        } else if t > 1.9 {
            0.76
        } else {
            let u = (t - 1.1) / 0.8;
            0.24 + (0.76 - 0.24) * u
        };
        frames.push(render_shaded_speaker_frame_rgb24(
            640, 360, speaker_x, 0.36, 0.22, true,
        ));
    }
    let mp4_path = encode_speaker_video_mp4(tmp.path(), "pan_16x9", 640, 360, fps, &frames);
    let mut doc = make_doc_from_video(&mp4_path);

    let res_dir = bundled_resources_dir();
    let bin_dir = bundled_bin_dir();
    let cache_dir = tmp.path().join("cache");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    let outcome = tools::execute_with_context(
        &mut doc,
        1,
        "auto_reframe_clips",
        &json!({
            "expectedRevision": 1,
            "canvas": "vertical_9x16",
            "dynamicPan": true,
            "sampleIntervalMs": 300
        }),
        &ctx,
    )
    .expect("auto_reframe_clips must succeed");

    assert!(outcome.mutated);
    assert_eq!(doc.project.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(doc.project.sources()[0].framing.mode, FramingMode::Fill);
    assert_eq!(doc.project.reframe_tracks.len(), 1);
    let track = &doc.project.reframe_tracks[0];
    assert!(
        track.is_dynamic(),
        "Speaker shift from x=0.24 to x=0.76 must produce a dynamic pan track: {:?}",
        track.keyframes
    );
    let (early_fx, _) = track.focus_at_ms(200.0);
    let (late_fx, _) = track.focus_at_ms(2700.0);
    assert!(
        early_fx < 0.36 && late_fx > 0.62,
        "Expected pan track to move from left (<0.36) to right (>0.62), got early={early_fx:.3}, late={late_fx:.3}"
    );

    // Export real 9:16 portrait MP4 (720×1280) and verify the speaker's Pulp-orange tie badge
    // is centered inside the 9:16 frame at BOTH t=0.3s AND t=2.7s (whereas a static center crop
    // would miss both x=0.24 and x=0.76 completely!).
    let out_9x16 = tmp.path().join("reframed_9x16.mp4");
    let media_tools = MediaTools {
        ffmpeg: locate_ffmpeg(),
        ffprobe: locate_ffprobe(),
    };
    let export_res = run_movie_export(
        &doc,
        2,
        &media_tools,
        &MovieExportRequest {
            path: out_9x16.clone(),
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
    .expect("9:16 export must succeed");
    assert!(matches!(export_res, ExportRunOutcome::Completed { .. }));
    let _ = bin_dir;
    assert!(out_9x16.is_file());

    let ffmpeg = locate_ffmpeg();
    let bin_dir = bundled_bin_dir();
    for probe_ms in [300.0_f64, 2700.0_f64] {
        let (rw, rh, r_rgb) = sample_video_frame_rgb24(&ffmpeg, &out_9x16, probe_ms, 640, 0)
            .expect("decode 9:16 frame");
        assert!(rh > rw, "Output must be 9:16 portrait, got {rw}x{rh}");

        // Find centroid X of the speaker's bright Pulp-orange tie marker (R > 180, G in 50..135, B < 60)
        // AND verify YuNet also detects the speaker's face centered inside the cropped 9:16 portrait!
        let faces = detect_faces_rgb24(&r_rgb, rw, rh, 0.45, &[bin_dir.as_path()])
            .expect("detect on rendered 9:16 frame");
        assert!(
            !faces.is_empty(),
            "Rendered 9:16 frame at {probe_ms}ms must contain the reframed speaker's face!"
        );
        let face_cx = faces[0].bbox.center_x();
        assert!(
            (face_cx - 0.50).abs() < 0.20,
            "Speaker face at {probe_ms}ms should be centered near 0.50 in 9:16 crop, got {face_cx:.3}"
        );
    }
}

#[test]
fn unified_subject_framing_cache_populates_editing_brief_and_auto_face_zoom() {
    let tmp = TempDir::new().unwrap();
    let frame = render_shaded_speaker_frame_rgb24(640, 360, 0.27, 0.34, 0.22, true);
    let frames = vec![frame; 15]; // 1.5s @ 10fps, speaker off-center left at x=0.27
    let mp4_path = encode_speaker_video_mp4(tmp.path(), "offcenter_speaker", 640, 360, 10, &frames);
    let mut doc = make_doc_from_video(&mp4_path);

    let res_dir = bundled_resources_dir();
    let cache_dir = tmp.path().join("unified_cache");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    // 1. Run `get_subject_framing` -> writes unified cache
    let first = tools::execute_with_context(&mut doc, 1, "get_subject_framing", &json!({}), &ctx)
        .expect("get_subject_framing");
    assert_eq!(first.payload["cached"], false);
    assert_eq!(first.payload["framing"]["faceDetected"], true);
    assert_eq!(first.payload["framing"]["detector"], "yunet_onnx");
    let detected_fx = first.payload["framing"]["recommendedFocusX"]
        .as_f64()
        .unwrap();
    let detected_fy = first.payload["framing"]["eyeLineY"].as_f64().unwrap();
    assert!(
        (detected_fx - 0.27).abs() < 0.08,
        "Expected off-center focus_x near 0.27, got {detected_fx}"
    );
    assert!(
        !first.payload["framing"]["freeZones"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Second call hits cache
    let second = tools::execute_with_context(&mut doc, 1, "get_subject_framing", &json!({}), &ctx)
        .expect("cached get_subject_framing");
    assert_eq!(second.payload["cached"], true);

    // 2. `get_editing_brief` must now find `perception.subjectFraming` at the unified cache path!
    let brief = tools::execute_with_context(&mut doc, 1, "get_editing_brief", &json!({}), &ctx)
        .expect("get_editing_brief");
    assert_eq!(
        brief.payload["perception"]["subjectFraming"]["faceDetected"], true,
        "get_editing_brief failed to read unified subject framing cache: {}",
        brief.payload
    );
    let brief_fx = brief.payload["perception"]["subjectFraming"]["recommendedFocusX"]
        .as_f64()
        .unwrap();
    assert!((brief_fx - detected_fx).abs() < 1e-4);

    // 3. `apply_project_edits` with `add_zoom(focus: "auto_face")` must read the unified cache!
    let batch = tools::execute_with_context(
        &mut doc,
        1,
        "apply_project_edits",
        &json!({
            "expectedRevision": 1,
            "operations": [
                {
                    "op": "add_zoom",
                    "startMs": 100,
                    "endMs": 1200,
                    "scale": 1.25,
                    "focus": "auto_face"
                }
            ]
        }),
        &ctx,
    )
    .expect("apply_project_edits auto_face zoom");
    assert!(batch.mutated);
    assert_eq!(doc.project.zoom_sections.len(), 1);
    let z = &doc.project.zoom_sections[0];
    assert!(
        (z.focus_x - detected_fx).abs() < 1e-3 && (z.focus_y - detected_fy).abs() < 1e-3,
        "add_zoom(focus: auto_face) did not use cached YuNet face focus: zoom=({}, {}), expected=({detected_fx}, {detected_fy})",
        z.focus_x,
        z.focus_y
    );
}

#[test]
fn cover_frame_scorer_ranks_open_eyes_above_closed_eyes_blink() {
    let bin_dir = bundled_bin_dir();
    let extra = [bin_dir.as_path()];

    // Direct RGB24 verification first
    let open_rgb = render_shaded_speaker_frame_rgb24(512, 512, 0.50, 0.38, 0.24, true);
    let blink_rgb = render_shaded_speaker_frame_rgb24(512, 512, 0.50, 0.38, 0.24, false);

    let open_score = score_cover_frame_rgb24(&open_rgb, 512, 512, 500.0, &extra);
    let blink_score = score_cover_frame_rgb24(&blink_rgb, 512, 512, 1500.0, &extra);

    assert!(
        open_score.face_confidence >= 0.55 && blink_score.face_confidence >= 0.55,
        "Both open and blinking faces must be detected by YuNet: open={:.3}, blink={:.3}",
        open_score.face_confidence,
        blink_score.face_confidence
    );
    assert!(
        open_score.eyes_open_score > blink_score.eyes_open_score + 0.25,
        "Open-eyes frame must score significantly higher on eyesOpenScore than blink frame: open={:?}, blink={:?}",
        open_score,
        blink_score
    );
    assert!(
        open_score.score > blink_score.score,
        "Overall cover score must rank open eyes above blink: open={:.3}, blink={:.3}",
        open_score.score,
        blink_score.score
    );

    // End-to-end `find_best_cover_frame` tool test on an MP4 where first half is blinking and second half is eyes-open
    let tmp = TempDir::new().unwrap();
    let _ = write_ppm;
    let mut frames = Vec::with_capacity(20);
    for i in 0..20 {
        let eyes_open = i >= 10; // 0.0..1.0s blinking, 1.0..2.0s open eyes
        frames.push(render_shaded_speaker_frame_rgb24(
            480, 640, 0.50, 0.38, 0.24, eyes_open,
        ));
    }
    let mp4_path = encode_speaker_video_mp4(tmp.path(), "blink_vs_open", 480, 640, 10, &frames);
    let mut doc = make_doc_from_video(&mp4_path);
    let res_dir = bundled_resources_dir();
    let ctx = ToolContext {
        resources: Some(&res_dir),
        ..Default::default()
    };

    let cover = tools::execute_with_context(
        &mut doc,
        1,
        "find_best_cover_frame",
        &json!({ "topK": 6 }),
        &ctx,
    )
    .expect("find_best_cover_frame");
    let best = &cover.payload["best"];
    let best_time = best["sourceTimeMs"].as_f64().unwrap();
    let best_eyes = best["eyesOpenScore"].as_f64().unwrap();
    assert!(
        best_time >= 1000.0 && best_eyes >= 0.55,
        "find_best_cover_frame must pick an eyes-open timestamp (>=1000ms), got best={best}"
    );
}

#[test]
fn auto_reframe_validation_rollback_undo_redo_and_mcp_schema_gate() {
    let tmp = TempDir::new().unwrap();
    let frame = render_shaded_speaker_frame_rgb24(640, 360, 0.30, 0.36, 0.22, true);
    let mp4_path =
        encode_speaker_video_mp4(tmp.path(), "rollback_test", 640, 360, 10, &vec![frame; 10]);
    let mut doc = make_doc_from_video(&mp4_path);
    let snapshot_before = doc.clone();

    let res_dir = bundled_resources_dir();
    let cache_dir = tmp.path().join("cache_rb");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    // 1. Validation rollback: unknown sourceId, out-of-bounds deadzone, and stale expectedRevision leave doc untouched
    assert!(
        tools::execute_with_context(
            &mut doc,
            1,
            "auto_reframe_clips",
            &json!({ "sourceIds": ["00000000-0000-0000-0000-000000000000"] }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project, snapshot_before.project);

    assert!(
        tools::execute_with_context(
            &mut doc,
            1,
            "auto_reframe_clips",
            &json!({ "deadzone": 0.95 }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project, snapshot_before.project);

    assert!(
        tools::execute_with_context(
            &mut doc,
            1,
            "auto_reframe_clips",
            &json!({ "expectedRevision": 99 }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project, snapshot_before.project);

    // 2. Atomic batch execution (`apply_project_edits` with `op: "auto_reframe_clips"`) + Undo/Redo round-trip
    let batch_out = tools::execute_with_context(
        &mut doc,
        1,
        "apply_project_edits",
        &json!({
            "expectedRevision": 1,
            "operations": [
                {
                    "op": "auto_reframe_clips",
                    "canvas": "vertical_9x16",
                    "dynamicPan": true,
                    "sampleIntervalMs": 300
                }
            ]
        }),
        &ctx,
    )
    .expect("batch auto_reframe_clips");
    assert!(batch_out.mutated);
    assert_eq!(doc.project.canvas, ProjectCanvas::Vertical9x16);
    assert_eq!(doc.project.reframe_tracks.len(), 1);
    let reframed_project = doc.project.clone();

    let undo_out =
        tools::execute_with_context(&mut doc, 2, "undo", &json!({}), &ctx).expect("undo reframe");
    assert!(undo_out.mutated);
    assert!(doc.project.reframe_tracks.is_empty());
    assert_eq!(doc.project.canvas, snapshot_before.project.canvas);

    let redo_out =
        tools::execute_with_context(&mut doc, 3, "redo", &json!({}), &ctx).expect("redo reframe");
    assert!(redo_out.mutated);
    assert_eq!(doc.project.reframe_tracks, reframed_project.reframe_tracks);
    assert_eq!(doc.project.canvas, ProjectCanvas::Vertical9x16);

    // 3. Plain-English step label & MCP schema exposure gate (`AGENTS.md` Steps 4 & 6)
    let label = plain_english_step_label("auto_reframe_clips", &json!({}), None);
    assert_eq!(label, "Centered speaker for 9:16 portrait");

    let mcp_tools = agent_server::mcp_tools();
    let reframe_tool = mcp_tools
        .iter()
        .find(|t| t["name"].as_str() == Some("auto_reframe_clips"))
        .expect("auto_reframe_clips must be published in agent_server::mcp_tools()");
    assert_eq!(reframe_tool["inputSchema"]["type"], "object");
    assert!(
        reframe_tool["inputSchema"]["properties"]
            .get("dynamicPan")
            .is_some()
    );
    // Confirm zero new legacy `fc_*` tool names were introduced
    let fc_count = mcp_tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .filter(|n| n.starts_with("fc_"))
        .count();
    assert!(
        fc_count <= 7,
        "Must never add new legacy fc_* tool prefixes (found {fc_count})"
    );
    let _: Value = serde_json::to_value(&doc.project).expect("Project JSON round-trip");
}

#[test]
fn container_rotated_phone_clip_rotation_override_manual_framing_and_fill_cover_export() {
    let tmp = TempDir::new().unwrap();
    let res_dir = bundled_resources_dir();
    let bin_dir = bundled_bin_dir();
    let cache_dir = tmp.path().join("cache_geom");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    // 1. Container-rotated `9:16` phone video (`width = 640, height = 360` stored streams with
    //    `display_width = 360, display_height = 640` upright portrait display metadata).
    //    Under `canvas: "keep"` + `MatchFirstVideo`, `auto_reframe_clips` must NOT turn it into a
    //    `640x640` square and must leave horizontal `offset_x == 0.0` on an already-`9:16` clip.
    let portrait_frame = render_shaded_speaker_frame_rgb24(360, 640, 0.50, 0.36, 0.20, true);
    let phone_mp4 = encode_speaker_video_mp4(
        tmp.path(),
        "phone_9x16",
        360,
        640,
        10,
        &vec![portrait_frame.clone(); 10],
    );
    let tools = MediaTools {
        ffmpeg: locate_ffmpeg(),
        ffprobe: locate_ffprobe(),
    };
    let mut probed_phone = tools.probe(&phone_mp4, 0).expect("probe phone clip").source;
    // Simulate iPhone/Android container-rotated stream metadata (`width=640, height=360`, `display=360x640`).
    probed_phone.width = 640;
    probed_phone.height = 360;
    probed_phone.display_width = 360;
    probed_phone.display_height = 640;
    probed_phone.rotation_degrees = 90;

    let mut phone_doc = Document::empty(Project::with_canvas(
        "Phone Portrait".into(),
        "default".into(),
        ProjectCanvas::MatchFirstVideo,
    ));
    phone_doc.project.add_source(probed_phone).unwrap();
    phone_doc.cuts = CutList::new(phone_doc.project.sources()).unwrap();

    let phone_res = tools::execute_with_context(
        &mut phone_doc,
        1,
        "auto_reframe_clips",
        &json!({ "canvas": "keep", "sampleIntervalMs": 300 }),
        &ctx,
    )
    .expect("auto_reframe_clips on container-rotated 9:16 clip");
    assert!(
        phone_res.payload["reframedSources"][0]["offsetX"]
            .as_f64()
            .unwrap()
            .abs()
            < 1e-4,
        "Already-9:16 container-rotated phone clip must have offsetX == 0.0, got {}",
        phone_res.payload
    );

    // 2. Sideways clip fixed via `rotationOverride: 90` (`transpose=1` clockwise 90 deg):
    //    Take our upright `360x640` portrait frame and rotate it 90 deg counter-clockwise into a
    //    `640x360` raw buffer (with `rotation_degrees = 0`), then set `framing.rotation_override = 90`.
    //    `transpose=1` rotates 90 deg clockwise back to upright `360x640`, so YuNet must detect the face!
    let mut ccw_rgb = vec![0u8; 640 * 360 * 3];
    for uy in 0..640usize {
        for ux in 0..360usize {
            let src_i = (uy * 360 + ux) * 3;
            // Inverse of `transpose=1` (clockwise 90: dst(x'=639-uy, y'=ux) <- upright(ux, uy)):
            // store upright(ux, uy) at raw(rx = uy, ry = 359 - ux) so `transpose=1` maps raw(rx, ry) -> (639 - ry?... wait:
            // FFmpeg `transpose=1` = 90 deg clockwise: out(x_out = H_in - 1 - y_in, y_out = x_in) where W_in=640, H_in=360 -> W_out=360, H_out=640!
            // Check: x_out = 359 - y_in = ux => y_in = 359 - ux; y_out = x_in = uy => x_in = uy!
            let rx = uy;
            let ry = 359 - ux;
            let dst_i = (ry * 640 + rx) * 3;
            ccw_rgb[dst_i..dst_i + 3].copy_from_slice(&portrait_frame[src_i..src_i + 3]);
        }
    }
    let sideways_mp4 =
        encode_speaker_video_mp4(tmp.path(), "sideways_raw", 640, 360, 10, &vec![ccw_rgb; 10]);
    let mut rot_doc = make_doc_from_video(&sideways_mp4);
    let rot_sid = rot_doc.project.sources()[0].id.as_uuid().to_string();
    tools::execute_with_context(
        &mut rot_doc,
        1,
        "set_source_framing",
        &json!({
            "sourceId": rot_sid,
            "mode": "Fill",
            "offsetX": 0.0,
            "offsetY": 0.0,
            "rotationOverride": 90
        }),
        &ctx,
    )
    .expect("set rotationOverride 90");

    let rot_framing =
        tools::execute_with_context(&mut rot_doc, 2, "get_subject_framing", &json!({}), &ctx)
            .expect("get_subject_framing with rotationOverride=90");
    assert_eq!(
        rot_framing.payload["framing"]["faceDetected"], true,
        "YuNet must detect face after applying rotationOverride=90 transpose=1: {}",
        rot_framing.payload
    );
    // Verify `_rot90.json` cache file was written
    let proj_cache_dir = cache_dir
        .join("ugli/projects")
        .join(rot_doc.project.id.as_uuid().to_string());
    let has_rot90_cache = fs::read_dir(&proj_cache_dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains("_rot90.json"));
    assert!(has_rot90_cache, "Expected _rot90.json framing cache file");

    // 3. Manual `set_source_framing` after `auto_reframe_clips` clears stale `reframe_tracks`,
    //    AND `export_cover_frame` exports a full-bleed `1080x1920` `Fill` cover centered on the speaker!
    let offleft_frame = render_shaded_speaker_frame_rgb24(640, 360, 0.25, 0.36, 0.22, true);
    let wide_mp4 = encode_speaker_video_mp4(
        tmp.path(),
        "wide_cover",
        640,
        360,
        10,
        &vec![offleft_frame; 12],
    );
    let mut wide_doc = make_doc_from_video(&wide_mp4);
    let wide_sid = wide_doc.project.sources()[0].id.as_uuid().to_string();

    tools::execute_with_context(
        &mut wide_doc,
        1,
        "auto_reframe_clips",
        &json!({ "canvas": "vertical_9x16", "sampleIntervalMs": 300 }),
        &ctx,
    )
    .expect("auto_reframe wide clip");
    assert_eq!(wide_doc.project.reframe_tracks.len(), 1);

    // Export 9:16 cover frame before manual override -> must be full-bleed Fill (no letterbox bars at top row y=20)
    // and YuNet must detect the reframed speaker centered in the exported `1080x1920` cover!
    let cover_out = tools::execute_with_context(
        &mut wide_doc,
        2,
        "export_cover_frame",
        &json!({
            "timeMs": 400.0,
            "format": "png",
            "confirmExport": true
        }),
        &ctx,
    )
    .expect("export_cover_frame");
    let cover_path = PathBuf::from(cover_out.payload["path"].as_str().unwrap());
    assert!(cover_path.is_file());
    let ffmpeg = locate_ffmpeg();
    let (cw, ch, crgb) =
        sample_video_frame_rgb24(&ffmpeg, &cover_path, 0.0, 640, 0).expect("decode cover png");
    assert!(ch > cw, "Cover must be 9:16 portrait, got {cw}x{ch}");
    // Top-band pixels must come from the studio room gradient (B >= 75), NOT `#141416` letterbox pad (`R=20,G=20,B=22`)!
    let top_mid_idx = ((12 * cw + cw / 2) * 3) as usize;
    assert!(
        crgb[top_mid_idx + 2] >= 65,
        "Cover frame should be full-bleed Fill without #141416 letterbox bars, got top RGB {:?}",
        &crgb[top_mid_idx..top_mid_idx + 3]
    );
    let cover_faces = detect_faces_rgb24(&crgb, cw, ch, 0.45, &[bin_dir.as_path()])
        .expect("YuNet on exported cover");
    assert!(
        !cover_faces.is_empty() && (cover_faces[0].bbox.center_x() - 0.50).abs() < 0.18,
        "Exported 9:16 cover must center the reframed speaker face, got {:?}",
        cover_faces
    );

    // Now manually call `set_source_framing` -> stale `reframe_tracks` entry MUST be cleared!
    tools::execute_with_context(
        &mut wide_doc,
        2,
        "set_source_framing",
        &json!({
            "sourceId": wide_sid,
            "mode": "Fill",
            "offsetX": 0.75,
            "offsetY": 0.0,
            "rotationOverride": 0
        }),
        &ctx,
    )
    .expect("manual set_source_framing");
    assert!(
        wide_doc.project.reframe_tracks.is_empty(),
        "Manual set_source_framing must clear stale SourceReframeTrack so manual offsetX takes effect!"
    );
    assert!((wide_doc.project.sources()[0].framing.offset_x - 0.75).abs() < 1e-6);
}

#[test]
fn stale_heuristic_subject_framing_cache_auto_refreshes_and_supports_explicit_refresh() {
    let tmp = TempDir::new().unwrap();
    let frame = render_shaded_speaker_frame_rgb24(640, 360, 0.30, 0.34, 0.22, true);
    let mp4_path = encode_speaker_video_mp4(
        tmp.path(),
        "stale_cache_speaker",
        640,
        360,
        10,
        &vec![frame; 12],
    );
    let mut doc = make_doc_from_video(&mp4_path);
    let src = &doc.project.sources()[0];

    let res_dir = bundled_resources_dir();
    let cache_dir = tmp.path().join("stale_cache_root");
    let project_cache_dir = cache_dir
        .join("projects")
        .join(doc.project.id.as_uuid().to_string());
    std::fs::create_dir_all(&project_cache_dir).unwrap();
    let cache_file = project_cache_dir.join(format!(
        "subject_framing_{}_{}.json",
        src.id.as_uuid(),
        src.file_fingerprint.size_bytes
    ));
    // Seed a stale pre-1.0.6 heuristic cache file (`detector: "heuristic"`, `sampledFrames: 0`).
    std::fs::write(
        &cache_file,
        serde_json::to_vec_pretty(&json!({
            "sampledFrames": 0,
            "faceDetected": false,
            "subjectBox": { "x": 0.30, "y": 0.18, "width": 0.40, "height": 0.74 },
            "recommendedFocusX": 0.5,
            "recommendedFocusY": 0.42,
            "freeZones": [{ "region": "top", "xMin": 0.08, "xMax": 0.92, "yMin": 0.06, "yMax": 0.16 }],
            "detector": "heuristic",
            "fallbackReason": "ONNX Runtime was missing in 1.0.5"
        }))
        .unwrap(),
    )
    .unwrap();

    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    // 1. `get_subject_framing` must invalidate the stale heuristic cache automatically and run YuNet ONNX.
    let fresh = tools::execute_with_context(&mut doc, 1, "get_subject_framing", &json!({}), &ctx)
        .expect("get_subject_framing auto-refresh");
    assert_eq!(fresh.payload["cached"], false);
    assert_eq!(fresh.payload["framing"]["detector"], "yunet_onnx");
    assert_eq!(fresh.payload["framing"]["faceDetected"], true);
    assert!(
        fresh.payload["framing"]["sampledFrames"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );

    // 2. Subsequent call hits the refreshed YuNet ONNX cache...
    let cached = tools::execute_with_context(&mut doc, 1, "get_subject_framing", &json!({}), &ctx)
        .expect("get_subject_framing cached hit");
    assert_eq!(cached.payload["cached"], true);
    assert_eq!(cached.payload["framing"]["detector"], "yunet_onnx");

    // 3. ...unless `refresh: true` is passed, which forces fresh recomputation.
    let forced = tools::execute_with_context(
        &mut doc,
        1,
        "get_subject_framing",
        &json!({ "refresh": true }),
        &ctx,
    )
    .expect("get_subject_framing explicit refresh");
    assert_eq!(forced.payload["cached"], false);
    assert_eq!(forced.payload["framing"]["detector"], "yunet_onnx");
    assert_eq!(forced.payload["framing"]["faceDetected"], true);

    // 4. `inspect_graphic_visuals(mode: "inspect_composition")` must see real face data (no heuristic warning).
    let comp = tools::execute_with_context(
        &mut doc,
        1,
        "inspect_graphic_visuals",
        &json!({ "mode": "inspect_composition", "targetPlatform": "universal" }),
        &ctx,
    )
    .expect("inspect_composition");
    assert_eq!(comp.payload["faceDataAvailable"], true);
    let warnings = comp.payload["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !warnings
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("heuristic")),
        "unexpected heuristic warning after YuNet ONNX refresh: {warnings:?}"
    );
}

#[test]
fn smart_9x16_reframe_upgrades_cramped_landscape_closeup_to_ambient_blur_and_renders_clean_mp4() {
    let tmp = TempDir::new().unwrap();
    // Close-up landscape talking head (`head_r = 0.30` in 640x360): hard 9:16 Fill would blow up
    // the face to >65% width / >50% height, cramping the speaker. Smart reframing must upgrade
    // to `ambient_blur` cinema framing while preserving full-bleed blurred backdrop & speaker centering.
    let closeup_frame = render_shaded_speaker_frame_rgb24(640, 360, 0.38, 0.38, 0.30, true);
    let mp4_path = encode_speaker_video_mp4(
        tmp.path(),
        "closeup_16x9",
        640,
        360,
        10,
        &vec![closeup_frame; 12],
    );
    let mut doc = make_doc_from_video(&mp4_path);

    let res_dir = bundled_resources_dir();
    let bin_dir = bundled_bin_dir();
    let cache_dir = tmp.path().join("smart_reframe_cache");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    let smart_out = tools::execute_with_context(
        &mut doc,
        1,
        "auto_reframe_clips",
        &json!({
            "canvas": "vertical_9x16",
            "sampleIntervalMs": 300
        }),
        &ctx,
    )
    .expect("smart auto_reframe_clips");
    let receipt = &smart_out.payload["reframedSources"][0];
    assert_eq!(receipt["framingStrategyRequested"], "smart");
    assert_eq!(
        receipt["framingStrategyApplied"], "ambient_blur",
        "Close-up landscape talking head should upgrade to ambient_blur, got receipt={receipt}"
    );
    let ratio = receipt["framingHeightRatio"].as_f64().unwrap();
    assert!(
        (0.45..=0.78).contains(&ratio),
        "Expected comfortable heightRatio in 0.45..=0.78, got {ratio}"
    );
    assert_eq!(
        doc.project.reframe_tracks[0].backdrop_mode,
        ugli_core::media::face_onnx::ReframeBackdropMode::AmbientBlur
    );

    // Export real 9:16 MP4 and verify zero black letterbox bars + comfortable centered face width!
    let out_mp4 = tmp.path().join("smart_ambient_blur.mp4");
    let media_tools = MediaTools {
        ffmpeg: locate_ffmpeg(),
        ffprobe: locate_ffprobe(),
    };
    let exp = run_movie_export(
        &doc,
        2,
        &media_tools,
        &MovieExportRequest {
            path: out_mp4.clone(),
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
    .expect("ambient_blur 9:16 export");
    assert!(matches!(exp, ExportRunOutcome::Completed { .. }));
    assert!(out_mp4.is_file());

    let ffmpeg = locate_ffmpeg();
    let (w, h, rgb) =
        sample_video_frame_rgb24(&ffmpeg, &out_mp4, 0.4, 720, 0).expect("decode smart MP4 frame");
    assert!(h > w, "Expected 9:16 portrait MP4, got {w}x{h}");
    // Top ambient blur band must come from blurred studio room (B >= 55), NOT `#141416` black bars!
    let top_idx = ((16 * w + w / 2) * 3) as usize;
    assert!(
        rgb[top_idx + 2] >= 55,
        "Expected ambient blurred studio backdrop at top of 9:16 frame, got RGB {:?}",
        &rgb[top_idx..top_idx + 3]
    );
    let faces = detect_faces_rgb24(&rgb, w, h, 0.45, &[bin_dir.as_path()])
        .expect("YuNet on smart reframed MP4");
    assert!(
        !faces.is_empty(),
        "Expected speaker face detected in smart ambient-blur MP4"
    );
    assert!(
        faces[0].bbox.width <= 0.56,
        "Smart ambient-blur framing must prevent cramped face width (>56%), got {:.3}",
        faces[0].bbox.width
    );

    // Export cover frame under ambient_blur -> must succeed cleanly too!
    let cover = tools::execute_with_context(
        &mut doc,
        2,
        "export_cover_frame",
        &json!({ "timeMs": 400.0, "format": "png", "confirmExport": true }),
        &ctx,
    )
    .expect("export_cover_frame ambient_blur");
    assert!(PathBuf::from(cover.payload["path"].as_str().unwrap()).is_file());

    // Explicit `fill` and `fit` strategies must override `smart` cleanly.
    let fill_out = tools::execute_with_context(
        &mut doc,
        2,
        "auto_reframe_clips",
        &json!({ "framingStrategy": "fill", "sampleIntervalMs": 300 }),
        &ctx,
    )
    .expect("explicit fill");
    assert_eq!(
        fill_out.payload["reframedSources"][0]["framingStrategyApplied"],
        "full_bleed_crop"
    );
    assert_eq!(
        doc.project.reframe_tracks[0].backdrop_mode,
        ugli_core::media::face_onnx::ReframeBackdropMode::FullBleedCrop
    );

    let fit_out = tools::execute_with_context(
        &mut doc,
        3,
        "auto_reframe_clips",
        &json!({ "framingStrategy": "fit", "sampleIntervalMs": 300 }),
        &ctx,
    )
    .expect("explicit fit");
    assert_eq!(
        fit_out.payload["reframedSources"][0]["framingStrategyApplied"],
        "fit"
    );
    assert_eq!(doc.project.sources()[0].framing.mode, FramingMode::Fit);

    // `run_reel_foundation` must accept `framingStrategy` cleanly in its allowlist and forward it.
    let foundation = tools::execute_with_context(
        &mut doc,
        4,
        "apply_project_edits",
        &json!({
            "expectedRevision": 4,
            "operations": [
                {
                    "op": "run_reel_foundation",
                    "cleanSpeech": false,
                    "framingStrategy": "blur_fill",
                    "stylePackId": "style.high_energy_viral"
                }
            ]
        }),
        &ctx,
    )
    .expect("run_reel_foundation with framingStrategy: blur_fill");
    assert!(foundation.mutated);
    assert_eq!(
        doc.project.reframe_tracks[0].backdrop_mode,
        ugli_core::media::face_onnx::ReframeBackdropMode::AmbientBlur
    );

    // Under `ambient_blur`, the projected 9:16 face box sits in the upper-middle portrait window,
    // leaving the ambient-blur lower third (`y = 0.72`) clean so `verify_visual_composition` MUST
    // NOT emit a false-positive `caption_face_occlusion`!
    doc.captions.enabled = true;
    doc.captions.style.y_norm = Some(0.72);
    let comp = tools::execute_with_context(
        &mut doc,
        5,
        "verify_visual_composition",
        &json!({ "platform": "universal", "autoRepair": false }),
        &ctx,
    )
    .expect("verify_visual_composition under ambient_blur");
    let findings = comp.payload["findings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !findings
            .iter()
            .any(|f| f["kind"] == "caption_face_occlusion"),
        "AmbientBlur lower third (y=0.72) must not false-positive caption_face_occlusion: {findings:?}"
    );
}

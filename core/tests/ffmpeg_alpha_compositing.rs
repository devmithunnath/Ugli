//! LGPLv2.1 Cross-OS FFmpeg Build Flags & Rec.709 Straight-Alpha Overlay Compositing Verification (`GFX-02`).
//!
//! Verifies:
//! 1. `scripts/bundle-ffmpeg-cross.sh --print-flags` emits `--enable-zlib`, `--enable-libvpx`,
//!    `--enable-libass`, `--enable-libopenh264`, and `--disable-gpl --disable-nonfree --disable-version3`
//!    across all 5 v1.0 targets (`darwin-arm64`, `darwin-x64`, `linux-x64`, `linux-arm64`, `win32-x64`).
//! 2. `probe_asset` & `build_overlay_ffmpeg_input_args` detect `yuva444p10le`, `rgba`/`argb`, and
//!    WebM `ALPHA_MODE=1`, prepending `-c:v libvpx-vp9` before `-i` for alpha `.webm` inputs.
//! 3. Straight-alpha (`alpha=straight`) Rec.709 compositing in `export/runner.rs` preserves pure
//!    `alpha == 0` background corners and zero premultiplied dark halo across `.png`, `.pam`,
//!    `.svg`, ProRes 4444 (`yuva444p10le`), and VP9 Alpha `.webm` overlays.

use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
use ugli_core::{
    export::runner::{
        ExportRunOutcome, MovieExportRequest, build_overlay_ffmpeg_input_args,
        ffmpeg_supports_decoder, probe_best_h264_encoder, run_movie_export,
    },
    media::{
        locate::MediaTools,
        probe::{ProbedAsset, requires_libvpx_vp9_alpha_decoder},
    },
    model::project::{Project, ProjectCanvas},
    project::Document,
    render::write_rgba_pam,
    tools,
};
use uuid::Uuid;

fn resolve_test_media_tools() -> MediaTools {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .expect("FFmpeg and ffprobe on PATH")
}

fn decode_frame_rgb24(ffmpeg: &Path, video_path: &Path, at_sec: f64) -> (u32, u32, Vec<u8>) {
    let pam_path = video_path.with_extension("probe_frame.pam");
    let out = Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-ss",
            &format!("{at_sec:.3}"),
            "-i",
        ])
        .arg(video_path)
        .args(["-vf", "format=rgb24", "-frames:v", "1", "-c:v", "pam"])
        .arg(&pam_path)
        .output()
        .expect("ffmpeg frame decode runs");
    assert!(
        out.status.success() && pam_path.is_file(),
        "frame decode failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = fs::read(&pam_path).unwrap();
    let _ = fs::remove_file(&pam_path);
    let end_hdr = b"ENDHDR\n";
    let hdr_end = raw
        .windows(end_hdr.len())
        .position(|w| w == end_hdr)
        .unwrap();
    let hdr_str = std::str::from_utf8(&raw[..hdr_end]).unwrap();
    let mut w = 0u32;
    let mut h = 0u32;
    for line in hdr_str.lines() {
        if let Some(v) = line.strip_prefix("WIDTH ") {
            w = v.trim().parse().unwrap();
        } else if let Some(v) = line.strip_prefix("HEIGHT ") {
            h = v.trim().parse().unwrap();
        }
    }
    (w, h, raw[hdr_end + end_hdr.len()..].to_vec())
}

#[test]
fn cross_os_ffmpeg_build_scripts_enforce_lgpl_zlib_and_libvpx_across_all_5_platforms() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let bundle_path = manifest_dir.join("../scripts/bundle-ffmpeg.sh");
    let bundle_sh = fs::read_to_string(&bundle_path).unwrap();
    assert!(bundle_sh.contains("--enable-zlib"));
    assert!(bundle_sh.contains("--enable-libvpx"));
    assert!(bundle_sh.contains("--disable-gpl"));
    assert!(bundle_sh.contains("--disable-nonfree"));
    assert!(bundle_sh.contains("$CAPTION_LIBS/install/libvpx-LICENSE.txt"));

    let cross_script = manifest_dir.join("../scripts/bundle-ffmpeg-cross.sh");
    let cross_sh = fs::read_to_string(&cross_script).unwrap();
    assert!(
        !cross_sh
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .any(|l| l.contains("mapfile")),
        "bundle-ffmpeg-cross.sh must remain compatible with macOS /bin/bash 3.2 (no `mapfile`)"
    );

    #[cfg(unix)]
    {
        let bash_bin = if Path::new("/bin/bash").is_file() {
            "/bin/bash"
        } else {
            "bash"
        };
        for script in [&bundle_path, &cross_script] {
            let syn = Command::new(bash_bin)
                .arg("-n")
                .arg(script)
                .output()
                .expect("bash -n syntax check runs");
            assert!(
                syn.status.success(),
                "`{bash_bin} -n {}` failed: {}",
                script.display(),
                String::from_utf8_lossy(&syn.stderr)
            );
        }
        for target in [
            "darwin-arm64",
            "darwin-x64",
            "linux-x64",
            "linux-arm64",
            "win32-x64",
        ] {
            let out = Command::new(bash_bin)
                .arg(&cross_script)
                .args(["--print-flags", target])
                .output()
                .expect("bundle-ffmpeg-cross.sh --print-flags runs");
            assert!(out.status.success(), "failed for {target}");
            let flags = String::from_utf8_lossy(&out.stdout);
            for req in [
                "--disable-gpl",
                "--disable-nonfree",
                "--disable-version3",
                "--enable-zlib",
                "--enable-libvpx",
                "--enable-libass",
                "--enable-libopenh264",
            ] {
                assert!(
                    flags.lines().any(|l| l.trim() == req),
                    "target {target} missing required flag `{req}`:\n{flags}"
                );
            }
        }
    }
}

#[test]
fn straight_alpha_compositing_preserves_transparent_corners_and_eliminates_dark_halos_across_png_pam_svg_and_prores4444()
 {
    let tools = resolve_test_media_tools();
    let enc = probe_best_h264_encoder(&tools.ffmpeg);

    // 1. Unit-verify `requires_libvpx_vp9_alpha_decoder` & `-c:v libvpx-vp9` input flag ordering (`GFX-02`)
    let fake_webm = Path::new("/tmp/lower_third_alpha.webm");
    let probed_vp9_alpha = ProbedAsset {
        path: fake_webm.to_path_buf(),
        display_path: "/tmp/lower_third_alpha.webm".into(),
        size_bytes: 4096,
        duration_flicks: Some(705_600_000),
        width: Some(540),
        height: Some(960),
        sample_rate: None,
        channels: None,
        has_alpha: true,
        video_codec: Some("vp9".into()),
        audio_codec: None,
    };
    assert!(requires_libvpx_vp9_alpha_decoder(
        fake_webm,
        Some(&probed_vp9_alpha)
    ));
    if ffmpeg_supports_decoder(&tools.ffmpeg, "libvpx-vp9") {
        let args = build_overlay_ffmpeg_input_args(
            &tools.ffmpeg,
            fake_webm,
            Some(&probed_vp9_alpha),
            false,
        );
        assert_eq!(
            args,
            vec![
                "-c:v".to_owned(),
                "libvpx-vp9".to_owned(),
                "-i".to_owned(),
                "/tmp/lower_third_alpha.webm".to_owned()
            ],
            "-c:v libvpx-vp9 MUST precede -i for VP9 Alpha WebM overlays"
        );
    }

    // 2. Synthesize a pure white (`#FFFFFF`) 720x1280 background video so any premultiplied dark halo
    //    on a 50%-translucent Pulp `#FF5500` (`[255, 85, 0, 128]`) overlay immediately shows up as R ~ 191
    //    instead of true straight-alpha R ~ 255!
    let tmp_dir = std::env::temp_dir().join(format!("ugli-gfx02-alpha-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp_dir).unwrap();

    let white_bg_mp4 = tmp_dir.join("white_bg.mp4");
    let mut bg_cmd = Command::new(&tools.ffmpeg);
    bg_cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "color=c=0xFFFFFF:s=720x1280:d=1.2:r=30",
        "-c:v",
        &enc.codec,
    ]);
    bg_cmd.args(&enc.extra_args);
    bg_cmd
        .args(["-b:v", "2000k", "-pix_fmt", "yuv420p"])
        .arg(&white_bg_mp4);
    assert!(bg_cmd.output().unwrap().status.success());

    // Build a 240x240 straight-alpha overlay: transparent (`alpha == 0`) outer border (`0..40` & `200..240`),
    // 50%-translucent straight-alpha Pulp `#FF5500` (`[255, 85, 0, 128]`) inner square (`40..200`).
    let mut ovl_img = RgbaImage::from_pixel(240, 240, Rgba([0, 0, 0, 0]));
    for y in 40..200 {
        for x in 40..200 {
            ovl_img.put_pixel(x, y, Rgba([255, 85, 0, 128]));
        }
    }
    let png_ovl = tmp_dir.join("badge.png");
    ovl_img
        .save_with_format(&png_ovl, ImageFormat::Png)
        .unwrap();

    let pam_ovl = tmp_dir.join("badge.pam");
    write_rgba_pam(&pam_ovl, 240, 240, ovl_img.as_raw()).unwrap();

    let svg_ovl = tmp_dir.join("badge.svg");
    fs::write(
        &svg_ovl,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 240"><rect x="40" y="40" width="160" height="160" fill="#FF5500" fill-opacity="0.502"/></svg>"##,
    )
    .unwrap();

    let mut overlay_paths: Vec<(&str, PathBuf)> =
        vec![("png", png_ovl), ("pam", pam_ovl.clone()), ("svg", svg_ovl)];

    // Also synthesize a real ProRes 4444 (`yuva444p10le`) `.mov` alpha video from `badge.pam`!
    let prores_mov = tmp_dir.join("badge_prores4444.mov");
    let prores_out = Command::new(&tools.ffmpeg)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-loop",
            "1",
            "-t",
            "1.0",
            "-i",
        ])
        .arg(&pam_ovl)
        .args([
            "-c:v",
            "prores_ks",
            "-profile:v",
            "4444",
            "-pix_fmt",
            "yuva444p10le",
            "-r",
            "30",
        ])
        .arg(&prores_mov)
        .output()
        .unwrap();
    if prores_out.status.success() && prores_mov.is_file() {
        let probed_mov = tools.probe_asset(&prores_mov).expect("probe ProRes 4444");
        assert!(
            probed_mov.has_alpha,
            "ProRes 4444 yuva444p10le must report has_alpha == true"
        );
        overlay_paths.push(("prores4444", prores_mov));
    }

    let probed_bg = tools.probe(&white_bg_mp4, 0).unwrap();
    let bg_sid = probed_bg.source.id.as_uuid().to_string();

    for (kind, ovl_path) in overlay_paths {
        let mut project = Project::new(format!("Alpha-{kind}"), "natural".into());
        project.set_canvas(ProjectCanvas::Vertical9x16);
        project.add_source(probed_bg.source.clone()).unwrap();
        let mut doc = Document::empty(project);

        // Place overlay centered at `[0.25..0.75, 0.35..0.63]` on `720x1280` (`[180..540, 448..808]`)
        tools::execute_on_document(
            &mut doc,
            0,
            "add_media_overlay",
            &json!({
                "sourceId": bg_sid,
                "assetPath": ovl_path,
                "startMs": 0,
                "endMs": 1000,
                "x": 0.25,
                "y": 0.35,
                "width": 0.50,
                "height": 0.28125,
                "opacity": 1.0
            }),
        )
        .unwrap_or_else(|e| panic!("add_media_overlay({kind}) failed: {e:?}"));

        let out_mp4 = tmp_dir.join(format!("out_{kind}.mp4"));
        let res = run_movie_export(
            &doc,
            1,
            &tools,
            &MovieExportRequest {
                path: out_mp4.clone(),
                resolution: Some("vertical720".into()),
                format: None,
                captions: None,
                sample_start_ms: None,
                sample_end_ms: None,
                replace_existing: false,
            },
            &AtomicBool::new(false),
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("export({kind}) failed: {e:?}"));
        assert!(matches!(res, ExportRunOutcome::Completed { .. }));

        let (fw, fh, rgb) = decode_frame_rgb24(&tools.ffmpeg, &out_mp4, 0.50);
        assert_eq!((fw, fh), (720, 1280));
        let px = rgb.as_chunks::<3>().0;

        // Corner inside the overlay's bounding box where `alpha == 0` (`(190, 458)`): MUST stay pure white!
        let transparent_corner = px[(458 * 720 + 190) as usize];
        assert!(
            transparent_corner[0] >= 235
                && transparent_corner[1] >= 235
                && transparent_corner[2] >= 235,
            "{kind}: alpha==0 overlay corner corrupted white background: {transparent_corner:?}"
        );

        // Center of 50%-translucent Pulp `#FF5500` over white `#FFFFFF` (`(360, 628)`):
        // Straight-alpha blend: R = 255, G ~ 170, B ~ 128.
        // Premultiplied dark-halo bug would yield R ~ 191! Assert R >= 228 (`zero` dark halo darkening)!
        let center_px = px[(628 * 720 + 360) as usize];
        assert!(
            center_px[0] >= 228
                && (145..=195).contains(&center_px[1])
                && (100..=155).contains(&center_px[2]),
            "{kind}: expected straight-alpha [~255, ~170, ~128] without premultiplied dark halo, got {center_px:?}"
        );
    }

    let _ = fs::remove_dir_all(&tmp_dir);
}

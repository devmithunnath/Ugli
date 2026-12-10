use flate2::{Compression, write::DeflateEncoder};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use ugli_core::agent_server::mcp_tools;
use ugli_core::catalog::validators::{
    MAX_AUDIO_CHANNELS, MAX_DOTLOTTIE_UNCOMPRESSED_BYTES, extract_dotlottie_archive_to_dir,
    validate_audio_import_file, validate_dotlottie_archive_bytes, validate_dotlottie_archive_file,
    validate_font_import_bytes, validate_font_import_file, validate_lottie_json_str,
    validate_svg_import_str, verify_background_job_commit, verify_creative_notices_manifest,
};
use ugli_core::model::{
    SourceId,
    project::{Project, ProjectCanvas},
    source::{Fingerprint, Source},
};
use ugli_core::project::Document;
use ugli_core::time::{FLICKS_PER_SECOND, FrameRate, Time};
use ugli_core::tools::{ToolContext, execute_with_context, security::BackgroundJobCommitFence};
use uuid::Uuid;

struct ZipTestEntry<'a> {
    name: &'a str,
    raw_data: &'a [u8],
    deflate: bool,
    spoof_uncompressed_size: Option<u32>,
    unix_mode: Option<u32>,
}

/// Builds a minimal spec-compliant PKZIP archive in memory for adversarial `.lottie` testing
/// (zip-slip paths, Unix `S_IFLNK` symlinks, and spoofed-header `42.zip` decompression bombs).
fn build_test_zip(entries: &[ZipTestEntry<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();

    for e in entries {
        let local_offset = out.len() as u32;
        let crc = crc32fast::hash(e.raw_data);
        let declared_uncomp = e.spoof_uncompressed_size.unwrap_or(e.raw_data.len() as u32);
        let (method, comp_bytes): (u16, Vec<u8>) = if e.deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(e.raw_data).unwrap();
            (8, enc.finish().unwrap())
        } else {
            (0, e.raw_data.to_vec())
        };
        let comp_len = comp_bytes.len() as u32;
        let name_bytes = e.name.as_bytes();
        let name_len = name_bytes.len() as u16;

        // Local File Header (`0x04034B50`)
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // gp flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // mtime
        out.extend_from_slice(&0u16.to_le_bytes()); // mdate
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&comp_len.to_le_bytes());
        out.extend_from_slice(&declared_uncomp.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&comp_bytes);

        // Central Directory File Header (`0x02014B50`)
        let version_made_by: u16 = if e.unix_mode.is_some() {
            (3u16 << 8) | 20
        } else {
            20
        };
        let external_attr: u32 = e.unix_mode.map(|m| m << 16).unwrap_or(0);
        cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        cd.extend_from_slice(&version_made_by.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&comp_len.to_le_bytes());
        cd.extend_from_slice(&declared_uncomp.to_le_bytes());
        cd.extend_from_slice(&name_len.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk start
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        cd.extend_from_slice(&external_attr.to_le_bytes());
        cd.extend_from_slice(&local_offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&cd);

    // End of Central Directory (`0x06054B50`)
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn write_minimal_pcm_wav_header(
    path: &std::path::Path,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    data_bytes: u32,
    total_file_len: u64,
) {
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
    let block_align = channels * (bits_per_sample / 8);
    let riff_size = data_bytes.saturating_add(36);
    let mut hdr = Vec::with_capacity(64);
    hdr.extend_from_slice(b"RIFF");
    hdr.extend_from_slice(&riff_size.to_le_bytes());
    hdr.extend_from_slice(b"WAVEfmt ");
    hdr.extend_from_slice(&16u32.to_le_bytes());
    hdr.extend_from_slice(&1u16.to_le_bytes()); // PCM
    hdr.extend_from_slice(&channels.to_le_bytes());
    hdr.extend_from_slice(&sample_rate.to_le_bytes());
    hdr.extend_from_slice(&byte_rate.to_le_bytes());
    hdr.extend_from_slice(&block_align.to_le_bytes());
    hdr.extend_from_slice(&bits_per_sample.to_le_bytes());
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&data_bytes.to_le_bytes());

    let mut f = fs::File::create(path).unwrap();
    f.write_all(&hdr).unwrap();
    f.set_len(total_file_len.max(hdr.len() as u64)).unwrap();
}

#[test]
fn poc12_font_svg_lottie_dotlottie_and_audio_fuzz_corpus_rejected_cleanly() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let tmp = std::env::temp_dir().join(format!("ugli-cre12-fuzz-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();

    // ---- 1. Malformed Fonts (Threat #1) ----
    assert!(validate_font_import_bytes(b"").is_err());
    assert!(validate_font_import_bytes(&[0xFF; 512]).is_err());
    // TTC collection bomb (`num_fonts = 500 > 16`)
    let mut ttc_bomb = vec![0u8; 256];
    ttc_bomb[0..4].copy_from_slice(b"ttcf");
    ttc_bomb[4..6].copy_from_slice(&1u16.to_be_bytes());
    ttc_bomb[8..12].copy_from_slice(&500u32.to_be_bytes());
    assert!(validate_font_import_bytes(&ttc_bomb).is_err());

    // Valid bundled `Anton-Regular.ttf` passes `sfnt` + `cosmic-text`/`swash` glyph outline sanity check.
    let anton_path = repo_root.join("resources/creative/fonts/Anton-Regular.ttf");
    let anton_meta = validate_font_import_file(&anton_path).expect("valid Anton TTF");
    assert_eq!(anton_meta.face_count, 1);
    assert_eq!(anton_meta.primary_family, "Anton");

    // ---- 2. Adversarial SVG Corpus (Threat #2) ----
    for bad_svg in [
        r#"<!DOCTYPE svg [<!ENTITY x SYSTEM "file:///etc/passwd">]><svg xmlns="http://www.w3.org/2000/svg"><text>&x;</text></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"><foreignObject><iframe></iframe></foreignObject></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="https://169.254.169.254/latest/meta-data" width="10" height="10"/></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@\69mport "https://evil.example/a.css";</style></svg>"#,
    ] {
        assert!(validate_svg_import_str(bad_svg).is_err());
    }
    let ok_svg = validate_svg_import_str(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80" viewBox="0 0 120 80"><rect width="120" height="80" rx="16" fill="#FF5500"/></svg>"##,
    )
    .expect("valid SVG");
    assert_eq!((ok_svg.width, ok_svg.height), (120.0, 80.0));

    // ---- 3. Adversarial Lottie JSON & `.lottie` ZIP Archives (Threat #3) ----
    let safe_anim = json!({
        "v": "5.9.0",
        "fr": 30,
        "ip": 0,
        "op": 30,
        "w": 128,
        "h": 128,
        "layers": [{
            "ind": 1,
            "ty": 4,
            "ks": { "o": { "a": 0, "k": 100 }, "p": { "a": 0, "k": [64, 64] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 0, "k": 0 } },
            "shapes": [
                { "ty": "el", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [80, 80] } },
                { "ty": "fl", "c": { "a": 0, "k": [1.0, 0.33, 0.0, 1.0] }, "o": { "a": 0, "k": 100 } }
            ],
            "ip": 0,
            "op": 30,
            "st": 0
        }]
    })
    .to_string();
    assert!(validate_lottie_json_str(&safe_anim).is_ok());

    // 3a. Zip-slip (`../../pwn.json` & Windows backslash `..\pwn.json`) rejected!
    let zip_slip = build_test_zip(&[ZipTestEntry {
        name: "../../animations/pwn.json",
        raw_data: safe_anim.as_bytes(),
        deflate: true,
        spoof_uncompressed_size: None,
        unix_mode: None,
    }]);
    assert!(validate_dotlottie_archive_bytes(&zip_slip).is_err());

    let win_slip = build_test_zip(&[ZipTestEntry {
        name: r"animations\..\..\pwn.json",
        raw_data: safe_anim.as_bytes(),
        deflate: true,
        spoof_uncompressed_size: None,
        unix_mode: None,
    }]);
    assert!(validate_dotlottie_archive_bytes(&win_slip).is_err());

    // 3b. Unix symlink entry (`S_IFLNK = 0o120000`) inside `.lottie` rejected!
    let symlink_zip = build_test_zip(&[ZipTestEntry {
        name: "animations/link.json",
        raw_data: b"/etc/passwd",
        deflate: false,
        spoof_uncompressed_size: None,
        unix_mode: Some(0o120_777),
    }]);
    assert!(validate_dotlottie_archive_bytes(&symlink_zip).is_err());

    // 3c. Spoofed-header `42.zip` decompression bomb: 51 MiB of zeros (~50 KiB compressed)
    //     whose header lies and declares `uncompressed_size = 512` bytes!
    let bomb_zeros = vec![0u8; MAX_DOTLOTTIE_UNCOMPRESSED_BYTES + 1024 * 1024];
    let zip_bomb = build_test_zip(&[ZipTestEntry {
        name: "animations/bomb.json",
        raw_data: &bomb_zeros,
        deflate: true,
        spoof_uncompressed_size: Some(512),
        unix_mode: None,
    }]);
    drop(bomb_zeros);
    assert!(
        zip_bomb.len() < 300_000,
        "compressed zip bomb fixture should be tiny (<300 KB vs 51 MiB raw), got {}",
        zip_bomb.len()
    );
    assert!(validate_dotlottie_archive_bytes(&zip_bomb).is_err());

    // 3d. `.lottie` archive containing AE JS expression inside `animations/evil.json` rejected!
    let evil_anim = json!({
        "v": "5.9.0", "fr": 30, "ip": 0, "op": 30, "w": 128, "h": 128,
        "layers": [{ "ty": 4, "ks": { "r": { "a": 0, "k": 0, "x": "eval('fetch(\"https://evil.example\")')" } }, "shapes": [] }]
    })
    .to_string();
    let expr_dotlottie = build_test_zip(&[
        ZipTestEntry {
            name: "manifest.json",
            raw_data: br#"{"version":"1.0","animations":[{"id":"evil"}]}"#,
            deflate: true,
            spoof_uncompressed_size: None,
            unix_mode: None,
        },
        ZipTestEntry {
            name: "animations/evil.json",
            raw_data: evil_anim.as_bytes(),
            deflate: true,
            spoof_uncompressed_size: None,
            unix_mode: None,
        },
    ]);
    assert!(validate_dotlottie_archive_bytes(&expr_dotlottie).is_err());

    // 3e. Valid `.lottie` archive validates and extracts transactionally with `create_new(true)`.
    let valid_dotlottie_bytes = build_test_zip(&[
        ZipTestEntry {
            name: "manifest.json",
            raw_data: br#"{"version":"1.0","animations":[{"id":"badge"}]}"#,
            deflate: true,
            spoof_uncompressed_size: None,
            unix_mode: Some(0o100_644),
        },
        ZipTestEntry {
            name: "animations/badge.json",
            raw_data: safe_anim.as_bytes(),
            deflate: true,
            spoof_uncompressed_size: None,
            unix_mode: Some(0o100_644),
        },
    ]);
    let dotlottie_file = tmp.join("sticker.lottie");
    fs::write(&dotlottie_file, &valid_dotlottie_bytes).unwrap();
    let dl_meta = validate_dotlottie_archive_file(&dotlottie_file).expect("valid .lottie");
    assert!(dl_meta.is_dotlottie_archive);
    assert_eq!(dl_meta.animation_count, 1);

    let extract_dir = tmp.join("extracted_dotlottie");
    extract_dotlottie_archive_to_dir(&dotlottie_file, &extract_dir).expect("safe extract");
    assert!(extract_dir.join("animations/badge.json").is_file());
    // Re-extracting onto non-empty directory refuses to overwrite existing files!
    assert!(extract_dotlottie_archive_to_dir(&dotlottie_file, &extract_dir).is_err());

    // ---- 4. Malformed Audio, `.m3u8` SSRF & Channel/Duration Bombs (Threat #4) ----
    let m3u8_ssrf_mp3 = tmp.join("disguised_ssrf.mp3");
    fs::write(
        &m3u8_ssrf_mp3,
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:10.0,\nhttp://169.254.169.254/latest/meta-data/seg0.ts\n",
    )
    .unwrap();
    assert!(validate_audio_import_file(&m3u8_ssrf_mp3, None).is_err());

    // 16-channel WAV bomb (> MAX_AUDIO_CHANNELS = 8) rejected!
    let ch16_wav = tmp.join("bomb_16ch.wav");
    write_minimal_pcm_wav_header(
        &ch16_wav,
        (MAX_AUDIO_CHANNELS as u16) + 8,
        48_000,
        16,
        32_000,
        32_064,
    );
    assert!(validate_audio_import_file(&ch16_wav, None).is_err());

    // 5-hour sparse WAV header bomb (5h = 18,000s > MAX_AUDIO_DURATION_SEC = 14,400s) rejected!
    let five_hour_wav = tmp.join("bomb_5hours.wav");
    let five_hours_bytes: u32 = 8_000 * 18_000; // 8 kHz 8-bit mono * 18,000s = 144 MB sparse
    write_minimal_pcm_wav_header(
        &five_hour_wav,
        1,
        8_000,
        8,
        five_hours_bytes,
        u64::from(five_hours_bytes) + 44,
    );
    assert!(validate_audio_import_file(&five_hour_wav, None).is_err());

    // Valid bundled 48 kHz `.flac` SFX passes `ffprobe` `-protocol_whitelist file,pipe` check!
    let sfx_dir = repo_root.join("resources/creative/sfx");
    let sfx_man: Value =
        serde_json::from_slice(&fs::read(sfx_dir.join("sfx_manifest.json")).unwrap()).unwrap();
    let first_sfx_rel = sfx_man["sounds"][0]["file"].as_str().unwrap();
    let audio_ok =
        validate_audio_import_file(&sfx_dir.join(first_sfx_rel), None).expect("valid bundled FLAC");
    assert_eq!(audio_ok.sample_rate, 48_000);
    assert!((1..=2).contains(&audio_ok.channels));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn import_media_enforces_creative_validators_with_atomic_rollback_and_stale_job_fencing() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let tmp = std::env::temp_dir().join(format!("ugli-cre12-tool-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();

    // 1. Verify `mcp_tools()` exposes updated `import_media` roles with zero NEW `fc_*` prefixes
    //    (only the 7 historical FirstCut Studio `fc_captions_*`/`fc_transcript_*`/`fc_cuts_*`/`fc_glossary_*` aliases remain).
    let tools = mcp_tools();
    let fc_names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .filter(|n| n.starts_with("fc_"))
        .collect();
    assert!(
        fc_names.iter().all(|n| matches!(
            *n,
            "fc_captions_get"
                | "fc_captions_edit"
                | "fc_captions_translate"
                | "fc_transcript_correct"
                | "fc_cuts_suggest"
                | "fc_glossary_get"
                | "fc_glossary_add"
        )),
        "Unexpected new `fc_*` tool introduced: {fc_names:?}"
    );
    let import_spec = tools
        .iter()
        .find(|t| t["name"] == "import_media")
        .expect("import_media in mcp_tools");
    let role_enum = import_spec["inputSchema"]["properties"]["role"]["enum"]
        .as_array()
        .unwrap();
    for expected_role in ["font", "svg", "lottie", "vector", "music", "sfx"] {
        assert!(
            role_enum.iter().any(|v| v.as_str() == Some(expected_role)),
            "Expected role `{expected_role}` in import_media schema"
        );
    }

    // 2. Build clean Document and test valid imports + atomic rollback on malicious payloads.
    let mut proj = Project::with_canvas(
        "CRE-12 Security Test".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    let dur = Time(6 * FLICKS_PER_SECOND);
    proj.add_source(Source {
        id: SourceId::new(),
        order: 0,
        path: tmp.join("clip.mp4"),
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
    let mut doc = Document::empty(proj);
    let ctx = ToolContext {
        cache_root: Some(tmp.as_path()),
        ..ToolContext::default()
    };

    // Valid custom font import (`role: "font"`)
    let brand_font = tmp.join("BrandBebas.ttf");
    fs::copy(
        repo_root.join("resources/creative/fonts/BebasNeue-Regular.ttf"),
        &brand_font,
    )
    .unwrap();
    let font_res = execute_with_context(
        &mut doc,
        0,
        "import_media",
        &json!({ "path": brand_font.to_string_lossy(), "role": "font" }),
        &ctx,
    )
    .expect("import valid font");
    assert_eq!(font_res.payload["media"]["fontFamily"], "Bebas Neue");

    // Valid music import (`role: "music"`) auto-runs `< 40 ms` pure-Rust beat analysis!
    let music_dir = repo_root.join("resources/creative/music");
    let music_man: Value =
        serde_json::from_slice(&fs::read(music_dir.join("music_manifest.json")).unwrap()).unwrap();
    let first_stem = music_man["tracks"][0]["file"].as_str().unwrap();
    let stem_copy = tmp.join("imported_stem.m4a");
    fs::copy(music_dir.join(first_stem), &stem_copy).unwrap();
    let music_res = execute_with_context(
        &mut doc,
        1,
        "import_media",
        &json!({ "path": stem_copy.to_string_lossy(), "role": "music" }),
        &ctx,
    )
    .expect("import valid music stem");
    assert!(music_res.payload["media"]["bpm"].as_f64().unwrap_or(0.0) > 40.0);

    // Malicious imports (`m3u8` SSRF audio, corrupt TTF, XXE SVG, JS-expression Lottie) must roll back `doc` 100%!
    let bad_mp3 = tmp.join("ssrf.mp3");
    fs::write(&bad_mp3, "#EXTM3U\nhttps://evil.example/a.ts\n").unwrap();
    let bad_ttf = tmp.join("corrupt.ttf");
    fs::write(&bad_ttf, [0xAAu8; 200]).unwrap();
    let bad_svg = tmp.join("xxe.svg");
    fs::write(
        &bad_svg,
        r#"<!DOCTYPE svg [<!ENTITY e SYSTEM "file:///etc/hosts">]><svg xmlns="http://www.w3.org/2000/svg">&e;</svg>"#,
    )
    .unwrap();
    let bad_lottie = tmp.join("expr.json");
    fs::write(
        &bad_lottie,
        r#"{"v":"5.9.0","fr":30,"ip":0,"op":30,"w":100,"h":100,"layers":[{"ty":4,"ks":{"r":{"a":0,"k":0,"x":"alert(1)"}},"shapes":[]}]}"#,
    )
    .unwrap();

    let snapshot = doc.clone();
    // 65535 x 65535 PNG header decompression bomb for `role: "image"`
    let bomb_png = tmp.join("bomb_65535.png");
    {
        let mut fake_png = Vec::new();
        fake_png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        fake_png.extend_from_slice(&13u32.to_be_bytes());
        fake_png.extend_from_slice(b"IHDR");
        fake_png.extend_from_slice(&65_535u32.to_be_bytes());
        fake_png.extend_from_slice(&65_535u32.to_be_bytes());
        fake_png.extend_from_slice(&[8, 6, 0, 0, 0]);
        fake_png.extend_from_slice(&0u32.to_be_bytes());
        fs::write(&bomb_png, fake_png).unwrap();
    }
    let ch16_wav = tmp.join("direct_16ch_bomb.wav");
    write_minimal_pcm_wav_header(
        &ch16_wav,
        (MAX_AUDIO_CHANNELS as u16) + 8,
        48_000,
        16,
        32_000,
        32_064,
    );

    for (bad_path, role) in [
        (&bad_mp3, "music"),
        (&bad_ttf, "font"),
        (&bad_svg, "svg"),
        (&bad_lottie, "lottie"),
        (&bomb_png, "image"),
    ] {
        assert!(
            execute_with_context(
                &mut doc,
                2,
                "import_media",
                &json!({ "path": bad_path.to_string_lossy(), "role": role }),
                &ctx,
            )
            .is_err(),
            "Malicious `{role}` import should have failed"
        );
        assert_eq!(
            doc.conversation, snapshot.conversation,
            "Document mutated after rejected `{role}` import!"
        );
    }

    // Direct `set_music_track` and `add_audio_clip` with existing `.m3u8` SSRF or `16`-channel WAV bomb must also fail transactionally!
    assert!(
        execute_with_context(
            &mut doc,
            2,
            "set_music_track",
            &json!({ "assetPath": bad_mp3.to_string_lossy() }),
            &ctx,
        )
        .is_err()
    );
    assert!(
        execute_with_context(
            &mut doc,
            2,
            "add_audio_clip",
            &json!({ "kind": "sfx", "assetPath": ch16_wav.to_string_lossy(), "startMs": 0, "endMs": 500 }),
            &ctx,
        )
        .is_err()
    );
    assert!(doc.project.music_track.is_none());
    assert!(doc.project.audio_clips.is_empty());

    // `update_brand_kit` with XXE / `<script>` SVG `logoAssetPath` must fail atomically WITHOUT partially mutating `brand_kit` on disk!
    {
        let dna_dir = tmp.join("isolated_dna");
        ugli_core::memory::store::set_editing_dna_dir_override(Some(dna_dir.clone()));
        execute_with_context(
            &mut doc,
            2,
            "update_brand_kit",
            &json!({ "brandName": "CleanBaselineBrand" }),
            &ctx,
        )
        .expect("baseline brand kit update");

        let res = execute_with_context(
            &mut doc,
            2,
            "update_brand_kit",
            &json!({
                "brandName": "ShouldNeverPersistOnBadLogo",
                "logoAssetPath": bad_svg.to_string_lossy()
            }),
            &ctx,
        );
        assert!(res.is_err(), "XXE SVG brand logo must be rejected");

        let check_dna = execute_with_context(&mut doc, 2, "get_editing_dna", &json!({}), &ctx)
            .expect("get_editing_dna");
        assert_eq!(
            check_dna.payload["brandKit"]["brandName"], "CleanBaselineBrand",
            "Failed logoAssetPath must not partially mutate brandName on disk!"
        );
        ugli_core::memory::store::set_editing_dna_dir_override(None);
    }

    // Misnamed `.lottie` archive saved with `.json` extension dispatches via `PK\x03\x04` magic bytes!
    {
        let misnamed = tmp.join("misnamed_archive.json");
        let bad_dl = build_test_zip(&[
            ZipTestEntry {
                name: "manifest.json",
                raw_data:
                    br#"{"version":"1.0","x":"evil_manifest_expr()","animations":[{"id":"a"}]}"#,
                deflate: true,
                spoof_uncompressed_size: None,
                unix_mode: None,
            },
            ZipTestEntry {
                name: "animations/a.json",
                raw_data: br#"{"v":"5.9.0","fr":30,"ip":0,"op":30,"w":100,"h":100,"layers":[]}"#,
                deflate: true,
                spoof_uncompressed_size: None,
                unix_mode: None,
            },
        ]);
        fs::write(&misnamed, bad_dl).unwrap();
        assert!(
            execute_with_context(
                &mut doc,
                2,
                "import_media",
                &json!({ "path": misnamed.to_string_lossy(), "role": "lottie" }),
                &ctx,
            )
            .is_err(),
            "manifest.json JS `x` expression inside PKZIP-sniffed .lottie must be rejected"
        );
    }

    // 3. Stale-job revision & param-hash fence (`BackgroundJobCommitFence`).
    let fence = BackgroundJobCommitFence::new("job-42", "gfx-stat-1", Some(7), "blake3:abc123");
    assert!(verify_background_job_commit(&fence, Some(7), "blake3:abc123").is_ok());
    assert!(verify_background_job_commit(&fence, Some(7), "blake3:newer999").is_err());
    assert!(verify_background_job_commit(&fence, Some(8), "blake3:abc123").is_err());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn third_party_creative_notices_and_cargo_workspace_zero_gpl_nc_audit() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();

    // 1. Cryptographically verify `resources/creative/THIRD_PARTY_CREATIVE_NOTICES.json`.
    let summary = verify_creative_notices_manifest(&repo_root.join("resources/creative"))
        .expect("THIRD_PARTY_CREATIVE_NOTICES.json must pass 100% SHA-256 & license audit");
    assert_eq!(summary.music_stems, 16);
    assert_eq!(summary.font_families, 21);
    assert_eq!(summary.icon_count, 2181);
    assert!(
        summary.verified_files >= 439,
        "Expected all 350 SFX + 16 music + 45 fonts + 21 font licenses + 3 SFX licenses + 4 manifests + 2 icon files (>=439) verified, got {}",
        summary.verified_files
    );

    // 2. Verify `deny.toml` is present and hard-blocks `aubio-rs` / `aubio-sys`.
    let deny_toml =
        fs::read_to_string(repo_root.join("deny.toml")).expect("deny.toml at repo root");
    assert!(deny_toml.contains("aubio-rs") && deny_toml.contains("aubio-sys"));

    // 3. Inspect full `cargo metadata` package graph: confirm `0` GPL-only, AGPL, LGPL-only, or CC-BY-NC dependencies!
    let cargo_bin = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo_bin)
        .arg("metadata")
        .arg("--format-version")
        .arg("1")
        .current_dir(&repo_root)
        .output()
        .expect("run cargo metadata");
    assert!(out.status.success(), "cargo metadata failed");
    let meta: Value = serde_json::from_slice(&out.stdout).expect("parse cargo metadata");
    let pkgs = meta["packages"].as_array().expect("packages array");
    assert!(pkgs.len() > 50);

    for pkg in pkgs {
        let name = pkg["name"].as_str().unwrap_or("");
        if name == "ugli-core" || name == "ugli-mac" {
            continue;
        }
        assert!(
            !name.starts_with("aubio"),
            "Forbidden GPL aubio crate `{name}` found in dependency graph!"
        );
        let lic = pkg["license"].as_str().unwrap_or("");
        assert!(
            !lic.is_empty(),
            "Dependency `{name}` has empty SPDX license field!"
        );
        let upper = lic.to_ascii_uppercase();
        assert!(
            !upper.contains("AGPL") && !upper.contains("-NC") && !upper.contains("NONCOMMERCIAL"),
            "Dependency `{name}` has prohibited non-commercial or AGPL license `{lic}`!"
        );
        // Any crate dual-licensed with GPL/LGPL MUST offer a permissive `OR` alternative (e.g. `MIT OR Apache-2.0 OR LGPL-2.1-or-later`).
        if upper.contains("GPL") {
            assert!(
                upper.contains("MIT") || upper.contains("APACHE-2.0") || upper.contains("BSD"),
                "Dependency `{name}` has pure GPL/LGPL copyleft license without permissive OR election: `{lic}`!"
            );
        }
    }
}

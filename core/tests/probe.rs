use chrono::Utc;
use serde_json::{Value, json};
use ugli_core::{
    media::probe::{ProbeError, parse_metadata},
    time::FLICKS_PER_SECOND,
};

fn metadata() -> Value {
    json!({"streams":[{"codec_type":"video","codec_name":"h264","width":1920,"height":1080,
        "r_frame_rate":"30000/1001","avg_frame_rate":"30000/1001","time_base":"1/30000","duration_ts":300300,
        "tags":{"creation_time":"2026-10-27T12:00:00Z"}}, {"codec_type":"audio","codec_name":"aac"}],
        "format":{"duration":"10.010000"}})
}
fn parse(value: &Value) -> Result<ugli_core::media::probe::ProbedMedia, ProbeError> {
    parse_metadata(
        &serde_json::to_vec(value).unwrap(),
        std::env::temp_dir().join("clip.mp4"),
        2,
        123,
        Utc::now(),
    )
}

#[test]
fn ntsc_duration_and_frame_rate_remain_exact() {
    let media = parse(&metadata()).unwrap();
    assert_eq!(media.source.frame_rate.numerator(), 30000);
    assert_eq!(media.source.frame_rate.denominator(), 1001);
    assert_eq!(
        media.source.duration.0,
        10 * FLICKS_PER_SECOND + FLICKS_PER_SECOND / 100
    );
    assert_eq!(media.source.width, 1920);
    assert_eq!(media.source.height, 1080);
    assert_eq!(media.source.order, 2);
    assert!(media.source.has_audio);
    assert_eq!(media.video_codec, "h264");
    assert_eq!(media.audio_codec.as_deref(), Some("aac"));
    assert_eq!(
        media.source.creation_time.unwrap().to_rfc3339(),
        "2026-10-27T12:00:00+00:00"
    );
    assert_eq!(media.source.file_fingerprint.size_bytes, 123);
    assert_eq!(
        media.source.file_fingerprint.duration,
        media.source.duration
    );
}

#[test]
fn optional_tags_audio_and_cover_art_are_handled_without_guessing() {
    let mut value = metadata();
    value["streams"].as_array_mut().unwrap().pop();
    value["streams"][0]["tags"] = json!({});
    value["streams"].as_array_mut().unwrap().insert(
        0,
        json!({"codec_type":"video","disposition":{"attached_pic":1}}),
    );
    let media = parse(&value).unwrap();
    assert!(!media.source.has_audio);
    assert_eq!(media.source.creation_time, None);
    assert_eq!(media.video_codec, "h264");
    value["streams"].as_array_mut().unwrap().pop();
    assert_eq!(parse(&value).unwrap_err(), ProbeError::NoVideo);
}

#[test]
fn decimal_fallback_is_checked_and_exact_to_one_flick() {
    let mut value = metadata();
    value["streams"][0]["duration_ts"] = Value::Null;
    value["format"]["duration"] = json!("10000000.125");
    assert_eq!(
        parse(&value).unwrap().source.duration.0,
        10_000_000 * FLICKS_PER_SECOND + FLICKS_PER_SECOND / 8
    );
    for duration in [
        "-1",
        "NaN",
        "inf",
        "0",
        "1e999",
        "999999999999999999999999999999999999999999999",
    ] {
        value["format"]["duration"] = json!(duration);
        assert_eq!(parse(&value).unwrap_err(), ProbeError::InvalidMetadata);
    }
}

#[test]
fn paused_camera_keeps_its_duration_when_the_reported_cadence_is_irregular() {
    let mut value = metadata();
    value["streams"][0]["r_frame_rate"] = json!("359/12");
    value["streams"][0]["avg_frame_rate"] = json!("4050/139");
    let source = parse(&value).unwrap().source;
    assert_eq!(source.frame_rate.numerator(), 30);
    assert_eq!(source.frame_rate.denominator(), 1);
    assert!(source.variable_frame_rate);
    assert_eq!(source.duration, parse(&metadata()).unwrap().source.duration);

    value["streams"][0]["avg_frame_rate"] = json!("718/24");
    assert_eq!(parse(&value).unwrap_err(), ProbeError::UnsupportedFrameRate);
}

#[test]
fn malformed_dimensions_rates_and_json_are_rejected() {
    let mut value = metadata();
    value["streams"][0]["width"] = json!(0);
    assert_eq!(parse(&value).unwrap_err(), ProbeError::InvalidMetadata);
    let mut value = metadata();
    value["streams"][0]["r_frame_rate"] = json!("0/0");
    value["streams"][0]["avg_frame_rate"] = json!("0/0");
    assert_eq!(parse(&value).unwrap_err(), ProbeError::UnsupportedFrameRate);
    assert_eq!(
        parse_metadata(
            b"not json",
            std::env::temp_dir().join("a.mp4"),
            0,
            1,
            Utc::now()
        )
        .unwrap_err(),
        ProbeError::InvalidMetadata
    );
}

#[test]
fn equivalent_rational_rates_and_container_creation_time_are_preserved() {
    let mut value = metadata();
    value["streams"][0]["tags"] = json!({});
    value["format"]["tags"] = json!({"creation_time":"2026-10-27T08:00:00-04:00"});
    value["streams"][0]["r_frame_rate"] = json!("60000/2002");
    assert_eq!(
        parse(&value).unwrap().source.frame_rate.frame_duration().0,
        FLICKS_PER_SECOND * 1001 / 30000
    );
    assert_eq!(
        parse(&value)
            .unwrap()
            .source
            .creation_time
            .unwrap()
            .to_rfc3339(),
        "2026-10-27T12:00:00+00:00"
    );
}

#[test]
fn export_metadata_retains_audio_channels_and_container_timecode_without_assumptions() {
    let mut value = metadata();
    value["streams"][1]["channels"] = json!(2);
    value["streams"][1]["sample_rate"] = json!("48000");
    value["streams"].as_array_mut().unwrap().push(
        json!({"codec_type":"data", "codec_tag_string":"tmcd", "tags":{"timecode":"01:00:00;00"}}),
    );
    let media = parse(&value).unwrap();
    assert_eq!(media.timecode.as_deref(), Some("01:00:00;00"));
    assert_eq!(media.audio_channels, Some(2));
    assert_eq!(media.audio_sample_rate, Some(48000));
    assert_eq!(media.audio_tracks, 1);
    let media = parse(&metadata()).unwrap();
    assert_eq!(media.timecode, None);
    assert_eq!(media.audio_channels, None);
    assert_eq!(media.audio_sample_rate, None);
}

#[test]
fn screen_recording_with_trailing_audio_past_last_video_packet_retains_full_duration() {
    let mut value = metadata();
    value["streams"][0]["duration_ts"] = Value::Null;
    value["streams"][0]["duration"] = json!("541.696667");
    value["streams"][1]["duration"] = json!("720.512000");
    value["format"]["duration"] = json!("720.576896");
    let media = parse(&value).unwrap();
    assert!(media.source.duration.0 > 720 * FLICKS_PER_SECOND);
}

#[test]
fn delayed_audio_extends_duration_while_single_packet_aac_overhang_keeps_ntsc_frame_grid() {
    let mut delayed = metadata();
    delayed["format"]["start_time"] = json!("2.000");
    delayed["streams"][1]["start_time"] = json!("2.125");
    delayed["streams"][1]["duration"] = json!("14.000");
    assert_eq!(
        parse(&delayed).unwrap().source.duration.0,
        14 * FLICKS_PER_SECOND + FLICKS_PER_SECOND / 8
    );

    // 29.97fps NTSC clip (300 frames = 10.01s) with 15ms AAC priming overhang (< 2 frames):
    // must preserve exact NTSC rational video duration rather than drifting off frame grid.
    let mut ntsc = metadata();
    ntsc["streams"][0]["r_frame_rate"] = json!("30000/1001");
    ntsc["streams"][0]["avg_frame_rate"] = json!("30000/1001");
    ntsc["streams"][0]["time_base"] = json!("1/30000");
    ntsc["streams"][0]["duration_ts"] = json!(300_300);
    ntsc["streams"][0]["duration"] = json!("10.010000");
    ntsc["streams"][1]["duration"] = json!("10.025000");
    ntsc["format"]["duration"] = json!("10.025000");
    let expected_ntsc = 10 * FLICKS_PER_SECOND + FLICKS_PER_SECOND / 100;
    assert_eq!(parse(&ntsc).unwrap().source.duration.0, expected_ntsc);
}

#[test]
fn probe_extracts_display_geometry_for_rotated_mirrored_sar_odd_clean_aperture_and_hdr() {
    // 1. Upright portrait MP4 (360x640, no rotation)
    let mut upright = metadata();
    upright["streams"][0]["width"] = json!(360);
    upright["streams"][0]["height"] = json!(640);
    let m = parse(&upright).unwrap();
    assert_eq!((m.source.width, m.source.height), (360, 640));
    assert_eq!(
        (m.source.display_width, m.source.display_height),
        (360, 640)
    );
    assert_eq!(m.source.rotation_degrees, 0);
    assert!(!m.source.mirrored);
    assert_eq!(m.source.orientation_warning, None);

    // 2. MOV with -90° Display Matrix rotation (standard iPhone portrait 1920x1080 -> 1080x1920)
    let mut rot_neg90 = metadata();
    rot_neg90["streams"][0]["width"] = json!(1920);
    rot_neg90["streams"][0]["height"] = json!(1080);
    rot_neg90["streams"][0]["side_data_list"] = json!([{
        "side_data_type": "Display Matrix",
        "displaymatrix": "\n00000000:            0       65536           0\n00000001:       -65536           0           0\n00000002:            0           0  1073741824\n",
        "rotation": -90
    }]);
    let m = parse(&rot_neg90).unwrap();
    assert_eq!((m.source.width, m.source.height), (1920, 1080));
    assert_eq!(
        (m.source.display_width, m.source.display_height),
        (1080, 1920)
    );
    assert_eq!(m.source.rotation_degrees, 90);
    assert!(!m.source.mirrored);

    // 3. MOV with +90° rotation + horizontal flip (mirrored)
    let mut rot_pos90_flip = metadata();
    rot_pos90_flip["streams"][0]["width"] = json!(640);
    rot_pos90_flip["streams"][0]["height"] = json!(360);
    rot_pos90_flip["streams"][0]["side_data_list"] = json!([{
        "side_data_type": "Display Matrix",
        "displaymatrix": "\n00000000:            0      -65536           0\n00000001:       -65536           0           0\n00000002:            0           0  1073741824\n",
        "rotation": 90
    }]);
    let m = parse(&rot_pos90_flip).unwrap();
    assert_eq!(
        (m.source.display_width, m.source.display_height),
        (360, 640)
    );
    assert_eq!(m.source.rotation_degrees, 270);
    assert!(m.source.mirrored);

    // 4. 180° rotation keeps width/height unswapped
    let mut rot180 = metadata();
    rot180["streams"][0]["width"] = json!(640);
    rot180["streams"][0]["height"] = json!(360);
    rot180["streams"][0]["side_data_list"] = json!([{
        "side_data_type": "Display Matrix",
        "rotation": 180
    }]);
    let m = parse(&rot180).unwrap();
    assert_eq!(
        (m.source.display_width, m.source.display_height),
        (640, 360)
    );
    assert_eq!(m.source.rotation_degrees, 180);

    // 5. Invalid non-orthogonal rotation keeps source intact and surfaces orientation warning
    let mut bad_rot = metadata();
    bad_rot["streams"][0]["width"] = json!(640);
    bad_rot["streams"][0]["height"] = json!(360);
    bad_rot["streams"][0]["side_data_list"] = json!([{
        "side_data_type": "Display Matrix",
        "rotation": 37.5
    }]);
    let m = parse(&bad_rot).unwrap();
    assert_eq!(
        (m.source.display_width, m.source.display_height),
        (640, 360)
    );
    assert_eq!(m.source.rotation_degrees, 0);
    assert!(m.source.orientation_warning.is_some());

    // 6. Odd dimensions + non-square pixels (SAR 4:3) + Clean Aperture + HDR PQ
    let mut sar_hdr = metadata();
    sar_hdr["streams"][0]["width"] = json!(721);
    sar_hdr["streams"][0]["height"] = json!(481);
    sar_hdr["streams"][0]["sample_aspect_ratio"] = json!("4:3");
    sar_hdr["streams"][0]["color_transfer"] = json!("smpte2084");
    sar_hdr["streams"][0]["side_data_list"] = json!([{
        "side_data_type": "Clean Aperture",
        "width": 705,
        "height": 481
    }]);
    let m = parse(&sar_hdr).unwrap();
    assert_eq!(
        (m.source.pixel_aspect_num, m.source.pixel_aspect_den),
        (4, 3)
    );
    assert_eq!(
        (m.source.display_width, m.source.display_height),
        (940, 481)
    );
    assert!(m.source.is_hdr);
}

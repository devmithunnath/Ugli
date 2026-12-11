mod common;
use common::*;
use ugli_core::{
    cutlist::CutList,
    export::{ExportError, fcpxml, timecode},
    media::probe::ProbedMedia,
    model::{
        cut::{CutReason, CutStatus},
        source::Source,
    },
    time::{FLICKS_PER_SECOND as S, FrameRate, Time},
};
fn metadata(sources: &[Source]) -> Vec<ProbedMedia> {
    sources
        .iter()
        .map(|s| ProbedMedia {
            source: s.clone(),
            video_codec: "prores".into(),
            audio_codec: Some("pcm_s16le".into()),
            average_frame_rate: None,
            timecode: None,
            audio_channels: Some(2),
            audio_sample_rate: Some(48000),
            audio_tracks: 1,
        })
        .collect()
}

#[test]
fn ntsc_mixed_source_timeline_is_continuous_and_snapshot_matches() {
    let mut sources = [source(0, S * 10), source(1, S * 8)];
    sources[0].frame_rate = FrameRate::new(24000, 1001).unwrap();
    sources[1].frame_rate = FrameRate::new(30000, 1001).unwrap();
    let media = std::path::Path::new(if cfg!(windows) {
        "C:/Volumes/Media"
    } else {
        "/Volumes/Media"
    });
    sources[0].path = media.join("A & B #1.mov");
    sources[1].path = media.join("മലയാളം.mov");
    let mut data = metadata(&sources);
    data[1].timecode = Some("01:00:00;00".into());
    let mut cuts = CutList::new(&sources).unwrap();
    for (start, end, reason) in [
        (0, 1, CutReason::Filler),
        (2, 3, CutReason::Pause),
        (3, 4, CutReason::Retake),
        (9, 10, CutReason::Repeated),
    ] {
        cuts.add(cut(&sources[0], start * S, end * S, reason))
            .unwrap();
    }
    for id in cuts.all().map(|c| c.id).collect::<Vec<_>>() {
        cuts.set_status(id, CutStatus::Approved).unwrap();
    }
    let restore = cut(&sources[1], 2 * S, 3 * S, CutReason::OffTopic);
    let id = restore.id;
    cuts.add(restore).unwrap();
    cuts.set_status(id, CutStatus::Undone).unwrap();
    let result = fcpxml::render("A & B <\"rough\">\n", &sources, &cuts, &data).unwrap();
    assert_eq!(result.duration, Time(14 * S));
    assert_eq!(result.clip_count, 3);
    let expected =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/mixed-rate.fcpxml");
    let snapshot = if cfg!(windows) {
        assert!(
            result
                .xml
                .contains("file:///C:/Volumes/Media/A%20%26%20B%20%231.mov")
        );
        result
            .xml
            .replace("file:///C:/Volumes/Media/", "file:///Volumes/Media/")
    } else {
        result.xml.clone()
    };
    if std::env::var_os("UPDATE_EXPORT_SNAPSHOTS").is_some() {
        std::fs::write(&expected, &snapshot).unwrap();
    }
    assert_eq!(snapshot, std::fs::read_to_string(expected).unwrap());
    assert!(result.xml.contains("frameDuration=\"1001/24000s\""));
    assert!(result.xml.contains("frameDuration=\"1001/30000s\""));
    assert!(
        result
            .xml
            .contains("offset=\"6s\" start=\"8999991/2500s\" duration=\"8s\"")
    );
    assert!(
        result
            .xml
            .contains("removed: pause (1.000s); removed: retake (1.000s)")
    );
    assert!(!result.xml.contains("off-topic"));
}

#[test]
fn whole_source_removal_and_trailing_cuts_keep_all_reasons() {
    let sources = [source(0, 4 * S), source(1, 4 * S)];
    let mut cuts = CutList::new(&sources).unwrap();
    cuts.add(cut(&sources[0], 0, 4 * S, CutReason::Retake))
        .unwrap();
    cuts.add(cut(&sources[1], 0, S, CutReason::Filler)).unwrap();
    cuts.add(cut(&sources[1], 3 * S, 4 * S, CutReason::Pause))
        .unwrap();
    for id in cuts.all().map(|c| c.id).collect::<Vec<_>>() {
        cuts.set_status(id, CutStatus::Approved).unwrap();
    }
    let result = fcpxml::render("Project", &sources, &cuts, &metadata(&sources)).unwrap();
    assert_eq!(result.duration, Time(2 * S));
    assert_eq!(result.clip_count, 1);
    assert!(
        result
            .xml
            .contains("removed: retake (4.000s); removed: filler (1.000s)")
    );
    assert!(
        result.xml.contains(
            "<marker start=\"89/30s\" duration=\"1/30s\" value=\"removed: pause (1.000s)\""
        )
    );
    cuts.add(cut(&sources[1], S, 3 * S, CutReason::Pause))
        .unwrap();
    for id in cuts.all().map(|c| c.id).collect::<Vec<_>>() {
        cuts.set_status(id, CutStatus::Approved).unwrap();
    }
    assert!(matches!(
        fcpxml::render("Project", &sources, &cuts, &metadata(&sources)),
        Err(ExportError::NoKeptFootage)
    ));
}

#[test]
fn timecode_handles_ntsc_and_drop_frame_without_float_rounding() {
    let fps = FrameRate::new(30000, 1001).unwrap();
    assert_eq!(timecode::parse(None, fps).unwrap(), Time::ZERO);
    assert_eq!(
        timecode::parse(Some("01:00:00;00"), fps).unwrap(),
        Time(107892 * fps.frame_duration().0)
    );
    assert_eq!(
        timecode::parse(Some("01:00:00:00"), fps).unwrap(),
        Time(108000 * fps.frame_duration().0)
    );
    assert_eq!(
        timecode::parse(Some("00:01:00;02"), fps).unwrap(),
        Time(1800 * fps.frame_duration().0)
    );
    for bad in [
        "garbage",
        "00:01:00;00",
        "24:00:00:00",
        "00:61:00:00",
        "00:00:00:30",
        "00:00:é:00",
    ] {
        assert_eq!(
            timecode::parse(Some(bad), fps),
            Err(ExportError::InvalidMetadata)
        );
    }
    let fps60 = FrameRate::new(60000, 1001).unwrap();
    assert_eq!(
        timecode::parse(Some("00:01:00;04"), fps60).unwrap(),
        Time(3600 * fps60.frame_duration().0)
    );
    assert_eq!(
        timecode::parse(Some("01:00:00;00"), FrameRate::new(24, 1).unwrap()),
        Err(ExportError::InvalidMetadata)
    );
    assert_eq!(fcpxml::rational(Time::ZERO), "0s");
    assert_eq!(
        fcpxml::rational(Time(i64::MAX)),
        "188232082384791343/14400000s"
    );
}

#[test]
fn export_rejects_missing_metadata_and_unrepresentable_source_end() {
    let mut source = source(0, i64::MAX);
    let mut data = metadata(&[source.clone()]);
    data[0].timecode = Some("01:00:00:00".into());
    let cuts = CutList::new(&[source.clone()]).unwrap();
    assert!(matches!(
        fcpxml::render("Name", &[source.clone()], &cuts, &data),
        Err(ExportError::InvalidMetadata)
    ));
    source.duration = Time(S);
    source.file_fingerprint.duration = source.duration;
    assert!(matches!(
        fcpxml::render("Name", &[source], &cuts, &[]),
        Err(ExportError::InvalidMetadata)
    ));
}

#[test]
fn pending_and_kept_do_not_remove_or_mark_exported_media() {
    let sources = [source(0, 10 * S)];
    let mut cuts = CutList::new(&sources).unwrap();
    let proposal = cut(&sources[0], S, 4 * S, CutReason::Retake);
    let id = proposal.id;
    cuts.add(proposal).unwrap();
    for status in [CutStatus::Proposed, CutStatus::Undone] {
        cuts.set_status(id, status).unwrap();
        let output = fcpxml::render("Review", &sources, &cuts, &metadata(&sources)).unwrap();
        assert_eq!(output.duration, Time(10 * S));
        assert!(!output.xml.contains("removed: retake"));
    }
    cuts.set_status(id, CutStatus::Approved).unwrap();
    cuts.set_range(id, range(2 * S, 3 * S)).unwrap();
    let output = fcpxml::render("Review", &sources, &cuts, &metadata(&sources)).unwrap();
    assert_eq!(output.duration, Time(9 * S));
    assert!(output.xml.contains("removed: retake (1.000s)"));
}

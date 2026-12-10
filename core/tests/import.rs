#![cfg(unix)]
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use ugli_core::{
    engine::{Engine, EngineError, EngineSnapshot},
    events::{EngineEvent, EngineEventBatch, EngineListener},
};

struct Listener(Mutex<mpsc::Sender<EngineEventBatch>>);
impl EngineListener for Listener {
    fn on_event(&self, batch: EngineEventBatch) {
        let _ = self.0.lock().unwrap().send(batch);
    }
}
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("ugli-import-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/ffmpeg"), "#!/bin/sh\nexit 0\n").unwrap();
        // The real subprocess path is exercised, with deterministic metadata.
        fs::write(dir.join("bin/ffprobe"), r##"#!/bin/sh
for arg do file="$arg"; done
case "$file" in
  *corrupt.mov) exit 1 ;;
  *slow.mov) sleep 0.3 ;;
esac
audio=',{"codec_type":"audio","codec_name":"aac"}'
case "$file" in *silent.mov) audio='' ;; esac
printf '{"streams":[{"codec_type":"video","codec_name":"h264","width":1920,"height":1080,"r_frame_rate":"30000/1001","duration_ts":300300,"time_base":"1/30000"}%s]}' "$audio"
"##).unwrap();
        for tool in ["ffmpeg", "ffprobe"] {
            fs::set_permissions(
                dir.join("bin").join(tool),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        Self(dir)
    }
    fn file(&self, name: &str) -> String {
        let path = self.0.join(name);
        fs::write(&path, "fixture").unwrap();
        path.to_str().unwrap().into()
    }
    fn engine(&self) -> (Arc<Engine>, mpsc::Receiver<EngineEventBatch>) {
        let (sender, receiver) = mpsc::channel();
        (
            Engine::new(
                self.0.to_str().unwrap().into(),
                Arc::new(Listener(Mutex::new(sender))),
            ),
            receiver,
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn finished(
    engine: &Engine,
    receiver: &mpsc::Receiver<EngineEventBatch>,
    id: &str,
) -> EngineSnapshot {
    loop {
        let event = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        if event
            .events
            .iter()
            .any(|e| matches!(e, EngineEvent::ImportFinished { report } if report.id == id))
        {
            return engine.snapshot().unwrap();
        }
    }
}

#[test]
fn mixed_batch_reports_safe_errors_and_commits_valid_sources_once() {
    let fixture = Fixture::new();
    let (engine, events) = fixture.engine();
    let good = fixture.file("valid.mov");
    let id = engine
        .add_sources(vec![
            good.clone(),
            fixture.file("silent.mov"),
            fixture.file("corrupt.mov"),
            fixture.file("notes.txt"),
        ])
        .unwrap();
    let snapshot = finished(&engine, &events, &id);
    assert_eq!(snapshot.sources.len(), 1);
    assert_eq!(
        snapshot.sources[0].path,
        fs::canonicalize(&good).unwrap().to_str().unwrap()
    );
    assert_eq!(snapshot.revision, 1);
    assert_eq!(snapshot.sequence, 2);
    assert!(snapshot.pending_imports.is_empty());
    let report = &snapshot.recent_imports[0];
    assert_eq!(report.added, 1);
    assert_eq!(report.issues.len(), 3);
    assert_eq!(
        report.issues[0].message,
        "This video has no audio track, so it can't be transcribed."
    );
    assert_eq!(report.issues[1].message, "This file couldn't be read.");
    assert!(
        report
            .issues
            .iter()
            .all(|issue| !issue.filename.contains('/')
                && !issue.message.contains(fixture.0.to_str().unwrap()))
    );
    assert_eq!(fs::read(good).unwrap(), b"fixture");
}

#[test]
fn overlapping_imports_deduplicate_canonical_paths_without_losing_order_or_ids() {
    let fixture = Fixture::new();
    let (engine, events) = fixture.engine();
    let first = fixture.file("first.mov");
    let alias = fixture.0.join("alias.mov");
    symlink(&first, &alias).unwrap();
    let id = engine
        .add_sources(vec![first.clone(), alias.to_str().unwrap().into()])
        .unwrap();
    let added = engine
        .add_sources(vec![first, fixture.file("second.mov")])
        .unwrap();
    let initial = finished(&engine, &events, &id);
    let final_state = finished(&engine, &events, &added);
    assert_eq!(final_state.sources.len(), 2);
    assert_eq!(final_state.sources[0].id, initial.sources[0].id);
    assert_eq!(
        final_state
            .sources
            .iter()
            .map(|s| s.order)
            .collect::<Vec<_>>(),
        vec![0, 1]
    );
    for report in &final_state.recent_imports {
        assert_eq!(
            report.issues[0].existing_source_id.as_deref(),
            Some(final_state.sources[0].id.as_str())
        );
    }
}

#[test]
fn snapshots_and_notifications_remain_available_while_media_worker_is_busy() {
    let fixture = Fixture::new();
    let (engine, events) = fixture.engine();
    let id = engine.add_sources(vec![fixture.file("slow.mov")]).unwrap();
    let start = Instant::now();
    let snapshot = engine.snapshot().unwrap();
    assert!(start.elapsed() < Duration::from_millis(250));
    assert_eq!(snapshot.pending_imports[0].id, id);
    assert!(snapshot.sources.is_empty());
    assert_eq!(finished(&engine, &events, &id).sources.len(), 1);
    assert_eq!(
        engine.add_sources(vec!["https://example.com/video.mov".into()]),
        Err(EngineError::InvalidImport)
    );
    assert_eq!(engine.add_sources(vec![]), Err(EngineError::InvalidImport));
}

#[test]
fn saved_project_restores_identity_sources_and_read_only_enforcement() {
    let fixture = Fixture::new();
    let (engine, events) = fixture.engine();
    let id = engine.add_sources(vec![fixture.file("saved.mov")]).unwrap();
    let before = finished(&engine, &events, &id);
    let package = fixture.0.join("Saved.roughcut");
    assert_eq!(
        engine
            .save_project(package.to_string_lossy().into())
            .unwrap(),
        before.revision
    );
    let (sender, _receiver) = mpsc::channel();
    let reopened = Engine::open_project(
        fixture.0.to_string_lossy().into(),
        package.to_string_lossy().into(),
        Arc::new(Listener(Mutex::new(sender))),
    )
    .unwrap();
    let after = reopened.snapshot().unwrap();
    assert_eq!(before.identity.project_id, after.identity.project_id);
    assert_ne!(before.identity.session_id, after.identity.session_id);
    assert_eq!(before.sources, after.sources);
    assert_eq!(before.cuts, after.cuts);
    assert!(!after.history.can_undo);
    let mut pointer: serde_json::Value =
        serde_json::from_slice(&fs::read(package.join("CURRENT")).unwrap()).unwrap();
    pointer["format_version"] = serde_json::json!(999);
    fs::write(
        package.join("CURRENT"),
        serde_json::to_vec(&pointer).unwrap(),
    )
    .unwrap();
    let (sender, _receiver) = mpsc::channel();
    let future = Engine::open_project(
        fixture.0.to_string_lossy().into(),
        package.to_string_lossy().into(),
        Arc::new(Listener(Mutex::new(sender))),
    )
    .unwrap();
    assert!(future.project_access().read_only);
    assert_eq!(
        future.add_sources(vec![fixture.file("other.mov")]),
        Err(EngineError::ReadOnly)
    );
    assert_eq!(
        future.save_project(package.to_string_lossy().into()),
        Err(EngineError::ReadOnly)
    );
}

#[test]
fn moved_recording_relinks_without_changing_identity_and_rejects_wrong_timing() {
    use ugli_core::{
        media::probe::ProbedMedia,
        project,
        time::{FrameRate, Time},
    };
    let fixture = Fixture::new();
    let (engine, events) = fixture.engine();
    let path = fixture.file("original.mov");
    let id = engine
        .add_sources(vec![path.clone(), fixture.file("other.mov")])
        .unwrap();
    let before = finished(&engine, &events, &id);
    let source = &before.sources[0];
    assert!(engine.unavailable_sources().unwrap().is_empty());
    let moved = fixture.0.join("moved.mov");
    fs::rename(&path, &moved).unwrap();
    assert_eq!(
        engine.unavailable_sources().unwrap(),
        vec![source.id.clone()]
    );
    // An existing project source must not silently become the replacement.
    assert!(
        engine
            .relink_source(source.id.clone(), before.sources[1].path.clone())
            .is_err()
    );
    assert_eq!(engine.snapshot().unwrap().sources, before.sources);
    engine
        .relink_source(source.id.clone(), moved.to_string_lossy().into())
        .unwrap();
    let after = engine.snapshot().unwrap();
    assert_eq!(after.sources[0].id, source.id);
    assert_eq!(
        after.sources[0].path,
        moved.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(after.sources[1], before.sources[1]);
    assert_eq!(after.cuts, before.cuts);
    assert!(engine.unavailable_sources().unwrap().is_empty());
    let package = fixture.0.join("Relink.roughcut");
    engine
        .save_project(package.to_string_lossy().into())
        .unwrap();
    let expected = project::load(&package).unwrap().document.project.sources()[0].clone();
    for wrong_rate in [false, true] {
        let mut candidate = expected.clone();
        if wrong_rate {
            candidate.frame_rate = FrameRate::new(24, 1).unwrap();
        } else {
            candidate.duration = Time(candidate.duration.0 + 1);
            candidate.file_fingerprint.duration = candidate.duration;
        }
        let media = ProbedMedia {
            timecode: None,
            audio_channels: Some(1),
            audio_sample_rate: Some(48000),
            audio_tracks: 1,
            source: candidate,
            video_codec: "h264".into(),
            audio_codec: Some("aac".into()),
            average_frame_rate: None,
        };
        assert!(
            project::relink::validate(&expected, media)
                .unwrap_err()
                .contains("does not match")
        );
    }
    // A changed fingerprint is treated as unavailable even when the path still exists.
    fs::write(&moved, "different bytes").unwrap();
    assert_eq!(
        engine.unavailable_sources().unwrap(),
        vec![source.id.clone()]
    );
}

#[test]
fn recording_layout_ranges_are_one_reversible_persisted_edit() {
    use ugli_core::model::recording_layout::*;
    let fixture = Fixture::new();
    let (engine, events) = fixture.engine();
    let batch = engine
        .add_sources(vec![fixture.file("recording.mov")])
        .unwrap();
    let start = finished(&engine, &events, &batch);
    let id = start.sources[0].id.clone();
    let layer = PictureLayer {
        crop: Some(PictureCrop {
            x: 0.1,
            y: 0.25,
            width: 0.8,
            height: 0.5,
        }),
        x: 0.1,
        y: 0.2,
        width: 0.5,
        height: 0.6,
        radius: 0.15,
        visible: true,
        fill: false,
        quarter_turns: 1,
    };
    let scene = PictureScene {
        screen: layer.clone(),
        camera: layer,
        front: PictureSource::Screen,
    };
    let layout = PictureLayout {
        explicit_canvases: 0,
        landscape: scene.clone(),
        portrait: scene,
    };
    let ranges = vec![
        PictureRange { start: 12, end: 24 },
        PictureRange { start: 30, end: 42 },
    ];
    let edit = |ranges, layout| {
        engine
            .set_recording_layout(
                id.clone(),
                ranges,
                layout,
                engine.snapshot().unwrap().revision,
            )
            .unwrap()
    };
    edit(Some(ranges.clone()), Some(layout.clone()));
    let applied = engine.snapshot().unwrap().project.recording_layouts;
    assert_eq!(applied[0].sections.len(), 2);
    assert_eq!(
        engine.set_recording_layout(id.clone(), None, None, start.revision),
        Err(EngineError::StaleReview)
    );
    engine.undo_review(false).unwrap();
    assert!(
        engine
            .snapshot()
            .unwrap()
            .project
            .recording_layouts
            .is_empty()
    );
    engine.undo_review(true).unwrap();
    assert_eq!(
        engine.snapshot().unwrap().project.recording_layouts,
        applied
    );
    edit(None, Some(layout.clone()));
    edit(Some(vec![PictureRange { start: 16, end: 36 }]), None);
    let edits = engine.snapshot().unwrap().project.recording_layouts;
    assert_eq!(edits[0].default_layout, Some(layout));
    assert_eq!(
        edits[0]
            .sections
            .iter()
            .map(|s| s.range)
            .collect::<Vec<_>>(),
        vec![
            PictureRange { start: 12, end: 16 },
            PictureRange { start: 36, end: 42 }
        ]
    );
    let path = fixture.0.join("Layouts.roughcut");
    engine.save_project(path.to_string_lossy().into()).unwrap();
    let (sender, _) = mpsc::channel();
    let reopened = Engine::open_project(
        fixture.0.to_string_lossy().into(),
        path.to_string_lossy().into(),
        Arc::new(Listener(Mutex::new(sender))),
    )
    .unwrap();
    let saved = reopened.snapshot().unwrap();
    assert_eq!(saved.project.recording_layouts, edits);
    assert!(!reopened.project_access().read_only);
}

#[test]
fn imported_files_wait_for_setup_and_repeated_notifications_preserve_runs() {
    use ugli_core::engine::ImportQueueSettings;
    let fixture = Fixture::new();
    let (engine, events) = fixture.engine();
    let mut settings = ImportQueueSettings {
        caches_directory: fixture.0.join("cache").display().to_string(),
        speech_ready: false,
        rules_ready: true,
        project_busy: false,
        unavailable_sources: vec![],
        recording_sources: vec![],
    };
    engine.configure_import_queue(settings.clone()).unwrap();
    let batch = engine
        .add_sources(vec![fixture.file("one.mov"), fixture.file("two.mov")])
        .unwrap();
    let initial = finished(&engine, &events, &batch);
    assert!(initial.processing.is_empty());
    let second = initial.sources[1].id.clone();
    settings.unavailable_sources.push(second.clone());
    settings.speech_ready = true;
    engine.configure_import_queue(settings.clone()).unwrap();
    let first = engine.snapshot().unwrap().processing;
    assert_eq!(first.len(), 1);
    engine
        .cancel_processing(first[0].source_id.clone())
        .unwrap();
    settings.unavailable_sources.clear();
    engine.configure_import_queue(settings.clone()).unwrap();
    engine.configure_import_queue(settings).unwrap();
    let resumed = engine.snapshot().unwrap().processing;
    assert_eq!(resumed.len(), 2);
    assert!(resumed.iter().any(|job| job.source_id == second));
    assert!(resumed.iter().any(|job| job.run_id == first[0].run_id));
}

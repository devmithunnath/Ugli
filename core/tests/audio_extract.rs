#![cfg(unix)]
use chrono::{DateTime, Utc};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use ugli_core::{
    audio::{
        cache::ProjectCache,
        extract::{Cancellation, ExtractError, ExtractOptions},
        wav,
    },
    media::locate::MediaTools,
    model::{
        ProjectId, SourceId,
        source::{Fingerprint, Source},
    },
    time::{FLICKS_PER_SECOND, FrameRate, Time},
};

struct Fixture {
    dir: PathBuf,
    source: Source,
    cache: ProjectCache,
    tools: MediaTools,
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("ugli-extract-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&dir).unwrap();
        let source_path = dir.join("original.mov");
        fs::write(&source_path, b"precious source bytes").unwrap();
        let metadata = source_path.metadata().unwrap();
        let source = Source {
            id: SourceId::new(),
            order: 0,
            path: source_path,
            duration: Time(FLICKS_PER_SECOND),
            file_fingerprint: Fingerprint {
                size_bytes: metadata.len(),
                modified_at: DateTime::<Utc>::from(metadata.modified().unwrap()),
                duration: Time(FLICKS_PER_SECOND),
            },
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 320,
            height: 180,
            display_width: 320,
            display_height: 180,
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
        };
        let cache = ProjectCache::new(&dir, ProjectId::new()).unwrap();
        let tools = MediaTools {
            ffmpeg: dir.join("ffmpeg"),
            ffprobe: dir.join("unused"),
        };
        let result = Self {
            dir,
            source,
            cache,
            tools,
        };
        result.success(16000);
        result
    }
    fn script(&self, body: &str) {
        fs::write(&self.tools.ffmpeg, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&self.tools.ffmpeg, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fn success(&self, rate: u32) {
        let wav = self.dir.join("fixture.wav");
        fs::write(&wav, pcm(rate, rate, false)).unwrap();
        self.script(&format!(
            "for last do :; done\ncp '{}' \"$last\"",
            wav.display()
        ));
    }
    fn extract(&self) -> Result<ugli_core::audio::extract::ExtractedAudio, ExtractError> {
        self.tools.extract_audio(
            &self.source,
            &self.cache,
            ExtractOptions::default(),
            &Cancellation::default(),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn pcm(rate: u32, samples: u32, rf64: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(if rf64 { b"RF64" } else { b"RIFF" });
    out.extend((if rf64 { u32::MAX } else { 36 + samples * 2 }).to_le_bytes());
    out.extend(b"WAVE");
    if rf64 {
        out.extend(b"ds64");
        out.extend(28u32.to_le_bytes());
        out.extend((72 + u64::from(samples) * 2).to_le_bytes());
        out.extend((u64::from(samples) * 2).to_le_bytes());
        out.extend(u64::from(samples).to_le_bytes());
        out.extend(0u32.to_le_bytes());
    }
    out.extend(b"fmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend((if rf64 { u32::MAX } else { samples * 2 }).to_le_bytes());
    out.resize(out.len() + samples as usize * 2, 0);
    out
}

#[test]
fn output_is_atomic_reusable_format_keyed_and_regenerated_when_corrupt() {
    let f = Fixture::new();
    let first = f.extract().unwrap();
    assert!(!first.reused);
    assert_eq!(first.pcm.samples, 16000);
    assert!(first.path.starts_with(f.cache.root()));
    f.script("exit 1"); // A hit must not start the media process.
    assert!(f.extract().unwrap().reused);
    fs::write(&first.path, b"interrupted output").unwrap();
    assert_eq!(f.extract().unwrap_err(), ExtractError::Failed);
    f.success(16000);
    assert!(!f.extract().unwrap().reused);
    f.success(48000);
    let alternate = f
        .tools
        .extract_audio(
            &f.source,
            &f.cache,
            ExtractOptions {
                sample_rate: 48000,
                ..Default::default()
            },
            &Cancellation::default(),
        )
        .unwrap();
    assert_ne!(alternate.path, first.path);
    assert_eq!(alternate.pcm.sample_rate, 48000);
    assert_eq!(fs::read(&f.source.path).unwrap(), b"precious source bytes");
    assert!(
        fs::read_dir(first.path.parent().unwrap())
            .unwrap()
            .all(|p| !p.unwrap().file_name().to_string_lossy().contains("partial"))
    );
}

#[test]
fn wrong_format_timing_changed_source_and_cache_links_are_rejected() {
    let f = Fixture::new();
    f.success(48000);
    assert_eq!(f.extract().unwrap_err(), ExtractError::InvalidOutput);
    fs::write(f.dir.join("fixture.wav"), pcm(16000, 8000, false)).unwrap();
    assert_eq!(f.extract().unwrap_err(), ExtractError::InvalidOutput);
    let entry = f
        .cache
        .source(f.source.id, &f.source.file_fingerprint)
        .unwrap();
    symlink(&f.source.path, &entry.audio).unwrap();
    assert_eq!(f.extract().unwrap_err(), ExtractError::CacheUnavailable);
    assert_eq!(fs::read(&f.source.path).unwrap(), b"precious source bytes");
    fs::remove_file(entry.audio).unwrap();
    fs::write(&f.source.path, b"changed").unwrap();
    assert_eq!(f.extract().unwrap_err(), ExtractError::SourceChanged);
}

#[test]
fn cancellation_kills_and_reaps_the_child_and_removes_partial_output() {
    let f = Fixture::new();
    let pid_path = f.dir.join("pid");
    f.script(&format!(
        "for last do :; done\nprintf partial > \"$last\"\necho $$ > '{}'\nexec sleep 30",
        pid_path.display()
    ));
    let cancel = Cancellation::default();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            f.tools
                .extract_audio(&f.source, &f.cache, ExtractOptions::default(), &cancel)
        });
        let start = Instant::now();
        while !pid_path.exists() && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
        }
        cancel.cancel();
        assert_eq!(worker.join().unwrap().unwrap_err(), ExtractError::Cancelled);
    });
    let pid = fs::read_to_string(pid_path).unwrap();
    assert!(
        !Command::new("/bin/kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    let entry = f
        .cache
        .source(f.source.id, &f.source.file_fingerprint)
        .unwrap();
    assert_eq!(fs::read_dir(entry.directory).unwrap().count(), 0);
    assert_eq!(
        f.tools
            .extract_audio(&f.source, &f.cache, ExtractOptions::default(), &cancel)
            .unwrap_err(),
        ExtractError::Cancelled
    );
}

#[test]
fn timeout_and_pre_cancelled_batches_leave_no_completed_files() {
    let f = Fixture::new();
    f.script("exec sleep 30");
    let options = ExtractOptions {
        timeout: Duration::from_millis(40),
        ..Default::default()
    };
    assert_eq!(
        f.tools
            .extract_audio(&f.source, &f.cache, options, &Cancellation::default())
            .unwrap_err(),
        ExtractError::TimedOut
    );
    let cancel = Cancellation::default();
    cancel.cancel();
    let results =
        f.tools
            .extract_audio_batch(&vec![f.source.clone(); 6], &f.cache, options, &cancel);
    assert_eq!(results.len(), 6);
    assert!(
        results
            .iter()
            .all(|r| matches!(r, Err(ExtractError::Cancelled)))
    );
}

#[test]
fn wav_reader_checks_riff_rf64_bounds_and_pcm_format() {
    let f = Fixture::new();
    let path = f.dir.join("read.wav");
    for rf64 in [false, true] {
        let valid = pcm(16000, 16000, rf64);
        fs::write(&path, &valid).unwrap();
        assert_eq!(
            wav::inspect(&path).unwrap().duration(),
            Time(FLICKS_PER_SECOND)
        );
        for length in [0, 11, 20, 43, valid.len() - 1] {
            fs::write(&path, &valid[..length]).unwrap();
            assert!(wav::inspect(&path).is_err());
        }
    }
    let mut stereo = pcm(16000, 16000, false);
    stereo[22] = 2;
    fs::write(&path, stereo).unwrap();
    assert!(wav::inspect(&path).is_err());
}

//! Blocking audio workers. The caller schedules these away from state/UI actors.
use super::{cache::ProjectCache, wav};
use crate::{media::locate::MediaTools, model::source::Source, time::FLICKS_PER_SECOND};
use chrono::{DateTime, Utc};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExtractError {
    #[error("Audio preparation was cancelled.")]
    Cancelled,
    #[error("This source changed or is no longer available. Import it again.")]
    SourceChanged,
    #[error("This source has no audio track.")]
    NoAudio,
    #[error("The audio preparation settings aren't supported.")]
    InvalidSettings,
    #[error("The audio cache is unavailable.")]
    CacheUnavailable,
    #[error("The bundled audio tool couldn't be started.")]
    ToolUnavailable,
    #[error("Audio preparation failed. Try this source again.")]
    Failed,
    #[error("Audio preparation took too long. Try this source again.")]
    TimedOut,
    #[error("The prepared audio doesn't match the source timing or required format.")]
    InvalidOutput,
}

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    fn check(&self) -> Result<(), ExtractError> {
        if self.is_cancelled() {
            Err(ExtractError::Cancelled)
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Copy)]
pub struct ExtractOptions {
    pub sample_rate: u32,
    pub timeout: Duration,
}
impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            sample_rate: 16000,
            timeout: Duration::from_secs(300),
        }
    }
}
#[derive(Debug)]
pub struct ExtractedAudio {
    pub path: PathBuf,
    pub pcm: wav::PcmInfo,
    pub reused: bool,
}

fn unchanged(source: &Source) -> Result<(), ExtractError> {
    let metadata = source
        .local_path()
        .ok_or(ExtractError::SourceChanged)?
        .metadata()
        .map_err(|_| ExtractError::SourceChanged)?;
    let modified = DateTime::<Utc>::from(
        metadata
            .modified()
            .map_err(|_| ExtractError::SourceChanged)?,
    );
    if !metadata.is_file()
        || metadata.len() != source.file_fingerprint.size_bytes
        || modified != source.file_fingerprint.modified_at
    {
        return Err(ExtractError::SourceChanged);
    }
    Ok(())
}
fn validated(path: &Path, source: &Source, rate: u32) -> Result<wav::PcmInfo, ExtractError> {
    let pcm = wav::inspect(path).map_err(|_| ExtractError::InvalidOutput)?;
    if pcm.sample_rate != rate
        || pcm.duration().0.abs_diff(source.duration.0)
            > source.frame_rate.frame_duration().0 as u64
    {
        return Err(ExtractError::InvalidOutput);
    }
    Ok(pcm)
}
struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl MediaTools {
    pub fn extract_audio(
        &self,
        source: &Source,
        cache: &ProjectCache,
        options: ExtractOptions,
        cancel: &Cancellation,
    ) -> Result<ExtractedAudio, ExtractError> {
        cancel.check()?;
        if !(8000..=192000).contains(&options.sample_rate)
            || options.timeout.is_zero()
            || source.validate().is_err()
        {
            return Err(ExtractError::InvalidSettings);
        }
        if !source.has_audio {
            return Err(ExtractError::NoAudio);
        }
        unchanged(source)?;
        let entry = cache
            .source(source.id, &source.file_fingerprint)
            .map_err(|_| ExtractError::CacheUnavailable)?;
        let output = if options.sample_rate == 16000 {
            entry.audio
        } else {
            entry
                .directory
                .join(format!("audio-{}-s16-mono.wav", options.sample_rate))
        };
        match fs::symlink_metadata(&output) {
            Ok(metadata) => {
                if !metadata.is_file() || metadata.file_type().is_symlink() {
                    return Err(ExtractError::CacheUnavailable);
                }
                if let Ok(pcm) = validated(&output, source, options.sample_rate) {
                    unchanged(source)?;
                    cancel.check()?;
                    return Ok(ExtractedAudio {
                        path: output,
                        pcm,
                        reused: true,
                    });
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ExtractError::CacheUnavailable),
        }
        let temporary = Temporary(
            entry
                .directory
                .join(format!(".audio-{}.partial", uuid::Uuid::now_v7())),
        );
        let nanos = (i128::from(source.duration.0) * 1_000_000_000
            + i128::from(FLICKS_PER_SECOND) / 2)
            / i128::from(FLICKS_PER_SECOND);
        let duration = format!("{}.{:09}", nanos / 1_000_000_000, nanos % 1_000_000_000);
        let mut child = Command::new(&self.ffmpeg)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-n",
                "-protocol_whitelist",
                "file",
                "-format_whitelist",
                "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,wav,flac,mp3,ogg,aac",
                "-i",
            ])
            .arg(&source.path)
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-ac",
                "1",
                "-ar",
                &options.sample_rate.to_string(),
                "-af",
                "aresample=async=1:first_pts=0,apad",
                "-t",
                &duration,
                "-c:a",
                "pcm_s16le",
                "-rf64",
                "auto",
                "-f",
                "wav",
            ])
            .arg(&temporary.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ExtractError::ToolUnavailable)?;
        let started = Instant::now();
        let result = loop {
            if cancel.is_cancelled() {
                break Err(ExtractError::Cancelled);
            }
            if started.elapsed() >= options.timeout {
                break Err(ExtractError::TimedOut);
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    break if status.success() {
                        Ok(())
                    } else {
                        Err(ExtractError::Failed)
                    };
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break Err(ExtractError::Failed),
            }
        };
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result?;
        unchanged(source)?;
        let pcm = validated(&temporary.0, source, options.sample_rate)?;
        fs::OpenOptions::new()
            .read(true)
            .write(cfg!(windows))
            .open(&temporary.0)
            .and_then(|file| file.sync_all())
            .map_err(|_| ExtractError::CacheUnavailable)?;
        cancel.check()?;
        fs::rename(&temporary.0, &output).map_err(|_| ExtractError::CacheUnavailable)?;
        Ok(ExtractedAudio {
            path: output,
            pcm,
            reused: false,
        })
    }

    /// Bounded parallelism keeps a large import from launching hundreds of media
    /// processes. Each source retains its own result and input ordering.
    pub fn extract_audio_batch(
        &self,
        sources: &[Source],
        cache: &ProjectCache,
        options: ExtractOptions,
        cancel: &Cancellation,
    ) -> Vec<Result<ExtractedAudio, ExtractError>> {
        sources
            .chunks(4)
            .flat_map(|chunk| {
                std::thread::scope(|scope| {
                    let jobs: Vec<_> = chunk
                        .iter()
                        .map(|source| {
                            scope.spawn(move || self.extract_audio(source, cache, options, cancel))
                        })
                        .collect();
                    jobs.into_iter()
                        .map(|job| job.join().unwrap_or(Err(ExtractError::Failed)))
                        .collect::<Vec<_>>()
                })
            })
            .collect()
    }
}

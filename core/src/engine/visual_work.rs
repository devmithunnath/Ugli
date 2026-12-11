use super::*;
use crate::audio::cache::ProjectCache;
use crate::media::{
    screen_index::{OcrTextSpan, ScreenEvent, ScreenEventIndex, ScreenEventKind},
    visual_index::VisualIndex,
};
use crate::time::FLICKS_PER_SECOND;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct VisualWorkSettings {
    pub caches_directory: String,
    pub unavailable_sources: Vec<String>,
}

/// Reads text from the requested frames, in presentation order.
pub trait VideoOcrProvider: Send + Sync {
    fn read_video_text(
        &self,
        path: &Path,
        times: &[f64],
    ) -> Result<Vec<Option<Vec<OcrTextSpan>>>, EngineError>;
}
impl Engine {
    pub fn set_video_ocr_provider(&self, provider: Option<Arc<dyn VideoOcrProvider>>) {
        *self
            .visual_work
            .provider
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = provider;
        self.visual_work.wake();
    }
}
#[derive(Clone)]
pub(super) struct VisualWork {
    provider: Arc<Mutex<Option<Arc<dyn VideoOcrProvider>>>>,
    settings: Arc<Mutex<Option<VisualWorkSettings>>>,
    wake: mpsc::SyncSender<()>,
}

impl VisualWork {
    pub(super) fn new() -> (Self, mpsc::Receiver<()>) {
        let (wake, receive) = mpsc::sync_channel(1);
        (
            Self {
                provider: Default::default(),
                settings: Default::default(),
                wake,
            },
            receive,
        )
    }
    pub(super) fn wake(&self) {
        let _ = self.wake.try_send(());
    }
}

fn recognize(
    provider: &dyn VideoOcrProvider,
    path: &Path,
    visual: &VisualIndex,
) -> Result<ScreenEventIndex, EngineError> {
    let frames = &visual.distinct_keyframes;
    let count = frames.len().min(180);
    if count == 0 {
        return Err(EngineError::InvalidSource);
    }
    let selected: Vec<_> = (0..count)
        .map(|i| &frames[i * frames.len() / count])
        .collect();
    let duration = visual.duration_flicks;
    let times: Vec<_> = selected
        .iter()
        .map(|k| {
            let start = k.time_flicks as f64 / FLICKS_PER_SECOND as f64;
            if k.is_shot_boundary {
                (start + 0.15).min((duration as f64 / FLICKS_PER_SECOND as f64 - 0.05).max(0.0))
            } else {
                start
            }
        })
        .collect();
    let results = provider.read_video_text(path, &times)?;
    if results.len() != count || results.iter().all(Option::is_none) {
        return Err(EngineError::InvalidSource);
    }
    let mut events = Vec::new();
    let mut previous = String::new();
    for (i, spans) in results.into_iter().enumerate() {
        let Some(ocr_texts) = spans else { continue };
        let frame = selected[i];
        let summary = ocr_texts
            .iter()
            .take(6)
            .map(|span| span.text.as_str())
            .collect::<Vec<_>>()
            .join(" • ");
        let changed = !summary.is_empty() && previous != summary;
        if changed {
            previous.clone_from(&summary);
        }
        let kind = if frame.is_shot_boundary {
            ScreenEventKind::SceneChange
        } else if changed {
            ScreenEventKind::TextChange
        } else if frame.change_score >= 0.14 {
            ScreenEventKind::UiAction
        } else {
            ScreenEventKind::ScrollOrMotion
        };
        let start = frame.time_flicks.clamp(0, duration - 1);
        let next = selected.get(i + 1).map_or(duration, |k| k.time_flicks);
        let step = i64::from(visual.sample_interval_ms.max(250)) * (FLICKS_PER_SECOND / 1000);
        events.push(ScreenEvent {
            start_flicks: start,
            end_flicks: next.max(start + step).min(duration),
            kind,
            motion_score: frame.change_score.clamp(0.0, 1.0),
            summary: if summary.is_empty() {
                if frame.is_shot_boundary {
                    "Scene change".into()
                } else {
                    "Visual change".into()
                }
            } else {
                summary
            },
            ocr_texts,
        });
    }
    Ok(ScreenEventIndex {
        schema_version: 1,
        source_id: visual.source_id.clone(),
        duration_flicks: duration,
        sample_interval_ms: visual.sample_interval_ms,
        events,
    })
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl Engine {
    pub fn configure_visual_work(&self, settings: Option<VisualWorkSettings>) {
        let mut saved = self
            .visual_work
            .settings
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if *saved != settings {
            *saved = settings;
            self.visual_work.wake();
        }
    }
    /// Runs on a background worker. The fingerprinted cache is also the completion checkpoint.
    pub fn index_project_visuals(&self, settings: VisualWorkSettings) -> Result<u32, EngineError> {
        self.index_visual_sources(&settings, || true)
    }
}

impl Engine {
    pub(super) fn visual_worker(engine: std::sync::Weak<Self>, receive: mpsc::Receiver<()>) {
        for () in receive {
            let Some(engine) = engine.upgrade() else {
                break;
            };
            let current = || {
                engine
                    .visual_work
                    .settings
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
            };
            if let Some(settings) = current() {
                let _ = engine
                    .index_visual_sources(&settings, || current().as_ref() == Some(&settings));
            }
        }
    }

    fn index_visual_sources(
        &self,
        settings: &VisualWorkSettings,
        enabled: impl Fn() -> bool,
    ) -> Result<u32, EngineError> {
        if self.access.read_only {
            return Ok(0);
        }
        let Some(provider) = self
            .visual_work
            .provider
            .lock()
            .map_err(|_| EngineError::Unavailable)?
            .clone()
        else {
            return Ok(0);
        };
        let _worker = self
            .visual_lock
            .lock()
            .map_err(|_| EngineError::Unavailable)?;
        let (doc, _) = self.document()?;
        let cache = ProjectCache::new(Path::new(&settings.caches_directory), doc.project.id)
            .map_err(|_| EngineError::InvalidSource)?;
        let mut indexed = 0;
        for source in doc.project.sources() {
            if !enabled() {
                break;
            }
            let id = source.id.as_uuid().to_string();
            if settings.unavailable_sources.contains(&id)
                || !source.local_path().is_some_and(Path::is_file)
                || source.duration.0 <= 0
            {
                continue;
            }
            let paths = cache
                .source(source.id, &source.file_fingerprint)
                .map_err(|_| EngineError::InvalidSource)?;
            if ScreenEventIndex::read_cached(&paths.screen_events).is_ok_and(|saved| {
                saved.source_id == id && saved.duration_flicks == source.duration.0
            }) {
                continue;
            }
            let Ok(json) =
                self.analyze_source_visual_index(id, settings.caches_directory.clone(), 1000)
            else {
                continue;
            };
            let Ok(visual) = serde_json::from_str::<VisualIndex>(&json) else {
                continue;
            };
            if let Ok(events) = recognize(provider.as_ref(), &source.path, &visual)
                && enabled()
                && events.write_cached(&paths.screen_events).is_ok()
            {
                indexed += 1;
            }
        }
        Ok(indexed)
    }
}

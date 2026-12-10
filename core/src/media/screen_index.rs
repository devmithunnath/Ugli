//! Versioned on-device visual activity & OCR index per source clip.
//!
//! Stores sparse detected visual transitions, UI motion bursts, and on-device OCR
//! text spans in `screen_events.json` inside `ProjectCache`. Powers both the
//! `get_screen_events` perception tool and silent-demo pause protection.
use crate::time::{Time, TimeRange};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

pub const SCREEN_INDEX_SCHEMA_VERSION: u32 = 1;
pub const MAX_SCREEN_EVENTS: usize = 5_000;
pub const DEFAULT_SILENT_DEMO_MIN_MOTION: f32 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenEventKind {
    SceneChange,
    ScrollOrMotion,
    UiAction,
    TextChange,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrTextSpan {
    pub text: String,
    pub confidence: f32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenEvent {
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub kind: ScreenEventKind,
    pub motion_score: f32,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub ocr_texts: Vec<OcrTextSpan>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenEventIndex {
    pub schema_version: u32,
    pub source_id: String,
    pub duration_flicks: i64,
    pub sample_interval_ms: u32,
    pub events: Vec<ScreenEvent>,
}

impl ScreenEventIndex {
    pub fn validate(&self) -> io::Result<()> {
        if self.schema_version != SCREEN_INDEX_SCHEMA_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsupported screen event index schema version",
            ));
        }
        if self.duration_flicks <= 0 || self.sample_interval_ms == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid screen event index metadata",
            ));
        }
        if self.events.len() > MAX_SCREEN_EVENTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Screen event index exceeds maximum event count",
            ));
        }
        for ev in &self.events {
            if ev.start_flicks < 0
                || ev.end_flicks <= ev.start_flicks
                || ev.end_flicks > self.duration_flicks
                || !ev.motion_score.is_finite()
                || !(0.0..=1.0).contains(&ev.motion_score)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid screen event range or motion score",
                ));
            }
        }
        Ok(())
    }

    /// Atomically writes this index into `path` (rejecting symlinks).
    pub fn write_cached(&self, path: &Path) -> io::Result<()> {
        self.validate()?;
        if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid screen event cache target",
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

    /// Reads and validates a cached `screen_events.json` file.
    pub fn read_cached(path: &Path) -> io::Result<Self> {
        if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid screen event cache file",
            ));
        }
        let bytes = fs::read(path)?;
        let parsed: Self = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Returns merged time ranges where active visual demo activity occurs
    /// (`motion_score >= min_motion` or non-empty OCR text change).
    pub fn active_visual_ranges(&self, min_motion: f32) -> Vec<TimeRange> {
        let mut raw: Vec<TimeRange> = self
            .events
            .iter()
            .filter(|ev| ev.motion_score >= min_motion || !ev.ocr_texts.is_empty())
            .filter_map(|ev| TimeRange::new(Time(ev.start_flicks), Time(ev.end_flicks)).ok())
            .collect();
        raw.sort_by_key(|r| (r.start(), r.end()));
        let mut merged: Vec<TimeRange> = Vec::new();
        for range in raw {
            if let Some(last) = merged.last_mut()
                && range.start() <= last.end()
            {
                let end = last.end().max(range.end());
                if let Ok(combined) = TimeRange::new(last.start(), end) {
                    *last = combined;
                }
                continue;
            }
            merged.push(range);
        }
        merged
    }
}

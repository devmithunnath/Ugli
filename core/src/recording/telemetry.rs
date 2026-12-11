//! Synchronized macOS cursor, click, drag, and window telemetry (`ZOOM-01`).
//!
//! Persists normalized `[0, 1]` capture-surface pointer events into `events.json`
//! (either beside a take in `takes/<id>/events.json` or inside `ProjectCache`).
//! Never records keystrokes or text input.
use crate::{
    audio::cache::ProjectCache,
    model::{ProjectId, source::Source},
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub const TELEMETRY_SCHEMA_VERSION: u32 = 1;
pub const MAX_TELEMETRY_EVENTS: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum MouseEventKind {
    Move,
    LeftDown,
    LeftUp,
    RightDown,
    RightUp,
    DoubleClick,
    DragStart,
    DragEnd,
    Scroll,
}

impl MouseEventKind {
    pub fn is_click(self) -> bool {
        matches!(
            self,
            Self::LeftDown | Self::RightDown | Self::DoubleClick | Self::DragStart
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MouseEvent {
    pub time_flicks: i64,
    pub kind: MouseEventKind,
    /// Normalized capture surface X in `[0.0, 1.0]`.
    pub x: f32,
    /// Normalized capture surface Y in `[0.0, 1.0]` (top-left origin).
    pub y: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClickCluster {
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub center_x: f32,
    pub center_y: f32,
    pub click_count: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MouseTelemetryTrack {
    pub schema_version: u32,
    pub source_id: String,
    #[serde(default)]
    pub cursor_hidden_in_video: bool,
    pub capture_width: u32,
    pub capture_height: u32,
    pub duration_flicks: i64,
    pub events: Vec<MouseEvent>,
}

impl MouseTelemetryTrack {
    pub fn validate(&self) -> io::Result<()> {
        if self.schema_version != TELEMETRY_SCHEMA_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsupported mouse telemetry schema version",
            ));
        }
        if self.duration_flicks <= 0 || self.capture_width == 0 || self.capture_height == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid mouse telemetry capture dimensions or duration",
            ));
        }
        if self.events.len() > MAX_TELEMETRY_EVENTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Mouse telemetry exceeds maximum event budget",
            ));
        }
        if self
            .events
            .windows(2)
            .any(|w| w[0].time_flicks > w[1].time_flicks)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Mouse events are out of order",
            ));
        }
        for ev in &self.events {
            if ev.time_flicks < 0
                || ev.time_flicks > self.duration_flicks
                || !ev.x.is_finite()
                || !ev.y.is_finite()
                || !(0.0..=1.0).contains(&ev.x)
                || !(0.0..=1.0).contains(&ev.y)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid mouse event timestamp or normalized coordinate",
                ));
            }
        }
        Ok(())
    }

    /// Atomically persists this telemetry track to `path` (rejecting symlinks).
    pub fn write_cached(&self, path: &Path) -> io::Result<()> {
        self.validate()?;
        if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid mouse telemetry target",
            ));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7()));
        let res = (|| {
            let bytes = serde_json::to_vec(self)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            fs::write(&tmp, bytes)?;
            fs::rename(&tmp, path)
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res
    }

    /// Reads and validates an `events.json` telemetry file.
    pub fn read_cached(path: &Path) -> io::Result<Self> {
        if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid mouse telemetry file",
            ));
        }
        let bytes = fs::read(path)?;
        let parsed: Self = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Groups spatially and temporally nearby clicks into deterministic focus clusters.
    pub fn click_clusters(&self, max_gap_flicks: i64, max_radius_norm: f32) -> Vec<ClickCluster> {
        let mut clicks: Vec<&MouseEvent> =
            self.events.iter().filter(|e| e.kind.is_click()).collect();
        clicks.sort_by_key(|e| e.time_flicks);
        let mut clusters: Vec<ClickCluster> = Vec::new();
        for ev in clicks {
            if let Some(last) = clusters.last_mut() {
                let dt = ev.time_flicks - last.end_flicks;
                let dx = ev.x - last.center_x;
                let dy = ev.y - last.center_y;
                let dist = (dx * dx + dy * dy).sqrt();
                if dt <= max_gap_flicks && dist <= max_radius_norm {
                    let n = last.click_count as f32;
                    last.center_x = (last.center_x * n + ev.x) / (n + 1.0);
                    last.center_y = (last.center_y * n + ev.y) / (n + 1.0);
                    last.end_flicks = ev.time_flicks;
                    last.click_count += 1;
                    continue;
                }
            }
            clusters.push(ClickCluster {
                start_flicks: ev.time_flicks,
                end_flicks: ev.time_flicks,
                center_x: ev.x,
                center_y: ev.y,
                click_count: 1,
            });
        }
        clusters
    }
}

/// Resolves a source's `events.json` either beside its take directory (`takes/<id>/events.json`)
/// or inside `ProjectCache`.
pub fn load_source_telemetry(
    project_id: ProjectId,
    source: &Source,
    cache_root: Option<&Path>,
) -> Option<MouseTelemetryTrack> {
    let read = |path: &Path| {
        MouseTelemetryTrack::read_cached(path)
            .ok()
            .filter(|track| track.source_id == source.id.as_uuid().to_string())
    };
    let directory = source.local_path().and_then(|path| {
        if path.is_dir() {
            Some(path)
        } else {
            path.parent()
        }
    });
    if let Some(track) = directory.and_then(|dir| read(&dir.join("events.json"))) {
        return Some(track);
    }
    let cached = cached_telemetry_path(project_id, source, cache_root?)?;
    read(&cached)
}

pub fn cached_telemetry_path(
    project_id: ProjectId,
    source: &Source,
    cache_root: &Path,
) -> Option<PathBuf> {
    let cache = ProjectCache::new(cache_root, project_id).ok()?;
    let paths = cache.source(source.id, &source.file_fingerprint).ok()?;
    Some(paths.directory.join("events.json"))
}

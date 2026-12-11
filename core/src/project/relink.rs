//! Read-only file checks and explicit replacement validation. Never alters media.
use crate::{
    media::{locate::MediaTools, probe::ProbedMedia},
    model::source::Source,
};
use chrono::{DateTime, Utc};
use std::path::Path;

pub fn available(source: &Source) -> bool {
    source
        .local_path()
        .and_then(|p| p.metadata().ok())
        .is_some_and(|m| {
            m.is_file()
                && m.len() == source.file_fingerprint.size_bytes
                && m.modified()
                    .is_ok_and(|t| DateTime::<Utc>::from(t) == source.file_fingerprint.modified_at)
        })
}

pub fn locate(expected: &Source, path: &Path, resources: &Path) -> Result<Source, String> {
    if !path.is_absolute()
        || !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("mov") || e.eq_ignore_ascii_case("mp4"))
    {
        return Err("Choose the original MP4 or MOV recording.".into());
    }
    let media = MediaTools::locate(resources, None)
        .map_err(|_| "The bundled media tools are unavailable.")?
        .probe(path, expected.order)
        .map_err(|e| e.to_string())?;
    validate(expected, media)
}

pub fn validate(expected: &Source, media: ProbedMedia) -> Result<Source, String> {
    let mut source = media.source;
    if source.duration != expected.duration || source.frame_rate != expected.frame_rate {
        return Err(format!(
            "This recording does not match. Expected {:.3}s at {}/{} fps; selected {:.3}s at {}/{} fps. Your transcript and cuts are unchanged.",
            expected.duration.0 as f64 / 705_600_000.0,
            expected.frame_rate.numerator(),
            expected.frame_rate.denominator(),
            source.duration.0 as f64 / 705_600_000.0,
            source.frame_rate.numerator(),
            source.frame_rate.denominator()
        ));
    }
    if !source.has_audio || !["h264", "hevc", "prores"].contains(&media.video_codec.as_str()) {
        return Err(
            "Choose a supported H.264, HEVC or ProRes recording with an audio track.".into(),
        );
    }
    // Relink replaces only the media reference. All timeline/history references keep their IDs.
    source.id = expected.id;
    source.order = expected.order;
    source.variable_frame_rate = expected.variable_frame_rate;
    Ok(source)
}

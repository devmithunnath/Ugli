//! Choose an encoder that this host's FFmpeg can actually run.
use std::path::Path;
use ugli_core::{export::runner::probe_best_h264_encoder, media::locate::MediaTools};

pub fn fixture_encoder() -> String {
    let tools = MediaTools::locate(Path::new(""), None).expect("FFmpeg and ffprobe required");
    probe_best_h264_encoder(&tools.ffmpeg).codec
}

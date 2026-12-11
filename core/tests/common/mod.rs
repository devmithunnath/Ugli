#![allow(dead_code)]
use chrono::Utc;
use ugli_core::{
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason},
        source::{Fingerprint, Source},
    },
    time::{FrameRate, Time, TimeRange},
};

pub fn range(start: i64, end: i64) -> TimeRange {
    TimeRange::new(Time(start), Time(end)).unwrap()
}
pub fn source(order: u32, duration: i64) -> Source {
    Source {
        id: SourceId::new(),
        order,
        path: std::env::temp_dir().join(format!("clip-{order}.mov")),
        file_fingerprint: Fingerprint {
            size_bytes: 1024,
            modified_at: Utc::now(),
            duration: Time(duration),
        },
        duration: Time(duration),
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 1920,
        height: 1080,
        display_width: 1920,
        display_height: 1080,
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
    }
}
pub fn cut(source: &Source, start: i64, end: i64, reason: CutReason) -> Cut {
    Cut::new(
        source.id,
        range(start, end),
        reason,
        CutOrigin::Rule,
        Confidence::Unsure,
    )
}

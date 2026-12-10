//! Caption geometry on the final canvas. The renderer provides shaped ink measurements.
use super::appearance::Position;
use crate::{
    model::recording_layout::{PictureCrop, PictureScene, PictureSource},
    recording::{BubbleCorner, BubbleSize, RecordingLayout, RecordingTracks},
};

#[derive(Clone, Copy)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct CaptionCanvas {
    pub width: f64,
    pub height: f64,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_visual_canvas(width: f64, height: f64, native_resolution: bool) -> CaptionCanvas {
    let ratio = (width / height.max(1.)).clamp(0.15, 7.);
    let short = if native_resolution {
        width.min(height).max(2.)
    } else {
        1080.
    };
    if ratio < 1. {
        CaptionCanvas {
            width: short,
            height: (short / ratio).round(),
        }
    } else {
        CaptionCanvas {
            width: (short * ratio).round(),
            height: short,
        }
    }
}

fn bubble_info(tracks: RecordingTracks) -> Option<(bool, bool, f64)> {
    if tracks.layout != RecordingLayout::Both || !tracks.camera {
        return None;
    }
    let left = matches!(
        tracks.corner,
        BubbleCorner::TopLeft | BubbleCorner::BottomLeft
    );
    let top = matches!(
        tracks.corner,
        BubbleCorner::TopLeft | BubbleCorner::TopRight
    );
    let reserve = match tracks.size {
        BubbleSize::Small => 0.14,
        BubbleSize::Medium => 0.19,
        BubbleSize::Large => 0.26,
    } + 0.05;
    Some((left, top, reserve))
}

fn camera_reserve(rect: &PictureCrop) -> (bool, f64) {
    let left = rect.x + rect.width / 2. < 0.5;
    let edge = if left {
        rect.x + rect.width
    } else {
        1. - rect.x
    };
    (left, (edge + 0.02).clamp(0., 0.45))
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_camera_bounds(scene: PictureScene, has_camera: bool) -> Option<PictureCrop> {
    let cam = scene.camera;
    let screen = scene.screen;
    if !cam.visible || !has_camera || cam.width >= 0.8 {
        return None;
    }
    if scene.front == PictureSource::Screen
        && screen.visible
        && screen.x <= cam.x
        && screen.y <= cam.y
        && screen.x + screen.width >= cam.x + cam.width
        && screen.y + screen.height >= cam.y + cam.height
    {
        return None;
    }
    Some(PictureCrop {
        x: cam.x,
        y: cam.y,
        width: cam.width,
        height: cam.height,
    })
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_legacy_reserve(
    scene: Option<PictureScene>,
    has_camera: bool,
    original: Option<RecordingTracks>,
    top: bool,
) -> Position {
    let sides = |(left, width)| {
        if left {
            Position { x: width, y: 0. }
        } else {
            Position { x: 0., y: width }
        }
    };
    if let Some(scene) = scene {
        let cam = &scene.camera;
        let band = if top { 0.13 } else { 0.87 };
        let screen = &scene.screen;
        if cam.visible
            && has_camera
            && cam.width < 0.8
            && cam.y <= band
            && cam.y + cam.height >= band
            && !(scene.front == PictureSource::Screen
                && screen.visible
                && screen.x <= cam.x
                && screen.x + screen.width >= cam.x + cam.width
                && screen.y <= band
                && screen.y + screen.height >= band)
        {
            return sides(camera_reserve(&PictureCrop {
                x: cam.x,
                y: cam.y,
                width: cam.width,
                height: cam.height,
            }));
        }
    } else if let Some((left, at_top, width)) = original.and_then(bubble_info)
        && at_top == top
    {
        return sides((left, width));
    }
    Position { x: 0., y: 0. }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_safe_rect(
    canvas: CaptionCanvas,
    position_y: f64,
    camera: Option<PictureCrop>,
    bubble: Option<RecordingTracks>,
) -> PictureCrop {
    let CaptionCanvas {
        width: w,
        height: h,
    } = canvas;
    let (mx, my) = if h > w { (0.08, 0.14) } else { (0.05, 0.07) };
    let mut safe = PictureCrop {
        x: w * mx,
        y: h * my,
        width: w * (1. - 2. * mx),
        height: h * (1. - 2. * my),
    };
    let reserved = if let Some(camera) = camera {
        (camera.y - 0.06 <= position_y && position_y <= camera.y + camera.height + 0.06)
            .then(|| camera_reserve(&camera))
    } else {
        bubble
            .and_then(bubble_info)
            .and_then(|(left, top, reserve)| {
                let distance = if top { position_y } else { 1. - position_y };
                (distance * h < reserve * w + h * 0.12).then_some((left, reserve))
            })
    };
    if let Some((left, reserve)) = reserved {
        if left {
            safe.x += w * reserve;
        }
        safe.width -= w * reserve;
    }
    safe
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_ink_anchor(
    canvas: CaptionCanvas,
    position: Position,
    safe: PictureCrop,
    ink: PictureCrop,
) -> Position {
    let anchor = |axis: f64, desired: f64, start: f64, width: f64, origin: f64, measured: f64| {
        let center = (desired * axis)
            .max(start + measured / 2.)
            .min(start + width - measured / 2.);
        (axis / 2. + center - (origin + measured / 2.)).round()
    };
    Position {
        x: anchor(
            canvas.width,
            position.x,
            safe.x,
            safe.width,
            ink.x,
            ink.width,
        ),
        y: anchor(
            canvas.height,
            position.y,
            safe.y,
            safe.height,
            ink.y,
            ink.height,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portrait_caption_avoids_nearby_camera_and_preserves_the_other_edge() {
        let canvas = caption_visual_canvas(720., 1280., true);
        let camera = PictureCrop {
            x: 0.02,
            y: 0.78,
            width: 0.25,
            height: 0.2,
        };
        let safe = caption_safe_rect(canvas, 0.85, Some(camera.clone()), None);
        let outside = caption_safe_rect(canvas, 0.3, Some(camera), None);
        assert!((safe.x - outside.x - 720. * 0.29).abs() < 1e-9);
        assert!((safe.x + safe.width - outside.x - outside.width).abs() < 1e-9);
        let ink = PictureCrop {
            x: 250.,
            y: 600.,
            width: 220.,
            height: 80.,
        };
        let origin = caption_ink_anchor(canvas, Position { x: 0., y: 0.85 }, safe.clone(), ink);
        assert_eq!(origin.x, (safe.x + 110.).round());
    }
}

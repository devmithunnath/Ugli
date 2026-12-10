//! Sample a recording layout in take-local time, including through cuts and segment boundaries.
use super::recording_layout::{
    PictureCrop, PictureLayer, PictureLayout, PictureRange, PictureScene, RecordingPictureEdits,
    interpolate_picture_scene,
};
use crate::time::FLICKS_PER_SECOND;

#[derive(Clone)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct LayoutTween {
    pub from: PictureScene,
    pub to: PictureScene,
    pub range: PictureRange,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn sample_layout_tween(tween: &LayoutTween, at: i64) -> PictureScene {
    let t = (at - tween.range.start) as f64 / (tween.range.end - tween.range.start).max(1) as f64;
    interpolate_picture_scene(&tween.from, &tween.to, t)
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct RecordedSceneSpan {
    pub range: PictureRange,
    pub scene: PictureScene,
    pub tween: Option<LayoutTween>,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn recorded_scene_spans(
    edits: &RecordingPictureEdits,
    range: PictureRange,
    portrait: bool,
) -> Vec<RecordedSceneSpan> {
    let scene = |layout: &PictureLayout| {
        if portrait {
            layout.portrait.clone()
        } else {
            layout.landscape.clone()
        }
    };
    let mut bounds = vec![range.start, range.end];
    for s in &edits.sections {
        let stop = s
            .range
            .start
            .saturating_add(i64::from(s.transition_ms) * (FLICKS_PER_SECOND / 1000))
            .min(s.range.end);
        bounds.extend(
            [s.range.start, stop, s.range.end]
                .into_iter()
                .filter(|v| range.start < *v && *v < range.end),
        );
    }
    bounds.sort_unstable();
    bounds.dedup();
    bounds
        .windows(2)
        .filter_map(|pair| {
            let (a, b) = (pair[0], pair[1]);
            let section = edits
                .sections
                .iter()
                .position(|s| s.range.start <= a && a < s.range.end);
            let target = section
                .map(|i| &edits.sections[i].layout)
                .or(edits.default_layout.as_ref())?;
            let tween = section.and_then(|i| {
                let s = &edits.sections[i];
                let end = s
                    .range
                    .start
                    .saturating_add(i64::from(s.transition_ms) * (FLICKS_PER_SECOND / 1000))
                    .min(s.range.end);
                if a >= end {
                    return None;
                }
                let previous = i
                    .checked_sub(1)
                    .and_then(|j| edits.sections.get(j))
                    .filter(|p| p.range.end == s.range.start)
                    .map(|p| &p.layout)
                    .or(edits.default_layout.as_ref())?;
                Some(LayoutTween {
                    from: scene(previous),
                    to: scene(target),
                    range: PictureRange {
                        start: s.range.start,
                        end,
                    },
                })
            });
            Some(RecordedSceneSpan {
                range: PictureRange { start: a, end: b },
                scene: tween
                    .as_ref()
                    .map_or_else(|| scene(target), |t| sample_layout_tween(t, a)),
                tween,
            })
        })
        .collect()
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PicturePlacement {
    pub full: PictureCrop,
    pub visible: PictureCrop,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn place_picture_layer(
    layer: &PictureLayer,
    box_rect: PictureCrop,
    source_width: f64,
    source_height: f64,
) -> PicturePlacement {
    let region = layer.crop.clone().unwrap_or(PictureCrop {
        x: 0.,
        y: 0.,
        width: 1.,
        height: 1.,
    });
    let sx = box_rect.width / (source_width * region.width);
    let sy = box_rect.height / (source_height * region.height);
    let scale = if layer.fill { sx.max(sy) } else { sx.min(sy) };
    let w = source_width * scale;
    let h = source_height * scale;
    let x = box_rect.x + (box_rect.width - w * region.width) / 2.;
    let y = box_rect.y + (box_rect.height - h * region.height) / 2.;
    let vx = x.max(box_rect.x);
    let vy = y.max(box_rect.y);
    PicturePlacement {
        full: PictureCrop {
            x: x - region.x * w,
            y: y - region.y * h,
            width: w,
            height: h,
        },
        visible: PictureCrop {
            x: vx,
            y: vy,
            width: ((x + w * region.width).min(box_rect.x + box_rect.width) - vx).max(0.),
            height: ((y + h * region.height).min(box_rect.y + box_rect.height) - vy).max(0.),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::recording_layout::{PictureSection, PipCorner};
    #[test]
    fn transition_keeps_original_phase_when_a_cut_or_capture_segment_starts_halfway_through() {
        let before = PictureLayout::preset_pip_corner(PipCorner::BottomLeft);
        let after = PictureLayout::preset_pip_corner(PipCorner::BottomRight);
        let sec = FLICKS_PER_SECOND;
        let edits = RecordingPictureEdits {
            source_id: "test".into(),
            default_layout: Some(before.clone()),
            sections: vec![PictureSection {
                range: PictureRange {
                    start: sec,
                    end: 3 * sec,
                },
                layout: after.clone(),
                transition_ms: 1000,
            }],
        };
        let spans = recorded_scene_spans(
            &edits,
            PictureRange {
                start: sec + sec / 2,
                end: 3 * sec,
            },
            false,
        );
        assert_eq!(spans.len(), 2);
        let expected = (before.landscape.camera.x + after.landscape.camera.x) / 2.;
        assert!((spans[0].scene.camera.x - expected).abs() < 1e-9);
        assert_eq!(spans[1].scene, after.landscape);
        assert!(spans[1].tween.is_none());
    }
}

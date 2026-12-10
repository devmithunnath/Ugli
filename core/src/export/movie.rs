//! Immutable output decisions taken from one committed edit.
pub mod audio;
pub mod geometry;
pub mod picture;
pub(crate) mod publication;
use crate::{
    api::dto::KeptRecord,
    model::overlay::{MaskEffect, RedactionMask},
    time::FLICKS_PER_SECOND,
};
pub use picture::MoviePixels;

#[derive(Default)]
#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct MovieRenderPlan {
    pub(crate) facts: Option<FrozenMovie>,
    pub(crate) overlays: Vec<crate::model::overlay::MediaOverlay>,
    pub(crate) grades: Vec<crate::model::color::ColorGrade>,
    pub(crate) zooms: Vec<crate::model::zoom::ZoomSection>,
    pub(crate) transitions: Vec<crate::model::transition::ClipTransition>,
    pub(crate) audio_mix: crate::model::audio_mix::AudioMixSettings,
    pub(crate) voice: crate::model::audio_mix::VoicePolishSettings,
    pub(crate) music: Option<crate::model::audio_mix::MusicTrack>,
    pub(crate) has_active_a2_audio: bool,
    pub(crate) speech_spans: Vec<audio::SpeechSpanSec>,
    pub(crate) masks: Vec<RedactionMask>,
    pub(crate) telemetry:
        std::collections::HashMap<String, crate::recording::telemetry::MouseTelemetryTrack>,
    pub(crate) cursor: crate::model::zoom::CursorStyle,
    pub(crate) speed_segments: Vec<crate::model::speed::ClipSpeedSegment>,
    pub(crate) clip_transforms: Vec<crate::model::transform::V1ClipTransform>,
    pub(crate) reframe_tracks: Vec<crate::media::face_onnx::SourceReframeTrack>,
    pub(crate) clip_vfx_stacks: Vec<crate::model::vfx::ClipVfxStack>,
    pub(crate) graphic_assets: Vec<crate::model::graphic::GraphicAsset>,
}

impl MovieRenderPlan {
    /// Construct a minimal render plan with transitions for integration testing.
    pub fn for_test_transitions(
        transitions: Vec<crate::model::transition::ClipTransition>,
    ) -> Self {
        Self {
            transitions,
            ..Default::default()
        }
    }

    /// Construct a minimal render plan with overlays for integration testing.
    pub fn for_test_overlays(overlays: Vec<crate::model::overlay::MediaOverlay>) -> Self {
        Self {
            overlays,
            ..Default::default()
        }
    }

    /// Construct a minimal render plan with zoom sections for integration testing.
    pub fn for_test_zooms(zooms: Vec<crate::model::zoom::ZoomSection>) -> Self {
        Self {
            zooms,
            ..Default::default()
        }
    }
}

pub(crate) struct FrozenMovie {
    sources: Vec<crate::model::source::Source>,
    summary: Result<super::ExportSummary, super::ExportError>,
    version: Option<String>,
}

impl FrozenMovie {
    pub(crate) fn new(doc: &crate::project::Document, revision: u64) -> Self {
        let sources = doc.project.sources();
        let summary = crate::cutlist::kept::kept_ranges_for_project(&doc.project, &doc.cuts)
            .map_err(|_| super::ExportError::InvalidEdit)
            .and_then(|kept| {
                let duration = kept
                    .iter()
                    .try_fold(0i64, |sum, k| {
                        let d = crate::model::speed::speed_adjusted_duration_flicks(
                            &k.source_id.as_uuid().to_string(),
                            k.range.start().0,
                            k.range.end().0,
                            &doc.project.speed_segments,
                        );
                        sum.checked_add(d)
                    })
                    .ok_or(super::ExportError::InvalidEdit)?;
                super::delivery_summary(
                    doc,
                    revision,
                    duration,
                    kept.len()
                        .try_into()
                        .map_err(|_| super::ExportError::InvalidEdit)?,
                )
            });
        Self {
            sources: sources.to_vec(),
            summary,
            version: doc.project.active_version_id.clone(),
        }
    }
}
#[cfg_attr(feature = "ffi", uniffi::export)]
impl MovieRenderPlan {
    pub fn delivery_summary(&self) -> Result<super::ExportSummary, super::ExportError> {
        self.facts
            .as_ref()
            .ok_or(super::ExportError::InvalidEdit)?
            .summary
            .clone()
    }

    pub fn sequence_version(&self) -> Option<String> {
        self.facts.as_ref()?.version.clone()
    }

    pub fn verify_frozen_sources(&self) -> Result<(), super::ExportError> {
        let facts = self.facts.as_ref().ok_or(super::ExportError::InvalidEdit)?;
        if facts.sources.iter().all(crate::project::relink::available) {
            Ok(())
        } else {
            Err(super::ExportError::MediaUnavailable)
        }
    }

    /// FFmpeg accepts a chain with anonymous input and output pads. All internal
    /// labels are generated from indices. User-supplied IDs never enter the graph.
    pub fn redaction_filters(
        &self,
        span: KeptRecord,
        segment: u32,
        width: u32,
        height: u32,
        fps: f64,
    ) -> Result<String, super::ExportError> {
        if width == 0
            || height == 0
            || !fps.is_finite()
            || fps <= 0.
            || span.end_flicks <= span.start_flicks
        {
            return Err(super::ExportError::InvalidEdit);
        }
        let mut filters = Vec::new();
        for (i, mask) in self
            .masks
            .iter()
            .enumerate()
            .filter(|(_, m)| m.source_id == span.source_id)
        {
            let start = mask.start_flicks.max(span.start_flicks);
            let end = mask.end_flicks.min(span.end_flicks);
            if start >= end {
                continue;
            }
            let frame = |at: i64| {
                (((at - span.start_flicks) as f64 * fps / FLICKS_PER_SECOND as f64) - 1e-9).ceil()
                    as i64
            };
            let first = frame(start);
            let stop = frame(end);
            if first >= stop {
                continue;
            }
            let w = f64::from(width);
            let h = f64::from(height);
            let half_w = mask.width * w * 0.5;
            let half_h = mask.height * h * 0.5;
            let cx = mask.x * w + half_w;
            let cy = mask.y * h + half_h;
            let r = (half_w.min(half_h) * 2.0) * mask.corner_radius;
            // X and W are in the current plane. Convert to full canvas pixels
            // so the same rounded rectangle covers the luma and chroma planes.
            let dx = format!("max(abs((X+0.5)*{width}/W-{cx})-{}+{r},0)", half_w);
            let dy = format!("max(abs((Y+0.5)*{height}/H-{cy})-{}+{r},0)", half_h);
            let inside = format!("lte(hypot({dx},{dy}),{r})");
            let (effect, result) = match mask.effect {
                MaskEffect::Blur => (format!("gblur=sigma={}", mask.strength), "B,A"),
                MaskEffect::Pixelate => {
                    let size = mask.strength.round().max(2.0);
                    (format!("pixelize=w={size}:h={size}"), "B,A")
                }
                MaskEffect::Spotlight => (
                    format!("drawbox=w=iw:h=ih:t=fill:color=black@{}", mask.dim_opacity),
                    "A,B",
                ),
            };
            let tag = format!("mask{segment}_{i}");
            filters.push(format!("split[{tag}base][{tag}in];[{tag}in]{effect}[{tag}fx];[{tag}base][{tag}fx]blend=all_expr='if({inside},{result})':enable='between(n,{first},{})'",stop-1));
        }
        Ok(filters.join(","))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, process::Command};

    #[test]
    fn decoded_masks_respect_source_local_time_and_canvas_region() {
        let ffmpeg = crate::media::locate::MediaTools::locate(Path::new(""), None)
            .expect("FFmpeg on PATH")
            .ffmpeg;
        let decode = |chain: &str| {
            let result = Command::new(&ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=s=64x48:r=10:d=1",
                    "-filter_complex",
                    chain,
                    "-map",
                    "[out]",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "gray",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            result.stdout
        };
        let original = decode("[0:v]null[out]");
        let span = KeptRecord {
            source_id: "source".into(),
            start_flicks: FLICKS_PER_SECOND,
            end_flicks: 2 * FLICKS_PER_SECOND,
            instance_id: None,
        };
        for effect in [
            MaskEffect::Blur,
            MaskEffect::Pixelate,
            MaskEffect::Spotlight,
        ] {
            let mask = RedactionMask {
                id: "region".into(),
                source_id: "source".into(),
                effect,
                start_flicks: FLICKS_PER_SECOND * 12 / 10,
                end_flicks: FLICKS_PER_SECOND * 17 / 10,
                x: 0.25,
                y: 0.25,
                width: 0.5,
                height: 0.5,
                corner_radius: 0.1,
                strength: 12.0,
                dim_opacity: 0.7,
            };
            let plan = MovieRenderPlan {
                masks: vec![mask],
                ..Default::default()
            };
            let graph = plan
                .redaction_filters(span.clone(), 0, 64, 48, 10.)
                .unwrap();
            let actual = decode(&format!("[0:v]{graph}[out]"));
            assert_eq!(original.len(), actual.len());
            for (frame, (a, b)) in original
                .as_chunks::<{ 64 * 48 }>()
                .0
                .iter()
                .zip(actual.as_chunks::<{ 64 * 48 }>().0)
                .enumerate()
            {
                if (2..7).contains(&frame) {
                    assert_ne!(a, b, "frame {frame} should change for {effect:?}");
                    if effect == MaskEffect::Spotlight {
                        assert_eq!(a[24 * 64 + 32], b[24 * 64 + 32]);
                    } else {
                        assert_eq!(&a[..64], &b[..64]);
                    }
                } else {
                    assert_eq!(a, b, "frame {frame} outside mask");
                }
            }
        }
    }
}

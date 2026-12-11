//! 4K 60fps VideoToolbox hardware export, 10-bit HDR preservation & social presets (PRO-06).
use crate::{model::project::ProjectCanvas, project::Document};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportPresetId {
    Youtube4k60,
    Social1080p,
    ShortsReels9x16,
    Hdr10Bit4k60,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportColorSpace {
    SdrRec709,
    Hdr10Pq,
    HdrHlg,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPresetSpec {
    pub id: ExportPresetId,
    pub name: String,
    pub description: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_codec: String,
    pub pixel_format: String,
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    pub color_space: ExportColorSpace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_fourcc: Option<String>,
}

impl ExportPresetSpec {
    pub fn builtin_presets() -> Vec<Self> {
        let apple = cfg!(target_os = "macos");
        let h264 = if apple {
            "h264_videotoolbox".to_owned()
        } else {
            crate::media::locate::MediaTools::locate(std::path::Path::new(""), None)
                .map(|tools| crate::export::runner::probe_best_h264_encoder(&tools.ffmpeg).codec)
                .unwrap_or_else(|_| "libx264".to_owned())
        };
        vec![
            Self {
                id: ExportPresetId::Youtube4k60,
                name: "YouTube 4K 60fps".into(),
                description: "Crisp 3840×2160 60fps H.264 MP4 for YouTube & demos.".into(),
                width: 3840,
                height: 2160,
                fps: 60,
                video_codec: h264.clone(),
                pixel_format: "yuv420p".into(),
                video_bitrate_kbps: 35_000,
                audio_bitrate_kbps: 256,
                color_space: ExportColorSpace::SdrRec709,
                tag_fourcc: Some("avc1".into()),
            },
            Self {
                id: ExportPresetId::Social1080p,
                name: "Social 1080p".into(),
                description: "Fast-uploading 1920×1080 30fps H.264 MP4 for X, LinkedIn, and web.".into(),
                width: 1920,
                height: 1080,
                fps: 30,
                video_codec: h264.clone(),
                pixel_format: "yuv420p".into(),
                video_bitrate_kbps: 10_000,
                audio_bitrate_kbps: 192,
                color_space: ExportColorSpace::SdrRec709,
                tag_fourcc: Some("avc1".into()),
            },
            Self {
                id: ExportPresetId::ShortsReels9x16,
                name: "Shorts / Reels 9:16".into(),
                description: "Vertical 1080×1920 60fps MP4 tailored for YouTube Shorts, Reels, and TikTok.".into(),
                width: 1080,
                height: 1920,
                fps: 60,
                video_codec: h264.clone(),
                pixel_format: "yuv420p".into(),
                video_bitrate_kbps: 14_000,
                audio_bitrate_kbps: 192,
                color_space: ExportColorSpace::SdrRec709,
                tag_fourcc: Some("avc1".into()),
            },
            Self {
                id: ExportPresetId::Hdr10Bit4k60,
                name: "4K 60fps 10-bit HDR".into(),
                description: "10-bit HEVC (hvc1) preserving Rec.2020 HDR color from iPhone & Mac HDR captures.".into(),
                width: 3840,
                height: 2160,
                fps: 60,
                video_codec: if apple { "hevc_videotoolbox" } else { "libx265" }.into(),
                pixel_format: if apple { "p010le" } else { "yuv420p10le" }.into(),
                video_bitrate_kbps: 40_000,
                audio_bitrate_kbps: 256,
                color_space: ExportColorSpace::Hdr10Pq,
                tag_fourcc: Some("hvc1".into()),
            },
        ]
    }

    pub fn by_id(id: ExportPresetId) -> Self {
        Self::builtin_presets()
            .into_iter()
            .find(|p| p.id == id)
            .expect("built-in export preset")
    }

    /// Build LGPL VideoToolbox FFmpeg encoding arguments preserving color metadata.
    pub fn ffmpeg_encode_args(&self) -> Vec<String> {
        let mut args = vec![
            "-c:v".into(),
            self.video_codec.clone(),
            "-b:v".into(),
            format!("{}k", self.video_bitrate_kbps),
            "-r".into(),
            self.fps.to_string(),
            "-pix_fmt".into(),
            self.pixel_format.clone(),
        ];
        if let Some(tag) = &self.tag_fourcc {
            args.push("-tag:v".into());
            args.push(tag.clone());
        }
        match self.color_space {
            ExportColorSpace::SdrRec709 => {
                args.extend([
                    "-color_primaries".into(),
                    "bt709".into(),
                    "-color_trc".into(),
                    "bt709".into(),
                    "-colorspace".into(),
                    "bt709".into(),
                ]);
            }
            ExportColorSpace::Hdr10Pq => {
                args.extend([
                    "-profile:v".into(),
                    "main10".into(),
                    "-color_primaries".into(),
                    "bt2020".into(),
                    "-color_trc".into(),
                    "smpte2084".into(),
                    "-colorspace".into(),
                    "bt2020nc".into(),
                ]);
            }
            ExportColorSpace::HdrHlg => {
                args.extend([
                    "-profile:v".into(),
                    "main10".into(),
                    "-color_primaries".into(),
                    "bt2020".into(),
                    "-color_trc".into(),
                    "arib-std-b67".into(),
                    "-colorspace".into(),
                    "bt2020nc".into(),
                ]);
            }
        }
        args.extend([
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            format!("{}k", self.audio_bitrate_kbps),
            "-movflags".into(),
            "+faststart".into(),
        ]);
        args
    }
}

/// Recommend the best hardware export preset based on project canvas, resolution, and HDR sources.
pub fn recommend_preset_for_project(doc: &Document) -> ExportPresetId {
    if doc.project.canvas == ProjectCanvas::Vertical9x16 {
        return ExportPresetId::ShortsReels9x16;
    }
    let included: Vec<_> = doc
        .project
        .sources()
        .iter()
        .filter(|s| !doc.cuts.excluded_sources().contains(&s.id))
        .collect();
    if included.iter().any(|s| s.is_hdr) {
        return ExportPresetId::Hdr10Bit4k60;
    }
    if included.iter().any(|s| s.display_width >= 2560) {
        return ExportPresetId::Youtube4k60;
    }
    ExportPresetId::Social1080p
}

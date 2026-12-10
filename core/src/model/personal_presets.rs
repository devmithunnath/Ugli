//! Personal layout presets retain the original preferences wire format so older Mac builds can read them.
use super::recording_layout::{
    PictureCrop, PictureLayer, PictureLayout, PictureScene, PictureSource,
};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PersonalPicturePreset {
    pub name: String,
    pub layout: PictureLayout,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredPreset {
    name: String,
    #[serde(default)]
    explicit_canvases: u8,
    front: [bool; 2],
    layers: [Vec<f64>; 4],
}
impl StoredPreset {
    fn decode(self) -> Option<PersonalPicturePreset> {
        let read = |i: usize| {
            let p = &self.layers[i];
            if !matches!(p.len(), 8 | 12) || !(0.0..=3.).contains(&p[7]) || p[7].fract() != 0. {
                return None;
            }
            Some(PictureLayer {
                x: p[0],
                y: p[1],
                width: p[2],
                height: p[3],
                radius: p[4],
                visible: p[5] == 1.,
                fill: p[6] == 1.,
                quarter_turns: p[7] as u8,
                crop: (p.len() == 12).then(|| PictureCrop {
                    x: p[8],
                    y: p[9],
                    width: p[10],
                    height: p[11],
                }),
            })
        };
        let scene = |i: usize| {
            Some(PictureScene {
                screen: read(2 * i)?,
                camera: read(2 * i + 1)?,
                front: if self.front[i] {
                    PictureSource::Camera
                } else {
                    PictureSource::Screen
                },
            })
        };
        let layout = PictureLayout {
            explicit_canvases: self.explicit_canvases,
            landscape: scene(0)?,
            portrait: scene(1)?,
        };
        layout.valid().then_some(PersonalPicturePreset {
            name: self.name,
            layout,
        })
    }
    fn encode(name: String, l: PictureLayout) -> Self {
        let values = |p: &PictureLayer| {
            let mut row = vec![
                p.x,
                p.y,
                p.width,
                p.height,
                p.radius,
                f64::from(u8::from(p.visible)),
                f64::from(u8::from(p.fill)),
                f64::from(p.quarter_turns),
            ];
            if let Some(c) = &p.crop {
                row.extend([c.x, c.y, c.width, c.height]);
            }
            row
        };
        Self {
            name,
            explicit_canvases: l.explicit_canvases,
            front: [
                l.landscape.front == PictureSource::Camera,
                l.portrait.front == PictureSource::Camera,
            ],
            layers: [
                values(&l.landscape.screen),
                values(&l.landscape.camera),
                values(&l.portrait.screen),
                values(&l.portrait.camera),
            ],
        }
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn personal_picture_presets(data: Vec<u8>) -> Vec<PersonalPicturePreset> {
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&data).unwrap_or_default();
    rows.into_iter()
        .filter_map(|row| serde_json::from_value::<StoredPreset>(row).ok()?.decode())
        .collect()
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn personal_preset_name_issue(name: &str, reserved: Vec<String>) -> Option<String> {
    let label = name.trim();
    if label.is_empty() {
        return Some("Enter a name.".into());
    }
    if label.graphemes(true).count() > 36 {
        return Some("Use 36 characters or fewer.".into());
    }
    reserved
        .iter()
        .any(|n| n.to_lowercase() == label.to_lowercase())
        .then(|| "Choose a different name.".into())
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn append_personal_picture_preset(
    data: Vec<u8>,
    name: String,
    layout: PictureLayout,
    reserved: Vec<String>,
) -> Option<Vec<u8>> {
    let mut rows: Vec<serde_json::Value> = serde_json::from_slice(&data).ok()?;
    let mut reserved = reserved;
    reserved.extend(
        rows.iter()
            .filter_map(|r| r.get("name")?.as_str().map(str::to_owned)),
    );
    if personal_preset_name_issue(&name, reserved).is_some() || !layout.valid() {
        return None;
    }
    rows.push(serde_json::to_value(StoredPreset::encode(name.trim().to_owned(), layout)).ok()?);
    serde_json::to_vec(&rows).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn personal_presets_preserve_legacy_fields_and_unrecognized_entries() {
        use crate::model::recording_layout::PipCorner;
        let layout = PictureLayout::preset_pip_corner(PipCorner::BottomRight);
        let data = append_personal_picture_preset(
            br#"[{"future":"keep"}]"#.to_vec(),
            " Camera ".into(),
            layout.clone(),
            vec![],
        )
        .unwrap();
        let raw: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(raw[0]["future"], "keep");
        assert_eq!(raw[1]["layers"].as_array().unwrap().len(), 4);
        let decoded = personal_picture_presets(data.clone());
        assert_eq!(decoded[0].layout, layout);
        assert!(append_personal_picture_preset(data, "CAMERA".into(), layout, vec![]).is_none());
    }
}

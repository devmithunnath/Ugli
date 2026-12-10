//! Inspector recipes resolve to ordinary, editable source geometry on both canvases.
use super::recording_layout::{PictureLayer, PictureLayout, PictureScene, PictureSource};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum RecordingLook {
    StackedDemo,
    ScreenInset,
    Presenter,
    PresenterExample,
    ScreenOnly,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn resolve_recording_look(
    look: RecordingLook,
    screen_aspect: f64,
    camera_aspect: f64,
    screen_share: u8,
    swapped: bool,
    framed: bool,
) -> Option<PictureLayout> {
    if !(30..=75).contains(&screen_share)
        || [screen_aspect, camera_aspect]
            .iter()
            .any(|a| !a.is_finite() || *a <= 0.0)
    {
        return None;
    }
    fn layer(x: f64, y: f64, width: f64, height: f64) -> PictureLayer {
        PictureLayer {
            x,
            y,
            width,
            height,
            crop: None,
            radius: 0.0,
            visible: true,
            fill: true,
            quarter_turns: 0,
        }
    }
    fn fit(mut box_: PictureLayer, aspect: f64, canvas: f64) -> PictureLayer {
        let w = box_.width.min(box_.height * aspect / canvas);
        let h = w * canvas / aspect;
        box_.x += (box_.width - w) / 2.0;
        box_.y += (box_.height - h) / 2.0;
        box_.width = w;
        box_.height = h;
        box_.fill = false;
        box_
    }
    let scene = |portrait| {
        let canvas = if portrait { 9.0 / 16.0 } else { 16.0 / 9.0 };
        let full = layer(0.0, 0.0, 1.0, 1.0);
        let mut screen = fit(full.clone(), screen_aspect, canvas);
        let mut camera = full.clone();
        let mut front = PictureSource::Camera;
        match look {
            RecordingLook::StackedDemo => {
                let share = f64::from(screen_share) / 100.0;
                let start = if swapped { 1.0 - share } else { 0.0 };
                let rest = if swapped { 0.0 } else { share };
                let slot = if portrait {
                    camera = layer(0.0, rest, 1.0, 1.0 - share);
                    layer(0.0, start, 1.0, share)
                } else {
                    camera = layer(rest, 0.0, 1.0 - share, 1.0);
                    layer(start, 0.0, share, 1.0)
                };
                screen = fit(slot, screen_aspect, canvas);
            }
            RecordingLook::ScreenInset | RecordingLook::ScreenOnly => {
                if portrait && look == RecordingLook::ScreenInset {
                    screen.y = 0.14_f64.min(1.0 - screen.height);
                }
                let width = if portrait { 0.36 } else { 0.19 };
                camera = fit(layer(0.0, 0.0, width, 0.45), camera_aspect, canvas);
                camera.x =
                    (screen.x + screen.width - camera.width - if portrait { 0.04 } else { 0.025 })
                        .max(0.0);
                camera.y = (screen.y + screen.height
                    - camera.height
                    - if portrait { 0.015 } else { 0.035 })
                .max(0.0);
                camera.visible = look == RecordingLook::ScreenInset;
            }
            RecordingLook::Presenter | RecordingLook::PresenterExample => {
                if look == RecordingLook::Presenter && framed {
                    camera = fit(layer(0.06, 0.06, 0.88, 0.88), camera_aspect, canvas);
                    camera.radius = 0.04;
                }
                screen.visible = look == RecordingLook::PresenterExample;
                if screen.visible {
                    front = PictureSource::Screen;
                    screen = fit(
                        layer(0.065, 0.07, if portrait { 0.77 } else { 0.40 }, 0.86),
                        screen_aspect,
                        canvas,
                    );
                    screen.x = 0.065;
                    screen.y = 0.07;
                    screen.radius = 0.045;
                }
            }
        }
        PictureScene {
            screen,
            camera,
            front,
        }
    };
    let layout = PictureLayout {
        explicit_canvases: 0,
        landscape: scene(false),
        portrait: scene(true),
    };
    layout.valid().then_some(layout)
}

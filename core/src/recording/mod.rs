//! Layout and telemetry for editing existing multitrack recordings.
pub mod post_stop;
pub mod telemetry;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum RecordingLayout {
    Both,
    ScreenOnly,
    CameraOnly,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum BubbleCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum BubbleSize {
    Small,
    Medium,
    Large,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct RecordingFraming {
    pub screen_aspect: f64,
    pub camera_aspect: f64,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct RecordingTracks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub framing: Option<RecordingFraming>,
    pub layout: RecordingLayout,
    pub corner: BubbleCorner,
    pub size: BubbleSize,
    pub camera: bool,
    pub microphone: bool,
}

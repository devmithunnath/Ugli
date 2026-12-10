//! Pure-Rust cross-platform rasterizers for SVG / `Lucide` (`ISC`) icons, native vector Lottie
//! shapes (`CRE-08a`, `GFX-10`), `TimedText` overlays (`LITE-07a`, `CRE-08b`), branded `SlateClip`s,
//! and `MotionScene` v2 overlays (`LITE-08`).

pub mod lottie_svg;
pub mod motion;
pub mod slate;
pub mod timed_text;

pub use lottie_svg::{
    LottieEngineRoute, LucideIconEntry, LucideRasterOptions, MAX_LOTTIE_JSON_BYTES, MAX_SVG_BYTES,
    MAX_VECTOR_RASTER_DIM, RasterizedVectorFrame, build_lucide_svg_document, bundled_lucide_icons,
    find_lucide_icon, inspect_lottie_capability, load_lucide_icons_from_dir,
    render_lottie_frame_rgba, render_lucide_icon_rgba, render_svg_file_rgba, render_svg_rgba,
    sanitize_and_validate_svg,
};
pub use motion::{
    ExportedMotionTrack, MAX_MOTION_ASSET_BYTES, MotionFrameFormat, RasterizedMotionFrame,
    evaluate_layer_freeze_hold_pose, evaluate_layer_pose, export_freeze_motion_track_ffconcat,
    export_motion_track_ffconcat, framed_animation_for_source, render_motion_frame_rgba,
};
pub use slate::{
    MAX_SLATE_RASTER_DIM, RasterizedSlateFrame, render_slate_rgba, write_branded_slate_pam,
    write_branded_slate_png, write_rgba_pam, write_rgba_png,
};
pub use timed_text::{
    EvaluatedTimedTextMotion, MotionsmithEasing, RasterizedTimedTextCard, RasterizedTimedTextFrame,
    TextAnimationPreset, builtin_text_animation_presets, canonical_text_animation_id,
    evaluate_closed_form_spring, evaluate_cubic_bezier, evaluate_decaying_bounce_offset,
    evaluate_timed_text_motion, find_text_animation_preset, render_timed_text_card_rgba,
    render_timed_text_frame_rgba,
};

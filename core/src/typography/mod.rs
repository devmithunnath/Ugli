//! Cross-platform offline `SIL OFL-1.1` typography, 4-surface font loader, `.notdef` glyph guard,
//! and pure-Rust `cosmic-text` + `tiny-skia` text shaping & rasterization (`CRE-07`).

pub mod fonts;

pub use fonts::{
    BundledFontFace, BundledFontFamily, MAX_CUSTOM_FONT_BYTES, MAX_TTC_COLLECTION_FACES,
    RasterizedTextBuffer, ShapedTextMetrics, TextRasterRequest, ass_font_face_for_caption,
    build_isolated_font_system, bundled_creator_font_families, bundled_font_families,
    canonical_font_family_name, canonical_font_id, canonical_static_font_id,
    escape_ffmpeg_filter_path, find_bundled_font, generate_hyperframes_fonts_css,
    is_allowed_caption_font, libass_fonts_dir, rasterize_text_rgba, resolve_bundled_font_asset,
    shape_and_measure_text, validate_custom_font_bytes, validate_custom_font_file,
};

//! Zero-browser pure-Rust vector fast-path (`CRE-08a`, `GFX-10`):
//! 1. Bundled `Lucide` (`ISC`, `2,181` icons) offline registry, stroke/fill/badge/stroke-draw customizer & `resvg` rasterizer.
//! 2. Offline SVG XML security sanitizer (`roxmltree` DOM inspection blocking XXE, `<script>`, `<foreignObject>`,
//!    `on*` handlers, `@import`, and external `href`/`url(...)`) + isolated `usvg`/`resvg` rasterizer using
//!    Ugli's bundled `SIL OFL-1.1` fonts (`0` host system font scans, `0` `memmap2` file locks, `0` network I/O).
//! 3. Pure-Rust Bodymovin/Lottie `.json` capability router & keyframed vector shape renderer onto `tiny_skia::Pixmap`,
//!    emitting straight-alpha (`demultiply()`) RGBA8, `.pam` (`RGB_ALPHA`), and `.png` frames while automatically
//!    routing complex After Effects compositions (precomps, mattes, masks, 3D, filters, gradients) to
//!    `LottieEngineRoute::HyperFramesDotLottie` and rejecting JS expressions or remote asset URLs.

use crate::settings::paths::OsPaths;
use crate::typography::bundled_font_families;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STD};
use image::{ImageEncoder, ImageReader, RgbaImage, codecs::png::PngEncoder};
use resvg::usvg;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, StrokeDash, Transform,
};

/// Maximum permitted raw `.svg` payload (`4 MiB`).
pub const MAX_SVG_BYTES: usize = 4 * 1024 * 1024;

/// Maximum permitted raw `.json` Lottie payload (`16 MiB`).
pub const MAX_LOTTIE_JSON_BYTES: usize = 16 * 1024 * 1024;

/// Maximum permitted raster width or height (`4096 px`).
pub const MAX_VECTOR_RASTER_DIM: u32 = 4096;

/// Maximum permitted XML DOM nodes in a sanitized `.svg`.
const MAX_SVG_DOM_NODES: usize = 25_000;

/// Maximum permitted `<use>` clone references in an `.svg` (defends against exponential `<use>` expansion bombs).
const MAX_SVG_USE_ELEMENTS: usize = 128;

/// Straight-alpha (unassociated) RGBA8 frame ready for Rec.709 FFmpeg `alpha=straight` compositing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterizedVectorFrame {
    pub width: u32,
    pub height: u32,
    pub straight_rgba: Vec<u8>,
}

impl RasterizedVectorFrame {
    pub fn from_premultiplied_pixmap(pixmap: &Pixmap) -> Self {
        let pixels = pixmap.pixels();
        let mut straight_rgba = Vec::with_capacity(pixels.len() * 4);
        for px in pixels {
            let c = px.demultiply();
            straight_rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
        }
        Self {
            width: pixmap.width(),
            height: pixmap.height(),
            straight_rgba,
        }
    }

    /// Encodes this straight-alpha RGBA8 frame as lossless PNG bytes.
    pub fn to_png_bytes(&self) -> Result<Vec<u8>, String> {
        let img = RgbaImage::from_raw(self.width, self.height, self.straight_rgba.clone())
            .ok_or_else(|| "Invalid RGBA8 dimensions for PNG encoding.".to_owned())?;
        let mut png_bytes = Vec::new();
        PngEncoder::new(&mut png_bytes)
            .write_image(
                img.as_raw(),
                self.width,
                self.height,
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|e| format!("PNG encode failed: {e}"))?;
        Ok(png_bytes)
    }

    /// Encodes this straight-alpha RGBA8 frame as a Netpbm `P7` `.pam` (`TUPLTYPE RGB_ALPHA`) frame
    /// for zero-compression-overhead FFmpeg `image2` / `image2pipe` compositing.
    pub fn to_pam_bytes(&self) -> Vec<u8> {
        let header = format!(
            "P7\nWIDTH {}\nHEIGHT {}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n",
            self.width, self.height
        );
        let mut out = Vec::with_capacity(header.len() + self.straight_rgba.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&self.straight_rgba);
        out
    }

    pub fn write_png(&self, path: &Path) -> Result<(), String> {
        let bytes = self.to_png_bytes()?;
        fs::write(path, bytes).map_err(|e| format!("Failed writing PNG '{}': {e}", path.display()))
    }

    pub fn write_pam(&self, path: &Path) -> Result<(), String> {
        fs::write(path, self.to_pam_bytes())
            .map_err(|e| format!("Failed writing PAM '{}': {e}", path.display()))
    }
}

// ============================================================================
// 1. Bundled `Lucide` (`ISC`) Vector Icon Pack (`CRE-08a`)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LucideIconEntry {
    /// Canonical catalog ID (`"icon.<slug>"`, e.g. `"icon.sparkles"`).
    pub id: String,
    /// Raw Lucide kebab-case slug (`"sparkles"`).
    pub slug: String,
    /// SVG viewBox (`"0 0 24 24"`).
    pub view_box: String,
    /// Sanitized inner SVG primitives (`<path .../><circle .../>`).
    pub svg_body: String,
    pub tags: Vec<String>,
    pub categories: Vec<String>,
}

#[derive(Deserialize)]
struct RawLucideManifest {
    #[serde(default = "default_view_box")]
    #[serde(rename = "viewBox")]
    view_box: String,
    icons: BTreeMap<String, RawLucideEntry>,
}

fn default_view_box() -> String {
    "0 0 24 24".into()
}

#[derive(Deserialize)]
struct RawLucideEntry {
    svg: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    categories: Vec<String>,
}

/// Loads all bundled `Lucide` (`ISC`) icons from `<icons_dir>/lucide-icons.json`.
pub fn load_lucide_icons_from_dir(icons_dir: &Path) -> Vec<LucideIconEntry> {
    let manifest_path = icons_dir.join("lucide-icons.json");
    let Ok(bytes) = fs::read(&manifest_path) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_slice::<RawLucideManifest>(&bytes) else {
        return Vec::new();
    };
    parsed
        .icons
        .into_iter()
        .map(|(slug, raw)| LucideIconEntry {
            id: format!("icon.{slug}"),
            slug,
            view_box: parsed.view_box.clone(),
            svg_body: raw.svg,
            tags: raw
                .tags
                .into_iter()
                .filter(|t| !t.starts_with("$extends:"))
                .collect(),
            categories: raw
                .categories
                .into_iter()
                .filter(|c| !c.starts_with("$extends:"))
                .collect(),
        })
        .collect()
}

/// Returns the static offline registry of bundled `Lucide` (`ISC`) icons (`>= 1,550` icons).
pub fn bundled_lucide_icons() -> &'static [LucideIconEntry] {
    static ICONS_CACHE: OnceLock<Vec<LucideIconEntry>> = OnceLock::new();
    ICONS_CACHE.get_or_init(|| {
        let Some(paths) = OsPaths::resolve() else {
            return Vec::new();
        };
        load_lucide_icons_from_dir(&paths.creative_resources_dir.join("icons"))
    })
}

/// Resolves a bundled `Lucide` icon by `"icon.sparkles"`, `"icon.lucide.sparkles"`, `"lucide.sparkles"`, or `"sparkles"`.
pub fn find_lucide_icon(id_or_slug: &str) -> Option<&'static LucideIconEntry> {
    let raw = id_or_slug.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    let slug = raw
        .strip_prefix("icon.lucide.")
        .or_else(|| raw.strip_prefix("lucide."))
        .or_else(|| raw.strip_prefix("icon."))
        .unwrap_or(&raw);
    bundled_lucide_icons()
        .binary_search_by(|entry| entry.slug.as_str().cmp(slug))
        .ok()
        .map(|idx| &bundled_lucide_icons()[idx])
}

#[derive(Clone, Debug)]
pub struct LucideRasterOptions {
    /// Total output square canvas dimension in pixels (`8..=2048`).
    pub size_px: u32,
    /// Stroke RGBA color (default pure white `[255, 255, 255, 255]`).
    pub stroke_rgba: [u8; 4],
    /// Optional fill RGBA color (`None` keeps crisp `fill="none"` outline).
    pub fill_rgba: Option<[u8; 4]>,
    /// SVG stroke width in `24x24` coordinate units (`0.5..=6.0`, default `2.0`).
    pub stroke_width: f32,
    /// Inner icon inset in output pixels when placing inside a pill/circle badge (`0..=512`).
    pub padding_px: u32,
    /// Optional rounded badge background behind the icon.
    pub badge_bg_rgba: Option<[u8; 4]>,
    /// Badge corner radius in output pixels (`size_px / 2` produces a full circle).
    pub badge_corner_radius_px: f32,
    /// Deterministic native stroke-draw progress (`0.0..=1.0`, default `1.0`).
    pub stroke_draw_progress_01: f32,
}

impl Default for LucideRasterOptions {
    fn default() -> Self {
        Self {
            size_px: 128,
            stroke_rgba: [255, 255, 255, 255],
            fill_rgba: None,
            stroke_width: 2.0,
            padding_px: 0,
            badge_bg_rgba: None,
            badge_corner_radius_px: 24.0,
            stroke_draw_progress_01: 1.0,
        }
    }
}

fn rgba_to_svg_paint(rgba: [u8; 4]) -> (String, f32) {
    (
        format!("#{:02X}{:02X}{:02X}", rgba[0], rgba[1], rgba[2]),
        f32::from(rgba[3]) / 255.0,
    )
}

fn inject_stroke_draw_attrs(svg_body: &str, progress_01: f32) -> String {
    let p = progress_01.clamp(0.0, 1.0);
    if p >= 0.9999 {
        return svg_body.to_owned();
    }
    if p <= 0.0001 {
        return String::new();
    }
    let dash_offset = (1.0 - p) * 100.0;
    let inject = format!(
        " pathLength=\"100\" stroke-dasharray=\"100\" stroke-dashoffset=\"{dash_offset:.3}\""
    );
    let mut out = svg_body.to_owned();
    for tag in [
        "<path ",
        "<circle ",
        "<rect ",
        "<line ",
        "<polyline ",
        "<polygon ",
        "<ellipse ",
    ] {
        let replacement = format!("{tag}{inject} ");
        out = out.replace(tag, &replacement);
    }
    out
}

/// Builds a standalone sanitized SVG document for a bundled `Lucide` icon with custom stroke, fill,
/// optional rounded badge background, and animated `stroke_draw_progress_01`.
pub fn build_lucide_svg_document(
    id_or_slug: &str,
    opts: &LucideRasterOptions,
) -> Result<String, String> {
    let icon = find_lucide_icon(id_or_slug)
        .ok_or_else(|| format!("Unknown bundled Lucide icon '{id_or_slug}'."))?;
    let size = opts.size_px.clamp(8, 2048);
    let pad = opts.padding_px.min(size / 3);
    let inner = size.saturating_sub(pad * 2).max(4);
    let sw = if opts.stroke_width.is_finite() {
        opts.stroke_width.clamp(0.5, 6.0)
    } else {
        2.0
    };

    let (stroke_hex, stroke_op) = rgba_to_svg_paint(opts.stroke_rgba);
    let (fill_attr, fill_op_attr) = if let Some(fill) = opts.fill_rgba {
        let (hex, op) = rgba_to_svg_paint(fill);
        (hex, format!(" fill-opacity=\"{op:.4}\""))
    } else {
        ("none".to_owned(), String::new())
    };

    let badge_xml = if let Some(bg) = opts.badge_bg_rgba {
        if bg[3] > 0 {
            let (bg_hex, bg_op) = rgba_to_svg_paint(bg);
            let r = if opts.badge_corner_radius_px.is_finite() {
                opts.badge_corner_radius_px.clamp(0.0, (size as f32) * 0.5)
            } else {
                0.0
            };
            format!(
                "<rect x=\"0\" y=\"0\" width=\"{size}\" height=\"{size}\" rx=\"{r:.2}\" ry=\"{r:.2}\" fill=\"{bg_hex}\" fill-opacity=\"{bg_op:.4}\"/>"
            )
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let body = inject_stroke_draw_attrs(&icon.svg_body, opts.stroke_draw_progress_01);
    let scale = (inner as f32) / 24.0;
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{size}\" height=\"{size}\" viewBox=\"0 0 {size} {size}\">\
         {badge_xml}\
         <g transform=\"translate({pad},{pad}) scale({scale:.6})\" fill=\"{fill_attr}\"{fill_op_attr} \
            stroke=\"{stroke_hex}\" stroke-opacity=\"{stroke_op:.4}\" stroke-width=\"{sw:.3}\" \
            stroke-linecap=\"round\" stroke-linejoin=\"round\">{body}</g>\
         </svg>"
    ))
}

/// Rasterizes a bundled `Lucide` icon directly to straight-alpha RGBA8 via `resvg` (`0` browser spawns).
pub fn render_lucide_icon_rgba(
    id_or_slug: &str,
    opts: &LucideRasterOptions,
) -> Result<RasterizedVectorFrame, String> {
    let size = opts.size_px.clamp(8, 2048);
    let svg_doc = build_lucide_svg_document(id_or_slug, opts)?;
    render_svg_rgba(&svg_doc, Some(size), Some(size))
}

// ============================================================================
// 2. Offline SVG XML Security Sanitizer & Isolated `usvg`/`resvg` Rasterizer
// ============================================================================

/// Validates raw SVG XML against XXE/entity expansion, `<script>`, `<foreignObject>`, `on*` event handlers,
/// `@import`, and external network/filesystem URLs (`http://`, `https://`, `file://`, `//`, `javascript:`).
pub fn sanitize_and_validate_svg(svg_xml: &str) -> Result<(), String> {
    let trimmed = svg_xml.trim();
    if trimmed.is_empty() {
        return Err("SVG document is empty.".into());
    }
    if svg_xml.len() > MAX_SVG_BYTES {
        return Err(format!(
            "SVG exceeds 4 MiB limit ({} bytes > {MAX_SVG_BYTES} bytes).",
            svg_xml.len()
        ));
    }
    if svg_xml.as_bytes().contains(&0) {
        return Err("SVG contains forbidden NUL byte.".into());
    }

    let upper_head = svg_xml.to_ascii_uppercase();
    if upper_head.contains("<!DOCTYPE") || upper_head.contains("<!ENTITY") {
        return Err(
            "Rejected SVG containing XML DOCTYPE or ENTITY declarations (XXE defense).".into(),
        );
    }

    let doc = roxmltree::Document::parse(svg_xml)
        .map_err(|e| format!("Malformed SVG XML rejected: {e}"))?;

    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("svg") {
        return Err(format!(
            "Root XML element must be <svg>, found <{}>.",
            root.tag_name().name()
        ));
    }

    let mut node_count = 0usize;
    let mut use_count = 0usize;
    let mut id_map: HashMap<&str, roxmltree::Node<'_, '_>> = HashMap::new();
    for node in doc.descendants() {
        node_count += 1;
        if node_count > MAX_SVG_DOM_NODES {
            return Err(format!(
                "SVG exceeds maximum DOM node limit ({MAX_SVG_DOM_NODES})."
            ));
        }
        if !node.is_element() {
            continue;
        }
        if let Some(id_val) = node.attribute("id") {
            let trimmed_id = id_val.trim();
            if !trimmed_id.is_empty() {
                id_map.insert(trimmed_id, node);
            }
        }
        let tag = node.tag_name().name().to_ascii_lowercase();
        if tag == "use" {
            use_count += 1;
            if use_count > MAX_SVG_USE_ELEMENTS {
                return Err(format!(
                    "SVG exceeds maximum <use> element limit ({MAX_SVG_USE_ELEMENTS}; expansion-bomb defense)."
                ));
            }
        }
        if matches!(
            tag.as_str(),
            "script"
                | "foreignobject"
                | "iframe"
                | "embed"
                | "object"
                | "audio"
                | "video"
                | "canvas"
                | "link"
                | "meta"
        ) {
            return Err(format!("Forbidden SVG element <{tag}> rejected."));
        }

        if tag == "style"
            && let Some(css_text) = node.text()
        {
            validate_svg_css_fragment(css_text)?;
        }

        for attr in node.attributes() {
            let name = attr.name().to_ascii_lowercase();
            let val = attr.value().trim();
            if name.starts_with("on") {
                return Err(format!(
                    "Forbidden SVG event handler attribute '{name}' rejected."
                ));
            }
            if name == "style" {
                validate_svg_css_fragment(val)?;
            }
            if matches!(name.as_str(), "href" | "xlink:href" | "src") {
                validate_svg_href_value(&tag, val)?;
            }
            let val_lower = val.to_ascii_lowercase();
            if val_lower.contains("javascript:")
                || val_lower.contains("vbscript:")
                || val_lower.contains("data:text/html")
            {
                return Err(format!(
                    "Forbidden executable URI in SVG attribute '{name}'."
                ));
            }
            if val_lower.contains("url(") {
                validate_svg_css_fragment(val)?;
            }
        }
    }

    // Transitive `<use href="#id">` DAG expansion check: prevents nested `<use>` bombs (`2^N` amplification)
    // and cyclic `<use>` references before `usvg::Tree::from_str` expands clones.
    if use_count > 0 {
        let mut visiting = HashSet::new();
        let mut memo = HashMap::new();
        let expanded = compute_expanded_svg_nodes(root, &id_map, &mut visiting, &mut memo)?;
        if expanded > MAX_SVG_DOM_NODES {
            return Err(format!(
                "SVG transitive <use> expansion exceeds maximum DOM node limit ({expanded} > {MAX_SVG_DOM_NODES})."
            ));
        }
    }

    Ok(())
}

fn compute_expanded_svg_nodes<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    id_map: &HashMap<&'a str, roxmltree::Node<'a, 'input>>,
    visiting: &mut HashSet<roxmltree::NodeId>,
    memo: &mut HashMap<roxmltree::NodeId, usize>,
) -> Result<usize, String> {
    if !visiting.insert(node.id()) {
        return Err("Rejected SVG containing cyclic <use> reference.".into());
    }
    if let Some(&cached) = memo.get(&node.id()) {
        visiting.remove(&node.id());
        return Ok(cached);
    }

    let mut total = 1usize;
    for child in node.children() {
        let sub = compute_expanded_svg_nodes(child, id_map, visiting, memo)?;
        total = total.saturating_add(sub);
        if total > MAX_SVG_DOM_NODES {
            visiting.remove(&node.id());
            return Err(format!(
                "SVG transitive <use> expansion exceeds maximum DOM node limit ({MAX_SVG_DOM_NODES})."
            ));
        }
    }

    if node.is_element() && node.tag_name().name().eq_ignore_ascii_case("use") {
        let href = node.attributes().find_map(|a| {
            let n = a.name();
            (n.eq_ignore_ascii_case("href") || n.eq_ignore_ascii_case("xlink:href"))
                .then_some(a.value().trim())
        });
        if let Some(target_id) = href.and_then(|h| h.strip_prefix('#'))
            && let Some(&target_node) = id_map.get(target_id)
        {
            let sub = compute_expanded_svg_nodes(target_node, id_map, visiting, memo)?;
            total = total.saturating_add(sub);
            if total > MAX_SVG_DOM_NODES {
                visiting.remove(&node.id());
                return Err(format!(
                    "SVG transitive <use> expansion exceeds maximum DOM node limit ({MAX_SVG_DOM_NODES})."
                ));
            }
        }
    }

    visiting.remove(&node.id());
    memo.insert(node.id(), total);
    Ok(total)
}

fn validate_svg_href_value(tag: &str, val: &str) -> Result<(), String> {
    if val.is_empty() {
        return Ok(());
    }
    if val.starts_with('#') {
        return Ok(());
    }
    if tag == "image" || tag == "feimage" {
        for prefix in [
            "data:image/png;base64,",
            "data:image/jpeg;base64,",
            "data:image/webp;base64,",
        ] {
            if let Some(b64_payload) = val.strip_prefix(prefix) {
                validate_embedded_raster_base64(b64_payload)?;
                return Ok(());
            }
        }
    }
    Err(format!(
        "External or non-fragment SVG href '{val}' on <{tag}> is forbidden in offline mode."
    ))
}

fn validate_embedded_raster_base64(b64_payload: &str) -> Result<(), String> {
    let cleaned: String = b64_payload
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() || cleaned.len() > 2 * 1024 * 1024 {
        return Err("Embedded SVG data:image payload is empty or exceeds 2 MiB.".into());
    }
    let decoded = BASE64_STD
        .decode(cleaned.as_bytes())
        .map_err(|e| format!("Invalid base64 in embedded SVG data:image URI: {e}"))?;
    validate_embedded_raster_dimensions(&decoded)
}

fn validate_embedded_raster_dimensions(bytes: &[u8]) -> Result<(), String> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("Failed reading embedded raster header: {e}"))?;
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("Corrupt or unsupported embedded raster header: {e}"))?;
    if w == 0
        || h == 0
        || w > MAX_VECTOR_RASTER_DIM
        || h > MAX_VECTOR_RASTER_DIM
        || u64::from(w) * u64::from(h) > 8_388_608
    {
        return Err(format!(
            "Rejected embedded raster image with unsafe dimensions {w}x{h} (max {MAX_VECTOR_RASTER_DIM}x{MAX_VECTOR_RASTER_DIM}, <= 8 MP)."
        ));
    }
    Ok(())
}

fn validate_svg_css_fragment(css: &str) -> Result<(), String> {
    if css.contains('\\') {
        return Err("Forbidden CSS backslash escape in SVG stylesheet or style attribute.".into());
    }
    let lower: String = css
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect::<String>()
        .to_ascii_lowercase();
    if lower.contains("@import")
        || lower.contains("javascript:")
        || lower.contains("vbscript:")
        || lower.contains("expression(")
        || lower.contains("data:text/")
    {
        return Err("Forbidden CSS @import or script construct in SVG.".into());
    }
    let mut rest = lower.as_str();
    while let Some(idx) = rest.find("url(") {
        let after = &rest[idx + 4..];
        let unquoted = after.trim_start_matches(['\'', '"']);
        if !unquoted.starts_with('#') {
            return Err("External CSS url(...) in SVG is forbidden; only internal #id references are allowed.".into());
        }
        rest = after;
    }
    Ok(())
}

fn isolated_usvg_fontdb() -> Arc<usvg::fontdb::Database> {
    static USVG_FONTDB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    USVG_FONTDB
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            for fam in bundled_font_families() {
                for face in &fam.faces {
                    if let Ok(bytes) = fs::read(&face.file_path) {
                        db.load_font_data(bytes);
                    }
                }
            }
            db.set_sans_serif_family("Inter");
            db.set_serif_family("Merriweather");
            db.set_monospace_family("JetBrains Mono");
            Arc::new(db)
        })
        .clone()
}

fn resolve_target_dimensions(
    src_w: f32,
    src_h: f32,
    target_width: Option<u32>,
    target_height: Option<u32>,
) -> Result<(u32, u32), String> {
    if !src_w.is_finite()
        || !src_h.is_finite()
        || src_w <= 0.0
        || src_h <= 0.0
        || src_w > 16_384.0
        || src_h > 16_384.0
    {
        return Err(format!(
            "Vector source has invalid intrinsic dimensions ({src_w}x{src_h})."
        ));
    }
    let (w, h) = match (target_width, target_height) {
        (Some(tw), Some(th)) => (tw, th),
        (Some(tw), None) => {
            let th = ((tw as f32) * (src_h / src_w)).round().max(1.0) as u32;
            (tw, th)
        }
        (None, Some(th)) => {
            let tw = ((th as f32) * (src_w / src_h)).round().max(1.0) as u32;
            (tw, th)
        }
        (None, None) => (src_w.round().max(1.0) as u32, src_h.round().max(1.0) as u32),
    };
    if w == 0 || h == 0 || w > MAX_VECTOR_RASTER_DIM || h > MAX_VECTOR_RASTER_DIM {
        return Err(format!(
            "Requested raster dimensions {w}x{h} outside allowed 1..={MAX_VECTOR_RASTER_DIM} range."
        ));
    }
    Ok((w, h))
}

/// Sanitizes and rasterizes an `.svg` XML string to straight-alpha RGBA8 using isolated `usvg` + `resvg`.
pub fn render_svg_rgba(
    svg_xml: &str,
    target_width: Option<u32>,
    target_height: Option<u32>,
) -> Result<RasterizedVectorFrame, String> {
    sanitize_and_validate_svg(svg_xml)?;

    let mut opts = usvg::Options {
        font_family: "Inter".to_owned(),
        fontdb: isolated_usvg_fontdb(),
        ..usvg::Options::default()
    };
    // Defense-in-depth: block all string-based external image/filesystem resolution inside `usvg`,
    // and wrap `resolve_data` with header dimension bounds (`<= 4096`, `<= 8 MP`) before pixel decode.
    let default_resolve_data = opts.image_href_resolver.resolve_data;
    opts.image_href_resolver.resolve_string = Box::new(|_, _| None);
    opts.image_href_resolver.resolve_data = Box::new(move |mime, data, options| {
        if validate_embedded_raster_dimensions(data.as_slice()).is_err() {
            return None;
        }
        (default_resolve_data)(mime, data, options)
    });

    let tree =
        usvg::Tree::from_str(svg_xml, &opts).map_err(|e| format!("usvg parse failed: {e}"))?;
    let size = tree.size();
    let (out_w, out_h) =
        resolve_target_dimensions(size.width(), size.height(), target_width, target_height)?;

    let mut pixmap =
        Pixmap::new(out_w, out_h).ok_or_else(|| "Failed allocating SVG Pixmap.".to_owned())?;
    let sx = (out_w as f32) / size.width();
    let sy = (out_h as f32) / size.height();
    resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());

    Ok(RasterizedVectorFrame::from_premultiplied_pixmap(&pixmap))
}

/// Sanitizes and rasterizes an `.svg` file from disk (checking `<= 4 MiB` metadata length before reading).
pub fn render_svg_file_rgba(
    path: &Path,
    target_width: Option<u32>,
    target_height: Option<u32>,
) -> Result<RasterizedVectorFrame, String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("SVG file '{}' could not be accessed: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "SVG path '{}' is not a regular file.",
            path.display()
        ));
    }
    if meta.len() > MAX_SVG_BYTES as u64 {
        return Err(format!(
            "SVG file '{}' exceeds 4 MiB limit ({} bytes).",
            path.display(),
            meta.len()
        ));
    }
    let xml = fs::read_to_string(path)
        .map_err(|e| format!("Failed reading SVG '{}': {e}", path.display()))?;
    render_svg_rgba(&xml, target_width, target_height)
}

// ============================================================================
// 3. Pure-Rust Zero-Browser Lottie JSON Router & Native Vector Renderer (`GFX-10`)
// ============================================================================

/// Execution engine routing decision for an imported or bundled Bodymovin/Lottie `.json` asset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LottieEngineRoute {
    /// Pure vector shape composition (`ty == 4` shapes, `ty == 3` null parents, `ty == 1` solids)
    /// rendered directly in Rust onto `tiny_skia::Pixmap` (`0` Node/Chromium processes).
    NativeRustFastPath,
    /// Safe, expression-free Lottie JSON that uses complex After Effects features (precomps, mattes,
    /// masks, 3D cameras, layer filter effects, gradients, AE text layers, or morphing beziers)
    /// routed automatically to Ugli's sandboxed `HyperFramesCliAdapter` (`@lottiefiles/dotlottie-web`).
    HyperFramesDotLottie { reasons: Vec<String> },
}

/// Inspects a Bodymovin/Lottie `.json` document, enforcing security invariants (`<= 16 MiB`,
/// **zero** JavaScript AE expressions, **zero** remote/traversal asset URLs) and classifying
/// whether it runs on Ugli's pure-Rust vector fast-path or `HyperFramesCliAdapter` (`dotlottie-web`).
pub fn inspect_lottie_capability(lottie_json: &str) -> Result<LottieEngineRoute, String> {
    if lottie_json.trim().is_empty() {
        return Err("Lottie JSON is empty.".into());
    }
    if lottie_json.len() > MAX_LOTTIE_JSON_BYTES {
        return Err(format!(
            "Lottie JSON exceeds 16 MiB limit ({} bytes > {MAX_LOTTIE_JSON_BYTES} bytes).",
            lottie_json.len()
        ));
    }

    let root: Value =
        serde_json::from_str(lottie_json).map_err(|e| format!("Invalid Lottie JSON: {e}"))?;
    inspect_lottie_value(&root)
}

fn inspect_lottie_value(root: &Value) -> Result<LottieEngineRoute, String> {
    let w = root["w"].as_f64().unwrap_or(0.0);
    let h = root["h"].as_f64().unwrap_or(0.0);
    let fr = root["fr"].as_f64().unwrap_or(0.0);
    let ip = root["ip"].as_f64().unwrap_or(0.0);
    let op = root["op"].as_f64().unwrap_or(0.0);

    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 || w > 8192.0 || h > 8192.0 {
        return Err(format!("Invalid Lottie canvas dimensions ({w}x{h})."));
    }
    if !fr.is_finite() || !(1.0..=240.0).contains(&fr) {
        return Err(format!("Invalid Lottie frame rate ({fr})."));
    }
    if !ip.is_finite() || !op.is_finite() || op <= ip {
        return Err(format!("Invalid Lottie frame range (ip={ip}, op={op})."));
    }

    // Security check 1: Reject top-level expressions or recursive AE JS `"x"` expression scripts.
    if root
        .get("expressions")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return Err("Rejected Lottie JSON containing JavaScript expressions.".into());
    }
    scan_lottie_for_expressions(root, 0)?;

    let mut fallback_reasons: Vec<String> = Vec::new();

    // Security check 2: Inspect `assets` for remote URLs / path traversal.
    if let Some(assets) = root.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let u = asset.get("u").and_then(Value::as_str).unwrap_or("");
            let p = asset.get("p").and_then(Value::as_str).unwrap_or("");
            let e = asset.get("e").and_then(Value::as_i64).unwrap_or(0);
            validate_lottie_asset_ref(u, p, e)?;
            if asset.get("layers").is_some() {
                push_unique(&mut fallback_reasons, "precomp_asset");
            } else if !p.is_empty() {
                push_unique(&mut fallback_reasons, "embedded_raster_asset");
            }
        }
    }

    if root.get("ddd").and_then(Value::as_i64) == Some(1) {
        push_unique(&mut fallback_reasons, "3d_composition");
    }

    let layers = root
        .get("layers")
        .and_then(Value::as_array)
        .ok_or_else(|| "Lottie JSON missing `layers` array.".to_owned())?;
    if layers.len() > 1024 {
        return Err("Lottie JSON exceeds 1024-layer safety cap.".into());
    }

    let mut parent_by_ind: HashMap<i64, i64> = HashMap::new();
    for layer in layers {
        if let Some(ind) = layer.get("ind").and_then(Value::as_i64)
            && let Some(parent) = layer.get("parent").and_then(Value::as_i64)
        {
            if ind == parent {
                return Err(format!(
                    "Rejected Lottie JSON containing self-parented layer (ind={ind})."
                ));
            }
            parent_by_ind.insert(ind, parent);
        }
        if layer.get("ddd").and_then(Value::as_i64) == Some(1) {
            push_unique(&mut fallback_reasons, "3d_layer");
        }
        if layer.get("tt").and_then(Value::as_i64).unwrap_or(0) != 0 {
            push_unique(&mut fallback_reasons, "track_matte");
        }
        if layer
            .get("masksProperties")
            .and_then(Value::as_array)
            .is_some_and(|m| !m.is_empty())
        {
            push_unique(&mut fallback_reasons, "layer_masks");
        }
        if layer
            .get("ef")
            .and_then(Value::as_array)
            .is_some_and(|ef| !ef.is_empty())
        {
            push_unique(&mut fallback_reasons, "ae_layer_effects");
        }
        if layer.get("ao").and_then(Value::as_i64) == Some(1) {
            push_unique(&mut fallback_reasons, "auto_orient_path");
        }
        let ty = layer.get("ty").and_then(Value::as_i64).unwrap_or(-1);
        match ty {
            1 | 3 => {}
            4 => {
                if let Some(shapes) = layer.get("shapes").and_then(Value::as_array) {
                    inspect_shape_items(shapes, &mut fallback_reasons, 0)?;
                }
            }
            0 => push_unique(&mut fallback_reasons, "precomp_layer"),
            2 => push_unique(&mut fallback_reasons, "image_layer"),
            5 => push_unique(&mut fallback_reasons, "ae_text_layer"),
            _ => push_unique(&mut fallback_reasons, "unsupported_layer_type"),
        }
    }

    // Reject cyclic `parent` layer chains (`A -> B -> A`).
    for &start_ind in parent_by_ind.keys() {
        let mut cur = start_ind;
        let mut seen = HashSet::new();
        while let Some(&next) = parent_by_ind.get(&cur) {
            if !seen.insert(cur) || next == start_ind || seen.contains(&next) {
                return Err(format!(
                    "Rejected Lottie JSON containing cyclic layer parent chain involving ind={start_ind}."
                ));
            }
            cur = next;
        }
    }

    if fallback_reasons.is_empty() {
        Ok(LottieEngineRoute::NativeRustFastPath)
    } else {
        Ok(LottieEngineRoute::HyperFramesDotLottie {
            reasons: fallback_reasons,
        })
    }
}

fn push_unique(vec: &mut Vec<String>, reason: &str) {
    if !vec.iter().any(|r| r == reason) {
        vec.push(reason.to_owned());
    }
}

fn validate_lottie_asset_ref(u: &str, p: &str, embedded_flag: i64) -> Result<(), String> {
    for field in [u, p] {
        let lower = field.trim().to_ascii_lowercase();
        if lower.is_empty() {
            continue;
        }
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("file://")
            || lower.starts_with("ftp://")
            || lower.starts_with("//")
            || lower.starts_with("javascript:")
            || lower.starts_with("data:text/")
        {
            return Err(format!(
                "Rejected Lottie asset with external/executable URI '{field}'."
            ));
        }
    }
    if !p.is_empty()
        && !p.starts_with("data:image/")
        && (embedded_flag == 0
            || !u.trim().is_empty()
            || p.starts_with('/')
            || p.starts_with('\\')
            || p.contains(':')
            || p.split(['/', '\\']).any(|seg| seg == ".." || seg == "."))
    {
        return Err(format!(
            "Rejected Lottie external or path-traversal file asset (u='{u}', p='{p}')."
        ));
    }
    Ok(())
}

fn scan_lottie_for_expressions(val: &Value, depth: usize) -> Result<(), String> {
    if depth > 64 {
        return Err("Lottie JSON exceeds maximum nesting depth (64).".into());
    }
    match val {
        Value::Object(map) => {
            // Any non-empty string `"x"` anywhere in Bodymovin JSON represents an AE JavaScript expression
            // (numeric/array bezier tangents and object split-dimension coordinates are never `Value::String`).
            if let Some(expr) = map.get("x").and_then(Value::as_str)
                && !expr.trim().is_empty()
            {
                return Err(
                    "Rejected Lottie JSON containing After Effects JavaScript expression (`x`)."
                        .into(),
                );
            }
            for child in map.values() {
                scan_lottie_for_expressions(child, depth + 1)?;
            }
        }
        Value::Array(arr) => {
            for item in arr {
                scan_lottie_for_expressions(item, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn inspect_shape_items(
    items: &[Value],
    fallback_reasons: &mut Vec<String>,
    depth: usize,
) -> Result<(), String> {
    if depth > 24 {
        return Err("Lottie shape group exceeds maximum nesting depth (24).".into());
    }
    for item in items {
        let ty = item.get("ty").and_then(Value::as_str).unwrap_or("");
        match ty {
            "gr" => {
                if let Some(sub) = item.get("it").and_then(Value::as_array) {
                    inspect_shape_items(sub, fallback_reasons, depth + 1)?;
                }
            }
            "rc" | "el" | "sr" | "fl" | "st" | "tr" | "tm" => {}
            "sh" => {
                if item
                    .get("ks")
                    .and_then(|ks| ks.get("a"))
                    .and_then(Value::as_i64)
                    == Some(1)
                {
                    push_unique(fallback_reasons, "animated_morph_path");
                }
            }
            "gf" | "gs" => push_unique(fallback_reasons, "gradient_paint"),
            "mm" => push_unique(fallback_reasons, "merge_paths"),
            "rp" => push_unique(fallback_reasons, "repeater_modifier"),
            "rd" | "pb" | "tw" | "zz" | "op" => push_unique(fallback_reasons, "path_modifier"),
            _ => {}
        }
    }
    Ok(())
}

/// Renders a single frame at `time_sec` from a pure-vector Lottie `.json` composition directly in Rust
/// onto a `tiny_skia::Pixmap`, returning straight-alpha RGBA8 (`0` Node/Chromium spawns).
///
/// Returns `Err` if security validation fails or if `inspect_lottie_capability` indicates the composition
/// requires `LottieEngineRoute::HyperFramesDotLottie`.
pub fn render_lottie_frame_rgba(
    lottie_json: &str,
    time_sec: f64,
    target_width: Option<u32>,
    target_height: Option<u32>,
) -> Result<RasterizedVectorFrame, String> {
    if lottie_json.trim().is_empty() || lottie_json.len() > MAX_LOTTIE_JSON_BYTES {
        return Err("Lottie JSON is empty or exceeds 16 MiB limit.".into());
    }
    let root: Value =
        serde_json::from_str(lottie_json).map_err(|e| format!("Invalid Lottie JSON: {e}"))?;
    match inspect_lottie_value(&root)? {
        LottieEngineRoute::NativeRustFastPath => {}
        LottieEngineRoute::HyperFramesDotLottie { reasons } => {
            return Err(format!(
                "Lottie composition uses advanced AE features ({}) requiring HyperFrames dotlottie-web adapter.",
                reasons.join(", ")
            ));
        }
    }

    let comp_w = root["w"].as_f64().unwrap_or(512.0) as f32;
    let comp_h = root["h"].as_f64().unwrap_or(512.0) as f32;
    let fr = root["fr"].as_f64().unwrap_or(30.0);
    let ip = root["ip"].as_f64().unwrap_or(0.0);
    let op = root["op"].as_f64().unwrap_or(60.0);

    let (out_w, out_h) = resolve_target_dimensions(comp_w, comp_h, target_width, target_height)?;
    let clamped_t = if time_sec.is_finite() {
        time_sec.max(0.0)
    } else {
        0.0
    };
    let frame = (ip + clamped_t * fr).clamp(ip, (op - 1e-4).max(ip)) as f32;

    let mut pixmap =
        Pixmap::new(out_w, out_h).ok_or_else(|| "Failed allocating Lottie Pixmap.".to_owned())?;
    let root_xf = Transform::from_scale((out_w as f32) / comp_w, (out_h as f32) / comp_h);

    let layers = root["layers"]
        .as_array()
        .ok_or_else(|| "Lottie JSON missing `layers`.".to_owned())?;
    let mut layer_by_ind: HashMap<i64, &Value> = HashMap::new();
    for layer in layers {
        if let Some(ind) = layer.get("ind").and_then(Value::as_i64) {
            layer_by_ind.insert(ind, layer);
        }
    }

    // Bodymovin stores layers top-to-bottom (`layers[0]` is foreground), so render bottom-to-top.
    for layer in layers.iter().rev() {
        if layer.get("hd").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let l_ip = layer.get("ip").and_then(Value::as_f64).unwrap_or(ip as f64) as f32;
        let l_op = layer.get("op").and_then(Value::as_f64).unwrap_or(op as f64) as f32;
        if frame < l_ip || frame >= l_op {
            continue;
        }

        let (layer_xf, layer_opacity) = eval_layer_world_transform(layer, frame, &layer_by_ind, 0);
        if layer_opacity <= 0.001 {
            continue;
        }
        let world_xf = root_xf.pre_concat(layer_xf);

        let ty = layer.get("ty").and_then(Value::as_i64).unwrap_or(-1);
        match ty {
            1 => {
                // Solid color layer (`sc`, `sw`, `sh`)
                let sw = layer
                    .get("sw")
                    .and_then(Value::as_f64)
                    .unwrap_or(comp_w as f64) as f32;
                let sh = layer
                    .get("sh")
                    .and_then(Value::as_f64)
                    .unwrap_or(comp_h as f64) as f32;
                if let Some(sc) = layer.get("sc").and_then(Value::as_str)
                    && let Some(rgb) = parse_hex_rgb(sc)
                    && let Some(rect) = tiny_skia::Rect::from_xywh(0.0, 0.0, sw, sh)
                {
                    let path = PathBuilder::from_rect(rect);
                    let mut paint = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    paint.set_color_rgba8(
                        rgb[0],
                        rgb[1],
                        rgb[2],
                        (layer_opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
                    );
                    pixmap.fill_path(&path, &paint, FillRule::Winding, world_xf, None);
                }
            }
            4 => {
                if let Some(shapes) = layer.get("shapes").and_then(Value::as_array) {
                    render_lottie_shape_group(
                        &mut pixmap,
                        shapes,
                        frame,
                        world_xf,
                        layer_opacity,
                        0,
                    );
                }
            }
            _ => {}
        }
    }

    Ok(RasterizedVectorFrame::from_premultiplied_pixmap(&pixmap))
}

fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let s = hex.trim().strip_prefix('#')?;
    if s.len() != 6 {
        return None;
    }
    Some([
        u8::from_str_radix(&s[0..2], 16).ok()?,
        u8::from_str_radix(&s[2..4], 16).ok()?,
        u8::from_str_radix(&s[4..6], 16).ok()?,
    ])
}

fn eval_layer_world_transform(
    layer: &Value,
    frame: f32,
    layer_by_ind: &HashMap<i64, &Value>,
    depth: usize,
) -> (Transform, f32) {
    let st = layer.get("st").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let sr = layer
        .get("sr")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        .max(0.001) as f32;
    let local_f = (frame - st) / sr;

    let ks = layer.get("ks").unwrap_or(&Value::Null);
    let (local_xf, local_op) = eval_ks_transform(ks, local_f);

    if depth < 16
        && let Some(parent_ind) = layer.get("parent").and_then(Value::as_i64)
        && let Some(parent) = layer_by_ind.get(&parent_ind)
    {
        let (parent_xf, _) = eval_layer_world_transform(parent, frame, layer_by_ind, depth + 1);
        return (parent_xf.pre_concat(local_xf), local_op);
    }
    (local_xf, local_op)
}

fn eval_ks_transform(ks: &Value, frame: f32) -> (Transform, f32) {
    let anchor = eval_prop_vec2(ks.get("a"), frame, [0.0, 0.0]);
    let pos = if ks
        .get("p")
        .and_then(|p| p.get("s"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        let px = eval_prop_f32(ks["p"].get("x"), frame, 0.0);
        let py = eval_prop_f32(ks["p"].get("y"), frame, 0.0);
        [px, py]
    } else {
        eval_prop_vec2(ks.get("p"), frame, [0.0, 0.0])
    };
    let scale = eval_prop_vec2(ks.get("s"), frame, [100.0, 100.0]);
    let rot_deg = eval_prop_f32(ks.get("r"), frame, 0.0);
    let opacity = (eval_prop_f32(ks.get("o"), frame, 100.0) / 100.0).clamp(0.0, 1.0);

    // AE transform matrix: Translate(pos) * Rotate(rot_deg) * Scale(sx, sy) * Translate(-anchor)
    let xf = Transform::from_translate(pos[0], pos[1])
        .pre_concat(Transform::from_rotate(rot_deg))
        .pre_concat(Transform::from_scale(scale[0] / 100.0, scale[1] / 100.0))
        .pre_concat(Transform::from_translate(-anchor[0], -anchor[1]));
    (xf, opacity)
}

#[derive(Clone, Copy)]
struct TrimSpec {
    start_01: f32,
    end_01: f32,
    offset_01: f32,
    individually: bool,
}

fn render_lottie_shape_group(
    pixmap: &mut Pixmap,
    items: &[Value],
    frame: f32,
    parent_xf: Transform,
    parent_opacity: f32,
    depth: usize,
) {
    if depth > 24 {
        return;
    }

    // Extract optional group transform (`tr`) and optional Trim Paths (`tm`).
    let mut group_xf = parent_xf;
    let mut group_opacity = parent_opacity;
    let mut trim_spec: Option<TrimSpec> = None;

    for item in items {
        if item.get("hd").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        match item.get("ty").and_then(Value::as_str).unwrap_or("") {
            "tr" => {
                let (tr_xf, tr_op) = eval_ks_transform(item, frame);
                group_xf = parent_xf.pre_concat(tr_xf);
                group_opacity = (parent_opacity * tr_op).clamp(0.0, 1.0);
            }
            "tm" => {
                let s = eval_prop_f32(item.get("s"), frame, 0.0) / 100.0;
                let e = eval_prop_f32(item.get("e"), frame, 100.0) / 100.0;
                let o = eval_prop_f32(item.get("o"), frame, 0.0) / 360.0;
                let individually = item.get("m").and_then(Value::as_i64) == Some(2);
                trim_spec = Some(TrimSpec {
                    start_01: s.clamp(0.0, 1.0),
                    end_01: e.clamp(0.0, 1.0),
                    offset_01: o.rem_euclid(1.0),
                    individually,
                });
            }
            _ => {}
        }
    }

    if group_opacity <= 0.001 {
        return;
    }

    // Collect local geometry paths in this group (`rc`, `el`, `sr`, `sh`).
    let mut raw_paths: Vec<tiny_skia::Path> = Vec::new();
    for item in items {
        if item.get("hd").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let ty = item.get("ty").and_then(Value::as_str).unwrap_or("");
        let built = match ty {
            "rc" => build_rect_path(item, frame),
            "el" => build_ellipse_path(item, frame),
            "sr" => build_polystar_path(item, frame),
            "sh" => build_bezier_shape_path(item.get("ks")),
            _ => None,
        };
        if let Some(path) = built {
            raw_paths.push(path);
        }
    }

    let local_paths: Vec<tiny_skia::Path> = match trim_spec {
        None => raw_paths,
        Some(tm) if tm.individually && raw_paths.len() > 1 => {
            // Bodymovin `tm.m == 2` ("Individually"): concatenate disjoint subpaths via `MoveTo`
            // and trim across total stroked arc length without bridging subpath gaps.
            let mut pb = PathBuilder::new();
            for p in &raw_paths {
                for seg in p.segments() {
                    match seg {
                        tiny_skia::PathSegment::MoveTo(pt) => pb.move_to(pt.x, pt.y),
                        tiny_skia::PathSegment::LineTo(pt) => pb.line_to(pt.x, pt.y),
                        tiny_skia::PathSegment::QuadTo(c, pt) => pb.quad_to(c.x, c.y, pt.x, pt.y),
                        tiny_skia::PathSegment::CubicTo(c1, c2, pt) => {
                            pb.cubic_to(c1.x, c1.y, c2.x, c2.y, pt.x, pt.y);
                        }
                        tiny_skia::PathSegment::Close => pb.close(),
                    }
                }
            }
            pb.finish()
                .and_then(|compound| trim_tiny_skia_path(&compound, tm))
                .into_iter()
                .collect()
        }
        Some(tm) => raw_paths
            .into_iter()
            .filter_map(|p| trim_tiny_skia_path(&p, tm))
            .collect(),
    };

    // Execute paint operators (`fl`, `st`) on `local_paths` and recurse into child groups (`gr`)
    // in reverse order (`items.iter().rev()`) matching Bodymovin / AE Z-order.
    for item in items.iter().rev() {
        if item.get("hd").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        match item.get("ty").and_then(Value::as_str).unwrap_or("") {
            "gr" => {
                if let Some(sub) = item.get("it").and_then(Value::as_array) {
                    render_lottie_shape_group(
                        pixmap,
                        sub,
                        frame,
                        group_xf,
                        group_opacity,
                        depth + 1,
                    );
                }
            }
            "fl" => {
                let col = eval_prop_color(item.get("c"), frame, [1.0, 1.0, 1.0]);
                let op = (eval_prop_f32(item.get("o"), frame, 100.0) / 100.0).clamp(0.0, 1.0)
                    * group_opacity;
                if op <= 0.001 {
                    continue;
                }
                let rule = if item.get("r").and_then(Value::as_i64) == Some(2) {
                    FillRule::EvenOdd
                } else {
                    FillRule::Winding
                };
                if let Some(c) = Color::from_rgba(col[0], col[1], col[2], op) {
                    let mut paint = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    paint.set_color(c);
                    for path in &local_paths {
                        pixmap.fill_path(path, &paint, rule, group_xf, None);
                    }
                }
            }
            "st" => {
                let col = eval_prop_color(item.get("c"), frame, [1.0, 1.0, 1.0]);
                let op = (eval_prop_f32(item.get("o"), frame, 100.0) / 100.0).clamp(0.0, 1.0)
                    * group_opacity;
                let width = eval_prop_f32(item.get("w"), frame, 2.0);
                if op <= 0.001 || width <= 0.01 {
                    continue;
                }
                let line_cap = match item.get("lc").and_then(Value::as_i64).unwrap_or(2) {
                    1 => LineCap::Butt,
                    3 => LineCap::Square,
                    _ => LineCap::Round,
                };
                let line_join = match item.get("lj").and_then(Value::as_i64).unwrap_or(2) {
                    1 => LineJoin::Miter,
                    3 => LineJoin::Bevel,
                    _ => LineJoin::Round,
                };
                let mut stroke = Stroke {
                    width,
                    line_cap,
                    line_join,
                    miter_limit: item.get("ml").and_then(Value::as_f64).unwrap_or(4.0) as f32,
                    dash: eval_stroke_dash(item.get("d"), frame),
                };
                if stroke.miter_limit <= 0.0 {
                    stroke.miter_limit = 4.0;
                }
                if let Some(c) = Color::from_rgba(col[0], col[1], col[2], op) {
                    let mut paint = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    paint.set_color(c);
                    for path in &local_paths {
                        pixmap.stroke_path(path, &paint, &stroke, group_xf, None);
                    }
                }
            }
            _ => {}
        }
    }
}

fn eval_stroke_dash(d_val: Option<&Value>, frame: f32) -> Option<StrokeDash> {
    let arr = d_val?.as_array()?;
    let mut intervals: Vec<f32> = Vec::new();
    let mut offset = 0.0f32;
    for entry in arr {
        let kind = entry.get("n").and_then(Value::as_str).unwrap_or("d");
        let v = eval_prop_f32(entry.get("v"), frame, 0.0);
        if kind == "o" {
            offset = v;
        } else if v > 0.0 {
            intervals.push(v);
        }
    }
    if intervals.is_empty() {
        return None;
    }
    if !intervals.len().is_multiple_of(2) {
        let cloned = intervals.clone();
        intervals.extend_from_slice(&cloned);
    }
    StrokeDash::new(intervals, offset)
}

fn build_rect_path(item: &Value, frame: f32) -> Option<tiny_skia::Path> {
    let center = eval_prop_vec2(item.get("p"), frame, [0.0, 0.0]);
    let size = eval_prop_vec2(item.get("s"), frame, [0.0, 0.0]);
    let w = size[0].abs();
    let h = size[1].abs();
    if w <= 0.01 || h <= 0.01 {
        return None;
    }
    let r = eval_prop_f32(item.get("r"), frame, 0.0)
        .max(0.0)
        .min(w * 0.5)
        .min(h * 0.5);
    let x0 = center[0] - w * 0.5;
    let y0 = center[1] - h * 0.5;
    if r <= 0.05 {
        return tiny_skia::Rect::from_xywh(x0, y0, w, h).map(PathBuilder::from_rect);
    }
    let k = 0.552_284_8 * r;
    let x1 = x0 + w;
    let y1 = y0 + h;
    let mut pb = PathBuilder::new();
    pb.move_to(x0 + r, y0);
    pb.line_to(x1 - r, y0);
    pb.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x0 + r, y1);
    pb.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
    pb.line_to(x0, y0 + r);
    pb.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
    pb.close();
    pb.finish()
}

fn build_ellipse_path(item: &Value, frame: f32) -> Option<tiny_skia::Path> {
    let center = eval_prop_vec2(item.get("p"), frame, [0.0, 0.0]);
    let size = eval_prop_vec2(item.get("s"), frame, [0.0, 0.0]);
    let rx = size[0].abs() * 0.5;
    let ry = size[1].abs() * 0.5;
    if rx <= 0.01 || ry <= 0.01 {
        return None;
    }
    let kx = 0.552_284_8 * rx;
    let ky = 0.552_284_8 * ry;
    let (cx, cy) = (center[0], center[1]);
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - ry);
    pb.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    pb.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    pb.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    pb.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    pb.close();
    pb.finish()
}

fn build_polystar_path(item: &Value, frame: f32) -> Option<tiny_skia::Path> {
    let pts = eval_prop_f32(item.get("pt"), frame, 5.0)
        .round()
        .clamp(3.0, 64.0) as usize;
    let center = eval_prop_vec2(item.get("p"), frame, [0.0, 0.0]);
    let rot_rad = (eval_prop_f32(item.get("r"), frame, 0.0) - 90.0).to_radians();
    let outer_r = eval_prop_f32(item.get("or"), frame, 50.0).abs();
    if outer_r <= 0.01 {
        return None;
    }
    let sy = item.get("sy").and_then(Value::as_i64).unwrap_or(1);
    let inner_r = if sy == 1 {
        eval_prop_f32(item.get("ir"), frame, outer_r * 0.5).abs()
    } else {
        outer_r
    };
    let total_vertices = if sy == 1 { pts * 2 } else { pts };
    let step = std::f32::consts::TAU / (total_vertices as f32);
    let mut pb = PathBuilder::new();
    for idx in 0..total_vertices {
        let r = if sy == 1 && !idx.is_multiple_of(2) {
            inner_r
        } else {
            outer_r
        };
        let ang = rot_rad + (idx as f32) * step;
        let x = center[0] + r * ang.cos();
        let y = center[1] + r * ang.sin();
        if idx == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    pb.finish()
}

fn build_bezier_shape_path(ks_opt: Option<&Value>) -> Option<tiny_skia::Path> {
    let ks = ks_opt?;
    let k = ks.get("k").unwrap_or(ks);
    let shape_obj = if let Some(arr) = k.as_array() {
        arr.first().and_then(|first| {
            first
                .get("s")
                .and_then(Value::as_array)
                .and_then(|s| s.first())
                .or(Some(first))
        })?
    } else {
        k
    };
    let verts = shape_obj.get("v")?.as_array()?;
    if verts.len() < 2 {
        return None;
    }
    let in_tans = shape_obj.get("i").and_then(Value::as_array);
    let out_tans = shape_obj.get("o").and_then(Value::as_array);
    let closed = shape_obj.get("c").and_then(Value::as_bool).unwrap_or(false);

    let pt_at = |arr: &[Value], i: usize| -> [f32; 2] {
        arr.get(i)
            .and_then(Value::as_array)
            .map(|xy| {
                [
                    xy.first().and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    xy.get(1).and_then(Value::as_f64).unwrap_or(0.0) as f32,
                ]
            })
            .unwrap_or([0.0, 0.0])
    };

    let mut pb = PathBuilder::new();
    let v0 = pt_at(verts, 0);
    pb.move_to(v0[0], v0[1]);

    let seg_count = if closed { verts.len() } else { verts.len() - 1 };
    for i in 0..seg_count {
        let next = (i + 1) % verts.len();
        let p0 = pt_at(verts, i);
        let p1 = pt_at(verts, next);
        let o0 = out_tans.map(|a| pt_at(a, i)).unwrap_or([0.0, 0.0]);
        let i1 = in_tans.map(|a| pt_at(a, next)).unwrap_or([0.0, 0.0]);
        if o0[0].abs() < 1e-4 && o0[1].abs() < 1e-4 && i1[0].abs() < 1e-4 && i1[1].abs() < 1e-4 {
            pb.line_to(p1[0], p1[1]);
        } else {
            pb.cubic_to(
                p0[0] + o0[0],
                p0[1] + o0[1],
                p1[0] + i1[0],
                p1[1] + i1[1],
                p1[0],
                p1[1],
            );
        }
    }
    if closed {
        pb.close();
    }
    pb.finish()
}

fn trim_tiny_skia_path(path: &tiny_skia::Path, tm: TrimSpec) -> Option<tiny_skia::Path> {
    let s = tm.start_01.min(tm.end_01);
    let e = tm.start_01.max(tm.end_01);
    if (e - s) <= 0.0005 {
        return None;
    }
    if (e - s) >= 0.9995 {
        return Some(path.clone());
    }

    // Flatten each disjoint subpath (`MoveTo`) separately so unstroked jumps between subpaths
    // never contribute to total arc length or draw phantom connecting segments.
    let mut subpaths: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut cur_sub: Vec<[f32; 2]> = Vec::new();
    let mut cur = [0.0f32, 0.0f32];
    let mut start_pt = [0.0f32, 0.0f32];
    for seg in path.segments() {
        match seg {
            tiny_skia::PathSegment::MoveTo(p) => {
                if cur_sub.len() >= 2 {
                    subpaths.push(std::mem::take(&mut cur_sub));
                } else {
                    cur_sub.clear();
                }
                cur = [p.x, p.y];
                start_pt = cur;
                cur_sub.push(cur);
            }
            tiny_skia::PathSegment::LineTo(p) => {
                if cur_sub.is_empty() {
                    cur_sub.push(cur);
                }
                cur = [p.x, p.y];
                cur_sub.push(cur);
            }
            tiny_skia::PathSegment::QuadTo(c, p) => {
                if cur_sub.is_empty() {
                    cur_sub.push(cur);
                }
                for step in 1..=12 {
                    let t = (step as f32) / 12.0;
                    let mt = 1.0 - t;
                    let x = mt * mt * cur[0] + 2.0 * mt * t * c.x + t * t * p.x;
                    let y = mt * mt * cur[1] + 2.0 * mt * t * c.y + t * t * p.y;
                    cur_sub.push([x, y]);
                }
                cur = [p.x, p.y];
            }
            tiny_skia::PathSegment::CubicTo(c1, c2, p) => {
                if cur_sub.is_empty() {
                    cur_sub.push(cur);
                }
                for step in 1..=16 {
                    let t = (step as f32) / 16.0;
                    let mt = 1.0 - t;
                    let x = mt * mt * mt * cur[0]
                        + 3.0 * mt * mt * t * c1.x
                        + 3.0 * mt * t * t * c2.x
                        + t * t * t * p.x;
                    let y = mt * mt * mt * cur[1]
                        + 3.0 * mt * mt * t * c1.y
                        + 3.0 * mt * t * t * c2.y
                        + t * t * t * p.y;
                    cur_sub.push([x, y]);
                }
                cur = [p.x, p.y];
            }
            tiny_skia::PathSegment::Close => {
                if !cur_sub.is_empty() && (cur[0] - start_pt[0]).hypot(cur[1] - start_pt[1]) > 1e-3
                {
                    cur_sub.push(start_pt);
                    cur = start_pt;
                }
            }
        }
    }
    if cur_sub.len() >= 2 {
        subpaths.push(cur_sub);
    }
    if subpaths.is_empty() {
        return None;
    }

    let mut sub_cums: Vec<Vec<f32>> = Vec::with_capacity(subpaths.len());
    let mut total = 0.0f32;
    for sub in &subpaths {
        let mut cum = Vec::with_capacity(sub.len());
        cum.push(total);
        for pair in sub.windows(2) {
            total += (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
            cum.push(total);
        }
        sub_cums.push(cum);
    }
    if total <= 1e-3 {
        return None;
    }

    let a0 = ((s + tm.offset_01).rem_euclid(1.0)) * total;
    let span = (e - s) * total;
    let a1 = a0 + span;

    let mut pb = PathBuilder::new();
    for (sub, cum) in subpaths.iter().zip(sub_cums.iter()) {
        if a1 <= total {
            append_polyline_arc_slice(&mut pb, sub, cum, a0, a1);
        } else {
            append_polyline_arc_slice(&mut pb, sub, cum, a0, total);
            append_polyline_arc_slice(&mut pb, sub, cum, 0.0, a1 - total);
        }
    }
    pb.finish()
}

fn append_polyline_arc_slice(
    pb: &mut PathBuilder,
    poly: &[[f32; 2]],
    cum_len: &[f32],
    start_d: f32,
    end_d: f32,
) {
    if end_d <= start_d + 1e-4 {
        return;
    }
    let mut started = false;
    for i in 0..(poly.len() - 1) {
        let d0 = cum_len[i];
        let d1 = cum_len[i + 1];
        let seg_len = d1 - d0;
        if seg_len <= 1e-5 || d1 <= start_d || d0 >= end_d {
            continue;
        }
        let t0 = ((start_d - d0) / seg_len).clamp(0.0, 1.0);
        let t1 = ((end_d - d0) / seg_len).clamp(0.0, 1.0);
        let p0 = [
            poly[i][0] + (poly[i + 1][0] - poly[i][0]) * t0,
            poly[i][1] + (poly[i + 1][1] - poly[i][1]) * t0,
        ];
        let p1 = [
            poly[i][0] + (poly[i + 1][0] - poly[i][0]) * t1,
            poly[i][1] + (poly[i + 1][1] - poly[i][1]) * t1,
        ];
        if !started {
            pb.move_to(p0[0], p0[1]);
            started = true;
        }
        pb.line_to(p1[0], p1[1]);
    }
}

// ---- Bodymovin Keyframe Evaluators (Linear, Hold & Cubic-Bezier `i`/`o`) ----

fn eval_prop_f32(prop: Option<&Value>, frame: f32, default: f32) -> f32 {
    let Some(p) = prop else {
        return default;
    };
    let animated = p.get("a").and_then(Value::as_i64).unwrap_or(0) == 1;
    let Some(k) = p.get("k") else {
        return p.as_f64().map(|v| v as f32).unwrap_or(default);
    };
    if !animated {
        return extract_scalar(k, default);
    }
    let Some(kfs) = k.as_array() else {
        return extract_scalar(k, default);
    };
    eval_keyframes_nd::<1>(kfs, frame, [default])[0]
}

fn eval_prop_vec2(prop: Option<&Value>, frame: f32, default: [f32; 2]) -> [f32; 2] {
    let Some(p) = prop else {
        return default;
    };
    let animated = p.get("a").and_then(Value::as_i64).unwrap_or(0) == 1;
    let Some(k) = p.get("k") else {
        return default;
    };
    if !animated {
        if k.as_array()
            .and_then(|a| a.first())
            .is_some_and(Value::is_object)
            && let Some(kfs) = k.as_array()
        {
            return eval_keyframes_nd::<2>(kfs, frame, default);
        }
        return extract_vec::<2>(k, default);
    }
    let Some(kfs) = k.as_array() else {
        return extract_vec::<2>(k, default);
    };
    eval_keyframes_nd::<2>(kfs, frame, default)
}

fn eval_prop_color(prop: Option<&Value>, frame: f32, default: [f32; 3]) -> [f32; 3] {
    let raw = {
        let Some(p) = prop else {
            return default;
        };
        let animated = p.get("a").and_then(Value::as_i64).unwrap_or(0) == 1;
        let Some(k) = p.get("k") else {
            return default;
        };
        if !animated {
            extract_vec::<3>(k, default)
        } else if let Some(kfs) = k.as_array() {
            eval_keyframes_nd::<3>(kfs, frame, default)
        } else {
            extract_vec::<3>(k, default)
        }
    };
    let scale = if raw[0] > 1.001 || raw[1] > 1.001 || raw[2] > 1.001 {
        1.0 / 255.0
    } else {
        1.0
    };
    [
        (raw[0] * scale).clamp(0.0, 1.0),
        (raw[1] * scale).clamp(0.0, 1.0),
        (raw[2] * scale).clamp(0.0, 1.0),
    ]
}

fn extract_scalar(v: &Value, default: f32) -> f32 {
    if let Some(n) = v.as_f64() {
        n as f32
    } else if let Some(arr) = v.as_array() {
        arr.first()
            .and_then(Value::as_f64)
            .map(|n| n as f32)
            .unwrap_or(default)
    } else {
        default
    }
}

fn extract_vec<const N: usize>(v: &Value, default: [f32; N]) -> [f32; N] {
    let mut out = default;
    if let Some(arr) = v.as_array() {
        for (i, slot) in out.iter_mut().enumerate() {
            if let Some(val) = arr.get(i).and_then(Value::as_f64) {
                *slot = val as f32;
            }
        }
    } else if let Some(n) = v.as_f64() {
        out.fill(n as f32);
    }
    out
}

fn eval_keyframes_nd<const N: usize>(kfs: &[Value], frame: f32, default: [f32; N]) -> [f32; N] {
    if kfs.is_empty() {
        return default;
    }
    let first_t = kfs[0].get("t").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    if frame <= first_t || kfs.len() == 1 {
        return kfs[0]
            .get("s")
            .map(|s| extract_vec::<N>(s, default))
            .unwrap_or(default);
    }

    for idx in 0..(kfs.len() - 1) {
        let cur = &kfs[idx];
        let next = &kfs[idx + 1];
        let t0 = cur.get("t").and_then(Value::as_f64).unwrap_or(0.0) as f32;
        let t1 = next.get("t").and_then(Value::as_f64).unwrap_or(t0 as f64) as f32;

        let v0 = cur
            .get("s")
            .map(|s| extract_vec::<N>(s, default))
            .unwrap_or(default);
        let v1 = next
            .get("s")
            .or_else(|| cur.get("e"))
            .map(|s| extract_vec::<N>(s, v0))
            .unwrap_or(v0);

        if frame < t1 {
            if cur.get("h").and_then(Value::as_i64) == Some(1) || (t1 - t0).abs() < 1e-5 {
                return v0;
            }
            let u = ((frame - t0) / (t1 - t0)).clamp(0.0, 1.0);
            let eased = eval_lottie_keyframe_ease(cur, u);
            let mut out = v0;
            for i in 0..N {
                out[i] = v0[i] + (v1[i] - v0[i]) * eased;
            }
            return out;
        }
    }

    let last = &kfs[kfs.len() - 1];
    if let Some(s) = last.get("s") {
        extract_vec::<N>(s, default)
    } else if kfs.len() >= 2
        && let Some(e) = kfs[kfs.len() - 2].get("e")
    {
        extract_vec::<N>(e, default)
    } else {
        default
    }
}

fn eval_lottie_keyframe_ease(kf: &Value, u: f32) -> f32 {
    let Some(o) = kf.get("o") else {
        return u;
    };
    let Some(i) = kf.get("i") else {
        return u;
    };
    let x1 = extract_scalar(o.get("x").unwrap_or(&Value::Null), 0.0).clamp(0.0, 1.0);
    let y1 = extract_scalar(o.get("y").unwrap_or(&Value::Null), 0.0);
    let x2 = extract_scalar(i.get("x").unwrap_or(&Value::Null), 1.0).clamp(0.0, 1.0);
    let y2 = extract_scalar(i.get("y").unwrap_or(&Value::Null), 1.0);
    solve_cubic_bezier_1d(x1, y1, x2, y2, u)
}

fn solve_cubic_bezier_1d(x1: f32, y1: f32, x2: f32, y2: f32, x_target: f32) -> f32 {
    if (x1 - y1).abs() < 1e-4 && (x2 - y2).abs() < 1e-4 {
        return x_target;
    }
    let sample_x = |t: f32| -> f32 {
        let mt = 1.0 - t;
        3.0 * mt * mt * t * x1 + 3.0 * mt * t * t * x2 + t * t * t
    };
    let sample_dx = |t: f32| -> f32 {
        let mt = 1.0 - t;
        3.0 * mt * mt * x1 + 6.0 * mt * t * (x2 - x1) + 3.0 * t * t * (1.0 - x2)
    };
    let sample_y = |t: f32| -> f32 {
        let mt = 1.0 - t;
        3.0 * mt * mt * t * y1 + 3.0 * mt * t * t * y2 + t * t * t
    };

    let mut t = x_target;
    for _ in 0..6 {
        let err = sample_x(t) - x_target;
        if err.abs() < 1e-5 {
            return sample_y(t);
        }
        let dx = sample_dx(t);
        if dx.abs() < 1e-5 {
            break;
        }
        t = (t - err / dx).clamp(0.0, 1.0);
    }

    // Bisection fallback for steep / non-monotonic control tangents.
    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    t = x_target;
    for _ in 0..10 {
        let x = sample_x(t);
        if (x - x_target).abs() < 1e-5 {
            break;
        }
        if x < x_target {
            lo = t;
        } else {
            hi = t;
        }
        t = 0.5 * (lo + hi);
    }
    sample_y(t)
}

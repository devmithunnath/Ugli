//! Caption text and timing are projections of the canonical transcript. Only edits are persisted.
pub mod appearance;
pub mod ass;
pub mod depth_hero;
pub mod edit;
pub mod import;
pub mod jobs;
pub mod placement;
pub mod planner;
mod segment;
pub mod subtitles;
pub mod viral;
use crate::model::word::Word;
pub use segment::{Cue, Projection, WordView, cues};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Rules {
    pub max_chars_per_line: usize,
    pub max_lines: usize,
    pub min_sec: f64,
    pub max_sec: f64,
    pub max_cps: f64,
}
impl Default for Rules {
    fn default() -> Self {
        Self {
            max_chars_per_line: 42,
            max_lines: 2,
            min_sec: 1.,
            max_sec: 7.,
            max_cps: 17.,
        }
    }
}
impl Rules {
    pub fn valid(&self) -> bool {
        (8..=100).contains(&self.max_chars_per_line)
            && (1..=2).contains(&self.max_lines)
            && (0.1..=10.).contains(&self.min_sec)
            && (self.min_sec..=30.).contains(&self.max_sec)
            && (1.0..=60.).contains(&self.max_cps)
    }
}
fn default_highlight_color() -> String {
    "#FF5500".into()
}

fn default_highlight_style() -> String {
    "color".into()
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_default_highlight_color(c: &str) -> bool {
    c == "#FF5500"
}

fn is_default_highlight_style(s: &str) -> bool {
    s == "color"
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Style {
    pub preset: String,
    pub size: String,
    pub background: String,
    pub position: String,
    pub color: String,
    pub avoid_bubble: bool,
    /// Optional short-form kinetic chunk cap (`2..=5` words per cue; `None` keeps sentence grouping).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_words_per_cue: Option<u8>,
    /// Enable word-by-word active speaker highlighting in live preview & burn-in export.
    #[serde(default, skip_serializing_if = "is_false")]
    pub active_word_highlight: bool,
    /// Highlight color in `#RRGGBB` format (default Ugli Pulp `#FF5500`).
    #[serde(
        default = "default_highlight_color",
        skip_serializing_if = "is_default_highlight_color"
    )]
    pub highlight_color: String,
    /// Active-word highlight mode: `"color" | "pill" | "scale_pop"`.
    #[serde(
        default = "default_highlight_style",
        skip_serializing_if = "is_default_highlight_style"
    )]
    pub highlight_style: String,
    /// Optional bundled `SIL OFL-1.1` font ID or family name (e.g. `"font.montserrat"`, `"Anton"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_id: Option<String>,
    /// Optional short-form viral caption preset ID (`"cap.active_word_pill"`, `"cap.karaoke_fill"`, `"cap.single_word_punch"`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "presetId")]
    pub viral_preset: Option<String>,
    /// Optional normalized vertical position (`0.05..=0.95`, e.g. `0.78` for Reels lower-third safe zone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y_norm: Option<f64>,
    /// Optional explicit font size override in 1080-reference pixels (`18.0..=160.0`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "fontSize",
        alias = "fontSizePx"
    )]
    pub font_size_px: Option<f64>,
}
impl Default for Style {
    fn default() -> Self {
        Self {
            preset: "clean".into(),
            size: "medium".into(),
            background: "shadow".into(),
            position: "bottom".into(),
            color: "white".into(),
            avoid_bubble: true,
            max_words_per_cue: None,
            active_word_highlight: false,
            highlight_color: default_highlight_color(),
            highlight_style: default_highlight_style(),
            font_id: None,
            viral_preset: None,
            y_norm: None,
            font_size_px: None,
        }
    }
}
impl Style {
    pub fn valid(&self) -> bool {
        let valid_hex = self.highlight_color.len() == 7
            && self.highlight_color.starts_with('#')
            && self.highlight_color.as_bytes()[1..]
                .iter()
                .all(u8::is_ascii_hexdigit);
        let valid_font = self
            .font_id
            .as_deref()
            .is_none_or(crate::typography::is_allowed_caption_font);
        let valid_viral = self.viral_preset.as_deref().is_none_or(|p| {
            let trimmed = p.trim();
            trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("none")
                || viral::canonical_viral_caption_preset(trimmed).is_some()
        });
        let valid_y = self
            .y_norm
            .is_none_or(|y| y.is_finite() && (0.05..=0.95).contains(&y));
        let valid_font_px = self
            .font_size_px
            .is_none_or(|px| px.is_finite() && (18.0..=160.0).contains(&px));
        ["clean", "bold", "boxed"].contains(&self.preset.as_str())
            && ["small", "medium", "large"].contains(&self.size.as_str())
            && ["shadow", "box", "none"].contains(&self.background.as_str())
            && ["bottom", "top"].contains(&self.position.as_str())
            && ["white", "yellow", "lime", "sky"].contains(&self.color.as_str())
            && self.max_words_per_cue.is_none_or(|n| (1..=8).contains(&n))
            && valid_hex
            && ["color", "pill", "scale_pop"].contains(&self.highlight_style.as_str())
            && valid_font
            && valid_viral
            && valid_y
            && valid_font_px
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Term {
    pub text: String,
    #[serde(default)]
    pub alias: String,
    #[serde(default)]
    pub preserve: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextEdit {
    pub words: Vec<String>,
    pub text: String,
    #[serde(default)]
    pub by: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TrackEdits {
    pub text: Vec<TextEdit>,
    pub split_after: BTreeSet<String>,
    pub merges: Vec<Vec<String>>,
    pub timing: BTreeMap<String, [f64; 2]>,
    pub corrections: BTreeMap<String, String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Translation {
    pub text: String,
    pub status: String,
    pub source_hash: String,
    pub engine: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Captions {
    pub agent_revision: u64,
    pub enabled: bool,
    pub language: String,
    pub hide_fillers: bool,
    pub fix_names: bool,
    pub rules: Rules,
    pub style: Style,
    #[serde(skip_serializing_if = "appearance::Visuals::is_empty")]
    pub visuals: appearance::Visuals,
    pub glossary: Vec<Term>,
    pub edits: TrackEdits,
    pub translations: BTreeMap<String, BTreeMap<String, Translation>>,
    pub consent: BTreeSet<String>,
    #[serde(
        default,
        rename = "passages",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub legacy_passages: BTreeMap<String, serde_json::Value>,
    #[serde(
        default,
        rename = "cutReviews",
        alias = "reviews",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub legacy_cut_reviews: BTreeMap<String, serde_json::Value>,
}
impl Default for Captions {
    fn default() -> Self {
        Self {
            agent_revision: 0,
            enabled: false,
            language: "en".into(),
            hide_fillers: true,
            fix_names: false,
            rules: Rules::default(),
            style: Style::default(),
            visuals: Default::default(),
            glossary: vec![],
            edits: TrackEdits::default(),
            translations: BTreeMap::new(),
            consent: BTreeSet::new(),
            legacy_passages: BTreeMap::new(),
            legacy_cut_reviews: BTreeMap::new(),
        }
    }
}
/// Preserve IDs across stitched chunks or a new ASR pass using a monotone same-token match.
pub fn reconcile_words(previous: &[Word], current: &mut [Word]) {
    let mut groups: HashMap<_, Vec<_>> = HashMap::new();
    for word in previous {
        groups
            .entry((word.source_id, word.norm.as_str()))
            .or_default()
            .push(word);
    }
    let mut last = HashMap::new();
    for word in current {
        let Some(group) = groups.get(&(word.source_id, word.norm.as_str())) else {
            continue;
        };
        let at = word.range.start().0;
        let margin = crate::time::FLICKS_PER_SECOND / 2;
        let min = (at - margin).max(last.get(&word.source_id).copied().unwrap_or(-1) + 1);
        let start = group.partition_point(|w| w.range.start().0 < min);
        if let Some(best) = group[start..]
            .iter()
            .take_while(|w| w.range.start().0 <= at + margin)
            .min_by_key(|w| (w.range.start().0 - at).abs())
        {
            word.id = Some(best.word_id());
            last.insert(word.source_id, best.range.start().0);
        }
    }
}
pub fn source_hash(text: &str) -> String {
    // FNV-1a of visible text is a deterministic change detector, never a credential.
    format!(
        "{:016x}",
        text.bytes()
            .fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b))
                .wrapping_mul(0x100000001b3))
    )
}

impl Term {
    pub fn valid(&self) -> bool {
        !self.text.trim().is_empty()
            && self.text.len() <= 128
            && self.alias.len() <= 128
            && !self
                .text
                .chars()
                .chain(self.alias.chars())
                .any(char::is_control)
    }
}
impl Captions {
    /// The UI reports overrides whose entire anchor disappeared after ASR finished.
    pub fn orphaned_edits(&self, words: &[Word]) -> (usize, String) {
        let live: BTreeSet<_> = words.iter().map(Word::word_id).collect();
        let mut lost = Vec::new();
        for edit in &self.edits.text {
            if !edit.words.iter().any(|w| live.contains(w)) {
                lost.push(format!("text:{}", edit.words.join(",")));
            }
        }
        for id in &self.edits.split_after {
            if !live.contains(id) {
                lost.push(format!("split:{id}"));
            }
        }
        for group in &self.edits.merges {
            if group.iter().filter(|id| live.contains(*id)).count() < 2 {
                lost.push(format!("merge:{}", group.join(",")));
            }
        }
        for id in self
            .visuals
            .positions
            .keys()
            .chain(self.visuals.emphasis.keys())
        {
            if !live.contains(id.trim_start_matches("c-")) {
                lost.push(format!("appearance:{id}"));
            }
        }
        for id in self.edits.timing.keys() {
            if !live.contains(id.trim_start_matches("c-")) {
                lost.push(format!("timing:{id}"));
            }
        }
        for id in self.edits.corrections.keys() {
            if !live.contains(id) {
                lost.push(format!("correction:{id}"));
            }
        }
        lost.sort();
        (lost.len(), source_hash(&lost.join("|")))
    }
    pub fn from_settings(v: &serde_json::Value) -> Self {
        Self {
            enabled: v
                .pointer("/captions/defaultOn")
                .or_else(|| v.pointer("/assistant/features/subtitles"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            fix_names: v
                .pointer("/captions/improveWithAi")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            hide_fillers: v
                .pointer("/captions/hideFillers")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            language: v
                .pointer("/recording/language")
                .and_then(|v| v.as_str())
                .filter(|v| *v != "auto")
                .unwrap_or("en")
                .into(),
            rules: serde_json::from_value(v["captions"]["rules"].clone()).unwrap_or_default(),
            style: serde_json::from_value(v["captions"]["style"].clone()).unwrap_or_default(),
            visuals: appearance::Visuals {
                style: serde_json::from_value(v["captions"]["appearance"].clone())
                    .ok()
                    .filter(appearance::Appearance::valid),
                ..Default::default()
            },
            glossary: serde_json::from_value(v["glossary"]["app"].clone()).unwrap_or_default(),
            ..Default::default()
        }
    }
}

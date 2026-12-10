//! Unified SQLite `FTS5` creative catalog schema and 11-domain typed metadata (`CRE-01`).

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

/// All 11 creative asset domains indexed in `creative_catalog.db`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreativeAssetType {
    Sfx,
    Music,
    Font,
    TextStyle,
    TextAnim,
    CaptionStyle,
    MotionTemplate,
    VectorAnim,
    Icon,
    VideoEffect,
    StylePack,
}

impl CreativeAssetType {
    pub const ALL: [Self; 11] = [
        Self::Sfx,
        Self::Music,
        Self::Font,
        Self::TextStyle,
        Self::TextAnim,
        Self::CaptionStyle,
        Self::MotionTemplate,
        Self::VectorAnim,
        Self::Icon,
        Self::VideoEffect,
        Self::StylePack,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sfx => "sfx",
            Self::Music => "music",
            Self::Font => "font",
            Self::TextStyle => "text_style",
            Self::TextAnim => "text_anim",
            Self::CaptionStyle => "caption_style",
            Self::MotionTemplate => "motion_template",
            Self::VectorAnim => "vector_anim",
            Self::Icon => "icon",
            Self::VideoEffect => "video_effect",
            Self::StylePack => "style_pack",
        }
    }

    /// Parses singular or plural MCP `domain` filter strings (`None` means `"all"`).
    pub fn parse_domain_filter(raw: &str) -> Result<Option<Self>, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Ok(None),
            "sfx" | "sound_effects" => Ok(Some(Self::Sfx)),
            "music" => Ok(Some(Self::Music)),
            "font" | "fonts" => Ok(Some(Self::Font)),
            "text_style" | "text_styles" => Ok(Some(Self::TextStyle)),
            "text_anim" | "text_animations" => Ok(Some(Self::TextAnim)),
            "caption_style" | "caption_styles" => Ok(Some(Self::CaptionStyle)),
            "motion_template" | "motion_templates" => Ok(Some(Self::MotionTemplate)),
            "vector_anim" | "vector_animations" => Ok(Some(Self::VectorAnim)),
            "icon" | "icons" => Ok(Some(Self::Icon)),
            "video_effect" | "video_effects" => Ok(Some(Self::VideoEffect)),
            "style_pack" | "style_packs" => Ok(Some(Self::StylePack)),
            other => Err(format!("Unsupported creative catalog domain `{other}`.")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RendererTier {
    NativeRust,
    Libass,
    Ffmpeg,
    Hyperframes,
    Lottie,
}

impl RendererTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeRust => "native_rust",
            Self::Libass => "libass",
            Self::Ffmpeg => "ffmpeg",
            Self::Hyperframes => "hyperframes",
            Self::Lottie => "lottie",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw {
            "libass" => Self::Libass,
            "ffmpeg" => Self::Ffmpeg,
            "hyperframes" => Self::Hyperframes,
            "lottie" => Self::Lottie,
            _ => Self::NativeRust,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStatus {
    Bundled,
    InstalledPack,
    DownloadableR2,
    UserCustom,
}

impl InstallStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bundled => "bundled",
            Self::InstalledPack => "installed_pack",
            Self::DownloadableR2 => "downloadable_r2",
            Self::UserCustom => "user_custom",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw {
            "installed_pack" => Self::InstalledPack,
            "downloadable_r2" => Self::DownloadableR2,
            "user_custom" => Self::UserCustom,
            _ => Self::Bundled,
        }
    }
}

/// Rust-validated domain-specific metadata stored in `creative_assets.type_meta_json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CreativeTypeMeta {
    Sfx {
        file: String,
        sha256: String,
        sync_at_ms: f64,
        meets: String,
        lufs: f64,
        true_peak_dbtp: f64,
        under_voiceover_db: f64,
        sample_rate: u32,
        channels: u16,
    },
    Music {
        file: String,
        sha256: String,
        bpm: f64,
        genre: String,
        lufs: f64,
        loopable: bool,
        sample_rate: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        composer: Option<String>,
    },
    Font {
        family: String,
        role: String,
        variable: bool,
        scripts: Vec<String>,
        recommended_pairings: Vec<String>,
        files: Vec<String>,
    },
    TextStyle {
        template_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background_hex: Option<String>,
        text_hex: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accent_hex: Option<String>,
    },
    TextAnim {
        preset_id: String,
        tier: u8,
        default_duration_ms: u32,
        ease: String,
    },
    CaptionStyle {
        preset_id: String,
        group_mode: String,
        active_highlight: bool,
        depth_behind_subject: bool,
    },
    MotionTemplate {
        template_id: String,
        engine: String,
        aspect: String,
        default_duration_ms: u32,
    },
    VectorAnim {
        asset_id: String,
        format: String,
        loopable: bool,
    },
    Icon {
        slug: String,
        view_box: String,
        svg_body: String,
    },
    VideoEffect {
        preset_id: String,
        effect_family: String,
        intensity_default: f64,
    },
    StylePack {
        pack_id: String,
        primary_font: String,
        secondary_font: String,
        caption_style: String,
        accent_hex: String,
        ducking_db: f64,
        target_lufs: f64,
    },
}

/// Full universal asset envelope stored in `creative_assets`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreativeAssetRecord {
    pub id: String,
    pub asset_type: CreativeAssetType,
    pub name: String,
    pub description: String,
    pub category: String,
    pub tags_csv: String,
    pub use_cases_csv: String,
    pub renderer_tier: RendererTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub license: String,
    pub source_origin: String,
    pub version: String,
    pub install_status: InstallStatus,
    pub commercial_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params_schema: Option<serde_json::Value>,
    pub type_meta: CreativeTypeMeta,
}

/// Token-compact search hit (`~40–50` tokens per item) returned by `FTS5` `bm25()` queries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreativeCatalogHit {
    pub id: String,
    #[serde(rename = "type")]
    pub asset_type: CreativeAssetType,
    pub name: String,
    pub category: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_at_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meets: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub under_vo_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f64>,
    pub license: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryCount {
    pub asset_type: CreativeAssetType,
    pub category: String,
    pub count: usize,
}

pub const CATALOG_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS creative_assets (
    id              TEXT PRIMARY KEY,
    asset_type      TEXT NOT NULL,
    name            TEXT NOT NULL,
    description     TEXT NOT NULL,
    category        TEXT NOT NULL,
    tags_csv        TEXT NOT NULL,
    use_cases_csv   TEXT NOT NULL,
    renderer_tier   TEXT NOT NULL,
    duration_ms     INTEGER,
    license         TEXT NOT NULL,
    source_origin   TEXT NOT NULL,
    version         TEXT NOT NULL,
    install_status  TEXT NOT NULL,
    commercial_ok   INTEGER NOT NULL DEFAULT 1,
    preview_ref     TEXT,
    params_schema   TEXT,
    type_meta_json  TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_creative_assets_type_cat
    ON creative_assets(asset_type, category);

CREATE VIRTUAL TABLE IF NOT EXISTS creative_assets_fts USING fts5(
    id UNINDEXED,
    name,
    description,
    category,
    tags_csv,
    use_cases_csv,
    content='creative_assets',
    content_rowid='rowid',
    tokenize='porter unicode61'
);

CREATE TRIGGER IF NOT EXISTS creative_assets_ai AFTER INSERT ON creative_assets BEGIN
    INSERT INTO creative_assets_fts(rowid, id, name, description, category, tags_csv, use_cases_csv)
    VALUES (new.rowid, new.id, new.name, new.description, new.category, new.tags_csv, new.use_cases_csv);
END;

CREATE TRIGGER IF NOT EXISTS creative_assets_ad AFTER DELETE ON creative_assets BEGIN
    INSERT INTO creative_assets_fts(creative_assets_fts, rowid, id, name, description, category, tags_csv, use_cases_csv)
    VALUES ('delete', old.rowid, old.id, old.name, old.description, old.category, old.tags_csv, old.use_cases_csv);
END;

CREATE TRIGGER IF NOT EXISTS creative_assets_au AFTER UPDATE ON creative_assets BEGIN
    INSERT INTO creative_assets_fts(creative_assets_fts, rowid, id, name, description, category, tags_csv, use_cases_csv)
    VALUES ('delete', old.rowid, old.id, old.name, old.description, old.category, old.tags_csv, old.use_cases_csv);
    INSERT INTO creative_assets_fts(rowid, id, name, description, category, tags_csv, use_cases_csv)
    VALUES (new.rowid, new.id, new.name, new.description, new.category, new.tags_csv, new.use_cases_csv);
END;
"#;

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(CATALOG_SCHEMA_SQL)
}

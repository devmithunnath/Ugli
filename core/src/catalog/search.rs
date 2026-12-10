//! Safe `FTS5` query compiler and `bm25()` ranked creative catalog search (`CRE-01`).

use super::{
    CatalogError,
    schema::{
        CategoryCount, CreativeAssetRecord, CreativeAssetType, CreativeCatalogHit,
        CreativeTypeMeta, InstallStatus, RendererTier,
    },
};
use rusqlite::{Connection, OptionalExtension, Row, params};

pub const DEFAULT_SEARCH_LIMIT: usize = 8;
pub const MAX_SEARCH_LIMIT: usize = 25;

#[derive(Clone, Debug, Default)]
pub struct CatalogQuery {
    pub domain: Option<CreativeAssetType>,
    pub query: Option<String>,
    pub category: Option<String>,
    pub limit: Option<usize>,
}

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "for", "from", "in", "into", "of", "on", "or", "the", "to", "with",
];

/// Compiles untrusted user/LLM natural-language query text into an injection-safe SQLite FTS5
/// `MATCH` expression using strictly alphanumeric double-quoted prefix tokens joined by `OR`
/// so `bm25()` scores multi-term overlap naturally without syntax errors or operator injection.
pub fn compile_fts5_match_query(raw: &str) -> Option<String> {
    let mut all_tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            if all_tokens.len() < 16 {
                all_tokens.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if !cur.is_empty() && all_tokens.len() < 16 {
        all_tokens.push(cur);
    }
    if all_tokens.is_empty() {
        return None;
    }

    let filtered: Vec<&str> = all_tokens
        .iter()
        .map(String::as_str)
        .filter(|t| !STOP_WORDS.contains(t))
        .collect();
    let chosen: Vec<&str> = if filtered.is_empty() {
        all_tokens.iter().map(String::as_str).collect()
    } else {
        filtered
    };

    let mut exprs = Vec::with_capacity(chosen.len());
    for tok in chosen {
        // Every character in `tok` is strictly `is_alphanumeric()` (zero quotes/colons/wildcards).
        if tok.chars().count() >= 3 {
            exprs.push(format!("\"{tok}\"*"));
        } else {
            exprs.push(format!("\"{tok}\""));
        }
    }
    Some(exprs.join(" OR "))
}

fn parse_asset_type(raw: &str) -> CreativeAssetType {
    CreativeAssetType::parse_domain_filter(raw)
        .ok()
        .flatten()
        .unwrap_or(CreativeAssetType::Sfx)
}

fn row_to_record(row: &Row<'_>) -> rusqlite::Result<CreativeAssetRecord> {
    let type_str: String = row.get(1)?;
    let tier_str: String = row.get(7)?;
    let status_str: String = row.get(12)?;
    let commercial_int: i64 = row.get(13)?;
    let params_str: Option<String> = row.get(15)?;
    let meta_str: String = row.get(16)?;

    let params_schema = params_str.and_then(|s| serde_json::from_str(&s).ok());
    let type_meta: CreativeTypeMeta = serde_json::from_str(&meta_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(16, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(CreativeAssetRecord {
        id: row.get(0)?,
        asset_type: parse_asset_type(&type_str),
        name: row.get(2)?,
        description: row.get(3)?,
        category: row.get(4)?,
        tags_csv: row.get(5)?,
        use_cases_csv: row.get(6)?,
        renderer_tier: RendererTier::parse_str(&tier_str),
        duration_ms: row.get(8)?,
        license: row.get(9)?,
        source_origin: row.get(10)?,
        version: row.get(11)?,
        install_status: InstallStatus::parse_str(&status_str),
        commercial_ok: commercial_int != 0,
        preview_ref: row.get(14)?,
        params_schema,
        type_meta,
    })
}

fn record_to_hit(rec: CreativeAssetRecord) -> CreativeCatalogHit {
    let mut sync_at_sec = None;
    let mut meets = None;
    let mut under_vo_db = None;
    let mut bpm = None;
    match &rec.type_meta {
        CreativeTypeMeta::Sfx {
            sync_at_ms,
            meets: m,
            under_voiceover_db,
            ..
        } => {
            sync_at_sec = Some((*sync_at_ms / 10.0).round() / 100.0);
            meets = Some(m.clone());
            under_vo_db = Some(*under_voiceover_db);
        }
        CreativeTypeMeta::Music { bpm: b, .. } => {
            bpm = Some((*b * 10.0).round() / 10.0);
        }
        _ => {}
    }
    let summary: String = rec.description.chars().take(72).collect();
    CreativeCatalogHit {
        id: rec.id,
        asset_type: rec.asset_type,
        name: rec.name,
        category: rec.category,
        summary,
        duration_ms: rec.duration_ms,
        sync_at_sec,
        meets,
        under_vo_db,
        bpm,
        license: rec.license,
    }
}

fn category_matches_filter(
    domain: Option<CreativeAssetType>,
    row_category_lc: &str,
    filter_lc: &str,
) -> bool {
    if row_category_lc == filter_lc {
        return true;
    }
    if domain == Some(CreativeAssetType::Sfx) {
        return match filter_lc {
            "whooshes" => matches!(
                row_category_lc,
                "whooshes" | "swishes-and-zips" | "swipes" | "reverse-whooshes" | "transitions"
            ),
            "data" => matches!(
                row_category_lc,
                "data" | "digital" | "writing-and-drawing" | "mechanical"
            ),
            "impacts" => matches!(
                row_category_lc,
                "impacts"
                    | "booms-and-bass"
                    | "cinematic-hits"
                    | "risers-and-fallers"
                    | "logo-stings"
                    | "impacts & risers"
            ),
            "ui & pops" | "ui_and_pops" | "ui" | "pops" => matches!(
                row_category_lc,
                "interface"
                    | "pops"
                    | "notifications"
                    | "keyboard"
                    | "appear-and-vanish"
                    | "tones"
                    | "text & ui"
            ),
            "procedural" => row_category_lc == "procedural",
            _ => false,
        };
    }
    false
}

pub fn search_assets(
    conn: &Connection,
    q: &CatalogQuery,
) -> Result<Vec<CreativeCatalogHit>, CatalogError> {
    let limit = q
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let domain_str = q.domain.map(|d| d.as_str().to_string());
    let category_str = q
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let is_sfx_group_alias = q.domain == Some(CreativeAssetType::Sfx)
        && matches!(
            category_str.as_deref(),
            Some("whooshes" | "data" | "impacts" | "ui & pops" | "ui_and_pops" | "ui" | "pops")
        );
    let sql_cat = if is_sfx_group_alias {
        None
    } else {
        category_str.as_deref()
    };
    let sql_limit = if is_sfx_group_alias {
        400i64
    } else {
        limit as i64
    };
    let fts_match = q.query.as_deref().and_then(compile_fts5_match_query);

    let mut records = Vec::new();
    if let Some(fts_expr) = fts_match {
        let mut stmt = conn.prepare(
            "SELECT a.id, a.asset_type, a.name, a.description, a.category, a.tags_csv,
                    a.use_cases_csv, a.renderer_tier, a.duration_ms, a.license,
                    a.source_origin, a.version, a.install_status, a.commercial_ok,
                    a.preview_ref, a.params_schema, a.type_meta_json
             FROM creative_assets_fts f
             JOIN creative_assets a ON a.rowid = f.rowid
             WHERE creative_assets_fts MATCH ?1
               AND (?2 IS NULL OR a.asset_type = ?2)
               AND (?3 IS NULL OR lower(a.category) = ?3)
               AND a.commercial_ok = 1
             ORDER BY bm25(creative_assets_fts, 0.0, 3.0, 1.5, 2.0, 2.5, 3.0) ASC, a.id ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![fts_expr, domain_str, sql_cat, sql_limit],
            row_to_record,
        )?;
        for r in rows {
            records.push(r?);
        }
    } else {
        let mut stmt = conn.prepare(
            "SELECT a.id, a.asset_type, a.name, a.description, a.category, a.tags_csv,
                    a.use_cases_csv, a.renderer_tier, a.duration_ms, a.license,
                    a.source_origin, a.version, a.install_status, a.commercial_ok,
                    a.preview_ref, a.params_schema, a.type_meta_json
             FROM creative_assets a
             WHERE (?1 IS NULL OR a.asset_type = ?1)
               AND (?2 IS NULL OR lower(a.category) = ?2)
               AND a.commercial_ok = 1
             ORDER BY a.asset_type ASC, a.category ASC, a.name ASC, a.id ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![domain_str, sql_cat, sql_limit], row_to_record)?;
        for r in rows {
            records.push(r?);
        }
    }
    if let Some(ref cat_lc) = category_str
        && is_sfx_group_alias
    {
        records.retain(|rec| {
            category_matches_filter(q.domain, &rec.category.to_ascii_lowercase(), cat_lc)
        });
        records.truncate(limit);
    }
    Ok(records.into_iter().map(record_to_hit).collect())
}

pub fn get_asset_by_id(
    conn: &Connection,
    asset_id: &str,
) -> Result<Option<CreativeAssetRecord>, CatalogError> {
    let trimmed = asset_id.trim();
    let mut stmt = conn.prepare(
        "SELECT id, asset_type, name, description, category, tags_csv,
                use_cases_csv, renderer_tier, duration_ms, license,
                source_origin, version, install_status, commercial_ok,
                preview_ref, params_schema, type_meta_json
         FROM creative_assets
         WHERE id = ?1",
    )?;
    if let Some(rec) = stmt.query_row(params![trimmed], row_to_record).optional()? {
        return Ok(Some(rec));
    }
    if let Some(slug) = trimmed.strip_prefix("tpl.") {
        let alias = format!("native.{slug}");
        return Ok(stmt.query_row(params![alias], row_to_record).optional()?);
    }
    Ok(None)
}

pub fn list_categories(
    conn: &Connection,
    domain: Option<CreativeAssetType>,
) -> Result<Vec<CategoryCount>, CatalogError> {
    let domain_str = domain.map(|d| d.as_str().to_string());
    let mut stmt = conn.prepare(
        "SELECT asset_type, category, COUNT(*)
         FROM creative_assets
         WHERE (?1 IS NULL OR asset_type = ?1) AND commercial_ok = 1
         GROUP BY asset_type, category
         ORDER BY asset_type ASC, category ASC",
    )?;
    let rows = stmt.query_map(params![domain_str], |row| {
        let t: String = row.get(0)?;
        let cat: String = row.get(1)?;
        let cnt: i64 = row.get(2)?;
        Ok(CategoryCount {
            asset_type: parse_asset_type(&t),
            category: cat,
            count: cnt.max(0) as usize,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

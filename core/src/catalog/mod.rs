//! Unified SQLite `FTS5` Creative Asset Catalog (`CRE-01`).
//!
//! Indexes all 11 creative domains (`sfx`, `music`, `font`, `text_style`, `text_anim`,
//! `caption_style`, `motion_template`, `vector_anim`, `icon`, `video_effect`, `style_pack`)
//! with Porter-stemmed `bm25()` ranking in `< 3 ms` and zero external vector-DB bloat.

pub mod packs_download;
pub mod schema;
pub mod search;
pub mod seed;
pub mod style_packs;
pub mod validators;

use crate::settings::paths::OsPaths;
use rusqlite::Connection;
use schema::{
    CategoryCount, CreativeAssetRecord, CreativeAssetType, CreativeCatalogHit, init_schema,
};
use search::{CatalogQuery, get_asset_by_id, list_categories, search_assets};
use seed::{SeedSummary, seed_catalog, upsert_asset};
use std::{fs, path::Path};

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("SQLite catalog error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Catalog I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Invalid creative asset manifest: {0}")]
    InvalidManifest(String),
}

pub struct CreativeCatalog {
    conn: Connection,
}

impl CreativeCatalog {
    /// Opens an in-memory `FTS5` catalog and seeds all 11 built-in + `creative_dir` domains.
    pub fn open_in_memory_seeded(
        creative_dir: Option<&Path>,
    ) -> Result<(Self, SeedSummary), CatalogError> {
        let mut conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        let summary = seed_catalog(&mut conn, creative_dir)?;
        Ok((Self { conn }, summary))
    }

    /// Opens or builds a persistent SQLite `FTS5` catalog file on disk.
    pub fn open_file_seeded(
        db_path: &Path,
        creative_dir: Option<&Path>,
    ) -> Result<(Self, SeedSummary), CatalogError> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        init_schema(&conn)?;
        let summary = seed_catalog(&mut conn, creative_dir)?;
        Ok((Self { conn }, summary))
    }

    /// Opens the default Ugli creative catalog using `OsPaths::resolve()` (falling back to in-memory).
    pub fn open_default() -> Result<Self, CatalogError> {
        if let Some(paths) = OsPaths::resolve() {
            let creative_opt = paths
                .creative_resources_dir
                .is_dir()
                .then_some(paths.creative_resources_dir.as_path());
            let (cat, _) = Self::open_in_memory_seeded(creative_opt)?;
            return Ok(cat);
        }
        let (cat, _) = Self::open_in_memory_seeded(None)?;
        Ok(cat)
    }

    pub fn search(&self, query: &CatalogQuery) -> Result<Vec<CreativeCatalogHit>, CatalogError> {
        search_assets(&self.conn, query)
    }

    pub fn get_asset(&self, asset_id: &str) -> Result<Option<CreativeAssetRecord>, CatalogError> {
        get_asset_by_id(&self.conn, asset_id)
    }

    pub fn categories(
        &self,
        domain: Option<CreativeAssetType>,
    ) -> Result<Vec<CategoryCount>, CatalogError> {
        list_categories(&self.conn, domain)
    }

    pub fn upsert_custom_asset(&mut self, rec: &CreativeAssetRecord) -> Result<(), CatalogError> {
        let tx = self.conn.transaction()?;
        upsert_asset(&tx, rec)?;
        tx.commit()?;
        Ok(())
    }

    pub fn total_count(&self) -> Result<usize, CatalogError> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM creative_assets", [], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    /// Runs SQLite FTS5's built-in external-content `integrity-check` command to verify that
    /// `creative_assets_fts` matches `creative_assets` across inserts, updates, and WAL re-opens.
    pub fn verify_fts_integrity(&self) -> Result<(), CatalogError> {
        self.conn.execute(
            "INSERT INTO creative_assets_fts(creative_assets_fts) VALUES('integrity-check')",
            [],
        )?;
        Ok(())
    }
}

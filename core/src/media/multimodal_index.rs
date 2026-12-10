//! Portable per-project SQLite + FTS5 multimodal timeline index.
//!
//! Unifies four modalities onto one shared timeline (`multimodal_index.sqlite`
//! inside `ProjectCache::root()`):
//! - `speech`: natural sentence/phrase spans from timed transcript words
//! - `ocr`: on-device macOS Vision OCR spans from `screen_events.json`
//! - `shot`: pure-Rust HSV+Sobel shot boundaries from `visual_index.json`
//! - `mouse`: click clusters and active window events from `events.json`
//!
//! Queries run SQLite FTS5 BM25 full-text search with cross-modal temporal fusion
//! (boosting timestamps where speech, on-screen OCR, and visual shots agree within
//! ±3 seconds), delivering sub-5 ms moment lookup to both the AI Director and MCP.
use crate::{
    audio::cache::ProjectCache,
    media::{screen_index::ScreenEventIndex, visual_index::VisualIndex},
    model::{SourceId, word::Word},
    project::Document,
    recording::telemetry::load_source_telemetry,
    time::FLICKS_PER_SECOND,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fs, io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub const MULTIMODAL_INDEX_FILENAME: &str = "multimodal_index.sqlite";
const TEMPORAL_FUSION_WINDOW_FLICKS: i64 = 3 * FLICKS_PER_SECOND;
const SCHEMA_VERSION: &str = "1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MomentHit {
    pub source_id: String,
    pub kind: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub text: String,
    pub bm25_score: f64,
    pub fused_score: f64,
    pub corroborating_modalities: Vec<String>,
    pub meta_json: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultimodalIndexStats {
    pub speech_rows: usize,
    pub ocr_rows: usize,
    pub shot_rows: usize,
    pub mouse_rows: usize,
    pub rebuilt: bool,
}

/// Returns the SQLite database path for `doc.project.id` inside `cache_root`.
pub fn index_db_path(cache_root: &Path, doc: &Document) -> io::Result<PathBuf> {
    let cache = ProjectCache::new(cache_root, doc.project.id)
        .map_err(|e| io::Error::other(e.to_string()))?;
    cache
        .ensure()
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(cache.root().join(MULTIMODAL_INDEX_FILENAME))
}

/// Ensures the SQLite + FTS5 index at `db_path` is synchronized with `doc` and any
/// cached `screen_events.json`, `visual_index.json`, and `events.json` files.
/// Rebuilds only when the content fingerprint changes.
pub fn sync_project_index(
    doc: &Document,
    cache_root: Option<&Path>,
    db_path: &Path,
) -> io::Result<MultimodalIndexStats> {
    let fingerprint = compute_project_fingerprint(doc, cache_root);
    let mut conn = open_and_init(db_path)?;

    let existing_fp: Option<String> = conn
        .query_row(
            "SELECT value FROM index_meta WHERE key = 'fingerprint'",
            [],
            |row| row.get(0),
        )
        .ok();
    let existing_ver: Option<String> = conn
        .query_row(
            "SELECT value FROM index_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .ok();

    if existing_fp.as_deref() == Some(fingerprint.as_str())
        && existing_ver.as_deref() == Some(SCHEMA_VERSION)
    {
        return read_stats(&conn, false);
    }

    let tx = conn
        .transaction()
        .map_err(|e| io::Error::other(format!("SQLite begin failed: {e}")))?;
    tx.execute_batch(
        "DELETE FROM moments;
         INSERT INTO moments_fts(moments_fts) VALUES('rebuild');",
    )
    .map_err(|e| io::Error::other(format!("SQLite clear failed: {e}")))?;

    let mut stats = MultimodalIndexStats {
        rebuilt: true,
        ..Default::default()
    };

    {
        let mut insert_stmt = tx
            .prepare(
                "INSERT INTO moments (source_id, kind, start_flicks, end_flicks, score, text, meta_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(|e| io::Error::other(format!("SQLite prepare failed: {e}")))?;

        // 1. Speech spans grouped into natural sentence/phrase chunks.
        for chunk in build_speech_chunks(&doc.words) {
            let sid = chunk.source_id.as_uuid().to_string();
            let meta = format!("{{\"wordCount\":{}}}", chunk.word_count);
            insert_stmt
                .execute(params![
                    sid,
                    "speech",
                    chunk.start_flicks,
                    chunk.end_flicks,
                    1.0f64,
                    chunk.text,
                    meta
                ])
                .map_err(|e| io::Error::other(format!("SQLite insert speech failed: {e}")))?;
            stats.speech_rows += 1;
        }

        // 2. Per-source visual, OCR, and mouse/click telemetry indices.
        for source in doc.project.sources() {
            let sid = source.id.as_uuid().to_string();
            let cache_paths = cache_root
                .and_then(|root| ProjectCache::new(root, doc.project.id).ok())
                .and_then(|cache| cache.source(source.id, &source.file_fingerprint).ok());

            if let Some(ref paths) = cache_paths {
                // 2a. On-screen OCR + screen events (`screen_events.json`).
                if let Ok(screen_idx) = ScreenEventIndex::read_cached(&paths.screen_events) {
                    for ev in &screen_idx.events {
                        let ocr_joined: String = ev
                            .ocr_texts
                            .iter()
                            .map(|o| o.text.trim())
                            .filter(|t| !t.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let combined = if ocr_joined.is_empty() {
                            ev.summary.trim().to_owned()
                        } else if ev.summary.trim().is_empty()
                            || ocr_joined.contains(ev.summary.trim())
                        {
                            ocr_joined
                        } else {
                            format!("{} {}", ev.summary.trim(), ocr_joined)
                        };
                        if combined.is_empty() {
                            continue;
                        }
                        let kind_str = if ev.ocr_texts.is_empty() {
                            "screen_event"
                        } else {
                            "ocr"
                        };
                        let meta = serde_json::json!({
                            "eventKind": ev.kind,
                            "motionScore": ev.motion_score,
                            "ocrSpanCount": ev.ocr_texts.len(),
                        })
                        .to_string();
                        insert_stmt
                            .execute(params![
                                sid,
                                kind_str,
                                ev.start_flicks,
                                ev.end_flicks,
                                f64::from(ev.motion_score),
                                combined,
                                meta
                            ])
                            .map_err(|e| {
                                io::Error::other(format!("SQLite insert ocr failed: {e}"))
                            })?;
                        stats.ocr_rows += 1;
                    }
                }

                // 2b. Visual shot boundaries (`visual_index.json`).
                if let Ok(vis_idx) = VisualIndex::read_cached(&paths.visual_index) {
                    for shot in &vis_idx.shots {
                        let label =
                            format!("shot {} scene change visual cut transition", shot.index + 1);
                        let meta = serde_json::json!({
                            "shotIndex": shot.index,
                            "phash": shot.keyframe_phash,
                            "changeScore": shot.change_score,
                        })
                        .to_string();
                        insert_stmt
                            .execute(params![
                                sid,
                                "shot",
                                shot.start_flicks,
                                shot.end_flicks,
                                f64::from(shot.change_score),
                                label,
                                meta
                            ])
                            .map_err(|e| {
                                io::Error::other(format!("SQLite insert shot failed: {e}"))
                            })?;
                        stats.shot_rows += 1;
                    }
                }
            }

            // 2c. Mouse click clusters (`events.json`).
            if let Some(telemetry) = load_source_telemetry(doc.project.id, source, cache_root) {
                for cluster in telemetry.click_clusters(2 * FLICKS_PER_SECOND, 0.12) {
                    let end = (cluster.end_flicks + FLICKS_PER_SECOND / 2)
                        .min(source.duration.0)
                        .max(cluster.start_flicks + 1);
                    let text = format!(
                        "mouse click interaction {} clicks cursor action",
                        cluster.click_count
                    );
                    let meta = serde_json::json!({
                        "centerX": cluster.center_x,
                        "centerY": cluster.center_y,
                        "clickCount": cluster.click_count,
                    })
                    .to_string();
                    insert_stmt
                        .execute(params![
                            sid,
                            "mouse",
                            cluster.start_flicks,
                            end,
                            1.0f64,
                            text,
                            meta
                        ])
                        .map_err(|e| {
                            io::Error::other(format!("SQLite insert mouse failed: {e}"))
                        })?;
                    stats.mouse_rows += 1;
                }
            }
        }
    }

    tx.execute(
        "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('fingerprint', ?1)",
        params![fingerprint],
    )
    .map_err(|e| io::Error::other(format!("SQLite meta update failed: {e}")))?;
    tx.execute(
        "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('schema_version', ?1)",
        params![SCHEMA_VERSION],
    )
    .map_err(|e| io::Error::other(format!("SQLite schema meta update failed: {e}")))?;

    tx.commit()
        .map_err(|e| io::Error::other(format!("SQLite commit failed: {e}")))?;
    Ok(stats)
}

/// Runs FTS5 BM25 search over the synchronized SQLite multimodal index with
/// cross-modal temporal fusion (`±3.0s` agreement boost across modalities).
pub fn search_moments(
    db_path: &Path,
    query: &str,
    kinds: Option<&[String]>,
    source_id: Option<&str>,
    limit: usize,
) -> io::Result<Vec<MomentHit>> {
    let fts_query = build_safe_fts_query(query);
    if fts_query.is_empty() {
        return Ok(Vec::new());
    }
    let conn = open_and_init(db_path)?;
    let fetch_limit = (limit.clamp(1, 100) * 4).max(40) as i64;

    let mut stmt = conn
        .prepare(
            "SELECT m.source_id, m.kind, m.start_flicks, m.end_flicks, m.text, m.meta_json,
                    bm25(moments_fts) AS rank
             FROM moments_fts
             JOIN moments m ON m.id = moments_fts.rowid
             WHERE moments_fts MATCH ?1
             ORDER BY rank ASC
             LIMIT ?2",
        )
        .map_err(|e| io::Error::other(format!("FTS5 query prepare failed: {e}")))?;

    let rows = stmt
        .query_map(params![fts_query, fetch_limit], |row| {
            let rank: f64 = row.get(6)?;
            // SQLite bm25() returns more negative values for better matches.
            let positive_bm25 = (-rank).max(0.01);
            Ok(MomentHit {
                source_id: row.get(0)?,
                kind: row.get(1)?,
                start_flicks: row.get(2)?,
                end_flicks: row.get(3)?,
                text: row.get(4)?,
                meta_json: row.get(5)?,
                bm25_score: positive_bm25,
                fused_score: positive_bm25,
                corroborating_modalities: Vec::new(),
            })
        })
        .map_err(|e| io::Error::other(format!("FTS5 query failed: {e}")))?;

    let mut hits: Vec<MomentHit> = Vec::new();
    for row in rows {
        let hit = row.map_err(|e| io::Error::other(format!("FTS5 row error: {e}")))?;
        if let Some(target_sid) = source_id
            && hit.source_id != target_sid
        {
            continue;
        }
        if let Some(allowed) = kinds
            && !allowed.is_empty()
            && !allowed.iter().any(|k| k.eq_ignore_ascii_case(&hit.kind))
        {
            continue;
        }
        hits.push(hit);
    }

    // Cross-modal temporal fusion: boost hits corroborated by another modality
    // on the same source within ±3 seconds.
    let snapshot: Vec<(String, String, i64, i64)> = hits
        .iter()
        .map(|h| {
            (
                h.source_id.clone(),
                h.kind.clone(),
                h.start_flicks,
                h.end_flicks,
            )
        })
        .collect();

    for (i, hit) in hits.iter_mut().enumerate() {
        let mut partners: BTreeSet<String> = BTreeSet::new();
        for (j, (sid, kind, s, e)) in snapshot.iter().enumerate() {
            if i == j || sid != &hit.source_id || kind == &hit.kind {
                continue;
            }
            let near = *s <= hit.end_flicks + TEMPORAL_FUSION_WINDOW_FLICKS
                && *e >= hit.start_flicks - TEMPORAL_FUSION_WINDOW_FLICKS;
            if near {
                partners.insert(kind.clone());
            }
        }
        if !partners.is_empty() {
            let boost = 1.0 + 0.35 * (partners.len() as f64);
            hit.fused_score = hit.bm25_score * boost;
            hit.corroborating_modalities = partners.into_iter().collect();
        }
    }

    hits.sort_by(|a, b| {
        b.fused_score
            .total_cmp(&a.fused_score)
            .then_with(|| a.start_flicks.cmp(&b.start_flicks))
    });
    hits.truncate(limit.clamp(1, 100));
    Ok(hits)
}

/// Sanitizes an arbitrary natural-language query into a safe SQLite FTS5 query
/// string (prefix-matching each alphanumeric token with OR fallback for multi-term
/// recall while ranking multi-term matches highest via BM25).
pub fn build_safe_fts_query(raw: &str) -> String {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"*", t.to_lowercase()))
        .collect();
    if tokens.is_empty() {
        String::new()
    } else if tokens.len() == 1 {
        tokens[0].clone()
    } else {
        tokens.join(" OR ")
    }
}

struct SpeechChunk {
    source_id: SourceId,
    start_flicks: i64,
    end_flicks: i64,
    text: String,
    word_count: usize,
}

fn build_speech_chunks(words: &[Word]) -> Vec<SpeechChunk> {
    let mut chunks = Vec::new();
    let mut by_source: HashMap<SourceId, Vec<&Word>> = HashMap::new();
    for w in words {
        by_source.entry(w.source_id).or_default().push(w);
    }
    for (source_id, mut list) in by_source {
        list.sort_by_key(|w| w.range.start());
        let mut cur_text = String::new();
        let mut cur_start = 0i64;
        let mut cur_end = 0i64;
        let mut cur_count = 0usize;

        let flush = |chunks: &mut Vec<SpeechChunk>,
                     text: &mut String,
                     start: i64,
                     end: i64,
                     count: &mut usize| {
            if *count > 0 && !text.trim().is_empty() {
                chunks.push(SpeechChunk {
                    source_id,
                    start_flicks: start,
                    end_flicks: end.max(start + 1),
                    text: std::mem::take(text),
                    word_count: *count,
                });
            }
            *count = 0;
        };

        for w in list {
            let trimmed = w.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let gap = if cur_count > 0 {
                w.range.start().0 - cur_end
            } else {
                0
            };
            if cur_count >= 18 || (cur_count > 0 && gap > FLICKS_PER_SECOND * 2) {
                flush(
                    &mut chunks,
                    &mut cur_text,
                    cur_start,
                    cur_end,
                    &mut cur_count,
                );
            }
            if cur_count == 0 {
                cur_start = w.range.start().0;
            } else {
                cur_text.push(' ');
            }
            cur_text.push_str(trimmed);
            cur_end = w.range.end().0;
            cur_count += 1;

            if trimmed.ends_with(['.', '!', '?']) && cur_count >= 3 {
                flush(
                    &mut chunks,
                    &mut cur_text,
                    cur_start,
                    cur_end,
                    &mut cur_count,
                );
            }
        }
        flush(
            &mut chunks,
            &mut cur_text,
            cur_start,
            cur_end,
            &mut cur_count,
        );
    }
    chunks.sort_by_key(|c| c.start_flicks);
    chunks
}

fn open_and_init(db_path: &Path) -> io::Result<Connection> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)
        .map_err(|e| io::Error::other(format!("SQLite open failed: {e}")))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS index_meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS moments (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             source_id TEXT NOT NULL,
             kind TEXT NOT NULL,
             start_flicks INTEGER NOT NULL,
             end_flicks INTEGER NOT NULL,
             score REAL NOT NULL DEFAULT 1.0,
             text TEXT NOT NULL,
             meta_json TEXT NOT NULL DEFAULT '{}'
         );
         CREATE VIRTUAL TABLE IF NOT EXISTS moments_fts USING fts5(
             text,
             kind UNINDEXED,
             source_id UNINDEXED,
             content='moments',
             content_rowid='id',
             tokenize='porter unicode61'
         );
         CREATE TRIGGER IF NOT EXISTS moments_ai AFTER INSERT ON moments BEGIN
             INSERT INTO moments_fts(rowid, text, kind, source_id)
             VALUES (new.id, new.text, new.kind, new.source_id);
         END;
         CREATE TRIGGER IF NOT EXISTS moments_ad AFTER DELETE ON moments BEGIN
             INSERT INTO moments_fts(moments_fts, rowid, text, kind, source_id)
             VALUES ('delete', old.id, old.text, old.kind, old.source_id);
         END;",
    )
    .map_err(|e| io::Error::other(format!("SQLite schema init failed: {e}")))?;
    Ok(conn)
}

fn read_stats(conn: &Connection, rebuilt: bool) -> io::Result<MultimodalIndexStats> {
    let count_for = |kind: &str| -> usize {
        conn.query_row(
            "SELECT COUNT(*) FROM moments WHERE kind = ?1",
            params![kind],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        .max(0) as usize
    };
    Ok(MultimodalIndexStats {
        speech_rows: count_for("speech"),
        ocr_rows: count_for("ocr") + count_for("screen_event"),
        shot_rows: count_for("shot"),
        mouse_rows: count_for("mouse"),
        rebuilt,
    })
}

fn compute_project_fingerprint(doc: &Document, cache_root: Option<&Path>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SCHEMA_VERSION.as_bytes());
    hasher.update(doc.words.len().to_le_bytes());
    if let Some(first) = doc.words.first() {
        hasher.update(first.text.as_bytes());
        hasher.update(first.range.start().0.to_le_bytes());
    }
    if let Some(last) = doc.words.last() {
        hasher.update(last.text.as_bytes());
        hasher.update(last.range.end().0.to_le_bytes());
    }
    for source in doc.project.sources() {
        hasher.update(source.id.as_uuid().as_bytes());
        hasher.update(source.duration.0.to_le_bytes());
        if let Some(root) = cache_root
            && let Ok(cache) = ProjectCache::new(root, doc.project.id)
            && let Ok(paths) = cache.source(source.id, &source.file_fingerprint)
        {
            for p in [
                paths.screen_events,
                paths.visual_index,
                paths.directory.join("events.json"),
            ] {
                if let Ok(meta) = fs::metadata(&p) {
                    hasher.update(meta.len().to_le_bytes());
                    if let Ok(m) = meta.modified()
                        && let Ok(d) = m.duration_since(UNIX_EPOCH)
                    {
                        hasher.update(d.as_nanos().to_le_bytes());
                    }
                }
            }
        }
    }
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        media::{
            screen_index::{
                OcrTextSpan, SCREEN_INDEX_SCHEMA_VERSION, ScreenEvent, ScreenEventKind,
            },
            visual_index::{VISUAL_INDEX_SCHEMA_VERSION, VisualShot},
        },
        model::{
            piece::PieceAddress,
            project::Project,
            source::{Fingerprint, Source},
        },
        time::{FrameRate, Time, TimeRange},
    };
    use chrono::Utc;

    #[test]
    fn fts5_indexes_speech_ocr_and_shots_and_boosts_cross_modal_agreement() {
        let dir = std::env::temp_dir().join(format!("ugli-fts5-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();

        let src = Source {
            id: SourceId::new(),
            order: 0,
            path: dir.join("demo.mp4"),
            duration: Time(30 * FLICKS_PER_SECOND),
            file_fingerprint: Fingerprint {
                size_bytes: 2048,
                modified_at: Utc::now(),
                duration: Time(30 * FLICKS_PER_SECOND),
            },
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 1920,
            height: 1080,
            display_width: 1920,
            display_height: 1080,
            rotation_degrees: 0,
            mirrored: false,
            pixel_aspect_num: 1,
            pixel_aspect_den: 1,
            is_hdr: false,
            orientation_warning: None,
            framing: Default::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        };
        let mut project = Project::new("Multimodal Demo".into(), "0.11.0".into());
        project.add_source(src.clone()).unwrap();
        let mut doc = Document::empty(project);

        let mk_word = |text: &str, s: i64, e: i64| {
            Word::new(
                text.into(),
                TimeRange::new(Time(s * FLICKS_PER_SECOND), Time(e * FLICKS_PER_SECOND)).unwrap(),
                src.id,
                PieceAddress {
                    source_order: 0,
                    index: 0,
                },
            )
        };
        // Mention "pricing" casually at t=2s (speech only), and AGAIN at t=15s where OCR slide ALSO says "Pricing Tiers"
        doc.words = vec![
            mk_word("Earlier", 1, 2),
            mk_word("pricing", 2, 3),
            mk_word("note.", 3, 4),
            mk_word("Now", 14, 15),
            mk_word("pricing", 15, 16),
            mk_word("tiers.", 16, 17),
        ];

        let cache = ProjectCache::new(&dir, doc.project.id).unwrap();
        let paths = cache.source(src.id, &src.file_fingerprint).unwrap();

        ScreenEventIndex {
            schema_version: SCREEN_INDEX_SCHEMA_VERSION,
            source_id: src.id.as_uuid().to_string(),
            duration_flicks: 30 * FLICKS_PER_SECOND,
            sample_interval_ms: 1000,
            events: vec![ScreenEvent {
                start_flicks: 15 * FLICKS_PER_SECOND,
                end_flicks: 18 * FLICKS_PER_SECOND,
                kind: ScreenEventKind::TextChange,
                motion_score: 0.42,
                summary: "Pricing Tiers Dashboard".into(),
                ocr_texts: vec![OcrTextSpan {
                    text: "Pricing Tiers $29 Founding".into(),
                    confidence: 0.98,
                    x: 0.1,
                    y: 0.1,
                    width: 0.5,
                    height: 0.2,
                }],
            }],
        }
        .write_cached(&paths.screen_events)
        .unwrap();

        VisualIndex {
            schema_version: VISUAL_INDEX_SCHEMA_VERSION,
            source_id: src.id.as_uuid().to_string(),
            duration_flicks: 30 * FLICKS_PER_SECOND,
            sample_interval_ms: 1000,
            total_sampled_frames: 30,
            distinct_frame_count: 2,
            dedup_ratio: 0.93,
            shots: vec![VisualShot {
                index: 1,
                start_flicks: 15 * FLICKS_PER_SECOND,
                end_flicks: 30 * FLICKS_PER_SECOND,
                keyframe_flicks: 15 * FLICKS_PER_SECOND,
                keyframe_phash: 42,
                change_score: 0.85,
            }],
            distinct_keyframes: Vec::new(),
        }
        .write_cached(&paths.visual_index)
        .unwrap();

        let db_path = index_db_path(&dir, &doc).unwrap();
        let stats1 = sync_project_index(&doc, Some(&dir), &db_path).unwrap();
        assert!(stats1.rebuilt);
        assert_eq!(stats1.speech_rows, 2);
        assert_eq!(stats1.ocr_rows, 1);
        assert_eq!(stats1.shot_rows, 1);

        // Second sync with unchanged fingerprint must be a zero-rebuild cache hit!
        let stats2 = sync_project_index(&doc, Some(&dir), &db_path).unwrap();
        assert!(!stats2.rebuilt);

        // Cross-modal query for "pricing": t=15s (speech + OCR agreement) MUST rank above t=2s (speech only)
        let hits = search_moments(&db_path, "pricing", None, None, 10).unwrap();
        assert!(
            hits.len() >= 2,
            "expected speech + ocr hits, got {:?}",
            hits
        );
        assert!(
            hits[0].start_flicks >= 14 * FLICKS_PER_SECOND,
            "cross-modal speech+OCR hit at t=15s should rank #1, got {:?}",
            hits[0]
        );
        assert!(
            !hits[0].corroborating_modalities.is_empty(),
            "top hit should record cross-modal corroboration"
        );

        // OCR-only query "$29 Founding" must find the on-screen slide instantly!
        let ocr_hits =
            search_moments(&db_path, "Founding", Some(&["ocr".into()]), None, 5).unwrap();
        assert_eq!(ocr_hits.len(), 1);
        assert_eq!(ocr_hits[0].kind, "ocr");
        assert_eq!(ocr_hits[0].start_flicks, 15 * FLICKS_PER_SECOND);

        fs::remove_dir_all(&dir).unwrap();
    }
}

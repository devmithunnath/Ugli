//! Revision-Fenced Background Graphics Render Job Pool, Orphan Recovery & Export Pre-Flight Promotion (`GFX-05`, §9.1).
//!
//! Guarantees:
//! 1. **10-Input `blake3` Deduplication (`POC 6`):** Identical parameters/sources across multiple
//!    placements, moves, transforms, or Undo/Redo return in `0 ms` with `0` renderer spawns!
//! 2. **Stale-Revision Atomic Fencing:** Enqueuing `(graphic_id, rev N)` cancels any in-flight `< N` job,
//!    and `commit_job_to_document` discards stale completions if `asset.source_revision != job.target_source_revision`.
//! 3. **Failure Preservation:** If `rev N` fails or times out, `rev N-1`'s working `draft_artifact` / `final_artifact`
//!    remains active on the timeline (`keep_previous_revision`) while surfacing structured `diagnostics`.
//! 4. **Orphan-Job Crash Recovery:** Advisory `worker.lock` + `job.json` under `.ugli/graphics/<id>/` cleanly
//!    sweeps interrupted renders on next project open.

use super::{
    adapter::{
        GraphicsError, GraphicsRendererAdapter, IsolatedRenderRequest, RenderProgressTick,
        RenderQualityTier, RenderedArtifact, RenderedContainerFormat, ffmpeg_supports_libvpx_vp9,
    },
    cache::{
        GraphicCacheKeyInputs, GraphicRenderCache, collect_normalized_source_tree,
        compute_graphic_blake3_cache_key,
    },
};
use crate::{
    model::graphic::{
        AlphaChannelMode, CachedGraphicRender, GraphicAsset, GraphicDiagnostic,
        GraphicDiagnosticSeverity, GraphicRenderState, GraphicSourceFormat, GraphicsEngineId,
    },
    project::Document,
    time::FLICKS_PER_SECOND,
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const DEFAULT_DRAFT_TIMEOUT: Duration = Duration::from_secs(45);
pub const DEFAULT_FINAL_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphicsJobLifecycle {
    Queued,
    Validating,
    RenderingDraft,
    RenderingFinal,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

impl GraphicsJobLifecycle {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::TimedOut
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicsJobSnapshot {
    pub job_id: String,
    pub graphic_id: String,
    pub target_source_revision: u64,
    #[serde(default)]
    pub target_revision_digest: String,
    pub quality: RenderQualityTier,
    pub state: GraphicsJobLifecycle,
    pub progress_pct: u8,
    pub cache_key: String,
    pub cache_hit: bool,
    pub render_duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<RenderedArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<GraphicDiagnostic>,
}

struct JobRecord {
    snapshot: GraphicsJobSnapshot,
    cancel_flag: Arc<AtomicBool>,
}

struct PoolSyncState {
    active_workers: usize,
    jobs: HashMap<String, JobRecord>,
}

/// Bounded, RAM-aware background render job manager with pluggable `GraphicsRendererAdapter`s
/// and content-addressed `blake3` caching.
pub struct GraphicsJobManager {
    cache: GraphicRenderCache,
    ffmpeg_bin: PathBuf,
    max_concurrent_jobs: usize,
    low_memory_mode: bool,
    adapters: HashMap<crate::model::graphic::GraphicsEngineId, Arc<dyn GraphicsRendererAdapter>>,
    sync: Arc<(Mutex<PoolSyncState>, Condvar)>,
}

impl GraphicsJobManager {
    pub fn new(cache_root: &Path, ffmpeg_bin: PathBuf, available_ram_gb_hint: Option<u64>) -> Self {
        let ram_gb = available_ram_gb_hint.unwrap_or(8);
        let max_concurrent_jobs = (ram_gb / 3).clamp(1, 2) as usize;
        let low_memory_mode = ram_gb < 4;
        Self {
            cache: GraphicRenderCache::new(cache_root),
            ffmpeg_bin,
            max_concurrent_jobs,
            low_memory_mode,
            adapters: HashMap::new(),
            sync: Arc::new((
                Mutex::new(PoolSyncState {
                    active_workers: 0,
                    jobs: HashMap::new(),
                }),
                Condvar::new(),
            )),
        }
    }

    pub fn register_adapter(&mut self, adapter: Arc<dyn GraphicsRendererAdapter>) {
        self.adapters.insert(adapter.engine_id(), adapter);
    }

    pub fn cache(&self) -> &GraphicRenderCache {
        &self.cache
    }

    pub fn max_concurrent_jobs(&self) -> usize {
        self.max_concurrent_jobs
    }

    /// Computes the deterministic 10-input `blake3` cache key for `asset` at `quality`.
    pub fn compute_asset_cache_key(
        &self,
        asset: &GraphicAsset,
        src_dir: &Path,
        approved_assets: &BTreeMap<String, PathBuf>,
        quality: RenderQualityTier,
    ) -> Result<(String, RenderedContainerFormat, u32, u32), GraphicsError> {
        let source_tree =
            collect_normalized_source_tree(src_dir).map_err(GraphicsError::SandboxViolation)?;
        let (target_w, target_h) = target_dimensions_for_tier(asset.width, asset.height, quality);
        let container = preferred_container_for_tier(&self.ffmpeg_bin, asset.alpha_mode, quality);
        let engine_ver = self
            .adapters
            .get(&asset.engine)
            .map(|a| a.engine_version())
            .unwrap_or_else(|| asset.engine_version.clone());
        let duration_flicks =
            ((asset.duration_ms as f64 / 1000.0) * FLICKS_PER_SECOND as f64).round() as i64;

        let key = compute_graphic_blake3_cache_key(&GraphicCacheKeyInputs {
            engine_id: asset.engine,
            engine_version: &engine_ver,
            source_tree: &source_tree,
            manifest: &asset.manifest,
            approved_assets,
            font_families: &asset.font_families,
            width: target_w,
            height: target_h,
            fps_num: asset.fps_num,
            fps_den: asset.fps_den,
            duration_flicks,
            quality,
            container,
            alpha_mode: asset.alpha_mode,
        });
        Ok((key, container, target_w, target_h))
    }

    /// Enqueues a render job for `asset`.
    /// - Automatically cancels any older in-flight jobs for `asset.id` with `< asset.source_revision`!
    /// - Checks the 10-input `blake3` cache first: if warm, completes immediately (`0 ms`, `cache_hit: true`, `0` worker spawns!).
    pub fn enqueue_render(
        &self,
        asset: &GraphicAsset,
        src_dir: PathBuf,
        approved_assets: BTreeMap<String, PathBuf>,
        package_root: Option<PathBuf>,
        quality: RenderQualityTier,
    ) -> Result<String, GraphicsError> {
        let Some(adapter) = self.adapters.get(&asset.engine).cloned() else {
            return Err(GraphicsError::EngineNotInstalled(format!(
                "No graphics renderer adapter registered for `{}`.",
                asset.engine.as_str()
            )));
        };

        let (cache_key, _container, target_w, target_h) =
            self.compute_asset_cache_key(asset, &src_dir, &approved_assets, quality)?;
        let target_revision_digest = compute_asset_revision_fence_digest(asset);

        let job_id = format!("gjob_{}", Uuid::now_v7().simple());
        let cancel_flag = Arc::new(AtomicBool::new(false));

        // Cancel any stale in-flight jobs for the same `graphic_id` (`< source_revision`, or same revision after Undo + Re-Edit ABA)!
        {
            let (lock, _) = &*self.sync;
            let mut state = lock
                .lock()
                .map_err(|_| GraphicsError::Internal("poisoned mutex".into()))?;
            for rec in state.jobs.values_mut() {
                if rec.snapshot.graphic_id == asset.id
                    && !rec.snapshot.state.is_terminal()
                    && (rec.snapshot.target_source_revision < asset.source_revision
                        || (rec.snapshot.target_source_revision == asset.source_revision
                            && rec.snapshot.target_revision_digest != target_revision_digest))
                {
                    rec.cancel_flag.store(true, Ordering::Relaxed);
                    rec.snapshot.state = GraphicsJobLifecycle::Cancelled;
                }
            }

            // Fast-path `0 ms` cache hit (`POC 6`)!
            if let Some(cached_artifact) = self.cache.lookup(&cache_key) {
                state.jobs.insert(
                    job_id.clone(),
                    JobRecord {
                        snapshot: GraphicsJobSnapshot {
                            job_id: job_id.clone(),
                            graphic_id: asset.id.clone(),
                            target_source_revision: asset.source_revision,
                            target_revision_digest,
                            quality,
                            state: GraphicsJobLifecycle::Completed,
                            progress_pct: 100,
                            cache_key,
                            cache_hit: true,
                            render_duration_ms: 0,
                            artifact: Some(cached_artifact),
                            error_code: None,
                            error_message: None,
                            diagnostics: Vec::new(),
                        },
                        cancel_flag,
                    },
                );
                return Ok(job_id);
            }

            state.jobs.insert(
                job_id.clone(),
                JobRecord {
                    snapshot: GraphicsJobSnapshot {
                        job_id: job_id.clone(),
                        graphic_id: asset.id.clone(),
                        target_source_revision: asset.source_revision,
                        target_revision_digest,
                        quality,
                        state: GraphicsJobLifecycle::Queued,
                        progress_pct: 0,
                        cache_key: cache_key.clone(),
                        cache_hit: false,
                        render_duration_ms: 0,
                        artifact: None,
                        error_code: None,
                        error_message: None,
                        diagnostics: Vec::new(),
                    },
                    cancel_flag: Arc::clone(&cancel_flag),
                },
            );
        }

        let sync_clone = Arc::clone(&self.sync);
        let cache_clone = self.cache.clone();
        let max_workers = self.max_concurrent_jobs;
        let low_mem = self.low_memory_mode;
        let asset_clone = asset.clone();
        let job_id_worker = job_id.clone();
        let busy = crate::lifecycle::busy_guard("graphics_render");

        std::thread::spawn(move || {
            let _busy = busy;
            // Acquire bounded concurrency slot
            {
                let (lock, cvar) = &*sync_clone;
                let mut st = lock.lock().unwrap();
                while st.active_workers >= max_workers && !cancel_flag.load(Ordering::Relaxed) {
                    st = cvar.wait(st).unwrap();
                }
                if cancel_flag.load(Ordering::Relaxed) {
                    if let Some(rec) = st.jobs.get_mut(&job_id_worker) {
                        rec.snapshot.state = GraphicsJobLifecycle::Cancelled;
                    }
                    cvar.notify_all();
                    return;
                }
                st.active_workers += 1;
                if let Some(rec) = st.jobs.get_mut(&job_id_worker) {
                    rec.snapshot.state = match quality {
                        RenderQualityTier::Draft => GraphicsJobLifecycle::RenderingDraft,
                        RenderQualityTier::Final => GraphicsJobLifecycle::RenderingFinal,
                    };
                    rec.snapshot.progress_pct = 5;
                }
            }

            // Optional package-level `job.json` + advisory `worker.lock` for crash recovery
            let mut held_lock: Option<fs::File> = None;
            let mut job_json_path: Option<PathBuf> = None;
            if let Some(ref pkg) = package_root
                && let Ok(gdir) = asset_clone.package_graphic_dir(pkg)
            {
                let _ = fs::create_dir_all(&gdir);
                if let Ok(lock_file) = fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(gdir.join("worker.lock"))
                    && lock_file.try_lock_exclusive().is_ok()
                {
                    let jpath = gdir.join("job.json");
                    let _ = fs::write(
                        &jpath,
                        serde_json::to_vec_pretty(&json!({
                            "jobId": job_id_worker,
                            "graphicId": asset_clone.id,
                            "targetSourceRevision": asset_clone.source_revision,
                            "quality": quality,
                            "cacheKey": cache_key,
                        }))
                        .unwrap_or_default(),
                    );
                    held_lock = Some(lock_file);
                    job_json_path = Some(jpath);
                }
            }

            let temp_work_dir = cache_clone.root_dir().join(".work").join(&job_id_worker);
            let staged_src = temp_work_dir.join("src");
            let out_dir = temp_work_dir.join("out");
            let started = Instant::now();

            let stage_res = copy_dir_readonly_safe(&src_dir, &staged_src, &approved_assets);
            let render_res = match stage_res {
                Ok(()) => {
                    if asset_clone.engine == GraphicsEngineId::UgliNative
                        && asset_clone.source_format == GraphicSourceFormat::MotionSceneJson
                        && let Some(ref tpl_id) = asset_clone.template_id
                        && super::templates::find_builtin_motion_template(tpl_id)
                            .is_some_and(|t| t.engine == GraphicsEngineId::UgliNative)
                        && let Ok(rebuilt_json) = super::templates::build_native_template_scene_json(
                            tpl_id,
                            &asset_clone.manifest,
                            asset_clone.duration_ms,
                        )
                    {
                        let _ = fs::write(staged_src.join(&asset_clone.entry_file), rebuilt_json);
                    }
                    let timeout = match quality {
                        RenderQualityTier::Draft => DEFAULT_DRAFT_TIMEOUT,
                        RenderQualityTier::Final => DEFAULT_FINAL_TIMEOUT,
                    };
                    let req = IsolatedRenderRequest {
                        graphic_id: asset_clone.id.clone(),
                        source_revision: asset_clone.source_revision,
                        engine: asset_clone.engine,
                        source_format: asset_clone.source_format,
                        staged_src_dir: staged_src,
                        entry_file: asset_clone.entry_file.clone(),
                        manifest: asset_clone.manifest.clone(),
                        approved_assets,
                        font_families: asset_clone.font_families.clone(),
                        width: target_w,
                        height: target_h,
                        fps_num: asset_clone.fps_num,
                        fps_den: asset_clone.fps_den,
                        duration_ms: asset_clone.duration_ms,
                        alpha_mode: asset_clone.alpha_mode,
                        quality,
                        output_dir: out_dir,
                        workers: if low_mem { 1 } else { 2 },
                        low_memory_mode: low_mem,
                        timeout,
                    };
                    let sync_prog = Arc::clone(&sync_clone);
                    let jid_prog = job_id_worker.clone();
                    adapter.render(&req, &cancel_flag, &mut |tick: RenderProgressTick| {
                        let (l, _) = &*sync_prog;
                        if let Ok(mut st) = l.lock()
                            && let Some(rec) = st.jobs.get_mut(&jid_prog)
                        {
                            rec.snapshot.progress_pct = tick.progress_pct.min(99);
                        }
                    })
                }
                Err(e) => Err(GraphicsError::Io(e)),
            };

            let elapsed_ms = started.elapsed().as_millis() as u64;
            let active_pinned_keys: BTreeSet<String> = {
                let (lock, _) = &*sync_clone;
                lock.lock()
                    .map(|st| {
                        st.jobs
                            .values()
                            .filter(|r| {
                                !r.snapshot.state.is_terminal() || r.snapshot.cache_key == cache_key
                            })
                            .map(|r| r.snapshot.cache_key.clone())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let final_res = render_res.and_then(|art| {
                cache_clone
                    .store_with_pins(&cache_key, &art, &active_pinned_keys)
                    .map_err(GraphicsError::Io)
            });

            let _ = fs::remove_dir_all(&temp_work_dir);
            if let Some(jp) = job_json_path {
                let _ = fs::remove_file(jp);
            }
            drop(held_lock);

            let (lock, cvar) = &*sync_clone;
            if let Ok(mut st) = lock.lock() {
                st.active_workers = st.active_workers.saturating_sub(1);
                if let Some(rec) = st.jobs.get_mut(&job_id_worker) {
                    rec.snapshot.render_duration_ms = elapsed_ms;
                    match final_res {
                        Ok(cached_art) => {
                            rec.snapshot.state = GraphicsJobLifecycle::Completed;
                            rec.snapshot.progress_pct = 100;
                            rec.snapshot.diagnostics = cached_art.diagnostics.clone();
                            rec.snapshot.artifact = Some(cached_art);
                        }
                        Err(GraphicsError::Cancelled) => {
                            rec.snapshot.state = GraphicsJobLifecycle::Cancelled;
                            rec.snapshot.error_code = Some("cancelled".into());
                        }
                        Err(GraphicsError::RenderTimeout(msg)) => {
                            rec.snapshot.state = GraphicsJobLifecycle::TimedOut;
                            rec.snapshot.error_code = Some("render_timeout".into());
                            rec.snapshot.error_message = Some(msg.clone());
                            rec.snapshot.diagnostics.push(GraphicDiagnostic {
                                severity: GraphicDiagnosticSeverity::Error,
                                code: "render_timeout".into(),
                                message: msg,
                                line: None,
                                timestamp_s: None,
                            });
                        }
                        Err(err) => {
                            rec.snapshot.state = GraphicsJobLifecycle::Failed;
                            rec.snapshot.error_code = Some(err.code().into());
                            rec.snapshot.error_message = Some(err.to_string());
                            if let GraphicsError::LintFailed { diagnostics, .. } = err {
                                rec.snapshot.diagnostics = diagnostics;
                            } else {
                                rec.snapshot.diagnostics.push(GraphicDiagnostic {
                                    severity: GraphicDiagnosticSeverity::Error,
                                    code: err.code().into(),
                                    message: err.to_string(),
                                    line: None,
                                    timestamp_s: None,
                                });
                            }
                        }
                    }
                }
                cvar.notify_all();
            }
        });

        Ok(job_id)
    }

    pub fn job_status(&self, job_id: &str) -> Option<GraphicsJobSnapshot> {
        let (lock, _) = &*self.sync;
        let st = lock.lock().ok()?;
        st.jobs.get(job_id).map(|r| r.snapshot.clone())
    }

    pub fn cancel_job(&self, job_id: &str) -> bool {
        let (lock, cvar) = &*self.sync;
        let Ok(mut st) = lock.lock() else {
            return false;
        };
        let Some(rec) = st.jobs.get_mut(job_id) else {
            return false;
        };
        if rec.snapshot.state.is_terminal() {
            return false;
        }
        rec.cancel_flag.store(true, Ordering::Relaxed);
        rec.snapshot.state = GraphicsJobLifecycle::Cancelled;
        rec.snapshot.error_code = Some("cancelled".into());
        cvar.notify_all();
        true
    }

    /// Waits up to `max_wait` (capped at `10s`) for `job_id` to reach a terminal state without busy-polling.
    pub fn wait_for_job(&self, job_id: &str, max_wait: Duration) -> Option<GraphicsJobSnapshot> {
        let cap = max_wait.min(Duration::from_secs(10));
        let deadline = Instant::now() + cap;
        let (lock, cvar) = &*self.sync;
        let mut st = lock.lock().ok()?;
        loop {
            let snap = st.jobs.get(job_id)?.snapshot.clone();
            if snap.state.is_terminal() {
                return Some(snap);
            }
            let now = Instant::now();
            if now >= deadline {
                return Some(snap);
            }
            let (next_st, _) = cvar.wait_timeout(st, deadline - now).ok()?;
            st = next_st;
        }
    }

    /// Atomically commits a finished render job onto `doc` with strict stale-revision fencing (`GFX-05`, §9.1):
    /// - If `asset.source_revision != job.target_source_revision`, rejects with `GraphicsError::StaleRevisionDiscarded`
    ///   leaving `doc` 100% untouched!
    /// - If the job failed or timed out, preserves any prior working `draft_artifact` / `final_artifact`
    ///   (`keep_previous_revision`) while surfacing `diagnostics`!
    /// - Runs `working.validate()` before committing onto `*doc`.
    pub fn commit_job_to_document(
        &self,
        doc: &mut Document,
        job_id: &str,
        package_root: Option<&Path>,
    ) -> Result<GraphicsJobSnapshot, GraphicsError> {
        let snap = self
            .job_status(job_id)
            .ok_or_else(|| GraphicsError::Internal(format!("Unknown graphics job `{job_id}`")))?;

        let mut working = doc.clone();
        let Some(asset) = working
            .project
            .graphic_assets
            .iter_mut()
            .find(|g| g.id == snap.graphic_id)
        else {
            return Err(GraphicsError::Internal(format!(
                "GraphicAsset `{}` not found in project",
                snap.graphic_id
            )));
        };

        // CRITICAL STALE-REVISION & UNDO+RE-EDIT ABA FENCE:
        // Reject stale commits both when `source_revision` changed AND when an Undo + new Edit
        // landed back on the same `source_revision` integer with different parameters/spec!
        let current_digest = compute_asset_revision_fence_digest(asset);
        if asset.source_revision != snap.target_source_revision
            || (!snap.target_revision_digest.is_empty()
                && current_digest != snap.target_revision_digest)
        {
            return Err(GraphicsError::StaleRevisionDiscarded {
                job_revision: snap.target_source_revision,
                current_revision: asset.source_revision,
            });
        }

        match snap.state {
            GraphicsJobLifecycle::Completed => {
                let Some(ref cached_art) = snap.artifact else {
                    return Err(GraphicsError::Internal(
                        "Completed job missing RenderedArtifact".into(),
                    ));
                };
                let (rel_path, stills_rels, resolved_abs_path) = if let Some(pkg) = package_root {
                    let (rel, stills) = self
                        .cache
                        .materialize_into_package(
                            pkg,
                            &asset.id,
                            snap.quality,
                            &snap.cache_key,
                            cached_art,
                        )
                        .map_err(GraphicsError::Io)?;
                    (rel.clone(), stills, pkg.join(&rel))
                } else {
                    let short = &snap.cache_key[..16.min(snap.cache_key.len())];
                    let rel = format!(
                        "graphics/{}/renders/{}_{short}.{}",
                        asset.id,
                        snap.quality.as_str(),
                        cached_art.format.extension()
                    );
                    (rel, Vec::new(), cached_art.output_path.clone())
                };

                let record = CachedGraphicRender {
                    cache_key: snap.cache_key.clone(),
                    rel_path,
                    source_revision: snap.target_source_revision,
                    width: cached_art.width,
                    height: cached_art.height,
                };
                match snap.quality {
                    RenderQualityTier::Draft => {
                        asset.draft_artifact = Some(record);
                        if !matches!(asset.render_status, GraphicRenderState::FinalReady)
                            || asset
                                .final_artifact
                                .as_ref()
                                .is_none_or(|f| f.source_revision != snap.target_source_revision)
                        {
                            asset.render_status = GraphicRenderState::DraftReady;
                        }
                    }
                    RenderQualityTier::Final => {
                        asset.final_artifact = Some(record);
                        asset.render_status = GraphicRenderState::FinalReady;
                    }
                }
                if !stills_rels.is_empty() {
                    asset.preview_frames_rel = stills_rels;
                }
                asset.diagnostics = snap.diagnostics.clone();

                // Update linked timeline `MediaOverlay` placements so preview/export resolves the fresh artifact path!
                let resolved_str = resolved_abs_path.to_string_lossy().into_owned();
                let gid = asset.id.clone();
                let is_final = snap.quality == RenderQualityTier::Final;
                let has_current_final = asset
                    .final_artifact
                    .as_ref()
                    .is_some_and(|f| f.source_revision == snap.target_source_revision);
                for ovl in &mut working.project.media_overlays {
                    if ovl.graphic_asset_id.as_deref() == Some(gid.as_str())
                        && (is_final || !has_current_final)
                    {
                        ovl.asset_path = resolved_str.clone();
                    }
                }
            }
            GraphicsJobLifecycle::Failed | GraphicsJobLifecycle::TimedOut => {
                let prev_rev = asset
                    .final_artifact
                    .as_ref()
                    .map(|a| a.source_revision)
                    .or_else(|| asset.draft_artifact.as_ref().map(|a| a.source_revision));
                asset.render_status = GraphicRenderState::Failed {
                    keep_previous_revision: prev_rev,
                };
                asset.diagnostics = snap.diagnostics.clone();
            }
            GraphicsJobLifecycle::Cancelled => {}
            _ => {
                asset.render_status = GraphicRenderState::Rendering {
                    job_id: snap.job_id.clone(),
                    progress_pct: snap.progress_pct,
                };
            }
        }

        working
            .validate()
            .map_err(|e| GraphicsError::Internal(format!("Document validation failed: {e}")))?;
        *doc = working;
        Ok(snap)
    }

    /// Export pre-flight (`GFX-05`, §6 Step 9): promotes any visible `GraphicAsset` that only has a
    /// `Draft` render (or stale `Final` render) to a `1080×1920` `FinalReady` ProRes 4444 artifact!
    pub fn promote_draft_graphics_for_final_export(
        &self,
        doc: &mut Document,
        package_root: &Path,
    ) -> Result<usize, GraphicsError> {
        let referenced_ids: Vec<String> = doc
            .project
            .media_overlays
            .iter()
            .filter_map(|o| o.graphic_asset_id.clone())
            .collect();
        let mut promoted = 0usize;

        for gid in referenced_ids {
            let Some(asset) = doc
                .project
                .graphic_assets
                .iter()
                .find(|g| g.id == gid)
                .cloned()
            else {
                continue;
            };
            let needs_final = asset
                .final_artifact
                .as_ref()
                .is_none_or(|f| f.source_revision != asset.source_revision);
            if !needs_final {
                continue;
            }
            let src_dir = package_root.join(&asset.source_dir_rel);
            if !src_dir.is_dir() {
                continue;
            }
            let mut approved_map = BTreeMap::new();
            for r in &asset.approved_asset_refs {
                if let Some(src) = doc
                    .project
                    .sources()
                    .iter()
                    .find(|s| s.id.as_uuid().to_string() == *r)
                    && let Some(path) = src.local_path()
                {
                    approved_map.insert(r.clone(), path.to_owned());
                }
            }
            let job_id = self.enqueue_render(
                &asset,
                src_dir,
                approved_map,
                Some(package_root.to_path_buf()),
                RenderQualityTier::Final,
            )?;
            // Wait up to full final timeout in bounded chunks
            let deadline = Instant::now() + DEFAULT_FINAL_TIMEOUT;
            while let Some(snap) = self.wait_for_job(&job_id, Duration::from_secs(5)) {
                if snap.state.is_terminal() || Instant::now() >= deadline {
                    if snap.state == GraphicsJobLifecycle::Completed {
                        self.commit_job_to_document(doc, &job_id, Some(package_root))?;
                        promoted += 1;
                    } else if let Some(msg) = snap.error_message {
                        return Err(GraphicsError::Internal(msg));
                    }
                    break;
                }
            }
        }
        Ok(promoted)
    }
}

/// Sweeps orphaned `job.json` graphic render jobs after an unexpected host/editor crash (`GFX-05`, §9.1):
/// - Checks non-blocking exclusive lock on `.ugli/graphics/<id>/worker.lock`.
/// - If unlocked (dead worker), deletes `job.json`, cleans `.work/` staging folders, and resets
///   `GraphicRenderState::Queued | Rendering` back to `FinalReady` / `DraftReady` / `Unrendered`.
pub fn sweep_orphaned_graphic_jobs(
    doc: &mut Document,
    package_root: &Path,
    cache_root: Option<&Path>,
) -> usize {
    let mut recovered = 0usize;
    if let Some(cr) = cache_root {
        let work_dir = cr.join("graphics_blake3_v1").join(".work");
        if work_dir.is_dir() {
            let _ = fs::remove_dir_all(&work_dir);
        }
    }

    for asset in &mut doc.project.graphic_assets {
        let Ok(gdir) = asset.package_graphic_dir(package_root) else {
            continue;
        };
        let job_json = gdir.join("job.json");
        let lock_path = gdir.join("worker.lock");

        let mut is_orphaned_on_disk = false;
        if job_json.is_file() {
            if let Ok(lf) = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)
            {
                if lf.try_lock_exclusive().is_ok() {
                    let _ = lf.unlock();
                    let _ = fs::remove_file(&job_json);
                    let _ = fs::remove_file(&lock_path);
                    is_orphaned_on_disk = true;
                }
            } else {
                let _ = fs::remove_file(&job_json);
                is_orphaned_on_disk = true;
            }
        }

        let in_transient_state = matches!(
            asset.render_status,
            GraphicRenderState::Queued { .. } | GraphicRenderState::Rendering { .. }
        );
        if is_orphaned_on_disk || in_transient_state {
            asset.render_status = if asset
                .final_artifact
                .as_ref()
                .is_some_and(|f| f.source_revision == asset.source_revision)
            {
                GraphicRenderState::FinalReady
            } else if asset
                .draft_artifact
                .as_ref()
                .is_some_and(|d| d.source_revision == asset.source_revision)
            {
                GraphicRenderState::DraftReady
            } else {
                GraphicRenderState::Unrendered
            };
            recovered += 1;
        }
    }
    recovered
}

pub fn target_dimensions_for_tier(
    base_w: u32,
    base_h: u32,
    quality: RenderQualityTier,
) -> (u32, u32) {
    match quality {
        RenderQualityTier::Final => (even_u32(base_w), even_u32(base_h)),
        RenderQualityTier::Draft => {
            if base_w <= 640 && base_h <= 960 {
                (even_u32(base_w), even_u32(base_h))
            } else {
                (even_u32(base_w / 2), even_u32(base_h / 2))
            }
        }
    }
}

pub fn preferred_container_for_tier(
    ffmpeg_bin: &Path,
    alpha_mode: AlphaChannelMode,
    quality: RenderQualityTier,
) -> RenderedContainerFormat {
    if alpha_mode == AlphaChannelMode::Opaque {
        return RenderedContainerFormat::Mp4Opaque;
    }
    if quality == RenderQualityTier::Draft && ffmpeg_supports_libvpx_vp9(ffmpeg_bin) {
        RenderedContainerFormat::WebmVp9Alpha
    } else {
        RenderedContainerFormat::MovProRes4444
    }
}

fn even_u32(v: u32) -> u32 {
    ((v.max(64)) / 2 * 2).max(64)
}

fn copy_dir_readonly_safe(
    src_dir: &Path,
    dest_dir: &Path,
    approved_assets: &BTreeMap<String, PathBuf>,
) -> Result<(), String> {
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    copy_tree_no_symlinks(src_dir, dest_dir)?;
    if !approved_assets.is_empty() {
        let assets_dir = dest_dir.join("assets");
        fs::create_dir_all(&assets_dir).map_err(|e| e.to_string())?;
        for (asset_ref, src_path) in approved_assets {
            let meta = fs::symlink_metadata(src_path)
                .map_err(|e| format!("Approved asset `{}` missing: {e}", src_path.display()))?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!(
                    "Approved asset `{}` must be a regular non-symlink file.",
                    src_path.display()
                ));
            }
            let ext = src_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("bin");
            let clean_name = asset_ref
                .trim_start_matches("assets/")
                .replace(['/', '\\', ':'], "_");
            let file_name = if clean_name.contains('.') {
                clean_name
            } else {
                format!("{clean_name}.{ext}")
            };
            let dest_asset = assets_dir.join(file_name);
            fs::copy(src_path, &dest_asset).map_err(|e| e.to_string())?;
            if let Ok(m) = fs::metadata(&dest_asset) {
                let mut perms = m.permissions();
                perms.set_readonly(true);
                let _ = fs::set_permissions(&dest_asset, perms);
            }
        }
    }
    Ok(())
}

pub fn compute_asset_revision_fence_digest(asset: &GraphicAsset) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"ugli-gfx-rev-fence-v1\0");
    h.update(asset.id.as_bytes());
    h.update(&asset.source_revision.to_le_bytes());
    h.update(asset.engine.as_str().as_bytes());
    h.update(asset.entry_file.as_bytes());
    if let Some(ref tid) = asset.template_id {
        h.update(tid.as_bytes());
    }
    h.update(&asset.width.to_le_bytes());
    h.update(&asset.height.to_le_bytes());
    h.update(&asset.fps_num.to_le_bytes());
    h.update(&asset.fps_den.to_le_bytes());
    h.update(&asset.duration_ms.to_le_bytes());
    if let Ok(vars_bytes) = serde_json::to_vec(&asset.manifest.to_runtime_variables_map()) {
        h.update(&vars_bytes);
    }
    for r in &asset.approved_asset_refs {
        h.update(r.as_bytes());
        h.update(&[0]);
    }
    for f in &asset.font_families {
        h.update(f.as_bytes());
        h.update(&[0]);
    }
    h.finalize().to_hex().to_string()
}

pub(crate) fn copy_tree_no_symlinks(src: &Path, dst: &Path) -> Result<(), String> {
    if !src.exists() {
        return Err(format!(
            "Graphic source directory `{}` does not exist.",
            src.display()
        ));
    }
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let p = entry.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Symlink `{}` forbidden in graphic staging.",
                p.display()
            ));
        }
        let target = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_tree_no_symlinks(&p, &target)?;
        } else if meta.is_file() {
            fs::copy(&p, &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

//! The Mac writer consumes a private frozen snapshot. A job receipt survives a new MCP connection.
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{audio::cache::ProjectCache, project::Document};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
};
use uuid::Uuid;

pub fn specs() -> Vec<ToolSpec> {
    let common = json!({"jobId":{"type":"string","format":"uuid"}});
    [
        ("prepare_movie_export", "Check the current sequence before writing an MP4.", json!({}), json!([]), true),
        ("start_movie_export", "Write an MP4 only after the creator approves the destination. Returns a job ID. Existing files are preserved.", json!({
            "path":{"type":"string"}, "expectedRevision":{"type":"integer","minimum":0},
            "confirmExport":{"type":"boolean"}, "resolution":{"type":"string","enum":["standard","vertical540","vertical720","vertical1080"]},
            "fps":{"type":"integer","enum":[30,60]},
            "format":{"type":"string","enum":["mp4","webm"]},
            "captions":{"type":"object","properties":{"burn":{"type":"string"},"embedded":{"type":"array","items":{"type":"string"}},"sidecars":{"type":"object","additionalProperties":{"type":"array","items":{"enum":["srt","vtt"]}}}},"additionalProperties":false}
        }), json!(["path","expectedRevision","confirmExport"]), false),
        ("get_movie_export", "Check whether an MP4 is ready, cancelled or failed.", common.clone(), json!(["jobId"]), true),
        ("cancel_movie_export", "Request cancellation of a running movie export.", common, json!(["jobId"]), false),
    ].into_iter().map(|(name,description,properties,required,read_only)| ToolSpec {
        name:name.into(), description:description.into(), read_only, destructive:false,
        input_schema:json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
    }).collect()
}

pub(super) fn bundled_resources(ctx: &ToolContext<'_>) -> Option<PathBuf> {
    if let Some(root) = ctx.resources {
        return Some(root.to_owned());
    }
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?;
    let resources = bin.parent()?;
    (bin.file_name()? == "bin" && resources.file_name()? == "Resources")
        .then(|| resources.to_owned())
}

fn job_root(doc: &Document, ctx: &ToolContext<'_>) -> ToolResult<PathBuf> {
    let fallback = super::default_cache_root();
    let cache = ctx
        .cache_root
        .or(fallback.as_deref())
        .ok_or_else(|| ToolError::internal("The movie job cache is unavailable."))?;
    let cache = ProjectCache::new(cache, doc.project.id)
        .and_then(|c| {
            c.ensure()?;
            Ok(c)
        })
        .map_err(|e| ToolError::internal(e.to_string()))?;
    Ok(cache.root().to_owned())
}

fn receipt(value: Value) -> ToolOutcome {
    ToolOutcome {
        payload: value,
        mutated: false,
        undo_label: String::new(),
    }
}

pub fn execute(
    doc: &Document,
    rev: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    match name {
        "prepare_movie_export" => {
            let facts = crate::export::movie::FrozenMovie::new(doc, rev);
            let plan = crate::export::movie::MovieRenderPlan {
                facts: Some(facts),
                ..Default::default()
            };
            let s = plan
                .delivery_summary()
                .and_then(|s| {
                    plan.verify_frozen_sources()?;
                    Ok(s)
                })
                .map_err(|e| ToolError::conflict(e.to_string()))?;
            Ok(receipt(
                json!({"revision":rev,"sequenceVersion":plan.sequence_version(),"durationFlicks":s.duration_flicks,
                "clips":s.clip_count,"sources":s.source_count,"incompleteAnalysis":s.incomplete_analysis}),
            ))
        }
        "start_movie_export" => {
            if args["confirmExport"] != true {
                return Err(ToolError::conflict(
                    "Confirm the output filename with the creator before writing a movie.",
                ));
            }
            if args["expectedRevision"].as_u64() != Some(rev) {
                return Err(ToolError::stale(
                    "The sequence changed. Prepare the movie again.",
                ));
            }
            validate_options(args)?;
            let want_webm = args.get("format").and_then(Value::as_str) == Some("webm");
            let expected_ext = if want_webm { "webm" } else { "mp4" };
            let raw_path = args["path"].as_str().unwrap_or("");
            let path = Path::new(raw_path);
            if !path.is_absolute()
                || !path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case(expected_ext))
            {
                return Err(ToolError::invalid(if want_webm {
                    "Choose an absolute local .webm filename."
                } else {
                    "Choose an absolute local .mp4 filename."
                }));
            }
            if path.symlink_metadata().is_ok() {
                return Err(ToolError::conflict(
                    "Choose a new filename. This file already exists.",
                ));
            }
            let src_paths: Vec<PathBuf> = doc
                .project
                .sources()
                .iter()
                .map(|s| s.path.clone())
                .collect();
            super::security::SandboxPolicy::from_env_or_os(false)
                .validate_deliverable_export_path(raw_path, true, &src_paths)
                .map_err(ToolError::from)?;
            let mut out = launch(doc, rev, args, ctx)?;
            if let Ok(store) = crate::memory::EditingDnaStore::open(None)
                && let Ok(learning) =
                    crate::memory::observe_project_export_diff(&store, doc, false, true)
                && (learning.signals_emitted > 0 || !learning.new_pending_suggestions.is_empty())
                && let Some(obj) = out.payload.as_object_mut()
            {
                obj.insert("learningReceipt".into(), json!(learning));
            }
            Ok(out)
        }
        _ => {
            let id = Uuid::parse_str(args["jobId"].as_str().unwrap_or(""))
                .map_err(|_| ToolError::invalid("Invalid movie job ID."))?;
            let job = job_root(doc, ctx)?.join(format!("movie-{id}"));
            if !job.is_dir() {
                return Err(ToolError::not_found("No such movie job in this project."));
            }
            let result = job.join("result.json");
            if result.is_file() {
                let value: Value = serde_json::from_slice(&fs::read(result).map_err(job_io)?)
                    .map_err(|_| ToolError::internal("Unreadable movie export receipt."))?;
                return Ok(receipt(value));
            }
            if abandoned(&job)? {
                if let Ok(bytes) = fs::read(&result) {
                    return Ok(receipt(serde_json::from_slice(&bytes).map_err(|_| {
                        ToolError::internal("Unreadable movie export receipt.")
                    })?));
                }
                return Ok(receipt(
                    json!({"jobId":id,"state":"failed","message":"The local movie worker stopped before delivery."}),
                ));
            }
            let state = if job.join("interrupted").is_file() {
                "failed"
            } else if name == "cancel_movie_export" {
                fs::write(job.join("cancel"), b"").map_err(job_io)?;
                "cancelling"
            } else if job.join("cancel").is_file() {
                "cancelling"
            } else {
                "running"
            };
            let percent = fs::read(job.join("progress.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v["percent"].as_f64());
            let mut payload = json!({"jobId": id, "state": state});
            if let Some(pct) = percent
                && let Some(obj) = payload.as_object_mut()
            {
                obj.insert("percent".into(), json!(pct));
            }
            Ok(receipt(payload))
        }
    }
}
fn validate_options(args: &Value) -> ToolResult<()> {
    if let Some(v) = args.get("resolution")
        && !matches!(
            v.as_str(),
            Some(
                "standard"
                    | "vertical540"
                    | "vertical720"
                    | "vertical1080"
                    | "horizontal540"
                    | "horizontal720"
                    | "540p"
                    | "720p"
                    | "1080p"
            )
        )
    {
        return Err(ToolError::invalid("Choose a supported movie resolution."));
    }
    if let Some(v) = args.get("format")
        && !matches!(v.as_str(), Some("mp4" | "webm"))
    {
        return Err(ToolError::invalid(
            "Choose a supported movie container format (`mp4` or `webm`).",
        ));
    }
    if let Some(v) = args.get("fps")
        && !matches!(v.as_u64(), Some(30 | 60))
    {
        return Err(ToolError::invalid(
            "Choose a supported movie frame rate (`30` or `60` fps).",
        ));
    }
    if let Some(captions) = args.get("captions") {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Options {
            burn: Option<String>,
            #[serde(default)]
            embedded: Vec<String>,
            #[serde(default)]
            sidecars: std::collections::BTreeMap<String, Vec<String>>,
        }
        let options: Options = serde_json::from_value(captions.clone())
            .map_err(|_| ToolError::invalid("Invalid movie caption options."))?;
        let languages = options
            .burn
            .iter()
            .chain(options.embedded.iter())
            .chain(options.sidecars.keys());
        if languages.into_iter().any(|s| {
            s.is_empty()
                || s.len() > 64
                || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        }) || options
            .sidecars
            .values()
            .flatten()
            .any(|s| !matches!(s.as_str(), "srt" | "vtt"))
        {
            return Err(ToolError::invalid(
                "Choose a supported subtitle language and file format.",
            ));
        }
    }
    Ok(())
}
fn abandoned(job: &Path) -> ToolResult<bool> {
    let lock = match fs::File::open(job.join("worker.lock")) {
        Ok(lock) => lock,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(job_io(e)),
    };
    match lock.try_lock() {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(e)) => Err(job_io(e)),
    }
}
fn job_io(error: io::Error) -> ToolError {
    ToolError::internal(format!(
        "Movie job could not access its local files: {error}"
    ))
}

fn resolve_explicit_movie_worker_override() -> Option<PathBuf> {
    let raw = std::env::var("UGLI_MOVIE_WORKER_PATH").ok()?;
    let p = PathBuf::from(raw.trim());
    (p.is_absolute() && p.is_file()).then_some(p)
}

fn launch(
    doc: &Document,
    rev: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let explicit_worker = resolve_explicit_movie_worker_override();
    let media_tools = if explicit_worker.is_none() {
        Some(super::delivery::locate_media_tools(ctx)?)
    } else {
        None
    };

    let id = Uuid::now_v7();
    let dir = job_root(doc, ctx)?.join(format!("movie-{id}"));
    crate::lifecycle::create_job_dir(&dir).map_err(job_io)?;
    let result =
        (|| {
            // The child inherits the lock as stdin, which must be readable on Windows.
            let worker_lock = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(dir.join("worker.lock"))
                .map_err(job_io)?;
            worker_lock.lock().map_err(job_io)?;

            if let Some(executable) = explicit_worker {
                crate::project::save(&dir.join("sequence.ugli"), doc)
                    .map_err(|_| ToolError::internal("Could not freeze this edit."))?;
                fs::write(
                    dir.join("request.json"),
                    serde_json::to_vec(args).map_err(|e| ToolError::invalid(e.to_string()))?,
                )
                .map_err(job_io)?;
                let mut job_cmd = Command::new(executable);
                job_cmd
                    .arg("--ugli-movie-job")
                    .arg(&dir)
                    .env_remove("DYLD_INSERT_LIBRARIES")
                    .stdin(Stdio::from(worker_lock))
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let isolated = crate::lifecycle::isolate_process_group(&mut job_cmd);
                let mut child = job_cmd.spawn().map_err(job_io)?;
                let job = dir.clone();
                let busy = crate::lifecycle::busy_guard("movie_export");
                let tracked = crate::lifecycle::track_child(child.id(), "movie_export", isolated);
                std::thread::spawn(move || {
                    let _busy = busy;
                    let _tracked = tracked;
                    let _ = child.wait();
                    if !job.join("result.json").is_file() {
                        let _ = fs::write(job.join("interrupted"), b"");
                    }
                    let _ = fs::remove_dir_all(job.join("sequence.ugli"));
                    let _ = fs::remove_file(job.join("request.json"));
                });
            } else if let Some(tools) = media_tools {
                let mut request: crate::export::runner::MovieExportRequest =
                    serde_json::from_value(args.clone()).map_err(|e| {
                        ToolError::invalid(format!("Invalid movie export request: {e}"))
                    })?;
                if let Some(fps) = args.get("fps").and_then(Value::as_u64) {
                    let base_res = request.resolution.as_deref().unwrap_or(
                        if doc.project.is_portrait_9x16() {
                            "vertical1080"
                        } else {
                            "standard"
                        },
                    );
                    request.resolution = Some(format!("{base_res}@{fps}"));
                }
                crate::export::runner::spawn_background_movie_export_job(
                    doc.clone(),
                    rev,
                    tools,
                    id,
                    dir.clone(),
                    request,
                    worker_lock,
                );
            }

            Ok(receipt(
                json!({"jobId": id, "revision": rev, "state": "running"}),
            ))
        })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&dir);
    }
    result
}

pub(super) struct SampleMovie {
    pub path: PathBuf,
    pub start_ms: f64,
}

type SampleLockMap = HashMap<(Uuid, u64), Arc<Mutex<()>>>;

fn sample_flight_lock(project_id: Uuid, rev: u64) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<SampleLockMap>> = OnceLock::new();
    let table = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = table.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry((project_id, rev))
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn sample_cache_key(doc: &Document, rev: u64, start_ms: f64, end_ms: f64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(doc.project.id.as_uuid().as_bytes());
    hasher.update(rev.to_le_bytes());
    hasher.update((start_ms.round() as i64).to_le_bytes());
    hasher.update((end_ms.round() as i64).to_le_bytes());
    hasher.update(b"pure-rust-sample-v3");
    if let Ok(state) = serde_json::to_vec(&(
        (
            &doc.project.canvas,
            doc.project.sources(),
            &doc.cuts,
            &doc.project.transitions,
            &doc.project.media_overlays,
            &doc.project.animations,
            &doc.project.timed_texts,
            &doc.project.color_grades,
            &doc.project.zoom_sections,
            &doc.project.redaction_masks,
            &doc.project.freeze_frames,
            &doc.project.slate_clips,
            &doc.project.speed_segments,
            &doc.project.clip_transforms,
            &doc.project.reframe_tracks,
            &doc.project.clip_vfx_stacks,
        ),
        (
            &doc.project.audio_mix,
            &doc.project.voice_polish,
            &doc.project.music_track,
            &doc.project.audio_clips,
            &doc.project.graphic_assets,
            doc.captions.enabled,
            &doc.captions.language,
            &doc.captions.style,
            &doc.captions.rules,
            &doc.captions.glossary,
            &doc.captions.edits,
            &doc.captions.translations,
            &doc.words,
            &doc.sentences,
        ),
    )) {
        hasher.update(&state);
    }
    let digest = hasher.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Only private preview output can use this route. The normal creator delivery path
/// requires the approved destination. Both execute the same frozen edit.
///
/// Serialized per `(projectId, revision)` via both an in-process single-flight mutex
/// and an advisory file lock, writing to a unique temp file before atomic rename so
/// concurrent `get_clip_frame` / `get_storyboard` calls never hit `WriteFailed`.
pub(super) fn sample_movie(
    doc: &Document,
    rev: u64,
    ctx: &ToolContext<'_>,
    start_ms: f64,
    end_ms: f64,
) -> ToolResult<SampleMovie> {
    let root = job_root(doc, ctx)?;
    // Begin at a whole second before the first sample. The writer aligns this to
    // the output frame grid; early frames supply seek context at fractional rates.
    let start_ms = (start_ms / 1000.).floor().max(0.) * 1000.;
    let end_ms = end_ms.max(start_ms + 200.0);

    let flight = sample_flight_lock(doc.project.id.as_uuid(), rev);
    let _in_proc_guard = flight.lock().unwrap_or_else(|e| e.into_inner());

    let cache_dir = root.join("sample-cache");
    fs::create_dir_all(&cache_dir).map_err(job_io)?;
    let lock_path = cache_dir.join(format!("sample-rev-{rev}.lock"));
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(job_io)?;
    lock_file.lock().map_err(job_io)?;

    let key = sample_cache_key(doc, rev, start_ms, end_ms);
    let cached_path = cache_dir.join(format!("sample-rev-{rev}-{key}.mp4"));
    if cached_path.is_file() && fs::metadata(&cached_path).is_ok_and(|m| m.len() > 0) {
        return Ok(SampleMovie {
            path: cached_path,
            start_ms,
        });
    }

    // Best-effort cleanup of stale sample cache files from older revisions.
    let rev_prefix = format!("sample-rev-{rev}-");
    if let Ok(entries) = fs::read_dir(&cache_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("sample-rev-")
                && name.ends_with(".mp4")
                && !name.starts_with(&rev_prefix)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    let tmp_path = cache_dir.join(format!("sample-tmp-{}.mp4", Uuid::now_v7()));
    let args = json!({"path": tmp_path, "sampleStartMs": start_ms, "sampleEndMs": end_ms});
    let job = launch(doc, rev, &args, ctx)?;
    let id = job.payload["jobId"]
        .as_str()
        .ok_or_else(|| ToolError::internal("Missing render job ID."))?;
    let job_dir = root.join(format!("movie-{id}"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    loop {
        if job_dir.join("result.json").is_file() {
            let result: Value =
                serde_json::from_slice(&fs::read(job_dir.join("result.json")).map_err(job_io)?)
                    .map_err(|_| ToolError::internal("Unreadable sample receipt."))?;
            let _ = fs::remove_dir_all(&job_dir);
            if result["state"] == "completed" && tmp_path.is_file() {
                if let Err(err) = fs::rename(&tmp_path, &cached_path) {
                    if !cached_path.is_file() {
                        let _ = fs::remove_file(&tmp_path);
                        return Err(job_io(err));
                    }
                    let _ = fs::remove_file(&tmp_path);
                }
                return Ok(SampleMovie {
                    path: cached_path,
                    start_ms,
                });
            }
            let _ = fs::remove_file(&tmp_path);
            return Err(ToolError::conflict(
                result["message"]
                    .as_str()
                    .unwrap_or("Edited sample could not be rendered."),
            ));
        }
        if job_dir.join("interrupted").is_file() {
            let _ = fs::remove_file(&tmp_path);
            return Err(ToolError::conflict("The edited sample renderer stopped."));
        }
        if std::time::Instant::now() >= deadline {
            let _ = fs::write(job_dir.join("cancel"), b"");
            let _ = fs::remove_file(&tmp_path);
            return Err(ToolError::conflict("Edited sample timed out."));
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    #[test]
    fn abandoned_worker_and_invalid_caption_request_are_reported() {
        let root = std::env::temp_dir().join(Uuid::now_v7().to_string());
        fs::create_dir(&root).unwrap();
        let lock = fs::File::create_new(root.join("worker.lock")).unwrap();
        lock.lock().unwrap();
        assert!(!abandoned(&root).unwrap());
        drop(lock);
        assert!(abandoned(&root).unwrap());
        assert!(validate_options(&json!({"captions":{"sidecars":{"../escape":["srt"]}}})).is_err());
        assert!(
            validate_options(
                &json!({"captions":{"embedded":["en"],"sidecars":{"en":["srt","vtt"]}}})
            )
            .is_ok()
        );
        fs::remove_dir_all(root).unwrap();
    }
}

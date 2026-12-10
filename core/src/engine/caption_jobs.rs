use super::*;
use crate::{
    captions::jobs::{self, Job, Window},
    model::CutId,
    settings::job_client::{self, Recipient},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

fn failure(s: &str) -> EngineError {
    EngineError::Caption { message: s.into() }
}

#[derive(Clone)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct CaptionJobInfo {
    pub provider: String,
    pub endpoint: String,
    pub model: String,
    pub recipient_key: String,
    pub recipient: String,
    pub word_count: u64,
    pub windows: u32,
    pub remembered: bool,
    pub kind: String,
}

#[cfg_attr(feature = "ffi", uniffi::export(callback_interface))]
pub trait CaptionBatchObserver: Send + Sync {
    fn progressed(&self, completed: u32);
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct CaptionBatchOutcome {
    pub failed: u32,
    pub last_error: Option<String>,
    pub paused_at: Option<u32>,
    pub completed: u32,
}

#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct CaptionJob {
    pub(super) commands: mpsc::Sender<Command>,
    pub(super) recipient: Recipient,
    pub(super) windows: Vec<Window>,
    pub(super) info: CaptionJobInfo,
    pub(super) grant: String,
    pub(super) frozen: HashSet<CutId>,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) call_count: AtomicU32,
}

fn count_words(windows: &[Window]) -> u64 {
    windows
        .iter()
        .map(|w| {
            w.data["words"].as_array().map_or_else(
                || {
                    w.data["segments"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|r| r["text"].as_str().unwrap_or("").split_whitespace().count())
                        .sum()
                },
                Vec::len,
            )
        })
        .sum::<usize>() as u64
}

pub(crate) fn grant_key(recipient: &Recipient, job: Job) -> String {
    format!(
        "{}|{}|{}|{}",
        recipient.provider,
        recipient.normalized_base(),
        recipient.model,
        job.name()
    )
}

fn parse_local_tag(tag: &str, max_len: usize) -> Option<usize> {
    let idx: usize = tag.trim().trim_start_matches('#').parse().ok()?;
    (idx < max_len).then_some(idx)
}

struct CoarseParent {
    from_idx: usize,
    to_idx: usize,
    keeper_pair: Option<(usize, usize)>,
    env_lo: usize,
    env_hi: usize,
    original_row: Value,
}

fn hold_coarse_parent(parent: &CoarseParent) -> Option<Value> {
    parent.keeper_pair?;
    let mut held = parent.original_row.clone();
    if let Some(obj) = held.as_object_mut() {
        obj.insert("decision".into(), json!("ask_user"));
        obj.insert("equivalentKeptFrom".into(), json!(""));
        obj.insert("equivalentKeptTo".into(), json!(""));
        if obj
            .get("question")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            obj.insert(
                "question".into(),
                json!("Multiple attempts span this passage — which version should stay?"),
            );
        }
        if obj
            .get("option1Label")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            obj.insert("option1Label".into(), json!("Keep Version 2"));
        }
        if obj
            .get("option2Label")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            obj.insert("option2Label".into(), json!("Keep Version 1"));
        }
    }
    Some(held)
}

fn maybe_decompose_coarse_retakes(
    recipient: &Recipient,
    window: &Window,
    answer: &Value,
    cancelled: &AtomicBool,
    call_count: &AtomicU32,
) -> Result<Value, EngineError> {
    let Some(words) = window.data["words"].as_array() else {
        return Ok(answer.clone());
    };
    let Some(rc_arr) = answer["retakeCuts"].as_array() else {
        return Ok(answer.clone());
    };
    let mut coarse_parents: BTreeMap<usize, CoarseParent> = BTreeMap::new();
    let mut coarse_payload = Vec::new();
    for (row_idx, rc) in rc_arr.iter().enumerate() {
        if rc["decision"].as_str() == Some("ask_user") || rc["kind"].as_str() == Some("filler") {
            continue;
        }
        let (Some(a), Some(b)) = (
            rc["from"]
                .as_str()
                .and_then(|s| parse_local_tag(s, words.len())),
            rc["to"]
                .as_str()
                .and_then(|s| parse_local_tag(s, words.len())),
        ) else {
            continue;
        };
        if a >= b {
            continue;
        }
        let dur_sec = words[b]["t"].as_f64().unwrap_or(0.0) - words[a]["t"].as_f64().unwrap_or(0.0);
        let word_count = b - a + 1;
        let has_internal_break = (a..b).any(|i| {
            words[i]["text"]
                .as_str()
                .is_some_and(|t| t.ends_with(['.', '!', '?']))
                || words[i]["gapAfter"].as_f64().is_some_and(|g| g >= 0.80)
        });
        let keeper_pair = match (
            rc["keptFrom"]
                .as_str()
                .and_then(|s| parse_local_tag(s, words.len())),
            rc["keptTo"]
                .as_str()
                .and_then(|s| parse_local_tag(s, words.len())),
        ) {
            (Some(ka), Some(kb)) if ka <= kb => Some((ka, kb)),
            _ => None,
        };
        let has_specific_equiv = matches!(
            (
                rc["equivalentKeptFrom"]
                    .as_str()
                    .and_then(|s| parse_local_tag(s, words.len())),
                rc["equivalentKeptTo"]
                    .as_str()
                    .and_then(|s| parse_local_tag(s, words.len())),
                keeper_pair,
            ),
            (Some(ea), Some(eb), Some((ka, kb)))
                if ea <= eb
                    && !(ea <= b && eb >= a)
                    && !(ea == ka && eb == kb && kb - ka + 1 > 22)
        );
        if (dur_sec >= 15.0 || word_count > 35) && has_internal_break && !has_specific_equiv {
            let excerpt = (a..=b)
                .map(|i| {
                    let txt = words[i]["text"].as_str().unwrap_or_default();
                    if let Some(g) = words[i]["gapAfter"].as_f64() {
                        format!("#{i} {txt} [pause {g:.1}s]")
                    } else {
                        format!("#{i} {txt}")
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let keeper_excerpt = match keeper_pair {
                Some((ka, kb)) => (ka..=kb)
                    .map(|i| format!("#{i} {}", words[i]["text"].as_str().unwrap_or_default()))
                    .collect::<Vec<_>>()
                    .join(" "),
                None => String::new(),
            };
            let (env_lo, env_hi) = match keeper_pair {
                Some((ka, kb)) => (a.min(ka), b.max(kb)),
                None => (a, b),
            };
            coarse_parents.insert(
                row_idx,
                CoarseParent {
                    from_idx: a,
                    to_idx: b,
                    keeper_pair,
                    env_lo,
                    env_hi,
                    original_row: rc.clone(),
                },
            );
            coarse_payload.push(json!({
                "rowIndex": row_idx,
                "from": rc["from"],
                "to": rc["to"],
                "keptFrom": rc["keptFrom"],
                "keptTo": rc["keptTo"],
                "discardScript": excerpt,
                "keeperScript": keeper_excerpt
            }));
        }
    }
    if coarse_payload.is_empty() {
        return Ok(answer.clone());
    }
    let (ctx_limit, out_reserve) = job_client::token_budget_for_recipient(recipient);
    let max_decomp_input = ctx_limit.saturating_sub(out_reserve).max(2_048);
    let decomp_schema = jobs::passage_decompose_schema();
    let decomp_schema_tokens = job_client::estimate_tokens(&decomp_schema.to_string());

    let mut batches: Vec<Vec<Value>> = Vec::new();
    let mut cur_batch: Vec<Value> = Vec::new();
    for item in coarse_payload {
        let mut probe = cur_batch.clone();
        probe.push(item.clone());
        let probe_data = json!({
            "language": window.data["language"],
            "coarseSpans": probe
        });
        let (sys_p, pay_p) = job_client::build_prompt(
            jobs::PASSAGE_DECOMPOSE_NAME,
            jobs::PASSAGE_DECOMPOSE_INSTRUCTION,
            &probe_data,
        );
        let est = job_client::estimate_tokens(&sys_p)
            + job_client::estimate_tokens(&pay_p)
            + decomp_schema_tokens;
        if est <= max_decomp_input || cur_batch.is_empty() {
            cur_batch.push(item);
        } else {
            batches.push(cur_batch);
            cur_batch = vec![item];
        }
    }
    if !cur_batch.is_empty() {
        batches.push(cur_batch);
    }

    let mut all_sub_rows: Vec<Value> = Vec::new();
    let mut unattributable_error = false;
    for batch in batches {
        if cancelled.load(Ordering::Acquire) {
            return Err(failure("Cancelled."));
        }
        call_count.fetch_add(1, Ordering::Relaxed);
        let decomp_data = json!({
            "language": window.data["language"],
            "coarseSpans": batch
        });
        let decomp_ans = match job_client::complete(
            recipient,
            jobs::PASSAGE_DECOMPOSE_NAME,
            jobs::PASSAGE_DECOMPOSE_INSTRUCTION,
            &decomp_data,
            &decomp_schema,
            cancelled,
        ) {
            Ok(val) => val,
            Err(e) => {
                if cancelled.load(Ordering::Acquire) || e == "Cancelled." {
                    return Err(failure("Cancelled."));
                }
                return Err(failure(&format!("Decomposition failed: {e}")));
            }
        };
        if cancelled.load(Ordering::Acquire) {
            return Err(failure("Cancelled."));
        }
        if let Some(sub_rows) = decomp_ans["retakeCuts"].as_array() {
            all_sub_rows.extend(sub_rows.iter().cloned());
        } else {
            unattributable_error = true;
        }
    }

    let mut children_by_parent: BTreeMap<usize, Vec<Value>> = BTreeMap::new();
    let mut invalid_parents: HashSet<usize> = HashSet::new();

    if !unattributable_error {
        let sub_rows = &all_sub_rows;
        for sr in sub_rows {
            let resolved_pid = sr
                .get("parentRowIndex")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .or_else(|| {
                    (sr.get("parentRowIndex").is_none() && coarse_parents.len() == 1)
                        .then(|| *coarse_parents.keys().next().unwrap())
                });
            let Some(pid) = resolved_pid else {
                unattributable_error = true;
                continue;
            };
            let Some(parent) = coarse_parents.get(&pid) else {
                unattributable_error = true;
                continue;
            };

            let valid_child = (|| -> bool {
                let Some(sa) = sr["from"]
                    .as_str()
                    .and_then(|s| parse_local_tag(s, words.len()))
                else {
                    return false;
                };
                let Some(sb) = sr["to"]
                    .as_str()
                    .and_then(|s| parse_local_tag(s, words.len()))
                else {
                    return false;
                };
                if sa > sb || sa < parent.from_idx || sb > parent.to_idx {
                    return false;
                }
                let kf = sr["keptFrom"].as_str().unwrap_or_default().trim();
                let kt = sr["keptTo"].as_str().unwrap_or_default().trim();
                let child_keeper = if !kf.is_empty() || !kt.is_empty() {
                    let (Some(ka), Some(kb)) = (
                        parse_local_tag(kf, words.len()),
                        parse_local_tag(kt, words.len()),
                    ) else {
                        return false;
                    };
                    if ka > kb || (sa <= kb && sb >= ka) || ka < parent.env_lo || kb > parent.env_hi
                    {
                        return false;
                    }
                    let within_parent_discard = ka >= parent.from_idx && kb <= parent.to_idx;
                    let within_parent_keeper = parent
                        .keeper_pair
                        .is_some_and(|(pka, pkb)| ka >= pka && kb <= pkb);
                    if !within_parent_discard && !within_parent_keeper {
                        return false;
                    }
                    Some((ka, kb))
                } else if sr["decision"].as_str() == Some("ask_user")
                    || sr["kind"].as_str() != Some("filler")
                {
                    return false;
                } else {
                    None
                };

                let eqf = sr["equivalentKeptFrom"].as_str().unwrap_or_default().trim();
                let eqt = sr["equivalentKeptTo"].as_str().unwrap_or_default().trim();
                if !eqf.is_empty() || !eqt.is_empty() {
                    let (Some(ea), Some(eb)) = (
                        parse_local_tag(eqf, words.len()),
                        parse_local_tag(eqt, words.len()),
                    ) else {
                        return false;
                    };
                    if ea > eb || ea < parent.env_lo || eb > parent.env_hi {
                        return false;
                    }
                    if let Some((ka, kb)) = child_keeper
                        && (ea < ka || eb > kb)
                    {
                        return false;
                    }
                }
                true
            })();

            if valid_child {
                let mut clean_sr = sr.clone();
                if let Some(obj) = clean_sr.as_object_mut() {
                    obj.remove("parentRowIndex");
                }
                children_by_parent.entry(pid).or_default().push(clean_sr);
            } else {
                invalid_parents.insert(pid);
            }
        }
    }

    if unattributable_error {
        invalid_parents.extend(coarse_parents.keys().copied());
    }

    let mut merged_rows: Vec<Value> = Vec::new();
    for (idx, v) in rc_arr.iter().enumerate() {
        if let Some(parent) = coarse_parents.get(&idx) {
            if !invalid_parents.contains(&idx)
                && let Some(children) = children_by_parent.get(&idx)
                && !children.is_empty()
            {
                merged_rows.extend(children.iter().cloned());
            } else if let Some(held) = hold_coarse_parent(parent) {
                merged_rows.push(held);
            }
        } else {
            merged_rows.push(v.clone());
        }
    }
    let mut updated = answer.clone();
    updated["retakeCuts"] = Value::Array(merged_rows);
    Ok(updated)
}

fn is_non_repairable_error(err: &EngineError) -> bool {
    match err {
        EngineError::Caption { message } => {
            message == "Cancelled."
                || message.starts_with("Decomposition failed:")
                || message.starts_with("Stale chat reply")
                || message.starts_with("Project changed since chat prompt")
                || message.starts_with("Transcript changed.")
                || message.starts_with("Retake review is waiting for a complete transcript")
                || message.starts_with("Captions changed.")
                || message.starts_with("Caption text changed.")
        }
        _ => true,
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl Engine {
    pub fn prepare_live_cut_job(
        &self,
        settings_directory: String,
        source_id: String,
        start: f64,
        end: f64,
    ) -> Result<Arc<CaptionJob>, EngineError> {
        let (doc, _) = self.document()?;
        let v = crate::settings::read_setup_settings(settings_directory.clone(), "en".into())
            .map_err(|_| failure("Settings unavailable."))?;
        let v: serde_json::Value =
            serde_json::from_str(&v.settings_json).map_err(|_| failure("Settings unavailable."))?;
        if v.pointer("/assistant/features/smartRetakes")
            .and_then(|v| v.as_bool())
            != Some(true)
        {
            return Err(failure("Smart retakes are off."));
        }
        let ids: Vec<_> = doc
            .words
            .iter()
            .filter(|w| {
                w.source_id.as_uuid().to_string() == source_id
                    && w.range.start().as_seconds_f64() >= start
                    && w.range.start().as_seconds_f64() < end
            })
            .map(|w| w.word_id())
            .collect();
        if ids.is_empty() {
            return Err(failure("No new transcript words."));
        }
        self.prepare_caption_job(settings_directory, "cut_review".into(), String::new(), ids)
    }

    pub fn prepare_agent_prompt_job(
        &self,
        settings_directory: String,
        prompt: String,
        playhead_source_id: Option<String>,
        playhead_sec: Option<f64>,
    ) -> Result<Arc<CaptionJob>, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let recipient = Recipient::load(settings_directory).map_err(failure)?;
        let (d, rev) = self.document()?;
        let mut window = jobs::agent_prompt_window_for_recipient(
            &d,
            &prompt,
            playhead_source_id.as_deref(),
            playhead_sec,
            &recipient,
        )
        .map_err(failure)?;
        window.data["originRevision"] = json!(rev);
        if let Ok(book) = self.active_rulebook() {
            jobs::attach_rulebook(&mut window, &book);
        }
        let windows = vec![window];
        let grant = grant_key(&recipient, Job::AgentPrompt);
        let info = CaptionJobInfo {
            provider: recipient.provider.clone(),
            endpoint: recipient.normalized_base(),
            model: recipient.model.clone(),
            recipient_key: recipient.key(),
            recipient: recipient.label(),
            word_count: count_words(&windows),
            windows: 1,
            remembered: d.captions.consent.contains(&grant),
            kind: "agent_prompt".into(),
        };
        Ok(Arc::new(CaptionJob {
            commands: self.commands.clone(),
            recipient,
            windows,
            info,
            grant,
            frozen: HashSet::new(),
            cancelled: Arc::new(AtomicBool::new(false)),
            call_count: AtomicU32::new(0),
        }))
    }

    pub fn prepare_playhead_cut_job(
        &self,
        settings_directory: String,
        source_id: String,
        playhead_sec: f64,
        radius_sec: f64,
    ) -> Result<Arc<CaptionJob>, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (doc, _) = self.document()?;
        let r = radius_sec.clamp(5.0, 120.0);
        let start = (playhead_sec - r).max(0.0);
        let end = playhead_sec + r;
        let ids: Vec<_> = doc
            .words
            .iter()
            .filter(|w| {
                w.source_id.as_uuid().to_string() == source_id
                    && w.range.start().as_seconds_f64() >= start
                    && w.range.start().as_seconds_f64() <= end
            })
            .map(|w| w.word_id())
            .collect();
        if ids.is_empty() {
            return Err(failure("No transcript words near the playhead."));
        }
        self.prepare_caption_job(settings_directory, "cut_review".into(), String::new(), ids)
    }

    pub fn prepare_caption_job(
        &self,
        settings_directory: String,
        kind: String,
        language: String,
        ids: Vec<String>,
    ) -> Result<Arc<CaptionJob>, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let recipient = Recipient::load(settings_directory).map_err(failure)?;
        let explicit = kind == "retranslate_edited";
        let job: Job = serde_json::from_value(serde_json::json!(if explicit {
            "translate"
        } else {
            &kind
        }))
        .map_err(|_| failure("Unknown job."))?;
        let (mut d, _) = self.document()?;
        let mut permission = None;
        if explicit {
            if ids.len() != 1 {
                return Err(failure("Select one edited translation."));
            }
            let line = d
                .captions
                .translations
                .get_mut(&language)
                .and_then(|t| t.get_mut(&ids[0]))
                .filter(|l| l.status == "edited")
                .ok_or_else(|| failure("Select an edited translation."))?;
            permission = Some((ids[0].clone(), line.clone()));
            line.status = "needs-review".into();
        }
        let mut windows =
            jobs::windows_for_recipient(&d, job, &language, &ids, &recipient).map_err(failure)?;
        let active_book = if job == Job::CutReview {
            self.active_rulebook().ok()
        } else {
            None
        };
        for w in &mut windows {
            w.replace_edited = permission.clone();
            if let Some(ref book) = active_book {
                jobs::attach_rulebook(w, book);
            }
        }
        let grant = grant_key(&recipient, job);
        let info = CaptionJobInfo {
            provider: recipient.provider.clone(),
            endpoint: recipient.normalized_base(),
            model: recipient.model.clone(),
            recipient_key: recipient.key(),
            recipient: recipient.label(),
            word_count: count_words(&windows),
            windows: windows.len() as u32,
            remembered: d.captions.consent.contains(&grant),
            kind,
        };
        Ok(Arc::new(CaptionJob {
            commands: self.commands.clone(),
            recipient,
            windows,
            info,
            grant,
            frozen: HashSet::new(),
            cancelled: Arc::new(AtomicBool::new(false)),
            call_count: AtomicU32::new(0),
        }))
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl CaptionJob {
    pub fn info(&self) -> CaptionJobInfo {
        self.info.clone()
    }

    pub fn call_count(&self) -> u32 {
        self.call_count.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Drive the bounded windows of one prepared job off the UI thread. A provider
    /// interruption leaves the failed window eligible for retry.
    pub fn run_batch(
        &self,
        start_index: u32,
        confirmed: bool,
        remember: bool,
        observer: Box<dyn CaptionBatchObserver>,
    ) -> CaptionBatchOutcome {
        let count = self.windows.len() as u32;
        let start = start_index.min(count);
        let mut outcome = CaptionBatchOutcome {
            failed: 0,
            last_error: None,
            paused_at: None,
            completed: start,
        };
        for index in start..count {
            if self.cancelled.load(Ordering::Acquire) {
                break;
            }
            if let Err(error) = self.run_window(index, confirmed, remember) {
                let message = error.to_string();
                if job_client::provider_interruption(&message).is_some() {
                    outcome.paused_at = Some(index);
                    outcome.last_error = Some(message);
                    break;
                }
                outcome.last_error = Some(message);
                outcome.failed += 1;
            }
            outcome.completed = index + 1;
            observer.progressed(outcome.completed);
        }
        outcome
    }

    pub fn run_window(
        &self,
        index: u32,
        confirmed: bool,
        remember: bool,
    ) -> Result<(), EngineError> {
        if !confirmed && !self.info.remembered {
            return Err(failure("Confirm this provider and data before sending."));
        }
        let window = self
            .windows
            .get(index as usize)
            .ok_or_else(|| failure("Unknown job window."))?;

        let mut request_data = window.data.clone();
        let mut last_error: Option<EngineError> = None;
        let calls_before_window = self.call_count.load(Ordering::Relaxed);

        for attempt in 0..2 {
            if self.cancelled.load(Ordering::Acquire) {
                return Err(failure("Cancelled."));
            }
            self.call_count.fetch_add(1, Ordering::Relaxed);
            let instruction = jobs::instruction_with_window(window);
            let mut value = job_client::complete(
                &self.recipient,
                window.job.name(),
                &instruction,
                &request_data,
                &window.job.schema(),
                &self.cancelled,
            )
            .map_err(|e| failure(&e))?;
            if self.cancelled.load(Ordering::Acquire) {
                return Err(failure("Cancelled."));
            }

            if window.job == Job::CutReview && attempt == 0 {
                value = maybe_decompose_coarse_retakes(
                    &self.recipient,
                    window,
                    &value,
                    &self.cancelled,
                    &self.call_count,
                )?;
            }
            if self.cancelled.load(Ordering::Acquire) {
                return Err(failure("Cancelled."));
            }

            let commit_result: Result<(), EngineError> = {
                let window_calls = self
                    .call_count
                    .load(Ordering::Relaxed)
                    .saturating_sub(calls_before_window);
                let (reply, response) = mpsc::sync_channel(1);
                self.commands
                    .send(Command::CaptionJob {
                        window: Box::new(window.clone()),
                        window_index: index,
                        window_total: self.info.windows,
                        call_delta: window_calls,
                        answer: value.clone(),
                        engine: self.recipient.label(),
                        grant: remember.then(|| self.grant.clone()),
                        frozen: self.frozen.clone(),
                        cancelled: Arc::clone(&self.cancelled),
                        reply,
                    })
                    .map_err(|_| EngineError::Unavailable)?;
                response.recv().map_err(|_| EngineError::Unavailable)?
            };

            match commit_result {
                Ok(()) => return Ok(()),
                Err(err) => {
                    if attempt == 0 && !is_non_repairable_error(&err) {
                        let feedback = match &err {
                            EngineError::Caption { message } => message.clone(),
                            _ => "Validation failed.".into(),
                        };
                        if let Some(obj) = request_data.as_object_mut() {
                            obj.insert("invalidDraft".into(), value);
                            obj.insert("validationFeedback".into(), json!(feedback));
                        }
                        last_error = Some(err);
                        continue;
                    }
                    return Err(err);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| failure("Validation failed.")))
    }
}

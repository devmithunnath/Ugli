//! Single-authority retake, claim-chain, protection, and post-coalescing timeline planner.
//!
//! All automatic `CutReview` replies (modern and legacy schemas), post-Stop live recording
//! reconciliation, rulebook re-application, and (in Stage 2) interactive passage choices and
//! `Prompt Agent` edits route through this module so keeper survival, performance timing locks,
//! and explicit user / frozen cut precedence are enforced in one place after acoustic snapping
//! and silence coalescing.
use super::{edit, source_hash};
use crate::{
    audio::silence::SilenceMap,
    cutlist::CutList,
    history::CutDelta,
    model::{
        CutId, SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus, RetainedContext},
        source::Source,
        word::Word,
    },
    project::Document,
    rules::{Rules, coalesce, speech_edges},
    time::{FLICKS_PER_SECOND, Time, TimeRange},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

const NEGATION_WORDS: &[&str] = &[
    "no", "not", "never", "none", "nobody", "nothing", "neither", "nowhere", "without", "unless",
    "except", "unlike", "instead", "hardly", "rarely", "barely", "cannot", "cant", "dont",
    "doesnt", "didnt", "wont", "wouldnt", "shouldnt", "couldnt", "isnt", "arent", "wasnt",
    "werent", "hasnt", "havent", "hadnt", "mustnt", "neednt", "mightnt", "shant", "aint",
];

const STRICT_QUALIFIERS: &[&str] = &[
    "only",
    "solely",
    "exclusively",
    "always",
    "until",
    "before",
    "after",
    "free",
    "paid",
    "offline",
    "local",
    "beta",
    "macos",
    "windows",
    "linux",
    "ios",
    "android",
    "cloud",
    "server",
    "private",
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
    "twenty",
    "thirty",
    "forty",
    "fifty",
    "sixty",
    "seventy",
    "eighty",
    "ninety",
    "hundred",
    "thousand",
    "million",
    "billion",
    "dozen",
    "single",
    "double",
    "triple",
    "percent",
];

const META_RESTART_WORDS: &[&str] = &[
    "restart", "retake", "retry", "again", "sorry", "oops", "scratch", "wait", "hold", "sec",
    "second", "lemme", "try", "start", "over", "take",
];

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "but", "by", "can", "could", "do", "does",
    "did", "for", "from", "get", "got", "going", "gonna", "had", "has", "have", "he", "her",
    "here", "him", "his", "how", "i", "im", "ive", "id", "ill", "if", "in", "into", "is", "it",
    "its", "just", "let", "lets", "like", "me", "my", "now", "of", "okay", "ok", "on", "or", "our",
    "out", "really", "right", "say", "so", "some", "that", "thats", "the", "their", "them", "then",
    "there", "these", "they", "thing", "things", "this", "to", "uh", "um", "up", "us", "very",
    "wanna", "was", "we", "were", "well", "what", "when", "where", "which", "who", "will", "with",
    "would", "yeah", "yes", "you", "your", "youre",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtectionKind {
    /// Protects both speech AND timing (blocks Retake, Repeated, OffTopic, Filler, and Pause).
    Performance,
    /// Protects chosen/pending delivery words against Retake/Repeated/OffTopic while allowing
    /// ordinary Pause tightening and pure-hesitation (`um`/`uh`) Filler cleanup.
    DeliveryKeep,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionRecord {
    pub id: String,
    pub source_id: String,
    pub transcript_sig: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub kind: ProtectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passage_id: Option<String>,
    #[serde(default)]
    pub user_explicit: bool,
    #[serde(default)]
    pub allow_pause_filler_cleanup: bool,
    #[serde(default)]
    pub reason: String,
}

impl ProtectionRecord {
    pub fn range(&self) -> Option<TimeRange> {
        TimeRange::new(Time(self.start_flicks), Time(self.end_flicks)).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptKind {
    Fragment,
    CompleteTake,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptDisposition {
    Discard,
    Keep,
    AskUser,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimAnchor {
    pub claim_word_ids: Vec<String>,
    #[serde(default)]
    pub equivalent_word_ids: Vec<String>,
    #[serde(default)]
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptRecord {
    pub id: String,
    pub word_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchor_norms: Vec<String>,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub preview: String,
    pub kind: AttemptKind,
    pub disposition: AttemptDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default)]
    pub claims: Vec<ClaimAnchor>,
    #[serde(default)]
    pub unrepresentable_micro: bool,
}

impl AttemptRecord {
    pub fn range(&self) -> Option<TimeRange> {
        TimeRange::new(Time(self.start_flicks), Time(self.end_flicks)).ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassageOption {
    pub id: String,
    pub label: String,
    pub keep_attempt_ids: Vec<String>,
    pub discard_attempt_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedCutDelta {
    pub before: Option<Cut>,
    pub after: Option<Cut>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassageRecord {
    pub id: String,
    pub source_id: String,
    pub transcript_sig: String,
    pub attempts: Vec<AttemptRecord>,
    pub options: Vec<PassageOption>,
    pub question: String,
    pub reason: String,
    /// `"pending"` or one of `options[i].id` (or `"restore_all"` / `"keep_both"`).
    pub choice: String,
    #[serde(default)]
    pub user_decided: bool,
    #[serde(default)]
    pub ownership_uncertain: bool,
    #[serde(default)]
    pub generation: u32,
    #[serde(default)]
    pub owned_deltas: Vec<PersistedCutDelta>,
    #[serde(default)]
    pub owned_protection_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictNotice {
    pub source_id: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub message: String,
}

pub fn is_pure_hesitation(norm: &str) -> bool {
    matches!(
        norm,
        "um" | "uh" | "erm" | "er" | "ah" | "hmm" | "mm" | "mhm" | "uhh" | "umm"
    )
}

fn is_recognized_filler_token(norm: &str) -> bool {
    is_pure_hesitation(norm) || matches!(norm, "so" | "like" | "basically")
}

pub fn transcript_signature(d: &Document, source_id: SourceId) -> String {
    let mut buf = String::from("ugli-conv-v1");
    for w in d.words.iter().filter(|w| w.source_id == source_id) {
        buf.push_str(&format!(
            "|{}:{}:{}:{}",
            w.word_id(),
            w.range.start().0,
            w.range.end().0,
            edit::corrected(&d.captions, w)
        ));
    }
    source_hash(&buf)
}

pub fn rules_signature(rules: Option<&Rules>) -> String {
    let Some(r) = rules else {
        return "default-rules".into();
    };
    source_hash(&format!(
        "pause:{}:left:{}:gap:{}:min:{}:fillers:{:?}:keep:{:?}",
        r.pause_threshold.0, r.pause_left.0, r.safety_gap.0, r.minimum_cut.0, r.fillers, r.keep
    ))
}

/// Full signature including creator `ai_rules` and `target_length_flicks` so editing
/// creator style preferences invalidates cached review expectations cleanly.
pub fn rulebook_signature(book: &crate::rulebook::Rulebook) -> String {
    let base = rules_signature(book.rules().ok().as_ref());
    source_hash(&format!(
        "base:{base}:ai:{}:target:{:?}",
        book.ai_rules.trim(),
        book.target_length_flicks
    ))
}

/// Ensure `d.conversation` is a valid object containing canonical collections and migrate
/// any legacy `#141` (`protectedSpans` / `questions`) or `#139/#140` entries in memory
/// without mutating cuts or guess-transferring ownership from `user_edited`.
pub fn ensure_conversation_schema(d: &mut Document) {
    if !d.conversation.is_object() {
        d.conversation = json!({"messages": []});
    }
    let sig_by_source: HashMap<String, String> = d
        .project
        .sources()
        .iter()
        .map(|s| (s.id.as_uuid().to_string(), transcript_signature(d, s.id)))
        .collect();
    {
        let obj = d.conversation.as_object_mut().expect("object");
        if !obj.get("messages").is_some_and(Value::is_array) {
            obj.insert("messages".into(), json!([]));
        }
        if !obj.get("passages").is_some_and(Value::is_object) {
            obj.insert("passages".into(), json!({}));
        }
        if !obj.get("protections").is_some_and(Value::is_array) {
            obj.insert("protections".into(), json!([]));
        }
        if !obj.get("reviews").is_some_and(Value::is_object) {
            obj.insert("reviews".into(), json!({}));
        }
        if !obj.get("conflicts").is_some_and(Value::is_array) {
            obj.insert("conflicts".into(), json!([]));
        }
    }

    // Migrate legacy #141 `protectedSpans` into `protections` if not yet migrated.
    if let Some(legacy_spans) = d
        .conversation
        .get("protectedSpans")
        .and_then(Value::as_array)
        .cloned()
    {
        let mut prots: Vec<ProtectionRecord> = d
            .conversation
            .get("protections")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        for sp in legacy_spans {
            if sp.get("id").is_some() {
                continue;
            }
            let Some(sid_str) = sp["sourceId"].as_str() else {
                continue;
            };
            let sf = sp["startFlicks"].as_i64().or_else(|| {
                sp["startSec"]
                    .as_f64()
                    .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
            });
            let ef = sp["endFlicks"].as_i64().or_else(|| {
                sp["endSec"]
                    .as_f64()
                    .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
            });
            let (Some(sf), Some(ef)) = (sf, ef) else {
                continue;
            };
            if ef <= sf {
                continue;
            }
            let already = prots.iter().any(|p| {
                p.source_id == sid_str
                    && p.start_flicks.abs_diff(sf) < FLICKS_PER_SECOND as u64 / 10
                    && p.end_flicks.abs_diff(ef) < FLICKS_PER_SECOND as u64 / 10
            });
            if !already {
                let sig = sig_by_source.get(sid_str).cloned().unwrap_or_default();
                prots.push(ProtectionRecord {
                    id: format!("migrated-{}", uuid::Uuid::now_v7()),
                    source_id: sid_str.to_owned(),
                    transcript_sig: sig,
                    start_flicks: sf,
                    end_flicks: ef,
                    kind: ProtectionKind::Performance,
                    passage_id: None,
                    user_explicit: sp["origin"].as_str() == Some("user")
                        || sp["userExplicit"].as_bool() == Some(true),
                    allow_pause_filler_cleanup: sp["allowPauseFillerCleanup"]
                        .as_bool()
                        .unwrap_or(false),
                    reason: sp["reason"].as_str().unwrap_or("Protected demo").to_owned(),
                });
            }
        }
        if let Ok(val) = serde_json::to_value(&prots)
            && let Some(obj_mut) = d.conversation.as_object_mut()
        {
            obj_mut.insert("protections".into(), val);
        }
    }

    // Migrate legacy #141 `questions` into `passages` if `passages` is currently empty.
    let passages_empty = d
        .conversation
        .get("passages")
        .and_then(Value::as_object)
        .is_none_or(serde_json::Map::is_empty);
    if passages_empty
        && let Some(legacy_qs) = d
            .conversation
            .get("questions")
            .and_then(Value::as_array)
            .cloned()
        && !legacy_qs.is_empty()
    {
        let mut migrated = BTreeMap::new();
        for q in legacy_qs {
            let Some(qid) = q["id"].as_str() else {
                continue;
            };
            let Some(sid_str) = q["sourceId"].as_str() else {
                continue;
            };
            let v1 = &q["version1"];
            let v2 = &q["version2"];
            let sf1 = v1["fromFlicks"].as_i64().or_else(|| {
                v1["fromSec"]
                    .as_f64()
                    .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
            });
            let ef1 = v1["toFlicks"].as_i64().or_else(|| {
                v1["toSec"]
                    .as_f64()
                    .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
            });
            let sf2 = v2["fromFlicks"].as_i64().or_else(|| {
                v2["fromSec"]
                    .as_f64()
                    .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
            });
            let ef2 = v2["toFlicks"].as_i64().or_else(|| {
                v2["toSec"]
                    .as_f64()
                    .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
            });
            let (Some(sf1), Some(ef1), Some(sf2), Some(ef2)) = (sf1, ef1, sf2, ef2) else {
                continue;
            };
            if ef1 <= sf1 || ef2 <= sf2 {
                continue;
            }
            let sig = sig_by_source.get(sid_str).cloned().unwrap_or_default();
            let wids_for = |s_f: i64, e_f: i64| -> Vec<String> {
                let Ok(r) = TimeRange::new(Time(s_f), Time(e_f)) else {
                    return Vec::new();
                };
                d.words
                    .iter()
                    .filter(|w| w.source_id.as_uuid().to_string() == sid_str && w.range.overlaps(r))
                    .map(Word::word_id)
                    .collect()
            };
            let norms_for = |sf: i64, ef: i64| -> Vec<String> {
                let Ok(r) = TimeRange::new(Time(sf), Time(ef)) else {
                    return Vec::new();
                };
                d.words
                    .iter()
                    .filter(|w| w.source_id.as_uuid().to_string() == sid_str && w.range.overlaps(r))
                    .map(|w| w.norm.clone())
                    .collect()
            };
            let opt1 = q["option1Label"]
                .as_str()
                .unwrap_or("Keep Version 2")
                .to_owned();
            let opt2 = q["option2Label"]
                .as_str()
                .unwrap_or("Keep Version 1")
                .to_owned();
            let is_pending = q["status"].as_str() != Some("resolved");
            migrated.insert(
                qid.to_owned(),
                PassageRecord {
                    id: qid.to_owned(),
                    source_id: sid_str.to_owned(),
                    transcript_sig: sig,
                    attempts: vec![
                        AttemptRecord {
                            id: "a1".into(),
                            word_ids: wids_for(sf1, ef1),
                            anchor_norms: norms_for(sf1, ef1),
                            start_flicks: sf1,
                            end_flicks: ef1,
                            preview: v1["preview"].as_str().unwrap_or_default().to_owned(),
                            kind: AttemptKind::CompleteTake,
                            disposition: AttemptDisposition::AskUser,
                            superseded_by: Some("a2".into()),
                            claims: Vec::new(),
                            unrepresentable_micro: false,
                        },
                        AttemptRecord {
                            id: "a2".into(),
                            word_ids: wids_for(sf2, ef2),
                            anchor_norms: norms_for(sf2, ef2),
                            start_flicks: sf2,
                            end_flicks: ef2,
                            preview: v2["preview"].as_str().unwrap_or_default().to_owned(),
                            kind: AttemptKind::CompleteTake,
                            disposition: AttemptDisposition::Keep,
                            superseded_by: None,
                            claims: Vec::new(),
                            unrepresentable_micro: false,
                        },
                    ],
                    options: vec![
                        PassageOption {
                            id: "keep_v2".into(),
                            label: opt1,
                            keep_attempt_ids: vec!["a2".into()],
                            discard_attempt_ids: vec!["a1".into()],
                        },
                        PassageOption {
                            id: "keep_v1".into(),
                            label: opt2,
                            keep_attempt_ids: vec!["a1".into()],
                            discard_attempt_ids: vec!["a2".into()],
                        },
                        PassageOption {
                            id: "keep_both".into(),
                            label: "Keep Both".into(),
                            keep_attempt_ids: vec!["a1".into(), "a2".into()],
                            discard_attempt_ids: Vec::new(),
                        },
                    ],
                    question: q["question"].as_str().unwrap_or_default().to_owned(),
                    reason: q["reason"].as_str().unwrap_or_default().to_owned(),
                    choice: if is_pending {
                        "pending".into()
                    } else {
                        q["choice"].as_str().unwrap_or("keep_v2").to_owned()
                    },
                    user_decided: !is_pending,
                    ownership_uncertain: !is_pending,
                    generation: 0,
                    owned_deltas: Vec::new(),
                    owned_protection_ids: Vec::new(),
                },
            );
        }
        if let Ok(val) = serde_json::to_value(&migrated)
            && let Some(obj_mut) = d.conversation.as_object_mut()
        {
            obj_mut.insert("passages".into(), val);
        }
    }

    // Migrate legacy #139/#140 `captions.json` `passages` and `cutReviews` into canonical `conversation` (`P1-9`).
    if !d.captions.legacy_passages.is_empty() {
        let mut passages_map: BTreeMap<String, PassageRecord> = d
            .conversation
            .get("passages")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let mut prots: Vec<ProtectionRecord> = d
            .conversation
            .get("protections")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();

        let legacy_psgs = std::mem::take(&mut d.captions.legacy_passages);
        for (pid, pval) in legacy_psgs {
            if passages_map.contains_key(&pid) {
                continue;
            }
            let Some(sid_str) = pval["source"].as_str() else {
                continue;
            };
            let Some(raw_atts) = pval["attempts"].as_array() else {
                continue;
            };
            let mut att_ranges: Vec<TimeRange> = Vec::new();
            for ra in raw_atts {
                if let Ok(tr) = serde_json::from_value::<TimeRange>(ra.clone()) {
                    att_ranges.push(tr);
                }
            }
            if att_ranges.len() < 2 {
                continue;
            }
            let k = att_ranges.len();
            let keeper_idx =
                (pval["keeper"].as_u64().unwrap_or((k - 1) as u64) as usize).min(k - 1);
            let confident = pval["confident"].as_bool().unwrap_or(false);
            let user_decided_raw = pval["userDecided"].as_bool().unwrap_or(false);
            let restored = pval["restored"].as_bool().unwrap_or(false);
            let is_pending = !confident && !user_decided_raw && !restored;
            let sig = sig_by_source.get(sid_str).cloned().unwrap_or_default();

            let mut attempts = Vec::with_capacity(k);
            for (idx, tr) in att_ranges.iter().enumerate() {
                let matching_words: Vec<&Word> = d
                    .words
                    .iter()
                    .filter(|w| {
                        w.source_id.as_uuid().to_string() == sid_str && w.range.overlaps(*tr)
                    })
                    .collect();
                let preview = if matching_words.is_empty() {
                    format!("Take {}", idx + 1)
                } else {
                    matching_words
                        .iter()
                        .take(18)
                        .map(|w| edit::corrected(&d.captions, w))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                attempts.push(AttemptRecord {
                    id: format!("a{}", idx + 1),
                    word_ids: matching_words.iter().map(|w| w.word_id()).collect(),
                    anchor_norms: matching_words.iter().map(|w| w.norm.clone()).collect(),
                    start_flicks: tr.start().0,
                    end_flicks: tr.end().0,
                    preview,
                    kind: AttemptKind::CompleteTake,
                    disposition: if idx == keeper_idx {
                        AttemptDisposition::Keep
                    } else if is_pending {
                        AttemptDisposition::AskUser
                    } else {
                        AttemptDisposition::Discard
                    },
                    superseded_by: (idx != keeper_idx).then(|| format!("a{}", keeper_idx + 1)),
                    claims: Vec::new(),
                    unrepresentable_micro: false,
                });
            }

            let mut options = Vec::new();
            if k == 2 {
                options.push(PassageOption {
                    id: "keep_v2".into(),
                    label: "Keep Version 2".into(),
                    keep_attempt_ids: vec!["a2".into()],
                    discard_attempt_ids: vec!["a1".into()],
                });
                options.push(PassageOption {
                    id: "keep_v1".into(),
                    label: "Keep Version 1".into(),
                    keep_attempt_ids: vec!["a1".into()],
                    discard_attempt_ids: vec!["a2".into()],
                });
                options.push(PassageOption {
                    id: "keep_both".into(),
                    label: "Keep Both".into(),
                    keep_attempt_ids: vec!["a1".into(), "a2".into()],
                    discard_attempt_ids: Vec::new(),
                });
            } else {
                for idx in (0..k).rev() {
                    let keep_id = format!("a{}", idx + 1);
                    let discard_ids: Vec<String> = (0..k)
                        .filter(|&j| j != idx)
                        .map(|j| format!("a{}", j + 1))
                        .collect();
                    options.push(PassageOption {
                        id: format!("keep_a{}", idx + 1),
                        label: format!("Keep Take {}", idx + 1),
                        keep_attempt_ids: vec![keep_id],
                        discard_attempt_ids: discard_ids,
                    });
                }
                options.push(PassageOption {
                    id: "keep_both".into(),
                    label: format!("Keep All {k} Takes"),
                    keep_attempt_ids: (0..k).map(|j| format!("a{}", j + 1)).collect(),
                    discard_attempt_ids: Vec::new(),
                });
            }

            let choice = if is_pending {
                "pending".to_owned()
            } else if restored {
                "keep_both".to_owned()
            } else if k == 2 {
                if keeper_idx == 0 {
                    "keep_v1".to_owned()
                } else {
                    "keep_v2".to_owned()
                }
            } else {
                format!("keep_a{}", keeper_idx + 1)
            };

            let mut owned_prot_ids = Vec::new();
            if !is_pending {
                let kept_indices: Vec<usize> = if restored {
                    (0..k).collect()
                } else {
                    vec![keeper_idx]
                };
                for ki in kept_indices {
                    let tr = att_ranges[ki];
                    let prot_id = format!("keep-{}-a{}", pid, ki + 1);
                    if !prots.iter().any(|pr| pr.id == prot_id) {
                        prots.push(ProtectionRecord {
                            id: prot_id.clone(),
                            source_id: sid_str.to_owned(),
                            transcript_sig: sig.clone(),
                            start_flicks: tr.start().0,
                            end_flicks: tr.end().0,
                            kind: ProtectionKind::DeliveryKeep,
                            passage_id: Some(pid.clone()),
                            user_explicit: user_decided_raw || restored,
                            allow_pause_filler_cleanup: true,
                            reason: format!("Migrated legacy choice ({choice})"),
                        });
                    }
                    owned_prot_ids.push(prot_id);
                }
            }

            let total_dur: f64 = att_ranges
                .iter()
                .map(|r| r.duration().as_seconds_f64())
                .sum();
            let reason = pval["reason"].as_str().unwrap_or_default().to_owned();
            let question = format!(
                "{k} takes cover {:.0}s here — which version do you want to keep?",
                total_dur
            );

            passages_map.insert(
                pid.clone(),
                PassageRecord {
                    id: pid,
                    source_id: sid_str.to_owned(),
                    transcript_sig: sig,
                    attempts,
                    options,
                    question,
                    reason,
                    choice,
                    user_decided: !is_pending,
                    // #139/#140 did not persist per-cut before/after delta snapshots, so a resolved
                    // legacy choice carries explicit uncertain ownership (`P1-9`).
                    ownership_uncertain: !is_pending,
                    generation: 0,
                    owned_deltas: Vec::new(),
                    owned_protection_ids: owned_prot_ids,
                },
            );
        }
        if let Ok(pv) = serde_json::to_value(&prots)
            && let Some(obj_mut) = d.conversation.as_object_mut()
        {
            obj_mut.insert("protections".into(), pv);
        }
        if let Ok(psgv) = serde_json::to_value(&passages_map)
            && let Some(obj_mut) = d.conversation.as_object_mut()
        {
            obj_mut.insert("passages".into(), psgv);
        }
    }

    if !d.captions.legacy_cut_reviews.is_empty() {
        let mut prots: Vec<ProtectionRecord> = d
            .conversation
            .get("protections")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let legacy_revs = std::mem::take(&mut d.captions.legacy_cut_reviews);
        for (sid_str, rval) in legacy_revs {
            let sig = sig_by_source.get(&sid_str).cloned().unwrap_or_default();
            if let Some(demos) = rval["demonstrations"].as_array() {
                let src_words: Vec<&Word> = d
                    .words
                    .iter()
                    .filter(|w| w.source_id.as_uuid().to_string() == sid_str)
                    .collect();
                for pair in demos {
                    if let Some(arr) = pair.as_array()
                        && arr.len() == 2
                        && let (Some(da), Some(db)) = (arr[0].as_u64(), arr[1].as_u64())
                        && let (Some(wa), Some(wb)) =
                            (src_words.get(da as usize), src_words.get(db as usize))
                        && wa.range.start() < wb.range.end()
                    {
                        let sf = wa.range.start().0;
                        let ef = wb.range.end().0;
                        let already = prots.iter().any(|pr| {
                            pr.source_id == sid_str
                                && pr.kind == ProtectionKind::Performance
                                && pr.start_flicks == sf
                                && pr.end_flicks == ef
                        });
                        if !already {
                            prots.push(ProtectionRecord {
                                id: format!("legacy-demo-{}", uuid::Uuid::now_v7()),
                                source_id: sid_str.clone(),
                                transcript_sig: sig.clone(),
                                start_flicks: sf,
                                end_flicks: ef,
                                kind: ProtectionKind::Performance,
                                passage_id: None,
                                user_explicit: false,
                                allow_pause_filler_cleanup: false,
                                reason: "Migrated demonstration lock".into(),
                            });
                        }
                    }
                }
            }
            if d.conversation["reviews"].get(&sid_str).is_none() {
                let completed = rval["completed"].as_u64().unwrap_or(0);
                let total = rval["total"].as_u64().unwrap_or(0);
                let mut rev_entry = json!({
                    "legacyTranscriptSig": rval["transcript"].as_str().unwrap_or_default(),
                    "completedWindows": completed,
                    "totalWindows": total,
                    "migratedFromCaptions": true,
                });
                if let Some(outline) = rval
                    .get("editorial_outline")
                    .or_else(|| rval.get("editorialOutline"))
                    .and_then(Value::as_str)
                {
                    rev_entry["editorialOutline"] = json!(outline);
                }
                d.conversation["reviews"][&sid_str] = rev_entry;
            }
        }
        if let Ok(pv) = serde_json::to_value(&prots)
            && let Some(obj_mut) = d.conversation.as_object_mut()
        {
            obj_mut.insert("protections".into(), pv);
        }
    }

    sync_questions_projection(&mut d.conversation);
}

/// Project canonical `passages` and `protections` into `questions` and `protectedSpans` views
/// so UI components and legacy readers always observe one consistent state.
pub fn sync_questions_projection(conv: &mut Value) {
    let passages: BTreeMap<String, PassageRecord> = conv
        .get("passages")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let protections: Vec<ProtectionRecord> = conv
        .get("protections")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();

    let mut questions = Vec::new();
    for p in passages.values() {
        let ask_attempts: Vec<&AttemptRecord> = p
            .attempts
            .iter()
            .filter(|a| a.disposition != AttemptDisposition::Discard || p.attempts.len() <= 2)
            .collect();
        if ask_attempts.len() < 2 && p.options.is_empty() {
            continue;
        }
        let v1 = ask_attempts.first().copied().or_else(|| p.attempts.first());
        let v2 = ask_attempts.last().copied().or_else(|| p.attempts.last());
        let (Some(v1), Some(v2)) = (v1, v2) else {
            continue;
        };
        let status = if p.choice == "pending" {
            "pending"
        } else {
            "resolved"
        };
        let plain_option_label = |o: &PassageOption| -> String {
            if o.id == "keep_both" || o.id == "restore_all" || o.discard_attempt_ids.is_empty() {
                if p.attempts.len() <= 2 {
                    "Keep both takes".into()
                } else {
                    format!("Keep all {} takes", p.attempts.len())
                }
            } else if o.keep_attempt_ids.len() == 1
                && let Some(pos) = p
                    .attempts
                    .iter()
                    .position(|a| a.id == o.keep_attempt_ids[0])
            {
                format!("Keep Take {}", pos + 1)
            } else if o.id == "keep_v1" {
                "Keep Take 1".into()
            } else if o.id == "keep_v2" {
                "Keep Take 2".into()
            } else {
                o.label.clone()
            }
        };
        let resolution = if p.choice == "pending" {
            Value::Null
        } else if p.choice == "keep_both" || p.choice == "restore_all" {
            if p.attempts.len() <= 2 {
                json!("Kept both takes")
            } else {
                json!(format!("Kept all {} takes", p.attempts.len()))
            }
        } else {
            p.options
                .iter()
                .find(|o| o.id == p.choice)
                .map(|o| {
                    let lbl = plain_option_label(o);
                    json!(lbl.replacen("Keep ", "Kept ", 1))
                })
                .unwrap_or_else(|| json!("Kept chosen take"))
        };
        let normalized_options: Vec<PassageOption> = p
            .options
            .iter()
            .map(|o| PassageOption {
                id: o.id.clone(),
                label: plain_option_label(o),
                keep_attempt_ids: o.keep_attempt_ids.clone(),
                discard_attempt_ids: o.discard_attempt_ids.clone(),
            })
            .collect();
        let opt1 = normalized_options
            .first()
            .map(|o| o.label.clone())
            .unwrap_or_else(|| "Keep Take 2".into());
        let opt2 = normalized_options
            .get(1)
            .map(|o| o.label.clone())
            .unwrap_or_else(|| "Keep Take 1".into());
        let attempts_json: Vec<Value> = p
            .attempts
            .iter()
            .map(|a| {
                json!({
                    "id": a.id,
                    "fromFlicks": a.start_flicks,
                    "toFlicks": a.end_flicks,
                    "fromSec": a.start_flicks as f64 / FLICKS_PER_SECOND as f64,
                    "toSec": a.end_flicks as f64 / FLICKS_PER_SECOND as f64,
                    "durationSec": (a.end_flicks - a.start_flicks) as f64 / FLICKS_PER_SECOND as f64,
                    "preview": a.preview,
                    "kind": a.kind,
                    "disposition": a.disposition,
                    "unrepresentableMicro": a.unrepresentable_micro
                })
            })
            .collect();
        let options_json = serde_json::to_value(&normalized_options).unwrap_or_else(|_| json!([]));
        questions.push(json!({
            "id": p.id,
            "sourceId": p.source_id,
            "status": status,
            "choice": p.choice,
            "ownershipUncertain": p.ownership_uncertain,
            "resolution": resolution,
            "question": p.question,
            "reason": p.reason,
            "attempts": attempts_json,
            "options": options_json,
            "version1": {
                "fromFlicks": v1.start_flicks,
                "toFlicks": v1.end_flicks,
                "fromSec": v1.start_flicks as f64 / FLICKS_PER_SECOND as f64,
                "toSec": v1.end_flicks as f64 / FLICKS_PER_SECOND as f64,
                "durationSec": (v1.end_flicks - v1.start_flicks) as f64 / FLICKS_PER_SECOND as f64,
                "preview": v1.preview
            },
            "version2": {
                "fromFlicks": v2.start_flicks,
                "toFlicks": v2.end_flicks,
                "fromSec": v2.start_flicks as f64 / FLICKS_PER_SECOND as f64,
                "toSec": v2.end_flicks as f64 / FLICKS_PER_SECOND as f64,
                "durationSec": (v2.end_flicks - v2.start_flicks) as f64 / FLICKS_PER_SECOND as f64,
                "preview": v2.preview
            },
            "option1Label": opt1,
            "option2Label": opt2
        }));
    }

    let protected_spans: Vec<Value> = protections
        .iter()
        .filter(|p| p.kind == ProtectionKind::Performance)
        .map(|p| {
            json!({
                "id": p.id,
                "sourceId": p.source_id,
                "startFlicks": p.start_flicks,
                "endFlicks": p.end_flicks,
                "startSec": p.start_flicks as f64 / FLICKS_PER_SECOND as f64,
                "endSec": p.end_flicks as f64 / FLICKS_PER_SECOND as f64,
                "reason": p.reason,
                "userExplicit": p.user_explicit,
                "allowPauseFillerCleanup": p.allow_pause_filler_cleanup
            })
        })
        .collect();

    if let Some(obj) = conv.as_object_mut() {
        obj.insert("questions".into(), Value::Array(questions));
        obj.insert("protectedSpans".into(), Value::Array(protected_spans));
    }
}

fn preview_excerpt(d: &Document, a: usize, b: usize) -> String {
    let mut out = String::new();
    for i in a..=b.min(d.words.len().saturating_sub(1)) {
        let t = edit::corrected(&d.captions, &d.words[i]);
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(t);
        if out.len() > 140 && i < b {
            out.push('…');
            break;
        }
    }
    out
}

fn is_negation(norm: &str) -> bool {
    NEGATION_WORDS.contains(&norm)
}

fn is_demonstrative_one(words: &[Word], idx: usize, span_start: usize, span_end: usize) -> bool {
    if words.get(idx).map(|w| w.norm.as_str()) != Some("one") {
        return false;
    }
    let prev_is_dem = idx > span_start
        && matches!(
            words[idx - 1].norm.as_str(),
            "this" | "that" | "another" | "which" | "next" | "last"
        );
    let next_is_non_noun = idx == span_end
        || STOP_WORDS.contains(&words[idx + 1].norm.as_str())
        || META_RESTART_WORDS.contains(&words[idx + 1].norm.as_str());
    prev_is_dem && next_is_non_noun
}

fn is_strict_qualifier(norm: &str) -> bool {
    is_negation(norm)
        || STRICT_QUALIFIERS.contains(&norm)
        || norm.chars().any(|c| c.is_ascii_digit())
}

fn stem_key(norm: &str) -> String {
    if norm == "ugly" {
        return "ugli".into();
    }
    for suffix in ["ing", "or", "ed", "es", "s"] {
        if let Some(base) = norm.strip_suffix(suffix)
            && base.len() >= 4
        {
            return base.to_owned();
        }
    }
    norm.to_owned()
}

fn is_meta_restart_span(words: &[Word], a: usize, b: usize) -> bool {
    if a > b || b >= words.len() {
        return false;
    }
    let norms: Vec<&str> = (a..=b).map(|i| words[i].norm.as_str()).collect();
    if norms
        .iter()
        .any(|n| is_negation(n) || n.chars().any(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let joined = norms.join(" ");
    let has_restart_phrase = [
        "scratch that",
        "let me restart",
        "let me retake",
        "let me try",
        "let me say",
        "let me frame",
        "let me do",
        "let me start",
        "lemme try",
        "lemme say",
        "one more time",
        "start over",
        "try that again",
        "say that again",
        "do that again",
    ]
    .iter()
    .any(|p| joined.contains(p));
    if has_restart_phrase && norms.len() <= 14 {
        return true;
    }
    let has_explicit_marker = norms
        .iter()
        .any(|n| matches!(*n, "restart" | "retake" | "retry" | "scratch" | "oops"));
    let sorry_again = norms
        .iter()
        .any(|n| matches!(*n, "sorry" | "wait" | "hold"))
        && norms.iter().any(|n| matches!(*n, "again" | "over"));
    if !has_explicit_marker && !sorry_again {
        return false;
    }
    norms.iter().all(|n| {
        STOP_WORDS.contains(n)
            || META_RESTART_WORDS.contains(n)
            || is_pure_hesitation(n)
            || matches!(
                *n,
                "one" | "more" | "time" | "opening" | "cleanly" | "better"
            )
    })
}

fn content_stems(words: &[Word], a: usize, b: usize) -> HashSet<String> {
    (a..=b)
        .filter_map(|i| words.get(i))
        .map(|w| w.norm.as_str())
        .filter(|n| n.len() >= 3 && !STOP_WORDS.contains(n) && !is_pure_hesitation(n))
        .map(stem_key)
        .collect()
}

/// Checks whether discarding `a..=b` in favor of keeper `ka..=kb` would drop a negation,
/// a strict scope/numeric qualification (even on a 2–3 word phrase, regardless of punctuation
/// or `model_fragment` flag, and even if flagged as a possible filler), or a distinct content
/// claim not anchored in an audible surviving span.
#[allow(clippy::too_many_arguments)]
fn has_unpreserved_claim(
    d: &Document,
    a: usize,
    b: usize,
    ka: usize,
    kb: usize,
    explicit_equiv: Option<(usize, usize)>,
    has_modern_schema: bool,
    is_model_fragment: bool,
) -> bool {
    if a > b || ka > kb || b >= d.words.len() || kb >= d.words.len() {
        return false;
    }
    if is_meta_restart_span(&d.words, a, b) {
        return false;
    }

    let valid_equiv = explicit_equiv.filter(|&(ea, eb)| {
        ea <= eb
            && eb < d.words.len()
            && d.words[ea].source_id == d.words[a].source_id
            && d.words[eb].source_id == d.words[a].source_id
            && !(ea <= b && eb >= a)
            && !content_stems(&d.words, ea, eb).is_empty()
    });

    let mut keep_stems = content_stems(&d.words, ka, kb);
    if let Some((ea, eb)) = valid_equiv {
        keep_stems.extend(content_stems(&d.words, ea, eb));
    }

    // 1. Strict polar/negation/numeric/scope qualification check (applies to ANY length,
    //    ignoring punctuation, word count, `is_model_fragment`, and filler flags!).
    for i in a..=b {
        let norm = d.words[i].norm.as_str();
        if is_negation(norm) {
            let keeper_has_neg = (ka..=kb)
                .chain(valid_equiv.into_iter().flat_map(|(ea, eb)| ea..=eb))
                .any(|ki| is_negation(&d.words[ki].norm));
            if !keeper_has_neg {
                return true;
            }
            // Verify the negated predicate/object stem immediately governed by this negation
            // also survives (preventing "not uploaded" -> "not slow" from discarding "uploaded").
            if !d.words[i].text.ends_with(['.', '!', '?']) {
                for next_w in &d.words[(i + 1)..=b.min(i + 4)] {
                    let next_norm = next_w.norm.as_str();
                    if next_norm.len() >= 3
                        && !STOP_WORDS.contains(&next_norm)
                        && !is_pure_hesitation(next_norm)
                        && !is_negation(next_norm)
                    {
                        if !keep_stems.contains(&stem_key(next_norm)) {
                            return true;
                        }
                        break;
                    }
                    if next_w.text.ends_with(['.', '!', '?']) {
                        break;
                    }
                }
            }
        } else if is_strict_qualifier(norm) && !is_demonstrative_one(&d.words, i, a, b) {
            let target_stem = stem_key(norm);
            let keeper_has_qual = (ka..=kb)
                .chain(valid_equiv.into_iter().flat_map(|(ea, eb)| ea..=eb))
                .any(|ki| stem_key(&d.words[ki].norm) == target_stem);
            if !keeper_has_qual {
                return true;
            }
        }
    }

    // 2. Compare content stems and mid-clause proper/technical identifiers against keeper.
    let disc_stems = content_stems(&d.words, a, b);
    if disc_stems.is_empty() {
        return false;
    }
    let unmatched: Vec<&String> = disc_stems.difference(&keep_stems).collect();
    if unmatched.is_empty() {
        return false;
    }

    // Protect unmatched mid-sentence capitalized proper nouns / technical names (e.g. "Braille",
    // "FFmpeg", "ProRes") and ALL-CAPS acronyms (e.g. "API", "HIPAA", "SSO").
    for i in a..=b {
        let raw_txt = edit::corrected(&d.captions, &d.words[i]);
        let trimmed = raw_txt.trim_matches(|c: char| !c.is_alphanumeric());
        let norm = d.words[i].norm.as_str();
        if trimmed.is_empty() || STOP_WORDS.contains(&norm) || META_RESTART_WORDS.contains(&norm) {
            continue;
        }
        let prev_ends_sent = i == a || d.words[i - 1].text.ends_with(['.', '!', '?']);
        let is_mid_proper =
            !prev_ends_sent && trimmed.chars().next().is_some_and(char::is_uppercase);
        let alpha_count = trimmed.chars().filter(|c| c.is_alphabetic()).count();
        let is_acronym = alpha_count >= 2
            && trimmed
                .chars()
                .filter(|c| c.is_alphabetic())
                .all(char::is_uppercase);
        if (is_mid_proper || is_acronym) && !keep_stems.contains(&stem_key(norm)) {
            return true;
        }
    }

    let matched_count = disc_stems.len() - unmatched.len();

    // 3. If a valid specific `equivalentKeptFrom..To` anchor was supplied, accept paraphrase
    //    equivalence only when grounded (rejecting lazy echoes of >22-word keepers AND tiny
    //    zero-overlap keepers like 2-word "Start editing." cited against a 2-stem claim).
    if let Some((ea, eb)) = valid_equiv {
        let equiv_stems_len = content_stems(&d.words, ea, eb).len();
        let lazy_whole_echo = ea == ka
            && eb == kb
            && (kb - ka + 1) > 22
            && (b - a + 1) >= 6
            && unmatched.len() * 2 > disc_stems.len();
        let ungrounded_tiny_keeper =
            !is_model_fragment && matched_count == 0 && ((kb - ka + 1) <= 4 || equiv_stems_len < 3);
        if !lazy_whole_echo && !ungrounded_tiny_keeper {
            return false;
        }
    }

    // 4. Legacy replies (`keep` / `suggestions`) lack `equivalentKeptFrom`; allow a single
    //    stumbled word substitution only when >= 3 content stems (`>= 75%`) match the keeper.
    if !has_modern_schema && unmatched.len() == 1 && matched_count >= 3 {
        return false;
    }

    // 5. Lightweight abandoned-fragment check (only after passing Step 1's strict negation/
    //    qualifier/number gate and Step 2's proper-noun/acronym gate!):
    //    - Ends on a dangling connector/stop-word, explicit cutoff dash/comma, or restart word,
    //    - Unpunctuated <= 6-word cutoff (already verified free of negations, numbers, qualifiers,
    //      proper nouns, and acronyms), or
    //    - Model-classified <= 6-word unfinished fragment with <= 2 non-meta stems unmatched.
    let last_norm = d.words[b].norm.as_str();
    if STOP_WORDS.contains(&last_norm)
        || META_RESTART_WORDS.contains(&last_norm)
        || d.words[b].text.ends_with(['—', '-', ',', '…'])
    {
        return false;
    }
    let ends_sentence = d.words[b].text.ends_with(['.', '!', '?']);
    let word_len = b - a + 1;
    if !ends_sentence && word_len <= 6 {
        return false;
    }
    let non_meta_unmatched = unmatched
        .iter()
        .filter(|s| !META_RESTART_WORDS.contains(&s.as_str()))
        .count();
    !(is_model_fragment && word_len <= 6 && non_meta_unmatched <= 2)
}

fn extract_attempt_claims(
    d: &Document,
    a: usize,
    b: usize,
    ka: usize,
    kb: usize,
    equiv: Option<(usize, usize)>,
) -> Vec<ClaimAnchor> {
    if a > b || b >= d.words.len() {
        return Vec::new();
    }
    let keep_stems = if ka <= kb && kb < d.words.len() {
        content_stems(&d.words, ka, kb)
    } else {
        HashSet::new()
    };
    let claim_word_ids: Vec<String> = (a..=b)
        .filter(|&i| {
            let n = d.words[i].norm.as_str();
            is_negation(n)
                || (is_strict_qualifier(n) && !is_demonstrative_one(&d.words, i, a, b))
                || (n.len() >= 3
                    && !STOP_WORDS.contains(&n)
                    && !is_pure_hesitation(n)
                    && !META_RESTART_WORDS.contains(&n)
                    && !keep_stems.contains(&stem_key(n)))
        })
        .map(|i| d.words[i].word_id())
        .collect();
    if claim_word_ids.is_empty() {
        return Vec::new();
    }
    let equivalent_word_ids = match equiv {
        Some((ea, eb)) if ea <= eb && eb < d.words.len() => {
            (ea..=eb).map(|i| d.words[i].word_id()).collect()
        }
        _ => Vec::new(),
    };
    vec![ClaimAnchor {
        claim_word_ids,
        equivalent_word_ids,
        summary: preview_excerpt(d, a, b),
    }]
}

/// Split a coarse multi-attempt discard span (`a..=b`) at sentence boundaries, commas before
/// capital restarts, or `>= 0.85s` pauses whenever the span exceeds `15.0s` / `35` words OR
/// contains an unpreserved claim alongside an introductory false start.
pub fn split_coarse_subattempts(
    d: &Document,
    a: usize,
    b: usize,
    force_for_claim: bool,
) -> Vec<(usize, usize)> {
    if a >= b {
        return vec![(a, b)];
    }
    let span_dur =
        (d.words[b].range.end().0 - d.words[a].range.start().0) as f64 / FLICKS_PER_SECOND as f64;
    let word_count = b - a + 1;
    if !force_for_claim && span_dur < 15.0 && word_count <= 35 {
        return vec![(a, b)];
    }
    let mut parts = Vec::new();
    let mut cur = a;
    for i in a..b {
        let punct = d.words[i].text.ends_with(['.', '!', '?']);
        let comma_restart =
            force_for_claim && d.words[i].text.ends_with([',', '—', '-']) && i > cur;
        let gap = (d.words[i + 1].range.start().0 - d.words[i].range.end().0) as f64
            / FLICKS_PER_SECOND as f64;
        if punct || comma_restart || (gap >= 0.85 && i > cur) {
            parts.push((cur, i));
            cur = i + 1;
        }
    }
    if cur <= b {
        parts.push((cur, b));
    }
    parts
}

/// Carve `protected` out of unlocked, non-user, non-frozen cuts matching the requested
/// reason set using `Cut::split_auto` (preserving automatic provenance without setting `user_edited`).
pub fn subtract_range_from_auto_cuts(
    cuts: &mut CutList,
    source_id: SourceId,
    protected: TimeRange,
    frozen: &HashSet<CutId>,
    protect_pauses_and_fillers: bool,
    min_frame_flicks: i64,
) -> Vec<ConflictNotice> {
    subtract_range_with_filter(
        cuts,
        source_id,
        protected,
        frozen,
        |reason| {
            if protect_pauses_and_fillers {
                true
            } else {
                matches!(
                    reason,
                    CutReason::Retake | CutReason::Repeated | CutReason::OffTopic
                )
            }
        },
        min_frame_flicks,
    )
}

fn subtract_range_with_filter(
    cuts: &mut CutList,
    source_id: SourceId,
    protected: TimeRange,
    frozen: &HashSet<CutId>,
    include_reason: impl Fn(CutReason) -> bool,
    min_frame_flicks: i64,
) -> Vec<ConflictNotice> {
    let mut conflicts = Vec::new();
    let existing: Vec<Cut> = cuts
        .for_source(source_id)
        .iter()
        .filter(|c| c.range.overlaps(protected))
        .cloned()
        .collect();
    let mut deltas = Vec::new();
    for cut in existing {
        if !include_reason(cut.reason) {
            continue;
        }
        if frozen.contains(&cut.id) || cut.is_protected() {
            if cut.removes_footage() {
                conflicts.push(ConflictNotice {
                    source_id: source_id.as_uuid().to_string(),
                    start_flicks: cut.range.start().0.max(protected.start().0),
                    end_flicks: cut.range.end().0.min(protected.end().0),
                    message: "An existing manual or frozen cut overlaps protected or chosen speech and was preserved.".into(),
                });
            }
            continue;
        }
        let remainder: Vec<TimeRange> = cut
            .range
            .subtract(protected)
            .into_iter()
            .filter(|r| r.duration().0 >= min_frame_flicks.max(1))
            .collect();
        let mut iter = remainder.into_iter();
        let first = iter.next().map(|r| cut.split_auto(r, cut.id));
        deltas.push(CutDelta {
            before: Some(cut.clone()),
            after: first,
        });
        for extra in iter {
            deltas.push(CutDelta {
                before: None,
                after: Some(cut.split_auto(extra, CutId::new())),
            });
        }
    }
    if !deltas.is_empty() {
        let _ = cuts.restore_batch(&deltas);
    }
    conflicts
}

/// Snap a word-indexed discard span `a..=b` to a frame-aligned quiet valley without ever
/// encroaching on adjacent kept words' refined acoustic onsets/offsets. Returns `None` if
/// the span is shorter than one media frame (`unrepresentable_micro`).
pub fn snap_discard_range(
    source: &Source,
    words: &[Word],
    refined_words: &[Word],
    a: usize,
    b: usize,
    silences: Option<&SilenceMap>,
    rules: Option<&Rules>,
) -> Option<TimeRange> {
    let raw = TimeRange::new(words[a].range.start(), words[b].range.end()).ok()?;
    let frame_flicks = source.frame_rate.frame_duration().0;

    // When 10ms acoustic loudness data is available, snap outward to the quietest
    // acoustic valley around the deleted word(s) while strictly staying outside adjacent
    // kept words' refined onsets/offsets (eliminating 20-35ms stutter slivers).
    if let Some(sil) = silences
        && !sil.loudness_dbfs.is_empty()
        && let Some(acoustic) =
            crate::rules::speech_edges::acoustic_word_cut_range(source, words, a, b, Some(sil))
        && acoustic.duration().0 >= frame_flicks
    {
        return Some(acoustic);
    }

    // Hard acoustic ceiling/floor from adjacent kept words' refined bounds so a cut never
    // swallows the opening consonant of the surviving keeper or the tail of the preceding word.
    let prev_end = if a > 0 && words[a - 1].source_id == source.id {
        let prev_wid = words[a - 1].word_id();
        refined_words
            .iter()
            .find(|rw| rw.word_id() == prev_wid)
            .map_or(words[a - 1].range.end(), |rw| rw.range.end())
    } else {
        Time::ZERO
    };
    let next_start = if b + 1 < words.len() && words[b + 1].source_id == source.id {
        let next_wid = words[b + 1].word_id();
        refined_words
            .iter()
            .find(|rw| rw.word_id() == next_wid)
            .map_or(words[b + 1].range.start(), |rw| rw.range.start())
    } else {
        source.duration
    };

    let min_start = prev_end.max(raw.start());
    let max_end = next_start.min(raw.end().min(source.duration));
    let bounded = TimeRange::new(min_start, max_end).ok()?;
    if bounded.duration().0 < frame_flicks {
        return None;
    }

    let _ = rules;
    // Prefer OUTWARD frame alignment within adjacent kept-word guards so frame quantization
    // removes 100% of the deleted filler/retake word instead of leaving 10-33ms stutter tails.
    let st = bounded
        .start()
        .floor_to_frame(source.frame_rate)
        .ok()
        .filter(|&t| t >= prev_end)
        .or_else(|| bounded.start().ceil_to_frame(source.frame_rate).ok())?;
    let en = bounded
        .end()
        .ceil_to_frame(source.frame_rate)
        .ok()
        .filter(|&t| t <= next_start && t <= source.duration)
        .or_else(|| {
            bounded
                .end()
                .floor_to_frame(source.frame_rate)
                .ok()
                .map(|t| t.min(source.duration))
        })?;
    let aligned = TimeRange::new(st, en).ok()?;
    (aligned.duration().0 >= frame_flicks).then_some(aligned)
}

#[derive(Clone, Debug)]
struct CandidateRow {
    a: usize,
    b: usize,
    ka: usize,
    kb: usize,
    has_keeper: bool,
    kind: CutReason,
    is_fragment: bool,
    ask_user: bool,
    equiv: Option<(usize, usize)>,
    reason: String,
    question: String,
    opt1: String,
    opt2: String,
}

fn coalesce_same_policy_performance_locks(protections: &mut Vec<ProtectionRecord>, sid_str: &str) {
    loop {
        let mut merged_pair: Option<(usize, usize)> = None;
        for i in 0..protections.len() {
            if protections[i].source_id != sid_str
                || protections[i].kind != ProtectionKind::Performance
            {
                continue;
            }
            for j in (i + 1)..protections.len() {
                if protections[j].source_id == sid_str
                    && protections[j].kind == ProtectionKind::Performance
                    && protections[i].user_explicit == protections[j].user_explicit
                    && protections[i].allow_pause_filler_cleanup
                        == protections[j].allow_pause_filler_cleanup
                    && protections[i].start_flicks <= protections[j].end_flicks
                    && protections[i].end_flicks >= protections[j].start_flicks
                {
                    merged_pair = Some((i, j));
                    break;
                }
            }
            if merged_pair.is_some() {
                break;
            }
        }
        if let Some((i, j)) = merged_pair {
            let right = protections.remove(j);
            protections[i].start_flicks = protections[i].start_flicks.min(right.start_flicks);
            protections[i].end_flicks = protections[i].end_flicks.max(right.end_flicks);
        } else {
            break;
        }
    }
}

/// Align any later `Performance` replay lock on `primary_source_id` that echoes an earlier
/// `Performance` demo lock so (a) skipped opening words/hesitations matching the earlier demo's
/// start are included, and (b) a `<= 2.2s` UI playback-launch pause immediately after a playback
/// cue sentence (`play`, `replay`, `listen`, `watch`, `preview`, `recording`) is preserved intact.
fn align_paired_demo_replays(
    d: &Document,
    primary_source_id: SourceId,
    sid_str: &str,
    refined_by_id: &HashMap<String, &Word>,
    protections: &mut [ProtectionRecord],
) -> HashSet<usize> {
    let mut paired = HashSet::new();
    let src_word_indices: Vec<usize> = d
        .words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.source_id == primary_source_id)
        .map(|(idx, _)| idx)
        .collect();
    if src_word_indices.len() < 4 {
        return paired;
    }

    let word_span_for = |range: TimeRange| -> Option<(usize, usize)> {
        let overlapping: Vec<usize> = src_word_indices
            .iter()
            .copied()
            .filter(|&wi| d.words[wi].range.overlaps(range))
            .collect();
        Some((*overlapping.first()?, *overlapping.last()?))
    };

    let mut perf_indices: Vec<usize> = protections
        .iter()
        .enumerate()
        .filter(|(_, p)| p.source_id == sid_str && p.kind == ProtectionKind::Performance)
        .map(|(i, _)| i)
        .collect();
    perf_indices.sort_by_key(|&i| protections[i].start_flicks);

    for pos in 1..perf_indices.len() {
        let rep_pi = perf_indices[pos];
        let Some(rep_range) = protections[rep_pi].range() else {
            continue;
        };
        let Some((mut rep_a, rep_b)) = word_span_for(rep_range) else {
            continue;
        };
        let rep_stems = content_stems(&d.words, rep_a, rep_b);
        if rep_stems.is_empty() {
            continue;
        }

        let mut matched_orig: Option<(usize, usize)> = None;
        for &orig_pi in &perf_indices[..pos] {
            let Some(orig_range) = protections[orig_pi].range() else {
                continue;
            };
            if orig_range.overlaps(rep_range) {
                continue;
            }
            let Some((oa, ob)) = word_span_for(orig_range) else {
                continue;
            };
            let orig_stems = content_stems(&d.words, oa, ob);
            let shared = rep_stems.intersection(&orig_stems).count();
            if shared >= 2 {
                matched_orig = Some((oa, ob));
                // Broad timing locks need more than two common stems. Match an actual
                // replayed phrase in the earlier, disjoint performance.
                let replay = &d.words[rep_a..=rep_b];
                if replay.len() >= 3
                    && d.words[oa..=ob]
                        .windows(3)
                        .any(|phrase| phrase.iter().zip(replay).all(|(a, b)| a.norm == b.norm))
                {
                    paired.extend([orig_pi, rep_pi]);
                }
                break;
            }
        }
        let Some((orig_a, orig_b)) = matched_orig else {
            continue;
        };

        // Collect normalized tokens & stems from the opening 10 words of the earlier live demo.
        let orig_prefix_end = orig_b.min(orig_a + 9);
        let orig_prefix_keys: HashSet<String> = (orig_a..=orig_prefix_end)
            .map(|wi| stem_key(&d.words[wi].norm))
            .collect();

        // 1. Walk `rep_a` backward up to 6 words on this source (across <= 3.0s gaps) if those
        //    words match the earlier demo's opening words/hesitations!
        for _ in 0..6 {
            if rep_a == 0 || d.words[rep_a - 1].source_id != primary_source_id {
                break;
            }
            let gap = d.words[rep_a].range.start().0 - d.words[rep_a - 1].range.end().0;
            if gap > 3 * FLICKS_PER_SECOND {
                break;
            }
            let cand_norm = d.words[rep_a - 1].norm.as_str();
            let cand_matches =
                is_pure_hesitation(cand_norm) || orig_prefix_keys.contains(&stem_key(cand_norm));
            if cand_matches {
                rep_a -= 1;
            } else {
                break;
            }
        }
        protections[rep_pi].start_flicks = protections[rep_pi]
            .start_flicks
            .min(d.words[rep_a].range.start().0);

        // 2. If the <= 10 presenter words immediately preceding `rep_a` introduce playback/replay
        //    and the launch gap before `rep_a` is <= 2.2s, lock that playback-launch gap too!
        if rep_a > 0 && d.words[rep_a - 1].source_id == primary_source_id {
            let lookback_start = rep_a.saturating_sub(10);
            let has_playback_cue = (lookback_start..rep_a)
                .filter(|&wi| d.words[wi].source_id == primary_source_id)
                .any(|wi| {
                    let st = stem_key(&d.words[wi].norm);
                    matches!(
                        st.as_str(),
                        "play"
                            | "playback"
                            | "replay"
                            | "listen"
                            | "hear"
                            | "watch"
                            | "preview"
                            | "record"
                            | "demo"
                            | "example"
                    )
                });
            let prev_end = refined_by_id
                .get(&d.words[rep_a - 1].word_id())
                .map_or(d.words[rep_a - 1].range.end(), |rw| rw.range.end());
            let launch_gap = protections[rep_pi].start_flicks - prev_end.0;
            if has_playback_cue && launch_gap > 0 && launch_gap <= FLICKS_PER_SECOND * 22 / 10 {
                protections[rep_pi].start_flicks = prev_end.0;
            }
        }
    }
    paired
}

/// A long silent head or tail must not disguise a lock covering the entire spoken take.
fn is_unsupported_source_wide_lock(words: &[&Word], range: TimeRange, duration: Time) -> bool {
    let (Some(first), Some(last)) = (words.first(), words.last()) else {
        return false;
    };
    let covers_most =
        |covered: i64, total: i64| i128::from(covered) * 100 >= i128::from(total) * 85;
    let spoken_start = first.range.start();
    let spoken_end = last.range.end();
    let covered = range.end().min(spoken_end).0 - range.start().max(spoken_start).0;
    if !covers_most(range.duration().0, duration.0)
        && !covers_most(covered, spoken_end.0 - spoken_start.0)
    {
        return false;
    }
    // A bounded performance can have presenter narration on either side. An isolated
    // hesitation or a stray word at the edge is insufficient evidence of a separate passage.
    let before = words.partition_point(|w| w.range.end() <= range.start());
    let after = words.partition_point(|w| w.range.start() < range.end());
    let has_narration = |side: &[&Word]| {
        side.iter()
            .filter(|w| !w.norm.is_empty() && !is_pure_hesitation(&w.norm))
            .take(3)
            .count()
            == 3
    };
    let separate_passage = |at: usize| {
        at > 0
            && at < words.len()
            && (words[at - 1]
                .text
                .ends_with(['.', '?', '!', '。', '？', '！'])
                || words[at].range.start().0 - words[at - 1].range.end().0
                    >= FLICKS_PER_SECOND * 85 / 100)
    };
    !(separate_passage(before) && has_narration(&words[..before])
        || separate_passage(after) && has_narration(&words[after..])
        || has_spoken_timing_cue(&words[before..after]))
}

/// Look for an announced performance in the source words. The model's reason, a demo
/// preset, and a bare mention of silence or recording are not evidence of timing intent.
fn has_spoken_timing_cue(words: &[&Word]) -> bool {
    words.iter().enumerate().any(|(i, word)| {
        if !matches!(
            word.norm.as_str(),
            "listen"
                | "watch"
                | "demonstrate"
                | "demonstrating"
                | "intentionally"
                | "deliberately"
                | "intentional"
                | "deliberate"
                | "ill"
                | "well"
                | "lets"
                | "will"
        ) {
            return false;
        }
        // A cue belongs to one utterance. Do not join "listen to this microphone."
        // to an unrelated mention of silence in a later sentence.
        let phrase = &words[i..words.len().min(i + 12)];
        let len = phrase
            .windows(2)
            .position(|pair| {
                pair[0].text.ends_with(['.', '?', '!', ';'])
                    || pair[1].range.start().0 - pair[0].range.end().0 > FLICKS_PER_SECOND / 2
            })
            .map_or(phrase.len(), |idx| idx + 1);
        let tokens: Vec<_> = phrase[..len].iter().map(|w| w.norm.as_str()).collect();
        let cleanup_verbs = ["cut", "remov", "trim", "skip", "shorten", "delet"];
        if tokens
            .iter()
            .any(|w| matches!(*w, "not" | "dont") || cleanup_verbs.iter().any(|v| w.starts_with(v)))
        {
            return false;
        }
        match tokens.as_slice() {
            ["listen", "to", rest @ ..]
            | ["watch" | "demonstrate" | "demonstrating", rest @ ..] => rest
                .iter()
                .any(|w| matches!(*w, "silence" | "pause" | "pausing" | "hesitation")),
            [
                "intentionally" | "deliberately",
                "pause" | "pausing" | "wait" | "hesitate",
                ..,
            ]
            | [
                "intentional" | "deliberate",
                "silence" | "pause" | "hesitation",
                ..,
            ]
            | [
                "ill" | "well" | "lets" | "will",
                "pause" | "wait",
                "here" | "for" | "silently",
                ..,
            ] => true,
            _ => false,
        }
    })
}

/// Execute the complete two-phase `CutReview` planner on a cloned `CutList` + `conversation`,
/// run source-scoped `absorb_adjacent_silence`, and enforce final post-coalescing obligations
/// before committing back to `d`.
#[allow(clippy::too_many_arguments)]
pub fn apply_cut_review_planned(
    d: &mut Document,
    window_words: &[usize],
    core_start_local: usize,
    lookup: &impl Fn(&str) -> Result<usize, &'static str>,
    answer: &Value,
    provider: &str,
    frozen: &HashSet<CutId>,
    silences: &BTreeMap<SourceId, Arc<SilenceMap>>,
    rules: Option<&Rules>,
    allowed_filler_ids: &HashSet<String>,
) -> Result<(), &'static str> {
    ensure_conversation_schema(d);
    if window_words.is_empty() {
        return Ok(());
    }
    let primary_source_id = d.words[window_words[0]].source_id;
    if d.checkpoints
        .iter()
        .any(|cp| cp.source_id == primary_source_id && !cp.complete)
    {
        return Err(
            "Retake review is waiting for a complete transcript. Resume transcription first.",
        );
    }
    let source = d
        .project
        .sources()
        .iter()
        .find(|s| s.id == primary_source_id)
        .cloned()
        .ok_or("Source unavailable.")?;
    let frame_flicks = source.frame_rate.frame_duration().0;
    let sid_str = primary_source_id.as_uuid().to_string();
    let current_sig = transcript_signature(d, primary_source_id);
    let refined_words = if let Some(map) = silences.get(&primary_source_id) {
        speech_edges::refine(&d.words, primary_source_id, map)
    } else {
        d.words.clone()
    };
    let refined_by_id: HashMap<String, _> =
        refined_words.iter().map(|w| (w.word_id(), w)).collect();
    let doc_to_local: HashMap<usize, usize> = window_words
        .iter()
        .enumerate()
        .map(|(l, &di)| (di, l))
        .collect();

    let mut cuts = d.cuts.clone();
    let mut conv = d.conversation.clone();
    let mut protections: Vec<ProtectionRecord> = conv
        .get("protections")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    protections.retain(|p| {
        p.source_id != sid_str
            || p.user_explicit
            || p.passage_id.is_some()
            || p.transcript_sig == current_sig
    });

    let mut passages: BTreeMap<String, PassageRecord> = conv
        .get("passages")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    {
        let doc_word_id_map: HashMap<String, usize> = d
            .words
            .iter()
            .enumerate()
            .map(|(i, w)| (w.word_id(), i))
            .collect();
        passages.retain(|_, p| {
            if p.source_id != sid_str || p.transcript_sig == current_sig {
                return true;
            }
            if reattach_passage_attempts(d, primary_source_id, p, &doc_word_id_map, &current_sig)
                .is_ok()
            {
                true
            } else {
                p.user_decided
            }
        });
    }
    let mut conflicts: Vec<ConflictNotice> = Vec::new();

    let strval = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().trim().to_owned();
    let rows = |k: &str| answer[k].as_array().map(Vec::as_slice).unwrap_or(&[]);

    // =========================================================================
    // STEP 1: Fail-Closed Protection Validation (before ANY destructive edit!)
    // =========================================================================
    let mut prior_machine_locks: HashSet<_> = protections
        .iter()
        .filter(|p| {
            p.source_id == sid_str && p.kind == ProtectionKind::Performance && !p.user_explicit
        })
        .map(|p| p.id.clone())
        .collect();
    for ps in rows("protectedSpans").iter().chain(rows("preserve").iter()) {
        let from_tag = strval(ps, "from");
        let to_tag = strval(ps, "to");
        if from_tag.is_empty() || to_tag.is_empty() {
            return Err("Invalid protected span.");
        }
        let a = lookup(&from_tag).map_err(|_| "Invalid protected span.")?;
        let b = lookup(&to_tag).map_err(|_| "Invalid protected span.")?;
        if a > b
            || d.words[a].source_id != primary_source_id
            || d.words[b].source_id != primary_source_id
        {
            return Err("Invalid protected span.");
        }
        // Preserve full ASR word bounds unless Apple ASR stretched the word edge by > 200ms
        // into an adjacent silence (`Handoff §2.1 #3`), in which case release the stretched
        // outer silence while keeping a 120ms cushion around the acoustically refined speech edge.
        let stretch_threshold = FLICKS_PER_SECOND / 5; // 200ms
        let edge_cushion = FLICKS_PER_SECOND * 12 / 100; // 120ms
        let raw_start = d.words[a].range.start();
        let raw_end = d.words[b].range.end();
        let ref_start = refined_by_id
            .get(&d.words[a].word_id())
            .map_or(raw_start, |rw| rw.range.start());
        let ref_end = refined_by_id
            .get(&d.words[b].word_id())
            .map_or(raw_end, |rw| rw.range.end());
        let mut start_t = if ref_start.0 - raw_start.0 > stretch_threshold {
            Time((ref_start.0 - edge_cushion).max(raw_start.0))
        } else {
            raw_start
        };
        let mut end_t = if raw_end.0 - ref_end.0 > stretch_threshold {
            Time((ref_end.0 + edge_cushion).min(raw_end.0))
        } else {
            raw_end
        };
        // Extend across contiguous audible pre-onset breath / decaying speech tail (up to 200ms
        // lead / 300ms trail) when ASR truncates a word boundary slightly inside audible decay.
        if let Some(map) = silences.get(&primary_source_id)
            && !map.loudness_dbfs.is_empty()
        {
            let win_f = crate::audio::silence::WINDOW_FLICKS;
            let decay_floor = (map.speech_level_dbfs - 28.0).max(-52.0);
            let prev_limit = if a > 0 && d.words[a - 1].source_id == primary_source_id {
                d.words[a - 1].range.end().0
            } else {
                0
            };
            let next_limit =
                if b + 1 < d.words.len() && d.words[b + 1].source_id == primary_source_id {
                    d.words[b + 1].range.start().0
                } else {
                    source.duration.0
                };

            let min_lead = prev_limit.max(raw_start.0 - FLICKS_PER_SECOND / 5).max(0);
            let mut first_win = (start_t.0 / win_f).max(0) as usize;
            let min_win = (min_lead / win_f).max(0) as usize;
            let mut quiet_streak = 0usize;
            let mut best_lead_win = first_win;
            while first_win > min_win {
                first_win -= 1;
                let db = map
                    .loudness_dbfs
                    .get(first_win)
                    .copied()
                    .unwrap_or(crate::audio::silence::DBFS_FLOOR);
                if db.is_finite() && db > decay_floor {
                    best_lead_win = first_win;
                    quiet_streak = 0;
                } else {
                    quiet_streak += 1;
                    if quiet_streak >= 2 {
                        break;
                    }
                }
            }
            if best_lead_win < (start_t.0 / win_f).max(0) as usize {
                let cushioned = (best_lead_win.saturating_sub(4) as i64 * win_f).max(min_lead);
                start_t = start_t.min(Time(cushioned));
            }

            let max_trail = next_limit
                .min(raw_end.0 + FLICKS_PER_SECOND * 3 / 10)
                .min(source.duration.0);
            let start_trail_win = (end_t.0 / win_f).max(0) as usize;
            let max_win = ((max_trail / win_f).max(0) as usize).min(map.loudness_dbfs.len());
            let mut quiet_after = 0usize;
            let mut last_audible_win = None;
            for (w_idx, &db) in map
                .loudness_dbfs
                .iter()
                .enumerate()
                .take(max_win)
                .skip(start_trail_win)
            {
                if db.is_finite() && db > decay_floor {
                    last_audible_win = Some(w_idx);
                    quiet_after = 0;
                } else {
                    quiet_after += 1;
                    if quiet_after >= 2 {
                        break;
                    }
                }
            }
            if let Some(lw) = last_audible_win {
                let cushioned = ((lw + 4) as i64 * win_f).min(max_trail);
                end_t = end_t.max(Time(cushioned));
            }
        }

        if ps["includeLeadingSilence"].as_bool() == Some(true) {
            if a > 0 && d.words[a - 1].source_id == primary_source_id {
                let prev_end = refined_by_id
                    .get(&d.words[a - 1].word_id())
                    .map_or(d.words[a - 1].range.end(), |rw| rw.range.end());
                start_t = start_t.min(prev_end);
            } else {
                start_t = Time::ZERO;
            }
        }
        if ps["includeTrailingSilence"].as_bool() == Some(true) {
            if b + 1 < d.words.len() && d.words[b + 1].source_id == primary_source_id {
                let next_start = refined_by_id
                    .get(&d.words[b + 1].word_id())
                    .map_or(d.words[b + 1].range.start(), |rw| rw.range.start());
                end_t = end_t.max(next_start);
            } else {
                end_t = source.duration;
            }
        }
        if let Some(sf) = ps["startFlicks"].as_i64().or_else(|| {
            ps["startSec"]
                .as_f64()
                .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
        }) {
            start_t = start_t.min(Time(sf.clamp(0, source.duration.0)));
        }
        if let Some(ef) = ps["endFlicks"].as_i64().or_else(|| {
            ps["endSec"]
                .as_f64()
                .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
        }) {
            end_t = end_t.max(Time(ef.clamp(0, source.duration.0)));
        }
        let range = TimeRange::new(start_t, end_t).map_err(|_| "Invalid protected span.")?;
        // CutReview is an automatic provider response. Only creator actions can own a lock.
        let req_allow_cleanup = match ps.get("allowPauseFillerCleanup") {
            Some(v) => v.as_bool().ok_or("Invalid demo cleanup policy.")?,
            None => true,
        };
        if protections.iter().any(|p| {
            p.source_id == sid_str
                && p.kind == ProtectionKind::Performance
                && p.user_explicit
                && p.range().is_some_and(|r| r.contains_range(range))
        }) {
            continue;
        }
        let req_reason = {
            let r = strval(ps, "reason");
            if r.is_empty() {
                "Intentional demonstration".into()
            } else {
                r.chars().take(120).collect()
            }
        };

        // A fresh review may revise its own prior verdict for exactly this interval.
        // Keep distinct policies returned together so the stricter one governs shared time.
        if let Some(existing) = protections
            .iter_mut()
            .find(|p| p.range() == Some(range) && prior_machine_locks.remove(&p.id))
        {
            existing.allow_pause_filler_cleanup = req_allow_cleanup;
            existing.reason = req_reason;
        } else {
            protections.push(ProtectionRecord {
                id: format!("prot-{}", uuid::Uuid::now_v7()),
                source_id: sid_str.clone(),
                transcript_sig: current_sig.clone(),
                start_flicks: range.start().0,
                end_flicks: range.end().0,
                kind: ProtectionKind::Performance,
                passage_id: None,
                user_explicit: false,
                allow_pause_filler_cleanup: req_allow_cleanup,
                reason: req_reason,
            });
        }
    }
    coalesce_same_policy_performance_locks(&mut protections, &sid_str);

    let paired = align_paired_demo_replays(
        d,
        primary_source_id,
        &sid_str,
        &refined_by_id,
        &mut protections,
    );

    let source_words: Vec<_> = d
        .words
        .iter()
        .filter(|w| w.source_id == primary_source_id)
        .collect();
    for (i, prot) in protections.iter_mut().enumerate() {
        if prot.source_id == sid_str
            && prot.kind == ProtectionKind::Performance
            && !prot.user_explicit
            && !prot.allow_pause_filler_cleanup
            && !paired.contains(&i)
            && prot
                .range()
                .is_some_and(|r| is_unsupported_source_wide_lock(&source_words, r, source.duration))
        {
            prot.allow_pause_filler_cleanup = true;
        }
    }

    coalesce_same_policy_performance_locks(&mut protections, &sid_str);

    for prot in &protections {
        if prot.source_id != sid_str {
            continue;
        }
        if let Some(r) = prot.range() {
            let protect_all =
                prot.kind == ProtectionKind::Performance && !prot.allow_pause_filler_cleanup;
            conflicts.extend(subtract_range_from_auto_cuts(
                &mut cuts,
                primary_source_id,
                r,
                frozen,
                protect_all,
                frame_flicks,
            ));
        }
    }

    // =========================================================================
    // STEP 2: Normalize Modern (`retakeCuts`) & Legacy (`keep` / `suggestions`)
    //         Into Unified Candidate Rows
    // =========================================================================
    let has_modern_schema = answer.get("retakeCuts").is_some();
    let mut raw_candidates: Vec<CandidateRow> = Vec::new();
    if has_modern_schema {
        for rc in rows("retakeCuts") {
            let a = lookup(&strval(rc, "from"))?;
            let b = lookup(&strval(rc, "to"))?;
            if a > b
                || d.words[a].source_id != primary_source_id
                || d.words[b].source_id != primary_source_id
            {
                return Err("Invalid retake cut range.");
            }
            let kf = strval(rc, "keptFrom");
            let kt = strval(rc, "keptTo");
            let (ka, kb, has_keeper) = if !kf.is_empty() && !kt.is_empty() {
                let x = lookup(&kf)?;
                let y = lookup(&kt)?;
                if x > y
                    || d.words[x].source_id != primary_source_id
                    || d.words[y].source_id != primary_source_id
                {
                    return Err("Invalid keeper range.");
                }
                if a <= y && b >= x {
                    return Err("Retake overlaps its keeper.");
                }
                (x, y, true)
            } else {
                (b, b, false)
            };
            let eq_from = strval(rc, "equivalentKeptFrom");
            let eq_to = strval(rc, "equivalentKeptTo");
            let equiv = if !eq_from.is_empty() && !eq_to.is_empty() {
                let ex = lookup(&eq_from)?;
                let ey = lookup(&eq_to)?;
                if ex > ey || d.words[ex].source_id != primary_source_id {
                    return Err("Invalid equivalent claim range.");
                }
                Some((ex, ey))
            } else {
                None
            };
            let is_pure_filler = (a..=b).all(|wi| is_pure_hesitation(&d.words[wi].norm));
            let kind_str = rc["kind"].as_str().unwrap_or("retake");
            let is_frag = kind_str == "fragment";
            let kind = if kind_str == "filler" && is_pure_filler || is_pure_filler {
                CutReason::Filler
            } else {
                CutReason::Retake
            };
            let ask_flag = rc["decision"].as_str() == Some("ask_user") && kind == CutReason::Retake;
            let reason: String = {
                let r = strval(rc, "reason");
                if r.is_empty() {
                    "Superseded attempt; cleaner delivery kept.".into()
                } else {
                    r.chars().take(120).collect()
                }
            };
            if !ask_flag && kind == CutReason::Retake && has_keeper {
                let whole_unpreserved =
                    has_unpreserved_claim(d, a, b, ka, kb, equiv, true, is_frag);
                for (sa, sb) in split_coarse_subattempts(d, a, b, whole_unpreserved) {
                    let sub_unpreserved =
                        has_unpreserved_claim(d, sa, sb, ka, kb, equiv, true, is_frag);
                    raw_candidates.push(CandidateRow {
                        a: sa,
                        b: sb,
                        ka,
                        kb,
                        has_keeper: true,
                        kind,
                        is_fragment: is_frag,
                        ask_user: sub_unpreserved,
                        equiv,
                        reason: reason.clone(),
                        question: strval(rc, "question"),
                        opt1: strval(rc, "option1Label"),
                        opt2: strval(rc, "option2Label"),
                    });
                }
            } else {
                raw_candidates.push(CandidateRow {
                    a,
                    b,
                    ka,
                    kb,
                    has_keeper,
                    kind,
                    is_fragment: is_frag,
                    ask_user: ask_flag,
                    equiv,
                    reason,
                    question: strval(rc, "question"),
                    opt1: strval(rc, "option1Label"),
                    opt2: strval(rc, "option2Label"),
                });
            }
        }
    } else {
        let keep_rows = rows("keep");
        if !keep_rows.is_empty() {
            let mut kept_spans: Vec<(usize, usize)> = Vec::new();
            for k in keep_rows {
                let a = lookup(&strval(k, "from"))?;
                let b = lookup(&strval(k, "to"))?;
                if a > b
                    || d.words[a].source_id != primary_source_id
                    || d.words[b].source_id != primary_source_id
                {
                    return Err("Invalid keep range.");
                }
                let la = *doc_to_local.get(&a).ok_or("Unknown transcript word.")?;
                let lb = *doc_to_local.get(&b).ok_or("Unknown transcript word.")?;
                kept_spans.push((la, lb));
            }
            kept_spans.sort_unstable();
            let mut merged: Vec<(usize, usize)> = Vec::new();
            for (la, lb) in kept_spans {
                if let Some(last) = merged.last_mut()
                    && la <= last.1 + 1
                {
                    last.1 = last.1.max(lb);
                } else {
                    merged.push((la, lb));
                }
            }
            let fallback_reason: String = {
                let r = strval(answer, "reasoning");
                if r.is_empty() {
                    "Cut earlier attempt; kept cleaner final delivery.".into()
                } else {
                    r.chars().take(120).collect()
                }
            };
            let mut push_legacy_discard = |da: usize, db: usize, ka: usize, kb: usize| {
                let is_fill = (da..=db).all(|wi| is_pure_hesitation(&d.words[wi].norm));
                if is_fill {
                    raw_candidates.push(CandidateRow {
                        a: da,
                        b: db,
                        ka,
                        kb,
                        has_keeper: true,
                        kind: CutReason::Filler,
                        is_fragment: false,
                        ask_user: false,
                        equiv: None,
                        reason: "Removed standalone filler.".into(),
                        question: String::new(),
                        opt1: String::new(),
                        opt2: String::new(),
                    });
                } else {
                    for (sa, sb) in split_coarse_subattempts(d, da, db, false) {
                        raw_candidates.push(CandidateRow {
                            a: sa,
                            b: sb,
                            ka,
                            kb,
                            has_keeper: true,
                            kind: CutReason::Retake,
                            is_fragment: false,
                            ask_user: false,
                            equiv: None,
                            reason: fallback_reason.clone(),
                            question: String::new(),
                            opt1: String::new(),
                            opt2: String::new(),
                        });
                    }
                }
            };
            let mut cursor = 0usize;
            for &(ka_l, kb_l) in &merged {
                if cursor < ka_l {
                    push_legacy_discard(
                        window_words[cursor],
                        window_words[ka_l - 1],
                        window_words[ka_l],
                        window_words[kb_l],
                    );
                }
                cursor = kb_l + 1;
            }
            if cursor < window_words.len()
                && let Some(&(ka_l, kb_l)) = merged.last()
            {
                push_legacy_discard(
                    window_words[cursor],
                    *window_words.last().unwrap(),
                    window_words[ka_l],
                    window_words[kb_l],
                );
            }
        } else {
            for s in rows("suggestions") {
                let a = lookup(&strval(s, "from"))?;
                let b = lookup(&strval(s, "to"))?;
                let reason = strval(s, "reason");
                if a > b
                    || reason.is_empty()
                    || d.words[a].source_id != primary_source_id
                    || d.words[b].source_id != primary_source_id
                {
                    return Err("Invalid proposed cut.");
                }
                let kind_s = s["kind"].as_str().unwrap_or("retake");
                let kind = match kind_s {
                    "filler" => CutReason::Filler,
                    "tangent" => CutReason::OffTopic,
                    _ => CutReason::Retake,
                };
                let high = s["confidence"] == "high" && kind != CutReason::OffTopic;
                raw_candidates.push(CandidateRow {
                    a,
                    b,
                    ka: b,
                    kb: b,
                    has_keeper: false,
                    kind,
                    is_fragment: kind_s == "false_start" || kind_s == "fragment",
                    ask_user: !high && kind == CutReason::Retake,
                    equiv: None,
                    reason: reason.chars().take(120).collect(),
                    question: String::new(),
                    opt1: String::new(),
                    opt2: String::new(),
                });
            }
        }
    }

    // =========================================================================
    // STEP 3: Transitive Retry-Chain Resolution (`A -> B -> C`), Cycle/Fork
    //         Detection, Cross-Window Chain Forwarding & Terminal Claim Check
    // =========================================================================
    let n = raw_candidates.len();
    let mut resolved = raw_candidates.clone();
    for (i, item) in resolved.iter_mut().enumerate() {
        if !item.has_keeper || item.ask_user {
            continue;
        }
        let mut visited = HashSet::new();
        visited.insert(i);
        let mut current_row = i;
        let mut cur_ka = item.ka;
        let mut cur_kb = item.kb;
        let mut ambiguous_chain = false;
        loop {
            let superseding: Vec<usize> = (0..n)
                .filter(|&j| {
                    j != current_row
                        && !raw_candidates[j].ask_user
                        && raw_candidates[j].has_keeper
                        && raw_candidates[j].a <= cur_ka
                        && raw_candidates[j].b >= cur_kb
                })
                .collect();
            if superseding.is_empty() {
                break;
            }
            let first_j = superseding[0];
            let fork_conflict = superseding.iter().skip(1).any(|&oj| {
                raw_candidates[oj].ka > raw_candidates[first_j].kb
                    || raw_candidates[oj].kb < raw_candidates[first_j].ka
            });
            if fork_conflict || !visited.insert(first_j) {
                ambiguous_chain = true;
                break;
            }
            current_row = first_j;
            cur_ka = raw_candidates[first_j].ka;
            cur_kb = raw_candidates[first_j].kb;
        }
        if ambiguous_chain {
            item.ask_user = true;
        } else if (cur_ka, cur_kb) != (item.ka, item.kb) {
            item.ka = cur_ka;
            item.kb = cur_kb;
            if has_unpreserved_claim(
                d,
                item.a,
                item.b,
                cur_ka,
                cur_kb,
                item.equiv,
                has_modern_schema,
                item.is_fragment,
            ) {
                item.ask_user = true;
            }
        }
    }

    // Verify any explicit `equivalentKeptFrom..To` does NOT fall inside a discarded span!
    let snapshot_resolved = resolved.clone();
    for (i, item) in resolved.iter_mut().enumerate() {
        if !item.ask_user
            && item.has_keeper
            && item.kind == CutReason::Retake
            && let Some((ea, eb)) = item.equiv
        {
            let equiv_discarded = snapshot_resolved
                .iter()
                .enumerate()
                .any(|(j, other)| j != i && !other.ask_user && other.a <= eb && other.b >= ea);
            if equiv_discarded
                && has_unpreserved_claim(
                    d,
                    item.a,
                    item.b,
                    item.ka,
                    item.kb,
                    None,
                    has_modern_schema,
                    item.is_fragment,
                )
            {
                item.ask_user = true;
            }
        }
    }

    // Cross-window chain forwarding: if an earlier window cut `A` citing `retained_context = B`,
    // and this window cuts `B` citing `C`, verify `A`'s claims survive in `C` (else hold `B` as
    // `AskUser`), or update `A.retained_context = C`!
    let prior_ai_cuts: Vec<Cut> = cuts
        .for_source(primary_source_id)
        .iter()
        .filter(|c| {
            c.origin == CutOrigin::Ai && c.removes_footage() && c.retained_context.is_some()
        })
        .cloned()
        .collect();
    let mut forwarded_prior_deltas: Vec<CutDelta> = Vec::new();
    for prior in &prior_ai_cuts {
        let Some(ref rc_ctx) = prior.retained_context else {
            continue;
        };
        for row in &mut resolved {
            if row.ask_user || !row.has_keeper {
                continue;
            }
            let Ok(row_disc) =
                TimeRange::new(d.words[row.a].range.start(), d.words[row.b].range.end())
            else {
                continue;
            };
            if row_disc.overlaps(rc_ctx.range) {
                let prior_words: Vec<usize> = d
                    .words
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| {
                        w.source_id == primary_source_id && w.range.overlaps(prior.range)
                    })
                    .map(|(idx, _)| idx)
                    .collect();
                if let (Some(&pa), Some(&pb)) = (prior_words.first(), prior_words.last())
                    && has_unpreserved_claim(
                        d,
                        pa,
                        pb,
                        row.ka,
                        row.kb,
                        None,
                        has_modern_schema,
                        false,
                    )
                {
                    row.ask_user = true;
                } else if let Ok(new_kr) =
                    TimeRange::new(d.words[row.ka].range.start(), d.words[row.kb].range.end())
                {
                    let mut updated_prior = prior.clone();
                    updated_prior.retained_context = Some(RetainedContext {
                        source_id: primary_source_id,
                        range: new_kr,
                    });
                    forwarded_prior_deltas.push(CutDelta {
                        before: Some(prior.clone()),
                        after: Some(updated_prior),
                    });
                }
            }
        }
    }
    if !forwarded_prior_deltas.is_empty() {
        let _ = cuts.restore_batch(&forwarded_prior_deltas);
    }

    // =========================================================================
    // STEP 4: Collect All Pending `AskUser` Alternatives FIRST (`ask_order_independent`)
    // =========================================================================
    let mut pending_reserved_ranges: Vec<TimeRange> = Vec::new();
    for existing_p in passages.values() {
        if existing_p.source_id == sid_str && existing_p.choice == "pending" {
            for att in &existing_p.attempts {
                if let Some(r) = att.range() {
                    pending_reserved_ranges.push(r);
                }
            }
        }
    }

    let mut eligible_ask_rows: Vec<&CandidateRow> = Vec::new();
    for row in resolved.iter().filter(|r| r.ask_user && r.has_keeper) {
        if core_start_local > 0
            && doc_to_local
                .get(&row.a)
                .is_some_and(|&la| la < core_start_local)
            && passages.values().any(|p| {
                p.source_id == sid_str
                    && p.attempts.iter().any(|att| {
                        att.word_ids
                            .first()
                            .is_some_and(|wid| wid == &d.words[row.a].word_id())
                    })
            })
        {
            continue;
        }
        let Ok(v1_range) = TimeRange::new(d.words[row.a].range.start(), d.words[row.b].range.end())
        else {
            continue;
        };
        let Ok(v2_range) =
            TimeRange::new(d.words[row.ka].range.start(), d.words[row.kb].range.end())
        else {
            continue;
        };
        if v1_range == v2_range {
            continue;
        }
        let hits_perf_lock = protections.iter().any(|p| {
            p.source_id == sid_str
                && p.kind == ProtectionKind::Performance
                && p.range()
                    .is_some_and(|pr| pr.overlaps(v1_range) || pr.overlaps(v2_range))
        });
        let hits_user_passage = passages.values().any(|p| {
            p.source_id == sid_str
                && p.user_decided
                && p.attempts.iter().any(|att| {
                    att.range()
                        .is_some_and(|ar| ar.overlaps(v1_range) || ar.overlaps(v2_range))
                })
        });
        if hits_perf_lock || hits_user_passage {
            continue;
        }
        eligible_ask_rows.push(row);
    }

    // Group connected `ask_user` links (e.g. A->B and B->C) into unified multi-attempt passages.
    let mut visited_ask = vec![false; eligible_ask_rows.len()];
    for start_idx in 0..eligible_ask_rows.len() {
        if visited_ask[start_idx] {
            continue;
        }
        visited_ask[start_idx] = true;
        let mut comp_indices = vec![start_idx];
        let mut queue = vec![start_idx];
        while let Some(cur_i) = queue.pop() {
            let r1 = eligible_ask_rows[cur_i];
            let s1 = [(r1.a, r1.b), (r1.ka, r1.kb)];
            for (other_i, r2) in eligible_ask_rows.iter().enumerate() {
                if visited_ask[other_i] {
                    continue;
                }
                let s2 = [(r2.a, r2.b), (r2.ka, r2.kb)];
                let overlaps = s1
                    .iter()
                    .any(|&(x1, y1)| s2.iter().any(|&(x2, y2)| x1 <= y2 && y1 >= x2));
                if overlaps {
                    visited_ask[other_i] = true;
                    comp_indices.push(other_i);
                    queue.push(other_i);
                }
            }
        }

        let mut raw_spans: Vec<(usize, usize)> = Vec::new();
        for &ri in &comp_indices {
            let r = eligible_ask_rows[ri];
            raw_spans.push((r.a, r.b));
            raw_spans.push((r.ka, r.kb));
        }
        raw_spans.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (sa, sb) in raw_spans {
            if let Some(last) = spans.last_mut()
                && sa <= last.1
            {
                let ov = last.1.min(sb) - sa + 1;
                let min_len = (last.1 - last.0 + 1).min(sb - sa + 1);
                if ov * 2 > min_len {
                    last.1 = last.1.max(sb);
                    continue;
                }
            }
            spans.push((sa, sb));
        }
        if spans.len() < 2 {
            continue;
        }

        let mut att_ranges: Vec<TimeRange> = Vec::with_capacity(spans.len());
        let mut valid_ranges = true;
        for &(sa, sb) in &spans {
            if let Ok(tr) = TimeRange::new(d.words[sa].range.start(), d.words[sb].range.end()) {
                att_ranges.push(tr);
            } else {
                valid_ranges = false;
                break;
            }
        }
        if !valid_ranges {
            continue;
        }

        for &tr in &att_ranges {
            pending_reserved_ranges.push(tr);
        }

        for &tr in &att_ranges {
            conflicts.extend(subtract_range_from_auto_cuts(
                &mut cuts,
                primary_source_id,
                tr,
                frozen,
                false,
                frame_flicks,
            ));
        }

        // Remove ONLY leftover wordless silent margin stubs of local-rule `Retake` cuts right
        // adjacent to `att_ranges` — NEVER restoring earlier/later speech outside the passage (`P1-5`).
        {
            let margin_pad = FLICKS_PER_SECOND * 35 / 100;
            let orphan_rule_stubs: Vec<CutDelta> =
                cuts.for_source(primary_source_id)
                    .iter()
                    .filter(|c| {
                        c.origin == CutOrigin::Rule
                            && c.reason == CutReason::Retake
                            && !frozen.contains(&c.id)
                            && !c.is_protected()
                            && att_ranges.iter().any(|ar| {
                                let near = TimeRange::new(
                                    Time((ar.start().0 - margin_pad).max(0)),
                                    Time(ar.end().0 + margin_pad),
                                )
                                .ok();
                                near.is_some_and(|nr| c.range.overlaps(nr))
                            })
                            && !d.words.iter().any(|w| {
                                w.source_id == primary_source_id && w.range.overlaps(c.range)
                            })
                    })
                    .map(|c| CutDelta {
                        before: Some(c.clone()),
                        after: None,
                    })
                    .collect();
            if !orphan_rule_stubs.is_empty() {
                let _ = cuts.restore_batch(&orphan_rule_stubs);
            }
        }

        let span_anchor_parts: Vec<String> = spans
            .iter()
            .map(|&(sa, sb)| format!("{}..{}", d.words[sa].word_id(), d.words[sb].word_id()))
            .collect();
        let anchor_str = format!("{}:{}", sid_str, span_anchor_parts.join(":"));
        let pid = format!("psg-{}", &source_hash(&anchor_str)[..16]);
        if passages.get(&pid).is_some_and(|old| old.user_decided) {
            continue;
        }

        let k = spans.len();
        let (final_ka, final_kb) = spans[k - 1];
        let mut attempts: Vec<AttemptRecord> = Vec::with_capacity(k);
        for (idx, (&(sa, sb), &tr)) in spans.iter().zip(att_ranges.iter()).enumerate() {
            let is_last = idx + 1 == k;
            let row_equiv = comp_indices
                .iter()
                .map(|&ri| eligible_ask_rows[ri])
                .find(|r| r.a <= sb && r.b >= sa)
                .and_then(|r| r.equiv);
            let claims = if is_last {
                Vec::new()
            } else {
                extract_attempt_claims(d, sa, sb, final_ka, final_kb, row_equiv)
            };
            attempts.push(AttemptRecord {
                id: format!("a{}", idx + 1),
                word_ids: (sa..=sb).map(|i| d.words[i].word_id()).collect(),
                anchor_norms: (sa..=sb).map(|i| d.words[i].norm.clone()).collect(),
                start_flicks: tr.start().0,
                end_flicks: tr.end().0,
                preview: preview_excerpt(d, sa, sb),
                kind: AttemptKind::CompleteTake,
                disposition: if is_last {
                    AttemptDisposition::Keep
                } else {
                    AttemptDisposition::AskUser
                },
                superseded_by: (!is_last).then(|| format!("a{}", idx + 2)),
                claims,
                unrepresentable_micro: tr.duration().0 < frame_flicks,
            });
        }

        let total_dur: f64 = att_ranges
            .iter()
            .map(|tr| tr.duration().as_seconds_f64())
            .sum();
        let last_row = eligible_ask_rows[*comp_indices.last().unwrap()];
        let best_q = comp_indices
            .iter()
            .rev()
            .map(|&ri| eligible_ask_rows[ri].question.as_str())
            .find(|q| !q.is_empty())
            .unwrap_or("");
        let question = if best_q.is_empty() {
            if k == 2 {
                format!(
                    "Two takes cover {:.0}s here — which version do you want to keep?",
                    total_dur
                )
            } else {
                format!(
                    "{k} takes cover {:.0}s here — which version do you want to keep?",
                    total_dur
                )
            }
        } else {
            best_q.chars().take(160).collect()
        };

        let mut options = Vec::new();
        if k == 2 {
            let v1_dur = att_ranges[0].duration().as_seconds_f64();
            let opt1_label = if last_row.opt1.is_empty() {
                format!("Keep Version 2 · Cut {:.0}s earlier take", v1_dur)
            } else {
                last_row.opt1.chars().take(80).collect()
            };
            let opt2_label = if last_row.opt2.is_empty() {
                "Keep Version 1".into()
            } else {
                last_row.opt2.chars().take(80).collect()
            };
            options.push(PassageOption {
                id: "keep_v2".into(),
                label: opt1_label,
                keep_attempt_ids: vec!["a2".into()],
                discard_attempt_ids: vec!["a1".into()],
            });
            options.push(PassageOption {
                id: "keep_v1".into(),
                label: opt2_label,
                keep_attempt_ids: vec!["a1".into()],
                discard_attempt_ids: vec!["a2".into()],
            });
            options.push(PassageOption {
                id: "keep_both".into(),
                label: "Keep Both".into(),
                keep_attempt_ids: vec!["a1".into(), "a2".into()],
                discard_attempt_ids: Vec::new(),
            });
        } else {
            for idx in (0..k).rev() {
                let dur = att_ranges[idx].duration().as_seconds_f64();
                let label = if idx + 1 == k {
                    format!("Keep Take {} (final · {:.1}s)", idx + 1, dur)
                } else {
                    format!("Keep Take {} ({:.1}s)", idx + 1, dur)
                };
                let keep_id = format!("a{}", idx + 1);
                let discard_ids: Vec<String> = (0..k)
                    .filter(|&j| j != idx)
                    .map(|j| format!("a{}", j + 1))
                    .collect();
                options.push(PassageOption {
                    id: format!("keep_a{}", idx + 1),
                    label,
                    keep_attempt_ids: vec![keep_id],
                    discard_attempt_ids: discard_ids,
                });
            }
            options.push(PassageOption {
                id: "keep_both".into(),
                label: format!("Keep All {k} Takes"),
                keep_attempt_ids: (0..k).map(|j| format!("a{}", j + 1)).collect(),
                discard_attempt_ids: Vec::new(),
            });
        }

        passages.insert(
            pid.clone(),
            PassageRecord {
                id: pid,
                source_id: sid_str.clone(),
                transcript_sig: current_sig.clone(),
                attempts,
                options,
                question,
                reason: last_row.reason.clone(),
                choice: "pending".into(),
                user_decided: false,
                ownership_uncertain: false,
                generation: 0,
                owned_deltas: Vec::new(),
                owned_protection_ids: Vec::new(),
            },
        );
    }

    // =========================================================================
    // STEP 5: Collect Required Terminal Keepers & Apply Validated Auto-Cuts
    // =========================================================================
    let mut required_keepers: Vec<TimeRange> = Vec::new();
    for prot in &protections {
        if prot.source_id == sid_str
            && (prot.kind == ProtectionKind::DeliveryKeep || prot.allow_pause_filler_cleanup)
            && let Some(r) = prot.range()
        {
            required_keepers.push(r);
        }
    }
    // Preserve surviving `retained_context` ranges from earlier windows on this source.
    for existing in cuts.for_source(primary_source_id) {
        if existing.origin == CutOrigin::Ai
            && existing.removes_footage()
            && let Some(ref rc_ctx) = existing.retained_context
        {
            required_keepers.push(rc_ctx.range);
        }
    }

    let mut auto_cut_count = 0usize;
    for row in resolved.iter().filter(|r| !r.ask_user || !r.has_keeper) {
        let Ok(raw_discard) =
            TimeRange::new(d.words[row.a].range.start(), d.words[row.b].range.end())
        else {
            continue;
        };
        // Window-core ownership: skip duplicate overlap-zone discards already cut by prior window.
        if core_start_local > 0
            && doc_to_local
                .get(&row.a)
                .is_some_and(|&la| la < core_start_local)
            && cuts.for_source(primary_source_id).iter().any(|c| {
                c.origin == CutOrigin::Ai && c.removes_footage() && c.range.overlaps(raw_discard)
            })
        {
            continue;
        }
        let blocked_by_prot = protections.iter().any(|p| {
            p.source_id == sid_str
                && p.range().is_some_and(|pr| pr.overlaps(raw_discard))
                && ((p.kind == ProtectionKind::Performance && !p.allow_pause_filler_cleanup)
                    || matches!(
                        row.kind,
                        CutReason::Retake | CutReason::Repeated | CutReason::OffTopic
                    ))
        });
        let blocked_by_pending = pending_reserved_ranges
            .iter()
            .any(|pr| pr.overlaps(raw_discard));
        let blocked_by_keeper = required_keepers.iter().any(|kr| kr.overlaps(raw_discard));
        if blocked_by_prot || blocked_by_pending || blocked_by_keeper {
            continue;
        }

        let keeper_range = if row.has_keeper {
            TimeRange::new(d.words[row.ka].range.start(), d.words[row.kb].range.end()).ok()
        } else {
            None
        };
        if let Some(kr) = keeper_range {
            let keeper_already_cut_by_ai = cuts.for_source(primary_source_id).iter().any(|c| {
                c.origin == CutOrigin::Ai
                    && c.removes_footage()
                    && matches!(c.reason, CutReason::Retake | CutReason::OffTopic)
                    && c.range.overlaps(kr)
            });
            if keeper_already_cut_by_ai {
                continue;
            }
            // If a frozen or explicit user cut removes words inside the keeper, surface conflict
            // and hold this retake audible as a pending passage rather than silently cutting `row`
            // toward a muted keeper!
            let keeper_cut_by_manual_or_frozen =
                cuts.for_source(primary_source_id).iter().any(|c| {
                    (frozen.contains(&c.id) || c.is_protected())
                        && c.removes_footage()
                        && c.range.overlaps(kr)
                });
            if keeper_cut_by_manual_or_frozen {
                conflicts.push(ConflictNotice {
                    source_id: sid_str.clone(),
                    start_flicks: kr.start().0,
                    end_flicks: kr.end().0,
                    message: "Cited keeper overlaps a manual or frozen cut; earlier take kept audible for review.".into(),
                });
                pending_reserved_ranges.push(raw_discard);
                continue;
            }
        }

        // Sub-frame isolation (`Probe #11`): if `< 1` media frame, skip ONLY this micro-cut!
        let Some(snapped) = snap_discard_range(
            &source,
            &d.words,
            &refined_words,
            row.a,
            row.b,
            silences.get(&primary_source_id).map(Arc::as_ref),
            rules,
        ) else {
            continue;
        };

        if let Some(kr) = keeper_range {
            if snapped.overlaps(kr) {
                continue;
            }
            required_keepers.push(kr);
            conflicts.extend(subtract_range_from_auto_cuts(
                &mut cuts,
                primary_source_id,
                kr,
                frozen,
                false,
                frame_flicks,
            ));
        }

        let confidence = if row.ask_user || row.kind == CutReason::OffTopic {
            Confidence::Unsure
        } else {
            Confidence::Sure
        };
        if confidence == Confidence::Unsure {
            let mut c = Cut::new(
                primary_source_id,
                snapped,
                row.kind,
                CutOrigin::Ai,
                confidence,
            );
            let overlaps = cuts.find_by_range(primary_source_id, snapped);
            if overlaps
                .iter()
                .any(|e| frozen.contains(&e.id) || e.is_protected())
            {
                continue;
            }
            if overlaps.iter().any(|e| {
                e.reason == row.kind
                    && (e.range.end().min(snapped.end()).0 - e.range.start().max(snapped.start()).0)
                        as i128
                        * 2
                        <= i128::from(e.range.duration().0.min(snapped.duration().0))
            }) {
                continue;
            }
            c.prompt_version = Some(if provider == "agent" {
                "Agent".into()
            } else {
                format!("AI · {provider}")
            });
            c.note = Some(row.reason.clone());
            c.activate_default();
            let _ = cuts.add(c);
            continue;
        }

        let overlaps: Vec<Cut> = cuts
            .find_by_range(primary_source_id, snapped)
            .into_iter()
            .cloned()
            .collect();
        let mut target_ranges = vec![snapped];
        let mut remove_ids = Vec::new();
        let mut split_deltas = Vec::new();
        for old in overlaps {
            if frozen.contains(&old.id) || old.is_protected() {
                target_ranges = target_ranges
                    .into_iter()
                    .flat_map(|r| r.subtract(old.range))
                    .filter(|r| r.duration().0 >= frame_flicks)
                    .collect();
            } else if snapped.contains_range(old.range) {
                remove_ids.push(old.id);
            } else {
                let outside: Vec<TimeRange> = old
                    .range
                    .subtract(snapped)
                    .into_iter()
                    .filter(|r| r.duration().0 >= frame_flicks)
                    .collect();
                let mut it = outside.into_iter();
                split_deltas.push(CutDelta {
                    before: Some(old.clone()),
                    after: it.next().map(|r| old.split_auto(r, old.id)),
                });
                for extra in it {
                    split_deltas.push(CutDelta {
                        before: None,
                        after: Some(old.split_auto(extra, CutId::new())),
                    });
                }
            }
        }
        for rid in remove_ids {
            let _ = cuts.remove(rid);
        }
        if !split_deltas.is_empty() {
            let _ = cuts.restore_batch(&split_deltas);
        }
        for frag in target_ranges {
            let mut c = Cut::new(primary_source_id, frag, row.kind, CutOrigin::Ai, confidence);
            if let Some(kr) = keeper_range {
                c.retained_context = Some(RetainedContext {
                    source_id: primary_source_id,
                    range: kr,
                });
            }
            c.prompt_version = Some(if provider == "agent" {
                "Agent".into()
            } else {
                format!("AI · {provider}")
            });
            c.note = Some(row.reason.clone());
            c.activate_default();
            if cuts.add(c).is_ok() {
                auto_cut_count += 1;
            }
        }
    }

    // =========================================================================
    // STEP 6: Filler Verdicts (Guarded Against Pure Hesitations, Keepers & Demos)
    // =========================================================================
    for verdict in rows("fillerVerdicts") {
        let Some(id_str) = verdict["suggestionId"].as_str() else {
            return Err("Unknown filler suggestion.");
        };
        if !allowed_filler_ids.contains(id_str) {
            return Err("Unknown filler suggestion.");
        }
        let reason = strval(verdict, "reason");
        if reason.is_empty() {
            return Err("Invalid explanation.");
        }
        let Some(old) = cuts
            .all()
            .find(|c| c.id.as_uuid().to_string() == id_str)
            .cloned()
        else {
            continue;
        };
        if frozen.contains(&old.id)
            || old.is_protected()
            || !matches!(old.reason, CutReason::Filler | CutReason::PossibleFiller)
        {
            continue;
        }
        let in_perf_lock = protections.iter().any(|p| {
            p.source_id == sid_str
                && p.kind == ProtectionKind::Performance
                && !p.allow_pause_filler_cleanup
                && p.range().is_some_and(|pr| pr.overlaps(old.range))
        });
        if in_perf_lock {
            continue;
        }
        let overlapping_words: Vec<&Word> = d
            .words
            .iter()
            .filter(|w| w.source_id == old.source_id && w.range.overlaps(old.range))
            .collect();
        let covers_only_hesitation = !overlapping_words.is_empty()
            && overlapping_words
                .iter()
                .all(|w| is_pure_hesitation(&w.norm));
        if covers_only_hesitation && verdict["isFiller"] == false {
            continue;
        }
        // Never allow a filler verdict to remove a strict qualifier / negation inside a keeper!
        let hits_strict_keeper_word = verdict["isFiller"] == true
            && overlapping_words.iter().any(|w| {
                is_strict_qualifier(&w.norm)
                    && required_keepers
                        .iter()
                        .chain(pending_reserved_ranges.iter())
                        .any(|kr| kr.overlaps(w.range))
            });
        if hits_strict_keeper_word {
            continue;
        }
        let mut updated = old.clone();
        updated.note = Some(reason.chars().take(120).collect());
        updated.prompt_version = Some(format!("Rule + AI · {provider}"));
        if verdict["isFiller"] == true {
            updated.reason = CutReason::Filler;
            updated.confidence = Confidence::Sure;
            updated.status = CutStatus::Approved;
            updated.auto_approved = true;
        } else {
            updated.confidence = Confidence::Unsure;
            updated.status = CutStatus::Proposed;
            updated.auto_approved = false;
        }
        cuts.restore_batch(&[CutDelta {
            before: Some(old),
            after: Some(updated),
        }])
        .map_err(|_| "Filler suggestion changed.")?;
    }

    // =========================================================================
    // STEP 7: Source-Scoped Silence Coalescing Followed by FINAL Obligation Audit!
    // =========================================================================
    if let (Some(r), Some(sil)) = (rules, silences.get(&primary_source_id)) {
        coalesce::absorb_adjacent_silence_with_frozen(
            &source,
            &mut cuts,
            &d.words,
            Some(sil.as_ref()),
            r,
            frozen,
        );
    }

    enforce_final_obligations(
        &mut cuts,
        primary_source_id,
        &sid_str,
        &d.words,
        &refined_words,
        &protections,
        &required_keepers,
        &pending_reserved_ranges,
        frozen,
        frame_flicks,
    );

    // =========================================================================
    // STEP 8: Persist Canonical State & Aggregate Idempotent Summary Counts
    // =========================================================================
    let summary_text = strval(answer, "videoSummary");
    if let Ok(p_val) = serde_json::to_value(&protections) {
        conv["protections"] = p_val;
    }
    if let Ok(psg_val) = serde_json::to_value(&passages) {
        conv["passages"] = psg_val;
    }
    if !conflicts.is_empty()
        && let Some(carr) = conv["conflicts"].as_array_mut()
        && let Ok(new_c) = serde_json::to_value(&conflicts)
        && let Some(items) = new_c.as_array()
    {
        carr.extend(items.iter().cloned());
    }

    let total_ai_retakes = cuts
        .all()
        .filter(|c| {
            c.status == CutStatus::Approved
                && c.origin == CutOrigin::Ai
                && c.reason == CutReason::Retake
        })
        .count()
        .max(auto_cut_count);
    let total_pending = passages.values().filter(|p| p.choice == "pending").count();
    let total_demos = protections
        .iter()
        .filter(|p| p.kind == ProtectionKind::Performance)
        .count();
    let existing_summary = conv["summary"]["videoSummary"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    conv["summary"] = json!({
        "videoSummary": if summary_text.is_empty() { existing_summary } else { summary_text },
        "autoCutRetakes": total_ai_retakes,
        "protectedDemos": total_demos,
        "pendingQuestions": total_pending,
        "provider": provider
    });
    sync_questions_projection(&mut conv);

    d.cuts = cuts;
    d.conversation = conv;
    Ok(())
}

/// Enforce all `PerformanceLock`, `DeliveryKeep`, `retained_context` keepers, and `Pending`
/// passage obligations on `cuts` for `source` (used after `CutReview`, `WaveformReady`, and
/// `save_rules` coalescing so nothing can ever mutate past the obligation gate).
pub fn enforce_document_obligations_for_source(
    conv: &Value,
    source: &Source,
    words: &[Word],
    silence: Option<&SilenceMap>,
    cuts: &mut CutList,
    frozen: &HashSet<CutId>,
) {
    let sid_str = source.id.as_uuid().to_string();
    let protections: Vec<ProtectionRecord> = conv
        .get("protections")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let passages: BTreeMap<String, PassageRecord> = conv
        .get("passages")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let mut required_keepers: Vec<TimeRange> = protections
        .iter()
        .filter(|p| {
            p.source_id == sid_str
                && (p.kind == ProtectionKind::DeliveryKeep || p.allow_pause_filler_cleanup)
        })
        .filter_map(ProtectionRecord::range)
        .collect();
    for c in cuts.for_source(source.id) {
        if c.origin == CutOrigin::Ai
            && c.removes_footage()
            && let Some(ref rc) = c.retained_context
        {
            required_keepers.push(rc.range);
        }
    }
    let mut pending_reserved: Vec<TimeRange> = Vec::new();
    for p in passages.values() {
        if p.source_id == sid_str && p.choice == "pending" {
            for att in &p.attempts {
                if let Some(r) = att.range() {
                    pending_reserved.push(r);
                }
            }
        }
    }
    if protections.is_empty() && required_keepers.is_empty() && pending_reserved.is_empty() {
        return;
    }
    let refined_words = if let Some(map) = silence {
        speech_edges::refine(words, source.id, map)
    } else {
        words.to_vec()
    };
    enforce_final_obligations(
        cuts,
        source.id,
        &sid_str,
        words,
        &refined_words,
        &protections,
        &required_keepers,
        &pending_reserved,
        frozen,
        source.frame_rate.frame_duration().0,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn enforce_final_obligations(
    cuts: &mut CutList,
    source_id: SourceId,
    sid_str: &str,
    words: &[Word],
    refined_words: &[Word],
    protections: &[ProtectionRecord],
    required_keepers: &[TimeRange],
    pending_reserved: &[TimeRange],
    frozen: &HashSet<CutId>,
    frame_flicks: i64,
) {
    let refined_by_id: HashMap<String, _> =
        refined_words.iter().map(|w| (w.word_id(), w)).collect();
    for prot in protections {
        if prot.source_id != sid_str {
            continue;
        }
        if let Some(r) = prot.range() {
            let protect_all =
                prot.kind == ProtectionKind::Performance && !prot.allow_pause_filler_cleanup;
            let _ = subtract_range_from_auto_cuts(
                cuts,
                source_id,
                r,
                frozen,
                protect_all,
                frame_flicks,
            );
        }
    }
    for &kr in required_keepers.iter().chain(pending_reserved.iter()) {
        // 1. Block all automatic Retake / Repeated / OffTopic cuts across the keeper span,
        //    while allowing interior dead-air Pause cuts and pure-hesitation (`um`/`uh`) cuts.
        let _ = subtract_range_from_auto_cuts(cuts, source_id, kr, frozen, false, frame_flicks);
        // 2. Ensure NO coalesced Pause cut clips any voiced non-hesitation word inside the keeper,
        //    and NO Filler cut removes a strict qualifier / negation / non-filler claim word!
        for w in words
            .iter()
            .filter(|w| w.source_id == source_id && w.range.overlaps(kr))
        {
            if is_pure_hesitation(&w.norm) {
                continue;
            }
            let word_range = refined_by_id
                .get(&w.word_id())
                .map_or(w.range, |rw| rw.range);
            let protect_against_filler =
                is_strict_qualifier(&w.norm) || (!w.filler && !is_recognized_filler_token(&w.norm));
            let _ = subtract_range_with_filter(
                cuts,
                source_id,
                word_range,
                frozen,
                |reason| {
                    reason == CutReason::Pause
                        || (protect_against_filler
                            && matches!(reason, CutReason::Filler | CutReason::PossibleFiller))
                },
                frame_flicks,
            );
        }
    }
    // Remove ONLY wordless silent margin stubs of local-rule `Retake` cuts left right next to a
    // pending passage after subtraction — preserving any earlier/later speech outside the passage (`P1-5`).
    if !pending_reserved.is_empty() {
        let margin_pad = FLICKS_PER_SECOND * 35 / 100;
        let orphan_rule_stubs: Vec<CutDelta> = cuts
            .for_source(source_id)
            .iter()
            .filter(|c| {
                c.origin == CutOrigin::Rule
                    && c.reason == CutReason::Retake
                    && !frozen.contains(&c.id)
                    && !c.is_protected()
                    && pending_reserved.iter().any(|pr| {
                        let near = TimeRange::new(
                            Time((pr.start().0 - margin_pad).max(0)),
                            Time(pr.end().0 + margin_pad),
                        )
                        .ok();
                        near.is_some_and(|nr| c.range.overlaps(nr))
                    })
                    && !words
                        .iter()
                        .any(|w| w.source_id == source_id && w.range.overlaps(c.range))
            })
            .map(|c| CutDelta {
                before: Some(c.clone()),
                after: None,
            })
            .collect();
        if !orphan_rule_stubs.is_empty() {
            let _ = cuts.restore_batch(&orphan_rule_stubs);
        }
    }
}

// =============================================================================
// STAGE 2: Revision-Checked Passage Choices, Splice Preview & Prompt Agent
// =============================================================================

fn normalize_preview_tokens(preview: &str) -> Vec<String> {
    preview
        .split_whitespace()
        .map(|tok| {
            tok.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// Validate or unambiguously reattach every attempt of `p` against `d.words`.
/// Never falls back to raw timestamp overlap over unrelated replacement speech (`P1-7b`).
fn reattach_passage_attempts(
    d: &Document,
    source_id: SourceId,
    p: &mut PassageRecord,
    word_id_to_idx: &HashMap<String, usize>,
    current_sig: &str,
) -> Result<HashMap<String, (Vec<usize>, TimeRange)>, &'static str> {
    if p.attempts.is_empty() {
        return Err("Passage has no attempts.");
    }

    // Fast path: unchanged transcript signature (or migrated legacy card with empty sig) AND
    // 100% exact word-ID resolution on `source_id`.
    let sig_compatible = p.transcript_sig == current_sig || p.transcript_sig.is_empty();
    let mut exact_map: HashMap<String, (Vec<usize>, TimeRange)> = HashMap::new();
    let mut all_exact = sig_compatible;
    if all_exact {
        for att in &p.attempts {
            if att.word_ids.is_empty() {
                all_exact = false;
                break;
            }
            let mut indices = Vec::with_capacity(att.word_ids.len());
            for wid in &att.word_ids {
                let Some(&idx) = word_id_to_idx.get(wid) else {
                    all_exact = false;
                    break;
                };
                if d.words[idx].source_id != source_id {
                    all_exact = false;
                    break;
                }
                indices.push(idx);
            }
            if !all_exact || !indices.windows(2).all(|w| w[0] < w[1]) {
                all_exact = false;
                break;
            }
            if !att.anchor_norms.is_empty() {
                let cur_norms: Vec<&str> =
                    indices.iter().map(|&i| d.words[i].norm.as_str()).collect();
                let exp_norms: Vec<&str> = att.anchor_norms.iter().map(String::as_str).collect();
                if cur_norms != exp_norms {
                    all_exact = false;
                    break;
                }
            }
            let tr = TimeRange::new(
                d.words[indices[0]]
                    .range
                    .start()
                    .min(Time(att.start_flicks)),
                d.words[*indices.last().unwrap()]
                    .range
                    .end()
                    .max(Time(att.end_flicks)),
            )
            .or_else(|_| {
                TimeRange::new(
                    d.words[indices[0]].range.start(),
                    d.words[*indices.last().unwrap()].range.end(),
                )
            })
            .map_err(|_| "Invalid attempt range.")?;
            exact_map.insert(att.id.clone(), (indices, tr));
        }
    }
    if all_exact {
        p.transcript_sig = current_sig.to_owned();
        return Ok(exact_map);
    }

    // Transcript changed (`p.transcript_sig != current_sig` or word IDs changed):
    // Require a unique, unambiguous normalized token sequence match within ±3.0s for EVERY attempt!
    let src_indices: Vec<usize> = d
        .words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.source_id == source_id)
        .map(|(i, _)| i)
        .collect();
    if src_indices.is_empty() {
        return Err(
            "Transcript changed in this passage; re-run retake review for an updated choice.",
        );
    }

    let tolerance = 3 * FLICKS_PER_SECOND;
    let mut reattached: Vec<(String, Vec<usize>, TimeRange)> = Vec::with_capacity(p.attempts.len());

    for att in &p.attempts {
        let expected_norms: Vec<String> = if !att.anchor_norms.is_empty() {
            att.anchor_norms.clone()
        } else if !att.preview.is_empty() && !att.preview.ends_with('…') {
            normalize_preview_tokens(&att.preview)
        } else {
            return Err(
                "Transcript changed in this passage; re-run retake review for an updated choice.",
            );
        };
        let m = expected_norms.len();
        if m == 0 || m > src_indices.len() {
            return Err(
                "Transcript changed in this passage; re-run retake review for an updated choice.",
            );
        }

        let win_lo = att.start_flicks - tolerance;
        let win_hi = att.end_flicks + tolerance;
        let mut matches: Vec<Vec<usize>> = Vec::new();
        for start_pos in 0..=(src_indices.len() - m) {
            let slice = &src_indices[start_pos..start_pos + m];
            let first_w = &d.words[slice[0]];
            let last_w = &d.words[slice[m - 1]];
            if last_w.range.end().0 < win_lo || first_w.range.start().0 > win_hi {
                continue;
            }
            if slice
                .iter()
                .zip(expected_norms.iter())
                .all(|(&wi, exp)| d.words[wi].norm == *exp)
            {
                matches.push(slice.to_vec());
            }
        }
        if matches.len() != 1 {
            return Err(
                "Transcript changed in this passage; re-run retake review for an updated choice.",
            );
        }
        let matched_indices = matches.pop().unwrap();
        let tr = TimeRange::new(
            d.words[matched_indices[0]].range.start(),
            d.words[*matched_indices.last().unwrap()].range.end(),
        )
        .map_err(|_| "Invalid reattached attempt range.")?;
        reattached.push((att.id.clone(), matched_indices, tr));
    }

    // Ensure reattached attempts stay strictly ordered and disjoint in transcript order.
    for pair in reattached.windows(2) {
        if pair[0].1.last().unwrap() >= pair[1].1.first().unwrap() || pair[0].2.overlaps(pair[1].2)
        {
            return Err(
                "Transcript changed in this passage; re-run retake review for an updated choice.",
            );
        }
    }

    let mut out_map = HashMap::with_capacity(reattached.len());
    for (att, (aid, idxs, tr)) in p.attempts.iter_mut().zip(reattached) {
        att.word_ids = idxs.iter().map(|&i| d.words[i].word_id()).collect();
        att.anchor_norms = idxs.iter().map(|&i| d.words[i].norm.clone()).collect();
        att.start_flicks = tr.start().0;
        att.end_flicks = tr.end().0;
        out_map.insert(aid, (idxs, tr));
    }
    p.transcript_sig = current_sig.to_owned();
    Ok(out_map)
}

pub fn resolve_passage_choice(
    d: &mut Document,
    passage_id: &str,
    option_id: &str,
    silences: &BTreeMap<SourceId, Arc<SilenceMap>>,
    rules: Option<&Rules>,
) -> Result<(), &'static str> {
    ensure_conversation_schema(d);
    let mut passages: BTreeMap<String, PassageRecord> = d
        .conversation
        .get("passages")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let Some(mut p) = passages.get(passage_id).cloned() else {
        return Err("Unknown retake question.");
    };
    let source = d
        .project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == p.source_id)
        .cloned()
        .ok_or("Source unavailable.")?;
    let source_id = source.id;
    let sid_str = p.source_id.clone();
    let frame_flicks = source.frame_rate.frame_duration().0;

    let canonical_opt = if option_id == "restore_all" {
        "keep_both"
    } else {
        option_id.trim()
    };

    // Idempotent repeat click on the already-committed option.
    if p.user_decided && p.choice == canonical_opt {
        return Ok(());
    }

    let mut cuts = d.cuts.clone();
    let mut protections: Vec<ProtectionRecord> = d
        .conversation
        .get("protections")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let mut conflicts: Vec<ConflictNotice> = Vec::new();
    let empty_frozen = HashSet::new();

    // Step 1: If switching away from an earlier user choice, verify all owned after-images
    // (identity, generation, range, status, lock) before retracting (`Handoff §2.1 #5`).
    if p.user_decided {
        if p.ownership_uncertain || (p.owned_deltas.is_empty() && p.owned_protection_ids.is_empty())
        {
            if let Some(carr) = d.conversation["conflicts"].as_array_mut() {
                let sf = p.attempts.first().map_or(0, |a| a.start_flicks);
                let ef = p.attempts.last().map_or(0, |a| a.end_flicks);
                carr.push(json!(ConflictNotice {
                    source_id: sid_str,
                    start_flicks: sf,
                    end_flicks: ef,
                    message: "Prior decision has uncertain cut ownership from an earlier project format; use Undo or adjust cuts manually before switching versions.".into(),
                }));
            }
            return Err(
                "Prior decision has uncertain cut ownership from an earlier project format; use Undo or adjust cuts manually.",
            );
        }
        for delta in &p.owned_deltas {
            match (&delta.before, &delta.after) {
                (_, Some(exp_after)) => {
                    let Some(actual) = cuts.get(exp_after.id) else {
                        if let Some(carr) = d.conversation["conflicts"].as_array_mut() {
                            carr.push(json!(ConflictNotice {
                                source_id: sid_str,
                                start_flicks: exp_after.range.start().0,
                                end_flicks: exp_after.range.end().0,
                                message: "Owned passage cut was manually removed or split; reconcile manual edits before switching choices.".into(),
                            }));
                        }
                        return Err(
                            "A manual edit modified this passage's cuts. Undo the manual edit before switching versions.",
                        );
                    };
                    if actual != exp_after {
                        if let Some(carr) = d.conversation["conflicts"].as_array_mut() {
                            carr.push(json!(ConflictNotice {
                                source_id: sid_str,
                                start_flicks: actual.range.start().0,
                                end_flicks: actual.range.end().0,
                                message: "Owned passage cut was manually resized, split, or locked; reconcile manual edits before switching choices.".into(),
                            }));
                        }
                        return Err(
                            "A manual edit modified or locked this passage's cuts. Undo or unlock it before switching versions.",
                        );
                    }
                }
                (Some(exp_before), None) => {
                    let blocked = cuts
                        .for_source(source_id)
                        .iter()
                        .any(|c| c.is_protected() && c.range.overlaps(exp_before.range));
                    if blocked {
                        return Err(
                            "A manual or locked cut now occupies this passage. Unlock or remove it before switching versions.",
                        );
                    }
                }
                (None, None) => {}
            }
        }
        let rev_deltas: Vec<CutDelta> = p
            .owned_deltas
            .iter()
            .rev()
            .map(|pd| CutDelta {
                before: pd.after.clone(),
                after: pd.before.clone(),
            })
            .collect();
        if !rev_deltas.is_empty() {
            cuts.restore_batch(&rev_deltas)
                .map_err(|_| "Could not retract prior passage choice.")?;
        }
        let owned_prot_set: HashSet<&str> =
            p.owned_protection_ids.iter().map(String::as_str).collect();
        protections.retain(|pr| !owned_prot_set.contains(pr.id.as_str()));
    }

    let baseline_cuts = cuts.clone();

    // Step 2: Resolve keep vs discard attempt sets for `canonical_opt`.
    let (keep_ids, discard_ids): (Vec<String>, Vec<String>) = if canonical_opt == "keep_both" {
        (
            p.attempts.iter().map(|a| a.id.clone()).collect(),
            Vec::new(),
        )
    } else if let Some(opt) = p.options.iter().find(|o| o.id == canonical_opt) {
        (
            opt.keep_attempt_ids.clone(),
            opt.discard_attempt_ids.clone(),
        )
    } else {
        return Err("Unknown option for this passage.");
    };

    let word_id_to_idx: HashMap<String, usize> = d
        .words
        .iter()
        .enumerate()
        .map(|(i, w)| (w.word_id(), i))
        .collect();
    let refined_words = if let Some(map) = silences.get(&source_id) {
        speech_edges::refine(&d.words, source_id, map)
    } else {
        d.words.clone()
    };
    let refined_by_id: HashMap<String, &Word> =
        refined_words.iter().map(|w| (w.word_id(), w)).collect();

    // Step 3: Verify transcript anchors & ensure no locked/manual cut removes required keeper words (`Handoff §2.1 #2 & #3`, `P1-7b`).
    let mut kept_ranges_list: Vec<TimeRange> = Vec::new();
    let mut required_keep_words: Vec<(usize, TimeRange, bool)> = Vec::new();
    let mut new_owned_prot_ids: Vec<String> = Vec::new();
    let current_sig = transcript_signature(d, source_id);
    let resolved_attempts =
        match reattach_passage_attempts(d, source_id, &mut p, &word_id_to_idx, &current_sig) {
            Ok(map) => map,
            Err(err_msg) => {
                if let Some(carr) = d.conversation["conflicts"].as_array_mut() {
                    let sf = p.attempts.first().map_or(0, |a| a.start_flicks);
                    let ef = p.attempts.last().map_or(0, |a| a.end_flicks);
                    carr.push(json!(ConflictNotice {
                        source_id: sid_str,
                        start_flicks: sf,
                        end_flicks: ef,
                        message: err_msg.into(),
                    }));
                }
                return Err(err_msg);
            }
        };

    for kid in &keep_ids {
        let Some((att_word_indices, att_range)) = resolved_attempts.get(kid).cloned() else {
            return Err("Unknown kept attempt.");
        };
        for &wi in &att_word_indices {
            let w = &d.words[wi];
            if !is_pure_hesitation(&w.norm) {
                let word_range = refined_by_id
                    .get(&w.word_id())
                    .map_or(w.range, |rw| rw.range);
                let protect_against_filler = is_strict_qualifier(&w.norm)
                    || (!w.filler && !is_recognized_filler_token(&w.norm));
                let hit_manual_or_locked = cuts.for_source(source_id).iter().any(|c| {
                    if !c.removes_footage() || !c.range.overlaps(word_range) {
                        return false;
                    }
                    if !protect_against_filler
                        && matches!(c.reason, CutReason::Filler | CutReason::PossibleFiller)
                        && !c.locked
                        && c.origin != CutOrigin::User
                    {
                        return false;
                    }
                    if c.reason == CutReason::Pause
                        && !c.locked
                        && !c.user_edited
                        && c.origin != CutOrigin::User
                    {
                        return false;
                    }
                    c.is_protected()
                });
                if hit_manual_or_locked {
                    if let Some(carr) = d.conversation["conflicts"].as_array_mut() {
                        carr.push(json!(ConflictNotice {
                            source_id: sid_str,
                            start_flicks: word_range.start().0,
                            end_flicks: word_range.end().0,
                            message:
                                "A manual or locked cut overlaps the chosen take and was preserved."
                                    .into(),
                        }));
                    }
                    return Err(
                        "A manual or locked cut overlaps a required word in the chosen take. Unlock or restore it first.",
                    );
                }
                required_keep_words.push((wi, word_range, protect_against_filler));
            }
        }
        kept_ranges_list.push(att_range);
        conflicts.extend(subtract_range_from_auto_cuts(
            &mut cuts,
            source_id,
            att_range,
            &empty_frozen,
            false,
            frame_flicks,
        ));
        let prot_id = format!("keep-{}-{}", p.id, kid);
        protections.push(ProtectionRecord {
            id: prot_id.clone(),
            source_id: sid_str.clone(),
            transcript_sig: current_sig.clone(),
            start_flicks: att_range.start().0,
            end_flicks: att_range.end().0,
            kind: ProtectionKind::DeliveryKeep,
            passage_id: Some(p.id.clone()),
            user_explicit: true,
            allow_pause_filler_cleanup: true,
            reason: format!("Confirmed passage choice ({canonical_opt})"),
        });
        new_owned_prot_ids.push(prot_id);
    }

    // Step 4: Cut each representable discarded attempt; leave `<1`-frame micro-fragments audible
    // with explicit documentation (`Probe #11`, `Handoff §2.1 #2 & #6`).
    let next_gen = p.generation + 1;
    let first_kept_range = kept_ranges_list.first().copied();
    let mut skipped_micro = false;
    let mut representable_discard_obligations: Vec<(TimeRange, Vec<usize>)> = Vec::new();

    for did in &discard_ids {
        let Some(att_idx) = p.attempts.iter().position(|a| &a.id == did) else {
            return Err("Unknown discarded attempt.");
        };
        let Some((att_words, _att_range)) = resolved_attempts.get(did).cloned() else {
            return Err("Invalid attempt range.");
        };
        let (Some(&da), Some(&db)) = (att_words.first(), att_words.last()) else {
            return Err("Invalid attempt range.");
        };
        let snapped_opt = snap_discard_range(
            &source,
            &d.words,
            &refined_words,
            da,
            db,
            silences.get(&source_id).map(Arc::as_ref),
            rules,
        );

        let Some(snapped) = snapped_opt else {
            p.attempts[att_idx].unrepresentable_micro = true;
            skipped_micro = true;
            continue;
        };
        p.attempts[att_idx].unrepresentable_micro = false;

        if kept_ranges_list.iter().any(|kr| kr.overlaps(snapped)) {
            return Err("Discarded attempt overlaps chosen keeper.");
        }
        let overlaps: Vec<Cut> = cuts
            .find_by_range(source_id, snapped)
            .into_iter()
            .cloned()
            .collect();
        if overlaps.iter().any(|c| c.locked) {
            return Err("Cannot cut a locked segment inside the rejected take.");
        }
        let mut target_ranges = vec![snapped];
        let mut remove_ids = Vec::new();
        let mut split_deltas = Vec::new();
        for old in overlaps {
            if old.is_protected() {
                target_ranges = target_ranges
                    .into_iter()
                    .flat_map(|r| r.subtract(old.range))
                    .filter(|r| r.duration().0 >= frame_flicks)
                    .collect();
            } else if snapped.contains_range(old.range) {
                remove_ids.push(old.id);
            } else {
                let outside: Vec<TimeRange> = old
                    .range
                    .subtract(snapped)
                    .into_iter()
                    .filter(|r| r.duration().0 >= frame_flicks)
                    .collect();
                let mut it = outside.into_iter();
                split_deltas.push(CutDelta {
                    before: Some(old.clone()),
                    after: it.next().map(|r| old.split_auto(r, old.id)),
                });
                for extra in it {
                    split_deltas.push(CutDelta {
                        before: None,
                        after: Some(old.split_auto(extra, CutId::new())),
                    });
                }
            }
        }
        for rid in remove_ids {
            let _ = cuts.remove(rid);
        }
        if !split_deltas.is_empty() {
            let _ = cuts.restore_batch(&split_deltas);
        }
        for frag in target_ranges {
            let mut c = Cut::new(
                source_id,
                frag,
                CutReason::Retake,
                CutOrigin::Ai,
                Confidence::Sure,
            );
            c.retained_context = first_kept_range.map(|kr| RetainedContext {
                source_id,
                range: kr,
            });
            c.prompt_version = Some(format!("passage:{}:{next_gen}", p.id));
            c.note = Some(format!("Passage choice: {canonical_opt}"));
            c.activate_default();
            cuts.add(c)
                .map_err(|_| "Could not apply retake cut for rejected take.")?;
        }
        representable_discard_obligations.push((snapped, att_words));
    }

    // Step 5: Scoped silence coalescing + FINAL post-coalescing obligation audit!
    if let (Some(r), Some(sil)) = (rules, silences.get(&source_id)) {
        coalesce::absorb_adjacent_silence(&source, &mut cuts, &d.words, Some(sil.as_ref()), r);
    }

    let mut pending_reserved: Vec<TimeRange> = Vec::new();
    for (other_id, other_p) in &passages {
        if other_id != passage_id && other_p.source_id == sid_str && other_p.choice == "pending" {
            for att in &other_p.attempts {
                if let Some(r) = att.range() {
                    pending_reserved.push(r);
                }
            }
        }
    }
    enforce_final_obligations(
        &mut cuts,
        source_id,
        &sid_str,
        &d.words,
        &refined_words,
        &protections,
        &kept_ranges_list,
        &pending_reserved,
        &empty_frozen,
        frame_flicks,
    );

    // Step 6: Exact post-condition verification (`Handoff §2.1 #2`, `P1-6`)!
    // Check refined voiced bounds (`word_range`) and allow non-qualifier filler cuts (`like`, `so`,
    // `basically`) so multi-sentence takes with interior pauses/fillers resolve cleanly.
    for (_wi, word_range, protect_against_filler) in required_keep_words {
        let min_ov = frame_flicks.min(word_range.duration().0).max(1);
        let cut_overlaps_keeper_word = cuts.for_source(source_id).iter().any(|c| {
            if !c.removes_footage() || !c.range.overlaps(word_range) {
                return false;
            }
            if !protect_against_filler
                && matches!(c.reason, CutReason::Filler | CutReason::PossibleFiller)
            {
                return false;
            }
            let ov_start = c.range.start().0.max(word_range.start().0);
            let ov_end = c.range.end().0.min(word_range.end().0);
            if c.reason == CutReason::Pause {
                ov_end - ov_start >= min_ov
            } else {
                ov_end > ov_start
            }
        });
        if cut_overlaps_keeper_word {
            return Err("Chosen take could not preserve all required words.");
        }
    }
    let final_active_ranges: Vec<TimeRange> = cuts
        .for_source(source_id)
        .iter()
        .filter(|c| c.removes_footage())
        .map(|c| c.range)
        .collect();
    for (disc_r, disc_word_indices) in representable_discard_obligations {
        let mut uncovered_span = vec![disc_r];
        for &ar in &final_active_ranges {
            uncovered_span = uncovered_span
                .into_iter()
                .flat_map(|r| r.subtract(ar))
                .collect();
        }
        let has_uncovered_span = uncovered_span
            .iter()
            .any(|r| r.duration().0 >= frame_flicks);
        let blocked_by_undone_on_word = cuts.for_source(source_id).iter().any(|c| {
            c.status == CutStatus::Undone
                && disc_word_indices
                    .iter()
                    .any(|&wi| c.range.overlaps(d.words[wi].range))
        });
        if has_uncovered_span || blocked_by_undone_on_word {
            if let Some(carr) = d.conversation["conflicts"].as_array_mut() {
                carr.push(json!(ConflictNotice {
                    source_id: sid_str,
                    start_flicks: disc_r.start().0,
                    end_flicks: disc_r.end().0,
                    message: "An earlier restored or protected cut prevented removing part of the rejected take.".into(),
                }));
            }
            return Err(
                "Rejected take overlaps a restored or protected segment and could not be removed completely.",
            );
        }
    }

    let tx_diff = crate::history::Transaction::between("Passage choice", &baseline_cuts, &cuts)
        .map_err(|_| "Invalid cut delta for passage choice.")?;
    p.owned_deltas = tx_diff
        .changes()
        .iter()
        .map(|cd| PersistedCutDelta {
            before: cd.before.clone(),
            after: cd.after.clone(),
        })
        .collect();
    p.owned_protection_ids = new_owned_prot_ids;
    p.choice = canonical_opt.to_owned();
    p.user_decided = true;
    p.ownership_uncertain = false;
    p.generation = next_gen;
    if skipped_micro && !p.reason.contains("left audible") {
        p.reason = format!(
            "{} (Note: a <1-frame micro-fragment was left audible to avoid clipping adjacent speech.)",
            p.reason.trim_end_matches('.')
        );
    }
    passages.insert(p.id.clone(), p);

    let mut conv = d.conversation.clone();
    if let Ok(pv) = serde_json::to_value(&protections) {
        conv["protections"] = pv;
    }
    if let Ok(psgv) = serde_json::to_value(&passages) {
        conv["passages"] = psgv;
    }
    if !conflicts.is_empty()
        && let Some(carr) = conv["conflicts"].as_array_mut()
        && let Ok(cv) = serde_json::to_value(&conflicts)
        && let Some(items) = cv.as_array()
    {
        carr.extend(items.iter().cloned());
    }
    let pending_cnt = passages
        .values()
        .filter(|pr| pr.choice == "pending")
        .count();
    if conv.get("summary").and_then(Value::as_object).is_some() {
        conv["summary"]["pendingQuestions"] = json!(pending_cnt);
    }
    sync_questions_projection(&mut conv);

    d.cuts = cuts;
    d.conversation = conv;
    Ok(())
}

/// Compute exact bounded `±0.5s` splice preview `kept_ranges` for `(passage_id, option_id)`
/// using the identical `resolve_passage_choice` + `kept_ranges` path as commit.
pub fn passage_preview_ranges(
    d: &Document,
    passage_id: &str,
    option_id: &str,
    silences: &BTreeMap<SourceId, Arc<SilenceMap>>,
    rules: Option<&Rules>,
) -> Result<(Vec<crate::api::dto::KeptRecord>, bool), &'static str> {
    let mut working = d.clone();
    ensure_conversation_schema(&mut working);
    let passages: BTreeMap<String, PassageRecord> = working
        .conversation
        .get("passages")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let p = passages.get(passage_id).ok_or("Unknown retake question.")?;
    let source = working
        .project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == p.source_id)
        .cloned()
        .ok_or("Source unavailable.")?;
    let min_start = p
        .attempts
        .iter()
        .map(|a| a.start_flicks)
        .min()
        .ok_or("Passage has no attempts.")?;
    let max_end = p
        .attempts
        .iter()
        .map(|a| a.end_flicks)
        .max()
        .ok_or("Passage has no attempts.")?;
    let pad = FLICKS_PER_SECOND / 2;
    let bound_start = (min_start - pad).max(0);
    let bound_end = (max_end + pad).min(source.duration.0);

    resolve_passage_choice(&mut working, passage_id, option_id, silences, rules)?;

    let updated_passages: BTreeMap<String, PassageRecord> = working
        .conversation
        .get("passages")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let has_micro = updated_passages
        .get(passage_id)
        .is_some_and(|up| up.attempts.iter().any(|a| a.unrepresentable_micro));

    let kept = crate::cutlist::kept::kept_ranges(working.project.sources(), &working.cuts)
        .map_err(|_| "Invalid cut projection.")?
        .into_iter()
        .filter(|r| r.source_id == source.id)
        .filter_map(|r| {
            let lo = bound_start.max(r.range.start().0);
            let hi = bound_end.min(r.range.end().0);
            (hi > lo).then(|| crate::api::dto::KeptRecord {
                source_id: source.id.as_uuid().to_string(),
                start_flicks: lo,
                end_flicks: hi,
                instance_id: None,
            })
        })
        .collect();
    Ok((kept, has_micro))
}

/// Apply a `Job::AgentPrompt` response atomically across all operations (`cut`, `restore`,
/// `protect`, `allow_demo_cleanup`) and explicit `resolutions` (`[{passageId, optionId}]`).
/// Preserves `>= 1`-frame (`49ms`) outside neighbors on sub-range edits and rolls back ALL
/// operations if any operation hits a locked cut or unrepresentable neighbor split.
pub fn apply_agent_prompt_planned(
    d: &mut Document,
    lookup: &impl Fn(&str) -> Result<usize, &'static str>,
    answer: &Value,
    prompt_text: &str,
    silences: &BTreeMap<SourceId, Arc<SilenceMap>>,
    rules: Option<&Rules>,
) -> Result<(), &'static str> {
    let full_span = if d.words.is_empty() {
        Vec::new()
    } else {
        vec![(0usize, d.words.len() - 1)]
    };
    let meta = json!({"userPrompt": prompt_text});
    apply_agent_prompt_scoped(d, &meta, &full_span, lookup, answer, silences, rules)
}

pub fn apply_agent_prompt_scoped(
    d: &mut Document,
    window_data: &Value,
    contiguous_doc_spans: &[(usize, usize)],
    lookup: &impl Fn(&str) -> Result<usize, &'static str>,
    answer: &Value,
    silences: &BTreeMap<SourceId, Arc<SilenceMap>>,
    rules: Option<&Rules>,
) -> Result<(), &'static str> {
    if let Some(expected_pid) = window_data["originProjectId"].as_str()
        && expected_pid != d.project.id.as_uuid().to_string()
    {
        return Err("Project changed since chat prompt was prepared.");
    }

    let mut working = d.clone();
    ensure_conversation_schema(&mut working);

    let prompt_text = window_data["userPrompt"].as_str().unwrap_or_default();
    let strval = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().trim().to_owned();

    // Check passage generation / choice freshness BEFORE applying ANY operation (`P1-7a`).
    if let Some(origin_psgs) = window_data["originPassageGenerations"].as_object() {
        let cur_psgs = working.conversation["passages"].as_object();
        if let Some(res_arr) = answer.get("resolutions").and_then(Value::as_array) {
            for res_item in res_arr {
                let pid = strval(res_item, "passageId");
                if !pid.is_empty() {
                    let Some(orig) = origin_psgs.get(&pid) else {
                        return Err("Stale chat reply: unknown originating passage.");
                    };
                    let Some(cur) = cur_psgs.and_then(|m| m.get(&pid)) else {
                        return Err(
                            "Stale chat reply: a newer review decision was already applied.",
                        );
                    };
                    if cur["generation"] != orig["generation"]
                        || cur["choice"] != orig["choice"]
                        || cur["userDecided"] != orig["userDecided"]
                    {
                        return Err(
                            "Stale chat reply: a newer review decision was already applied.",
                        );
                    }
                }
            }
        }
    }

    let ops = answer["operations"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut applied_notes: Vec<String> = Vec::new();
    let mut edit_items: Vec<Value> = Vec::new();
    let mut saved_seconds: f64 = 0.0;

    for op in ops {
        let action = strval(op, "action");
        let a = lookup(&strval(op, "from"))?;
        let b = lookup(&strval(op, "to"))?;
        if a > b || working.words[a].source_id != working.words[b].source_id {
            return Err("Invalid prompt edit word range.");
        }
        // Every requested interval MUST lie completely inside a single contiguous retrieved
        // region (`P1-2b`) — never bridging across an ellipsis (`…`) over unseen words!
        if !contiguous_doc_spans.is_empty()
            && !contiguous_doc_spans
                .iter()
                .any(|&(lo, hi)| a >= lo && b <= hi)
        {
            return Err(
                "Requested edit spans omitted transcript between retrieved regions; emit separate operations within visible regions.",
            );
        }
        let source_id = working.words[a].source_id;
        let sid_str = source_id.as_uuid().to_string();
        let source = working
            .project
            .sources()
            .iter()
            .find(|s| s.id == source_id)
            .cloned()
            .ok_or("Source unavailable.")?;
        let frame_flicks = source.frame_rate.frame_duration().0;
        let reason_note = {
            let r = strval(op, "reason");
            if r.is_empty() {
                "Prompt Agent edit".to_owned()
            } else {
                r.chars().take(120).collect()
            }
        };

        match action.as_str() {
            "cut" => {
                let mut target_range =
                    TimeRange::new(working.words[a].range.start(), working.words[b].range.end())
                        .map_err(|_| "Invalid cut range.")?;
                if target_range.duration().0 < frame_flicks {
                    return Err(
                        "Requested speech is shorter than one video frame and cannot be cut without clipping adjacent words.",
                    );
                }
                let overlapping: Vec<Cut> = working
                    .cuts
                    .for_source(source_id)
                    .iter()
                    .filter(|c| c.range.overlaps(target_range))
                    .cloned()
                    .collect();
                if overlapping.iter().any(|c| c.locked) {
                    return Err("Requested cut overlaps a locked cut. Unlock it first.");
                }
                let mut deltas = Vec::new();
                for old in overlapping {
                    let rem_raw = old.range.subtract(target_range);
                    let mut valid_rem = Vec::new();
                    for piece in rem_raw {
                        if piece.duration().0 >= frame_flicks {
                            valid_rem.push(piece);
                        } else if piece.duration().0 > 0
                            && old.removes_footage()
                            && let Ok(expanded) = TimeRange::new(
                                target_range.start().min(piece.start()),
                                target_range.end().max(piece.end()),
                            )
                        {
                            target_range = expanded;
                        }
                    }
                    let mut it = valid_rem.into_iter();
                    deltas.push(CutDelta {
                        before: Some(old.clone()),
                        after: it.next().map(|r| old.fragment(r, old.id)),
                    });
                    for extra in it {
                        deltas.push(CutDelta {
                            before: None,
                            after: Some(old.fragment(extra, CutId::new())),
                        });
                    }
                }
                let mut new_cut = Cut::new(
                    source_id,
                    target_range,
                    CutReason::Retake,
                    CutOrigin::User,
                    Confidence::Sure,
                );
                new_cut.status = CutStatus::Approved;
                new_cut.user_edited = true;
                new_cut.prompt_version = Some("Agent".into());
                new_cut.note = Some(reason_note.clone());
                deltas.push(CutDelta {
                    before: None,
                    after: Some(new_cut),
                });
                working
                    .cuts
                    .restore_batch(&deltas)
                    .map_err(|_| "Could not apply requested cut.")?;
                saved_seconds += target_range.duration().as_seconds_f64();
                edit_items.push(json!({
                    "action": "cut",
                    "sourceId": sid_str,
                    "startSec": target_range.start().as_seconds_f64(),
                    "endSec": target_range.end().as_seconds_f64(),
                    "reason": reason_note
                }));
                applied_notes.push(format!("Cut {} words", b - a + 1));
            }
            "restore" => {
                let word_core =
                    TimeRange::new(working.words[a].range.start(), working.words[b].range.end())
                        .map_err(|_| "Invalid restore range.")?;
                // Also widen `restore_range` slightly ONLY within inter-word silence when needed?
                // No: exact interval subtraction `[words[a].start .. words[b].end]` keeps adjacent
                // words' cuts (including 49ms neighbors!) intact (`Handoff §2.1 #5`).
                let overlapping: Vec<Cut> = working
                    .cuts
                    .for_source(source_id)
                    .iter()
                    .filter(|c| c.removes_footage() && c.range.overlaps(word_core))
                    .cloned()
                    .collect();
                if overlapping.iter().any(|c| c.locked) {
                    return Err("Cannot restore inside a locked cut. Unlock it first.");
                }
                let mut deltas = Vec::new();
                for old in overlapping {
                    let raw_pieces = old.range.subtract(word_core);
                    let mut adjusted_pieces: Vec<TimeRange> = Vec::new();
                    for piece in raw_pieces {
                        if piece.duration().0 >= frame_flicks {
                            adjusted_pieces.push(piece);
                        } else if piece.duration().0 > 0 {
                            // Try a <= 1-frame inward adjustment ONLY if it keeps both `word_core`
                            // AND `old.range` bounds intact; otherwise reject atomically!
                            let deficit = frame_flicks - piece.duration().0;
                            let candidate = if piece.end() <= word_core.start() {
                                TimeRange::new(
                                    Time((piece.start().0 - deficit).max(old.range.start().0)),
                                    piece.end(),
                                )
                                .ok()
                            } else if piece.start() >= word_core.end() {
                                TimeRange::new(
                                    piece.start(),
                                    Time((piece.end().0 + deficit).min(old.range.end().0)),
                                )
                                .ok()
                            } else {
                                None
                            };
                            if let Some(adj) = candidate
                                && adj.duration().0 >= frame_flicks
                                && !adj.overlaps(word_core)
                                && old.range.contains_range(adj)
                            {
                                adjusted_pieces.push(adj);
                            } else {
                                return Err(
                                    "Cannot restore requested words without leaving an unrepresentable <1-frame neighbor fragment.",
                                );
                            }
                        }
                    }
                    let mut it = adjusted_pieces.into_iter();
                    deltas.push(CutDelta {
                        before: Some(old.clone()),
                        after: it.next().map(|r| old.fragment(r, old.id)),
                    });
                    for extra in it {
                        deltas.push(CutDelta {
                            before: None,
                            after: Some(old.fragment(extra, CutId::new())),
                        });
                    }
                }
                if !deltas.is_empty() {
                    working
                        .cuts
                        .restore_batch(&deltas)
                        .map_err(|_| "Could not restore requested words.")?;
                }
                applied_notes.push(format!("Restored {} words", b - a + 1));
            }
            "protect" => {
                let mut start_t = working.words[a].range.start();
                let mut end_t = working.words[b].range.end();
                if let Some(sf) = op["startFlicks"].as_i64().or_else(|| {
                    op["startSec"]
                        .as_f64()
                        .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
                }) {
                    start_t = start_t.min(Time(sf.clamp(0, source.duration.0)));
                }
                if let Some(ef) = op["endFlicks"].as_i64().or_else(|| {
                    op["endSec"]
                        .as_f64()
                        .map(|s| (s * FLICKS_PER_SECOND as f64).round() as i64)
                }) {
                    end_t = end_t.max(Time(ef.clamp(0, source.duration.0)));
                }
                let prot_range =
                    TimeRange::new(start_t, end_t).map_err(|_| "Invalid protected range.")?;
                let mut prots: Vec<ProtectionRecord> = working
                    .conversation
                    .get("protections")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                prots.push(ProtectionRecord {
                    id: format!("user-prot-{}", uuid::Uuid::now_v7()),
                    source_id: sid_str.clone(),
                    transcript_sig: transcript_signature(&working, source_id),
                    start_flicks: prot_range.start().0,
                    end_flicks: prot_range.end().0,
                    kind: ProtectionKind::Performance,
                    passage_id: None,
                    user_explicit: true,
                    allow_pause_filler_cleanup: op["allowPauseFillerCleanup"].as_bool()
                        == Some(true),
                    reason: reason_note,
                });
                let conflicts = subtract_range_from_auto_cuts(
                    &mut working.cuts,
                    source_id,
                    prot_range,
                    &HashSet::new(),
                    op["allowPauseFillerCleanup"].as_bool() != Some(true),
                    frame_flicks,
                );
                if let Ok(pv) = serde_json::to_value(&prots) {
                    working.conversation["protections"] = pv;
                }
                if !conflicts.is_empty()
                    && let Some(carr) = working.conversation["conflicts"].as_array_mut()
                    && let Ok(cv) = serde_json::to_value(&conflicts)
                    && let Some(items) = cv.as_array()
                {
                    carr.extend(items.iter().cloned());
                }
                sync_questions_projection(&mut working.conversation);
                applied_notes.push("Protected performance span".into());
            }
            "allow_demo_cleanup" => {
                let target_range =
                    TimeRange::new(working.words[a].range.start(), working.words[b].range.end())
                        .map_err(|_| "Invalid demo range.")?;
                let mut prots: Vec<ProtectionRecord> = working
                    .conversation
                    .get("protections")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let mut matched_ranges = Vec::new();
                for pr in &mut prots {
                    if pr.source_id == sid_str
                        && pr.kind == ProtectionKind::Performance
                        && pr.range().is_some_and(|r| r.overlaps(target_range))
                    {
                        pr.user_explicit = true;
                        pr.allow_pause_filler_cleanup = true;
                        if let Some(r) = pr.range() {
                            matched_ranges.push(r);
                        }
                    }
                }
                if matched_ranges.is_empty() {
                    return Err("No protected demo overlaps that range.");
                }
                if let Ok(pv) = serde_json::to_value(&prots) {
                    working.conversation["protections"] = pv;
                }
                for r in matched_ranges {
                    sync_demo_cleanup_for_range(&mut working, &source, r, true, silences, rules);
                }
                sync_questions_projection(&mut working.conversation);
                applied_notes.push("Enabled pause/filler cleanup in demo".into());
            }
            _ => return Err("Unsupported prompt operation."),
        }
    }

    // Explicit passage resolutions ONLY (80% overlap heuristic completely abolished!).
    if let Some(res_arr) = answer.get("resolutions").and_then(Value::as_array) {
        for res_item in res_arr {
            let pid = strval(res_item, "passageId");
            let oid = strval(res_item, "optionId");
            if pid.is_empty() || oid.is_empty() {
                return Err("Invalid passage resolution.");
            }
            resolve_passage_choice(&mut working, &pid, &oid, silences, rules)?;
            applied_notes.push(format!("Resolved {pid} -> {oid}"));
        }
    }

    let reply_text = {
        let r = strval(answer, "reply");
        if r.is_empty() {
            if applied_notes.is_empty() {
                "Reviewed transcript.".into()
            } else {
                applied_notes.join("; ")
            }
        } else {
            r
        }
    };
    if !prompt_text.trim().is_empty()
        && let Some(msgs) = working.conversation["messages"].as_array_mut()
    {
        msgs.push(json!({
            "id": format!("msg-{}", uuid::Uuid::now_v7()),
            "role": "user",
            "text": prompt_text.trim()
        }));
        msgs.push(json!({
            "id": format!("msg-{}", uuid::Uuid::now_v7()),
            "role": "assistant",
            "text": reply_text,
            "appliedOperations": applied_notes.len(),
            "edits": edit_items,
            "savedSeconds": saved_seconds
        }));
    }
    sync_questions_projection(&mut working.conversation);

    d.cuts = working.cuts;
    d.conversation = working.conversation;
    Ok(())
}

fn sync_demo_cleanup_for_range(
    d: &mut Document,
    source: &Source,
    prot_range: TimeRange,
    allow_cleanup: bool,
    silences: &BTreeMap<SourceId, Arc<SilenceMap>>,
    rules: Option<&Rules>,
) {
    let frame_flicks = source.frame_rate.frame_duration().0;
    if !allow_cleanup {
        let _ = subtract_range_from_auto_cuts(
            &mut d.cuts,
            source.id,
            prot_range,
            &HashSet::new(),
            true,
            frame_flicks,
        );
        return;
    }
    let Some(r) = rules else {
        return;
    };
    let min_dur = r.minimum_cut.max(source.frame_rate.frame_duration());
    let sil = silences.get(&source.id).map(Arc::as_ref);
    let mut proposals = Vec::new();
    if let Some(s) = sil {
        let screen_index = crate::tools::default_cache_root()
            .and_then(|root| crate::audio::cache::ProjectCache::new(&root, d.project.id).ok())
            .and_then(|cache| cache.source(source.id, &source.file_fingerprint).ok())
            .and_then(|paths| {
                crate::media::screen_index::ScreenEventIndex::read_cached(&paths.screen_events).ok()
            });
        proposals.extend(crate::rules::pauses_with_words_and_screen_events(
            source,
            s,
            r,
            &d.words,
            screen_index.as_ref(),
        ));
    }
    proposals.extend(crate::rules::fillers_with_audio(source, &d.words, r, sil));
    for cut in proposals {
        let Ok(clipped) = TimeRange::new(
            cut.range.start().max(prot_range.start()),
            cut.range.end().min(prot_range.end()),
        ) else {
            continue;
        };
        if clipped.duration() < min_dur {
            continue;
        }
        if d.cuts
            .for_source(source.id)
            .iter()
            .any(|existing| existing.range.overlaps(clipped))
        {
            continue;
        }
        let scoped = cut.split_auto(clipped, CutId::new());
        let _ = d.cuts.add(scoped);
    }
    enforce_document_obligations_for_source(
        &d.conversation,
        source,
        &d.words,
        sil,
        &mut d.cuts,
        &HashSet::new(),
    );
}

pub fn set_protection_cleanup(
    d: &mut Document,
    protection_id: &str,
    allow_cleanup: bool,
    silences: &BTreeMap<SourceId, Arc<SilenceMap>>,
    rules: Option<&Rules>,
) -> Result<(), &'static str> {
    ensure_conversation_schema(d);
    let mut prots: Vec<ProtectionRecord> = d
        .conversation
        .get("protections")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let Some(target) = prots.iter_mut().find(|p| p.id == protection_id) else {
        return Err("Unknown protected demo.");
    };
    target.user_explicit = true;
    target.allow_pause_filler_cleanup = allow_cleanup;
    let target_sid = target.source_id.clone();
    let target_range = target.range();
    if let Ok(pv) = serde_json::to_value(&prots) {
        d.conversation["protections"] = pv;
    }
    if let Some(r) = target_range
        && let Some(source) = d
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == target_sid)
            .cloned()
    {
        sync_demo_cleanup_for_range(d, &source, r, allow_cleanup, silences, rules);
    }
    sync_questions_projection(&mut d.conversation);
    Ok(())
}

fn fmt_conversational_time(flicks: i64) -> String {
    let sec = (flicks.max(0) as f64) / (FLICKS_PER_SECOND as f64);
    let mins = (sec / 60.0).floor() as i64;
    let rem = sec - (mins as f64) * 60.0;
    format!("{mins}:{rem:04.1}")
}

/// Append a concise user + assistant conversational turn to `d.conversation["messages"]`
/// after a passage choice is committed so every button click gives immediate plain-English feedback (`D42`).
pub fn record_passage_choice_messages(
    d: &mut Document,
    passage_id: &str,
    switched_from_prior: bool,
) {
    let passages: BTreeMap<String, PassageRecord> = d
        .conversation
        .get("passages")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let Some(p) = passages.get(passage_id) else {
        return;
    };
    if p.choice == "pending" || p.attempts.is_empty() {
        return;
    }
    let total = p.attempts.len();
    let span_start = p.attempts.iter().map(|a| a.start_flicks).min().unwrap_or(0);
    let span_end = p.attempts.iter().map(|a| a.end_flicks).max().unwrap_or(0);
    let span_str = format!(
        "{}–{}",
        fmt_conversational_time(span_start),
        fmt_conversational_time(span_end)
    );

    let (user_text, assistant_text, saved_sec, edits): (String, String, f64, Vec<Value>) =
        if p.choice == "keep_both" || p.choice == "restore_all" {
            let ut = if total <= 2 {
                format!("Keep both takes ({span_str})")
            } else {
                format!("Keep all {total} takes ({span_str})")
            };
            let at = if total <= 2 {
                format!("Kept both takes in your video ({span_str}) — nothing was cut here.")
            } else {
                format!("Kept all {total} takes in your video ({span_str}) — nothing was cut here.")
            };
            (ut, at, 0.0, Vec::new())
        } else {
            let kept_idx = p
                .options
                .iter()
                .find(|o| o.id == p.choice)
                .and_then(|o| o.keep_attempt_ids.first())
                .and_then(|kid| p.attempts.iter().position(|a| &a.id == kid))
                .or_else(|| {
                    if p.choice == "keep_v1" {
                        Some(0)
                    } else if p.choice == "keep_v2" {
                        Some(1.min(total.saturating_sub(1)))
                    } else {
                        None
                    }
                })
                .unwrap_or(total.saturating_sub(1));
            let kept_att = &p.attempts[kept_idx];
            let kept_span = format!(
                "{}–{}",
                fmt_conversational_time(kept_att.start_flicks),
                fmt_conversational_time(kept_att.end_flicks)
            );
            let mut cut_flicks: i64 = 0;
            let mut edit_items = Vec::new();
            for (idx, att) in p.attempts.iter().enumerate() {
                if idx != kept_idx {
                    cut_flicks += (att.end_flicks - att.start_flicks).max(0);
                    edit_items.push(json!({
                        "action": "cut",
                        "sourceId": p.source_id,
                        "startSec": att.start_flicks as f64 / FLICKS_PER_SECOND as f64,
                        "endSec": att.end_flicks as f64 / FLICKS_PER_SECOND as f64,
                        "reason": format!("Removed Take {}", idx + 1)
                    }));
                }
            }
            let saved = cut_flicks as f64 / FLICKS_PER_SECOND as f64;
            let saved_label = if saved >= 1.0 {
                format!("{saved:.0}s")
            } else {
                format!("{saved:.1}s")
            };
            let ut = if switched_from_prior {
                format!("Switch to Take {} ({kept_span})", kept_idx + 1)
            } else {
                format!("Keep Take {} ({kept_span})", kept_idx + 1)
            };
            let removed_desc = if total == 2 {
                format!("removed Take {}", if kept_idx == 0 { 2 } else { 1 })
            } else {
                format!("removed the other {} takes", total.saturating_sub(1))
            };
            let mut at = format!(
                "{} Take {} ({kept_span}) and {removed_desc} — saved {saved_label}.",
                if switched_from_prior {
                    "Switched to"
                } else {
                    "Kept"
                },
                kept_idx + 1
            );
            if p.attempts.iter().any(|a| a.unrepresentable_micro) {
                at.push_str(" A tiny <1-frame sound was left in so neighboring words stay crisp.");
            }
            (ut, at, saved, edit_items)
        };

    if let Some(msgs) = d.conversation["messages"].as_array_mut() {
        msgs.push(json!({
            "id": format!("msg-{}", uuid::Uuid::now_v7()),
            "role": "user",
            "text": user_text
        }));
        msgs.push(json!({
            "id": format!("msg-{}", uuid::Uuid::now_v7()),
            "role": "assistant",
            "text": assistant_text,
            "appliedOperations": 1,
            "edits": edits,
            "savedSeconds": saved_sec,
            "passageId": p.id,
            "choiceId": p.choice
        }));
    }
}

/// Append a concise user + assistant conversational turn when toggling demo pause/filler cleanup (`D42`).
pub fn record_demo_cleanup_messages(d: &mut Document, protection_id: &str, allow_cleanup: bool) {
    let prots: Vec<ProtectionRecord> = d
        .conversation
        .get("protections")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let Some(prot) = prots.iter().find(|p| p.id == protection_id) else {
        return;
    };
    let span_str = format!(
        "{}–{}",
        fmt_conversational_time(prot.start_flicks),
        fmt_conversational_time(prot.end_flicks)
    );
    let user_text = if allow_cleanup {
        format!("Trim pauses in demo ({span_str})")
    } else {
        format!("Keep original pauses in demo ({span_str})")
    };
    let assistant_text = if allow_cleanup {
        format!(
            "Trimmed silences and filler words in your demo ({span_str}) while keeping every spoken word."
        )
    } else {
        format!("Restored your original pauses and timing in the demo ({span_str}).")
    };
    if let Some(msgs) = d.conversation["messages"].as_array_mut() {
        msgs.push(json!({
            "id": format!("msg-{}", uuid::Uuid::now_v7()),
            "role": "user",
            "text": user_text
        }));
        msgs.push(json!({
            "id": format!("msg-{}", uuid::Uuid::now_v7()),
            "role": "assistant",
            "text": assistant_text,
            "appliedOperations": 1,
            "edits": [{
                "action": if allow_cleanup { "cut" } else { "protect" },
                "sourceId": prot.source_id,
                "startSec": prot.start_flicks as f64 / FLICKS_PER_SECOND as f64,
                "endSec": prot.end_flicks as f64 / FLICKS_PER_SECOND as f64,
                "reason": "Demo timing updated"
            }]
        }));
    }
}

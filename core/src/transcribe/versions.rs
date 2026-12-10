//! Source-scoped caption snapshots. Media, cuts and edits on other sources do not
//! participate in a transcript replacement.
use crate::{
    captions::{
        Captions, TrackEdits, Translation,
        appearance::{Emphasis, Position},
        reconcile_words,
    },
    model::{SourceId, word::Word},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type Versions = BTreeMap<SourceId, ClipHistory>;
type Translations = BTreeMap<String, BTreeMap<String, Translation>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VersionName {
    pub id: String,
    pub language: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipHistory {
    pub active: VersionName,
    pub previous: Vec<ClipVersion>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipVersion {
    pub name: VersionName,
    pub words: Vec<Word>,
    pub edits: TrackEdits,
    pub translations: Translations,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub positions: BTreeMap<String, Position>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub emphasis: BTreeMap<String, BTreeMap<String, Emphasis>>,
}

impl ClipVersion {
    pub fn capture(source: SourceId, name: VersionName, all: &[Word], captions: &Captions) -> Self {
        let words: Vec<_> = all
            .iter()
            .filter(|w| w.source_id == source)
            .cloned()
            .collect();
        let keys: BTreeSet<_> = words.iter().map(Word::word_id).collect();
        let prefix = format!("w{}-", source.as_uuid().simple());
        let belongs = |key: &str| {
            let key = key.trim_start_matches("c-");
            keys.contains(key) || key.starts_with(&prefix)
        };
        let mut edits = captions.edits.clone();
        edits.text.retain(|v| v.words.iter().any(|id| belongs(id)));
        edits.merges.retain(|v| v.iter().any(|id| belongs(id)));
        edits.split_after.retain(|id| belongs(id));
        edits.timing.retain(|id, _| belongs(id));
        edits.corrections.retain(|id, _| belongs(id));
        let translations = captions
            .translations
            .iter()
            .filter_map(|(lang, lines)| {
                let lines: BTreeMap<_, _> = lines
                    .iter()
                    .filter(|(id, _)| belongs(id))
                    .map(|(id, v)| (id.clone(), v.clone()))
                    .collect();
                (!lines.is_empty()).then(|| (lang.clone(), lines))
            })
            .collect();
        Self {
            name,
            words,
            edits,
            translations,
            positions: captions
                .visuals
                .positions
                .iter()
                .filter(|(id, _)| belongs(id))
                .map(|(id, p)| (id.clone(), *p))
                .collect(),
            emphasis: captions
                .visuals
                .emphasis
                .iter()
                .filter(|(id, _)| belongs(id))
                .map(|(id, e)| (id.clone(), e.clone()))
                .collect(),
        }
    }
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, self).expect("serializable clip");
        format!("{:x}", hash.finalize())
    }
    pub fn protected(&self) -> u64 {
        (self.edits.text.len()
            + self.edits.corrections.len()
            + self.edits.timing.len()
            + self.edits.merges.len()
            + self.edits.split_after.len()
            + self.translations.values().map(BTreeMap::len).sum::<usize>()
            + self.positions.len()
            + self.emphasis.values().map(BTreeMap::len).sum::<usize>()) as u64
    }
    pub fn text(&self) -> String {
        self.words
            .iter()
            .map(|w| {
                self.edits
                    .corrections
                    .get(&w.word_id())
                    .unwrap_or(&w.text)
                    .as_str()
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
    pub fn replace_edits(&self, next: &Self, captions: &mut Captions) {
        let old = &self.edits;
        let edits = &mut captions.edits;
        edits.text.retain(|v| !old.text.contains(v));
        edits.text.extend(next.edits.text.clone());
        edits.merges.retain(|v| !old.merges.contains(v));
        edits.merges.extend(next.edits.merges.clone());
        edits.split_after.retain(|id| !old.split_after.contains(id));
        edits.split_after.extend(next.edits.split_after.clone());
        edits.timing.retain(|id, _| !old.timing.contains_key(id));
        edits.timing.extend(next.edits.timing.clone());
        edits
            .corrections
            .retain(|id, _| !old.corrections.contains_key(id));
        edits.corrections.extend(next.edits.corrections.clone());
        captions
            .visuals
            .positions
            .retain(|id, _| !self.positions.contains_key(id));
        captions.visuals.positions.extend(next.positions.clone());
        captions
            .visuals
            .emphasis
            .retain(|id, _| !self.emphasis.contains_key(id));
        captions.visuals.emphasis.extend(next.emphasis.clone());
        for (lang, old) in &self.translations {
            if let Some(lines) = captions.translations.get_mut(lang) {
                lines.retain(|id, _| !old.contains_key(id));
            }
        }
        for (lang, new) in &next.translations {
            captions
                .translations
                .entry(lang.clone())
                .or_default()
                .extend(new.clone());
        }
        captions.translations.retain(|_, v| !v.is_empty());
    }
    pub fn candidate(&self, language: String, mut words: Vec<Word>) -> Self {
        reconcile_words(&self.words, &mut words);
        Self {
            name: VersionName {
                id: uuid::Uuid::now_v7().to_string(),
                language,
                label: "Offline Whisper".into(),
            },
            words,
            edits: TrackEdits::default(),
            translations: BTreeMap::new(),
            positions: BTreeMap::new(),
            emphasis: BTreeMap::new(),
        }
    }
    /// Prefer a surviving token identity. Re-anchor a changed token only when its
    /// time interval overlaps exactly one replacement and the mapping is unique.
    pub fn with_edits_from(&self, old: &Self) -> Option<Self> {
        let ids: BTreeSet<_> = self.words.iter().map(Word::word_id).collect();
        let old_words: BTreeMap<_, _> = old.words.iter().map(|w| (w.word_id(), w)).collect();
        let mut used = BTreeMap::<String, String>::new();
        let mut anchor = |key: &str| -> Option<String> {
            let cue = key.starts_with("c-");
            let key = key.trim_start_matches("c-");
            let target = if ids.contains(key) {
                key.to_owned()
            } else {
                let range = old_words.get(key)?.range;
                let start = self
                    .words
                    .partition_point(|w| w.range.end() <= range.start());
                let mut matches = self.words[start..]
                    .iter()
                    .take_while(|w| w.range.start() < range.end());
                let first = matches.next()?.word_id();
                if matches.next().is_some() {
                    return None;
                }
                first
            };
            if used
                .insert(target.clone(), key.to_owned())
                .is_some_and(|prior| prior != key)
            {
                return None;
            }
            Some(if cue { format!("c-{target}") } else { target })
        };
        let mut next = self.clone();
        for edit in &old.edits.text {
            let mut e = edit.clone();
            e.words = e.words.iter().map(|id| anchor(id)).collect::<Option<_>>()?;
            next.edits.text.push(e);
        }
        for group in &old.edits.merges {
            next.edits
                .merges
                .push(group.iter().map(|id| anchor(id)).collect::<Option<_>>()?);
        }
        for id in &old.edits.split_after {
            next.edits.split_after.insert(anchor(id)?);
        }
        for (id, v) in &old.edits.timing {
            next.edits.timing.insert(anchor(id)?, *v);
        }
        for (id, v) in &old.edits.corrections {
            next.edits.corrections.insert(anchor(id)?, v.clone());
        }
        for (lang, lines) in &old.translations {
            let out = next.translations.entry(lang.clone()).or_default();
            for (id, v) in lines {
                out.insert(anchor(id)?, v.clone());
            }
        }
        for (id, position) in &old.positions {
            next.positions.insert(anchor(id)?, *position);
        }
        for (id, marks) in &old.emphasis {
            next.emphasis.insert(anchor(id)?, marks.clone());
        }
        Some(next)
    }
}

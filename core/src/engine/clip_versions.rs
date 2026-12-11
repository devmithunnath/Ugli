//! A retry reads the saved source through the normal PCM cache and piece planner.
//! Only accepting a candidate (or restoring a version) reaches the state writer.
use super::*;
use crate::{
    model::source::Source,
    time::{Time, TimeRange},
    transcribe::versions::{ClipHistory, ClipVersion, VersionName},
};

fn error(message: &str) -> EngineError {
    EngineError::Caption {
        message: message.into(),
    }
}
fn source<'a>(doc: &'a crate::project::Document, id: &str) -> Result<&'a Source, EngineError> {
    doc.project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == id)
        .ok_or(EngineError::InvalidSource)
}
fn capture(doc: &crate::project::Document, id: SourceId) -> ClipVersion {
    let name = doc
        .versions
        .get(&id)
        .map(|v| v.active.clone())
        .unwrap_or_else(|| VersionName {
            id: "original".into(),
            language: String::new(),
            label: "Original transcript".into(),
        });
    ClipVersion::capture(id, name, &doc.words, &doc.captions)
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SavedClipVersion {
    pub id: String,
    pub label: String,
    pub language: String,
    pub word_count: u64,
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ClipTranscriptView {
    pub fingerprint: String,
    pub text: String,
    pub language: String,
    pub range_flicks: Vec<i64>,
    pub protected_edits: u64,
    pub edit_text: Vec<String>,
    pub versions: Vec<SavedClipVersion>,
}
#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct ClipCandidate {
    project: crate::model::ProjectId,
    source: SourceId,
    expected: String,
    next: ClipVersion,
    retained: Option<ClipVersion>,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
impl ClipCandidate {
    pub fn text(&self) -> String {
        self.next.text()
    }
    pub fn language(&self) -> String {
        self.next.name.language.clone()
    }
    pub fn range_flicks(&self) -> Vec<i64> {
        extent(&self.next)
    }
    pub fn can_keep_edits(&self) -> bool {
        self.retained.is_some()
    }
}
fn extent(clip: &ClipVersion) -> Vec<i64> {
    clip.words
        .first()
        .zip(clip.words.last())
        .map(|(first, last)| vec![first.range.start().0, last.range.end().0])
        .unwrap_or_default()
}
pub(super) struct Selection {
    id: SourceId,
    expected: String,
    target: Target,
}
impl Selection {
    pub(super) fn restore(id: SourceId, version: String) -> Self {
        Self {
            id,
            expected: String::new(),
            target: Target::Saved(version),
        }
    }
}
pub(super) enum Target {
    Candidate(Box<ClipVersion>),
    Saved(String),
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl Engine {
    pub fn clip_transcript_view(
        &self,
        source_id: String,
    ) -> Result<ClipTranscriptView, EngineError> {
        let (doc, _) = self.document()?;
        let id = source(&doc, &source_id)?.id;
        let current = capture(&doc, id);
        let versions = doc
            .versions
            .get(&id)
            .into_iter()
            .flat_map(|v| v.previous.iter().rev())
            .map(|v| SavedClipVersion {
                id: v.name.id.clone(),
                label: v.name.label.clone(),
                language: v.name.language.clone(),
                word_count: v.words.len() as u64,
            })
            .collect();
        Ok(ClipTranscriptView {
            range_flicks: extent(&current),
            fingerprint: current.fingerprint(),
            text: current.text(),
            language: current.name.language.clone(),
            protected_edits: current.protected(),
            edit_text: current
                .edits
                .text
                .iter()
                .map(|e| e.text.clone())
                .chain(current.edits.corrections.values().cloned())
                .collect(),
            versions,
        })
    }
    pub fn use_clip_transcript(
        &self,
        candidate: Arc<ClipCandidate>,
        keep_edits: bool,
    ) -> Result<(), EngineError> {
        if self.identity.project_id != candidate.project.as_uuid().to_string() {
            return Err(EngineError::InvalidSource);
        }
        let chosen = if keep_edits {
            candidate.retained.as_ref().ok_or_else(||error("Some edits have ambiguous timing. Keep the current version or explicitly use the new text."))?
        } else {
            &candidate.next
        };
        self.select_version(Selection {
            id: candidate.source,
            expected: candidate.expected.clone(),
            target: Target::Candidate(Box::new(chosen.clone())),
        })
    }
    pub fn restore_clip_transcript(
        &self,
        source_id: String,
        version_id: String,
        fingerprint: String,
    ) -> Result<(), EngineError> {
        if fingerprint.is_empty() {
            return Err(error("Reopen the clip versions before restoring."));
        }
        let id = SourceId::try_from(
            uuid::Uuid::parse_str(&source_id).map_err(|_| EngineError::InvalidSource)?,
        )
        .map_err(|_| EngineError::InvalidSource)?;
        self.select_version(Selection {
            id,
            expected: fingerprint,
            target: Target::Saved(version_id),
        })
    }
}
impl Engine {
    fn select_version(&self, selection: Selection) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.commands
            .send(Command::ClipVersion(Box::new(selection), tx))
            .map_err(|_| EngineError::Unavailable)?;
        rx.recv().map_err(|_| EngineError::Unavailable)?
    }
}
impl State {
    pub(super) fn switch_clip_version(
        &mut self,
        selection: Selection,
        kind: RevisionKind,
    ) -> Result<(), EngineError> {
        let Selection {
            id,
            expected,
            target,
        } = selection;
        let doc = self.document();
        let src = doc
            .project
            .sources()
            .iter()
            .find(|s| s.id == id)
            .ok_or(EngineError::InvalidSource)?;
        if self.processing.get(&id).is_some_and(|p| {
            matches!(
                p.record.phase,
                SourceProcessingPhase::Waiting
                    | SourceProcessingPhase::Preparing
                    | SourceProcessingPhase::Transcribing
                    | SourceProcessingPhase::Cancelling
            )
        }) {
            return Err(EngineError::Busy);
        }
        let current = capture(&doc, id);
        if !expected.is_empty() && current.fingerprint() != expected {
            return Err(error(
                "This clip was edited during review. Reopen the comparison before applying it.",
            ));
        }
        let mut previous = doc
            .versions
            .get(&id)
            .map(|h| h.previous.clone())
            .unwrap_or_default();
        let mut selected = match target {
            Target::Candidate(candidate) => *candidate,
            Target::Saved(version) => {
                let index = previous
                    .iter()
                    .position(|v| v.name.id == version)
                    .ok_or_else(|| error("This transcript version is unavailable."))?;
                previous.remove(index)
            }
        };
        let address = PieceAddress {
            source_order: src.order,
            index: 0,
        };
        for w in &mut selected.words {
            if w.source_id != id {
                return Err(EngineError::InvalidSource);
            }
            w.piece = address;
        }
        let mut words = doc
            .words
            .iter()
            .filter(|w| w.source_id != id)
            .cloned()
            .collect::<Vec<_>>();
        words.extend(selected.words.iter().cloned());
        let transcript = sentences::build(doc.project.sources(), &words, &[])
            .map_err(|_| EngineError::InvalidSource)?;
        let range =
            TimeRange::new(Time::ZERO, src.duration).map_err(|_| EngineError::InvalidSource)?;
        let mut piece = Piece::new(address, id, range, range, src.duration)
            .map_err(|_| EngineError::InvalidSource)?;
        piece
            .transition(PieceStatus::Transcribing, false)
            .and_then(|()| piece.transition(PieceStatus::Done, false))
            .map_err(|_| EngineError::InvalidSource)?;
        let timings = selected
            .words
            .iter()
            .map(|w| WordTiming {
                text: w.text.clone(),
                start_flicks: w.range.start().0,
                end_flicks: w.range.end().0,
                speaker: w.speaker,
                confidence_permille: w.confidence_permille,
            })
            .collect();
        let before = current.name.id.clone();
        let after = selected.name.id.clone();
        let mut captions = doc.captions;
        current.replace_edits(&selected, &mut captions);
        previous.push(current);
        let history = ClipHistory {
            active: selected.name,
            previous,
        };
        let mut versions = doc.versions;
        versions.insert(id, history);
        if !crate::project::transcript_fits(&transcript, &versions) {
            return Err(error(
                "This project has reached its transcript storage limit. Your current version is still saved.",
            ));
        }
        let record = SourceProcessingRecord {
            source_id: id.as_uuid().to_string(),
            run_id: uuid::Uuid::now_v7().to_string(),
            phase: SourceProcessingPhase::Transcribed,
            fraction: Some(1.0),
            ready_through_flicks: src.duration.0,
            pieces: vec![PieceRecord::from(&piece)],
            message: None,
        };
        self.processing.insert(
            id,
            LocalRun {
                record: record.clone(),
                cancel: Cancellation::default(),
                pieces: vec![piece],
                results: BTreeMap::from([(address, timings)]),
            },
        );
        self.versions = versions;
        self.transcript = transcript;
        self.captions = captions;
        if matches!(kind, RevisionKind::UserTransaction) {
            let mut tx = crate::history::Transaction::new("Change clip transcript", vec![])
                .expect("static label");
            tx.clip_version = Some((id, before, after));
            self.history.record(tx);
        }
        self.events
            .publish(
                self.events.position().1 + 1,
                kind,
                vec![
                    EngineEvent::ProcessingChanged { state: record },
                    EngineEvent::TranscriptChanged {
                        words: self.word_records(),
                        sentences: self
                            .transcript
                            .sentences
                            .iter()
                            .map(SentenceRecord::from)
                            .collect(),
                    },
                ],
                self.history_info(),
            )
            .expect("clip revision");
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod retry {
    use super::*;
    use crate::{
        audio::cache::ProjectCache,
        pipeline::planner::{PlannerOptions, plan_source},
        transcribe::whisper::{OfflineSpeechModel, OfflineSpeechRequest},
    };
    use std::sync::atomic::{AtomicU32, Ordering};
    #[derive(Default)]
    #[cfg_attr(feature = "ffi", derive(uniffi::Object))]
    pub struct ClipTranscriptionRetry {
        audio_cancel: Cancellation,
        decode: OfflineSpeechRequest,
        done: AtomicU32,
        total: AtomicU32,
    }
    #[cfg_attr(feature = "ffi", uniffi::export)]
    impl ClipTranscriptionRetry {
        #[cfg_attr(feature = "ffi", uniffi::constructor)]
        pub fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }
        pub fn cancel(&self) {
            self.audio_cancel.cancel();
            self.decode.cancel();
        }
        pub fn fraction(&self) -> Option<f64> {
            let total = self.total.load(Ordering::Acquire);
            (total > 0).then(|| f64::from(self.done.load(Ordering::Acquire)) / f64::from(total))
        }
        pub fn run(
            &self,
            engine: Arc<Engine>,
            source_id: String,
            language: String,
            caches_directory: String,
            model: Arc<OfflineSpeechModel>,
        ) -> Result<Arc<ClipCandidate>, EngineError> {
            if engine.access.read_only {
                return Err(EngineError::ReadOnly);
            }
            let (doc, _) = engine.document()?;
            let src = source(&doc, &source_id)?;
            let old = capture(&doc, src.id);
            let tools = MediaTools::locate(Path::new(&engine.resources), None)
                .map_err(|_| EngineError::InvalidSource)?;
            let cache = ProjectCache::new(Path::new(&caches_directory), doc.project.id)
                .map_err(|_| EngineError::InvalidSource)?;
            let audio = tools
                .extract_audio(src, &cache, Default::default(), &self.audio_cancel)
                .map_err(|_| {
                    error("The clip audio couldn’t be prepared. Check that its media is available.")
                })?;
            let silences =
                crate::audio::silence::detect(&audio.path, Default::default(), &self.audio_cancel)
                    .map_err(|_| error("The clip’s audio pauses could not be read."))?
                    .clamped_to(src.duration);
            let pieces = plan_source(src, &silences.ranges, PlannerOptions::default())
                .map_err(|_| EngineError::InvalidSource)?;
            self.total.store(pieces.len() as u32, Ordering::Release);
            let mut results = Vec::new();
            let mut languages = BTreeMap::<String, usize>::new();
            for piece in &pieces {
                let result = self
                    .decode
                    .run(
                        &model,
                        TranscribeRequest {
                            audio_path: audio.path.to_string_lossy().into_owned(),
                            locale: language.clone(),
                            start_flicks: piece.padded.start().0,
                            end_flicks: piece.padded.end().0,
                        },
                    )
                    .map_err(|e| error(&e.to_string()))?;
                *languages.entry(result.language).or_default() += result.words.len();
                results.push((piece, result.words));
                self.done.fetch_add(1, Ordering::Release);
            }
            let words = stitch_pieces(
                &results
                    .iter()
                    .map(|(p, w)| (*p, w.as_slice()))
                    .collect::<Vec<_>>(),
            )
            .map_err(|_| {
                error("The new word timings overlap. Your saved captions are available.")
            })?;
            let language = languages
                .into_iter()
                .max_by_key(|(_, n)| *n)
                .map(|(l, _)| l)
                .unwrap_or(language);
            let next = old.candidate(language, words);
            Ok(Arc::new(ClipCandidate {
                project: doc.project.id,
                source: src.id,
                expected: old.fingerprint(),
                retained: next.with_edits_from(&old),
                next,
            }))
        }
    }
}
#[cfg(target_os = "macos")]
pub use retry::ClipTranscriptionRetry;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::captions::{TextEdit, Translation};
    use crate::model::word::Word;
    use crate::time::FLICKS_PER_SECOND as S;
    fn word(src: &Source, text: &str, n: i64) -> Word {
        Word::new(
            text.into(),
            TimeRange::new(Time(n * S), Time(n * S + S / 2)).unwrap(),
            src.id,
            PieceAddress {
                source_order: src.order,
                index: 0,
            },
        )
    }

    #[test]
    fn retry_is_scoped_recoverable_and_rejects_a_stale_comparison() {
        let (mut state, first) = super::super::review_tests::editor_fixture();
        let mut second = first.clone();
        second.id = SourceId::new();
        second.order = 1;
        second.path = std::env::temp_dir().join("Second.mov");
        state.cuts.add_source(&second).unwrap();
        state.project.add_source(second.clone()).unwrap();
        let a = word(&first, "hola", 1);
        let b = word(&second, "नमस्ते", 1);
        state.transcript =
            sentences::build(state.project.sources(), &[a.clone(), b.clone()], &[]).unwrap();
        state
            .captions
            .edits
            .corrections
            .insert(a.word_id(), "Hola!".into());
        state.captions.edits.text.push(TextEdit {
            words: vec![b.word_id()],
            text: "नमस्कार".into(),
            by: "manual".into(),
        });
        state
            .captions
            .translations
            .entry("fr".into())
            .or_default()
            .insert(
                format!("c-{}", a.word_id()),
                Translation {
                    text: "Bonjour".into(),
                    status: "manual".into(),
                    source_hash: "h".into(),
                    engine: "manual".into(),
                },
            );
        state
            .manual_ranges(
                vec![crate::api::dto::KeptRecord {
                    source_id: first.id.as_uuid().to_string(),
                    start_flicks: 6 * S,
                    end_flicks: 7 * S,
                    instance_id: None,
                }],
                None,
            )
            .unwrap();
        let cuts = state.cut_records();
        use crate::captions::appearance::{Emphasis, Position};
        let position = Position { x: 0.2, y: 0.7 };
        let first_cue = format!("c-{}", a.word_id());
        let second_cue = format!("c-{}", b.word_id());
        for id in [&first_cue, &second_cue] {
            state
                .captions
                .visuals
                .positions
                .insert(id.clone(), position);
        }
        state
            .captions
            .visuals
            .emphasis
            .entry(first_cue.clone())
            .or_default()
            .insert(
                "es".into(),
                Emphasis {
                    text: "Hola!".into(),
                    indices: [0].into_iter().collect(),
                },
            );
        let original = capture(&state.document(), first.id);
        let next = original.candidate(
            "es".into(),
            vec![word(&first, "hola,", 1), word(&first, "GitHub.", 2)],
        );
        let retained = next.with_edits_from(&original).unwrap();
        assert_eq!(retained.protected(), 4);
        assert_eq!(retained.positions, original.positions);
        assert_eq!(retained.emphasis, original.emphasis);
        let mut fresh = state.captions.clone();
        original.replace_edits(&next, &mut fresh);
        assert!(!fresh.visuals.positions.contains_key(&first_cue));
        assert!(!fresh.visuals.emphasis.contains_key(&first_cue));
        assert_eq!(fresh.visuals.positions.get(&second_cue), Some(&position));
        let choose = |v: ClipVersion| Selection {
            id: first.id,
            expected: original.fingerprint(),
            target: Target::Candidate(Box::new(v)),
        };
        state
            .switch_clip_version(choose(retained.clone()), RevisionKind::UserTransaction)
            .unwrap();
        assert!(
            state
                .switch_clip_version(choose(retained), RevisionKind::UserTransaction)
                .is_err()
        );
        assert_eq!(state.cut_records(), cuts);
        assert_eq!(
            capture(&state.document(), second.id).edits.text[0].text,
            "नमस्कार"
        );
        assert_eq!(capture(&state.document(), first.id).text(), "Hola! GitHub.");
        state.history(false).unwrap();
        assert_eq!(capture(&state.document(), first.id), original);
        state.history(true).unwrap();
        assert_eq!(capture(&state.document(), first.id).words.len(), 2);
        let root = std::env::temp_dir().join(format!("ugli-versions-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("Test.ugli");
        let format = || {
            let head: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path.join("CURRENT")).unwrap()).unwrap();
            let transcript = path
                .join("snapshots")
                .join(head["generation"].as_str().unwrap())
                .join("transcript.json");
            let envelope: serde_json::Value =
                serde_json::from_slice(&std::fs::read(transcript).unwrap()).unwrap();
            envelope["format_version"].as_u64().unwrap()
        };
        let mut plain = state.document();
        plain.versions.clear();
        crate::project::save(&path, &plain).unwrap();
        assert_eq!(format(), 1);
        crate::project::save(&path, &state.document()).unwrap();
        assert_eq!(format(), 2);
        let loaded = crate::project::load(&path).unwrap();
        assert!(!loaded.read_only);
        let loaded = loaded.document;
        assert_eq!(loaded.versions[&first.id].previous[0], original);
        assert_eq!(loaded.words[2], b);
        let expected = capture(&loaded, first.id).fingerprint();
        state.restore_document(loaded);
        state
            .switch_clip_version(
                Selection {
                    id: first.id,
                    expected,
                    target: Target::Saved("original".into()),
                },
                RevisionKind::UserTransaction,
            )
            .unwrap();
        assert_eq!(capture(&state.document(), first.id), original);
        assert_eq!(state.cut_records(), cuts);
        let unrelated = original.candidate("hi".into(), vec![word(&first, "बदलें", 5)]);
        assert!(unrelated.with_edits_from(&original).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }
}

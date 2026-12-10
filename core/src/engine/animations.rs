use super::*;
use crate::model::animation::{AnimationEdit, ClipAnimation, ClipScope};

/// Used by the native editor to preview the same fragment that the transaction will save.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn clip_animation_fragment(
    module_json: String,
    start: i64,
    end: i64,
) -> Result<Option<String>, EngineError> {
    let invalid = || EngineError::Animation {
        message: "Invalid animation clip.".into(),
    };
    if start < 0 || end <= start || module_json.len() > 3_800_000 {
        return Err(invalid());
    }
    let module: ClipAnimation = serde_json::from_str(&module_json).map_err(|_| invalid())?;
    let target = ClipScope {
        source: module.scope.source,
        start,
        end,
    };
    module
        .fragment(target)
        .map(|part| serde_json::to_string(&part))
        .transpose()
        .map_err(|_| invalid())
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl Engine {
    /// Empty module means remove. Swift can never replace unrelated occurrences.
    pub fn set_clip_animation(
        &self,
        scope_json: String,
        module_json: Option<String>,
        expected_revision: u64,
    ) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let invalid = || EngineError::Animation {
            message: "This animation is invalid.".into(),
        };
        if scope_json.len() > 256 || module_json.as_ref().is_some_and(|v| v.len() > 3_800_000) {
            return Err(invalid());
        }
        let scope: ClipScope = serde_json::from_str(&scope_json).map_err(|_| invalid())?;
        let module = module_json
            .as_deref()
            .map(serde_json::from_str::<ClipAnimation>)
            .transpose()
            .map_err(|_| invalid())?;
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::SetAnimation(
                scope,
                module,
                expected_revision,
                reply,
            ))
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
}

impl State {
    pub(super) fn publish_animations(&mut self, kind: RevisionKind) {
        self.events
            .publish(
                self.events.position().1 + 1,
                kind,
                vec![EngineEvent::ProjectChanged {
                    project: crate::api::dto::ProjectRecord::from_project_cuts_and_words(
                        &self.project,
                        &self.cuts,
                        &self.transcript.words,
                    ),
                }],
                self.history_info(),
            )
            .expect("animation revision");
    }

    pub(super) fn set_animation(
        &mut self,
        scope: ClipScope,
        next: Option<ClipAnimation>,
        revision: u64,
    ) -> Result<(), EngineError> {
        self.check_edit_revision(Some(revision))?;
        let before = self
            .project
            .animations
            .iter()
            .find(|a| a.scope == scope)
            .cloned();
        if before.is_none() {
            // Only an exact V1 selection can introduce a new occurrence. Later trims can hide
            // part of an existing module; its original source anchor stays stable.
            let kept = crate::cutlist::kept::kept_ranges(self.project.sources(), &self.cuts)
                .map_err(|_| EngineError::InvalidCut)?;
            let matches = kept
                .iter()
                .filter(|k| k.source_id == scope.source)
                .any(|k| {
                    let mut start = k.range.start().0;
                    let end = k.range.end().0;
                    for (_, split) in self
                        .cuts
                        .kept_splits()
                        .range((scope.source, k.range.start())..(scope.source, k.range.end()))
                    {
                        if start == scope.start && split.0 == scope.end {
                            return true;
                        }
                        start = split.0;
                    }
                    start == scope.start && end == scope.end
                });
            if !matches {
                return Err(EngineError::StaleReview);
            }
        }
        if next.as_ref().is_some_and(|v| v.scope != scope) {
            return Err(EngineError::InvalidCut);
        }
        if before == next {
            return Ok(());
        }
        let before: Vec<_> = self
            .project
            .animations
            .iter()
            .filter(|a| a.scope.overlaps(scope))
            .cloned()
            .collect();
        let mut after = Vec::new();
        for module in &before {
            for (start, end) in [
                (module.scope.start, scope.start),
                (scope.end, module.scope.end),
            ] {
                if start < end
                    && let Some(part) = module.fragment(ClipScope {
                        source: scope.source,
                        start,
                        end,
                    })
                {
                    after.push(part);
                }
            }
        }
        after.extend(next);
        let edit = AnimationEdit { before, after };
        let mut candidate = self.project.clone();
        edit.apply(&mut candidate, true);
        candidate.validate().map_err(|e| EngineError::Animation {
            message: e.to_string(),
        })?;
        if serde_json::to_vec(&candidate).map_or(true, |b| b.len() > 48 * 1024 * 1024) {
            return Err(EngineError::Animation {
                message: "This animation exceeds the project size limit.".into(),
            });
        }
        let mut tx = crate::history::Transaction::new("Edit clip animation", vec![])
            .expect("internal label");
        tx.animation = Some(Box::new(edit));
        self.project = candidate;
        self.history.record(tx);
        self.publish_animations(RevisionKind::UserTransaction);
        Ok(())
    }
}

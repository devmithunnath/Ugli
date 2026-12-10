//! Compute a complete candidate before committing any preferences or edits.
use crate::{
    cutlist::{CutError, CutList},
    history::{CutDelta, Transaction},
    model::{
        CutId,
        cut::{Cut, CutOrigin, CutStatus},
        source::Source,
    },
};
use std::collections::{BTreeMap, BTreeSet};

fn overlaps_half(old: &Cut, new: &Cut) -> bool {
    if old.source_id != new.source_id || old.reason != new.reason || !old.range.overlaps(new.range)
    {
        return false;
    }
    let overlap =
        old.range.end().min(new.range.end()).0 - old.range.start().max(new.range.start()).0;
    i128::from(overlap) * 2 >= i128::from(old.range.duration().min(new.range.duration()).0)
}

/// A deterministic one-to-one matching. Both lists are disjoint per source;
/// partitioned scans avoid a quadratic comparison of unrelated source ranges.
fn matches(old: &[Cut], new: &[Cut]) -> BTreeMap<CutId, CutId> {
    let mut pairs = vec![];
    let mut sources = BTreeMap::new();
    for cut in new {
        sources
            .entry(cut.source_id)
            .or_insert_with(Vec::new)
            .push(cut);
    }
    for cuts in sources.values_mut() {
        cuts.sort_by_key(|c| c.range.start());
    }
    for previous in old {
        let Some(cuts) = sources.get(&previous.source_id) else {
            continue;
        };
        let first = cuts.partition_point(|c| c.range.end() <= previous.range.start());
        for next in cuts[first..]
            .iter()
            .take_while(|c| c.range.start() < previous.range.end())
        {
            if previous.reason != next.reason {
                continue;
            }
            let overlap = previous.range.end().min(next.range.end()).0
                - previous.range.start().max(next.range.start()).0;
            let shorter = previous.range.duration().min(next.range.duration()).0;
            if i128::from(overlap) * 2 >= i128::from(shorter) {
                pairs.push((
                    previous.range == next.range,
                    overlap,
                    previous.range.start(),
                    next.range.start(),
                    previous.id,
                    next.id,
                ));
            }
        }
    }
    // Exact geometry, then largest intersection, then stable source time/IDs.
    pairs.sort_by_key(|(exact, overlap, start, next_start, old, new)| {
        (
            std::cmp::Reverse(*exact),
            std::cmp::Reverse(*overlap),
            *start,
            *next_start,
            *old,
            *new,
        )
    });
    let mut result = BTreeMap::new();
    let mut used = BTreeSet::new();
    for (_, _, _, _, old, new) in pairs {
        if !result.contains_key(&old) && used.insert(new) {
            result.insert(old, new);
        }
    }
    result
}

pub fn plan(
    current: &CutList,
    sources: &[Source],
    proposals: Vec<Cut>,
    minimum_cut: crate::time::Time,
) -> Result<(CutList, Transaction), CutError> {
    current.validate_sources(sources)?;
    if minimum_cut <= crate::time::Time::ZERO {
        return Err(CutError::Invalid("nonpositive minimum cut"));
    }
    let mut generated = CutList::new(sources)?;
    for proposal in proposals {
        if proposal.origin != CutOrigin::Rule {
            return Err(CutError::Invalid("reapply accepts only rule proposals"));
        }
        if proposal.reason == crate::model::cut::CutReason::Retake
            && !super::retakes::kept_take_available(&proposal, current)
        {
            continue;
        }
        generated.add(proposal)?;
    }
    let old: Vec<_> = current
        .all()
        .filter(|c| c.origin == CutOrigin::Rule)
        .cloned()
        .collect();
    let new: Vec<_> = generated.all().cloned().collect();
    let matched = matches(&old, &new);
    // Several accepted cuts can still match one broader new suggestion. Keep
    // every such decision; one-to-one identity matching must not discard one.
    let accepted_matches: BTreeSet<_> = old
        .iter()
        .filter(|c| c.status == CutStatus::Approved && !c.auto_approved)
        .flat_map(|old| {
            new.iter()
                .filter(move |new| overlaps_half(old, new))
                .map(move |new| (old.id, new.id))
        })
        .collect();
    let preserved: BTreeSet<_> = old
        .iter()
        .filter(|c| {
            c.locked
                || c.user_edited
                || c.status == CutStatus::Undone
                || accepted_matches.iter().any(|(old, _)| *old == c.id)
        })
        .map(|c| c.id)
        .collect();
    let consumed: BTreeSet<_> = matched
        .iter()
        .filter(|(old, _)| preserved.contains(old))
        .map(|(_, new)| *new)
        .chain(accepted_matches.iter().map(|(_, new)| *new))
        .collect();
    let mut candidate = current.clone();
    let mut setup: Vec<_> = old
        .iter()
        .filter(|c| !preserved.contains(&c.id))
        .map(|c| CutDelta {
            before: Some(c.clone()),
            after: None,
        })
        .collect();
    // All non-rule cuts are immutable during reapply, even unlocked proposals.
    // Temporarily protect them only in the private candidate while adding rules.
    let nonrules: Vec<_> = current
        .all()
        .filter(|c| c.origin != CutOrigin::Rule)
        .cloned()
        .collect();
    setup.extend(nonrules.iter().filter(|c| !c.locked).map(|c| {
        let mut locked = c.clone();
        locked.locked = true;
        CutDelta {
            before: Some(c.clone()),
            after: Some(locked),
        }
    }));
    Transaction::new("Prepare rule candidate", setup)?.apply(&mut candidate, false)?;
    for proposal in new.iter().filter(|c| !consumed.contains(&c.id)) {
        candidate.add(proposal.clone())?;
    }
    let too_short: Vec<_> = candidate
        .all()
        .filter(|c| {
            c.origin == CutOrigin::Rule
                && !preserved.contains(&c.id)
                && c.range.duration() < minimum_cut
        })
        .map(|c| CutDelta {
            before: Some(c.clone()),
            after: None,
        })
        .collect();
    Transaction::new("Drop clipped fragments", too_short)?.apply(&mut candidate, false)?;
    let editable: Vec<_> = old.into_iter().filter(|c| !c.is_protected()).collect();
    let fresh: Vec<_> = candidate
        .all()
        .filter(|c| c.origin == CutOrigin::Rule && !preserved.contains(&c.id))
        .cloned()
        .collect();
    let identities = matches(&editable, &fresh);
    let mut restore = vec![];
    for (old_id, new_id) in identities {
        let fresh = candidate.get(new_id).ok_or(CutError::NotFound)?.clone();
        let mut stable = fresh.clone();
        stable.id = old_id;
        restore.push(CutDelta {
            before: Some(fresh),
            after: None,
        });
        restore.push(CutDelta {
            before: None,
            after: Some(stable),
        });
    }
    for original in nonrules {
        let temporary = candidate
            .get(original.id)
            .ok_or(CutError::NotFound)?
            .clone();
        restore.push(CutDelta {
            before: Some(temporary),
            after: Some(original),
        });
    }
    Transaction::new("Restore rule identities", restore)?.apply(&mut candidate, false)?;
    let transaction = Transaction::between("Rulebook change", current, &candidate)?;
    if transaction.changes().is_empty() {
        candidate = current.clone();
    }
    Ok((candidate, transaction))
}

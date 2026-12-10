mod common;
use common::*;
use ugli_core::{
    cutlist::{CutList, kept::kept_ranges},
    model::{
        cut::{CutReason, CutStatus},
        source::Source,
    },
};

#[test]
fn kept_complements_cover_start_end_adjacency_and_multiple_sources() {
    let sources = vec![source(0, 100), source(1, 80)];
    kept_case(&sources, &[], &[(0, 0, 100), (1, 0, 80)]);
    kept_case(&sources, &[(0, 0, 10)], &[(0, 10, 100), (1, 0, 80)]);
    kept_case(&sources, &[(1, 70, 80)], &[(0, 0, 100), (1, 0, 70)]);
    kept_case(
        &sources,
        &[(0, 10, 20), (0, 20, 30), (1, 0, 80)],
        &[(0, 0, 10), (0, 30, 100)],
    );
    kept_case(&sources, &[(0, 0, 100), (1, 0, 80)], &[]);
}

#[test]
fn only_approved_ranges_remove_footage() {
    let source = source(0, 100);
    let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
    let proposal = cut(&source, 20, 40, CutReason::Pause);
    let id = proposal.id;
    list.add(proposal).unwrap();
    for status in [CutStatus::Proposed, CutStatus::Undone, CutStatus::Approved] {
        list.set_status(id, status).unwrap();
        assert_eq!(
            kept_ranges(std::slice::from_ref(&source), &list)
                .unwrap()
                .len(),
            if status == CutStatus::Approved { 2 } else { 1 }
        );
    }
    list.set_status(id, CutStatus::Undone).unwrap();
    assert_eq!(
        kept_ranges(std::slice::from_ref(&source), &list).unwrap()[0].range,
        range(0, 100)
    );
}

fn kept_case(sources: &[Source], ranges: &[(usize, i64, i64)], expected: &[(usize, i64, i64)]) {
    let mut list = CutList::new(sources).unwrap();
    for (index, start, end) in ranges {
        list.add(cut(&sources[*index], *start, *end, CutReason::Pause))
            .unwrap();
    }
    for id in list.all().map(|c| c.id).collect::<Vec<_>>() {
        list.set_status(id, CutStatus::Approved).unwrap();
    }
    let result = kept_ranges(sources, &list).unwrap();
    assert_eq!(
        result
            .iter()
            .map(|k| (
                sources.iter().position(|s| s.id == k.source_id).unwrap(),
                k.range.start().0,
                k.range.end().0
            ))
            .collect::<Vec<_>>(),
        expected
    );
}

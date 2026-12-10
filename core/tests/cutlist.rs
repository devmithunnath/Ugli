mod common;
use common::*;
use proptest::prelude::*;
use ugli_core::{
    cutlist::{CutError, CutList},
    model::cut::{Confidence, CutReason, CutStatus},
};

#[test]
fn every_operation_enforces_lock_range_and_identity_rules() {
    let source = source(0, 100);
    let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
    let first = cut(&source, 10, 20, CutReason::Pause);
    let id = first.id;
    list.add(first.clone()).unwrap();
    assert_eq!(list.find_by_range(source.id, range(15, 25)).len(), 1);
    assert_eq!(list.list_by_reason(CutReason::Pause).len(), 1);
    assert!(list.find_by_range(source.id, range(20, 25)).is_empty());
    list.set_locked(id, true).unwrap();
    let locked = list.clone();
    assert_eq!(
        list.set_status(id, CutStatus::Approved),
        Err(CutError::Locked)
    );
    assert_eq!(list.set_range(id, range(11, 19)), Err(CutError::Locked));
    assert_eq!(list.remove(id), Err(CutError::Locked));
    assert_eq!(list, locked);
    list.set_locked(id, false).unwrap();
    list.set_status(id, CutStatus::Approved).unwrap();
    list.set_range(id, range(9, 21)).unwrap();
    assert!(list.get(id).unwrap().user_edited);
    assert_eq!(
        list.set_range(id, range(9, 101)),
        Err(CutError::OutOfBounds)
    );
    list.remove(id).unwrap();
    assert_eq!(list.add(first), Err(CutError::ReusedId));
    list.validate().unwrap();
}

#[test]
fn overlap_merge_keeps_existing_id_and_highest_reason() {
    for reason in [
        CutReason::Pause,
        CutReason::PossibleFiller,
        CutReason::Filler,
        CutReason::OffTopic,
        CutReason::Repeated,
        CutReason::Retake,
    ] {
        for incoming in [
            CutReason::Pause,
            CutReason::PossibleFiller,
            CutReason::Filler,
            CutReason::OffTopic,
            CutReason::Repeated,
            CutReason::Retake,
        ] {
            let source = source(0, 100);
            let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
            let first = cut(&source, 10, 20, reason);
            let id = first.id;
            list.add(first).unwrap();
            let mut next = cut(&source, 15, 30, incoming);
            next.confidence = Confidence::Sure;
            let retired = next.clone();
            assert_eq!(list.add(next).unwrap(), vec![id]);
            let merged = list.get(id).unwrap();
            assert_eq!(merged.range, range(10, 30));
            assert_eq!(merged.reason, reason.max(incoming));
            assert_eq!(
                merged.confidence,
                if merged.reason == CutReason::Retake {
                    Confidence::Unsure
                } else {
                    Confidence::Sure
                }
            );
            assert_eq!(list.add(retired), Err(CutError::ReusedId));
            list.validate().unwrap();
        }
    }
}

#[test]
fn merging_multiple_cuts_keeps_earliest_existing_identity() {
    let source = source(0, 100);
    let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
    let later = cut(&source, 40, 50, CutReason::Pause);
    let retired = later.clone();
    list.add(later).unwrap();
    let first = cut(&source, 10, 20, CutReason::Filler);
    let id = first.id;
    list.add(first).unwrap();
    list.add(cut(&source, 15, 45, CutReason::Repeated)).unwrap();
    assert_eq!(list.for_source(source.id).len(), 1);
    assert_eq!(list.get(id).unwrap().range, range(10, 50));
    assert_eq!(list.add(retired), Err(CutError::ReusedId));
}

#[test]
fn automated_cuts_split_around_every_kind_of_protected_decision() {
    for kind in 0..4 {
        let source = source(0, 100);
        let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
        let protected = cut(&source, 30, 60, CutReason::Filler);
        let id = protected.id;
        list.add(protected).unwrap();
        match kind {
            0 => list.set_locked(id, true).unwrap(),
            1 => list.set_status(id, CutStatus::Undone).unwrap(),
            2 => list.set_range(id, range(30, 60)).unwrap(),
            _ => list.set_status(id, CutStatus::Approved).unwrap(),
        }
        let before = list.get(id).unwrap().clone();
        list.add(cut(&source, 10, 80, CutReason::Retake)).unwrap();
        assert_eq!(list.get(id), Some(&before));
        assert_eq!(
            list.for_source(source.id)
                .iter()
                .map(|c| c.range)
                .collect::<Vec<_>>(),
            vec![range(10, 30), range(30, 60), range(60, 80)]
        );
        list.validate().unwrap();
    }
}

#[test]
fn serialization_preserves_retired_ids_and_rejects_corrupt_overlaps() {
    let source = source(0, 100);
    let mut list = CutList::new(std::slice::from_ref(&source)).unwrap();
    let retired = cut(&source, 10, 20, CutReason::Pause);
    list.add(retired.clone()).unwrap();
    list.remove(retired.id).unwrap();
    list.add(cut(&source, 30, 40, CutReason::Pause)).unwrap();
    list.add(cut(&source, 50, 60, CutReason::Pause)).unwrap();
    let mut loaded: CutList = serde_json::from_value(serde_json::to_value(&list).unwrap()).unwrap();
    assert_eq!(loaded, list);
    assert_eq!(loaded.add(retired), Err(CutError::ReusedId));
    let mut value = serde_json::to_value(&list).unwrap();
    let key = source.id.as_uuid().to_string();
    value["cuts"][&key][1]["range"]["start"] = 35.into();
    assert!(serde_json::from_value::<CutList>(value).is_err());
}

#[test]
fn failed_edits_are_atomic_and_other_sources_do_not_interfere() {
    let a = source(0, 100);
    let b = source(1, 100);
    let mut list = CutList::new(&[a.clone(), b.clone()]).unwrap();
    let first = cut(&a, 10, 20, CutReason::Pause);
    let id = first.id;
    list.add(first).unwrap();
    list.add(cut(&a, 30, 40, CutReason::Filler)).unwrap();
    list.add(cut(&b, 10, 20, CutReason::Filler)).unwrap();
    let before = list.clone();
    assert_eq!(list.set_range(id, range(15, 35)), Err(CutError::Overlap));
    assert_eq!(
        list.add(cut(&a, 90, 110, CutReason::Pause)),
        Err(CutError::OutOfBounds)
    );
    assert_eq!(list, before);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]
    #[test]
    fn random_additions_preserve_cut_invariants(operations in prop::collection::vec((0usize..2,0i64..999,1i64..200,0u8..4),0..80)) {
        let sources=vec![source(0,1000),source(1,1000)]; let mut list=CutList::new(&sources).unwrap();
        for (index,start,length,protect) in operations {
            let ids=list.add(cut(&sources[index],start,(start+length).min(1000),CutReason::Filler)).unwrap();
            if let Some(id)=ids.first() {
                match protect {1=>list.set_status(*id,CutStatus::Undone).unwrap(),2=>list.set_status(*id,CutStatus::Approved).unwrap(),3=>list.set_locked(*id,true).unwrap(),_=>{}}
            }
            prop_assert!(list.validate().is_ok());
        }
    }
}

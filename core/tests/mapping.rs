mod common;
use common::*;
use proptest::prelude::*;
use ugli_core::{
    cutlist::{CutList, kept::kept_ranges, mapping::TimelineMap},
    model::cut::{CutReason, CutStatus},
    time::Time,
};

#[test]
fn mapping_handles_joins_endpoints_missing_sources_and_empty_edits() {
    let sources = vec![source(0, 100), source(1, 80)];
    let mut list = CutList::new(&sources).unwrap();
    list.add(cut(&sources[0], 20, 40, CutReason::Pause))
        .unwrap();
    list.add(cut(&sources[1], 0, 10, CutReason::Pause)).unwrap();
    for id in list.all().map(|c| c.id).collect::<Vec<_>>() {
        list.set_status(id, CutStatus::Approved).unwrap();
    }
    let map = TimelineMap::new(&sources, &list).unwrap();
    assert_eq!(map.duration(), Time(150));
    for t in 20..40 {
        assert_eq!(map.to_edited(sources[0].id, Time(t)).unwrap(), Time(20));
    }
    assert_eq!(
        map.to_original(Time(20)).unwrap(),
        Some((sources[0].id, Time(40)))
    );
    assert_eq!(
        map.to_original(Time(80)).unwrap(),
        Some((sources[1].id, Time(10)))
    );
    assert_eq!(
        map.to_original(Time(150)).unwrap(),
        Some((sources[1].id, Time(80)))
    );
    assert!(map.to_original(Time(151)).is_err());
    assert!(
        map.to_edited(ugli_core::model::SourceId::new(), Time(0))
            .is_err()
    );
    let mut empty = CutList::new(&sources).unwrap();
    for s in &sources {
        empty
            .add(cut(s, 0, s.duration.0, CutReason::Pause))
            .unwrap();
    }
    for id in empty.all().map(|c| c.id).collect::<Vec<_>>() {
        empty.set_status(id, CutStatus::Approved).unwrap();
    }
    let map = TimelineMap::new(&sources, &empty).unwrap();
    assert_eq!(map.duration(), Time::ZERO);
    assert_eq!(map.to_original(Time::ZERO).unwrap(), None);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]
    #[test]
    fn random_additions_preserve_cut_invariants_and_all_kept_round_trips(operations in prop::collection::vec((0usize..2,0i64..999,1i64..200,0u8..4),0..80)) {
        let sources=vec![source(0,1000),source(1,1000)]; let mut list=CutList::new(&sources).unwrap();
        for (index,start,length,protect) in operations {
            let ids=list.add(cut(&sources[index],start,(start+length).min(1000),CutReason::Filler)).unwrap();
            if let Some(id)=ids.first() {
                match protect {1=>list.set_status(*id,CutStatus::Undone).unwrap(),2=>list.set_status(*id,CutStatus::Approved).unwrap(),3=>list.set_locked(*id,true).unwrap(),_=>{}}
            }
            prop_assert!(list.validate().is_ok());
        }
        let map=TimelineMap::new(&sources,&list).unwrap();
        for kept in kept_ranges(&sources,&list).unwrap() {
            for t in [kept.range.start().0,(kept.range.start().0+kept.range.end().0)/2,kept.range.end().0-1] {
                let edited=map.to_edited(kept.source_id,Time(t)).unwrap();
                prop_assert_eq!(map.to_original(edited).unwrap(),Some((kept.source_id,Time(t))));
            }
        }
    }
}

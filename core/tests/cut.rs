mod common;
use common::*;
use ugli_core::model::cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus};

#[test]
fn cuts_default_to_unlocked_proposals_and_preserve_every_field() {
    let source = source(0, 100);
    let mut cut = Cut::new(
        source.id,
        range(5, 10),
        CutReason::PossibleFiller,
        CutOrigin::Ai,
        Confidence::Unsure,
    );
    assert_eq!(cut.status, CutStatus::Proposed);
    assert!(!cut.locked);
    assert!(!cut.user_edited);
    cut.note = Some("Hesitation".into());
    cut.prompt_version = Some("cuts_v1".into());
    let value = serde_json::to_value(&cut).unwrap();
    assert_eq!(value["reason"], "possible_filler");
    assert_eq!(serde_json::from_value::<Cut>(value).unwrap(), cut);
}

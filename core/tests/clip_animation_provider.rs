use serde_json::{Value, json};
use ugli_core::settings::animation::AnimationSession;
/// Explicit opt-in: uses the configured account with a synthetic, text-only direction.
#[test]
#[ignore = "requires UGLI_ANIMATION_LIVE_SETTINGS and an authenticated provider"]
fn live_model_builds_editable_motion_from_a_freeform_request() {
    let settings = std::env::var("UGLI_ANIMATION_LIVE_SETTINGS").unwrap();
    let session = AnimationSession::new(settings).unwrap();
    let brief = json!({"direction":"Animate a mint square traveling from left to right for six seconds. Use exactly one rectangle layer.","duration":6.0,"aspect":1.7778,"target":null,"moment":null,"has_image":false,"scene":null,"phase":"build","frame_time":null});
    let result = session.generate(brief.to_string(), None, None).unwrap();
    let reply: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(reply["status"], "built");
    let layer = &reply["scene"]["layers"][0];
    assert_eq!(layer["kind"], "rectangle");
    assert!(layer["keys"].as_array().unwrap().len() > 1);
}

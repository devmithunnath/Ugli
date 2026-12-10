//! One configured recipient and cancellation flag for a transient build/verify session.
use super::job_client::{Recipient, complete_with_frame};
use crate::{engine::EngineError, model::animation::Scene};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Region {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Build,
    Verify,
    Revise,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Brief {
    direction: String,
    duration: f64,
    aspect: f64,
    moment: Option<f64>,
    target: Option<Region>,
    has_image: bool,
    scene: Option<Scene>,
    phase: Phase,
    frame_time: Option<f64>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Built,
    Verified,
    NeedFrame,
    NeedPoint,
    NeedArea,
    NeedMoment,
    NeedImage,
    Unsupported,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    status: Status,
    message: String,
    scene: Option<Scene>,
}

fn failure(msg: impl Into<String>) -> EngineError {
    EngineError::Animation {
        message: msg.into(),
    }
}

#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct AnimationSession {
    verification_passes: std::sync::atomic::AtomicU8,
    who: Recipient,
    cancelled: AtomicBool,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl AnimationSession {
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn new(settings_directory: String) -> Result<Arc<Self>, EngineError> {
        let who = Recipient::load(settings_directory).map_err(failure)?;
        Ok(Arc::new(Self {
            verification_passes: Default::default(),
            who,
            cancelled: AtomicBool::new(false),
        }))
    }
    pub fn recipient_label(&self) -> String {
        self.who.label()
    }
    pub fn recipient_key(&self) -> String {
        self.who.key()
    }
    pub fn frame_grant_required(&self, requested: bool, grant: Option<String>) -> bool {
        requested && grant.as_deref() != Some(self.who.key().as_str())
    }
    pub fn final_verification_pending(&self) -> bool {
        self.verification_passes.load(Ordering::Acquire) >= 2
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn generate(
        &self,
        brief_json: String,
        thumbnail: Option<Vec<u8>>,
        frame_grant: Option<String>,
    ) -> Result<String, EngineError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(failure("Cancelled."));
        }
        if brief_json.len() > 800_000 {
            return Err(failure("The animation request is too large."));
        }
        let b: Brief =
            serde_json::from_str(&brief_json).map_err(|_| failure("Invalid clip request."))?;
        let has_frame = thumbnail.is_some();
        if has_frame && frame_grant.as_deref() != Some(&self.who.key()) {
            return Err(failure(
                "Allow sharing selected frames with this model first.",
            ));
        }
        let valid_time = |t: f64| t >= 0. && t < b.duration;
        if b.direction.trim().is_empty()
            || b.direction.len() > 8000
            || !b.duration.is_finite()
            || b.duration <= 0.
            || !(0.03..=32.0).contains(&b.aspect)
            || b.moment.is_some_and(|t| !valid_time(t))
            || b.frame_time.is_some() != has_frame
            || b.frame_time.is_some_and(|t| !valid_time(t))
            || b.target.as_ref().is_some_and(|p| {
                p.x < 0.
                    || p.y < 0.
                    || p.width < 0.
                    || p.height < 0.
                    || p.x + p.width > 1.000001
                    || p.y + p.height > 1.000001
            })
        {
            return Err(failure("The reference falls outside this clip."));
        }
        if let Some(s) = &b.scene {
            s.validate(b.duration, b.has_image)
                .map_err(|e| failure(e.to_string()))?;
        }
        let verify = matches!(b.phase, Phase::Verify);
        if verify && (!has_frame || b.scene.is_none()) {
            return Err(failure("Verification needs the rendered clip frame."));
        }
        // Build, two corrections and one final inspection per explicitly started session.
        let pass = if verify {
            self.verification_passes
                .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    (n < 3).then_some(n + 1)
                })
                .map_err(|_| failure("Start a new check to verify this preview again."))?
                + 1
        } else {
            self.verification_passes.store(0, Ordering::Release);
            0
        };
        let payload = serde_json::to_value(&b).map_err(|_| failure("Invalid request."))?;
        let result = complete_with_frame(
            &self.who,
            "clip_animation",
            INSTRUCTION,
            &payload,
            &schema(),
            &self.cancelled,
            thumbnail,
        )
        .map_err(failure)?;
        if self.cancelled.load(Ordering::Acquire) {
            return Err(failure("Cancelled."));
        }
        let reply: Reply = serde_json::from_value(result)
            .map_err(|_| failure("The model returned an invalid animation. Retry the request."))?;
        if reply.message.len() > 1200
            || (reply.status == Status::Built) != reply.scene.is_some()
            || (reply.status == Status::Verified && !verify)
        {
            return Err(failure("The model returned an incomplete animation."));
        }
        if pass == 3 && reply.status == Status::Built {
            return Ok(serde_json::json!({"status":"retry_verify","scene":null,"message":"The model could not verify this preview. Revise the request or retry the check."}).to_string());
        }
        if let Some(s) = &reply.scene {
            s.validate(b.duration, b.has_image)
                .map_err(|e| failure(e.to_string()))?;
        }
        serde_json::to_string(&reply).map_err(|_| failure("Invalid animation response."))
    }
}

const INSTRUCTION: &str = r#"You are a motion designer working only on the creator's selected clip. Follow direction. Build the requested original animation from editable text, filled polygons, strokes, rectangles, ellipses and an optional local image. Combine and animate primitives to depict subjects, scenes, diagrams, kinetic type or effects. Invent no unrelated edits. A rocket, for example, can have a polygon body, fins, porthole and animated flame. Use legible visuals proportional to the canvas. Do not execute code or seek external media.
Return status built with a complete scene. Layers are back to front. Each has a plain name, kind, text (empty except text), #RRGGBB color, width and height in canvas fractions, start/end in seconds relative to this clip, points in the layer's 0..1 box (at least three for polygon, two for line, otherwise empty), and one or more keyframes. Each key has at (0..1 fraction of layer lifetime, strictly increasing), x,y (canvas-normalized center measured from top left), scale (1 normal), clockwise rotation in degrees, opacity (0..1). End time is exclusive, no later than duration. For text, fit wording inside its box. A point target is at x,y; an area has width and height. Aim the tip of an arrow at the specified target.
For revisions preserve the rest of the submitted scene. If direction depends on recognizing footage, first return need_frame unless a selected frame is attached. For an unidentifiable target request need_point or need_area. Ask need_moment for a semantic transition with no marked event time; a single still cannot establish when an event occurred. Simple explicitly positioned graphics need no image. A logo requires the local image (need_image). For unrepresentable work e.g. following an unmeasured moving object, return unsupported and explain the limitation. Never present guessed tracking as observed. All questions have scene null.
On verify, the attached frame already contains the staged scene at frame_time. Inspect its requested alignment, legibility and clipping. If correct, return verified and scene null. If incorrect, return built and the complete corrected scene. Evaluate only what the supplied frame can show."#;

fn schema() -> Value {
    fn object(fields: &[(&str, Value)]) -> Value {
        let properties: serde_json::Map<String, Value> = fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        json!({"type":"object","properties":properties,"required":fields.iter().map(|(k,_)|k).collect::<Vec<_>>(),"additionalProperties":false})
    }
    let number = json!({"type":"number"});
    let string = json!({"type":"string"});
    let array = |v: Value| json!({"type":"array","items":v});
    let point = object(&[("x", number.clone()), ("y", number.clone())]);
    let key =
        object(&["at", "x", "y", "scale", "rotation", "opacity"].map(|k| (k, number.clone())));
    let layer = object(&[
        ("name", string.clone()),
        (
            "kind",
            json!({"type":"string","enum":["rectangle","ellipse","polygon","line","text","image"]}),
        ),
        ("text", string.clone()),
        ("color", string.clone()),
        ("width", number.clone()),
        ("height", number.clone()),
        ("start", number.clone()),
        ("end", number),
        ("points", array(point)),
        ("keys", array(key)),
    ]);
    let scene = object(&[("title", string.clone()), ("layers", array(layer))]);
    object(&[
        (
            "status",
            json!({"type":"string","enum":["built","verified","need_frame","need_point","need_area","need_moment","need_image","unsupported"]}),
        ),
        ("message", string),
        ("scene", json!({"anyOf":[scene,{"type":"null"}]})),
    ])
}

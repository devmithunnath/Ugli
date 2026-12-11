use chrono::Utc;
use std::{fs, path::PathBuf, sync::Arc};
use ugli_core::{
    captions::{
        jobs::{self, Job, Window},
        planner::rulebook_signature,
    },
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{
        SourceId,
        piece::PieceAddress,
        project::Project,
        source::{Fingerprint, Source},
        word::Word,
    },
    project::{Document, save},
    rulebook::Rulebook,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
};
use uuid::Uuid;

struct NoopListener;
impl EngineListener for NoopListener {
    fn on_event(&self, _batch: EngineEventBatch) {}
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-agt04-rulebook-{}", Uuid::now_v7()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture_doc() -> Document {
    let mut project = Project::new("Rulebook Test".into(), "default".into());
    let sid = SourceId::new();
    let duration = Time(FLICKS_PER_SECOND * 10);
    project
        .add_source(Source {
            id: sid,
            order: 0,
            path: std::env::temp_dir().join("ugli-rulebook-fixture.mp4"),
            file_fingerprint: Fingerprint {
                size_bytes: 1024,
                modified_at: Utc::now(),
                duration,
            },
            duration,
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 1920,
            height: 1080,
            display_width: 1920,
            display_height: 1080,
            rotation_degrees: 0,
            mirrored: false,
            pixel_aspect_num: 1,
            pixel_aspect_den: 1,
            is_hdr: false,
            orientation_warning: None,
            framing: Default::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        })
        .unwrap();
    let mut doc = Document::empty(project);
    doc.words.push(Word::new(
        "Hello".into(),
        TimeRange::new(Time(0), Time(FLICKS_PER_SECOND)).unwrap(),
        sid,
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    ));
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    doc
}

#[test]
fn rulebook_ai_rules_and_target_length_flow_into_cut_review_agent_prompt_and_signatures() {
    let dir = TempDir::new();
    let pkg = dir.path().join("Rules.ugli");
    let rules_dir = dir.path().join("app-support");
    fs::create_dir_all(&rules_dir).unwrap();
    save(&pkg, &fixture_doc()).unwrap();

    let engine = Engine::open_project(
        dir.path().to_string_lossy().into_owned(),
        pkg.to_string_lossy().into_owned(),
        Arc::new(NoopListener),
    )
    .unwrap();
    engine
        .configure_rulebook(rules_dir.to_string_lossy().into_owned())
        .unwrap();

    let initial = engine.active_rulebook().unwrap();
    let sig_before = rulebook_signature(&initial);

    let updated = Rulebook {
        ai_rules: "Never cut my live code demos. Keep intros punchy.".into(),
        target_length_flicks: Some(90 * FLICKS_PER_SECOND),
        ..initial
    };
    let saved = engine.save_rulebook(updated).unwrap();
    assert_eq!(
        saved.ai_rules,
        "Never cut my live code demos. Keep intros punchy."
    );
    assert_eq!(saved.target_length_flicks, Some(90 * FLICKS_PER_SECOND));

    let reloaded = engine.active_rulebook().unwrap();
    assert_eq!(reloaded, saved);
    let sig_after = rulebook_signature(&reloaded);
    assert_ne!(sig_before, sig_after);

    // Verify both CutReview and AgentPrompt windows receive creatorRules, targetLengthSec, and prompt instructions.
    for job in [Job::CutReview, Job::AgentPrompt] {
        let mut win = Window {
            replace_edited: None,
            job,
            lang: String::new(),
            data: serde_json::json!({}),
        };
        jobs::attach_rulebook(&mut win, &reloaded);
        assert_eq!(
            win.data["creatorRules"],
            "Never cut my live code demos. Keep intros punchy."
        );
        assert_eq!(win.data["targetLengthSec"], 90.0);
        assert_eq!(win.data["rulebookSig"], sig_after);

        let instr = jobs::instruction_with_window(&win);
        assert!(instr.contains("Never cut my live code demos. Keep intros punchy."));
        assert!(instr.contains("90 seconds"));
    }

    // Non-editorial jobs (e.g. Translate) must NOT receive cut-editing ai_rules.
    let mut tr = Window {
        replace_edited: None,
        job: Job::Translate,
        lang: "es".into(),
        data: serde_json::json!({}),
    };
    jobs::attach_rulebook(&mut tr, &reloaded);
    assert!(tr.data.get("creatorRules").is_none());
    assert!(!jobs::instruction_with_window(&tr).contains("CREATOR ALWAYS-REMEMBER RULES"));
}

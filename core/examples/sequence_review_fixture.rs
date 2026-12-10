//! Privacy-safe review fixture. Supply generated media only. No speech-service claim.
//! Usage: sequence_review_fixture RESOURCES OUTPUT.roughcut GENERATED.mov ...
use ugli_core::{
    media::locate::MediaTools,
    model::{
        cut::{Confidence, Cut, CutOrigin, CutReason},
        piece::PieceAddress,
        project::Project,
        word::{Sentence, Word},
    },
    project::{self, Checkpoint, Document},
    time::{FLICKS_PER_SECOND as FPS, Time, TimeRange},
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let empty = args.len() == 4 && args[3] == "--empty";
    let single = args.len() == 5 && args[3] == "--single-kept-clip";
    if !empty && args.len() < 5 {
        return Err("Expected resources, package, and --empty, --single-kept-clip FILE, or two generated recordings".into());
    }
    let inputs = if empty || single {
        &args[4..]
    } else {
        &args[3..]
    };
    let tools = MediaTools::locate(&std::path::Path::new(&args[1]).canonicalize()?, None)?;
    let mut project = Project::new("Generated sequence review".into(), "natural".into());
    for (order, path) in inputs.iter().enumerate() {
        project.add_source(
            tools
                .probe(std::path::Path::new(path), order.try_into()?)?
                .source,
        )?;
    }
    let mut document = Document::empty(project);
    for source in document.project.sources() {
        document.checkpoints.push(Checkpoint {
            source_id: source.id,
            complete: true,
            ready_through_flicks: source.duration.0,
            pieces: vec![],
            results: vec![],
        });
        if single {
            continue;
        }
        let piece = PieceAddress {
            source_order: source.order,
            index: 0,
        };
        let first = document.words.len();
        for (index, text) in [
            "This",
            "generated",
            "recording",
            "demonstrates",
            "sequence",
            "review.",
        ]
        .iter()
        .enumerate()
        {
            let start = FPS * 8 / 10 + index as i64 * FPS / 2;
            document.words.push(Word::new(
                (*text).into(),
                TimeRange::new(Time(start), Time(start + FPS * 4 / 10))?,
                source.id,
                piece,
            ));
        }
        document.sentences.push(Sentence::from_words(
            document.sentences.len() as u32 + 1,
            &document.words,
            first,
            document.words.len(),
        )?);
        for (start, end, reason, note) in [
            (
                0.8,
                4.7,
                CutReason::Retake,
                "Repeated line — the later take at 4.8–7.9s is kept.",
            ),
            (
                9.5,
                12.2,
                CutReason::Pause,
                "Long pause — keep a natural gap between takes.",
            ),
        ] {
            let mut cut = Cut::new(
                source.id,
                TimeRange::new(
                    Time((start * FPS as f64) as i64),
                    Time((end * FPS as f64) as i64),
                )?,
                reason,
                CutOrigin::Rule,
                Confidence::Unsure,
            );
            cut.note = Some(note.into());
            document.cuts.add(cut)?;
        }
    }
    project::save(std::path::Path::new(&args[2]), &document)?;
    Ok(())
}

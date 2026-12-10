//! Generates a disposable QA project, with one deterministic frame-aligned cut per recording.
//! Usage: export_fixture RESOURCES OUTPUT.roughcut SOURCE.mov [SOURCE.mov ...]
use ugli_core::{
    cutlist::CutList,
    media::locate::MediaTools,
    model::{
        cut::{Confidence, Cut, CutOrigin, CutReason},
        project::Project,
    },
    project::{self, Document},
    time::{Time, TimeRange},
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        return Err("expected RESOURCES OUTPUT.roughcut SOURCE [SOURCE ...]".into());
    }
    let tools = MediaTools::locate(&std::path::Path::new(&a[1]).canonicalize()?, None)?;
    let mut project = Project::new("Generated export QA".into(), "natural".into());
    for (order, path) in a[3..].iter().enumerate() {
        project.add_source(
            tools
                .probe(std::path::Path::new(path), order.try_into()?)?
                .source,
        )?;
    }
    let mut cuts = CutList::new(project.sources())?;
    for source in project.sources() {
        let start = Time(source.duration.0 / 4).floor_to_frame(source.frame_rate)?;
        let end = Time(source.duration.0 / 2).floor_to_frame(source.frame_rate)?;
        cuts.add(Cut::new(
            source.id,
            TimeRange::new(start, end)?,
            CutReason::Pause,
            CutOrigin::User,
            Confidence::Sure,
        ))?;
    }
    let mut document = Document::empty(project);
    document.cuts = cuts;
    project::save(std::path::Path::new(&a[2]), &document)?;
    Ok(())
}

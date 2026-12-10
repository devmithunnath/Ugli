//! Read-only developer check. Prints timing/format metadata, never transcript text.
use std::{path::PathBuf, time::Instant};
use ugli_core::{
    audio::{
        cache::ProjectCache,
        extract::{Cancellation, ExtractOptions},
    },
    media::locate::MediaTools,
    model::ProjectId,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let resources = PathBuf::from(
        args.next()
            .ok_or("Supply Resources, cache base and videos")?,
    )
    .canonicalize()?;
    let cache_base = PathBuf::from(args.next().ok_or("Supply cache base")?).canonicalize()?;
    let paths: Vec<_> = args.map(PathBuf::from).collect();
    if paths.is_empty() {
        return Err("Supply at least one video".into());
    }
    let tools = MediaTools::locate(&resources, None)?;
    let sources = tools
        .probe_batch(&paths)
        .into_iter()
        .map(|result| result.map(|media| media.source))
        .collect::<Result<Vec<_>, _>>()?;
    let cache = ProjectCache::new(&cache_base, ProjectId::new())?;
    let started = Instant::now();
    let results = tools.extract_audio_batch(
        &sources,
        &cache,
        ExtractOptions::default(),
        &Cancellation::default(),
    );
    for (source, result) in sources.iter().zip(results) {
        let audio = result?;
        println!(
            "{}",
            serde_json::json!({"duration_flicks":source.duration.0,"audio_duration_flicks":audio.pcm.duration().0,
            "error_flicks":audio.pcm.duration().0.abs_diff(source.duration.0),"one_frame_flicks":source.frame_rate.frame_duration().0,
            "sample_rate":audio.pcm.sample_rate,"samples":audio.pcm.samples,"reused":audio.reused})
        );
    }
    println!(
        "{}",
        serde_json::json!({"batch_count":sources.len(),"batch_ms":started.elapsed().as_millis()})
    );
    let started = Instant::now();
    let reused = tools.extract_audio_batch(
        &sources,
        &cache,
        ExtractOptions::default(),
        &Cancellation::default(),
    );
    assert!(
        reused
            .iter()
            .all(|result| result.as_ref().is_ok_and(|audio| audio.reused))
    );
    println!(
        "{}",
        serde_json::json!({"cache_hit_count":reused.len(),"cache_hit_ms":started.elapsed().as_millis()})
    );
    Ok(())
}

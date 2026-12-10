//! Developer check: cargo run --example probe-media -- <Resources> <clip>...
//! Prints metadata only; never emits full source paths or raw tool output.
use std::{path::PathBuf, time::Instant};
use ugli_core::media::locate::MediaTools;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let resources = PathBuf::from(
        args.next()
            .ok_or("Supply app Resources directory and videos")?,
    )
    .canonicalize()?;
    let paths: Vec<_> = args.map(PathBuf::from).collect();
    let tools = MediaTools::locate(&resources, None)?;
    for path in &paths {
        let start = Instant::now();
        let result = tools.probe(path, 0);
        let elapsed = start.elapsed().as_millis();
        match result {
            Ok(media) => println!(
                "{}",
                serde_json::json!({"name":path.file_name().unwrap_or_default().to_string_lossy(),
                "duration_flicks":media.source.duration.0,"fps_num":media.source.frame_rate.numerator(),"fps_den":media.source.frame_rate.denominator(),
                "width":media.source.width,"height":media.source.height,"has_audio":media.source.has_audio,
                "video_codec":media.video_codec,"creation_time":media.source.creation_time,"probe_ms":elapsed})
            ),
            Err(error) => println!(
                "{}",
                serde_json::json!({"name":path.file_name().unwrap_or_default().to_string_lossy(),"error":error.to_string(),"probe_ms":elapsed})
            ),
        }
    }
    let start = Instant::now();
    let results = tools.probe_batch(&paths);
    println!(
        "{}",
        serde_json::json!({"batch_count":results.len(),"successes":results.iter().filter(|r|r.is_ok()).count(),"batch_ms":start.elapsed().as_millis()})
    );
    Ok(())
}

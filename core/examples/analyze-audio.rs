//! Local diagnostic; reports aggregate measurements, never audio or transcript.
use std::{path::Path, time::Instant};
use ugli_core::audio::{
    extract::Cancellation,
    silence::{SilenceOptions, detect},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for path in std::env::args().skip(1) {
        let start = Instant::now();
        let map = detect(
            Path::new(&path),
            SilenceOptions::default(),
            &Cancellation::default(),
        )?;
        println!(
            "{}",
            serde_json::json!({
                "duration_seconds": map.duration.as_seconds_f64(),
                "windows": map.loudness_dbfs.len(), "silences": map.ranges.len(),
                "speech_level_dbfs": map.speech_level_dbfs, "analysis_ms": start.elapsed().as_millis()
            })
        );
    }
    Ok(())
}

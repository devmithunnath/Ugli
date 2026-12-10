//! Read-only local regression diagnostic. Reports geometry, never transcript text.
use serde::Deserialize;
use std::{fs, path::Path};
use ugli_core::{
    audio::{
        extract::Cancellation,
        silence::{SilenceOptions, detect},
    },
    media::locate::MediaTools,
    model::{piece::PieceAddress, word::Word},
    rules::{self, Rules},
    time::{Time, TimeRange},
};
#[derive(Deserialize)]
struct TimedWord {
    text: String,
    start: f64,
    end: f64,
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 5 {
        return Err("Supply Resources, video, prepared WAV and timed-word JSON".into());
    }
    let tools = MediaTools::locate(Path::new(&args[1]), None)?;
    let source = tools.probe(Path::new(&args[2]), 0)?.source;
    let audio = detect(
        Path::new(&args[3]),
        SilenceOptions::default(),
        &Cancellation::default(),
    )?;
    let timed: Vec<TimedWord> = serde_json::from_slice(&fs::read(&args[4])?)?;
    let words: Vec<_> = timed
        .into_iter()
        .map(|w| {
            Ok(Word::new(
                w.text,
                TimeRange::new(
                    Time::from_seconds_f64(w.start)?,
                    Time::from_seconds_f64(w.end)?,
                )?,
                source.id,
                PieceAddress {
                    source_order: 0,
                    index: 0,
                },
            ))
        })
        .collect::<Result<_, Box<dyn std::error::Error>>>()?;
    let rules = Rules::default();
    let mut cuts = rules::pauses_with_words(&source, &audio, &rules, &words);
    cuts.extend(rules::fillers_with_audio(
        &source,
        &words,
        &rules,
        Some(&audio),
    ));
    let transcript =
        ugli_core::transcribe::sentences::build(std::slice::from_ref(&source), &words, &[])?;
    cuts.extend(rules::retakes::suggest(
        &source,
        &transcript.words,
        &transcript.sentences,
        &rules,
        Some(&audio),
    ));
    println!(
        "{}",
        serde_json::json!({"audio_candidates":audio.ranges.len(), "words":words.len(),
        "cuts":cuts.iter().map(|c| serde_json::json!({"reason":c.reason,"start":c.range.start().as_seconds_f64(),
            "end":c.range.end().as_seconds_f64()})).collect::<Vec<_>>()})
    );
    Ok(())
}

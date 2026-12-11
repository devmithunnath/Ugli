//! FCPXML 1.10 with exact flick rationals and the same kept ranges as preview.
use super::{ExportError, timecode};
use crate::{
    cutlist::{CutList, kept::kept_ranges},
    media::probe::ProbedMedia,
    model::{cut::CutReason, source::Source},
    time::{FLICKS_PER_SECOND, Time},
};
use std::{collections::BTreeMap, fmt::Write};

pub struct Rendered {
    pub xml: String,
    pub duration: Time,
    pub clip_count: u32,
}
struct Clip {
    source: usize,
    start: Time,
    duration: Time,
    offset: Time,
    markers: Vec<(Time, String)>,
}

/// Only display text uses decimal seconds. Every XML time attribute is integer/rational.
pub fn rational(time: Time) -> String {
    let mut a = time.0.unsigned_abs();
    let mut b = FLICKS_PER_SECOND as u64;
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let divisor = a as i64;
    let n = time.0 / divisor;
    let d = FLICKS_PER_SECOND / divisor;
    if d == 1 {
        format!("{n}s")
    } else {
        format!("{n}/{d}s")
    }
}
fn escape(text: &str) -> String {
    let mut value = String::new();
    for c in text.chars() {
        match c {
            '&' => value.push_str("&amp;"),
            '<' => value.push_str("&lt;"),
            '>' => value.push_str("&gt;"),
            '"' => value.push_str("&quot;"),
            '\'' => value.push_str("&apos;"),
            '\n' => value.push_str("&#10;"),
            '\r' => value.push_str("&#13;"),
            '\t' => value.push_str("&#9;"),
            c if (c as u32) >= 0x20 && c != '\u{fffe}' && c != '\u{ffff}' => value.push(c),
            _ => value.push('\u{fffd}'),
        }
    }
    value
}
#[cfg(windows)]
fn url(source: &Source) -> Result<String, ExportError> {
    let url = reqwest::Url::from_file_path(dunce::simplified(&source.path))
        .map_err(|()| ExportError::InvalidMetadata)?;
    Ok(url.as_str().replace('&', "%26"))
}

#[cfg(not(windows))]
fn url(source: &Source) -> Result<String, ExportError> {
    let path = source.path.to_str().ok_or(ExportError::InvalidMetadata)?;
    let mut result = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            result.push(char::from(byte));
        } else {
            write!(result, "%{byte:02X}").expect("string");
        }
    }
    Ok(result)
}
fn reason(reason: CutReason) -> &'static str {
    match reason {
        CutReason::Pause => "pause",
        CutReason::Filler => "filler",
        CutReason::PossibleFiller => "possible filler",
        CutReason::Retake => "retake",
        CutReason::Repeated => "repeated idea",
        CutReason::OffTopic => "off-topic",
    }
}

pub fn render(
    name: &str,
    sources: &[Source],
    cuts: &CutList,
    metadata: &[ProbedMedia],
) -> Result<Rendered, ExportError> {
    if sources.is_empty() {
        return Err(ExportError::EmptyProject);
    }
    if sources.len() != metadata.len() {
        return Err(ExportError::InvalidMetadata);
    }
    let kept = kept_ranges(sources, cuts).map_err(|_| ExportError::InvalidEdit)?;
    render_with_kept(name, sources, cuts, metadata, &kept)
}

pub fn render_project(
    project: &crate::model::project::Project,
    cuts: &CutList,
    metadata: &[ProbedMedia],
) -> Result<Rendered, ExportError> {
    let sources = project.sources();
    if sources.is_empty() {
        return Err(ExportError::EmptyProject);
    }
    if sources.len() != metadata.len() {
        return Err(ExportError::InvalidMetadata);
    }
    let kept = crate::cutlist::kept::kept_ranges_for_project(project, cuts)
        .map_err(|_| ExportError::InvalidEdit)?;
    render_with_kept(&project.name, sources, cuts, metadata, &kept)
}

fn render_with_kept(
    name: &str,
    sources: &[Source],
    cuts: &CutList,
    metadata: &[ProbedMedia],
    kept: &[crate::cutlist::kept::KeptRange],
) -> Result<Rendered, ExportError> {
    if sources.is_empty() {
        return Err(ExportError::EmptyProject);
    }
    if sources.len() != metadata.len() {
        return Err(ExportError::InvalidMetadata);
    }
    cuts.validate_sources(sources)
        .map_err(|_| ExportError::InvalidEdit)?;
    let starts = sources
        .iter()
        .zip(metadata)
        .map(|(source, media)| timecode::parse(media.timecode.as_deref(), source.frame_rate))
        .collect::<Result<Vec<_>, _>>()?;
    for (source, start) in sources.iter().zip(&starts) {
        start
            .checked_add(source.duration)
            .map_err(|_| ExportError::InvalidMetadata)?;
    }
    if kept.is_empty() {
        return Err(ExportError::NoKeptFootage);
    }
    let mut clips = Vec::new();
    let mut duration = Time::ZERO;
    for range in kept {
        let source = sources
            .iter()
            .position(|s| s.id == range.source_id)
            .ok_or(ExportError::InvalidEdit)?;
        clips.push(Clip {
            source,
            start: starts[source]
                .checked_add(range.range.start())
                .map_err(|_| ExportError::InvalidEdit)?,
            duration: range.range.duration(),
            offset: duration,
            markers: vec![],
        });
        duration = duration
            .checked_add(range.range.duration())
            .map_err(|_| ExportError::InvalidEdit)?;
    }
    // Map all removals to their join in the edited timeline, including fully removed sources.
    let mut markers = BTreeMap::<Time, Vec<String>>::new();
    let mut prior = Time::ZERO;
    for source in sources {
        if cuts.excluded_sources().contains(&source.id) {
            continue;
        }
        for cut in cuts
            .for_source(source.id)
            .iter()
            .filter(|c| c.removes_footage())
        {
            let before = kept
                .iter()
                .filter(|k| k.source_id == source.id && k.range.end() <= cut.range.start())
                .try_fold(Time::ZERO, |sum, k| sum.checked_add(k.range.duration()))
                .map_err(|_| ExportError::InvalidEdit)?;
            let offset = prior
                .checked_add(before)
                .map_err(|_| ExportError::InvalidEdit)?;
            let value = format!(
                "removed: {} ({:.3}s)",
                reason(cut.reason),
                cut.range.duration().as_seconds_f64()
            );
            markers.entry(offset).or_default().push(value);
        }
        prior = kept
            .iter()
            .filter(|k| k.source_id == source.id)
            .try_fold(prior, |sum, k| sum.checked_add(k.range.duration()))
            .map_err(|_| ExportError::InvalidEdit)?;
    }
    for (offset, values) in markers {
        // A final removal has no following clip. Keep its explanation on the final retained frame.
        let index = clips
            .iter()
            .position(|c| c.offset == offset)
            .unwrap_or(clips.len() - 1);
        let clip = &mut clips[index];
        let position = if offset == duration {
            Time(
                clip.start.0 + clip.duration.0
                    - sources[clip.source]
                        .frame_rate
                        .frame_duration()
                        .0
                        .min(clip.duration.0),
            )
        } else {
            clip.start
        };
        clip.markers.push((position, values.join("; ")));
    }
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE fcpxml>\n<fcpxml version=\"1.10\">\n  <resources>\n",
    );
    for (i, (source, media)) in sources.iter().zip(metadata).enumerate() {
        let id = i + 1;
        writeln!(
            xml,
            "    <format id=\"r{id}\" frameDuration=\"{}\" width=\"{}\" height=\"{}\"/>",
            rational(source.frame_rate.frame_duration()),
            source.width,
            source.height
        )
        .expect("string");
        let filename = escape(
            source
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or(ExportError::InvalidMetadata)?,
        );
        write!(xml, "    <asset id=\"a{id}\" name=\"{filename}\" start=\"{}\" duration=\"{}\" hasVideo=\"1\" hasAudio=\"{}\" format=\"r{id}\"", rational(starts[i]), rational(source.duration), u8::from(source.has_audio)).expect("string");
        if source.has_audio {
            if media.audio_tracks == 0 {
                return Err(ExportError::InvalidMetadata);
            }
            write!(xml, " audioSources=\"{}\"", media.audio_tracks).expect("string");
            // These values may be omitted when unknown; never invent channel counts or rates.
            if let Some(channels) = media.audio_channels.filter(|_| media.audio_tracks == 1) {
                write!(xml, " audioChannels=\"{channels}\"").expect("string");
            }
            if let Some(rate) = media.audio_sample_rate {
                write!(xml, " audioRate=\"{rate}\"").expect("string");
            }
        }
        writeln!(
            xml,
            ">\n      <media-rep kind=\"original-media\" src=\"{}\"/>\n    </asset>",
            escape(&url(source)?)
        )
        .expect("string");
    }
    writeln!(xml, "  </resources>\n  <library>\n    <event name=\"Ugli\">\n      <project name=\"{} – rough cut\">\n        <sequence format=\"r{}\" duration=\"{}\" tcStart=\"0s\" tcFormat=\"NDF\">\n          <spine>", escape(name), sources.iter().position(|s| !cuts.excluded_sources().contains(&s.id)).ok_or(ExportError::NoKeptFootage)? + 1, rational(duration)).expect("string");
    for clip in &clips {
        let id = clip.source + 1;
        writeln!(xml, "            <asset-clip ref=\"a{id}\" format=\"r{id}\" offset=\"{}\" start=\"{}\" duration=\"{}\" audioRole=\"dialogue\">", rational(clip.offset), rational(clip.start), rational(clip.duration)).expect("string");
        for (start, value) in &clip.markers {
            writeln!(
                xml,
                "              <marker start=\"{}\" duration=\"{}\" value=\"{}\"/>",
                rational(*start),
                rational(Time(
                    sources[clip.source]
                        .frame_rate
                        .frame_duration()
                        .0
                        .min(clip.duration.0)
                )),
                escape(value)
            )
            .expect("string");
        }
        writeln!(xml, "            </asset-clip>").expect("string");
    }
    xml.push_str("          </spine>\n        </sequence>\n      </project>\n    </event>\n  </library>\n</fcpxml>\n");
    Ok(Rendered {
        xml,
        duration,
        clip_count: clips
            .len()
            .try_into()
            .map_err(|_| ExportError::InvalidEdit)?,
    })
}

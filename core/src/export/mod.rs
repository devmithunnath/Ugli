//! Export captures one committed document; validation and disk work stay off the state actor.
pub mod fcpxml;
pub mod movie;
pub mod presets;
pub mod runner;
pub mod timecode;
pub(crate) mod write;

use crate::{
    media::{locate::MediaTools, probe::ProbedMedia},
    project::Document,
};
use std::{path::Path, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "ffi", derive(uniffi::Error))]
pub enum ExportError {
    #[error("Import a recording before exporting.")]
    EmptyProject,
    #[error("All footage is cut. Restore a section before exporting.")]
    NoKeptFootage,
    #[error("A recording moved or changed. Locate the original recordings before exporting.")]
    MediaUnavailable,
    #[error("A recording's timecode or audio metadata could not be exported safely.")]
    InvalidMetadata,
    #[error("The current edit could not be exported. Reopen the project and try again.")]
    InvalidEdit,
    #[error(
        "Choose a local export file with the selected format and a different name from your original media."
    )]
    UnsafeDestination,
    #[error(
        "That export already exists. Choose another filename or confirm replacing it in the Save dialog."
    )]
    AlreadyExists,
    #[error(
        "The export could not be saved. Check free space and folder permissions, then choose another location."
    )]
    WriteFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ExportSummary {
    pub project_name: String,
    pub revision: u64,
    pub duration_flicks: i64,
    pub source_count: u32,
    pub clip_count: u32,
    pub unreviewed_count: u32,
    pub incomplete_analysis: bool,
    pub sequence_fps_numerator: u32,
    pub sequence_fps_denominator: u32,
    pub mixed_frame_rates: bool,
    pub variable_frame_rate: bool,
}

#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct PreparedExport {
    xml: String,
    sources: Vec<crate::model::source::Source>,
    summary: ExportSummary,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
impl PreparedExport {
    pub fn summary(&self) -> ExportSummary {
        self.summary.clone()
    }
    /// `replace_existing` is supplied only after the host's native overwrite confirmation.
    pub fn write(&self, path: String, replace_existing: bool) -> Result<(), ExportError> {
        if self
            .sources
            .iter()
            .any(|s| !crate::project::relink::available(s))
        {
            return Err(ExportError::MediaUnavailable);
        }
        write::atomic(
            Path::new(&path),
            self.xml.as_bytes(),
            &self.sources,
            replace_existing,
            "fcpxml",
        )
    }
}

pub fn prepare(
    document: &Document,
    revision: u64,
    resources: &Path,
) -> Result<Arc<PreparedExport>, ExportError> {
    let sources = document.project.sources();
    if sources.is_empty() {
        return Err(ExportError::EmptyProject);
    }
    let tools = MediaTools::locate(resources, None).map_err(|_| ExportError::MediaUnavailable)?;
    let metadata = sources
        .iter()
        .map(|source| {
            if !crate::project::relink::available(source) {
                return Err(ExportError::MediaUnavailable);
            }
            let media = tools
                .probe(&source.path, source.order)
                .map_err(|_| ExportError::MediaUnavailable)?;
            if media.source.file_fingerprint != source.file_fingerprint
                || media.source.frame_rate != source.frame_rate
            {
                return Err(ExportError::MediaUnavailable);
            }
            Ok(media)
        })
        .collect::<Result<Vec<ProbedMedia>, ExportError>>()?;
    let rendered = fcpxml::render_project(&document.project, &document.cuts, &metadata)?;
    Ok(Arc::new(PreparedExport {
        xml: rendered.xml,
        sources: sources.to_vec(),
        summary: delivery_summary(document, revision, rendered.duration.0, rendered.clip_count)?,
    }))
}

pub(crate) fn delivery_summary(
    document: &Document,
    revision: u64,
    duration: i64,
    clips: u32,
) -> Result<ExportSummary, ExportError> {
    if document.project.sources().is_empty() {
        return Err(ExportError::EmptyProject);
    }
    if clips == 0 {
        return Err(ExportError::NoKeptFootage);
    }
    let sources = document.project.sources();
    let included: Vec<_> = sources
        .iter()
        .filter(|s| !document.cuts.excluded_sources().contains(&s.id))
        .collect();
    let first = included.first().ok_or(ExportError::NoKeptFootage)?;
    Ok(ExportSummary {
        project_name: document.project.name.clone(),
        revision,
        duration_flicks: duration,
        source_count: included
            .len()
            .try_into()
            .map_err(|_| ExportError::InvalidEdit)?,
        clip_count: clips,
        unreviewed_count: included
            .iter()
            .flat_map(|s| document.cuts.for_source(s.id))
            .filter(|c| c.status == crate::model::cut::CutStatus::Proposed)
            .count()
            .try_into()
            .map_err(|_| ExportError::InvalidEdit)?,
        incomplete_analysis: included.iter().any(|s| {
            !document
                .checkpoints
                .iter()
                .any(|c| c.source_id == s.id && c.complete)
        }),
        sequence_fps_numerator: first.frame_rate.numerator(),
        sequence_fps_denominator: first.frame_rate.denominator(),
        mixed_frame_rates: included
            .iter()
            .any(|s| s.frame_rate.frame_duration() != first.frame_rate.frame_duration()),
        variable_frame_rate: included.iter().any(|s| s.variable_frame_rate),
    })
}

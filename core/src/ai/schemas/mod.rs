//! Versioned advisory output shapes. Parsing is not permission to edit a project.
use super::provider::{AiError, ResponseProblem};
use crate::model::cut::{Confidence, CutReason};
use serde::Deserialize;
use std::fmt;

pub const CUT_ANALYSIS_VERSION: &str = "cut_analysis_v1";
pub const CUT_ANALYSIS_PROMPT: &str = include_str!("../../../../prompts/cut_analysis_v1.md");
pub const CUT_ANALYSIS_SCHEMA: &str = include_str!("cut_analysis_v1.json");
pub const MAX_DECISIONS: usize = 4096;
pub const MAX_ANALYSIS_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisReason {
    Retake,
    Repeated,
    OffTopic,
}
impl AnalysisReason {
    pub fn cut_reason(self) -> CutReason {
        match self {
            Self::Retake => CutReason::Retake,
            Self::Repeated => CutReason::Repeated,
            Self::OffTopic => CutReason::OffTopic,
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Cut,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOutput {
    decisions: Vec<RawDecision>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDecision {
    n: u32,
    action: Action,
    reason: AnalysisReason,
    confidence: Confidence,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    kept_sentence: Option<u32>,
}

/// Shape-valid only. AIC-03 must still check ownership, protected state and duplicates.
#[derive(Clone, PartialEq, Eq)]
pub struct AnalysisDecision {
    sentence: u32,
    reason: AnalysisReason,
    confidence: Confidence,
    note: Option<String>,
    kept_sentence: Option<u32>,
}
impl AnalysisDecision {
    pub fn sentence(&self) -> u32 {
        self.sentence
    }
    pub fn reason(&self) -> AnalysisReason {
        self.reason
    }
    pub fn confidence(&self) -> Confidence {
        self.confidence
    }
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }
    pub fn kept_sentence(&self) -> Option<u32> {
        self.kept_sentence
    }
    pub(crate) fn clear_kept_sentence(&mut self) {
        self.kept_sentence = None;
    }
    pub fn prompt_version(&self) -> &'static str {
        CUT_ANALYSIS_VERSION
    }
}
impl fmt::Debug for AnalysisDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnalysisDecision")
            .field("sentence", &self.sentence)
            .field("reason", &self.reason)
            .field("confidence", &self.confidence)
            .field("has_note", &self.note.is_some())
            .field("kept_sentence", &self.kept_sentence)
            .finish()
    }
}

/// Parse the exact schema shape. Never extracts JSON from Markdown or trailing prose.
/// Errors contain a fixed reason code, never raw provider output or a parser excerpt.
pub fn parse_cut_analysis(text: &str) -> Result<Vec<AnalysisDecision>, AiError> {
    if text.len() > MAX_ANALYSIS_BYTES {
        return Err(AiError::InvalidResponse(ResponseProblem::TooLarge));
    }
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| AiError::InvalidResponse(ResponseProblem::InvalidJson))?;
    // A present null is not the schema's optional string/integer. Missing fields are allowed.
    if value
        .get("decisions")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("note").is_some_and(serde_json::Value::is_null)
                    || item
                        .get("kept_sentence")
                        .is_some_and(serde_json::Value::is_null)
            })
        })
    {
        return Err(AiError::InvalidResponse(ResponseProblem::UnexpectedShape));
    }
    // Deserialize the original bytes, not Value: Value would erase duplicate keys.
    // Ambiguous repeated fields must be rejected rather than silently taking the last one.
    let output: RawOutput = serde_json::from_str(text)
        .map_err(|_| AiError::InvalidResponse(ResponseProblem::UnexpectedShape))?;
    if output.decisions.len() > MAX_DECISIONS {
        return Err(AiError::InvalidResponse(ResponseProblem::TooLarge));
    }
    output
        .decisions
        .into_iter()
        .map(|decision| {
            let Action::Cut = decision.action;
            if decision.n == 0
                || decision.kept_sentence == Some(0)
                || decision.note.as_ref().is_some_and(|note| {
                    note.chars().count() > 120 || note.chars().any(char::is_control)
                })
            {
                return Err(AiError::InvalidResponse(ResponseProblem::UnexpectedShape));
            }
            Ok(AnalysisDecision {
                sentence: decision.n,
                reason: decision.reason,
                confidence: decision.confidence,
                note: decision.note.filter(|note| !note.trim().is_empty()),
                kept_sentence: decision.kept_sentence,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn decision() -> serde_json::Value {
        json!({"n":2,"action":"cut","reason":"retake","confidence":"sure","note":"The following sentence completes this take.","kept_sentence":3})
    }
    #[test]
    fn versioned_prompt_and_schema_are_embedded_and_match_the_parser() {
        let schema: serde_json::Value = serde_json::from_str(CUT_ANALYSIS_SCHEMA).unwrap();
        assert!(
            CUT_ANALYSIS_PROMPT.starts_with(
                "---\nid: cut_analysis\nversion: 1\noutput_schema: cut_analysis_v1\n---"
            )
        );
        assert_eq!(
            schema["properties"]["decisions"]["items"]["properties"]["action"]["enum"],
            json!(["cut"])
        );
        assert_eq!(schema["properties"]["decisions"]["maxItems"], MAX_DECISIONS);
        assert_eq!(schema["additionalProperties"], false);
        let valid = parse_cut_analysis(&json!({"decisions":[decision()]}).to_string()).unwrap();
        assert_eq!(valid[0].prompt_version(), CUT_ANALYSIS_VERSION);
        assert_eq!(valid[0].sentence(), 2);
        assert_eq!(valid[0].kept_sentence(), Some(3));
        assert_eq!(valid[0].reason().cut_reason(), CutReason::Retake);
        assert_eq!(valid[0].confidence(), Confidence::Sure);
        assert!(parse_cut_analysis("{\"decisions\":[]}").unwrap().is_empty());
    }
    #[test]
    fn malformed_extra_and_non_cut_responses_are_rejected_whole() {
        for bad in [
            "not json",
            "```json\n{\"decisions\":[]}\n```",
            "{\"decisions\":[]} explanation",
            "{\"decisions\":[],\"command\":\"delete\"}",
            "{\"decisions\":null}",
            "{\"decisions\":[],\"decisions\":[]}",
            "{\"decisions\":[{\"n\":1,\"n\":2,\"action\":\"cut\",\"reason\":\"retake\",\"confidence\":\"sure\"}]}",
        ] {
            assert!(parse_cut_analysis(bad).is_err());
        }
        for (field, value) in [
            ("n", json!(0)),
            ("n", json!(-1)),
            ("n", json!(1.5)),
            ("n", json!(4294967296u64)),
            ("action", json!("keep")),
            ("reason", json!("pause")),
            ("confidence", json!("certain")),
            ("note", json!(null)),
            ("kept_sentence", json!(0)),
            ("kept_sentence", json!(null)),
            ("script", json!("ignored")),
        ] {
            let mut bad = decision();
            bad[field] = value;
            assert!(
                parse_cut_analysis(&json!({"decisions":[decision(), bad]}).to_string()).is_err(),
                "{field}"
            );
        }
    }
    #[test]
    fn notes_are_bounded_plain_text_and_never_appear_in_diagnostics() {
        let mut d = decision();
        d["note"] = json!("é".repeat(120));
        let valid = parse_cut_analysis(&json!({"decisions":[d.clone()]}).to_string()).unwrap();
        assert_eq!(valid[0].note().unwrap().chars().count(), 120);
        assert!(!format!("{valid:?}").contains('é'));
        for note in [
            "é".repeat(121),
            "private\ntext".into(),
            "private\u{7f}text".into(),
            "private\u{85}text".into(),
        ] {
            d["note"] = json!(note);
            let error =
                parse_cut_analysis(&json!({"decisions":[d.clone()]}).to_string()).unwrap_err();
            assert!(!format!("{error:?} {error}").contains("private"));
        }
        d.as_object_mut().unwrap().remove("note");
        d.as_object_mut().unwrap().remove("kept_sentence");
        assert!(parse_cut_analysis(&json!({"decisions":[d]}).to_string()).is_ok());
        assert!(parse_cut_analysis(&" ".repeat(MAX_ANALYSIS_BYTES + 1)).is_err());
    }
}

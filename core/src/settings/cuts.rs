use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct CutPreset {
    pub id: String,
    pub name: String,
    pub pause_min_sec: f64,
    pub padding_sec: f64,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn setup_cut_presets() -> Vec<CutPreset> {
    [
        ("gentle", "Gentle", 1.1, 0.25),
        ("balanced", "Balanced", 0.65, 0.16),
        ("tight", "Tight", 0.4, 0.1),
    ]
    .into_iter()
    .map(|(id, name, pause, padding)| CutPreset {
        id: id.into(),
        name: name.into(),
        pause_min_sec: pause,
        padding_sec: padding,
    })
    .collect()
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct TakeSettings {
    pub language: String,
    pub preset: String,
    pub pause_min_sec: f64,
    pub padding_sec: f64,
    pub retakes: bool,
    pub pauses: bool,
    pub fillers: bool,
    pub words: Vec<String>,
    pub ambiguous_words: Vec<String>,
    pub engine: String,
    pub region: String,
    pub provider: String,
    pub model: Option<String>,
}
pub(crate) fn effective(v: &Value, code: &str) -> Result<TakeSettings> {
    let lang = language(code).ok_or_else(|| invalid("language"))?;
    let cuts = &v["cuts"];
    let edits = &cuts["fillers"][code];
    let list = |field: &str| {
        edits[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|w| w.trim().to_lowercase())
            .collect::<Vec<_>>()
    };
    let removed: HashSet<_> = list("removed").into_iter().collect();
    let mut seen = HashSet::new();
    let words = lang
        .fillers
        .iter()
        .filter(|&w| !removed.contains(&w.to_lowercase()))
        .cloned()
        .chain(list("added"))
        .filter(|w| seen.insert(w.to_lowercase()))
        .collect();
    Ok(TakeSettings {
        language: code.into(),
        preset: cuts["preset"]
            .as_str()
            .ok_or_else(|| invalid("preset"))?
            .into(),
        pause_min_sec: cuts["pauseMinSec"]
            .as_f64()
            .ok_or_else(|| invalid("pauseMinSec"))?,
        padding_sec: cuts["paddingSec"]
            .as_f64()
            .ok_or_else(|| invalid("paddingSec"))?,
        retakes: cuts["detect"]["retakes"] == true,
        pauses: cuts["detect"]["pauses"] == true,
        fillers: cuts["detect"]["fillers"] == true,
        words,
        ambiguous_words: lang.ambiguous_fillers.clone(),
        engine: v["transcription"]["engine"]
            .as_str()
            .unwrap_or("local")
            .into(),
        region: v["transcription"]["soniox"]["region"]
            .as_str()
            .unwrap_or("us")
            .into(),
        provider: v["assistant"]["provider"].as_str().unwrap_or("none").into(),
        model: v["assistant"]["model"].as_str().map(str::to_owned),
    })
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn effective_recording_settings(
    directory: String,
    preferred_language: String,
    language_override: Option<String>,
) -> Result<TakeSettings> {
    let (store, _lock) = Store::open(directory, preferred_language)?;
    let (v, _) = store.load()?;
    effective(
        &v,
        language_override
            .as_deref()
            .or(v["recording"]["language"].as_str())
            .unwrap_or("en"),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vocabulary_keeps_new_defaults_and_accepts_empty() {
        let mut v = defaults("es");
        v["cuts"]["fillers"]["es"] = json!({"removed":[" BUENO "],"added":[" vale ","VALE","EH"]});
        let words = effective(&v, "es").unwrap().words;
        assert!(words.contains(&"vale".into()) && words.contains(&"eh".into()));
        assert!(!words.contains(&"bueno".into()));
        assert_eq!(words.iter().filter(|s| *s == "vale").count(), 1);
        v["cuts"]["fillers"]["es"] = json!({"removed":language("es").unwrap().fillers,"added":[]});
        assert!(effective(&v, "es").unwrap().words.is_empty());
    }
}

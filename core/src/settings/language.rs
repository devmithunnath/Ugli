use serde::Deserialize;
use std::sync::LazyLock;
#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct RecordingLanguage {
    pub code: String,
    pub name: String,
    pub native: String,
    pub regions: Vec<String>,
    pub locale: Option<String>,
    pub local_qualified: bool,
    pub soniox_hint: Option<String>,
    pub fillers: Vec<String>,
    pub ambiguous_fillers: Vec<String>,
}
static CATALOG: LazyLock<Vec<RecordingLanguage>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("languages.json"))
        .expect("checked-in recording language catalog")
});
pub(crate) fn language(code: &str) -> Option<&'static RecordingLanguage> {
    CATALOG.iter().find(|l| l.code == code)
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn setup_languages() -> Vec<RecordingLanguage> {
    CATALOG.clone()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_is_unique_and_cloud_recommendations_are_explicit() {
        let mut ids = std::collections::HashSet::new();
        for row in setup_languages() {
            assert!(ids.insert(row.code));
            assert!(
                row.ambiguous_fillers
                    .iter()
                    .all(|f| row.fillers.contains(f))
            );
        }
        assert_eq!(language("es").unwrap().soniox_hint.as_deref(), Some("es"));
        assert!(language("en").unwrap().local_qualified);
        assert!(!language("es").unwrap().local_qualified);
        assert!(language("auto").unwrap().locale.is_none());
    }
}

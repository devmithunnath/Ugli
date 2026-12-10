//! Read-only project discovery uses the same whole-generation validation and recovery as open.
use super::directory;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct CatalogItem {
    pub path: String,
    pub name: String,
    pub available: bool,
    pub recovered: bool,
    pub read_only: bool,
    pub missing_media: u32,
    pub modified: Option<f64>,
    pub recordings: Option<u32>,
    pub duration: Option<f64>,
    pub first_media_path: Option<String>,
    pub media_modified: Option<f64>,
}

fn modified(path: &Path) -> Option<f64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|v| v.as_secs_f64())
}
fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut paths = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .collect::<Vec<_>>();
    paths.sort();
    paths
}
fn movie(dir: &Path) -> Option<PathBuf> {
    if !directory(dir) {
        return None;
    }
    entries(dir).into_iter().find(|p| {
        super::regular(p)
            && p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                ["mp4", "mov", "m4v", "webm", "mkv"].contains(&e.to_ascii_lowercase().as_str())
            })
    })
}
fn is_package(path: &Path) -> bool {
    directory(path)
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["ugli", "roughcut"].contains(&e.to_ascii_lowercase().as_str()))
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn is_project_package(path: &str) -> bool {
    is_package(Path::new(path))
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn inspect_project_package(path: &str) -> CatalogItem {
    let root = Path::new(path);
    let mut item = CatalogItem {
        path: path.to_string(),
        name: root
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        available: is_package(root),
        recovered: false,
        read_only: false,
        missing_media: 0,
        modified: None,
        recordings: None,
        duration: None,
        first_media_path: None,
        media_modified: None,
    };
    if !item.available {
        return item;
    }
    item.modified = modified(root)
        .into_iter()
        .chain(modified(&root.join("CURRENT")))
        .max_by(f64::total_cmp);
    let takes = root.join("takes");
    let mut first = None;
    if directory(&root.join("snapshots"))
        && let Ok(loaded) = super::load_locked(root)
    {
        item.recovered = loaded.preserved.is_some();
        item.read_only = loaded.read_only;
        let sources = loaded.document.project.sources();
        item.recordings = Some(sources.len() as u32);
        item.duration = Some(sources.iter().map(|s| s.duration.as_seconds_f64()).sum());
        item.missing_media = sources
            .iter()
            .filter(|s| !super::relink::available(s))
            .count() as u32;
        first = sources.iter().find_map(|s| {
            if s.path.is_absolute() && super::relink::available(s) {
                Some(s.path.clone())
            } else if directory(&takes) {
                movie(&takes.join(s.id.as_uuid().to_string()))
            } else {
                None
            }
        });
    }
    if first.is_none() && directory(&takes) {
        first = entries(&takes).iter().find_map(|p| movie(p));
    }
    if let Some(media) = first {
        item.media_modified = modified(&media);
        item.first_media_path = Some(media.to_string_lossy().into_owned());
    }
    item
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn discover_project_packages(folder: &str) -> Vec<CatalogItem> {
    let mut items = entries(Path::new(folder))
        .into_iter()
        .filter(|p| is_package(p))
        .map(|p| inspect_project_package(&p.to_string_lossy()))
        .collect::<Vec<_>>();
    items.sort_by(|a, b| {
        b.modified
            .unwrap_or_default()
            .total_cmp(&a.modified.unwrap_or_default())
            .then_with(|| a.name.cmp(&b.name))
    });
    items
}

/// The default project directory and explicit recent locations describe the same catalog for either host.
#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct CatalogRecent {
    pub path: String,
    pub opened: f64,
    pub recordings: u32,
    pub duration: f64,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn project_library_catalog(
    folder: Option<String>,
    recents: Vec<CatalogRecent>,
) -> Vec<CatalogItem> {
    let mut items: std::collections::BTreeMap<_, _> = folder
        .into_iter()
        .flat_map(|f| discover_project_packages(&f))
        .map(|i| (i.path.clone(), i))
        .collect();
    for recent in recents {
        if !Path::new(&recent.path).is_absolute() {
            continue;
        }
        let item = items
            .entry(recent.path.clone())
            .or_insert_with(|| inspect_project_package(&recent.path));
        if recent.opened.is_finite() {
            item.modified = Some(
                item.modified
                    .map_or(recent.opened, |t| t.max(recent.opened)),
            );
        }
        item.recordings.get_or_insert(recent.recordings);
        item.duration.get_or_insert(recent.duration);
    }
    let mut result: Vec<_> = items.into_values().collect();
    result.sort_by(|a, b| {
        b.modified
            .unwrap_or_default()
            .total_cmp(&a.modified.unwrap_or_default())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    result
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedCatalog {
    pub folder: Option<String>,
    pub recents: Vec<CatalogRecent>,
}
fn catalog_path() -> Option<PathBuf> {
    crate::settings::agents::active_project_hint_file()?
        .parent()
        .map(|p| p.join("project_catalog.json"))
}
pub(crate) fn saved_catalog() -> Option<SavedCatalog> {
    let path = catalog_path()?;
    if !super::regular(&path) {
        return None;
    }
    super::read_json(&path).ok()
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn publish_project_catalog(folder: Option<String>, recents: Vec<CatalogRecent>) {
    let Some(path) = catalog_path() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let temp = parent.join(format!(".catalog-{}.tmp", uuid::Uuid::now_v7()));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(file) = options.open(&temp) {
        if serde_json::to_writer(&file, &SavedCatalog { folder, recents }).is_ok()
            && file.sync_all().is_ok()
        {
            let _ = fs::rename(&temp, &path);
        }
        let _ = fs::remove_file(temp);
    }
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ProjectActivity {
    pub read_only: bool,
    pub sources_present: bool,
    pub located: bool,
    pub revision: u64,
    pub saved_revision: u64,
    pub saving: bool,
    pub busy: bool,
    pub closing: bool,
    pub save_failed: bool,
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SaveReadiness {
    pub dirty: bool,
    pub autosave: bool,
    pub external_sync: bool,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn project_save_readiness(activity: ProjectActivity) -> SaveReadiness {
    let dirty = !activity.read_only
        && activity.sources_present
        && (!activity.located || activity.revision > activity.saved_revision);
    let idle = activity.located
        && !activity.busy
        && !activity.saving
        && !activity.closing
        && !activity.read_only;
    SaveReadiness {
        dirty,
        autosave: dirty && idle && !activity.save_failed,
        external_sync: !dirty && idle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_uses_last_complete_generation_and_preserves_missing_external_recents() {
        let root = std::env::temp_dir().join(uuid::Uuid::now_v7().to_string());
        let package = root.join("Review.ugli");
        fs::create_dir_all(&root).unwrap();
        let doc = crate::project::Document::empty(crate::model::project::Project::new(
            "Review".into(),
            "balanced".into(),
        ));
        crate::project::save(&package, &doc).unwrap();
        crate::project::save(&package, &doc).unwrap();
        let current = super::super::pointer(&package).unwrap();
        fs::write(
            package
                .join("snapshots")
                .join(current.generation)
                .join("cuts.json"),
            b"incomplete",
        )
        .unwrap();
        let missing = root.join("elsewhere").join("Moved.ugli");
        let known = CatalogRecent {
            path: missing.to_string_lossy().into_owned(),
            opened: 500.,
            recordings: 4,
            duration: 21.,
        };
        let entries =
            project_library_catalog(Some(root.to_string_lossy().into_owned()), vec![known]);
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .any(|row| row.name == "Review" && row.read_only && row.recovered)
        );
        assert!(entries.iter().any(|row| row.name == "Moved"
            && !row.available
            && row.recordings == Some(4)
            && row.duration == Some(21.)));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn catalog_lists_packages_and_never_follows_package_aliases() {
        let root = std::env::temp_dir().join(uuid::Uuid::now_v7().to_string());
        let draft = root.join("Draft.UGLI");
        fs::create_dir_all(&draft).unwrap();
        fs::write(root.join("bad.ugli"), b"").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&draft, root.join("alias.ugli")).unwrap();
        let entries = discover_project_packages(&root.to_string_lossy());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "Draft");
        assert!(entries[0].available);
        fs::remove_dir_all(&root).unwrap();
    }
}

/// Coalesce file notifications and remember changes received during a save or reload.
#[derive(Default)]
struct WatchState {
    pending: bool,
    refreshing: bool,
}
#[derive(Default)]
#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct ProjectWatch {
    state: std::sync::Mutex<WatchState>,
}
impl ProjectWatch {
    fn lock(&self) -> std::sync::MutexGuard<'_, WatchState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}
#[cfg_attr(feature = "ffi", uniffi::export)]
impl ProjectWatch {
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }
    pub fn changed(&self) {
        self.lock().pending = true;
    }
    pub fn pending(&self) -> bool {
        self.lock().pending
    }
    pub fn begin_refresh(&self, ready: bool) -> bool {
        let mut state = self.lock();
        if !ready || !state.pending || state.refreshing {
            return false;
        }
        state.pending = false;
        state.refreshing = true;
        true
    }
    pub fn finish_refresh(&self, success: bool) -> bool {
        let mut state = self.lock();
        let again = state.pending;
        state.pending |= !success;
        state.refreshing = false;
        again
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum CloseSaveAction {
    Leave,
    WaitForImport,
    SaveHere,
    ChooseLocation,
    AskToSave,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn project_close_save_action(
    required: bool,
    read_only: bool,
    imports_pending: bool,
    has_sources: bool,
    located: bool,
    dirty: bool,
) -> CloseSaveAction {
    use CloseSaveAction::*;
    if read_only {
        return Leave;
    }
    if required {
        if imports_pending {
            WaitForImport
        } else if located {
            SaveHere
        } else if has_sources {
            ChooseLocation
        } else {
            Leave
        }
    } else if !dirty {
        Leave
    } else if located {
        SaveHere
    } else {
        AskToSave
    }
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn project_autosave_delay_ms() -> u64 {
    2000
}

#[cfg(test)]
mod session_tests {
    use super::*;
    #[test]
    fn a_change_while_busy_or_reading_survives_until_the_next_refresh() {
        let watch = ProjectWatch::new();
        watch.changed();
        assert!(!watch.begin_refresh(false));
        assert!(watch.begin_refresh(true));
        watch.changed();
        assert!(!watch.begin_refresh(true));
        assert!(watch.finish_refresh(true));
        assert!(watch.begin_refresh(true));
        assert!(!watch.finish_refresh(false));
        assert!(watch.begin_refresh(true));
        assert!(!watch.finish_refresh(true));
        assert!(!watch.begin_refresh(true));
        assert_eq!(
            project_close_save_action(true, false, true, true, true, false),
            CloseSaveAction::WaitForImport
        );
        assert_eq!(
            project_close_save_action(false, false, false, true, false, true),
            CloseSaveAction::AskToSave
        );
    }
}

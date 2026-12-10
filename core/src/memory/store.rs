//! Atomic, file-locked global persistence and managed brand-asset storage for Editing DNA v2.
use super::learning::{apply_recency_decay, migrate_from_v1};
use super::model::{EDITING_DNA_SCHEMA_VERSION, EditingDnaError, GlobalEditingDna};
use crate::settings::memory::StyleMemoryStore;
use chrono::Utc;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

pub const EDITING_DNA_FILENAME: &str = "editing-dna-v2.json";
const BACKUP_FILENAME: &str = "editing-dna-v2.bak.json";
const LOCK_FILENAME: &str = "editing-dna.lock";
const LEGACY_V1_FILENAMES: &[&str] = &["style_memory.json", "style-memory.json"];
const BRAND_ASSETS_DIR: &str = "brand-assets";
const MAX_LOGO_BYTES: u64 = 10 * 1024 * 1024;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

static EDITING_DNA_DIR_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Override the Editing DNA storage directory (for tests to stay isolated from user data).
pub fn set_editing_dna_dir_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = EDITING_DNA_DIR_OVERRIDE.lock() {
        *guard = path;
    }
}

/// Resolve the canonical local Editing DNA directory (`~/Library/Application Support/Ugli` on macOS).
pub fn default_editing_dna_dir() -> Result<PathBuf, EditingDnaError> {
    if let Ok(guard) = EDITING_DNA_DIR_OVERRIDE.lock()
        && let Some(explicit) = guard.as_ref()
    {
        return Ok(explicit.clone());
    }
    if let Some(explicit) = env::var_os("UGLI_EDITING_DNA_DIR") {
        let p = PathBuf::from(explicit);
        if !p.as_os_str().is_empty() {
            return Ok(p);
        }
    }
    let home = env::home_dir().ok_or_else(|| {
        EditingDnaError::storage("Could not determine home directory for Editing DNA storage")
    })?;
    #[cfg(target_os = "macos")]
    {
        Ok(home.join("Library/Application Support/Ugli"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(home.join(".config/ugli"))
    }
}

fn atomic_write(dir: &Path, filename: &str, bytes: &[u8]) -> Result<(), EditingDnaError> {
    fs::create_dir_all(dir).map_err(|e| EditingDnaError::storage(e.to_string()))?;
    let tmp = dir.join(format!(".{filename}.{}.tmp", Uuid::now_v7()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|e| EditingDnaError::storage(e.to_string()))?;
    let res = (|| -> Result<(), EditingDnaError> {
        file.write_all(bytes)
            .map_err(|e| EditingDnaError::storage(e.to_string()))?;
        file.sync_all()
            .map_err(|e| EditingDnaError::storage(e.to_string()))?;
        drop(file);
        fs::rename(&tmp, dir.join(filename))
            .map_err(|e| EditingDnaError::storage(e.to_string()))?;
        #[cfg(unix)]
        if let Ok(dir_handle) = File::open(dir) {
            let _ = dir_handle.sync_all();
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// File-locked, crash-consistent store for `GlobalEditingDna` shared safely by Studio and `ugli-mcp`.
#[derive(Clone, Debug)]
pub struct EditingDnaStore {
    dir: PathBuf,
}

impl EditingDnaStore {
    pub fn open(directory: Option<&Path>) -> Result<Self, EditingDnaError> {
        let dir = match directory {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => default_editing_dna_dir()?,
        };
        fs::create_dir_all(&dir).map_err(|e| EditingDnaError::storage(e.to_string()))?;
        Ok(Self { dir })
    }

    pub fn directory(&self) -> &Path {
        &self.dir
    }

    pub fn file_path(&self) -> PathBuf {
        self.dir.join(EDITING_DNA_FILENAME)
    }

    pub fn brand_assets_dir(&self) -> PathBuf {
        self.dir.join(BRAND_ASSETS_DIR)
    }

    fn acquire_lock(&self) -> Result<File, EditingDnaError> {
        fs::create_dir_all(&self.dir).map_err(|e| EditingDnaError::storage(e.to_string()))?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(LOCK_FILENAME))
            .map_err(|e| EditingDnaError::storage(e.to_string()))?;
        lock.lock()
            .map_err(|e| EditingDnaError::storage(format!("lock failed: {e}")))?;
        Ok(lock)
    }

    fn decode_bytes(bytes: &[u8]) -> Result<GlobalEditingDna, EditingDnaError> {
        // Peek schemaVersion first so future versions report NewerSchema cleanly.
        let raw_val: serde_json::Value = serde_json::from_slice(bytes)
            .map_err(|e| EditingDnaError::invalid("editingDnaFile", e.to_string()))?;
        if let Some(v) = raw_val
            .get("schemaVersion")
            .and_then(serde_json::Value::as_u64)
            && v > u64::from(EDITING_DNA_SCHEMA_VERSION)
        {
            return Err(EditingDnaError::NewerSchema { version: v as u32 });
        }
        let mut dna: GlobalEditingDna = serde_json::from_value(raw_val)
            .map_err(|e| EditingDnaError::invalid("editingDnaFile", e.to_string()))?;
        dna.ensure_builtin_playbooks();
        dna.validate()?;
        Ok(dna)
    }

    fn load_unlocked(&self) -> Result<GlobalEditingDna, EditingDnaError> {
        let path = self.file_path();
        match fs::read(&path) {
            Ok(bytes) => match Self::decode_bytes(&bytes) {
                Ok(mut dna) => {
                    apply_recency_decay(&mut dna, Utc::now());
                    Ok(dna)
                }
                Err(EditingDnaError::NewerSchema { version }) => {
                    Err(EditingDnaError::NewerSchema { version })
                }
                Err(_) => {
                    // Preserve corrupt copy and attempt backup recovery cleanly.
                    let corrupt_name = format!("editing-dna-v2.corrupt-{}.json", Uuid::now_v7());
                    let _ = atomic_write(&self.dir, &corrupt_name, &bytes);
                    let mut recovered = fs::read(self.dir.join(BACKUP_FILENAME))
                        .ok()
                        .and_then(|bak| Self::decode_bytes(&bak).ok())
                        .unwrap_or_default();
                    recovered.ensure_builtin_playbooks();
                    let _ = self.save_unlocked(&mut recovered);
                    Ok(recovered)
                }
            },
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // First load: automatically migrate any existing v1 style_memory store losslessly.
                let mut dna = GlobalEditingDna::default();
                let mut migrated_any = false;
                for legacy_name in LEGACY_V1_FILENAMES {
                    let legacy_path = self.dir.join(legacy_name);
                    if legacy_path.exists()
                        && let Ok(v1) = StyleMemoryStore::load(&legacy_path)
                    {
                        migrate_from_v1(&mut dna, &v1, None);
                        migrated_any = true;
                    }
                }
                if migrated_any {
                    self.save_unlocked(&mut dna)?;
                }
                Ok(dna)
            }
            Err(e) => Err(EditingDnaError::storage(e.to_string())),
        }
    }

    fn save_unlocked(&self, dna: &mut GlobalEditingDna) -> Result<(), EditingDnaError> {
        dna.schema_version = EDITING_DNA_SCHEMA_VERSION;
        dna.ensure_builtin_playbooks();
        dna.validate()?;
        dna.updated_at = Utc::now();

        let path = self.file_path();
        if let Ok(existing) = fs::read(&path) {
            let _ = atomic_write(&self.dir, BACKUP_FILENAME, &existing);
        }

        let bytes = serde_json::to_vec_pretty(dna)
            .map_err(|e| EditingDnaError::storage(format!("serialize failed: {e}")))?;
        atomic_write(&self.dir, EDITING_DNA_FILENAME, &bytes)
    }

    /// Load the canonical `GlobalEditingDna` under the cross-process file lock.
    pub fn load(&self) -> Result<GlobalEditingDna, EditingDnaError> {
        let _lock = self.acquire_lock()?;
        self.load_unlocked()
    }

    /// Save `GlobalEditingDna` atomically under the cross-process file lock.
    pub fn save(&self, dna: &mut GlobalEditingDna) -> Result<(), EditingDnaError> {
        let _lock = self.acquire_lock()?;
        self.save_unlocked(dna)
    }

    /// Execute an atomic read-modify-write transaction under the cross-process file lock.
    pub fn transact<T>(
        &self,
        mutate: impl FnOnce(&mut GlobalEditingDna) -> Result<T, EditingDnaError>,
    ) -> Result<(GlobalEditingDna, T), EditingDnaError> {
        let _lock = self.acquire_lock()?;
        let mut dna = self.load_unlocked()?;
        let out = mutate(&mut dna)?;
        self.save_unlocked(&mut dna)?;
        Ok((dna, out))
    }

    /// Validates a local `.png` (`<= 4096 px`, `<= 8 MP` header bounds) or `.svg` (`CRE-12` full XML/CSS/`<use>` sanitizer)
    /// without mutating persistent `EditingDna` state.
    pub fn validate_brand_logo_file(
        &self,
        source_path: &Path,
    ) -> Result<(String, Vec<u8>), EditingDnaError> {
        let meta = fs::metadata(source_path).map_err(|_| {
            EditingDnaError::invalid("logoAssetPath", "logo file does not exist or is unreadable")
        })?;
        if !meta.is_file() {
            return Err(EditingDnaError::invalid(
                "logoAssetPath",
                "logo path must be a regular file",
            ));
        }
        if meta.len() == 0 || meta.len() > MAX_LOGO_BYTES {
            return Err(EditingDnaError::invalid(
                "logoAssetPath",
                "logo file must be non-empty and <= 10 MB",
            ));
        }

        let ext = source_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if ext != "png" && ext != "svg" {
            return Err(EditingDnaError::invalid(
                "logoAssetPath",
                "logo must be a .png or .svg file",
            ));
        }

        let bytes = fs::read(source_path)
            .map_err(|e| EditingDnaError::storage(format!("could not read logo: {e}")))?;

        if ext == "png" {
            if bytes.len() < PNG_MAGIC.len() || &bytes[..PNG_MAGIC.len()] != PNG_MAGIC {
                return Err(EditingDnaError::invalid(
                    "logoAssetPath",
                    "file does not have a valid PNG signature",
                ));
            }
            crate::catalog::validators::validate_raster_image_bytes(&bytes, 4096, 8_388_608)
                .map_err(|e| EditingDnaError::invalid("logoAssetPath", e.to_string()))?;
        } else {
            let text = std::str::from_utf8(&bytes).map_err(|_| {
                EditingDnaError::invalid("logoAssetPath", "SVG logo must be valid UTF-8")
            })?;
            crate::catalog::validators::validate_svg_import_str(text)
                .map_err(|e| EditingDnaError::invalid("logoAssetPath", e.to_string()))?;
        }
        Ok((ext, bytes))
    }

    /// Atomically applies a `BrandKitPatch` and optional validated PNG/SVG `logo_source_path`,
    /// guaranteeing zero partial `brand_kit` mutation if either `patch` or `logo_source_path` fails.
    pub fn update_brand_kit_atomic(
        &self,
        patch: &super::model::BrandKitPatch,
        logo_source_path: Option<&Path>,
    ) -> Result<GlobalEditingDna, EditingDnaError> {
        let validated_logo = match logo_source_path {
            Some(lp) => Some(self.validate_brand_logo_file(lp)?),
            None => None,
        };
        // Dry-run `patch` on a cloned BrandKit before staging any logo file on disk.
        {
            let mut preview_bk = self.load()?.brand_kit;
            patch.apply_to(&mut preview_bk)?;
        }

        let staged_managed_path = if let Some((ext, bytes)) = validated_logo {
            let assets_dir = self.brand_assets_dir();
            let managed_name = format!("logo-{}.{ext}", Uuid::now_v7());
            atomic_write(&assets_dir, &managed_name, &bytes)?;
            Some(assets_dir.join(&managed_name))
        } else {
            None
        };

        let assets_dir = self.brand_assets_dir();
        let tx_res = self.transact(|dna| {
            patch.apply_to(&mut dna.brand_kit)?;
            if let Some(ref managed_path) = staged_managed_path {
                let previous_logo = dna.brand_kit.logo_asset_path.clone();
                dna.brand_kit.logo_asset_path = Some(managed_path.clone());
                if let Some(prev) = previous_logo
                    && prev != *managed_path
                    && prev.starts_with(&assets_dir)
                {
                    let _ = fs::remove_file(prev);
                }
            }
            Ok(())
        });

        match tx_res {
            Ok((dna, _)) => Ok(dna),
            Err(err) => {
                if let Some(staged) = staged_managed_path {
                    let _ = fs::remove_file(staged);
                }
                Err(err)
            }
        }
    }

    /// Validate a local PNG or SVG logo file, copy it into Ugli's managed `brand-assets/` folder
    /// so moving the original file never breaks projects, and persist it onto `brand_kit.logo_asset_path`.
    pub fn import_brand_logo(
        &self,
        source_path: &Path,
    ) -> Result<(GlobalEditingDna, PathBuf), EditingDnaError> {
        let (ext, bytes) = self.validate_brand_logo_file(source_path)?;

        let assets_dir = self.brand_assets_dir();
        let managed_name = format!("logo-{}.{ext}", Uuid::now_v7());
        atomic_write(&assets_dir, &managed_name, &bytes)?;
        let managed_path = assets_dir.join(&managed_name);

        let (dna, _) = self.transact(|dna| {
            let previous_logo = dna.brand_kit.logo_asset_path.clone();
            dna.brand_kit.logo_asset_path = Some(managed_path.clone());
            // Clean up older managed logo inside our managed brand-assets folder if replaced.
            if let Some(prev) = previous_logo
                && prev != managed_path
                && prev.starts_with(&assets_dir)
            {
                let _ = fs::remove_file(prev);
            }
            Ok(())
        })?;
        Ok((dna, managed_path))
    }
}

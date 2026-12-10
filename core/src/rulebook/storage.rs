use super::{DEFAULT_ID, Rulebook, RulebookError, SCHEMA_VERSION, valid_id};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug)]
pub struct LoadedRulebook {
    pub rulebook: Rulebook,
    /// Hosts must show recovery feedback with a Reveal in Finder action.
    pub recovered_backup: Option<PathBuf>,
    pub created: bool,
}

/// One instance per host application. Serializes its reads/recovery/writes.
pub struct RulebookStore {
    directory: PathBuf,
    access: Mutex<()>,
}
impl RulebookStore {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            access: Mutex::new(()),
        }
    }
    fn path(&self, id: &str) -> Result<PathBuf, RulebookError> {
        if !valid_id(id) {
            return Err(RulebookError::Invalid);
        }
        Ok(self.directory.join(format!("{id}.json")))
    }

    pub fn load_default(&self) -> Result<LoadedRulebook, RulebookError> {
        self.load(DEFAULT_ID)
    }

    pub fn load(&self, id: &str) -> Result<LoadedRulebook, RulebookError> {
        let _lock = self.access.lock().map_err(|_| RulebookError::Storage)?;
        let path = self.path(id)?;
        let fallback = Rulebook {
            id: id.into(),
            ..Rulebook::default()
        };
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.write(&path, &fallback)?;
                return Ok(LoadedRulebook {
                    rulebook: fallback,
                    recovered_backup: None,
                    created: true,
                });
            }
            Ok(meta) if meta.is_file() => {}
            _ => return Err(RulebookError::Storage),
        }
        let input = File::open(&path).map_err(|_| RulebookError::Storage)?;
        let mut bytes = vec![];
        input
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| RulebookError::Storage)?;
        if bytes.len() as u64 <= MAX_BYTES {
            // Detect a future version before decoding today's fields. Never
            // replace a valid future document merely because its shape changed.
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && value
                    .get("schema_version")
                    .and_then(|v| v.as_u64())
                    .is_some_and(|v| v > u64::from(SCHEMA_VERSION))
            {
                return Err(RulebookError::NewerVersion);
            }
            if let Ok(book) = serde_json::from_slice::<Rulebook>(&bytes)
                && book.id == id
                && let Ok(rulebook) = book.normalized()
            {
                return Ok(LoadedRulebook {
                    rulebook,
                    recovered_backup: None,
                    created: false,
                });
            }
        }
        let backup = self
            .directory
            .join(format!("{id}.invalid-{}.json", uuid::Uuid::now_v7()));
        // Copy the complete original (even an oversized file) before replacement.
        // Streaming avoids unbounded allocation; create_new prevents overwrite.
        let mut original = File::open(&path).map_err(|_| RulebookError::Storage)?;
        let mut preserved = create_private(&backup)?;
        std::io::copy(&mut original, &mut preserved)
            .and_then(|_| preserved.sync_all())
            .map_err(|_| RulebookError::Storage)?;
        #[cfg(unix)]
        File::open(&self.directory)
            .and_then(|d| d.sync_all())
            .map_err(|_| RulebookError::Storage)?;
        self.write(&path, &fallback)?;
        Ok(LoadedRulebook {
            rulebook: fallback,
            recovered_backup: Some(backup),
            created: false,
        })
    }

    pub fn save(&self, book: &Rulebook) -> Result<Rulebook, RulebookError> {
        let _lock = self.access.lock().map_err(|_| RulebookError::Storage)?;
        let book = book.normalized()?;
        let path = self.path(&book.id)?;
        // An unreadable, non-file, or newer on-disk version is never overwritten.
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {
                let file = File::open(&path).map_err(|_| RulebookError::Storage)?;
                let value: serde_json::Value = serde_json::from_reader(file.take(MAX_BYTES + 1))
                    .map_err(|_| RulebookError::Invalid)?;
                if value
                    .get("schema_version")
                    .and_then(|v| v.as_u64())
                    .is_some_and(|v| v > u64::from(SCHEMA_VERSION))
                {
                    return Err(RulebookError::NewerVersion);
                }
                let existing: Rulebook =
                    serde_json::from_value(value).map_err(|_| RulebookError::Invalid)?;
                existing.normalized()?;
                if existing.id != book.id {
                    return Err(RulebookError::Invalid);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(RulebookError::Storage),
        }
        self.write(&path, &book)?;
        Ok(book)
    }

    fn write(&self, path: &Path, book: &Rulebook) -> Result<(), RulebookError> {
        fs::create_dir_all(&self.directory).map_err(|_| RulebookError::Storage)?;
        let temp = self
            .directory
            .join(format!(".{}.tmp", uuid::Uuid::now_v7()));
        let result = (|| {
            let mut file = create_private(&temp)?;
            serde_json::to_writer_pretty(&mut file, book).map_err(|_| RulebookError::Storage)?;
            file.write_all(b"\n")
                .and_then(|_| file.sync_all())
                .map_err(|_| RulebookError::Storage)?;
            drop(file);
            fs::rename(&temp, path).map_err(|_| RulebookError::Storage)?;
            #[cfg(unix)]
            File::open(&self.directory)
                .and_then(|d| d.sync_all())
                .map_err(|_| RulebookError::Storage)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

fn create_private(path: &Path) -> Result<File, RulebookError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|_| RulebookError::Storage)
}

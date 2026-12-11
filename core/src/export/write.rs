use super::ExportError;
use crate::model::source::Source;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) fn atomic(
    path: &Path,
    bytes: &[u8],
    sources: &[Source],
    replace: bool,
    extension: &str,
) -> Result<(), ExportError> {
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(extension))
    {
        return Err(ExportError::UnsafeDestination);
    }
    let parent = path
        .parent()
        .ok_or(ExportError::UnsafeDestination)?
        .canonicalize()
        .map_err(|_| ExportError::WriteFailed)?;
    let destination = parent.join(path.file_name().ok_or(ExportError::UnsafeDestination)?);
    let check = || -> Result<(), ExportError> {
        if sources.iter().any(|s| s.path == destination) {
            return Err(ExportError::UnsafeDestination);
        }
        match fs::symlink_metadata(&destination) {
            Ok(metadata) => {
                if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
                    return Err(ExportError::UnsafeDestination);
                }
                let destination_id = same_file::Handle::from_path(&destination)
                    .map_err(|_| ExportError::UnsafeDestination)?;
                for source in sources.iter().filter_map(Source::local_path) {
                    match same_file::Handle::from_path(source) {
                        Ok(identity) if identity == destination_id => {
                            return Err(ExportError::UnsafeDestination);
                        }
                        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                            return Err(ExportError::UnsafeDestination);
                        }
                        _ => {}
                    }
                }
                if !replace {
                    return Err(ExportError::AlreadyExists);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ExportError::WriteFailed),
        }
        Ok(())
    };
    check()?;
    let temp = Temporary(parent.join(format!(".ugli-export-{}.tmp", uuid::Uuid::now_v7())));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp.0)
        .map_err(|_| ExportError::WriteFailed)?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| ExportError::WriteFailed)?;
    drop(file);
    check()?;
    if replace {
        fs::rename(&temp.0, &destination).map_err(|_| ExportError::WriteFailed)?;
    } else {
        // A no-clobber publication: a destination created since the check is never overwritten.
        fs::hard_link(&temp.0, &destination).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                ExportError::AlreadyExists
            } else {
                ExportError::WriteFailed
            }
        })?;
    }
    #[cfg(unix)]
    fs::File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(|_| ExportError::WriteFailed)?;
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publication_never_truncates_sources_or_replaces_without_consent() {
        let dir = std::env::temp_dir().join(format!("ugli-export-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&dir).unwrap();
        let output = dir.join("edit.fcpxml");
        atomic(&output, b"first", &[], false, "fcpxml").unwrap();
        assert_eq!(
            atomic(&output, b"second", &[], false, "fcpxml"),
            Err(ExportError::AlreadyExists)
        );
        assert_eq!(fs::read(&output).unwrap(), b"first");
        atomic(&output, b"second", &[], true, "fcpxml").unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"second");
        assert_eq!(
            atomic(&dir.join("source.mov"), b"bad", &[], true, "fcpxml"),
            Err(ExportError::UnsafeDestination)
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&output, dir.join("link.fcpxml")).unwrap();
            assert_eq!(
                atomic(&dir.join("link.fcpxml"), b"bad", &[], true, "fcpxml"),
                Err(ExportError::UnsafeDestination)
            );
        }
        assert!(
            !fs::read_dir(&dir).unwrap().any(|p| p
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
        let media_path = dir.join("source.mov");
        fs::write(&media_path, b"original media").unwrap();
        let metadata = br#"{"streams":[{"codec_type":"video","codec_name":"h264","width":640,"height":360,"r_frame_rate":"24/1","duration":"18"}],"format":{}}"#;
        let source = crate::media::probe::parse_metadata(
            metadata,
            media_path.clone(),
            0,
            14,
            chrono::Utc::now(),
        )
        .unwrap()
        .source;
        let alias = dir.join("hard-link.fcpxml");
        fs::hard_link(&media_path, &alias).unwrap();
        assert_eq!(
            atomic(&alias, b"never", &[source], true, "fcpxml"),
            Err(ExportError::UnsafeDestination)
        );
        assert_eq!(fs::read(&media_path).unwrap(), b"original media");
        fs::remove_dir_all(dir).unwrap();
    }
}

//! Publish sidecars before the movie. A new export cannot overwrite another file without explicit replacement.
use super::MovieRenderPlan;
use crate::export::ExportError;
use same_file::Handle;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MovieSidecar {
    pub staged_name: String,
    pub output_name: String,
}
fn filename(value: &str) -> Result<&str, ExportError> {
    if Path::new(value).file_name().and_then(|name| name.to_str()) != Some(value) {
        return Err(ExportError::UnsafeDestination);
    }
    Ok(value)
}
struct Installed(Vec<(PathBuf, Handle)>);
impl Drop for Installed {
    fn drop(&mut self) {
        for (path, created) in &self.0 {
            if fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
                && Handle::from_path(path).is_ok_and(|current| current == *created)
            {
                let _ = fs::remove_file(path);
            }
        }
    }
}
#[cfg(target_os = "macos")]
fn move_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(Into::into)
}
#[cfg(not(target_os = "macos"))]
fn move_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    if let Err(err) = fs::remove_file(from) {
        if same_file::is_same_file(from, to).unwrap_or(false) {
            let _ = fs::remove_file(to);
        }
        return Err(err);
    }
    Ok(())
}
fn install_new(from: &Path, to: &Path, alternatives: bool) -> Result<PathBuf, ExportError> {
    for index in 1..=10000 {
        let output = if index == 1 {
            to.to_owned()
        } else {
            let stem = to
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or(ExportError::UnsafeDestination)?;
            let ext = to
                .extension()
                .and_then(|s| s.to_str())
                .ok_or(ExportError::UnsafeDestination)?;
            to.with_file_name(format!("{stem} {index}.{ext}"))
        };
        match move_exclusive(from, &output) {
            Ok(()) => return Ok(output),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && alternatives => continue,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(ExportError::AlreadyExists);
            }
            Err(_) => return Err(ExportError::WriteFailed),
        }
    }
    Err(ExportError::AlreadyExists)
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl MovieRenderPlan {
    pub fn check_movie_destination(
        &self,
        path: &str,
        allow_existing: bool,
    ) -> Result<(), ExportError> {
        self.verify_frozen_sources()?;
        let path = Path::new(path);
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
        {
            return Err(ExportError::UnsafeDestination);
        }
        let parent = path
            .parent()
            .ok_or(ExportError::UnsafeDestination)?
            .canonicalize()
            .map_err(|_| ExportError::WriteFailed)?;
        let target = parent.join(path.file_name().ok_or(ExportError::UnsafeDestination)?);
        let dest = match fs::symlink_metadata(&target) {
            Ok(m) if m.is_file() => {
                Some(Handle::from_path(&target).map_err(|_| ExportError::WriteFailed)?)
            }
            Ok(_) => return Err(ExportError::UnsafeDestination),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(ExportError::WriteFailed),
        };
        let facts = self.facts.as_ref().ok_or(ExportError::InvalidEdit)?;
        let paths = facts
            .sources
            .iter()
            .map(|s| s.path.as_path())
            .chain(
                self.overlays
                    .iter()
                    .filter(|o| !(o.graphic_asset_id.is_some() && o.asset_path.trim().is_empty()))
                    .map(|o| Path::new(&o.asset_path)),
            )
            .chain(
                self.grades
                    .iter()
                    .filter_map(|g| g.lut_path.as_deref().map(Path::new)),
            )
            .chain(
                self.music
                    .iter()
                    .filter(|m| {
                        !m.muted && !(m.library_id.is_some() && m.asset_path.trim().is_empty())
                    })
                    .map(|m| Path::new(&m.asset_path)),
            );
        for input in paths {
            if !input.is_absolute() {
                return Err(ExportError::MediaUnavailable);
            }
            let resolved = input
                .canonicalize()
                .map_err(|_| ExportError::MediaUnavailable)?;
            let original =
                Handle::from_path(&resolved).map_err(|_| ExportError::MediaUnavailable)?;
            if resolved == target || dest.as_ref() == Some(&original) {
                return Err(ExportError::UnsafeDestination);
            }
        }
        if dest.is_some() && !allow_existing {
            return Err(ExportError::AlreadyExists);
        }
        Ok(())
    }
    pub fn publish_movie(
        &self,
        stage: &str,
        path: &str,
        sidecars: Vec<MovieSidecar>,
        replace: bool,
        alternatives: bool,
    ) -> Result<String, ExportError> {
        self.check_movie_destination(path, replace || alternatives)?;
        let target = Path::new(path);
        let folder = target.parent().ok_or(ExportError::UnsafeDestination)?;
        let stage = Path::new(stage);
        if !fs::symlink_metadata(stage).is_ok_and(|m| m.is_dir())
            || stage.parent() != Some(folder)
            || !stage
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|v| v.starts_with(".ugli-export-"))
        {
            return Err(ExportError::UnsafeDestination);
        }
        let mut installed = Installed(Vec::new());
        for item in sidecars {
            let from = stage.join(filename(&item.staged_name)?);
            if !fs::symlink_metadata(&from).is_ok_and(|m| m.is_file()) {
                return Err(ExportError::WriteFailed);
            }
            let fd = fs::OpenOptions::new()
                .read(true)
                .write(cfg!(windows))
                .open(&from)
                .map_err(|_| ExportError::WriteFailed)?;
            fd.sync_all().map_err(|_| ExportError::WriteFailed)?;
            let identity = Handle::from_file(fd).map_err(|_| ExportError::WriteFailed)?;
            let name = folder.join(filename(&item.output_name)?);
            if name == target {
                return Err(ExportError::UnsafeDestination);
            }
            let link = install_new(&from, &name, true)?;
            installed.0.push((link, identity));
        }
        let rendered = stage.join("result.mp4");
        if !fs::symlink_metadata(&rendered).is_ok_and(|m| m.is_file()) {
            return Err(ExportError::WriteFailed);
        }
        fs::OpenOptions::new()
            .read(true)
            .write(cfg!(windows))
            .open(&rendered)
            .and_then(|f| f.sync_all())
            .map_err(|_| ExportError::WriteFailed)?;
        let output = if replace {
            fs::rename(&rendered, target).map_err(|_| ExportError::WriteFailed)?;
            target.to_owned()
        } else {
            install_new(&rendered, target, alternatives)?
        };
        installed.0.clear();
        let _ = fs::File::open(folder).and_then(|f| f.sync_all());
        Ok(output.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::movie::FrozenMovie;

    #[test]
    fn incomplete_publication_removes_only_its_own_sidecars_and_keeps_existing_files() {
        let root = std::env::temp_dir().join(uuid::Uuid::now_v7().to_string());
        let stage = root.join(".ugli-export-test");
        fs::create_dir_all(&stage).unwrap();
        let plan = MovieRenderPlan {
            facts: Some(FrozenMovie {
                sources: vec![],
                summary: Err(ExportError::EmptyProject),
                version: None,
            }),
            ..Default::default()
        };
        let target = root.join("out.mp4");
        let side = |name: &str, output: &str| MovieSidecar {
            staged_name: name.into(),
            output_name: output.into(),
        };
        fs::write(root.join("out.en.srt"), b"keep").unwrap();
        fs::write(stage.join("new.srt"), b"new").unwrap();
        let publish = |s| {
            plan.publish_movie(
                stage.to_str().unwrap(),
                target.to_str().unwrap(),
                s,
                false,
                false,
            )
        };
        assert!(
            publish(vec![
                side("new.srt", "out.en.srt"),
                side("missing.srt", "another.srt")
            ])
            .is_err()
        );
        assert_eq!(fs::read(root.join("out.en.srt")).unwrap(), b"keep");
        assert!(!root.join("out.en 2.srt").exists());
        assert!(!target.exists());
        fs::write(stage.join("result.mp4"), b"first").unwrap();
        publish(vec![]).unwrap();
        fs::write(stage.join("result.mp4"), b"second").unwrap();
        assert!(matches!(publish(vec![]), Err(ExportError::AlreadyExists)));
        assert_eq!(fs::read(&target).unwrap(), b"first");
        #[cfg(unix)]
        {
            let alias = root.join("alias.mp4");
            std::os::unix::fs::symlink(&target, &alias).unwrap();
            assert!(matches!(
                plan.check_movie_destination(alias.to_str().unwrap(), true),
                Err(ExportError::UnsafeDestination)
            ));
        }
        fs::remove_dir_all(root).unwrap();
    }
}

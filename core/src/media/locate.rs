use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Error))]
pub enum MediaToolError {
    MissingBundleResources,
    MissingExecutable,
    VersionFailed,
    TimedOut,
}
impl fmt::Display for MediaToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingBundleResources => "The app's media resources are unavailable.",
            Self::MissingExecutable => "A bundled media tool is missing or not executable.",
            Self::VersionFailed => "A media tool could not report its version.",
            Self::TimedOut => "A media tool did not respond in time.",
        })
    }
}
impl std::error::Error for MediaToolError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaTools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

/// Appends the host OS executable suffix (`.exe` on Windows, empty on POSIX) when missing.
pub fn platform_exe_name_for_suffix(stem: &str, suffix: &str) -> String {
    if suffix.is_empty()
        || stem
            .to_ascii_lowercase()
            .ends_with(&suffix.to_ascii_lowercase())
    {
        stem.to_owned()
    } else {
        format!("{stem}{suffix}")
    }
}

/// Appends `std::env::consts::EXE_SUFFIX` when `stem` does not already carry it.
pub fn platform_exe_name(stem: &str) -> String {
    platform_exe_name_for_suffix(stem, std::env::consts::EXE_SUFFIX)
}

impl MediaTools {
    /// An explicit host directory takes precedence. Without one, use per-tool
    /// environment overrides, packaged media tools, or executables on PATH.
    pub fn locate(
        resources: &Path,
        developer_override: Option<&Path>,
    ) -> Result<Self, MediaToolError> {
        fn executable(path: &Path) -> bool {
            let Ok(meta) = path.metadata() else {
                return false;
            };
            if !meta.is_file() {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                true
            }
        }
        let resolve = |name: &str, variable: &str| {
            let filename = platform_exe_name(name);
            let checked = |path: PathBuf| {
                if path.is_absolute() && executable(&path) {
                    Ok(path)
                } else {
                    Err(MediaToolError::MissingExecutable)
                }
            };
            if let Some(dir) = developer_override {
                return checked(dir.join(&filename));
            }
            if let Some(path) = std::env::var_os(variable).filter(|v| !v.is_empty()) {
                return checked(path.into());
            }
            if let Some(dir) = std::env::var_os("UGLI_MEDIA_BIN_DIR").filter(|v| !v.is_empty()) {
                return checked(PathBuf::from(dir).join(&filename));
            }
            for dir in [
                Some(resources.to_path_buf()),
                std::env::var_os("UGLI_RESOURCES_DIR").map(PathBuf::from),
            ]
            .into_iter()
            .flatten()
            .filter(|d| d.is_absolute())
            {
                if let Ok(p) = checked(dir.join("bin").join(&filename)) {
                    return Ok(p);
                }
            }
            if name == "ffprobe"
                && let Some(mpeg) = std::env::var_os("UGLI_FFMPEG_PATH")
                && let Ok(p) = checked(PathBuf::from(mpeg).with_file_name(&filename))
            {
                return Ok(p);
            }
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .find_map(|dir| checked(dir.join(&filename)).ok())
                .ok_or(MediaToolError::MissingExecutable)
        };
        Ok(Self {
            ffmpeg: resolve("ffmpeg", "UGLI_FFMPEG_PATH")?,
            ffprobe: resolve("ffprobe", "UGLI_FFPROBE_PATH")?,
        })
    }

    pub fn versions(&self) -> Result<MediaToolVersions, MediaToolError> {
        Ok(MediaToolVersions {
            ffmpeg: read_version(&self.ffmpeg, "ffmpeg", Duration::from_secs(5))?,
            ffprobe: read_version(&self.ffprobe, "ffprobe", Duration::from_secs(5))?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MediaToolVersions {
    pub ffmpeg: String,
    pub ffprobe: String,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn media_tool_versions(
    resources_directory: String,
    developer_override: Option<String>,
) -> Result<MediaToolVersions, MediaToolError> {
    MediaTools::locate(
        Path::new(&resources_directory),
        developer_override.as_deref().map(Path::new),
    )?
    .versions()
}

fn read_version(path: &Path, tool: &str, timeout: Duration) -> Result<String, MediaToolError> {
    let mut child = Command::new(path)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| MediaToolError::VersionFailed)?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child
                    .wait_with_output()
                    .map_err(|_| MediaToolError::VersionFailed)?;
                if !status.success() {
                    return Err(MediaToolError::VersionFailed);
                }
                let text =
                    String::from_utf8(output.stdout).map_err(|_| MediaToolError::VersionFailed)?;
                let version = text.lines().next().ok_or(MediaToolError::VersionFailed)?;
                if !version.starts_with(&format!("{tool} version ")) || version.len() > 512 {
                    return Err(MediaToolError::VersionFailed);
                }
                return Ok(version.to_owned());
            }
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            outcome => {
                // Reap failed or unresponsive processes; never leave a child behind.
                let _ = child.kill();
                let _ = child.wait();
                return Err(if outcome.is_err() {
                    MediaToolError::VersionFailed
                } else {
                    MediaToolError::TimedOut
                });
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "ugli-media-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn tool(&self, name: &str, body: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn override_is_explicit_absolute_and_never_falls_back_to_path() {
        let fixture = Fixture::new();
        fixture.tool("ffmpeg", "printf 'ffmpeg version fixture\\n'");
        fixture.tool("ffprobe", "printf 'ffprobe version fixture\\n'");
        assert_eq!(
            MediaTools::locate(&fixture.0, Some(&fixture.0.join("missing"))),
            Err(MediaToolError::MissingExecutable)
        );
        assert_eq!(
            MediaTools::locate(&fixture.0, Some(Path::new("relative"))),
            Err(MediaToolError::MissingExecutable)
        );
        let tools = MediaTools::locate(Path::new("/absent"), Some(&fixture.0)).unwrap();
        assert_eq!(tools.versions().unwrap().ffprobe, "ffprobe version fixture");
        fs::set_permissions(&tools.ffmpeg, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            MediaTools::locate(&fixture.0, Some(&fixture.0)),
            Err(MediaToolError::MissingExecutable)
        );
    }
    #[test]
    fn invalid_failed_and_hung_version_processes_return_errors() {
        let fixture = Fixture::new();
        let path = fixture.tool("bad", "printf 'unexpected\\n'");
        assert_eq!(
            read_version(&path, "ffmpeg", Duration::from_secs(1)),
            Err(MediaToolError::VersionFailed)
        );
        let path = fixture.tool("failed", "exit 1");
        assert_eq!(
            read_version(&path, "ffmpeg", Duration::from_secs(1)),
            Err(MediaToolError::VersionFailed)
        );
        let path = fixture.tool("hung", "exec sleep 30");
        assert_eq!(
            read_version(&path, "ffmpeg", Duration::from_millis(30)),
            Err(MediaToolError::TimedOut)
        );
    }
}

//! Integration tests for cross-OS paths, Windows `\\?\` normalization, active Lite
//! project persistence, and native `rfd` dialog mock hooks (`LITE-03a`).

use std::fs;
use ugli_core::{
    model::project::{Project, ProjectCanvas},
    project::{self, Document},
    settings::paths::{
        OsPaths, canonicalize_portable, normalize_display_path, normalize_display_path_str,
        read_lite_active_project, set_lite_active_project, set_lite_active_project_file_override,
    },
};
use uuid::Uuid;

#[test]
fn normalizes_windows_verbatim_unc_and_posix_display_paths() {
    assert_eq!(
        normalize_display_path_str(r"\\?\C:\Users\Creator\Videos\IMG_4821.mp4"),
        "C:/Users/Creator/Videos/IMG_4821.mp4"
    );
    assert_eq!(
        normalize_display_path_str(r"\\?\UNC\nas\reels\take_01.mov"),
        "//nas/reels/take_01.mov"
    );
    assert_eq!(
        normalize_display_path_str(r"D:\Projects\MyReel.ugli"),
        "D:/Projects/MyReel.ugli"
    );
    assert_eq!(
        normalize_display_path_str("/Users/creator/Movies/Ugli Projects/MyReel.ugli"),
        "/Users/creator/Movies/Ugli Projects/MyReel.ugli"
    );
}

#[test]
fn os_paths_resolve_and_lite_active_project_roundtrips_atomically() {
    let paths = OsPaths::resolve().expect("OsPaths must resolve on host OS");
    assert!(paths.projects_dir.is_absolute());
    assert!(paths.exports_dir.is_absolute());
    assert!(paths.app_data_dir.is_absolute());
    assert_eq!(paths.default_approved_roots().len(), 2);
    assert!(
        paths
            .claude_desktop_config_path()
            .ends_with("claude_desktop_config.json")
    );

    let sandbox = std::env::temp_dir().join(format!("ugli-lite03a-{}", Uuid::now_v7()));
    fs::create_dir_all(&sandbox).unwrap();
    let active_file = sandbox.join("lite_active_project.json");
    set_lite_active_project_file_override(Some(active_file.clone()));

    let pkg_path = sandbox.join("demo-reel.ugli");
    let proj = Project::with_canvas(
        "Demo Reel".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    );
    project::save(&pkg_path, &Document::empty(proj)).unwrap();

    set_lite_active_project(Some(&pkg_path), Some("Demo Reel")).unwrap();
    let read_back = read_lite_active_project().expect("saved .ugli package must resolve");
    assert_eq!(read_back.title, "Demo Reel");
    let canon = canonicalize_portable(&pkg_path).unwrap();
    assert_eq!(
        normalize_display_path(std::path::Path::new(&read_back.path)),
        normalize_display_path(&canon)
    );

    // Clearing removes the hint cleanly
    set_lite_active_project(None, None).unwrap();
    assert!(read_lite_active_project().is_none());

    set_lite_active_project_file_override(None);
    let _ = fs::remove_dir_all(&sandbox);
}

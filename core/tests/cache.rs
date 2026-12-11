use chrono::Utc;
use std::{fs, path::PathBuf};
use ugli_core::{
    audio::cache::ProjectCache,
    model::{ProjectId, SourceId, source::Fingerprint},
    time::Time,
};

struct Temporary(PathBuf);
impl Temporary {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-cache-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn fingerprint() -> Fingerprint {
    Fingerprint {
        size_bytes: 100,
        modified_at: Utc::now(),
        duration: Time(705_600_000),
    }
}

#[test]
fn lazy_cache_fingerprints_are_stable_and_invalidate_each_changed_field() {
    let dir = Temporary::new();
    let cache = ProjectCache::new(&dir.0, ProjectId::new()).unwrap();
    assert!(!cache.root().exists());
    let id = SourceId::new();
    let original = fingerprint();
    let entry = cache.source(id, &original).unwrap();
    assert_eq!(entry, cache.source(id, &original).unwrap());
    assert!(entry.directory.is_dir());
    assert!(!entry.audio.exists());
    let mut changed = original.clone();
    changed.size_bytes += 1;
    assert_ne!(entry, cache.source(id, &changed).unwrap());
    changed = original.clone();
    changed.duration.0 += 1;
    assert_ne!(entry, cache.source(id, &changed).unwrap());
    changed = original.clone();
    changed.modified_at += chrono::Duration::nanoseconds(1);
    assert_ne!(entry, cache.source(id, &changed).unwrap());
    assert_ne!(entry, cache.source(SourceId::new(), &original).unwrap());
}

#[test]
fn clear_is_idempotent_preserves_media_and_other_projects_and_allows_regeneration() {
    let dir = Temporary::new();
    let first = ProjectCache::new(&dir.0, ProjectId::new()).unwrap();
    let second = ProjectCache::new(&dir.0, ProjectId::new()).unwrap();
    let original = dir.0.join("creator-original.mov");
    fs::write(&original, "original bytes").unwrap();
    first.clear().unwrap();
    let entry = first.source(SourceId::new(), &fingerprint()).unwrap();
    fs::write(entry.audio, "derived").unwrap();
    second.ensure().unwrap();
    first.clear().unwrap();
    first.clear().unwrap();
    assert!(!first.root().exists());
    assert!(second.root().exists());
    assert_eq!(fs::read(original).unwrap(), b"original bytes");
    first.ensure().unwrap();
    assert!(first.root().is_dir());
}

#[cfg(unix)]
#[test]
fn cache_creation_and_clear_refuse_links_into_unrelated_data() {
    use std::os::unix::fs::symlink;
    use ugli_core::audio::cache::CacheError;
    let dir = Temporary::new();
    let outside = Temporary::new();
    let keep = outside.0.join("keep.mov");
    fs::write(&keep, "precious").unwrap();
    symlink(&outside.0, dir.0.join("Ugli")).unwrap();
    let cache = ProjectCache::new(&dir.0, ProjectId::new()).unwrap();
    assert_eq!(cache.ensure(), Err(CacheError::UnsafeLocation));
    assert_eq!(cache.clear(), Err(CacheError::UnsafeLocation));
    fs::remove_file(dir.0.join("Ugli")).unwrap();
    cache.ensure().unwrap();
    fs::remove_dir(cache.root()).unwrap();
    symlink(&outside.0, cache.root()).unwrap();
    assert_eq!(cache.clear(), Err(CacheError::UnsafeLocation));
    assert_eq!(
        cache.source(SourceId::new(), &fingerprint()),
        Err(CacheError::UnsafeLocation)
    );
    assert_eq!(fs::read(keep).unwrap(), b"precious");
}

#[test]
fn missing_system_caches_root_is_created_on_fresh_profiles() {
    let dir = Temporary::new();
    let fresh_caches = dir.0.join("Library/Caches");
    assert!(!fresh_caches.exists());
    let cache = ProjectCache::new(&fresh_caches, ProjectId::new()).unwrap();
    assert!(fresh_caches.is_dir());
    let entry = cache.source(SourceId::new(), &fingerprint()).unwrap();
    assert!(entry.directory.is_dir());
}

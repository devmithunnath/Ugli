//! Deliver committed paths in order and outside the settings lock, so a listener may re-read.
use super::{Result, SettingsError};
use std::{
    path::Path,
    sync::{Arc, LazyLock, Mutex, Weak, mpsc},
};
use uuid::Uuid;

#[cfg_attr(feature = "ffi", uniffi::export(with_foreign))]
pub trait SetupSettingsListener: Send + Sync {
    fn settings_changed(&self, paths: Vec<String>);
}
type Listener = Arc<dyn SetupSettingsListener>;
struct Registration {
    id: Uuid,
    directory: std::path::PathBuf,
    listener: Weak<dyn SetupSettingsListener>,
}
static REGISTRATIONS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());
type Event = (Vec<Listener>, Vec<String>);
static EVENTS: LazyLock<mpsc::Sender<Event>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel::<Event>();
    std::thread::spawn(move || {
        for (listeners, paths) in rx {
            for listener in listeners {
                listener.settings_changed(paths.clone());
            }
        }
    });
    tx
});

#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct SetupSubscription {
    id: Uuid,
    _listener: Listener,
}
impl Drop for SetupSubscription {
    fn drop(&mut self) {
        REGISTRATIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|r| r.id != self.id);
    }
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn observe_setup_settings(
    directory: String,
    listener: Arc<dyn SetupSettingsListener>,
) -> Result<Arc<SetupSubscription>> {
    std::fs::create_dir_all(&directory)?;
    let id = Uuid::now_v7();
    let registration = Registration {
        id,
        directory: std::fs::canonicalize(directory)?,
        listener: Arc::downgrade(&listener),
    };
    REGISTRATIONS
        .lock()
        .map_err(|_| SettingsError::Storage)?
        .push(registration);
    Ok(Arc::new(SetupSubscription {
        id,
        _listener: listener,
    }))
}
pub(super) fn publish(directory: &Path, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let Ok(directory) = directory.canonicalize() else {
        return;
    };
    let listeners: Vec<_> = REGISTRATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|r| r.directory == directory)
        .filter_map(|r| r.listener.upgrade())
        .collect();
    if !listeners.is_empty() {
        let _ = EVENTS.send((listeners, paths));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Sink(mpsc::Sender<Vec<String>>);
    impl SetupSettingsListener for Sink {
        fn settings_changed(&self, paths: Vec<String>) {
            self.0.send(paths).unwrap();
        }
    }
    #[test]
    fn listener_receives_changed_paths_for_its_profile_only() {
        let dir = std::env::temp_dir().join(Uuid::now_v7().to_string());
        let (tx, rx) = mpsc::channel();
        let subscription =
            observe_setup_settings(dir.to_string_lossy().into_owned(), Arc::new(Sink(tx))).unwrap();
        crate::settings::commit_setup_settings(
            dir.to_string_lossy().into_owned(),
            "en".into(),
            r#"{"recording":{"language":"es"}}"#.into(),
            "configure".into(),
        )
        .unwrap();
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
            vec!["/recording/language"]
        );
        drop(subscription);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

//! Shared, crash-resumable model delivery. Only a verified, loadable generation
//! may replace the active pointer. Audio never enters the transfer client.
use super::{TranscribeError, whisper::OfflineSpeechModel};
use reqwest::{StatusCode, blocking::Client, header};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const MODEL: Artifact = Artifact {
    bytes: 1_624_555_275,
    sha: "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69",
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3-turbo.bin",
};
struct Artifact<'a> {
    bytes: u64,
    sha: &'a str,
    url: &'a str,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum OfflineModelPhase {
    Checking,
    Available,
    Downloading,
    Paused,
    Interrupted,
    InsufficientSpace,
    Verifying,
    Activating,
    Ready,
    VerificationFailed,
    ActivationFailed,
    StorageFailed,
}
use OfflineModelPhase as Phase;

#[derive(Clone)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct OfflineModelStatus {
    pub phase: OfflineModelPhase,
    pub received: u64,
    pub total: u64,
    pub needed_bytes: u64,
    pub active: bool,
    pub installed_bytes: u64,
    pub busy: bool,
}
struct State {
    status: OfflineModelStatus,
    model: Option<Arc<OfflineSpeechModel>>,
}
struct Shared {
    dir: PathBuf,
    state: Mutex<State>,
    pause: AtomicBool,
    start_after_check: AtomicBool,
}
impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn phase(&self, phase: Phase) {
        self.lock().status.phase = phase;
    }
    fn part(&self) -> PathBuf {
        self.dir.join(format!("{}.part", MODEL.sha))
    }
}
static INSTALLATIONS: LazyLock<Mutex<HashMap<PathBuf, Weak<Shared>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct OfflineModelInstallation {
    shared: Arc<Shared>,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
impl OfflineModelInstallation {
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn new(directory: String) -> Arc<Self> {
        let dir = PathBuf::from(directory).join("SpeechModels");
        let mut entries = INSTALLATIONS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(shared) = entries.get(&dir).and_then(Weak::upgrade) {
            return Arc::new(Self { shared });
        }
        entries.retain(|_, v| v.strong_count() > 0);
        let shared = Arc::new(Shared {
            dir: dir.clone(),
            pause: AtomicBool::new(false),
            start_after_check: AtomicBool::new(false),
            state: Mutex::new(State {
                model: None,
                status: OfflineModelStatus {
                    phase: Phase::Checking,
                    received: 0,
                    total: MODEL.bytes,
                    needed_bytes: 0,
                    active: false,
                    installed_bytes: 0,
                    busy: true,
                },
            }),
        });
        entries.insert(dir, Arc::downgrade(&shared));
        let task = shared.clone();
        std::thread::spawn(move || finish(&task, recover(&task)));
        Arc::new(Self { shared })
    }
    pub fn status(&self) -> OfflineModelStatus {
        self.shared.lock().status.clone()
    }
    pub fn active_model(&self) -> Result<Arc<OfflineSpeechModel>, TranscribeError> {
        self.shared
            .lock()
            .model
            .clone()
            .ok_or(TranscribeError::ModelMissing)
    }
    pub fn start_download(&self) {
        let mut state = self.shared.lock();
        if state.status.phase == Phase::Checking {
            self.shared.start_after_check.store(true, Ordering::Release);
        }
        if state.status.busy || state.status.phase == Phase::Ready {
            return;
        }
        state.status.busy = true;
        state.status.phase = Phase::Downloading;
        state.status.needed_bytes = 0;
        self.shared.pause.store(false, Ordering::Release);
        let task = self.shared.clone();
        let busy = crate::lifecycle::busy_guard("model_install");
        std::thread::spawn(move || {
            let _busy = busy;
            finish(&task, install(&task))
        });
    }
    pub fn pause_download(&self) {
        let state = self.shared.lock();
        if state.status.busy && state.status.phase == Phase::Downloading {
            self.shared.pause.store(true, Ordering::Release);
        }
    }
    pub fn remove_model(&self) -> Result<(), TranscribeError> {
        let mut state = self.shared.lock();
        if state.status.busy
            || state
                .model
                .as_ref()
                .is_some_and(|m| Arc::strong_count(m) > 1)
        {
            return Err(TranscribeError::Other);
        }
        if self.shared.dir.exists() {
            let file = open_lease(&self.shared.dir).map_err(|_| TranscribeError::Other)?;
            file.try_lock().map_err(|_| TranscribeError::Other)?;
            // Remove the commit pointer before unlinking any generation.
            remove_if_present(&self.shared.dir.join("active.json"))
                .map_err(|_| TranscribeError::Other)?;
            state.model = None;
            state.status.active = false;
            state.status.installed_bytes = 0;
            for entry in fs::read_dir(&self.shared.dir).map_err(|_| TranscribeError::Other)? {
                let path = entry.map_err(|_| TranscribeError::Other)?.path();
                if managed_file(&path) {
                    remove_if_present(&path).map_err(|_| TranscribeError::Other)?;
                }
            }
            remove_if_present(&self.shared.dir.join("intent"))
                .map_err(|_| TranscribeError::Other)?;
        }
        state.status.phase = Phase::Available;
        state.status.received = 0;
        state.status.needed_bytes = 0;
        Ok(())
    }
}

fn managed_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|v| v.to_str()),
        Some("bin" | "part")
    ) && path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(valid_sha)
}
fn valid_sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        v => v,
    }
}
fn atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!(".{name}.new"));
    let mut file = File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, dir.join(name))?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}
fn open_lease(dir: &Path) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("install.lock"))
}

#[derive(Serialize, Deserialize)]
struct Installed {
    sha: String,
    bytes: u64,
}
fn path_for(dir: &Path, digest: &str) -> PathBuf {
    dir.join(format!("{digest}.bin"))
}
fn verified(path: &Path, size: u64, expected: &str) -> Result<(), Phase> {
    let mut file = File::open(path).map_err(|_| Phase::StorageFailed)?;
    if file.metadata().map_err(|_| Phase::StorageFailed)?.len() != size {
        return Err(Phase::VerificationFailed);
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|_| Phase::StorageFailed)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    if format!("{:x}", hash.finalize()) == expected {
        Ok(())
    } else {
        Err(Phase::VerificationFailed)
    }
}

fn activate(shared: &Shared, path: &Path) -> Result<Arc<OfflineSpeechModel>, Phase> {
    shared.phase(Phase::Activating);
    OfflineSpeechModel::open(path.to_string_lossy().into_owned())
        .map_err(|_| Phase::ActivationFailed)
}
fn set_active(shared: &Shared, model: Arc<OfflineSpeechModel>, bytes: u64) {
    let mut state = shared.lock();
    state.model = Some(model);
    state.status.active = true;
    state.status.installed_bytes = bytes;
}
fn recover(shared: &Shared) -> Result<Phase, Phase> {
    if let Ok(custom) = std::env::var("UGLI_SPEECH_MODEL_PATH") {
        let custom_path = PathBuf::from(&custom);
        if custom_path.is_file() {
            shared.phase(Phase::Activating);
            if let Ok(model) = OfflineSpeechModel::open_custom(custom) {
                let bytes = fs::metadata(&custom_path).map(|m| m.len()).unwrap_or(0);
                set_active(shared, model, bytes);
                shared.lock().status.received = bytes;
                shared.lock().status.total = bytes;
                return Ok(Phase::Ready);
            }
        }
    }
    if !shared.dir.try_exists().map_err(|_| Phase::StorageFailed)? {
        return Ok(Phase::Available);
    }
    // Opening another project or app instance can coincide with model verification
    // or installation. A background reader waits for the committed generation.
    let file = match File::open(shared.dir.join("install.lock")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => open_lease(&shared.dir),
        result => result,
    }
    .map_err(|_| Phase::StorageFailed)?;
    file.lock_shared().map_err(|_| Phase::StorageFailed)?;
    if let Some(phase) = inspect_installation(shared)? {
        return Ok(phase);
    }
    drop(file);

    // An interrupted download needs a writer. Recheck after upgrading: another
    // process may have finished or paused it while this worker was waiting.
    let writer = open_lease(&shared.dir).map_err(|_| Phase::StorageFailed)?;
    writer.lock().map_err(|_| Phase::StorageFailed)?;
    match inspect_installation(shared)? {
        Some(phase) => Ok(phase),
        None => download_locked(shared),
    }
}

fn inspect_installation(shared: &Shared) -> Result<Option<Phase>, Phase> {
    let active = shared.dir.join("active.json");
    let mut current = false;
    if active.try_exists().map_err(|_| Phase::StorageFailed)? {
        let receipt: Installed =
            serde_json::from_slice(&fs::read(&active).map_err(|_| Phase::StorageFailed)?)
                .map_err(|_| Phase::VerificationFailed)?;
        if !valid_sha(&receipt.sha) {
            return Err(Phase::VerificationFailed);
        }
        let path = path_for(&shared.dir, &receipt.sha);
        shared.phase(Phase::Verifying);
        verified(&path, receipt.bytes, &receipt.sha)?;
        set_active(shared, activate(shared, &path)?, receipt.bytes);
        current = receipt.sha == MODEL.sha;
    }
    let received = fs::metadata(shared.part()).map(|m| m.len()).unwrap_or(0);
    shared.lock().status.received = if current { MODEL.bytes } else { received };
    if current {
        return Ok(Some(Phase::Ready));
    }
    let intent = match fs::read_to_string(shared.dir.join("intent")) {
        Ok(intent) => intent,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(_) => return Err(Phase::StorageFailed),
    };
    Ok(match intent.as_str() {
        "download" => None,
        "paused" => Some(Phase::Paused),
        _ if received > 0 => Some(Phase::Interrupted),
        _ => Some(Phase::Available),
    })
}
fn finish(shared: &Arc<Shared>, result: Result<Phase, Phase>) {
    let phase = result.unwrap_or_else(|e| e);
    let mut state = shared.lock();
    state.status.busy = false;
    state.status.phase = phase;
    if shared.start_after_check.swap(false, Ordering::AcqRel) && phase == Phase::Available {
        state.status.busy = true;
        state.status.phase = Phase::Downloading;
        let task = shared.clone();
        let busy = crate::lifecycle::busy_guard("model_install");
        std::thread::spawn(move || {
            let _busy = busy;
            finish(&task, install(&task))
        });
    }
}
fn install(shared: &Shared) -> Result<Phase, Phase> {
    let writer = open_lease(&shared.dir).map_err(|_| Phase::StorageFailed)?;
    writer.lock().map_err(|_| Phase::StorageFailed)?;
    atomic(&shared.dir, "intent", b"download").map_err(|_| Phase::StorageFailed)?;
    download_locked(shared)
}
fn download_locked(shared: &Shared) -> Result<Phase, Phase> {
    let part = shared.part();
    let final_path = path_for(&shared.dir, MODEL.sha);
    shared.phase(Phase::Downloading);
    // A quit between renaming the verified file and committing active.json can
    // finish locally instead of fetching the same generation a second time.
    if !part.exists()
        && final_path.exists()
        && verified(&final_path, MODEL.bytes, MODEL.sha).is_ok()
    {
        return publish(shared, &final_path);
    }
    let result = transfer(
        &MODEL,
        &part,
        |received| {
            shared.lock().status.received = received;
            !shared.pause.load(Ordering::Acquire)
        },
        |needed| {
            shared.lock().status.needed_bytes = needed;
        },
    );
    if result == Err(Phase::Paused) {
        atomic(&shared.dir, "intent", b"paused").map_err(|_| Phase::StorageFailed)?;
    }
    result?;
    shared.phase(Phase::Verifying);
    if let Err(error) = verified(&part, MODEL.bytes, MODEL.sha) {
        if error == Phase::VerificationFailed {
            remove_if_present(&part).map_err(|_| Phase::StorageFailed)?;
            shared.lock().status.received = 0;
        }
        return Err(error);
    }
    // Loading the staged bytes is the activation check. Existing jobs retain
    // their old in-memory context until the new commit succeeds.
    let model = activate(shared, &part)?;
    fs::rename(&part, &final_path).map_err(|_| Phase::StorageFailed)?;
    commit(shared, model)
}
fn publish(shared: &Shared, path: &Path) -> Result<Phase, Phase> {
    commit(shared, activate(shared, path)?)
}
fn commit(shared: &Shared, model: Arc<OfflineSpeechModel>) -> Result<Phase, Phase> {
    let data = serde_json::to_vec(&Installed {
        sha: MODEL.sha.into(),
        bytes: MODEL.bytes,
    })
    .map_err(|_| Phase::StorageFailed)?;
    atomic(&shared.dir, "active.json", &data).map_err(|_| Phase::StorageFailed)?;
    set_active(shared, model, MODEL.bytes);
    shared.lock().status.received = MODEL.bytes;
    let _ = remove_if_present(&shared.dir.join("intent"));
    Ok(Phase::Ready)
}

fn transfer(
    model: &Artifact<'_>,
    part: &Path,
    mut progress: impl FnMut(u64) -> bool,
    mut shortage: impl FnMut(u64),
) -> Result<(), Phase> {
    let dir = part.parent().ok_or(Phase::StorageFailed)?;
    let mut offset = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if offset > model.bytes {
        remove_if_present(part).map_err(|_| Phase::StorageFailed)?;
        offset = 0;
    }
    if !progress(offset) {
        return Err(Phase::Paused);
    }
    if offset == model.bytes {
        return Ok(());
    }
    let mut space = |needed: u64| {
        let free = fs2::available_space(dir).map_err(|_| Phase::StorageFailed)?;
        if free < needed {
            shortage(needed - free);
            Err(Phase::InsufficientSpace)
        } else {
            Ok(())
        }
    };
    space(model.bytes - offset)?;
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(900))
        .build()
        .map_err(|_| Phase::Interrupted)?;
    let mut request = client
        .get(model.url)
        .header(header::ACCEPT_ENCODING, "identity");
    if offset > 0 {
        request = request.header(header::RANGE, format!("bytes={offset}-"));
    }
    let mut response = request.send().map_err(|_| Phase::Interrupted)?;
    match response.status() {
        StatusCode::PARTIAL_CONTENT => {
            let expected = format!("bytes {offset}-{}/{}", model.bytes - 1, model.bytes);
            if response
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                != Some(expected.as_str())
            {
                return Err(Phase::Interrupted);
            }
        }
        StatusCode::OK => {
            if offset > 0 {
                space(model.bytes - offset)?;
            }
            offset = 0;
        }
        _ => return Err(Phase::Interrupted),
    }
    if response
        .content_length()
        .is_some_and(|n| n != model.bytes - offset)
    {
        return Err(Phase::Interrupted);
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(offset > 0)
        .truncate(offset == 0)
        .open(part)
        .map_err(|_| Phase::StorageFailed)?;
    let mut buffer = vec![0; 128 * 1024];
    loop {
        if !progress(offset) {
            file.sync_data().map_err(|_| Phase::StorageFailed)?;
            return Err(Phase::Paused);
        }
        let n = response.read(&mut buffer).map_err(|_| Phase::Interrupted)?;
        if n == 0 {
            break;
        }
        if offset + n as u64 > model.bytes {
            return Err(Phase::VerificationFailed);
        }
        file.write_all(&buffer[..n]).map_err(|e| {
            if e.kind() == io::ErrorKind::StorageFull {
                Phase::InsufficientSpace
            } else {
                Phase::StorageFailed
            }
        })?;
        offset += n as u64;
    }
    file.sync_all().map_err(|_| Phase::StorageFailed)?;
    if offset != model.bytes {
        return Err(Phase::Interrupted);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        time::Instant,
    };
    fn temporary() -> PathBuf {
        let p = std::env::temp_dir().join(uuid::Uuid::now_v7().to_string());
        fs::create_dir(&p).unwrap();
        p
    }
    #[test]
    #[ignore = "downloads the pinned 1.62 GB model into a temporary profile"]
    fn live_install_resumes_activates_reopens_and_removes() {
        let dir = temporary();
        let wait = |installation: &OfflineModelInstallation,
                    done: &dyn Fn(&OfflineModelStatus) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(900);
            loop {
                let s = installation.status();
                if done(&s) {
                    return s;
                }
                assert!(
                    s.busy && Instant::now() < deadline,
                    "unexpected phase {:?}",
                    s.phase
                );
                std::thread::sleep(Duration::from_millis(15));
            }
        };
        let instance = || OfflineModelInstallation::new(dir.to_string_lossy().into());
        let manager = instance();
        wait(&manager, &|s| !s.busy);
        manager.start_download();
        wait(&manager, &|s| {
            s.phase == Phase::Downloading && s.received > 128 * 1024
        });
        manager.pause_download();
        let partial = wait(&manager, &|s| !s.busy);
        assert_eq!(partial.phase, Phase::Paused);
        drop(manager);
        let manager = instance();
        assert_eq!(wait(&manager, &|s| !s.busy).received, partial.received);
        manager.start_download();
        let installed = wait(&manager, &|s| !s.busy);
        assert_eq!(installed.phase, Phase::Ready);
        assert_eq!(installed.received, MODEL.bytes);
        let model = manager.active_model().unwrap();
        assert!(manager.remove_model().is_err());
        drop(model);
        drop(manager);
        let reopened = instance();
        assert!(wait(&reopened, &|s| !s.busy).active);
        reopened.remove_model().unwrap();
        assert!(reopened.active_model().is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn resumes_real_http_range_and_refuses_corrupt_bytes() {
        let dir = temporary();
        let path = dir.join("model.part");
        fs::write(&path, b"first ").unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model", server.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let (mut client, _) = server.accept().unwrap();
            let mut reader = BufReader::new(client.try_clone().unwrap());
            let mut line = String::new();
            let mut ranged = false;
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                ranged |= line.to_ascii_lowercase().starts_with("range: bytes=6-");
                line.clear();
            }
            assert!(ranged);
            client.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 6-10/11\r\nContent-Length: 5\r\n\r\nwords").unwrap();
        });
        let sha = format!("{:x}", Sha256::digest(b"first words"));
        let artifact = Artifact {
            bytes: 11,
            sha: &sha,
            url: &url,
        };
        assert_eq!(
            transfer(&artifact, &path, |_| false, |_| {}),
            Err(Phase::Paused)
        );
        assert_eq!(fs::read(&path).unwrap(), b"first ");
        transfer(&artifact, &path, |_| true, |_| {}).unwrap();
        thread.join().unwrap();
        verified(&path, 11, &sha).unwrap();
        fs::write(&path, b"wrong words").unwrap();
        assert_eq!(verified(&path, 11, &sha), Err(Phase::VerificationFailed));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn startup_waits_for_a_writer_then_reads_its_committed_state() {
        let dir = temporary();
        let root = dir.join("SpeechModels");
        let writer = open_lease(&root).unwrap();
        writer.lock().unwrap();
        let manager = OfflineModelInstallation::new(dir.to_string_lossy().into_owned());
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(manager.status().phase, Phase::Checking);
        fs::write(root.join("intent"), b"paused").unwrap();
        drop(writer);
        let deadline = Instant::now() + Duration::from_secs(3);
        while manager.status().busy {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(manager.status().phase, Phase::Paused);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    #[ignore = "requires the pinned offline model in UGLI_TEST_WHISPER_BLOB"]
    fn reuses_installed_whisper_after_a_busy_start_without_a_download() {
        let dir = temporary();
        let root = dir.join("SpeechModels");
        let writer = open_lease(&root).unwrap();
        writer.lock().unwrap();
        let instance = OfflineModelInstallation::new(dir.to_string_lossy().into_owned());
        let installed = path_for(&root, MODEL.sha);
        let source = std::env::var("UGLI_TEST_WHISPER_BLOB").expect("pinned offline speech model");
        if fs::hard_link(&source, &installed).is_err() {
            fs::copy(source, &installed).unwrap();
        }
        let receipt = Installed {
            sha: MODEL.sha.into(),
            bytes: MODEL.bytes,
        };
        atomic(&root, "active.json", &serde_json::to_vec(&receipt).unwrap()).unwrap();
        drop(writer);
        // The unoptimized test build hashes the full 1.6 GB production artifact.
        let deadline = Instant::now() + Duration::from_secs(240);
        while instance.status().busy {
            assert!(
                Instant::now() < deadline,
                "Model still in {:?}",
                instance.status().phase
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let status = instance.status();
        assert_eq!(status.phase, Phase::Ready);
        assert_eq!(status.installed_bytes, MODEL.bytes);
        assert!(instance.active_model().is_ok());
        assert!(!root.join("intent").exists() && !instance.shared.part().exists());
        drop(instance);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn projects_share_manager_and_a_paused_intent_survives_restart() {
        let dir = temporary();
        let root = dir.join("SpeechModels");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("intent"), b"paused").unwrap();
        fs::write(root.join(format!("{}.part", MODEL.sha)), b"saved").unwrap();
        let a = OfflineModelInstallation::new(dir.to_string_lossy().into());
        let b = OfflineModelInstallation::new(dir.to_string_lossy().into());
        assert!(Arc::ptr_eq(&a.shared, &b.shared));
        let deadline = Instant::now() + Duration::from_secs(3);
        while a.status().busy {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(b.status().phase, Phase::Paused);
        assert_eq!(b.status().received, 5);
        assert!(a.active_model().is_err());
        a.remove_model().unwrap();
        assert_eq!(b.status().phase, Phase::Available);
        assert!(!root.join("intent").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}

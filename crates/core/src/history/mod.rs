//! PC-side file history and snapshots ("the PC is the device's memory").
//!
//! Layout under `<app data>/history/`:
//! - `config.json` (optional): size policy, see [`HistoryConfig`].
//! - `<device id>/device.json`: non-secret endpoint description.
//! - `<device id>/blobs/<sha256[0..2]>/<sha256>`: content-addressed file bytes.
//! - `<device id>/versions/<version id>.json`: one small manifest per recorded state.
//! - `<device id>/snapshots/<snapshot id>.json`: named manifests pointing at blobs.
//!
//! The device id is the stable connection profile id (`store::profile_id`), so
//! history survives reconnects. Recording happens through a write interceptor
//! installed on a driver's write source ([`attach`]).
mod hook;
mod ops;

pub use hook::attach;
pub use ops::{
    HistoryRequest, descriptors, dispatch, operations, operations_for_session, request_schema,
};

use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// Size policy. Loaded from `<app data>/history/config.json` when present;
/// every field is optional there (camelCase names).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct HistoryConfig {
    /// Files larger than this are not stored; a `skipped` state is recorded instead.
    pub max_file_bytes: u64,
    /// Total unique blob bytes per device. Oldest versions are pruned first.
    pub max_device_bytes: u64,
    /// Maximum version manifests per device. Oldest are pruned first.
    pub max_versions: usize,
    /// Default and upper bound for files captured by one snapshot.
    pub snapshot_max_files: usize,
    /// Default and upper bound for bytes captured by one snapshot.
    pub snapshot_max_bytes: u64,
}
impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            max_file_bytes: 1024 * 1024,
            max_device_bytes: 64 * 1024 * 1024,
            max_versions: 10_000,
            snapshot_max_files: 2000,
            snapshot_max_bytes: 16 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Before,
    After,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    /// Content stored under `sha256`.
    Present,
    /// The path did not exist; restoring this state deletes the file.
    Absent,
    /// Content was not captured (`reason` says why); cannot be restored.
    Skipped,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    /// Recorded before the device write; still pending if the process stopped.
    Pending,
    Completed,
    /// The device write failed; the "before" state is still the likely current state.
    Failed,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub id: String,
    pub device: String,
    pub path: String,
    pub phase: Phase,
    pub state: State,
    pub size: Option<u64>,
    pub mode: Option<String>,
    pub sha256: Option<String>,
    pub timestamp: u64,
    /// Operation that caused the change, e.g. `files.write`.
    pub operation: String,
    /// Shared by the before/after manifests of one write.
    pub change: String,
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotFile {
    pub path: String,
    pub size: u64,
    pub mode: Option<String>,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub id: String,
    pub name: String,
    pub device: String,
    pub created_at: u64,
    pub roots: Vec<String>,
    pub max_files: usize,
    pub max_bytes: u64,
    pub max_file_bytes: u64,
    pub total_bytes: u64,
    pub truncated: bool,
    pub files: Vec<SnapshotFile>,
    pub skipped: Vec<Skipped>,
    /// Directories above the roots that were not plain directories when the
    /// snapshot was taken (for example a symbolic link). Every other
    /// directory above a root must still be a directory for a restore.
    #[serde(default)]
    pub ancestors: Vec<Ancestor>,
}
/// A path above a snapshot root and what it was when the snapshot was taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ancestor {
    pub path: String,
    /// `files.stat` type then: `link`, `file` or `special`.
    pub kind: String,
    /// Target of a link, when the device could read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// What a hook captured for one path.
#[derive(Clone)]
pub(crate) enum Capture {
    Present {
        sha: String,
        size: u64,
        mode: Option<String>,
        bytes: Arc<Vec<u8>>,
    },
    Absent,
    Skipped {
        reason: String,
        size: Option<u64>,
        mode: Option<String>,
    },
}
/// Start of the reason of a capture that failed (as opposed to one skipped
/// by policy); such failures are reported as history warnings.
const CAPTURE_FAILED: &str = "capture failed";
impl Capture {
    /// Content in hand; `sha` is its sha256.
    fn present(sha: String, bytes: Arc<Vec<u8>>, mode: Option<String>) -> Self {
        Capture::Present {
            sha,
            size: bytes.len() as u64,
            mode,
            bytes,
        }
    }
    fn failed(error: &str, size: Option<u64>, mode: Option<String>) -> Self {
        Capture::Skipped {
            reason: format!("{CAPTURE_FAILED}: {error}"),
            size,
            mode,
        }
    }
}
/// Skip reason of a file above the `maxFileBytes` limit.
fn too_large(limit: u64) -> String {
    format!("larger than maxFileBytes ({limit} bytes)")
}

pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn valid_id(value: &str, prefix: char) -> bool {
    value.starts_with(prefix)
        && value.len() <= 64
        && value[1..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
pub(crate) fn new_id(prefix: char) -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst) % 1_000_000;
    let random = uuid::Uuid::new_v4().simple().to_string();
    // Lexicographic order equals creation order within a process.
    format!("{prefix}{:013}{sequence:06}-{}", crate::now(), &random[..8])
}
fn io(error: std::io::Error) -> String {
    format!("history store: {error}")
}
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or("history store: invalid path")?;
    create_private_dir(parent)?;
    let temp = parent.join(format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp).map_err(io)?;
        file.write_all(bytes).map_err(io)?;
        file.sync_all().map_err(io)?;
        fs::rename(&temp, path).map_err(io)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(io)
}

/// Exclusive per-device lock shared between processes (desktop and MCP).
struct DeviceLock(#[allow(dead_code)] fs::File);
impl DeviceLock {
    fn open(directory: &Path) -> std::io::Result<fs::File> {
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(directory.join(".lock"))
    }
    /// Take an exclusive or a shared `flock` on `file`.
    #[cfg_attr(not(unix), allow(unused_variables))]
    fn lock(file: fs::File, exclusive: bool) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let operation = if exclusive {
                libc::LOCK_EX
            } else {
                libc::LOCK_SH
            };
            if unsafe { libc::flock(file.as_raw_fd(), operation) } != 0 {
                return Err(io(std::io::Error::last_os_error()));
            }
        }
        Ok(Self(file))
    }
    fn acquire(directory: &Path) -> Result<Self> {
        create_private_dir(directory)?;
        Self::lock(Self::open(directory).map_err(io)?, true)
    }
    /// Shared lock for readers, so a read never observes a prune half-way
    /// (a manifest still listed while its blob is already removed). `None`
    /// when the device has no history directory yet; nothing is created.
    fn shared(directory: &Path) -> Result<Option<Self>> {
        match Self::open(directory) {
            Ok(file) => Self::lock(file, false).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io(e)),
        }
    }
}
/// A manifest refers to content that is no longer stored.
const BLOB_GONE: &str = "CONFLICT: history store: the content of this version is no longer stored (pruned or removed); list the versions again";

pub struct History {
    root: PathBuf,
    pub config: HistoryConfig,
}
impl History {
    /// Open `<directory>/history`, reading its optional `config.json`.
    pub fn open(directory: &Path) -> Result<Self> {
        let root = directory.join("history");
        let config = match fs::read(root.join("config.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("INVALID_REQUEST: history/config.json: {e}"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HistoryConfig::default(),
            Err(e) => return Err(io(e)),
        };
        Ok(Self { root, config })
    }
    /// Use an explicit configuration (tests and embedders).
    pub fn with_config(directory: &Path, config: HistoryConfig) -> Self {
        Self {
            root: directory.join("history"),
            config,
        }
    }
    /// The shared desktop/MCP application data directory.
    pub fn default_location() -> Result<Self> {
        Self::open(&crate::html_apps::default_directory()?)
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    fn device_dir(&self, device: &str) -> Result<PathBuf> {
        if !crate::app_state::stable_target(device) {
            return Err("INVALID_REQUEST: device must be a stable connection id (profile-<sha256> or local)".into());
        }
        Ok(self.root.join(device))
    }
    pub fn devices(&self) -> Result<Vec<Value>> {
        let mut devices = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(devices),
            Err(e) => return Err(io(e)),
        };
        for entry in entries {
            let entry = entry.map_err(io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.path().is_dir() || !crate::app_state::stable_target(&name) {
                continue;
            }
            let identity = fs::read(entry.path().join("device.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .unwrap_or(Value::Null);
            let versions = fs::read_dir(entry.path().join("versions"))
                .map(|d| d.count())
                .unwrap_or(0);
            let snapshots = fs::read_dir(entry.path().join("snapshots"))
                .map(|d| d.count())
                .unwrap_or(0);
            devices.push(json!({"device":name,"identity":identity,"versions":versions,"snapshots":snapshots,"bytes":self.blob_bytes(&entry.path())?}));
        }
        devices.sort_by(|a, b| a["device"].as_str().cmp(&b["device"].as_str()));
        Ok(devices)
    }
    /// Record a non-secret description of the endpoint for humans.
    pub fn describe_device(&self, device: &str, identity: &Value) -> Result<()> {
        let directory = self.device_dir(device)?;
        let path = directory.join("device.json");
        let bytes = serde_json::to_vec_pretty(identity).map_err(|e| e.to_string())?;
        if fs::read(&path).ok().as_deref() == Some(bytes.as_slice()) {
            return Ok(());
        }
        let _lock = DeviceLock::acquire(&directory)?;
        write_atomic(&path, &bytes)
    }
    fn blob_path(directory: &Path, sha: &str) -> PathBuf {
        directory.join("blobs").join(&sha[..2]).join(sha)
    }
    /// Stored content by sha256. A missing blob is a `CONFLICT` (pruned
    /// between listing and reading); a corrupt one is an error, never wrong
    /// content.
    pub fn blob(&self, device: &str, sha: &str) -> Result<Vec<u8>> {
        if !valid_sha(sha) {
            return Err("INVALID_REQUEST: invalid sha256".into());
        }
        let directory = self.device_dir(device)?;
        let _lock = DeviceLock::shared(&directory)?;
        Self::read_blob(&directory, sha)
    }
    fn read_blob(directory: &Path, sha: &str) -> Result<Vec<u8>> {
        let bytes = match fs::read(Self::blob_path(directory, sha)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(BLOB_GONE.into()),
            Err(e) => return Err(io(e)),
        };
        if sha256(&bytes) != sha {
            return Err("history store: content blob is corrupt".into());
        }
        Ok(bytes)
    }
    /// One version and its stored content, read under one lock so pruning by
    /// another process cannot remove the content in between.
    pub fn version_content(&self, device: &str, id: &str) -> Result<(Version, Option<Vec<u8>>)> {
        if !valid_id(id, 'v') {
            return Err("INVALID_REQUEST: invalid version id".into());
        }
        let directory = self.device_dir(device)?;
        let _lock = DeviceLock::shared(&directory)?;
        let version = Self::read_version(&directory, id)?;
        let content = match (&version.state, &version.sha256) {
            (State::Present, Some(sha)) if valid_sha(sha) => {
                Some(Self::read_blob(&directory, sha)?)
            }
            (State::Present, _) => return Err("history store: version has no content".into()),
            _ => None,
        };
        Ok((version, content))
    }
    /// Store `bytes` under their sha256. A blob already at that name counts
    /// as stored only when it holds exactly these bytes; a damaged one
    /// (truncated, overwritten) is replaced, since it may be the only undo copy.
    fn put_blob(directory: &Path, bytes: &[u8]) -> Result<String> {
        let sha = sha256(bytes);
        let path = Self::blob_path(directory, &sha);
        let intact = fs::metadata(&path)
            .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
            && fs::read(&path).is_ok_and(|stored| stored == bytes);
        if !intact {
            write_atomic(&path, bytes)?;
        }
        Ok(sha)
    }
    fn blob_bytes(&self, directory: &Path) -> Result<u64> {
        Ok(Self::blob_sizes(directory)?.values().sum())
    }
    fn blob_sizes(directory: &Path) -> Result<HashMap<String, u64>> {
        let mut sizes = HashMap::new();
        let Ok(prefixes) = fs::read_dir(directory.join("blobs")) else {
            return Ok(sizes);
        };
        for prefix in prefixes {
            let prefix = prefix.map_err(io)?;
            if !prefix.path().is_dir() {
                continue;
            }
            for blob in fs::read_dir(prefix.path()).map_err(io)? {
                let blob = blob.map_err(io)?;
                let name = blob.file_name().to_string_lossy().into_owned();
                if valid_sha(&name) {
                    sizes.insert(name, blob.metadata().map_err(io)?.len());
                }
            }
        }
        Ok(sizes)
    }

    fn manifest(&self, directory: &Path, version: &Version) -> Result<()> {
        write_atomic(
            &directory
                .join("versions")
                .join(format!("{}.json", version.id)),
            &serde_json::to_vec(version).map_err(|e| e.to_string())?,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn make_version(
        &self,
        directory: &Path,
        device: &str,
        path: &str,
        phase: Phase,
        operation: &str,
        change: &str,
        capture: &Capture,
        cause: Option<String>,
    ) -> Result<Version> {
        let mut version = Version {
            id: new_id('v'),
            device: device.into(),
            path: path.into(),
            phase,
            state: State::Absent,
            size: None,
            mode: None,
            sha256: None,
            timestamp: crate::now(),
            operation: operation.into(),
            change: change.into(),
            outcome: Outcome::Pending,
            cause,
            reason: None,
            error: None,
        };
        match capture {
            Capture::Absent => {}
            Capture::Skipped { reason, size, mode } => {
                version.state = State::Skipped;
                version.reason = Some(reason.clone());
                version.size = *size;
                version.mode = mode.clone();
            }
            Capture::Present {
                sha,
                size,
                mode,
                bytes,
            } => {
                if *size > self.config.max_file_bytes {
                    version.state = State::Skipped;
                    version.reason = Some(too_large(self.config.max_file_bytes));
                } else {
                    Self::put_blob(directory, bytes)?;
                    version.state = State::Present;
                    version.sha256 = Some(sha.clone());
                }
                version.size = Some(*size);
                version.mode = mode.clone();
            }
        }
        Ok(version)
    }
    /// Store the state before a device write (outcome `pending`).
    pub(crate) fn begin(
        &self,
        device: &str,
        path: &str,
        operation: &str,
        change: &str,
        capture: &Capture,
        cause: Option<String>,
    ) -> Result<Version> {
        let directory = self.device_dir(device)?;
        let _lock = DeviceLock::acquire(&directory)?;
        let version = self.make_version(
            &directory,
            device,
            path,
            Phase::Before,
            operation,
            change,
            capture,
            cause,
        )?;
        self.manifest(&directory, &version)?;
        Ok(version)
    }
    /// Close a change: mark `before` completed or failed and store the after state.
    pub(crate) fn finish(
        &self,
        before: &mut Version,
        result: std::result::Result<Option<&Capture>, &str>,
    ) -> Result<Option<Version>> {
        let directory = self.device_dir(&before.device)?;
        let _lock = DeviceLock::acquire(&directory)?;
        let mut after = None;
        match result {
            Ok(capture) => {
                before.outcome = Outcome::Completed;
                if let Some(capture) = capture {
                    let mut version = self.make_version(
                        &directory,
                        &before.device,
                        &before.path,
                        Phase::After,
                        &before.operation,
                        &before.change,
                        capture,
                        before.cause.clone(),
                    )?;
                    version.outcome = Outcome::Completed;
                    self.manifest(&directory, &version)?;
                    after = Some(version);
                }
            }
            Err(error) => {
                before.outcome = Outcome::Failed;
                before.error = Some(error.chars().take(1000).collect());
            }
        }
        self.manifest(&directory, before)?;
        let mut protect = vec![before.id.clone()];
        protect.extend(after.iter().map(|v| v.id.clone()));
        self.prune(&directory, &protect)?;
        Ok(after)
    }

    pub fn versions(&self, device: &str) -> Result<Vec<Version>> {
        let directory = self.device_dir(device)?;
        let _lock = DeviceLock::shared(&directory)?;
        Self::load_versions(&directory)
    }
    fn load_versions(directory: &Path) -> Result<Vec<Version>> {
        let mut versions = Vec::new();
        let entries = match fs::read_dir(directory.join("versions")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(versions),
            Err(e) => return Err(io(e)),
        };
        for entry in entries {
            let entry = entry.map_err(io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") || name.starts_with('.') {
                continue;
            }
            // A concurrently pruned manifest simply disappears from the list.
            if let Ok(bytes) = fs::read(entry.path())
                && let Ok(version) = serde_json::from_slice::<Version>(&bytes)
            {
                versions.push(version);
            }
        }
        versions.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(versions)
    }
    pub fn version(&self, device: &str, id: &str) -> Result<Version> {
        if !valid_id(id, 'v') {
            return Err("INVALID_REQUEST: invalid version id".into());
        }
        let directory = self.device_dir(device)?;
        let _lock = DeviceLock::shared(&directory)?;
        Self::read_version(&directory, id)
    }
    fn read_version(directory: &Path, id: &str) -> Result<Version> {
        let bytes = fs::read(directory.join("versions").join(format!("{id}.json")))
            .map_err(|_| "INVALID_REQUEST: unknown history version for this device")?;
        serde_json::from_slice(&bytes).map_err(|_| "history store: corrupt version manifest".into())
    }
    /// Correct the recorded mode of a version after the fact (a restore whose
    /// mode fix ran after the content was recorded).
    pub(crate) fn set_mode(&self, device: &str, id: &str, mode: Option<String>) -> Result<()> {
        let directory = self.device_dir(device)?;
        let _lock = DeviceLock::acquire(&directory)?;
        let mut version = Self::read_version(&directory, id)?;
        if version.mode != mode {
            version.mode = mode;
            self.manifest(&directory, &version)?;
        }
        Ok(())
    }

    pub(crate) fn save_snapshot(
        &self,
        snapshot: &Snapshot,
        blobs: &[std::sync::Arc<Vec<u8>>],
    ) -> Result<()> {
        let directory = self.device_dir(&snapshot.device)?;
        let _lock = DeviceLock::acquire(&directory)?;
        for bytes in blobs {
            Self::put_blob(&directory, bytes)?;
        }
        write_atomic(
            &directory
                .join("snapshots")
                .join(format!("{}.json", snapshot.id)),
            &serde_json::to_vec(snapshot).map_err(|e| e.to_string())?,
        )?;
        self.prune(&directory, &[])
    }
    pub fn snapshots(&self, device: &str) -> Result<Vec<Snapshot>> {
        let directory = self.device_dir(device)?;
        let _lock = DeviceLock::shared(&directory)?;
        Self::load_snapshots(&directory)
    }
    fn load_snapshots(directory: &Path) -> Result<Vec<Snapshot>> {
        let mut snapshots = Vec::new();
        let entries = match fs::read_dir(directory.join("snapshots")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(snapshots),
            Err(e) => return Err(io(e)),
        };
        for entry in entries {
            let entry = entry.map_err(io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") || name.starts_with('.') {
                continue;
            }
            let bytes = fs::read(entry.path()).map_err(io)?;
            snapshots.push(
                serde_json::from_slice(&bytes)
                    .map_err(|_| "history store: corrupt snapshot manifest")?,
            );
        }
        snapshots.sort_by(|a: &Snapshot, b| a.id.cmp(&b.id));
        Ok(snapshots)
    }
    pub fn snapshot(&self, device: &str, id: &str) -> Result<Snapshot> {
        if !valid_id(id, 's') {
            return Err("INVALID_REQUEST: invalid snapshot id".into());
        }
        let bytes = fs::read(
            self.device_dir(device)?
                .join("snapshots")
                .join(format!("{id}.json")),
        )
        .map_err(|_| "INVALID_REQUEST: unknown snapshot for this device")?;
        serde_json::from_slice(&bytes)
            .map_err(|_| "history store: corrupt snapshot manifest".into())
    }
    pub fn delete_snapshot(&self, device: &str, id: &str) -> Result<()> {
        self.snapshot(device, id)?;
        let directory = self.device_dir(device)?;
        let _lock = DeviceLock::acquire(&directory)?;
        fs::remove_file(directory.join("snapshots").join(format!("{id}.json"))).map_err(io)?;
        self.prune(&directory, &[])
    }

    /// Remove unreferenced blobs, then the oldest versions until both caps hold.
    /// Snapshots are never pruned automatically; their blobs count toward the cap.
    /// Must be called with the device lock held.
    fn prune(&self, directory: &Path, protect: &[String]) -> Result<()> {
        let sizes = Self::blob_sizes(directory)?;
        let total: u64 = sizes.values().sum();
        let count = fs::read_dir(directory.join("versions"))
            .map(|d| d.count())
            .unwrap_or(0);
        if total <= self.config.max_device_bytes && count <= self.config.max_versions {
            return Ok(());
        }
        let versions = Self::load_versions(directory)?;
        let pinned: HashSet<String> = Self::load_snapshots(directory)?
            .into_iter()
            .flat_map(|s| s.files.into_iter().map(|f| f.sha256))
            .collect();
        let mut references: HashMap<String, usize> = HashMap::new();
        for sha in versions.iter().filter_map(|v| v.sha256.clone()) {
            *references.entry(sha).or_default() += 1;
        }
        let mut total = total;
        for (sha, size) in &sizes {
            if !references.contains_key(sha) && !pinned.contains(sha) {
                let _ = fs::remove_file(Self::blob_path(directory, sha));
                total -= size;
            }
        }
        let mut count = versions.len();
        let recent_pending = crate::now().saturating_sub(60 * 60 * 1000);
        for version in &versions {
            if total <= self.config.max_device_bytes && count <= self.config.max_versions {
                break;
            }
            if protect.contains(&version.id)
                || (version.outcome == Outcome::Pending && version.timestamp > recent_pending)
            {
                continue;
            }
            fs::remove_file(
                directory
                    .join("versions")
                    .join(format!("{}.json", version.id)),
            )
            .map_err(io)?;
            count -= 1;
            if let Some(sha) = &version.sha256
                && let Some(n) = references.get_mut(sha)
            {
                *n -= 1;
                if *n == 0 && !pinned.contains(sha) {
                    let _ = fs::remove_file(Self::blob_path(directory, sha));
                    total -= sizes.get(sha).copied().unwrap_or(0);
                }
            }
        }
        Ok(())
    }
}

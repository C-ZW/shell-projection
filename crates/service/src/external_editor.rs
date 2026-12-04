//! Native-only external text editing. Remote copies remain recoverable until explicitly untracked.
use crate::{Event, Result, Service, Session, devices, history, valid_session};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shell_projection_core::{
    api::SessionRef,
    operations::{ReadOperation as R, WriteOperation as W},
    target::{MAX_FILE, absolute_path},
};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);
fn identifier() -> String {
    format!(
        "{:x}-{:x}-{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    )
}
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 100 && id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    id: String,
    device_label: String,
    path: String,
    local_path: String,
    remote: bool,
    session: SessionRef,
    version: String,
    created_at: u64,
    updated_at: u64,
    status: String,
    runtime: String,
}
impl Record {
    fn public(&self) -> Value {
        let mut value = json!(self);
        value.as_object_mut().unwrap().remove("runtime");
        value
    }
}
pub struct Store {
    root: PathBuf,
    runtime: String,
    /// Held for a whole writeback, which talks to the device without the
    /// store lock: writebacks run one at a time, so a second save of a copy
    /// reads the version the first one stored, and list, open, reopen and
    /// remove never wait for a device.
    save_gate: Arc<Mutex<()>>,
}
const STALE_COPY: &str =
    "STALE_SESSION: 副本屬於先前連線；請保留本機副本，重新開啟來源檔案並合併變更";
fn private_directory(path: &Path) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err("外部編輯副本目錄無效".into());
        }
    } else {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(path).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())
}
fn bounded_read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("僅支援一般檔案，不讀取符號連結".into());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut bytes = Vec::new();
    options
        .open(path)
        .map_err(|e| e.to_string())?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > limit {
        return Err("文字編輯器上限為 1 MiB".into());
    }
    Ok(bytes)
}
fn copy_content(path: &Path) -> Result<String> {
    let bytes = bounded_read(path, MAX_FILE)?;
    if bytes.contains(&0) {
        return Err("外部編輯副本包含二進位內容，請另存為 UTF-8 純文字".into());
    }
    String::from_utf8(bytes).map_err(|_| "外部編輯副本不是 UTF-8，請另存為 UTF-8 純文字".into())
}
fn launch(service: &Service, path: &Path) -> Result<()> {
    #[cfg(debug_assertions)]
    if let Some(root) = &service.test_root
        && !root.join("demo-mode").exists()
    {
        return fs::write(
            root.join("external-editor-launched.txt"),
            path.to_string_lossy().as_bytes(),
        )
        .map_err(|e| e.to_string());
    }
    #[cfg(not(debug_assertions))]
    let _ = service;
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/usr/bin/open")
            .arg("-t")
            .arg(path)
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "無法啟動預設文字編輯器：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err("外部文字編輯器目前僅支援 macOS".into())
    }
}
impl Store {
    pub fn new(directory: &Path) -> Self {
        Self {
            root: directory.join("external-editor"),
            runtime: identifier(),
            save_gate: Arc::new(Mutex::new(())),
        }
    }
    fn prepare(&self) -> Result<()> {
        fs::create_dir_all(self.root.parent().ok_or("副本目錄無效")?).map_err(|e| e.to_string())?;
        private_directory(&self.root)
    }
    fn directory(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            return Err("INVALID_REQUEST: 副本 ID 無效".into());
        }
        Ok(self.root.join(id))
    }
    fn read(&self, id: &str) -> Result<Record> {
        let directory = self.directory(id)?;
        let metadata = fs::symlink_metadata(&directory).map_err(|e| e.to_string())?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err("副本目錄無效".into());
        }
        let bytes = bounded_read(&directory.join("record.json"), 64 * 1024)?;
        let record: Record =
            serde_json::from_slice(&bytes).map_err(|_| "外部編輯副本記錄格式無效，原檔案已保留")?;
        let local = Path::new(&record.local_path);
        if record.id != id
            || !record.remote
            || local.parent() != Some(directory.as_path())
            || local.file_name().is_none()
            || local.file_name().is_some_and(|name| name == "record.json")
            || absolute_path(&record.path)? != record.path
            || record.version.len() != 64
            || !record.version.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("外部編輯副本記錄格式無效，原檔案已保留".into());
        }
        Ok(record)
    }
    fn write(&self, record: &Record) -> Result<()> {
        let directory = self.directory(&record.id)?;
        let temp = directory.join(format!(".record-{}.tmp", identifier()));
        let bytes = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
        write_new(&temp, &bytes)?;
        let result = fs::rename(&temp, directory.join("record.json")).map_err(|e| e.to_string());
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
    fn list(&self) -> Result<Vec<Record>> {
        self.scan().map(|(records, _)| records)
    }
    fn scan(&self) -> Result<(Vec<Record>, Vec<String>)> {
        if !self.root.exists() {
            return Ok((Vec::new(), Vec::new()));
        }
        self.prepare()?;
        let mut records = Vec::new();
        let mut warnings = Vec::new();
        for entry in fs::read_dir(&self.root).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if !entry.path().join("record.json").exists() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().into_owned();
            let mut record = match self.read(&id) {
                Ok(record) => record,
                Err(error) => {
                    warnings.push(format!(
                        "副本記錄 {id} 無法讀取，檔案已保留於 {}：{error}",
                        entry.path().display()
                    ));
                    continue;
                }
            };
            if !Path::new(&record.local_path).exists() {
                record.status = "missing".into();
            } else if record.runtime != self.runtime {
                record.status = "stale_session".into();
            }
            records.push(record);
        }
        records.sort_by_key(|record| std::cmp::Reverse(record.created_at));
        Ok((records, warnings))
    }
    fn create(&self, current: &Session, path: &str, document: &Value) -> Result<Record> {
        self.prepare()?;
        if self.list()?.len() >= 128 {
            return Err("最多可追蹤 128 個外部編輯副本；請移除不再需要的清單項目".into());
        }
        let id = identifier();
        let directory = self.directory(&id)?;
        private_directory(&directory)?;
        let name = Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("document.txt");
        let mut filename = String::from("copy-");
        for c in name.chars() {
            let c = if c.is_control() || c == '/' || c == '\\' {
                '_'
            } else {
                c
            };
            if filename.len() + c.len_utf8() > 180 {
                if let Some(extension) = Path::new(name).extension().and_then(|s| s.to_str())
                    && extension.len() <= 16
                    && extension.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    filename.push('.');
                    filename.push_str(extension);
                }
                break;
            }
            filename.push(c);
        }
        let local = directory.join(filename);
        let content = document["content"].as_str().ok_or("文字內容無效")?;
        if content.len() > MAX_FILE || content.contains('\0') {
            return Err("文字內容無效或超過 1 MiB".into());
        }
        write_new(&local, content.as_bytes())?;
        let now = shell_projection_core::now();
        let record = Record {
            id,
            device_label: current.profile["label"].as_str().unwrap_or("Device").into(),
            path: path.into(),
            local_path: local.to_string_lossy().into_owned(),
            remote: true,
            session: SessionRef {
                id: current.profile_id.clone(),
                generation: current.generation,
            },
            version: document["version"].as_str().ok_or("檔案版本無效")?.into(),
            created_at: now,
            updated_at: now,
            status: "pending".into(),
            runtime: self.runtime.clone(),
        };
        self.write(&record)?;
        Ok(record)
    }
    fn status(&self, record: &mut Record, status: &str) -> Result<()> {
        record.status = status.into();
        record.updated_at = shell_projection_core::now();
        self.write(record)
    }
    /// The record is stale: its connection is gone or replaced. Persisted, so
    /// the list says so after the session disappears.
    fn stale(&self, record: &mut Record) -> Result<String> {
        self.status(record, "stale_session")?;
        Ok(STALE_COPY.into())
    }
    /// Phase 1 of a writeback, under the store lock: the record, checked
    /// against the session, and the local text to write.
    fn begin_save(
        &self,
        id: &str,
        current: &Session,
        valid: impl Fn() -> bool,
    ) -> Result<(Record, String)> {
        let mut record = self.read(id)?;
        if record.runtime != self.runtime
            || record.session.id != current.profile_id
            || record.session.generation != current.generation
            || !current.driver.transport.connected()
            || !valid()
        {
            return Err(self.stale(&mut record)?);
        }
        let content = copy_content(Path::new(&record.local_path))?;
        Ok((record, content))
    }
    /// Phase 3, under the store lock: record what the device answered. The
    /// copy may have been untracked while the device was written; the write
    /// still happened, so the result is returned but the record is not
    /// brought back.
    fn finish_save(&self, mut record: Record, written: Result<Value>) -> Result<Record> {
        let tracked = self.read(&record.id).is_ok();
        match written {
            Ok(document) => {
                record.version = document["version"].as_str().ok_or("寫回版本無效")?.into();
                if tracked {
                    self.status(&mut record, "saved")?;
                } else {
                    record.status = "saved".into();
                }
                Ok(record)
            }
            Err(error) => {
                let status = if error.starts_with("CONFLICT:") {
                    "conflict"
                } else {
                    "error"
                };
                if tracked {
                    self.status(&mut record, status)?;
                }
                Err(format!("{error}；本機副本已保留：{}", record.local_path))
            }
        }
    }
    fn remove(&self, id: &str) -> Result<()> {
        let _record = self.read(id)?;
        fs::rename(
            self.directory(id)?.join("record.json"),
            self.directory(id)?.join("untracked.json"),
        )
        .map_err(|e| e.to_string())
    }
}
/// How the device write of a writeback ended.
enum Written {
    /// The device stored the text; its answer.
    Stored(Value),
    /// The device refused or failed.
    Failed(String),
    /// The session changed around the write; the record is left as it was.
    Abandoned(String),
}
/// Phase 2 of a writeback: the device write, in the session's write queue.
/// Runs without the store lock.
fn write_back(
    current: &Session,
    record: &Record,
    content: &str,
    valid: impl Fn() -> bool,
) -> Written {
    let Ok(_write) = current.writes.lock() else {
        return Written::Abandoned("修改佇列錯誤".into());
    };
    if !valid() {
        return Written::Abandoned("STALE_SESSION: 裝置連線已變更，本機副本已保留".into());
    }
    match current.driver.write.invoke(
        W::Save,
        json!({"path":record.path,"content":content,"version":record.version}),
    ) {
        Ok(document) if valid() => Written::Stored(document),
        Ok(_) => {
            Written::Abandoned("STALE_SESSION: 寫回期間連線已變更；結果未知，本機副本已保留".into())
        }
        Err(error) => Written::Failed(error),
    }
}
/// The whole writeback of one copy. The store lock is held for the local
/// steps only, never across the device write.
fn save(service: &Service, id: &str) -> Result<Value> {
    let lock = || {
        service
            .external_editor
            .lock()
            .map_err(|_| String::from("外部編輯鎖錯誤"))
    };
    let gate = lock()?.save_gate.clone();
    let _gate = gate.lock().map_err(|_| "外部編輯鎖錯誤")?;
    let record = lock()?.read(id)?;
    // A session that is gone is as stale as one that was replaced.
    let Ok(current) = devices::session(service, &record.session.id) else {
        let store = lock()?;
        let mut record = store.read(id)?;
        return Err(store.stale(&mut record)?);
    };
    let valid = || valid_session(service, &current);
    let (record, content) = lock()?.begin_save(id, &current, valid)?;
    match write_back(&current, &record, &content, valid) {
        Written::Abandoned(error) => Err(error),
        Written::Stored(document) => {
            // As a normal save does: say so when its history is incomplete.
            history::notify_warning(service, &current, &document);
            lock()?
                .finish_save(record, Ok(document))
                .map(|record| record.public())
        }
        Written::Failed(error) => lock()?
            .finish_save(record, Err(error))
            .map(|record| record.public()),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenRequest {
    session: SessionRef,
    path: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdRequest {
    id: String,
}
pub fn dispatch(service: &Service, command: &str, payload: Value) -> Result<Value> {
    let state = service;
    if command == "external-editor-open" {
        let request: OpenRequest =
            serde_json::from_value(payload).map_err(|_| "INVALID_REQUEST: 外部編輯參數無效")?;
        let current = devices::session(service, &request.session.id)?;
        if current.generation != request.session.generation {
            return Err("STALE_SESSION: 裝置連線已變更".into());
        }
        let path = absolute_path(&request.path)?;
        let info = current.info.lock().map_err(|_| "裝置資訊鎖錯誤")?.clone();
        shell_projection_core::api::require(&current.driver.capabilities(&info), "files.read")?;
        let document = current.driver.read.invoke(R::Read, json!(path))?.json()?;
        if !valid_session(service, &current) {
            return Err("STALE_SESSION: 讀取期间連線已變更".into());
        }
        if current.profile["type"] == "local" {
            launch(service, Path::new(&path))?;
            let now = shell_projection_core::now();
            return Ok(
                json!({"id":identifier(),"deviceLabel":current.profile["label"],"path":path,"localPath":path,"remote":false,"session":request.session,"version":document["version"],"createdAt":now,"updatedAt":now,"status":"opened"}),
            );
        }
        shell_projection_core::api::require(&current.driver.capabilities(&info), "files.write")?;
        let store = state.external_editor.lock().map_err(|_| "外部編輯鎖錯誤")?;
        let mut record = store.create(&current, &path, &document)?;
        if let Err(error) = launch(service, Path::new(&record.local_path)) {
            store.status(&mut record, "launch_failed")?;
            return Err(format!("{error}；本機副本已保留：{}", record.local_path));
        }
        return Ok(record.public());
    }
    let store = state.external_editor.lock().map_err(|_| "外部編輯鎖錯誤")?;
    if command == "external-editor-list" {
        if !payload.is_object() || payload.as_object().is_some_and(|object| !object.is_empty()) {
            return Err("INVALID_REQUEST: 清單參數需為空物件".into());
        }
        let (mut records, warnings) = store.scan()?;
        if !warnings.is_empty() {
            state.emit(Event::Notice(warnings.join("\n")));
        }
        for record in &mut records {
            if record.status != "missing"
                && !devices::session(service, &record.session.id)
                    .is_ok_and(|session| session.generation == record.session.generation)
            {
                record.status = "stale_session".into();
            }
        }
        return Ok(json!(
            records.iter().map(Record::public).collect::<Vec<_>>()
        ));
    }
    let request: IdRequest =
        serde_json::from_value(payload).map_err(|_| "INVALID_REQUEST: 副本參數無效")?;
    match command {
        "external-editor-reopen" => {
            let record = store.read(&request.id)?;
            copy_content(Path::new(&record.local_path))?;
            launch(service, Path::new(&record.local_path))?;
            Ok(record.public())
        }
        "external-editor-save" => {
            drop(store);
            save(service, &request.id)
        }
        "external-editor-remove" => {
            store.remove(&request.id)?;
            Ok(Value::Null)
        }
        _ => Err("INVALID_REQUEST: 未知外部編輯操作".into()),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use shell_projection_core::target::Driver;
    use std::os::unix::fs::PermissionsExt;

    impl Store {
        /// The three phases of `save`, one after the other without a service.
        fn save(&self, id: &str, current: &Session, valid: impl Fn() -> bool) -> Result<Record> {
            let (record, content) = self.begin_save(id, current, &valid)?;
            match write_back(current, &record, &content, &valid) {
                Written::Abandoned(error) => Err(error),
                Written::Stored(document) => self.finish_save(record, Ok(document)),
                Written::Failed(error) => self.finish_save(record, Err(error)),
            }
        }
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("shell-projection-external-test-{}", identifier()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn session() -> Session {
        let driver = Driver::macos().unwrap();
        let info = driver
            .read
            .invoke(R::Info, Value::Null)
            .unwrap()
            .json()
            .unwrap();
        Session {
            profile: json!({"type":"ssh","label":"Test device"}),
            info: Mutex::new(info),
            profile_id: "test-device".into(),
            driver: driver.into(),
            generation: 7,
            writes: Default::default(),
            serial: None,
        }
    }
    fn create(store: &Store, current: &Session, source: &Path) -> Record {
        let document = current
            .driver
            .read
            .invoke(R::Read, json!(source))
            .unwrap()
            .json()
            .unwrap();
        store
            .create(current, source.to_str().unwrap(), &document)
            .unwrap()
    }
    #[test]
    fn copies_are_private_persisted_and_untracking_keeps_edited_text() {
        let fixture = Fixture::new();
        let store = Store::new(&fixture.0);
        let current = session();
        let source = fixture.0.join("quote's 文件\nname.txt");
        fs::write(&source, "original").unwrap();
        let record = create(&store, &current, &source);
        assert_eq!(
            fs::metadata(&store.root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(store.directory(&record.id).unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&record.local_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        fs::write(&record.local_path, "recovered edits").unwrap();
        let restarted = Store::new(&fixture.0);
        let recovered = restarted.list().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].status, "stale_session");
        assert!(
            restarted
                .save(&record.id, &current, || true)
                .unwrap_err()
                .starts_with("STALE_SESSION:")
        );
        assert_eq!(fs::read_to_string(&source).unwrap(), "original");
        restarted.remove(&record.id).unwrap();
        assert!(restarted.list().unwrap().is_empty());
        assert_eq!(
            fs::read_to_string(record.local_path).unwrap(),
            "recovered edits"
        );
    }
    #[test]
    fn explicit_writeback_uses_original_version_and_preserves_conflicting_copy() {
        let fixture = Fixture::new();
        let store = Store::new(&fixture.0);
        let current = session();
        let source = fixture.0.join("remote.txt");
        fs::write(&source, "original").unwrap();
        let record = create(&store, &current, &source);
        fs::write(&record.local_path, "first edit").unwrap();
        let saved = store.save(&record.id, &current, || true).unwrap();
        assert_ne!(saved.version, record.version);
        assert_eq!(saved.status, "saved");
        assert_eq!(fs::read_to_string(&source).unwrap(), "first edit");
        fs::write(&record.local_path, "second edit").unwrap();
        fs::write(&source, "someone else's edit").unwrap();
        assert!(
            store
                .save(&record.id, &current, || true)
                .unwrap_err()
                .starts_with("CONFLICT:")
        );
        assert_eq!(fs::read_to_string(&source).unwrap(), "someone else's edit");
        assert_eq!(
            fs::read_to_string(&record.local_path).unwrap(),
            "second edit"
        );
        assert_eq!(store.read(&record.id).unwrap().status, "conflict");
    }
    #[test]
    fn invalid_copies_and_changed_sessions_cannot_write_to_source() {
        let fixture = Fixture::new();
        let store = Store::new(&fixture.0);
        let mut current = session();
        let source = fixture.0.join("remote.txt");
        fs::write(&source, "original").unwrap();
        let record = create(&store, &current, &source);
        for bytes in [vec![0], vec![0xff], vec![b'x'; MAX_FILE + 1]] {
            fs::write(&record.local_path, bytes).unwrap();
            assert!(store.save(&record.id, &current, || true).is_err());
            assert_eq!(fs::read_to_string(&source).unwrap(), "original");
        }
        fs::write(&record.local_path, "new edit").unwrap();
        current.generation += 1;
        assert!(
            store
                .save(&record.id, &current, || true)
                .unwrap_err()
                .starts_with("STALE_SESSION:")
        );
        assert_eq!(fs::read_to_string(&source).unwrap(), "original");
        current.generation -= 1;
        assert!(
            store
                .save(&record.id, &current, || false)
                .unwrap_err()
                .starts_with("STALE_SESSION:")
        );
        fs::remove_file(&record.local_path).unwrap();
        std::os::unix::fs::symlink(&source, &record.local_path).unwrap();
        assert!(store.save(&record.id, &current, || true).is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), "original");
    }
    #[test]
    fn tampered_tracking_paths_are_rejected_without_removing_external_files() {
        let fixture = Fixture::new();
        let store = Store::new(&fixture.0);
        let current = session();
        let source = fixture.0.join("remote.txt");
        fs::write(&source, "original").unwrap();
        let mut record = create(&store, &current, &source);
        record.local_path = source.to_string_lossy().into_owned();
        store.write(&record).unwrap();
        assert!(store.read(&record.id).is_err());
        assert!(store.remove(&record.id).is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), "original");
        assert!(store.directory("../escape").is_err());
    }
    #[test]
    fn corrupt_record_does_not_block_healthy_recovery_or_new_unicode_copies() {
        let fixture = Fixture::new();
        let store = Store::new(&fixture.0);
        let current = session();
        let source = fixture.0.join("source.txt");
        fs::write(&source, "original").unwrap();
        let corrupt = create(&store, &current, &source);
        fs::write(
            store.directory(&corrupt.id).unwrap().join("record.json"),
            "broken JSON",
        )
        .unwrap();
        let document = current
            .driver
            .read
            .invoke(R::Read, json!(source))
            .unwrap()
            .json()
            .unwrap();
        let long_name = format!("/{}.txt", "中".repeat(120));
        let healthy = store.create(&current, &long_name, &document).unwrap();
        let (records, warnings) = store.scan().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, healthy.id);
        assert_eq!(warnings.len(), 1);
        assert_eq!(fs::read_to_string(corrupt.local_path).unwrap(), "original");
        let name = Path::new(&healthy.local_path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        assert!(name.len() < 255);
        assert!(name.ends_with(".txt"));
    }

    /// Through the whole service: `dispatch`, the registry and a transport
    /// the test can hold in the middle of the device write.
    mod service_level {
        use super::*;
        use crate::{Host, Prompt, ServiceConfig};
        use shell_projection_core::{
            target::Platform,
            transport::{CommandOutput, ExecOptions, LocalTransport, Transport, silent_events},
        };
        use std::sync::{
            Arc,
            atomic::AtomicBool,
            mpsc::{Receiver, Sender, channel},
        };
        use std::time::Duration;

        struct Notices(Mutex<Vec<String>>);
        impl Host for Notices {
            fn emit(&self, event: Event) -> bool {
                if let Event::Notice(message) = event {
                    self.0.lock().unwrap().push(message);
                }
                true
            }
            fn confirm(&self, _: Prompt) -> bool {
                false
            }
        }
        /// Local transport that stops in front of the publishing `mv` while armed.
        struct Gated {
            local: LocalTransport,
            armed: AtomicBool,
            entered: Mutex<Sender<()>>,
            release: Mutex<Receiver<()>>,
        }
        impl Transport for Gated {
            fn exec(
                &self,
                command: &str,
                options: ExecOptions,
            ) -> shell_projection_core::Result<CommandOutput> {
                if command.contains("mv -f") && self.armed.load(Ordering::SeqCst) {
                    self.entered.lock().unwrap().send(()).unwrap();
                    let _ = self
                        .release
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(30));
                }
                self.local.exec(command, options)
            }
            fn connected(&self) -> bool {
                self.local.connected()
            }
            fn disconnect(&self) {
                self.local.disconnect();
            }
        }
        struct Rig {
            fixture: Fixture,
            service: Arc<Service>,
            notices: Arc<Notices>,
            transport: Arc<Gated>,
            entered: Receiver<()>,
            release: Sender<()>,
        }
        impl Rig {
            fn new() -> Self {
                let fixture = Fixture::new();
                let notices = Arc::new(Notices(Mutex::new(Vec::new())));
                let service = Service::new(
                    ServiceConfig {
                        data_dir: fixture.0.join("data"),
                        app_dir_override: None,
                        #[cfg(debug_assertions)]
                        test_root: None,
                    },
                    notices.clone(),
                );
                let (entered_tx, entered) = channel();
                let (release, release_rx) = channel();
                let transport = Arc::new(Gated {
                    local: LocalTransport::new(silent_events()),
                    armed: AtomicBool::new(false),
                    entered: Mutex::new(entered_tx),
                    release: Mutex::new(release_rx),
                });
                Self {
                    fixture,
                    service,
                    notices,
                    transport,
                    entered,
                    release,
                }
            }
            fn connect(&self, id: &str) -> Arc<Session> {
                let driver = Driver::new(self.transport.clone(), Platform::Mac, "local").unwrap();
                let info = driver
                    .read
                    .invoke(R::Info, Value::Null)
                    .unwrap()
                    .json()
                    .unwrap();
                let current = Arc::new(Session {
                    profile: json!({"type":"ssh","label":"Test device"}),
                    info: Mutex::new(info),
                    profile_id: id.into(),
                    driver: driver.into(),
                    generation: 1,
                    writes: Default::default(),
                    serial: None,
                });
                self.service
                    .sessions
                    .lock()
                    .unwrap()
                    .insert(id.into(), current.clone());
                current
            }
            /// A tracked copy of a fresh remote file, edited locally.
            fn tracked(&self, current: &Session, edited: &str) -> (Record, PathBuf) {
                let source = self.fixture.0.join("remote.txt");
                fs::write(&source, "original").unwrap();
                let record = create(
                    &self.service.external_editor.lock().unwrap(),
                    current,
                    &source,
                );
                fs::write(&record.local_path, edited).unwrap();
                (record, source)
            }
            fn status(&self, id: &str) -> String {
                self.service
                    .external_editor
                    .lock()
                    .unwrap()
                    .read(id)
                    .unwrap()
                    .status
            }
        }
        impl Drop for Rig {
            fn drop(&mut self) {
                let _ = self.release.send(());
                self.service.shutdown();
            }
        }
        fn within<T: Send + 'static>(
            seconds: u64,
            work: impl FnOnce() -> T + Send + 'static,
        ) -> Option<T> {
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                let _ = tx.send(work());
            });
            rx.recv_timeout(Duration::from_secs(seconds)).ok()
        }

        #[test]
        fn writeback_surfaces_incomplete_history_like_a_normal_save() {
            let rig = Rig::new();
            let current = rig.connect("dev");
            current.driver.write.set_interceptor(Some(Arc::new(
                |_op, input, proceed: &dyn Fn(Value) -> shell_projection_core::Result<Value>| {
                    let mut result = proceed(input)?;
                    result["historyWarning"] = json!("disk full");
                    Ok(result)
                },
            )));
            let (record, source) = rig.tracked(&current, "edited");
            let saved = rig
                .service
                .dispatch("external-editor-save", json!({"id":record.id}))
                .unwrap();
            assert_eq!(saved["status"], "saved");
            assert_eq!(fs::read_to_string(&source).unwrap(), "edited");
            let notices = rig.notices.0.lock().unwrap().clone();
            assert!(
                notices.iter().any(|n| n.contains("disk full")),
                "no history warning notice: {notices:?}"
            );
        }

        #[test]
        fn saving_a_copy_of_a_disconnected_session_records_stale_session() {
            let rig = Rig::new();
            let current = rig.connect("dev");
            let (record, source) = rig.tracked(&current, "edited");
            rig.service.sessions.lock().unwrap().remove("dev");
            let error = rig
                .service
                .dispatch("external-editor-save", json!({"id":record.id}))
                .unwrap_err();
            assert!(error.starts_with("STALE_SESSION:"), "{error}");
            assert_eq!(rig.status(&record.id), "stale_session");
            assert_eq!(fs::read_to_string(&source).unwrap(), "original");
            assert_eq!(fs::read_to_string(&record.local_path).unwrap(), "edited");
        }

        #[test]
        fn a_slow_writeback_does_not_block_the_other_editor_commands() {
            let rig = Rig::new();
            let current = rig.connect("dev");
            let (record, source) = rig.tracked(&current, "edited");
            rig.transport.armed.store(true, Ordering::SeqCst);
            let service = rig.service.clone();
            let id = record.id.clone();
            let saver = std::thread::spawn(move || {
                service.dispatch("external-editor-save", json!({"id":id}))
            });
            rig.entered
                .recv_timeout(Duration::from_secs(20))
                .expect("the save reached the device");
            let service = rig.service.clone();
            let listed = within(3, move || {
                service.dispatch("external-editor-list", json!({}))
            });
            rig.release.send(()).unwrap();
            let saved = saver.join().unwrap().unwrap();
            let listed = listed
                .expect("list answers while a save is writing to the device")
                .unwrap();
            assert_eq!(listed.as_array().unwrap().len(), 1);
            assert_eq!(saved["status"], "saved");
            assert_eq!(rig.status(&record.id), "saved");
            assert_eq!(fs::read_to_string(&source).unwrap(), "edited");
        }

        #[test]
        fn untracking_during_a_writeback_is_not_undone_by_it() {
            let rig = Rig::new();
            let current = rig.connect("dev");
            let (record, source) = rig.tracked(&current, "edited");
            rig.transport.armed.store(true, Ordering::SeqCst);
            let service = rig.service.clone();
            let id = record.id.clone();
            let saver = std::thread::spawn(move || {
                service.dispatch("external-editor-save", json!({"id":id}))
            });
            rig.entered
                .recv_timeout(Duration::from_secs(20))
                .expect("the save reached the device");
            let service = rig.service.clone();
            let id = record.id.clone();
            let removed = within(3, move || {
                service.dispatch("external-editor-remove", json!({"id":id}))
            });
            rig.release.send(()).unwrap();
            let saved = saver.join().unwrap();
            removed
                .expect("remove answers while a save is writing to the device")
                .unwrap();
            // The device write had started: it lands, and the copy stays on disk.
            assert!(saved.is_ok(), "{saved:?}");
            assert_eq!(fs::read_to_string(&source).unwrap(), "edited");
            assert!(Path::new(&record.local_path).exists());
            let listed = rig
                .service
                .dispatch("external-editor-list", json!({}))
                .unwrap();
            assert!(listed.as_array().unwrap().is_empty(), "{listed}");
        }
    }
}

//! Native-only external text editing. Remote copies remain recoverable until explicitly untracked.
use crate::{DesktopState, Result, Session, devices, valid_session};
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
    sync::atomic::{AtomicU64, Ordering},
};
use tauri::{Emitter, Manager};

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
}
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
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x100); // O_NOFOLLOW on macOS.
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
fn launch(app: &tauri::AppHandle, path: &Path) -> Result<()> {
    #[cfg(debug_assertions)]
    if let Some(root) = &app.state::<DesktopState>().smoke
        && !root.join("demo-mode").exists()
    {
        return fs::write(
            root.join("external-editor-launched.txt"),
            path.to_string_lossy().as_bytes(),
        )
        .map_err(|e| e.to_string());
    }
    #[cfg(not(debug_assertions))]
    let _ = app;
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
    fn save(&self, id: &str, current: &Session, valid: impl Fn() -> bool) -> Result<Record> {
        let mut record = self.read(id)?;
        if record.runtime != self.runtime
            || record.session.id != current.profile_id
            || record.session.generation != current.generation
            || !current.driver.transport.connected()
            || !valid()
        {
            self.status(&mut record, "stale_session")?;
            return Err(
                "STALE_SESSION: 副本屬於先前連線；請保留本機副本，重新開啟來源檔案並合併變更"
                    .into(),
            );
        }
        let content = copy_content(Path::new(&record.local_path))?;
        let _write = current.writes.lock().map_err(|_| "修改佇列錯誤")?;
        if !valid() {
            return Err("STALE_SESSION: 裝置連線已變更，本機副本已保留".into());
        }
        let result = current.driver.write.invoke(
            W::Save,
            json!({"path":record.path,"content":content,"version":record.version}),
        );
        match result {
            Ok(document) => {
                if !valid() {
                    return Err(
                        "STALE_SESSION: 寫回期間連線已變更；結果未知，本機副本已保留".into(),
                    );
                }
                record.version = document["version"].as_str().ok_or("寫回版本無效")?.into();
                self.status(&mut record, "saved")?;
                Ok(record)
            }
            Err(error) => {
                let status = if error.starts_with("CONFLICT:") {
                    "conflict"
                } else {
                    "error"
                };
                self.status(&mut record, status)?;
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
pub fn dispatch(app: &tauri::AppHandle, command: &str, payload: Value) -> Result<Value> {
    let state = app.state::<DesktopState>();
    if command == "external-editor-open" {
        let request: OpenRequest =
            serde_json::from_value(payload).map_err(|_| "INVALID_REQUEST: 外部編輯參數無效")?;
        let current = devices::session(app, &request.session.id)?;
        if current.generation != request.session.generation {
            return Err("STALE_SESSION: 裝置連線已變更".into());
        }
        let path = absolute_path(&request.path)?;
        let info = current.info.lock().map_err(|_| "装置資訊鎖錯誤")?.clone();
        shell_projection_core::api::require(&current.driver.capabilities(&info), "files.read")?;
        let document = current.driver.read.invoke(R::Read, json!(path))?.json()?;
        if !valid_session(app, &current) {
            return Err("STALE_SESSION: 讀取期间連線已變更".into());
        }
        if current.profile["type"] == "local" {
            launch(app, Path::new(&path))?;
            let now = shell_projection_core::now();
            return Ok(
                json!({"id":identifier(),"deviceLabel":current.profile["label"],"path":path,"localPath":path,"remote":false,"session":request.session,"version":document["version"],"createdAt":now,"updatedAt":now,"status":"opened"}),
            );
        }
        shell_projection_core::api::require(&current.driver.capabilities(&info), "files.write")?;
        let store = state.external_editor.lock().map_err(|_| "外部編輯鎖錯誤")?;
        let mut record = store.create(&current, &path, &document)?;
        if let Err(error) = launch(app, Path::new(&record.local_path)) {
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
            let _ = app.emit_to("main", "notice", warnings.join("\n"));
        }
        for record in &mut records {
            if record.status != "missing"
                && !devices::session(app, &record.session.id)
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
            launch(app, Path::new(&record.local_path))?;
            Ok(record.public())
        }
        "external-editor-save" => {
            let record = store.read(&request.id)?;
            let current = devices::session(app, &record.session.id)?;
            store
                .save(&request.id, &current, || valid_session(app, &current))
                .map(|record| record.public())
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
    use std::{os::unix::fs::PermissionsExt, sync::Mutex};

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
            driver,
            generation: 7,
            writes: Mutex::new(()),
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
}

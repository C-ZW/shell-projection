//! Desktop adapter for PC-side file history (see docs/history.md).
//!
//! The core crate owns recording, storage, diff and restore. This module only
//! decides where the store lives, attaches the recorder to every desktop
//! session, and routes the renderer's `history-read` / `history-write` commands
//! to the core's operation envelope (the same one MCP exposes).
use crate::{CLOSING, Event, Result, Service, Session, devices};
use serde_json::Value;
use shell_projection_core::{
    history::{self, History, HistoryRequest},
    operation_catalog::SourceKind,
    target::Driver,
};
use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool, atomic::Ordering},
};

pub struct DesktopHistory {
    directory: PathBuf,
    /// The "record file history" preference (default on).
    pub enabled: AtomicBool,
}

/// Where the history store lives. It is the application data directory that
/// MCP also uses (`SHELL_PROJECTION_APP_DIR` or the platform default), so both
/// processes share one store. Under smoke tests the data directory is the
/// isolated `<root>/profile`, and the environment override is ignored so tests
/// can never write into the real user directory.
pub fn history_directory(data: &Path, env_override: Option<OsString>, smoke: bool) -> PathBuf {
    match env_override {
        Some(path) if !smoke => PathBuf::from(path),
        _ => data.to_path_buf(),
    }
}

impl DesktopHistory {
    pub fn new(directory: PathBuf, enabled: bool) -> Self {
        Self {
            directory,
            enabled: AtomicBool::new(enabled),
        }
    }
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }
    /// Open the store. The size policy is re-read on each use.
    pub fn open(&self) -> Result<Arc<History>> {
        History::open(&self.directory).map(Arc::new)
    }
}

/// Non-secret endpoint description stored next to the history of one device.
/// Mirrors the MCP adapter: no authentication method, key path or password.
pub fn identity(profile: &Value, info: &Value) -> Value {
    let mut identity = serde_json::Map::new();
    for key in ["type", "host", "port", "username", "path", "baudRate"] {
        if let Some(value) = profile.get(key) {
            identity.insert(key.into(), value.clone());
        }
    }
    identity.insert("hostname".into(), info["hostname"].clone());
    Value::Object(identity)
}

/// Attach (or, when recording is off, detach) history recording on a driver.
/// Returns a warning when recording could not be attached.
pub fn set_recording(
    history: &DesktopHistory,
    driver: &Driver,
    device: &str,
    profile: &Value,
    info: &Value,
) -> Option<String> {
    if !history.enabled() {
        driver.write.set_interceptor(None);
        driver.read.set_observer(None);
        return None;
    }
    history
        .open()
        .and_then(|store| history::attach(driver, store, device, &identity(profile, info)))
        .err()
}

/// Apply the preference to one session's driver. Takes the session's write
/// lock (the one the dispatcher holds around every write, restores included),
/// so recording never changes in the middle of a write and a restore that
/// started recorded stays recorded, and undoable, to its end.
fn apply_to_session(history: &DesktopHistory, current: &Session) -> Option<String> {
    let _write = current
        .writes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let info = current.info.lock().map(|i| i.clone()).unwrap_or_default();
    set_recording(
        history,
        &current.driver,
        &current.profile_id,
        &current.profile,
        &info,
    )
}

/// Register a connecting session and apply the preference to it. The preference
/// update only walks registered sessions, so a change that lands between the
/// first application and the registration would be missed; applying again after
/// the insert closes that gap (no lock is held across the two steps, and the
/// application itself reads the preference under the session's write lock).
/// Returns the warning of the last application.
pub(crate) fn register_session(
    service: &Service,
    current: &Arc<Session>,
) -> Result<Option<String>> {
    register_with(
        &service.history,
        &service.sessions,
        &service.closing,
        current,
        || {},
    )
}

fn register_with(
    history: &DesktopHistory,
    sessions: &Mutex<HashMap<String, Arc<Session>>>,
    closing: &AtomicBool,
    current: &Arc<Session>,
    after_attach: impl FnOnce(),
) -> Result<Option<String>> {
    apply_to_session(history, current);
    after_attach();
    let replaced = {
        let mut sessions = sessions.lock().map_err(|_| "連線鎖錯誤")?;
        // Share the lock with mark_closing: either shutdown drains this
        // session, or this connection is refused and never enters the map.
        if closing.load(Ordering::SeqCst) {
            return Err(CLOSING.into());
        }
        sessions.insert(current.profile_id.clone(), current.clone())
    };
    // A dropped transport may publish an event that reads the registry.
    drop(replaced);
    Ok(apply_to_session(history, current))
}

/// Show the warning of an attach, if any, as a notice. A failure never blocks
/// the session.
pub fn report_attach(service: &Service, current: &Session, warning: Option<String>) {
    if let Some(warning) = warning {
        notice(
            service,
            current,
            &format!(
                "{} {warning}",
                service.tr("無法記錄檔案歷史：", "File history could not be recorded:")
            ),
        );
    }
}

/// Re-apply the preference to every connected session (after a preference change).
pub fn apply_preference(service: &Service) {
    let sessions: Vec<Arc<Session>> = service
        .sessions
        .lock()
        .map(|sessions| sessions.values().cloned().collect())
        .unwrap_or_default();
    for current in sessions {
        report_attach(
            service,
            &current,
            apply_to_session(&service.history, &current),
        );
    }
}

fn notice(service: &Service, current: &Session, message: &str) {
    let label = current.profile["label"].as_str().unwrap_or("Device");
    service.emit(Event::Notice(format!("{label}: {message}")));
}

/// The extracted warning of a write result, if the write could not be fully recorded.
pub fn warning_of(result: &Value) -> Option<&str> {
    result.get("historyWarning").and_then(Value::as_str)
}

/// Surface `historyWarning` from a write result as a non-blocking notice.
pub fn notify_warning(service: &Service, current: &Session, result: &Value) {
    if let Some(warning) = warning_of(result) {
        notice(
            service,
            current,
            &format!(
                "{} {warning}",
                service.tr(
                    "已寫入裝置，但歷史紀錄不完整：",
                    "Saved to the device, but its history is incomplete:"
                )
            ),
        );
    }
}

/// Parse and validate the renderer's envelope. Returns the request and its device.
pub fn parse_request(payload: Value) -> Result<(HistoryRequest, Option<String>)> {
    let request: HistoryRequest = serde_json::from_value(payload)
        .map_err(|error| format!("INVALID_REQUEST: Invalid history request: {error}"))?;
    if request.api_version != 1 {
        return Err("INVALID_REQUEST: Unsupported API version".into());
    }
    let device = request.device()?;
    Ok((request, device))
}

pub fn dispatch(service: &Service, command: &str, payload: Value) -> Result<Value> {
    let source = match command {
        "history-read" => SourceKind::Read,
        "history-write" => SourceKind::Write,
        _ => return Err("UNSUPPORTED_OPERATION: Unknown history command".into()),
    };
    let (request, device) = parse_request(payload)?;
    // PC-side reads and snapshot deletion need only the store, not a session.
    let store = service.history.open()?;
    let current = match &request.session {
        Some(reference) => {
            let current = devices::session(service, &reference.id)?;
            if current.generation != reference.generation {
                return Err("STALE_SESSION: The device connection has changed".into());
            }
            Some(current)
        }
        None => None,
    };
    // Restores write the device: serialize them with every other desktop write,
    // and re-check the session under that queue before writing (a serial
    // release and the next takeover hold it too), as `session::write` does.
    let _write = match (&current, source, request.operation.as_str()) {
        (Some(current), SourceKind::Write, "history.restore") => {
            let guard = current
                .writes
                .lock()
                .map_err(|_| "Write queue lock failed")?;
            if !crate::valid_session(service, current) {
                return Err("STALE_SESSION: The device connection has changed".into());
            }
            Some(guard)
        }
        _ => None,
    };
    let result = history::dispatch(
        &store,
        source,
        &request.operation,
        device.as_deref(),
        current.as_ref().map(|current| &*current.driver),
        request.input,
    )?;
    if let Some(current) = &current
        && !crate::valid_session(service, current)
    {
        return Err(
            "STALE_SESSION: The device disconnected during the operation; the result is unknown, check the device before retrying"
                .into(),
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(target_os = "macos")]
    use shell_projection_core::operations::WriteOperation as W;

    #[cfg(target_os = "macos")]
    fn temp(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "sp-desktop-history-{name}-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn smoke_data_directory_wins_over_environment_override() {
        let data = Path::new("/data/profile");
        let env = Some(OsString::from("/real/app-dir"));
        assert_eq!(
            history_directory(data, env.clone(), true),
            PathBuf::from("/data/profile")
        );
        assert_eq!(
            history_directory(data, env, false),
            PathBuf::from("/real/app-dir")
        );
        assert_eq!(history_directory(data, None, false), data);
    }

    #[test]
    fn identity_keeps_endpoint_and_drops_secrets() {
        let profile = json!({"type":"ssh","host":"h","port":22,"username":"u","auth":"key","keyPath":"/k","password":"p","label":"L"});
        let identity = identity(&profile, &json!({"hostname":"box"}));
        assert_eq!(
            identity,
            json!({"type":"ssh","host":"h","port":22,"username":"u","hostname":"box"})
        );
    }

    #[test]
    fn requests_are_validated_before_dispatch() {
        let bad_version = json!({"apiVersion":2,"operation":"history.devices","input":null});
        assert!(
            parse_request(bad_version)
                .unwrap_err()
                .starts_with("INVALID_REQUEST")
        );
        let unknown = json!({"apiVersion":1,"operation":"history.devices","extra":1});
        assert!(parse_request(unknown).is_err());
        let mismatch = json!({"apiVersion":1,"operation":"history.files","device":"local","session":{"id":"profile-aa","generation":1}});
        assert!(parse_request(mismatch).is_err());
        let ok = json!({"apiVersion":1,"operation":"history.files","device":"local"});
        assert_eq!(parse_request(ok).unwrap().1.as_deref(), Some("local"));
    }

    #[test]
    fn warnings_come_from_write_results_only() {
        assert_eq!(warning_of(&json!({"historyWarning":"x"})), Some("x"));
        assert_eq!(warning_of(&json!({"path":"/a"})), None);
        assert_eq!(warning_of(&Value::Null), None);
    }

    #[test]
    fn a_connection_cannot_register_after_shutdown_starts() {
        let history = DesktopHistory::new(PathBuf::new(), false);
        let sessions = Mutex::new(HashMap::new());
        let closing = AtomicBool::new(false);
        let connecting = Arc::new(Session {
            profile: json!({"type":"local","label":"Fixture"}),
            info: Mutex::new(Value::Null),
            profile_id: "fixture".into(),
            driver: Driver::macos().unwrap().into(),
            generation: 1,
            writes: Default::default(),
            serial: None,
        });
        let result = register_with(&history, &sessions, &closing, &connecting, || {
            // The front end reaches the closing point after recording was
            // applied but before the connecting session was published.
            let _sessions = sessions.lock().unwrap();
            closing.store(true, Ordering::SeqCst);
        });
        assert_eq!(result.unwrap_err(), CLOSING);
        assert!(sessions.lock().unwrap().is_empty());
    }

    /// Recording attaches to a session driver, honors the preference in both
    /// directions, and PC-side reads work without any session.
    #[cfg(target_os = "macos")]
    #[test]
    fn preference_gates_recording_on_a_real_driver() {
        let data = temp("gate");
        let work = temp("gate-files");
        let history = DesktopHistory::new(data.clone(), true);
        let driver = Driver::macos().unwrap();
        // Info marks the session writable, as `connect` does.
        driver
            .read
            .invoke(
                shell_projection_core::operations::ReadOperation::Info,
                Value::Null,
            )
            .unwrap();
        let profile = json!({"type":"local","label":"Local"});
        let info = json!({"hostname":"test-host"});
        let device = "local";
        let file = work.join("a.txt").to_string_lossy().into_owned();

        assert!(set_recording(&history, &driver, device, &profile, &info).is_none());
        assert!(driver.write.intercepted());
        driver
            .write
            .invoke(W::Create, json!({"path":file,"content":"one\n"}))
            .unwrap();
        // PC-side read, no session involved.
        let store = history.open().unwrap();
        let listed = history::dispatch(
            &store,
            SourceKind::Read,
            "history.files",
            Some(device),
            None,
            json!({}),
        )
        .unwrap();
        assert_eq!(listed["files"][0]["path"], json!(file));
        assert!(
            data.join("history")
                .join(device)
                .join("device.json")
                .exists()
        );

        // Turning the preference off detaches; later writes are not recorded.
        history.enabled.store(false, Ordering::Relaxed);
        assert!(set_recording(&history, &driver, device, &profile, &info).is_none());
        assert!(!driver.write.intercepted());
        let before = history::dispatch(
            &store,
            SourceKind::Read,
            "history.versions",
            Some(device),
            None,
            json!({"path":file}),
        )
        .unwrap()["versions"]
            .as_array()
            .unwrap()
            .len();
        let version = driver
            .read
            .invoke(
                shell_projection_core::operations::ReadOperation::Read,
                json!(file),
            )
            .unwrap()
            .json()
            .unwrap()["version"]
            .clone();
        driver
            .write
            .invoke(
                W::Save,
                json!({"path":file,"content":"two\n","version":version}),
            )
            .unwrap();
        let after = history::dispatch(
            &store,
            SourceKind::Read,
            "history.versions",
            Some(device),
            None,
            json!({"path":file}),
        )
        .unwrap()["versions"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(before, after);

        // A restore is refused while recording is off, so it cannot be silently lost.
        let versions = history::dispatch(
            &store,
            SourceKind::Read,
            "history.versions",
            Some(device),
            None,
            json!({"path":file}),
        )
        .unwrap();
        let first = versions["versions"][0]["id"].as_str().unwrap().to_owned();
        let refused = history::dispatch(
            &store,
            SourceKind::Write,
            "history.restore",
            Some(device),
            Some(&driver),
            json!({"version":first}),
        );
        assert!(refused.is_err());

        // And on again.
        history.enabled.store(true, Ordering::Relaxed);
        assert!(set_recording(&history, &driver, device, &profile, &info).is_none());
        assert!(driver.write.intercepted());
        driver.disconnect();
        std::fs::remove_dir_all(data).unwrap();
        std::fs::remove_dir_all(work).unwrap();
    }

    /// Turning recording off never detaches it in the middle of a session's
    /// write (such as a multi-file restore): the change waits for the write lock.
    #[cfg(target_os = "macos")]
    #[test]
    fn preference_change_waits_for_a_write_in_flight() {
        let data = temp("inflight");
        let history = DesktopHistory::new(data.clone(), true);
        let driver = Driver::macos().unwrap();
        driver
            .read
            .invoke(
                shell_projection_core::operations::ReadOperation::Info,
                Value::Null,
            )
            .unwrap();
        let current = Session {
            profile: json!({"type":"local","label":"Local"}),
            info: std::sync::Mutex::new(json!({"hostname":"test-host"})),
            profile_id: "local".into(),
            driver: driver.into(),
            generation: 1,
            writes: Default::default(),
            serial: None,
        };
        assert!(apply_to_session(&history, &current).is_none());
        assert!(current.driver.write.intercepted());
        history.enabled.store(false, Ordering::Relaxed);
        // A restore holds the session's write lock for its whole duration.
        let write = current.writes.lock().unwrap();
        std::thread::scope(|scope| {
            let change = scope.spawn(|| apply_to_session(&history, &current));
            std::thread::sleep(std::time::Duration::from_millis(300));
            let attached = current.driver.write.intercepted();
            drop(write);
            assert!(
                attached,
                "recording was detached while a write was in flight"
            );
            assert!(change.join().unwrap().is_none());
        });
        assert!(!current.driver.write.intercepted());
        current.driver.disconnect();
        std::fs::remove_dir_all(data).unwrap();
    }

    /// A restore queued behind another write (a serial release and the next
    /// takeover hold the same queue) must not run once its generation was
    /// replaced while it waited: the session is re-checked under the queue,
    /// before the device is written, not only afterwards.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_queued_restore_never_writes_under_a_newer_generation() {
        use shell_projection_core::operations::ReadOperation as R;
        struct QuietHost;
        impl crate::Host for QuietHost {
            fn emit(&self, _: Event) -> bool {
                true
            }
            fn confirm(&self, _: crate::Prompt) -> bool {
                false
            }
        }
        let data = temp("queued");
        let work = temp("queued-files");
        let service = Service::new(
            crate::ServiceConfig {
                data_dir: data.clone(),
                app_dir_override: None,
                #[cfg(debug_assertions)]
                test_root: None,
            },
            Arc::new(QuietHost),
        );
        let driver = Driver::macos().unwrap();
        let info = driver
            .read
            .invoke(R::Info, Value::Null)
            .unwrap()
            .json()
            .unwrap();
        let id: &'static str = Box::leak(format!("profile-{}", "ab".repeat(32)).into_boxed_str());
        let current = Arc::new(Session {
            profile: json!({"type":"local","label":"Local"}),
            info: Mutex::new(info.clone()),
            profile_id: id.into(),
            driver: driver.into(),
            generation: 1,
            writes: Default::default(),
            serial: None,
        });
        register_session(&service, &current).unwrap();
        let file = work.join("a.txt").to_string_lossy().into_owned();
        current
            .driver
            .write
            .invoke(W::Create, json!({"path":file,"content":"one\n"}))
            .unwrap();
        let read = current
            .driver
            .read
            .invoke(R::Read, json!(file))
            .unwrap()
            .json()
            .unwrap();
        current
            .driver
            .write
            .invoke(
                W::Save,
                json!({"path":file,"content":"two\n","version":read["version"]}),
            )
            .unwrap();
        let versions = service
            .dispatch(
                "history-read",
                json!({"apiVersion":1,"operation":"history.versions","device":id,"input":{"path":file}}),
            )
            .unwrap();
        let one = versions["versions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["phase"] == "before" && v["operation"] == "files.write")
            .unwrap()["id"]
            .clone();
        // Another write holds the queue (as a release does); the restore,
        // valid when it was sent, waits for it.
        let queue = current.writes.lock().unwrap();
        let restore = {
            let service = service.clone();
            std::thread::spawn(move || {
                service.dispatch(
                    "history-write",
                    json!({"apiVersion":1,"operation":"history.restore","session":{"id":id,"generation":1},"input":{"version":one}}),
                )
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        // Meanwhile the connection is registered under a new generation over
        // the same driver and queue (a new login).
        service.sessions.lock().unwrap().insert(
            id.into(),
            Arc::new(Session {
                profile: current.profile.clone(),
                info: Mutex::new(info),
                profile_id: id.into(),
                driver: current.driver.clone(),
                generation: 2,
                writes: current.writes.clone(),
                serial: None,
            }),
        );
        drop(queue);
        let error = restore.join().unwrap().unwrap_err();
        assert!(error.starts_with("STALE_SESSION"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "two\n",
            "the restore wrote under the new generation"
        );
        service.shutdown();
        std::fs::remove_dir_all(data).unwrap();
        std::fs::remove_dir_all(work).unwrap();
    }

    /// A preference change that lands after the recorder is attached but before the
    /// session is in the session map (where the preference update looks) still reaches it.
    #[cfg(target_os = "macos")]
    #[test]
    fn preference_change_during_registration_reaches_the_session() {
        let data = temp("register");
        let history = DesktopHistory::new(data.clone(), true);
        let driver = Driver::macos().unwrap();
        driver
            .read
            .invoke(
                shell_projection_core::operations::ReadOperation::Info,
                Value::Null,
            )
            .unwrap();
        let current = Arc::new(Session {
            profile: json!({"type":"local","label":"Local"}),
            info: Mutex::new(json!({"hostname":"test-host"})),
            profile_id: "local".into(),
            driver: driver.into(),
            generation: 1,
            writes: Default::default(),
            serial: None,
        });
        let sessions = Mutex::new(HashMap::<String, Arc<Session>>::new());
        // The user turns recording off now; the update finds no registered session yet.
        let turn_off = || {
            assert!(
                current.driver.write.intercepted(),
                "attached before the change"
            );
            history.enabled.store(false, Ordering::Relaxed);
            for registered in sessions.lock().unwrap().values() {
                apply_to_session(&history, registered);
            }
        };
        assert!(
            register_with(
                &history,
                &sessions,
                &AtomicBool::new(false),
                &current,
                turn_off
            )
            .unwrap()
            .is_none()
        );
        assert!(
            !current.driver.write.intercepted(),
            "the session kept recording after the preference was turned off"
        );
        assert!(sessions.lock().unwrap().contains_key("local"));
        current.driver.disconnect();
        std::fs::remove_dir_all(data).unwrap();
    }
}

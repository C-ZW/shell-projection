//! Front-end-neutral desktop service: state, the shared command router and the
//! `Host` trait through which it reaches its front end (emit an event, ask a
//! yes/no question). The desktop and the web server each implement `Host` and
//! route their native commands (pickers, menus, windows, exit) themselves; every
//! other command goes to [`Service::dispatch`].
pub mod console_log;
pub mod custom_apps;
pub mod devices;
pub mod external_editor;
pub mod file_jobs;
pub mod history;
pub mod html_apps;
pub mod locale;
pub mod lock;
pub mod preferences;
mod session;
#[cfg(debug_assertions)]
pub mod smoke;
pub mod webapps;
use serde_json::{Value, json};
pub use session::{Session, connect, connect_with_prompt, dispatch_session, valid_session};
pub use shell_projection_core::Result;
use shell_projection_core::{
    store::ConnectionStore,
    transport::{LocalTransport, Transport, silent_events},
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

/// An event for the trusted renderer. `topic` and the payload JSON are exactly
/// what the desktop has always emitted.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// "device-terminal"
    Terminal {
        id: String,
        generation: u64,
        data: String,
    },
    /// "devices-changed", payload null
    DevicesChanged,
    /// "notice", payload a string
    Notice(String),
    /// "device-job", payload the job status
    Job(Value),
    /// "custom-changed", payload null
    CustomChanged,
    /// "webapps-changed", payload null
    WebappsChanged,
    /// "flush-settings", payload null
    FlushSettings,
}
impl Event {
    pub fn topic(&self) -> &'static str {
        match self {
            Self::Terminal { .. } => "device-terminal",
            Self::DevicesChanged => "devices-changed",
            Self::Notice(_) => "notice",
            Self::Job(_) => "device-job",
            Self::CustomChanged => "custom-changed",
            Self::WebappsChanged => "webapps-changed",
            Self::FlushSettings => "flush-settings",
        }
    }
    pub fn into_payload(self) -> Value {
        match self {
            Self::Terminal {
                id,
                generation,
                data,
            } => json!({"id":id,"generation":generation,"data":data}),
            Self::Notice(message) => json!(message),
            Self::Job(status) => status,
            Self::DevicesChanged
            | Self::CustomChanged
            | Self::WebappsChanged
            | Self::FlushSettings => Value::Null,
        }
    }
}

/// A blocking yes/no question (today only the SSH host-key trust prompt).
#[derive(Clone, Debug, PartialEq)]
pub struct Prompt {
    pub title: String,
    pub message: String,
    pub accept: String,
    pub cancel: String,
}

/// The front end, as seen by the service.
pub trait Host: Send + Sync + 'static {
    /// Hand an event to the renderer. True if it was handed over (desktop: the
    /// main window accepted the emit); the exit flush relies on the result.
    fn emit(&self, event: Event) -> bool;
    /// Ask and block the calling worker thread until answered. False on cancel,
    /// timeout or when no renderer can answer.
    fn confirm(&self, prompt: Prompt) -> bool;
}

pub struct ServiceConfig {
    /// Settings, profiles, apps, logs (desktop: the app data directory, or
    /// `<smoke root>/profile` in UI tests).
    pub data_dir: PathBuf,
    /// `SHELL_PROJECTION_APP_DIR`: the history store (outside UI tests) and the
    /// HTML App store.
    pub app_dir_override: Option<OsString>,
    /// The UI test root (`SHELL_PROJECTION_SMOKE`), debug builds only.
    #[cfg(debug_assertions)]
    pub test_root: Option<PathBuf>,
}

pub struct Service {
    host: Arc<dyn Host>,
    pub(crate) console_log: console_log::ConsoleLog,
    pub(crate) history: history::DesktopHistory,
    pub(crate) locale: locale::Locale,
    pub(crate) external_editor: Mutex<external_editor::Store>,
    pub(crate) html_apps: shell_projection_core::html_apps::Store,
    pub(crate) preferences: Mutex<preferences::Preferences>,
    pub(crate) jobs: file_jobs::Jobs,
    pub(crate) app_state: Mutex<shell_projection_core::app_state::AppStateStore>,
    pub(crate) flushing_exit: AtomicBool,
    pub(crate) custom_apps: Mutex<shell_projection_core::custom_apps::CustomAppStore>,
    /// Commands hold it shared, `custom-save`/`custom-remove` exclusively: a
    /// definition is not replaced or removed while a command of it runs.
    pub(crate) custom_dirty: AtomicBool,
    pub(crate) custom_local: Arc<LocalTransport>,
    pub(crate) custom_local_writes: Mutex<()>,
    pub(crate) sessions: Mutex<HashMap<String, Arc<crate::Session>>>,
    pub(crate) device_dirty: Mutex<HashSet<String>>,
    pub(crate) generation: AtomicU64,
    pub(crate) connect_gate: Mutex<HashSet<String>>,
    pub(crate) store: Mutex<ConnectionStore>,
    pub(crate) webapps: Mutex<shell_projection_core::webapps::WebAppStore>,
    active: AtomicUsize,
    pub(crate) closing: AtomicBool,
    #[cfg(debug_assertions)]
    pub(crate) test_root: Option<PathBuf>,
}

/// One admitted front-end request; dropping it releases the slot.
pub struct Admission(Arc<Service>);
impl Drop for Admission {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Requests admitted at the same time, across the whole front end.
pub const MAX_ACTIVE_REQUESTS: usize = 16;
pub(crate) const CLOSING: &str = "程式正在結束";

pub(crate) fn input_text<'a>(input: &'a Value, field: &str, max: usize) -> Result<&'a str> {
    let value = input.get(field).and_then(Value::as_str).unwrap_or("");
    if value.len() > max || value.contains('\0') {
        return Err(format!("{field} 輸入無效"));
    }
    Ok(value)
}
pub(crate) fn number(input: &Value, field: &str, default: u32) -> Result<u32> {
    match input.get(field) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .ok_or_else(|| format!("{field} 數值無效")),
    }
}

impl Service {
    pub fn new(config: ServiceConfig, host: Arc<dyn Host>) -> Arc<Self> {
        let directory = config.data_dir;
        let console_log = {
            let host = host.clone();
            console_log::ConsoleLog::new(
                directory.join("serial-logs"),
                console_log::MAX_LOG_BYTES,
                move |message| {
                    host.emit(Event::Notice(message));
                },
            )
        };
        if let Ok(prefs) = preferences::Preferences::new(&directory).read() {
            console_log.enabled.store(
                prefs["serialConsoleLog"].as_bool().unwrap_or(true),
                Ordering::Relaxed,
            );
        }
        let history_enabled = preferences::Preferences::new(&directory)
            .read()
            .map(|prefs| prefs["historyRecording"].as_bool().unwrap_or(true))
            .unwrap_or(true);
        #[cfg(debug_assertions)]
        let history_smoke = config.test_root.is_some();
        #[cfg(not(debug_assertions))]
        let history_smoke = false;
        Arc::new(Self {
            host,
            console_log,
            history: history::DesktopHistory::new(
                history::history_directory(
                    &directory,
                    config.app_dir_override.clone(),
                    history_smoke,
                ),
                history_enabled,
            ),
            locale: locale::Locale::default(),
            external_editor: Mutex::new(external_editor::Store::new(&directory)),
            html_apps: shell_projection_core::html_apps::Store(
                config
                    .app_dir_override
                    .map(PathBuf::from)
                    .unwrap_or_else(|| directory.clone()),
            ),
            preferences: Mutex::new(preferences::Preferences::new(&directory)),
            jobs: file_jobs::Jobs::default(),
            app_state: Mutex::new(shell_projection_core::app_state::AppStateStore::new(
                &directory,
            )),
            flushing_exit: AtomicBool::new(false),
            custom_apps: Mutex::new(shell_projection_core::custom_apps::CustomAppStore::new(
                &directory,
            )),
            custom_dirty: AtomicBool::new(false),
            custom_local: Arc::new(LocalTransport::new(silent_events())),
            custom_local_writes: Mutex::new(()),
            sessions: Mutex::new(HashMap::new()),
            device_dirty: Mutex::new(HashSet::new()),
            // Milliseconds since the Unix epoch: a reference from an earlier process is never current.
            generation: AtomicU64::new(shell_projection_core::now()),
            connect_gate: Mutex::new(HashSet::new()),
            store: Mutex::new(ConnectionStore::new(&directory)),
            webapps: Mutex::new(shell_projection_core::webapps::WebAppStore::new(&directory)),
            active: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
            #[cfg(debug_assertions)]
            test_root: config.test_root,
        })
    }

    /// Hand an event to the front end; see [`Host::emit`].
    pub fn emit(&self, event: Event) -> bool {
        self.host.emit(event)
    }
    pub(crate) fn confirm(&self, prompt: Prompt) -> bool {
        self.host.confirm(prompt)
    }

    /// The commands every front end shares. Front ends handle `language-set`,
    /// `finish-exit`, `choose-key`, `device-pick-files`, `device-pick-folder`,
    /// `custom-import`, `custom-export` and `webapps-*` themselves (with the
    /// building blocks below); none of those prefixes overlaps the ones here.
    pub fn dispatch(self: &Arc<Self>, command: &str, payload: Value) -> Result<Value> {
        if command.starts_with("external-editor-") {
            return external_editor::dispatch(self, command, payload);
        }
        if command.starts_with("html-") {
            return html_apps::dispatch(self, command, payload);
        }
        if command.starts_with("console-log-") {
            return console_log::dispatch(self, command, payload);
        }
        if command.starts_with("preferences-") {
            return preferences::dispatch(self, command, payload);
        }
        if command.starts_with("history-") {
            return history::dispatch(self, command, payload);
        }
        if command.starts_with("device-job-") {
            return file_jobs::dispatch(self, command, payload);
        }
        if command.starts_with("device-") {
            return devices::dispatch(self, command, payload);
        }
        if command.starts_with("custom-") {
            return custom_apps::dispatch(self, command, payload);
        }
        match command {
            "profiles" => {
                return Ok(json!(
                    self.store
                        .lock()
                        .map_err(|_| "設定鎖錯誤")?
                        .read()?
                        .profiles
                ));
            }
            "serial-ports" => return shell_projection_core::serial_ports(),
            _ => {}
        }
        Err("不支援的操作".into())
    }

    /// Admit one front-end request; at most [`MAX_ACTIVE_REQUESTS`] at a time.
    pub fn admit(self: &Arc<Self>) -> Result<Admission> {
        if self.closing() {
            return Err(CLOSING.into());
        }
        if self.active.fetch_add(1, Ordering::SeqCst) >= MAX_ACTIVE_REQUESTS {
            self.active.fetch_sub(1, Ordering::SeqCst);
            return Err("操作過多，請稍候".into());
        }
        let admission = Admission(self.clone());
        if self.closing() {
            return Err(CLOSING.into());
        }
        Ok(admission)
    }

    pub fn language(&self) -> locale::Language {
        self.locale.language()
    }
    pub fn tr<'a>(&self, zh: &'a str, en: &'a str) -> &'a str {
        self.language().choose(zh, en)
    }
    /// Set the language of service-side text (prompts, notices). The desktop
    /// calls this on its UI thread after rebuilding the native menu.
    pub fn set_language(&self, language: locale::Language) {
        self.locale.set(language);
    }

    /// `custom-import` from the bytes of a chosen file (at most 256 KiB are
    /// accepted by the parser; read at most one byte more).
    pub fn custom_import(&self, bytes: &[u8]) -> Result<Value> {
        custom_apps::import_bytes(bytes)
    }
    /// `custom-import` from a chosen PC file.
    pub fn custom_import_file(&self, path: &Path) -> Result<Value> {
        custom_apps::import_file(path)
    }
    /// The definition `custom-export {id}` writes; errors come before any picker.
    pub fn custom_export(
        &self,
        payload: &Value,
    ) -> Result<shell_projection_core::custom_apps::AppDefinition> {
        custom_apps::export_definition(self, payload)
    }
    /// Write an exported definition to a chosen PC file.
    pub fn write_custom_definition(
        &self,
        definition: &shell_projection_core::custom_apps::AppDefinition,
        path: &Path,
    ) -> Result<()> {
        custom_apps::write_definition(definition, path)
    }

    /// `webapps-*` with the front end's own windows.
    pub fn webapps(
        &self,
        windows: &dyn webapps::WebAppWindows,
        command: &str,
        payload: Value,
    ) -> Result<Value> {
        webapps::dispatch(self, windows, command, payload)
    }

    /// The document of an HTML App frame (`path` is `/<app id>`, `token` the frame channel).
    pub fn html_document(&self, path: &str, token: &str) -> Result<String> {
        html_apps::document(self, path, token)
    }

    /// Whether quitting now could lose something: unsaved text, connections,
    /// running jobs or requests in flight.
    pub fn needs_exit_confirmation(&self) -> bool {
        !self.closing.load(Ordering::SeqCst)
            && (file_jobs::active(self)
                || self.custom_dirty.load(Ordering::SeqCst)
                || self.active.load(Ordering::SeqCst) > 0
                || self.sessions.lock().map(|s| !s.is_empty()).unwrap_or(true)
                || self
                    .device_dirty
                    .lock()
                    .map(|s| !s.is_empty())
                    .unwrap_or(true))
    }
    /// Ask the renderer to save its settings and answer with `finish-exit`.
    /// Returns false if a flush was already pending or the renderer is gone.
    pub fn begin_exit_flush(&self) -> bool {
        if self.flushing_exit.swap(true, Ordering::SeqCst) {
            return false;
        }
        if !self.emit(Event::FlushSettings) {
            self.flushing_exit.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }
    /// The renderer's answer to `flush-settings`. On success the service is
    /// closing and every session is disconnected; the front end then exits.
    pub fn finish_exit(&self, payload: &Value) -> Result<()> {
        if !self.flushing_exit.swap(false, Ordering::SeqCst) {
            return Err("未要求結束程式".into());
        }
        if *payload != true {
            return Err("使用設定尚未保存，已取消結束程式".into());
        }
        self.mark_closing();
        let _ = devices::disconnect_all(self);
        Ok(())
    }
    pub fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }
    /// Stop new requests and session registration before draining the registry.
    pub fn mark_closing(&self) {
        let _sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        self.closing.store(true, Ordering::SeqCst);
    }
    /// Stop everything at process exit: cancel jobs, close sessions.
    pub fn shutdown(&self) {
        self.mark_closing();
        file_jobs::cancel_all(self);
        self.custom_local.disconnect();
        let _ = devices::disconnect_all(self);
        // The sessions (the console log's producers) are closed: write what is
        // queued before the process ends.
        if let Err(error) = self.console_log.shutdown(std::time::Duration::from_secs(3)) {
            eprintln!("shell-projection: {error}");
        }
    }
    /// Forget the editing state reported by a renderer that went away (web only).
    pub fn clear_page_state(&self) {
        if let Ok(mut dirty) = self.device_dirty.lock() {
            dirty.clear();
        }
        self.custom_dirty.store(false, Ordering::SeqCst);
    }

    /// The UI test root, debug builds only.
    #[cfg(debug_assertions)]
    pub fn test_root(&self) -> Option<&Path> {
        self.test_root.as_deref()
    }
    /// Append one line to `<test root>/progress.log`; a no-op outside test runs.
    #[cfg(debug_assertions)]
    pub fn test_log(&self, line: &str) {
        if let Some(root) = &self.test_root {
            crate::smoke::log(root, line);
        }
    }
}

#[cfg(test)]
mod tests {
    //! Event parity: the service emits what the desktop always emitted, in order.
    use super::*;
    use shell_projection_core::{target::Driver, webapps::WebApp};

    /// Records every event; refuses every prompt.
    struct RecordingHost {
        events: Mutex<Vec<(&'static str, Value)>>,
        connected: AtomicBool,
    }
    impl Host for RecordingHost {
        fn emit(&self, event: Event) -> bool {
            let topic = event.topic();
            self.events
                .lock()
                .unwrap()
                .push((topic, event.into_payload()));
            self.connected.load(Ordering::SeqCst)
        }
        fn confirm(&self, _: Prompt) -> bool {
            false
        }
    }
    struct Fixture {
        directory: PathBuf,
        host: Arc<RecordingHost>,
        service: Arc<Service>,
    }
    impl Fixture {
        fn new(name: &str) -> Self {
            let directory = std::env::temp_dir().join(format!(
                "sp-service-{name}-{}-{}",
                std::process::id(),
                shell_projection_core::now()
            ));
            std::fs::create_dir_all(&directory).unwrap();
            let host = Arc::new(RecordingHost {
                events: Mutex::new(Vec::new()),
                connected: AtomicBool::new(true),
            });
            let service = Service::new(
                ServiceConfig {
                    data_dir: directory.clone(),
                    app_dir_override: None,
                    #[cfg(debug_assertions)]
                    test_root: None,
                },
                host.clone(),
            );
            Self {
                directory,
                host,
                service,
            }
        }
        fn events(&self) -> Vec<(&'static str, Value)> {
            std::mem::take(&mut *self.host.events.lock().unwrap())
        }
        /// A registered session on an unused local transport (nothing runs).
        fn session(&self, id: &str, label: &str) -> Arc<crate::Session> {
            let current = Arc::new(crate::Session {
                profile: json!({"type":"ssh","label":label}),
                info: Mutex::new(Value::Null),
                profile_id: id.into(),
                driver: Driver::macos().unwrap().into(),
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
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.service.shutdown();
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    #[test]
    fn topics_and_payloads_match_the_desktop_events() {
        let cases = [
            (
                Event::Terminal {
                    id: "profile-a".into(),
                    generation: 3,
                    data: "out".into(),
                },
                "device-terminal",
                json!({"id":"profile-a","generation":3,"data":"out"}),
            ),
            (Event::DevicesChanged, "devices-changed", Value::Null),
            (Event::Notice("n".into()), "notice", json!("n")),
            (Event::Job(json!({"id":1})), "device-job", json!({"id":1})),
            (Event::CustomChanged, "custom-changed", Value::Null),
            (Event::WebappsChanged, "webapps-changed", Value::Null),
            (Event::FlushSettings, "flush-settings", Value::Null),
        ];
        for (event, topic, payload) in cases {
            assert_eq!(event.topic(), topic);
            assert_eq!(
                serde_json::to_string(&event.into_payload()).unwrap(),
                serde_json::to_string(&payload).unwrap()
            );
        }
        // The desktop used to emit `()`, which serializes like Value::Null.
        assert_eq!(serde_json::to_string(&()).unwrap(), "null");
    }

    #[test]
    fn disconnect_emits_devices_changed() {
        let fixture = Fixture::new("disconnect");
        fixture.session("profile-a", "A");
        assert_eq!(
            fixture
                .service
                .dispatch(
                    "device-disconnect",
                    json!({"id":"profile-a","generation":2})
                )
                .unwrap_err(),
            "STALE_SESSION: 裝置連線已變更，請重新操作"
        );
        assert!(fixture.events().is_empty());
        fixture
            .service
            .dispatch(
                "device-disconnect",
                json!({"id":"profile-a","generation":1}),
            )
            .unwrap();
        assert_eq!(fixture.events(), vec![("devices-changed", Value::Null)]);
        assert!(fixture.service.sessions.lock().unwrap().is_empty());
    }

    /// A reference kept from before a restart must not be accepted by the
    /// next process: generations start from the wall clock, not from 1, and
    /// stay below 2^53 so the renderer holds them exactly as JSON numbers.
    #[test]
    fn session_generations_are_seeded_from_the_clock() {
        let before = shell_projection_core::now();
        let fixture = Fixture::new("generation-seed");
        let first = fixture.service.generation.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(first > before, "{first} <= {before}");
        assert!(first < 1 << 53, "{first}");
    }

    /// A disconnect that validated generation 1 must not remove a session that a
    /// reconnect registered meanwhile. The race window is a few instructions
    /// wide, so the replacement is registered at a different offset each round
    /// (a sweep, not load); with one conditional removal under the registry
    /// lock the replacement survives every round.
    #[test]
    fn a_late_disconnect_of_an_old_generation_never_closes_the_replacement() {
        let fixture = Fixture::new("late-disconnect");
        let service = fixture.service.clone();
        for round in 0..6000u32 {
            fixture.session("profile-a", "A");
            let replacement = Arc::new(crate::Session {
                profile: json!({"type":"ssh","label":"A again"}),
                info: Mutex::new(Value::Null),
                profile_id: "profile-a".into(),
                driver: Driver::macos().unwrap().into(),
                generation: 2,
                writes: Default::default(),
                serial: None,
            });
            let start = Arc::new(std::sync::Barrier::new(2));
            let old = {
                let (service, start) = (service.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    let _ = service.dispatch(
                        "device-disconnect",
                        json!({"id":"profile-a","generation":1}),
                    );
                })
            };
            start.wait();
            for _ in 0..(round % 600) {
                std::hint::spin_loop();
            }
            service
                .sessions
                .lock()
                .unwrap()
                .insert("profile-a".into(), replacement.clone());
            old.join().unwrap();
            let registered = service.sessions.lock().unwrap().get("profile-a").cloned();
            assert!(
                registered.is_some_and(|s| s.generation == 2),
                "round {round}: the old disconnect removed the replacement session"
            );
            assert!(
                replacement.driver.transport.connected(),
                "round {round}: the old disconnect closed the replacement session"
            );
            service.sessions.lock().unwrap().clear();
        }
    }

    #[test]
    fn job_publish_carries_a_revision_and_accumulates_paths() {
        let fixture = Fixture::new("job");
        let job = file_jobs::Job {
            cancel: AtomicBool::new(false),
            status: Mutex::new(
                json!({"id":1,"state":"running","bytes":0,"completedPaths":[],"skippedPaths":[]}),
            ),
            emitting: Mutex::new(()),
        };
        file_jobs::publish(&fixture.service, &job, json!({"bytes":5,"completed":"/a"}));
        file_jobs::publish(&fixture.service, &job, json!({"skipped":"/b"}));
        file_jobs::publish(&fixture.service, &job, json!({"state":"completed"}));
        let events = fixture.events();
        assert_eq!(
            events.iter().map(|(topic, _)| *topic).collect::<Vec<_>>(),
            ["device-job"; 3]
        );
        assert_eq!(
            events[0].1,
            json!({"id":1,"state":"running","bytes":5,"completedPaths":["/a"],"skippedPaths":[],"revision":1})
        );
        assert_eq!(events[1].1["revision"], 2);
        assert_eq!(events[1].1["skippedPaths"], json!(["/b"]));
        assert_eq!(events[2].1["revision"], 3);
        assert_eq!(events[2].1["state"], "completed");
    }

    #[test]
    fn history_notices_name_the_device_in_the_ui_language() {
        let fixture = Fixture::new("notice");
        let current = fixture.session("profile-a", "Box");
        history::notify_warning(&fixture.service, &current, &json!({"path":"/a"}));
        assert!(fixture.events().is_empty());
        let result = json!({"historyWarning":"disk full"});
        history::notify_warning(&fixture.service, &current, &result);
        fixture.service.set_language(locale::Language::English);
        history::notify_warning(&fixture.service, &current, &result);
        history::report_attach(&fixture.service, &current, Some("no store".into()));
        assert_eq!(
            fixture.events(),
            vec![
                (
                    "notice",
                    json!("Box: 已寫入裝置，但歷史紀錄不完整： disk full")
                ),
                (
                    "notice",
                    json!("Box: Saved to the device, but its history is incomplete: disk full")
                ),
                (
                    "notice",
                    json!("Box: File history could not be recorded: no store")
                ),
            ]
        );
    }

    #[test]
    fn custom_save_and_remove_emit_custom_changed() {
        let fixture = Fixture::new("custom");
        let definition = json!({
            "version":1,"name":"Test app","icon":"terminal","targets":{"reader":"Reader","writer":"Writer"},
            "inputs":[{"id":"text","label":"文字","kind":"text","default":"","required":true}],
            "implementation":{"read":{"read":{"target":"reader","program":"printf","args":["%s","{{text}}"],"parser":"text"}},"write":{"write":{"target":"writer","program":"printf","args":["%s","{{text}}"],"parser":"text"}}},
            "views":[{"label":"Output","kind":"output","source":"read"}],"actions":[{"id":"save","label":"Save","operation":"write","refresh":["read"]}]
        });
        let saved = fixture
            .service
            .dispatch("custom-save", json!({"definition":definition}))
            .unwrap();
        assert_eq!(fixture.events(), vec![("custom-changed", Value::Null)]);
        // Export returns the stored definition; import parses the same bytes back.
        let exported = fixture
            .service
            .custom_export(&json!({"id":saved["id"]}))
            .unwrap();
        let bytes = serde_json::to_vec_pretty(&exported).unwrap();
        assert_eq!(
            fixture.service.custom_import(&bytes).unwrap(),
            json!(exported)
        );
        let file = fixture.directory.join("custom-app.json");
        fixture
            .service
            .write_custom_definition(&exported, &file)
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert_eq!(
            fixture.service.custom_import_file(&file).unwrap(),
            json!(exported)
        );
        assert_eq!(
            fixture
                .service
                .custom_export(&json!({"id":"00000000-0000-0000-0000-000000000000"}))
                .unwrap_err(),
            "找不到 App"
        );
        // A failed save emits nothing.
        assert!(
            fixture
                .service
                .dispatch("custom-save", json!({"definition":{}}))
                .is_err()
        );
        assert!(fixture.events().is_empty());
        fixture
            .service
            .dispatch(
                "custom-remove",
                json!({"id":saved["id"],"revision":saved["revision"]}),
            )
            .unwrap();
        assert_eq!(fixture.events(), vec![("custom-changed", Value::Null)]);
    }

    #[test]
    fn shutdown_leaves_the_queued_console_log_on_disk() {
        let fixture = Fixture::new("shutdown-log");
        let id = "profile-00aa";
        let chunk = "x".repeat(4000);
        for _ in 0..900 {
            fixture
                .service
                .console_log
                .append(id, &format!("{chunk}\n"));
        }
        fixture.service.console_log.append(id, "the last line\n");
        fixture.service.shutdown();
        // Read at once, without `sync`: shutdown itself must have drained.
        let text = std::fs::read_to_string(
            fixture
                .directory
                .join("serial-logs")
                .join(format!("{id}.log")),
        )
        .unwrap_or_default();
        assert!(
            text.contains("the last line"),
            "{} bytes written",
            text.len()
        );
    }

    #[test]
    fn finish_exit_needs_a_flush_request_and_saved_settings() {
        let fixture = Fixture::new("exit");
        let service = &fixture.service;
        assert_eq!(
            service.finish_exit(&json!(true)).unwrap_err(),
            "未要求結束程式"
        );
        // No renderer took the request: nothing is pending afterwards.
        fixture.host.connected.store(false, Ordering::SeqCst);
        assert!(!service.begin_exit_flush());
        assert_eq!(fixture.events(), vec![("flush-settings", Value::Null)]);
        assert_eq!(
            service.finish_exit(&json!(true)).unwrap_err(),
            "未要求結束程式"
        );
        fixture.host.connected.store(true, Ordering::SeqCst);
        assert!(service.begin_exit_flush());
        assert!(!service.begin_exit_flush(), "one request at a time");
        assert_eq!(fixture.events(), vec![("flush-settings", Value::Null)]);
        assert_eq!(
            service.finish_exit(&json!(false)).unwrap_err(),
            "使用設定尚未保存，已取消結束程式"
        );
        assert!(!service.closing());
        assert!(service.admit().is_ok(), "the desktop cancelled its exit");
        assert_eq!(
            service.finish_exit(&json!(true)).unwrap_err(),
            "未要求結束程式"
        );
        // A confirmed flush closes the service and its sessions.
        fixture.session("profile-a", "A");
        assert!(service.needs_exit_confirmation());
        assert!(service.begin_exit_flush());
        service.finish_exit(&json!(true)).unwrap();
        assert!(service.closing());
        assert!(service.admit().is_err());
        assert!(!service.needs_exit_confirmation());
        assert_eq!(
            fixture.events(),
            vec![
                ("flush-settings", Value::Null),
                ("devices-changed", Value::Null)
            ]
        );
    }

    #[test]
    fn exit_confirmation_tracks_page_state() {
        let fixture = Fixture::new("dirty");
        let service = &fixture.service;
        assert!(!service.needs_exit_confirmation());
        service
            .dispatch("device-dirty", json!({"id":"device-files-1","dirty":true}))
            .unwrap();
        assert!(service.needs_exit_confirmation());
        service.clear_page_state();
        assert!(!service.needs_exit_confirmation());
        service.dispatch("custom-dirty", json!(true)).unwrap();
        assert!(service.needs_exit_confirmation());
        service.clear_page_state();
        assert!(!service.needs_exit_confirmation());
        let admission = service.admit().unwrap();
        assert!(service.needs_exit_confirmation());
        drop(admission);
        assert!(!service.needs_exit_confirmation());
    }

    #[test]
    fn admission_is_capped_and_released_on_drop() {
        let fixture = Fixture::new("admit");
        let admitted: Vec<_> = (0..MAX_ACTIVE_REQUESTS)
            .map(|_| fixture.service.admit().unwrap())
            .collect();
        assert_eq!(fixture.service.admit().err().unwrap(), "操作過多，請稍候");
        drop(admitted);
        let _again = fixture.service.admit().unwrap();
    }

    #[test]
    fn native_commands_are_not_routed_by_the_service() {
        let fixture = Fixture::new("router");
        for command in ["language-set", "finish-exit", "choose-key", "webapps-list"] {
            assert_eq!(
                fixture.service.dispatch(command, Value::Null).unwrap_err(),
                "不支援的操作"
            );
        }
        for (command, payload) in [
            ("device-pick-files", Value::Null),
            ("device-pick-folder", Value::Null),
            ("custom-import", Value::Null),
            ("custom-export", json!({"id":"x"})),
        ] {
            assert!(fixture.service.dispatch(command, payload).is_err());
        }
        assert_eq!(
            fixture.service.dispatch("profiles", Value::Null).unwrap(),
            json!([])
        );
        assert!(fixture.events().is_empty());
    }

    struct Windows(Mutex<Vec<String>>);
    impl webapps::WebAppWindows for Windows {
        fn is_open(&self, id: &str) -> bool {
            self.0.lock().unwrap().iter().any(|open| open == id)
        }
        fn focus(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn open(&self, entry: &WebApp, url: url::Url) -> Result<()> {
            assert_eq!(url.as_str(), entry.url);
            self.0.lock().unwrap().push(entry.id.clone());
            Ok(())
        }
        fn close(&self, id: &str) -> Result<()> {
            self.0.lock().unwrap().retain(|open| open != id);
            Ok(())
        }
        fn home(&self, _: &str, _: url::Url) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn webapps_use_the_front_end_windows_and_emit_changes() {
        let fixture = Fixture::new("webapps");
        let windows = Windows(Mutex::new(Vec::new()));
        let service = &fixture.service;
        let saved = service
            .webapps(
                &windows,
                "webapps-save",
                json!({"name":"Docs","url":"https://example.com/"}),
            )
            .unwrap();
        let id = saved["id"].clone();
        service
            .webapps(&windows, "webapps-open", json!({"id":id}))
            .unwrap();
        let list = service
            .webapps(&windows, "webapps-list", Value::Null)
            .unwrap();
        assert_eq!(list[0]["running"], true);
        assert_eq!(
            service
                .webapps(&windows, "webapps-remove", json!({"id":id}))
                .unwrap_err(),
            "請先關閉應用程式視窗再移除"
        );
        assert_eq!(
            service
                .webapps(
                    &windows,
                    "webapps-save",
                    json!({"id":id,"name":"Docs","url":"https://example.com/"})
                )
                .unwrap_err(),
            "請先關閉應用程式視窗再編輯"
        );
        service
            .webapps(&windows, "webapps-close", json!({"id":id}))
            .unwrap();
        service
            .webapps(&windows, "webapps-remove", json!({"id":id}))
            .unwrap();
        assert_eq!(fixture.events(), vec![("webapps-changed", Value::Null); 4]);
    }
}

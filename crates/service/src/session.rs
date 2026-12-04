//! Device sessions: connecting, and running one device command on a session.
use crate::{CLOSING, Event, Prompt, Result, Service, devices, history, input_text, number};
use serde_json::{Value, json};
use shell_projection_core::{
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, Platform},
    transport::*,
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, OnceLock, Weak, atomic::Ordering},
};

/// One generation of a device connection. A serial connection outlives its
/// shells: each login (and each loss of one) is a new `Session` over the same
/// driver, so references issued under one shell never act under another.
pub struct Session {
    pub(crate) profile: Value,
    pub(crate) info: Mutex<Value>,
    pub(crate) profile_id: String,
    /// Shared by every generation of the connection.
    pub(crate) driver: Arc<Driver>,
    pub(crate) generation: u64,
    /// The connection's write queue, shared by every generation of it.
    pub(crate) writes: Arc<Mutex<()>>,
    /// Serial sessions: the transport, to tell GUI mode from console mode
    /// (it can fall back to the console on its own after a reboot/logout).
    pub(crate) serial: Option<Arc<SerialTransport>>,
}
impl Session {
    /// A serial session whose GUI mode is not (or no longer) active.
    pub(crate) fn serial_console(&self) -> bool {
        self.serial.as_ref().is_some_and(|s| !s.gui_active())
    }
}
pub fn valid_session(service: &Service, current: &Session) -> bool {
    devices::session(service, &current.profile_id).is_ok_and(|s| s.generation == current.generation)
}
/// Register the same connection as `current` under a fresh generation with
/// `info`, if `current` is still the registered generation. Every reference
/// issued under `current` is stale from here on.
fn renew(service: &Service, current: &Session, info: Value) -> Result<Arc<Session>> {
    let mut sessions = service.sessions.lock().map_err(|_| "連線鎖錯誤")?;
    if sessions
        .get(&current.profile_id)
        .is_none_or(|s| s.generation != current.generation)
    {
        return Err("STALE_SESSION: 連線已變更，請重新操作".into());
    }
    let next = Arc::new(Session {
        profile: current.profile.clone(),
        info: Mutex::new(info),
        profile_id: current.profile_id.clone(),
        driver: current.driver.clone(),
        generation: service.generation.fetch_add(1, Ordering::SeqCst) + 1,
        writes: current.writes.clone(),
        serial: current.serial.clone(),
    });
    sessions.insert(next.profile_id.clone(), next.clone());
    Ok(next)
}
/// At most one connect per endpoint at a time; see `connect_with`.
struct ConnectGuard<'a> {
    connecting: &'a Mutex<HashSet<String>>,
    id: String,
}
impl<'a> ConnectGuard<'a> {
    fn take(connecting: &'a Mutex<HashSet<String>>, id: &str) -> Result<Self> {
        if !connecting
            .lock()
            .map_err(|_| "連線鎖錯誤")?
            .insert(id.to_owned())
        {
            return Err("正在連線，請稍候".into());
        }
        Ok(Self {
            connecting,
            id: id.to_owned(),
        })
    }
}
impl Drop for ConnectGuard<'_> {
    fn drop(&mut self) {
        self.connecting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.id);
    }
}
fn connection_label(config: &Value, profiles: &[Value]) -> Result<Option<String>> {
    if config.get("label").is_some_and(|value| !value.is_string()) {
        return Err("label 輸入無效".into());
    }
    let label = input_text(config, "label", 256)?.trim();
    if label.chars().any(char::is_control) {
        return Err("label 不可包含控制字元".into());
    }
    if !label.is_empty() {
        return Ok(Some(label.into()));
    }
    let id = shell_projection_core::store::profile_id(config)?;
    let saved = profiles.iter().find(|profile| {
        shell_projection_core::store::profile_id(profile).is_ok_and(|saved| saved == id)
    });
    Ok(saved
        .and_then(|profile| input_text(profile, "label", 256).ok())
        .map(str::trim)
        .filter(|label| !label.is_empty() && !label.chars().any(char::is_control))
        .map(str::to_owned))
}
pub fn connect(service: &Arc<Service>, config: Value) -> Result<Value> {
    connect_with_prompt(service, config, |prompt| service.confirm(prompt))
}

/// Connect with a prompt scoped to the front-end request that started it.
pub fn connect_with_prompt(
    service: &Arc<Service>,
    config: Value,
    confirm: impl FnOnce(Prompt) -> bool,
) -> Result<Value> {
    connect_with(
        service,
        config,
        &|path, baud, events| SerialTransport::connect(path, baud, events),
        confirm,
    )
}
/// Opens the port of a serial profile (tests substitute a pty link).
type SerialOpener<'a> = dyn Fn(&str, u32, EventSink) -> Result<SerialTransport> + 'a;
fn connect_with(
    service: &Arc<Service>,
    config: Value,
    open_serial: &SerialOpener<'_>,
    confirm: impl FnOnce(Prompt) -> bool,
) -> Result<Value> {
    let state = service;
    if state.closing() {
        return Err(CLOSING.into());
    }
    let profile_id = shell_projection_core::store::profile_id(&config)?;
    // One connect per endpoint: two would both dial, and the later one would
    // replace (and so close) the session whose reference the earlier one
    // already returned. Connects to other endpoints share nothing that needs
    // this (the registry, the store and the generation counter have their own
    // locks), so a slow dial or an unanswered host-key prompt holds back
    // only its own endpoint.
    let _gate = ConnectGuard::take(&state.connect_gate, &profile_id)?;
    let label = connection_label(
        &config,
        &state
            .store
            .lock()
            .map_err(|_| "設定鎖錯誤")?
            .read()?
            .profiles,
    )?;
    if let Ok(current) = devices::session(service, &profile_id) {
        return devices::describe(&current);
    }
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    // Weak: the session (through its transport) owns this sink, and the
    // driver is set once it exists. Events belong to whichever generation of
    // this connection is registered.
    let events_service = Arc::downgrade(service);
    let event_id = profile_id.clone();
    let connection: Arc<OnceLock<Weak<Driver>>> = Arc::default();
    let events_connection = connection.clone();
    // Terminal output that arrives before the session is registered (the
    // serial reader starts with the port: a boot banner, the first prompt),
    // replayed once it is. `None` from then on.
    let early: Arc<Mutex<Option<EarlyOutput>>> = Arc::new(Mutex::new(Some(EarlyOutput::default())));
    let events_early = early.clone();
    let events: EventSink = Arc::new(move |event| {
        if let TransportEvent::Terminal(data) = &event
            && let Some(early) = events_early
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_mut()
        {
            early.push(data);
            return;
        }
        let Some(state) = events_service.upgrade() else {
            return;
        };
        let current = state
            .sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(&event_id).cloned());
        let Some(current) = current else {
            return;
        };
        if !events_connection
            .get()
            .is_some_and(|driver| std::ptr::eq(driver.as_ptr(), Arc::as_ptr(&current.driver)))
        {
            return;
        }
        match event {
            TransportEvent::Terminal(data) => {
                if current.profile["type"] == "serial" {
                    state.console_log.append(&event_id, &data);
                }
                state.emit(Event::Terminal {
                    id: event_id.clone(),
                    generation: current.generation,
                    data,
                });
            }
            TransportEvent::Notice(message) => {
                // A serial transport that fell back to its console (device
                // rebooted, shell logged out) is waiting for login again.
                // The shell is gone, and with it every reference issued
                // under it: the console gets a generation of its own.
                let logged_in = current.info.lock().is_ok_and(|info| !info.is_null());
                if current.serial_console()
                    && logged_in
                    && renew(&state, &current, Value::Null).is_ok()
                {
                    state.emit(Event::DevicesChanged);
                }
                state.emit(Event::Notice(format!(
                    "{}: {message}",
                    current.profile["label"].as_str().unwrap_or("Device")
                )));
            }
            TransportEvent::Disconnected => {
                state.emit(Event::DevicesChanged);
            }
        }
    });
    let kind = input_text(&config, "type", 16)?;
    let mut serial = None;
    let (transport, platform, mut profile): (Arc<dyn Transport>, Platform, Value) = match kind {
        "local" => {
            if !cfg!(target_os = "macos") {
                return Err("本機 driver 目前支援 macOS".into());
            }
            (
                Arc::new(LocalTransport::new(events)),
                Platform::Mac,
                json!({"type":"local","label":"本機 Mac"}),
            )
        }
        "ssh" => {
            let host = input_text(&config, "host", 253)?.trim().to_string();
            let user = input_text(&config, "username", 256)?.trim().to_string();
            let port = u16::try_from(number(&config, "port", 22)?).map_err(|_| "SSH port 無效")?;
            let auth = input_text(&config, "auth", 32)?.to_string();
            let key_path = input_text(&config, "keyPath", 4096)?.to_string();
            let ssh = SshConfig {
                host: host.clone(),
                port,
                username: user.clone(),
                auth: auth.clone(),
                key_path: key_path.clone(),
                password: input_text(&config, "password", 4096)?.to_string().into(),
                passphrase: input_text(&config, "passphrase", 4096)?.to_string().into(),
            };
            let id = format!("[{host}]:{port}");
            let transport = SshTransport::connect(
                ssh,
                |fingerprint| {
                    if state.closing() {
                        return Ok(false);
                    }
                    if state
                        .store
                        .lock()
                        .map_err(|_| "設定鎖錯誤")?
                        .known_host(&id, fingerprint)?
                    {
                        return Ok(true);
                    }
                    let message = state.language().choose(
                        format!("首次連接 {host}:{port}\n\n請比對裝置的主機指紋：\n{fingerprint}\n\n確認後將記住此指紋。"),
                        format!("First connection to {host}:{port}\n\nVerify the device host fingerprint:\n{fingerprint}\n\nThis fingerprint will be remembered after confirmation."),
                    );
                    let approved = confirm(Prompt {
                        title: state
                            .tr("確認 SSH 主機身分", "Verify SSH host identity")
                            .into(),
                        message,
                        accept: state.tr("信任並連線", "Trust and connect").into(),
                        cancel: state.tr("取消", "Cancel").into(),
                    });
                    if !approved || state.closing() {
                        return Ok(false);
                    }
                    state
                        .store
                        .lock()
                        .map_err(|_| "設定鎖錯誤")?
                        .trust_host(&id, fingerprint)?;
                    Ok(true)
                },
                events,
            )?;
            (
                Arc::new(transport),
                Platform::Linux,
                json!({"type":"ssh","host":host,"port":port,"username":user,"auth":auth,"keyPath":key_path,"label":format!("{user}@{host}")}),
            )
        }
        "serial" => {
            let path = input_text(&config, "path", 4096)?;
            let baud = number(&config, "baudRate", 115200)?;
            let transport = Arc::new(open_serial(path, baud, events)?);
            state.console_log.start_session(
                &profile_id,
                label.as_deref().unwrap_or(path),
                path,
                baud,
            );
            serial = Some(transport.clone());
            (
                transport,
                Platform::Linux,
                json!({"type":"serial","path":path,"baudRate":baud,"label":path}),
            )
        }
        _ => return Err("不支援的連線類型".into()),
    };
    if let Some(label) = label {
        profile["label"] = json!(label);
    }
    let driver = Arc::new(Driver::new(transport, platform, kind)?);
    let _ = connection.set(Arc::downgrade(&driver));
    let info = if kind == "serial" {
        Value::Null
    } else {
        driver.read.invoke(R::Info, Value::Null)?.json()?
    };
    if state.closing() {
        return Err(CLOSING.into());
    }
    let profile = state
        .store
        .lock()
        .map_err(|_| "設定鎖錯誤")?
        .save_profile(&profile)?;
    let current = Arc::new(Session {
        profile_id: profile["id"].as_str().ok_or("連線缺少 ID")?.to_owned(),
        profile: profile.clone(),
        info: Mutex::new(info.clone()),
        driver,
        generation,
        writes: Arc::default(),
        serial,
    });
    let warning = history::register_session(state, &current)?;
    // Registration cannot begin after closing. Shutdown may still have begun
    // during the second application of the history preference.
    if state.closing() {
        let mut sessions = state
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if sessions
            .get(&current.profile_id)
            .is_some_and(|s| Arc::ptr_eq(s, &current))
        {
            sessions.remove(&current.profile_id);
        }
        drop(sessions);
        current.driver.disconnect();
        return Err(CLOSING.into());
    }
    // Output held back until now, in order: later output waits for the lock.
    {
        let mut early = early
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for data in early.take().unwrap_or_default().chunks {
            if current.profile["type"] == "serial" {
                state.console_log.append(&current.profile_id, &data);
            }
            state.emit(Event::Terminal {
                id: current.profile_id.clone(),
                generation: current.generation,
                data,
            });
        }
    }
    history::report_attach(service, &current, warning);
    state.emit(Event::DevicesChanged);
    devices::describe(&current)
}
/// Terminal output held back while a connection is not registered yet; the
/// oldest is dropped beyond [`EarlyOutput::LIMIT`] bytes.
#[derive(Default)]
struct EarlyOutput {
    chunks: std::collections::VecDeque<String>,
    bytes: usize,
}
impl EarlyOutput {
    const LIMIT: usize = 256 * 1024;
    fn push(&mut self, data: &str) {
        self.bytes += data.len();
        self.chunks.push_back(data.to_owned());
        while self.bytes > Self::LIMIT {
            let Some(oldest) = self.chunks.pop_front() else {
                break;
            };
            self.bytes -= oldest.len();
        }
    }
}

pub fn dispatch_session(
    service: &Service,
    current: &Arc<Session>,
    command: &str,
    payload: Value,
) -> Result<Value> {
    if !valid_session(service, current) {
        return Err("STALE_SESSION: 裝置連線已變更".into());
    }
    let reading = match command {
        "info" => Some(R::Info),
        "stat" => Some(R::Stat),
        "search" => Some(R::Search),
        "list" => Some(R::List),
        "read" => Some(R::Read),
        "processes" => Some(R::Processes),
        _ => None,
    };
    if let Some(op) = reading {
        return current.driver.read.invoke(op, payload)?.json();
    }
    let writing = match command {
        "create" => Some(W::Create),
        "chmod" => Some(W::Chmod),
        "save" => Some(W::Save),
        "mkdir" => Some(W::Mkdir),
        "rename" => Some(W::Rename),
        "remove" => Some(W::Remove),
        "terminate" => Some(W::Terminate),
        "run" => Some(W::Run),
        _ => None,
    };
    if let Some(op) = writing {
        return write(service, current, op, payload);
    }
    match command {
        // Both directions run in the connection's write queue, so no write
        // issued under one shell is still running when another takes over.
        // `false`: back to the console (release the takeover). Waits for an
        // operation in flight; GUI mode can be enabled again afterwards. The
        // shell may be logged out there, so its references end here.
        "serial-probe" if payload == json!(false) => {
            let _write = current.writes.lock().map_err(|_| "修改佇列錯誤")?;
            if !valid_session(service, current) {
                return Err("STALE_SESSION: 連線已變更，請重新操作".into());
            }
            current.driver.transport.gui_mode(false)?;
            let logged_in = !current.info.lock().map_err(|_| "裝置資訊鎖錯誤")?.is_null();
            let next = if logged_in {
                renew(service, current, Value::Null)?
            } else {
                current.clone()
            };
            service.emit(Event::DevicesChanged);
            transition(&next)
        }
        // Take the console's shell over: a new login, under a new generation
        // (unless GUI mode still holds the shell this one was issued for).
        "serial-probe" => {
            let _write = current.writes.lock().map_err(|_| "修改佇列錯誤")?;
            if !valid_session(service, current) {
                return Err("STALE_SESSION: 連線已變更，請重新操作".into());
            }
            let held = !current.serial_console()
                && !current.info.lock().map_err(|_| "裝置資訊鎖錯誤")?.is_null();
            current.driver.transport.gui_mode(true)?;
            match current
                .driver
                .read
                .invoke(R::Info, Value::Null)
                .and_then(|r| r.json())
            {
                Ok(info) => {
                    let next = if held {
                        *current.info.lock().map_err(|_| "裝置資訊鎖錯誤")? = info;
                        current.clone()
                    } else {
                        renew(service, current, info)?
                    };
                    service.emit(Event::DevicesChanged);
                    transition(&next)
                }
                Err(e) => {
                    // Back at the console, as after `false`.
                    let _ = current.driver.transport.gui_mode(false);
                    if held && renew(service, current, Value::Null).is_ok() {
                        service.emit(Event::DevicesChanged);
                    }
                    Err(e)
                }
            }
        }
        "terminal-open" => {
            current.driver.transport.terminal_open()?;
            Ok(json!(true))
        }
        "terminal-write" => {
            let value = payload.as_str().ok_or("終端機輸入無效")?;
            if value.len() > 65536 || value.contains('\0') {
                return Err("終端機輸入無效".into());
            }
            current.driver.transport.terminal_write(value)?;
            Ok(Value::Null)
        }
        "terminal-resize" => {
            let rows = number(&payload, "rows", 28)?;
            let cols = number(&payload, "cols", 100)?;
            if rows == 0 || rows >= 500 || cols == 0 || cols >= 1000 {
                return Err("終端機尺寸無效".into());
            }
            current.driver.transport.terminal_resize(cols, rows)?;
            Ok(Value::Null)
        }
        _ => Err("不支援的操作".into()),
    }
}

/// The answer of `serial-probe`: the reference the transition registered (or
/// kept), with its state and device information. A client adopts it from here
/// rather than from a later device list, which may already show another
/// client's next transition.
fn transition(next: &Session) -> Result<Value> {
    let described = devices::describe(next)?;
    Ok(json!({
        "session": {"id": next.profile_id, "generation": next.generation},
        "state": described["state"],
        "info": described["info"],
    }))
}

/// One device write, in the session's write queue, re-checking the session
/// under that queue.
fn write(service: &Service, current: &Arc<Session>, op: W, payload: Value) -> Result<Value> {
    let _write = current.writes.lock().map_err(|_| "修改佇列錯誤")?;
    if !valid_session(service, current) {
        return Err("STALE_SESSION: 連線已變更，請重新操作".into());
    }
    let result = current.driver.write.invoke(op, payload)?;
    history::notify_warning(service, current, &result);
    Ok(result)
}

#[cfg(test)]
mod connection_label_tests {
    use super::*;

    #[test]
    fn reconnect_keeps_saved_label_by_normalized_endpoint_identity() {
        let saved = json!({"type":"ssh","host":"DEVICE.EXAMPLE","port":22,"username":"fixture","label":"Device A","auth":"key"});
        let config = json!({"type":"ssh","host":" device.example ","port":"22","username":" fixture ","auth":"password"});
        assert_eq!(
            connection_label(&config, std::slice::from_ref(&saved))
                .unwrap()
                .as_deref(),
            Some("Device A")
        );
        let mut explicit = config.clone();
        explicit["label"] = json!("  Renamed device  ");
        assert_eq!(
            connection_label(&explicit, std::slice::from_ref(&saved))
                .unwrap()
                .as_deref(),
            Some("Renamed device")
        );
        let mut different = config.clone();
        different["port"] = json!(2222);
        assert_eq!(connection_label(&different, &[saved]).unwrap(), None);
    }

    #[test]
    fn connection_labels_are_bounded_and_validated() {
        let mut config = json!({"type":"local"});
        for label in [
            json!("x".repeat(257)),
            json!("bad\0label"),
            json!("bad\nlabel"),
            json!(42),
        ] {
            config["label"] = label;
            assert!(connection_label(&config, &[]).is_err());
        }
        config["label"] = json!("   ");
        assert_eq!(connection_label(&config, &[]).unwrap(), None);
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use crate::{Host, ServiceConfig};
    use shell_projection_core::api::ApiError;
    use std::{
        path::PathBuf,
        sync::{atomic::AtomicBool, mpsc},
    };

    struct QuietHost;
    impl Host for QuietHost {
        fn emit(&self, _: Event) -> bool {
            true
        }
        fn confirm(&self, _: Prompt) -> bool {
            false
        }
    }
    struct Fixture {
        directory: PathBuf,
        service: Arc<Service>,
    }
    /// Keeps the terminal output it is handed.
    #[cfg(target_os = "macos")]
    #[derive(Default)]
    struct TerminalHost(Mutex<String>);
    #[cfg(target_os = "macos")]
    impl Host for TerminalHost {
        fn emit(&self, event: Event) -> bool {
            if let Event::Terminal { data, .. } = event {
                self.0.lock().unwrap().push_str(&data);
            }
            true
        }
        fn confirm(&self, _: Prompt) -> bool {
            false
        }
    }
    impl Fixture {
        fn new(name: &str) -> Self {
            Self::with_host(name, Arc::new(QuietHost))
        }
        fn with_host(name: &str, host: Arc<dyn Host>) -> Self {
            let directory = std::env::temp_dir().join(format!(
                "sp-session-{name}-{}-{}",
                std::process::id(),
                shell_projection_core::now()
            ));
            std::fs::create_dir_all(&directory).unwrap();
            let directory = directory.canonicalize().unwrap();
            let service = Service::new(
                ServiceConfig {
                    data_dir: directory.clone(),
                    app_dir_override: None,
                    #[cfg(debug_assertions)]
                    test_root: None,
                },
                host,
            );
            Self { directory, service }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.service.shutdown();
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
    fn code(error: String) -> String {
        ApiError::from(error).code
    }
    /// A session on an unused local transport (nothing runs on it).
    fn unregistered_session() -> Arc<Session> {
        Arc::new(Session {
            profile: json!({"type":"ssh","label":"A"}),
            info: Mutex::new(json!({})),
            profile_id: "profile-a".into(),
            driver: Driver::macos().unwrap().into(),
            generation: 1,
            writes: Default::default(),
            serial: None,
        })
    }
    fn serial_config(path: &str) -> Value {
        json!({"type":"serial","path":path,"baudRate":115200})
    }

    /// Both session checks of `dispatch_session` answer STALE_SESSION, the
    /// code callers (MCP, the web API, the renderer) act on.
    #[test]
    fn a_replaced_session_is_reported_as_stale() {
        let fixture = Fixture::new("stale");
        let current = unregistered_session();
        let error = dispatch_session(&fixture.service, &current, "info", Value::Null).unwrap_err();
        assert_eq!(code(error), "STALE_SESSION");
        // The re-check under the write queue (the session was replaced while
        // the write waited for it).
        let error = write(&fixture.service, &current, W::Mkdir, json!("/nonexistent")).unwrap_err();
        assert_eq!(error, "STALE_SESSION: 連線已變更，請重新操作");
        assert_eq!(code(error), "STALE_SESSION");
    }

    /// A connect that starts after shutdown began neither opens the device
    /// nor registers a session.
    #[test]
    fn a_connect_after_shutdown_began_does_not_open_the_device() {
        let fixture = Fixture::new("closing");
        fixture.service.mark_closing();
        let opened = AtomicBool::new(false);
        let error = connect_with(
            &fixture.service,
            serial_config("/dev/sp-test-closing"),
            &|_, _, _| {
                opened.store(true, Ordering::SeqCst);
                Err("test: the port was opened".into())
            },
            |_| false,
        )
        .unwrap_err();
        assert_eq!(error, "程式正在結束");
        assert!(!opened.load(Ordering::SeqCst));
        assert!(fixture.service.sessions.lock().unwrap().is_empty());
    }

    /// A slow connect (or one waiting for a host-key answer) holds back only
    /// connects to the same endpoint, never those to another device.
    #[test]
    fn a_pending_connect_blocks_only_its_own_endpoint() {
        let fixture = Fixture::new("gate");
        let (entered, wait_entered) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let slow = {
            let service = fixture.service.clone();
            std::thread::spawn(move || {
                connect_with(
                    &service,
                    serial_config("/dev/sp-test-a"),
                    &|_, _, _| {
                        entered.send(()).unwrap();
                        released.recv().unwrap();
                        Err("test: A answered".into())
                    },
                    |_| false,
                )
            })
        };
        wait_entered.recv().unwrap();
        let other = connect_with(
            &fixture.service,
            serial_config("/dev/sp-test-b"),
            &|_, _, _| Err("test: B dialed".into()),
            |_| false,
        );
        let same = connect_with(
            &fixture.service,
            serial_config("/dev/sp-test-a"),
            &|_, _, _| Err("test: A dialed twice".into()),
            |_| false,
        );
        release.send(()).unwrap();
        assert_eq!(slow.join().unwrap().unwrap_err(), "test: A answered");
        assert_eq!(other.unwrap_err(), "test: B dialed");
        assert_eq!(same.unwrap_err(), "正在連線，請稍候");
        // The endpoint is free again once its connect returned.
        let again = connect_with(
            &fixture.service,
            serial_config("/dev/sp-test-a"),
            &|_, _, _| Err("test: A dialed again".into()),
            |_| false,
        );
        assert_eq!(again.unwrap_err(), "test: A dialed again");
    }

    /// `device-request` (the desktop's and the web server's public device
    /// API) refuses inputs only history restores may give, before the device
    /// is touched; the published `expected` of files.remove still works.
    #[test]
    #[cfg(target_os = "macos")]
    fn device_requests_cannot_carry_restore_only_inputs() {
        let fixture = Fixture::new("internal-inputs");
        let connected = connect(&fixture.service, json!({"type":"local"})).unwrap();
        let session = json!({"id":connected["profile"]["id"],"generation":connected["generation"]});
        let request = |operation: &str, input: Value| {
            fixture.service.dispatch(
                "device-request",
                json!({"apiVersion":1,"session":session,"operation":operation,"input":input}),
            )
        };
        let work = fixture.directory.join("work");
        std::fs::create_dir(&work).unwrap();
        let file = work.join("a.txt").to_string_lossy().into_owned();
        let parents = json!([{"path":work,"type":"directory"}]);
        let error = request(
            "files.create",
            json!({"path":file,"content":"x","parents":parents}),
        )
        .unwrap_err();
        assert_eq!(error, "INVALID_REQUEST: files.create 不接受欄位 parents");
        assert!(
            !std::path::Path::new(&file).exists(),
            "the refused create wrote"
        );
        let created = request("files.create", json!({"path":file,"content":"one\n"})).unwrap();
        let error = request(
            "files.write",
            json!({"path":file,"content":"two\n","version":created["version"],"parents":parents}),
        )
        .unwrap_err();
        assert_eq!(code(error), "INVALID_REQUEST");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");
        let stat = request("files.stat", json!(file)).unwrap();
        assert_eq!(
            code(
                request(
                    "files.remove",
                    json!({"path":file,"directory":false,"expected":stat["signature"],"parents":parents}),
                )
                .unwrap_err()
            ),
            "INVALID_REQUEST"
        );
        request(
            "files.remove",
            json!({"path":file,"directory":false,"expected":stat["signature"]}),
        )
        .unwrap();
        assert!(!std::path::Path::new(&file).exists());
    }

    /// A real shell on a pty stands in for the device console.
    #[cfg(target_os = "macos")]
    mod console {
        use std::{
            os::{
                fd::{FromRawFd, OwnedFd},
                unix::process::CommandExt,
            },
            path::Path,
            process::{Child, Command, Stdio},
        };
        pub fn open_pty() -> (OwnedFd, OwnedFd) {
            let (mut master, mut slave) = (0, 0);
            // SAFETY: openpty writes two descriptors; null name/termios/winsize.
            unsafe {
                assert_eq!(
                    libc::openpty(
                        &mut master,
                        &mut slave,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut()
                    ),
                    0
                );
                libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
                libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
                (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
            }
        }
        /// An "init" on `slave` that respawns a login shell whenever it ends;
        /// killing that shell is a logout followed by a new login.
        pub fn spawn_console(slave: &OwnedFd, home: &Path) -> Child {
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                .arg("set -m; while :; do /bin/sh; done")
                .stdin(Stdio::from(slave.try_clone().unwrap()))
                .stdout(Stdio::from(slave.try_clone().unwrap()))
                .stderr(Stdio::from(slave.try_clone().unwrap()))
                .env_clear()
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .env("HOME", home)
                .env("TMPDIR", home)
                .env("PS1", "test$ ")
                .env("TERM", "dumb")
                .env("BASH_SILENCE_DEPRECATION_WARNING", "1")
                .current_dir(home);
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    for signal in [
                        libc::SIGINT,
                        libc::SIGQUIT,
                        libc::SIGTERM,
                        libc::SIGHUP,
                        libc::SIGTSTP,
                        libc::SIGTTIN,
                        libc::SIGTTOU,
                    ] {
                        libc::signal(signal, libc::SIG_DFL);
                    }
                    libc::setsid();
                    libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                    Ok(())
                });
            }
            command.spawn().unwrap()
        }
        /// Kills the login shell; the init starts a new one on the same tty.
        pub fn replace_shell(console: &Child) {
            let status = Command::new("/usr/bin/pkill")
                .args(["-KILL", "-P", &console.id().to_string()])
                .status()
                .unwrap();
            assert!(status.success(), "no login shell to replace");
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        pub fn stop(mut console: Child) {
            let _ = console.kill();
            // The shell may block in tty close; reap it in the background.
            std::thread::spawn(move || {
                let _ = console.wait();
            });
        }
    }

    /// What the console prints before the connection is registered (a boot
    /// banner, the first prompt) reaches the terminal and the console log: the
    /// serial reader starts with the port, before the session exists.
    #[test]
    #[cfg(target_os = "macos")]
    fn serial_output_before_registration_reaches_the_terminal_and_the_log() {
        use shell_projection_core::transport::{FdLink, SerialConfig};
        use std::io::Write;
        let host = Arc::new(TerminalHost::default());
        let fixture = Fixture::with_host("early-output", host.clone());
        let (master, slave) = console::open_pty();
        std::fs::File::from(slave.try_clone().unwrap())
            .write_all(b"early-banner\n")
            .unwrap();
        let master = Mutex::new(Some(master));
        let connected = connect_with(
            &fixture.service,
            serial_config("/dev/sp-test-early"),
            &|_, baud, events| {
                let fd = master.lock().unwrap().take().ok_or("opened twice")?;
                let link = FdLink::from_fd(fd).map_err(|e| e.to_string())?;
                let transport =
                    SerialTransport::with_link(Box::new(link), SerialConfig::new(baud), events);
                // The reader has handed the banner on before this returns.
                std::thread::sleep(std::time::Duration::from_millis(300));
                transport
            },
            |_| false,
        )
        .unwrap();
        let id = connected["profile"]["id"].as_str().unwrap().to_owned();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            host.0.lock().unwrap().contains("early-banner"),
            "terminal: {:?}",
            host.0.lock().unwrap()
        );
        let log = fixture.service.console_log.tail(&id, 4096).unwrap();
        assert!(
            log["text"].as_str().unwrap().contains("early-banner"),
            "console log: {log}"
        );
        drop(slave);
    }

    /// A serial console whose shell is replaced (logout, reboot) and logged in
    /// again is a new login: a reference issued under the previous login, as
    /// an external-editor copy holds one, must not act under the new one.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_new_serial_login_does_not_inherit_the_previous_logins_references() {
        use shell_projection_core::transport::{FdLink, SerialConfig};
        let fixture = Fixture::new("relogin");
        let home = fixture.directory.join("home");
        std::fs::create_dir(&home).unwrap();
        let (master, slave) = console::open_pty();
        let shell = console::spawn_console(&slave, &home);
        let master = Mutex::new(Some(master));
        let connected = connect_with(
            &fixture.service,
            serial_config("/dev/sp-test-console"),
            &|_, baud, events| {
                let fd = master.lock().unwrap().take().ok_or("opened twice")?;
                let link = FdLink::from_fd(fd).map_err(|e| e.to_string())?;
                SerialTransport::with_link(Box::new(link), SerialConfig::new(baud), events)
            },
            |_| false,
        )
        .unwrap();
        assert_eq!(connected["state"], "serial-login");
        let id = connected["profile"]["id"].as_str().unwrap().to_owned();
        let service = &fixture.service;
        let request = |generation: &Value, operation: &str, input: Value| {
            service.dispatch(
                "device-request",
                json!({"apiVersion":1,"session":{"id":id,"generation":generation},"operation":operation,"input":input}),
            )
        };
        let generation = || -> Value {
            devices::describe(&devices::session(service, &id).unwrap()).unwrap()["generation"]
                .clone()
        };
        // Let the shell print its first prompt; then log in (take it over).
        std::thread::sleep(std::time::Duration::from_millis(200));
        // The probe answers with the reference of the login it took over, not
        // whatever the device list shows later.
        let probed = request(&generation(), "serial.probe", Value::Null).unwrap();
        let login_a = generation();
        assert_eq!(probed["session"], json!({"id":id,"generation":login_a}));
        assert_eq!(probed["state"], "connected");
        assert!(probed["info"]["home"].is_string(), "{probed}");
        request(&login_a, "files.stat", json!(home)).unwrap();
        // The shell is replaced; the next command finds the console again.
        console::replace_shell(&shell);
        assert!(request(&login_a, "files.stat", json!(home)).is_err());
        // Another login on the same port.
        request(&generation(), "serial.probe", Value::Null).unwrap();
        let login_b = generation();
        request(&login_b, "files.stat", json!(home)).unwrap();
        // Login A's reference stays dead under login B.
        let marker = home.join("written-by-login-a");
        let command = format!("touch '{}'", marker.display());
        let error = request(
            &login_a,
            "programs.run",
            json!({"cwd":home,"command":command}),
        )
        .unwrap_err();
        assert_eq!(code(error), "STALE_SESSION");
        assert!(!marker.exists(), "login A's reference ran under login B");
        // Back to the console (where the user may log out): login B's
        // references end too, and a new takeover is another login.
        let released = request(&login_b, "serial.probe", json!(false)).unwrap();
        let console = generation();
        assert_ne!(console, login_b);
        assert_eq!(released["session"], json!({"id":id,"generation":console}));
        assert_eq!(released["state"], "serial-login");
        assert_eq!(
            code(request(&login_b, "files.stat", json!(home)).unwrap_err()),
            "STALE_SESSION"
        );
        request(&console, "serial.probe", Value::Null).unwrap();
        let login_c = generation();
        assert_ne!(login_c, console);
        request(&login_c, "files.stat", json!(home)).unwrap();
        drop(fixture);
        console::stop(shell);
    }
}

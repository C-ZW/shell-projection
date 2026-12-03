#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod console_log;
mod custom_apps;
mod devices;
mod external_editor;
mod file_jobs;
mod history;
mod html_apps;
mod locale;
mod preferences;
mod webapps;
use serde_json::{Value, json};
use shell_projection_core::{
    Result,
    operations::{ReadOperation as R, WriteOperation as W},
    store::ConnectionStore,
    target::{Driver, Platform, absolute_path},
    transport::*,
};
#[cfg(debug_assertions)]
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

struct Session {
    profile: Value,
    info: Mutex<Value>,
    profile_id: String,
    driver: Driver,
    generation: u64,
    writes: Mutex<()>,
    /// Serial sessions: the transport, to tell GUI mode from console mode
    /// (it can fall back to the console on its own after a reboot/logout).
    serial: Option<Arc<SerialTransport>>,
}
impl Session {
    /// A serial session whose GUI mode is not (or no longer) active.
    fn serial_console(&self) -> bool {
        self.serial.as_ref().is_some_and(|s| !s.gui_active())
    }
}
struct DesktopState {
    console_log: console_log::ConsoleLog,
    history: history::DesktopHistory,
    locale: locale::Locale,
    external_editor: Mutex<external_editor::Store>,
    html_apps: shell_projection_core::html_apps::Store,
    preferences: Mutex<preferences::Preferences>,
    jobs: file_jobs::Jobs,
    app_state: Mutex<shell_projection_core::app_state::AppStateStore>,
    flushing_exit: AtomicBool,
    custom_apps: Mutex<shell_projection_core::custom_apps::CustomAppStore>,
    custom_execution: Mutex<()>,
    custom_dirty: AtomicBool,
    custom_local: Arc<LocalTransport>,
    custom_local_writes: Mutex<()>,
    session: Mutex<Option<Arc<Session>>>,
    sessions: Mutex<std::collections::HashMap<String, Arc<Session>>>,
    device_dirty: Mutex<std::collections::HashSet<String>>,
    generation: AtomicU64,
    connect_gate: Mutex<()>,
    store: Mutex<ConnectionStore>,
    webapps: Mutex<shell_projection_core::webapps::WebAppStore>,
    active: AtomicUsize,
    dirty: AtomicBool,
    closing: AtomicBool,
    confirming: AtomicBool,
    #[cfg(debug_assertions)]
    smoke: Option<PathBuf>,
}
fn input_text<'a>(input: &'a Value, field: &str, max: usize) -> Result<&'a str> {
    let value = input.get(field).and_then(Value::as_str).unwrap_or("");
    if value.len() > max || value.contains('\0') {
        return Err(format!("{field} 輸入無效"));
    }
    Ok(value)
}
fn number(input: &Value, field: &str, default: u32) -> Result<u32> {
    match input.get(field) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .ok_or_else(|| format!("{field} 數值無效")),
    }
}
fn disconnect(app: &tauri::AppHandle) -> Result<()> {
    let current = app
        .state::<DesktopState>()
        .session
        .lock()
        .map_err(|_| "連線鎖錯誤")?
        .clone();
    if let Some(current) = current {
        devices::disconnect(app, &current.profile_id)?;
    }
    Ok(())
}
fn session(app: &tauri::AppHandle) -> Result<Arc<Session>> {
    app.state::<DesktopState>()
        .session
        .lock()
        .map_err(|_| "連線鎖錯誤")?
        .clone()
        .filter(|s| s.driver.transport.connected())
        .ok_or_else(|| "請先連接裝置".into())
}
fn valid_session(app: &tauri::AppHandle, current: &Session) -> bool {
    devices::session(app, &current.profile_id).is_ok_and(|s| s.generation == current.generation)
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
fn connect(app: &tauri::AppHandle, config: Value, legacy: bool) -> Result<Value> {
    let state = app.state::<DesktopState>();
    let _gate = state
        .connect_gate
        .try_lock()
        .map_err(|_| "正在連線，請稍候")?;
    if legacy && state.dirty.load(Ordering::SeqCst) {
        return Err("請先儲存或放棄編輯變更".into());
    }
    let profile_id = shell_projection_core::store::profile_id(&config)?;
    let label = connection_label(
        &config,
        &state
            .store
            .lock()
            .map_err(|_| "設定鎖錯誤")?
            .read()?
            .profiles,
    )?;
    if let Ok(current) = devices::session(app, &profile_id) {
        if legacy {
            *state.session.lock().map_err(|_| "連線鎖錯誤")? = Some(current.clone());
            let _ = app.emit_to("main", "session", devices::describe(&current)?);
        }
        return devices::describe(&current);
    }
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let events_app = app.clone();
    let event_id = profile_id.clone();
    let events: EventSink = Arc::new(move |event| {
        let state = events_app.state::<DesktopState>();
        let current = state
            .sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(&event_id).cloned());
        let Some(current) = current else {
            return;
        };
        if current.generation != generation {
            return;
        }
        let legacy = session(&events_app).is_ok_and(|s| s.generation == generation);
        match event {
            TransportEvent::Terminal(data) => {
                if current.profile["type"] == "serial" {
                    state.console_log.append(&event_id, &data);
                }
                let _ = events_app.emit_to(
                    "main",
                    "device-terminal",
                    json!({"id":event_id,"generation":generation,"data":data}),
                );
                if legacy {
                    let _ = events_app.emit_to("main", "terminal-data", data);
                }
            }
            TransportEvent::Notice(message) => {
                // A serial transport that fell back to its console (device
                // rebooted, shell logged out) is waiting for login again.
                if current.serial_console()
                    && let Ok(mut info) = current.info.lock()
                    && !info.is_null()
                {
                    *info = Value::Null;
                    drop(info);
                    let _ = events_app.emit_to("main", "devices-changed", ());
                    if legacy && let Ok(described) = devices::describe(&current) {
                        let _ = events_app.emit_to("main", "session", described);
                    }
                }
                let _ = events_app.emit_to(
                    "main",
                    "notice",
                    format!(
                        "{}: {message}",
                        current.profile["label"].as_str().unwrap_or("Device")
                    ),
                );
            }
            TransportEvent::Disconnected => {
                let _ = events_app.emit_to("main", "devices-changed", ());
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
                    if state
                        .store
                        .lock()
                        .map_err(|_| "設定鎖錯誤")?
                        .known_host(&id, fingerprint)?
                    {
                        return Ok(true);
                    }
                    let message = locale::language(app).choose(
                        format!("首次連接 {host}:{port}\n\n請比對裝置的主機指紋：\n{fingerprint}\n\n確認後將記住此指紋。"),
                        format!("First connection to {host}:{port}\n\nVerify the device host fingerprint:\n{fingerprint}\n\nThis fingerprint will be remembered after confirmation."),
                    );
                    let approved = app
                        .dialog()
                        .message(message)
                        .title(locale::tr(
                            app,
                            "確認 SSH 主機身分",
                            "Verify SSH host identity",
                        ))
                        .kind(MessageDialogKind::Warning)
                        .buttons(MessageDialogButtons::OkCancelCustom(
                            locale::tr(app, "信任並連線", "Trust and connect").into(),
                            locale::tr(app, "取消", "Cancel").into(),
                        ))
                        .blocking_show();
                    if !approved || state.closing.load(Ordering::SeqCst) {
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
            let transport = Arc::new(SerialTransport::connect(path, baud, events)?);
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
    let driver = Driver::new(transport, platform, kind)?;
    let info = if kind == "serial" {
        Value::Null
    } else {
        driver.read.invoke(R::Info, Value::Null)?.json()?
    };
    if state.closing.load(Ordering::SeqCst) {
        return Err("程式正在結束".into());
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
        writes: Mutex::new(()),
        serial,
    });
    let warning = history::register_session(&state.history, &state.sessions, &current)?;
    history::report_attach(app, &current, warning);
    if legacy {
        *state.session.lock().map_err(|_| "連線鎖錯誤")? = Some(current.clone());
        let _ = app.emit_to("main", "session", devices::describe(&current)?);
    }
    let _ = app.emit_to("main", "devices-changed", ());
    devices::describe(&current)
}

fn dispatch(app: &tauri::AppHandle, command: &str, payload: Value) -> Result<Value> {
    if command == "language-set" {
        return locale::set(app, payload);
    }
    if command.starts_with("external-editor-") {
        return external_editor::dispatch(app, command, payload);
    }
    if command.starts_with("html-") {
        return html_apps::dispatch(app, command, payload);
    }
    if command == "finish-exit" {
        let state = app.state::<DesktopState>();
        if !state.flushing_exit.swap(false, Ordering::SeqCst) {
            return Err("未要求結束程式".into());
        }
        if payload != true {
            return Err("使用設定尚未保存，已取消結束程式".into());
        }
        state.closing.store(true, Ordering::SeqCst);
        let _ = devices::disconnect_all(app);
        app.exit(0);
        return Ok(Value::Null);
    }
    if command.starts_with("console-log-") {
        return console_log::dispatch(app, command, payload);
    }
    if command.starts_with("preferences-") {
        return preferences::dispatch(app, command, payload);
    }
    if command.starts_with("history-") {
        return history::dispatch(app, command, payload);
    }
    if command.starts_with("device-job-")
        || matches!(command, "device-pick-files" | "device-pick-folder")
    {
        return file_jobs::dispatch(app, command, payload);
    }
    if command.starts_with("device-") {
        return devices::dispatch(app, command, payload);
    }
    if command.starts_with("custom-") {
        return custom_apps::dispatch(app, command, payload);
    }
    if command.starts_with("webapps-") {
        return webapps::dispatch(app, command, payload);
    }
    match command {
        "profiles" => {
            return Ok(json!(
                app.state::<DesktopState>()
                    .store
                    .lock()
                    .map_err(|_| "設定鎖錯誤")?
                    .read()?
                    .profiles
            ));
        }
        "serial-ports" => return shell_projection_core::serial_ports(),
        "connect" => return connect(app, payload, true),
        "disconnect" => {
            disconnect(app)?;
            return Ok(Value::Null);
        }
        "set-dirty" => {
            let value = payload.as_bool().ok_or("編輯狀態無效")?;
            app.state::<DesktopState>()
                .dirty
                .store(value, Ordering::SeqCst);
            return Ok(Value::Null);
        }
        "choose-key" => {
            return Ok(
                match app
                    .dialog()
                    .file()
                    .set_title(locale::tr(app, "選擇 SSH 私鑰", "Choose SSH private key"))
                    .blocking_pick_file()
                {
                    Some(file) => json!(
                        file.into_path()
                            .map_err(|e| e.to_string())?
                            .to_string_lossy()
                    ),
                    None => Value::Null,
                },
            );
        }
        _ => {}
    }
    let current = session(app)?;
    dispatch_session(app, &current, command, payload)
}
fn dispatch_session(
    app: &tauri::AppHandle,
    current: &Arc<Session>,
    command: &str,
    payload: Value,
) -> Result<Value> {
    if !valid_session(app, current) {
        return Err("裝置連線已變更".into());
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
        let _write = current.writes.lock().map_err(|_| "修改佇列錯誤")?;
        if !valid_session(app, current) {
            return Err("連線已變更，請重新操作".into());
        }
        let result = current.driver.write.invoke(op, payload)?;
        history::notify_warning(app, current, &result);
        return Ok(result);
    }
    match command {
        // `false`: back to the console (release the takeover). Waits for an
        // operation in flight; GUI mode can be enabled again afterwards.
        "serial-probe" if payload == json!(false) => {
            current.driver.transport.gui_mode(false)?;
            *current.info.lock().map_err(|_| "裝置資訊鎖錯誤")? = Value::Null;
            let _ = app.emit_to("main", "devices-changed", ());
            if session(app).is_ok_and(|s| s.generation == current.generation) {
                let _ = app.emit_to("main", "session", devices::describe(current)?);
            }
            Ok(Value::Null)
        }
        "serial-probe" => {
            current.driver.transport.gui_mode(true)?;
            match current
                .driver
                .read
                .invoke(R::Info, Value::Null)
                .and_then(|r| r.json())
            {
                Ok(info) => {
                    *current.info.lock().map_err(|_| "裝置資訊鎖錯誤")? = info.clone();
                    let _ = app.emit_to("main", "devices-changed", ());
                    if session(app).is_ok_and(|s| s.generation == current.generation) {
                        let _ = app.emit_to("main", "session", devices::describe(current)?);
                    }
                    Ok(info)
                }
                Err(e) => {
                    let _ = current.driver.transport.gui_mode(false);
                    Err(e)
                }
            }
        }
        "download" => {
            let path = absolute_path(payload.as_str().ok_or("路徑無效")?)?;
            let name = path.rsplit('/').next().unwrap_or("download");
            let Some(destination) = app
                .dialog()
                .file()
                .set_title(locale::tr(
                    app,
                    "下載檔案（上限 16 MiB）",
                    "Download file (16 MiB limit)",
                ))
                .set_file_name(name)
                .blocking_save_file()
            else {
                return Ok(json!(false));
            };
            if !valid_session(app, current) {
                return Err("連線已變更，請重新下載".into());
            }
            let bytes = current
                .driver
                .read
                .invoke(R::Download, json!(path))?
                .bytes()?;
            std::fs::write(destination.into_path().map_err(|e| e.to_string())?, bytes)
                .map_err(|e| e.to_string())?;
            Ok(json!(true))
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
#[tauri::command]
async fn request(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    command: String,
    payload: Option<Value>,
) -> std::result::Result<Value, shell_projection_core::api::ApiError> {
    if window.label() != "main" {
        return Err("未授權的視窗".into());
    }
    let url = window.url().map_err(|e| e.to_string())?;
    if !((url.scheme() == "tauri" && url.host_str() == Some("localhost"))
        || (matches!(url.scheme(), "http" | "https") && url.host_str() == Some("tauri.localhost")))
    {
        return Err("未授權的來源".into());
    }
    let state = app.state::<DesktopState>();
    if state.active.fetch_add(1, Ordering::SeqCst) >= 16 {
        state.active.fetch_sub(1, Ordering::SeqCst);
        return Err("操作過多，請稍候".into());
    }
    // Test runs log each request's name (never its payload) so a hung call is visible.
    #[cfg(debug_assertions)]
    let (label, started) = {
        let inner = payload.as_ref().and_then(|p| {
            p.get("operation")
                .or_else(|| p.get("command"))
                .and_then(Value::as_str)
        });
        let label = match inner {
            Some(inner) => format!("{command} {}", inner.chars().take(40).collect::<String>()),
            None => command.clone(),
        };
        smoke_log(&app, &format!("> {label}"));
        (label, std::time::Instant::now())
    };
    let worker = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        dispatch(&worker, &command, payload.unwrap_or(Value::Null))
    })
    .await
    .map_err(|e| e.to_string());
    state.active.fetch_sub(1, Ordering::SeqCst);
    #[cfg(debug_assertions)]
    smoke_log(
        &app,
        &format!(
            "< {label} {} {}ms",
            if matches!(result, Ok(Ok(_))) {
                "ok"
            } else {
                "error"
            },
            started.elapsed().as_millis()
        ),
    );
    result?.map_err(Into::into)
}
/// Appends one line to `<smoke root>/progress.log`; a no-op outside test runs.
#[cfg(debug_assertions)]
fn smoke_log(app: &tauri::AppHandle, line: &str) {
    use std::io::Write;
    let state = app.state::<DesktopState>();
    let Some(root) = state.smoke.as_ref() else {
        return;
    };
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("progress.log"))
    {
        let line: String = line.chars().take(2000).collect();
        // One write per line keeps concurrent appends from interleaving.
        let _ = file.write_all(format!("{millis} {}\n", line.replace('\n', " | ")).as_bytes());
    }
}
#[cfg(debug_assertions)]
#[tauri::command]
fn smoke_progress(app: tauri::AppHandle, window: tauri::WebviewWindow, line: String) -> Result<()> {
    if window.label() != "main" {
        return Err("未授權的視窗".into());
    }
    smoke_log(&app, &line);
    Ok(())
}
#[cfg(debug_assertions)]
#[tauri::command]
fn smoke_report(app: tauri::AppHandle, window: tauri::WebviewWindow, result: Value) -> Result<()> {
    if window.label() != "main" {
        return Err("未授權的視窗".into());
    }
    let state = app.state::<DesktopState>();
    let root = state.smoke.as_ref().ok_or("僅限測試模式")?;
    smoke_log(&app, &format!("report ok={}", result["ok"] == true));
    std::fs::write(
        root.join("result.json"),
        serde_json::to_vec_pretty(&result).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if result["ok"] == true && result["verify_exit_flush"] == true {
        flush_and_exit(&app);
        return Ok(());
    }
    let _ = disconnect(&app);
    state.closing.store(true, Ordering::SeqCst);
    app.exit(if result["ok"] == true { 0 } else { 1 });
    Ok(())
}
fn needs_exit_confirmation(app: &tauri::AppHandle) -> bool {
    let state = app.state::<DesktopState>();
    !state.closing.load(Ordering::SeqCst)
        && (state.dirty.load(Ordering::SeqCst)
            || file_jobs::active(app)
            || state.custom_dirty.load(Ordering::SeqCst)
            || state.active.load(Ordering::SeqCst) > 0
            || state.sessions.lock().map(|s| !s.is_empty()).unwrap_or(true)
            || state
                .device_dirty
                .lock()
                .map(|s| !s.is_empty())
                .unwrap_or(true))
}
fn flush_and_exit(app: &tauri::AppHandle) {
    let state = app.state::<DesktopState>();
    if state.flushing_exit.swap(true, Ordering::SeqCst) {
        return;
    }
    if app.emit_to("main", "flush-settings", ()).is_err() {
        state.flushing_exit.store(false, Ordering::SeqCst);
    }
}
fn confirm_exit(app: &tauri::AppHandle) {
    if app
        .state::<DesktopState>()
        .confirming
        .swap(true, Ordering::SeqCst)
    {
        return;
    }
    let handle = app.clone();
    app.dialog()
        .message(locale::tr(app, "未儲存的文字會遺失。連線將關閉，遠端程序可能繼續執行。", "Unsaved text will be lost. Connections will close; remote processes may continue running."))
        .title(locale::tr(app, "結束 Shell Projection？", "Quit Shell Projection?"))
        .buttons(MessageDialogButtons::OkCancelCustom(
            locale::tr(app, "結束", "Quit").into(),
            locale::tr(app, "取消", "Cancel").into(),
        ))
        .show(move |approved| {
            handle
                .state::<DesktopState>()
                .confirming
                .store(false, Ordering::SeqCst);
            if approved {
                flush_and_exit(&handle);
            }
        });
}
#[cfg(debug_assertions)]
fn smoke_store_identifier(root: &std::path::Path) -> Result<[u8; 16]> {
    let root = root
        .canonicalize()
        .map_err(|e| format!("Invalid UI test root: {e}"))?;
    // Stable, non-secret namespace hash. Canonicalization keeps /var and
    // /private/var aliases on the same store across test-process restarts.
    let mut hash = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58du128;
    for byte in root.as_os_str().as_encoded_bytes() {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    Ok(hash.to_be_bytes())
}
#[cfg(debug_assertions)]
fn isolate_smoke_webview(config: &mut tauri::Config, root: &std::path::Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    let supported = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|version| version.trim().split('.').next()?.parse::<u32>().ok())
        .is_some_and(|major| major >= 14);
    #[cfg(not(target_os = "macos"))]
    let supported = false;
    if !supported {
        return Err(
            "isolated UI tests require macOS 14+; refusing to use the normal WebView data store"
                .into(),
        );
    }
    let identifier = smoke_store_identifier(root)?;
    let main = config
        .app
        .windows
        .iter_mut()
        .find(|window| window.label == "main")
        .ok_or("Missing main UI test window")?;
    main.data_store_identifier = Some(identifier);
    // tauri-runtime 2.11.3's WindowConfig conversion drops this identifier.
    // Build the smoke window explicitly below so it cannot use the default store.
    main.create = false;
    Ok(())
}
fn main() {
    let context = tauri::generate_context!();
    #[cfg(debug_assertions)]
    let context = {
        let mut context = context;
        if let Some(root) = std::env::var_os("SHELL_PROJECTION_SMOKE")
            && let Err(error) =
                isolate_smoke_webview(context.config_mut(), std::path::Path::new(&root))
        {
            eprintln!("{error}");
            std::process::exit(1);
        }
        context
    };
    let builder = tauri::Builder::default()
        .register_uri_scheme_protocol("htmlapp", |context, request| {
            let result = html_apps::document(context.app_handle(), request.uri().path(), request.uri().query().unwrap_or(""));
            let status = if result.is_ok() { 200 } else { 404 };
            tauri::http::Response::builder().status(status)
                .header("Content-Type", "text/html; charset=utf-8")
                .header("Cache-Control", "no-store")
                .header("Referrer-Policy", "no-referrer")
                .header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-src 'none'; sandbox allow-scripts")
                .body(result.unwrap_or_else(|_| "HTML App unavailable".into()).into_bytes()).unwrap()
        })
        .plugin(tauri_plugin_dialog::init())
        .menu(|app| locale::menu(app, locale::Language::TraditionalChinese))
        .on_menu_event(|app, event| {
            for (label, window) in app.webview_windows() {
                if !label.starts_with("webapp-") || !window.is_focused().unwrap_or(false) {
                    continue;
                }
                match event.id().as_ref() {
                    "web-back" => {
                        let _ = window.eval("history.back()");
                    }
                    "web-forward" => {
                        let _ = window.eval("history.forward()");
                    }
                    "web-reload" => {
                        let _ = window.eval("location.reload()");
                    }
                    "web-home" => {
                        // Never block the UI thread on the registry lock: a builder may be waiting for it.
                        let handle = app.clone();
                        let id = label.trim_start_matches("webapp-").to_owned();
                        tauri::async_runtime::spawn_blocking(move || {
                            let _ = webapps::dispatch(&handle, "webapps-home", json!({"id":id}));
                        });
                    }
                    _ => {}
                }
                break;
            }
        });
    #[cfg(debug_assertions)]
    let builder = builder.invoke_handler(tauri::generate_handler![
        request,
        smoke_report,
        smoke_progress
    ]);
    #[cfg(not(debug_assertions))]
    let builder = builder.invoke_handler(tauri::generate_handler![request]);
    builder
        .setup(|app| {
            let directory = app.path().app_data_dir()?;
            #[cfg(debug_assertions)]
            let smoke = std::env::var_os("SHELL_PROJECTION_SMOKE").map(PathBuf::from);
            #[cfg(debug_assertions)]
            let directory = smoke
                .as_ref()
                .map(|r| r.join("profile"))
                .unwrap_or(directory);
            let console_log = {
                let notice_app = app.handle().clone();
                console_log::ConsoleLog::new(
                    directory.join("serial-logs"),
                    console_log::MAX_LOG_BYTES,
                    move |message| {
                        let _ = notice_app.emit_to("main", "notice", message);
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
            let history_smoke = smoke.is_some();
            #[cfg(not(debug_assertions))]
            let history_smoke = false;
            app.manage(DesktopState {
                console_log,
                history: history::DesktopHistory::new(
                    history::history_directory(
                        &directory,
                        std::env::var_os("SHELL_PROJECTION_APP_DIR"),
                        history_smoke,
                    ),
                    history_enabled,
                ),
                locale: locale::Locale::default(),
                external_editor: Mutex::new(external_editor::Store::new(&directory)),
                html_apps: shell_projection_core::html_apps::Store(
                    std::env::var_os("SHELL_PROJECTION_APP_DIR")
                        .map(std::path::PathBuf::from)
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
                custom_execution: Mutex::new(()),
                custom_dirty: AtomicBool::new(false),
                custom_local: Arc::new(LocalTransport::new(silent_events())),
                custom_local_writes: Mutex::new(()),
                session: Mutex::new(None),
                sessions: Mutex::new(std::collections::HashMap::new()),
                device_dirty: Mutex::new(std::collections::HashSet::new()),
                generation: AtomicU64::new(0),
                connect_gate: Mutex::new(()),
                store: Mutex::new(ConnectionStore::new(&directory)),
                webapps: Mutex::new(shell_projection_core::webapps::WebAppStore::new(&directory)),
                active: AtomicUsize::new(0),
                dirty: AtomicBool::new(false),
                closing: AtomicBool::new(false),
                confirming: AtomicBool::new(false),
                #[cfg(debug_assertions)]
                smoke,
            });
            #[cfg(debug_assertions)]
            if let Some(root) = &app.state::<DesktopState>().smoke {
                let config = app.config().app.windows.iter()
                    .find(|window| window.label == "main")
                    .ok_or("Missing main UI test window")?;
                let identifier = config.data_store_identifier
                    .ok_or("Missing isolated UI test data store identifier")?;
                tauri::WebviewWindowBuilder::from_config(app, config)?
                    .data_store_identifier(identifier)
                    .data_directory(root.join("webview"))
                    // WebKit suspends an inactive (covered or background) web view on macOS 14+,
                    // which stalls an unattended test run until the window is shown again.
                    .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
                    .build()?;
            }
            Ok(())
        })
        .on_page_load(|window, payload| {
            #[cfg(debug_assertions)]
            if window.label() == "main"
                && matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
            {
                let app = window.app_handle();
                let state = app.state::<DesktopState>();
                if let Some(root) = &state.smoke
                    && !root.join("demo-mode").exists()
                {
                    // Evaluated separately so a scenario that fails to parse is still reported.
                    let _ = window.eval(include_str!("smoke_progress.js"));
                    let script = format!(
                        "window.__smokeRoot = {}; window.__smokeWebUrl = {}; window.__smokeI18nIsolationProbe = {};\n{}\n{}\n{}\n{}\nwindow.__smokeLoaded = true;",
                        serde_json::to_string(&root.to_string_lossy()).unwrap(),
                        serde_json::to_string(
                            &std::fs::read_to_string(root.join("web-url.txt")).unwrap_or_default()
                        )
                        .unwrap(),
                        root.join("i18n-isolation-probe").exists(),
                        include_str!("smoke_html.js"),
                        include_str!("smoke_history.js"),
                        include_str!("smoke_console_log.js"),
                        if root.join("i18n-mode").exists() {
                            include_str!("smoke_i18n.js")
                        } else if root.join("html-agent.json").exists() {
                            include_str!("smoke_html_agent.js")
                        } else if root.join("serial-desktop.json").exists() {
                            include_str!("smoke_serial_desktop.js")
                        } else if root.join("devices.json").exists() {
                            include_str!("smoke_devices.js")
                        } else if root.join("restore-phase").exists() {
                            include_str!("smoke_restore.js")
                        } else {
                            include_str!("smoke.js")
                        }
                    );
                    let _ = window.eval(&script);
                }
            }
            #[cfg(not(debug_assertions))]
            let _ = (window, payload);
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    let _ = window.app_handle().emit_to("main", "webapps-changed", ());
                }
                return;
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if needs_exit_confirmation(window.app_handle()) {
                    confirm_exit(window.app_handle());
                } else {
                    flush_and_exit(window.app_handle());
                }
            }
        })
        .build(context)
        .expect("無法啟動 Shell Projection")
        .run(|app, event| match event {
            tauri::RunEvent::ExitRequested { api, .. }
                if !app.state::<DesktopState>().closing.load(Ordering::SeqCst) =>
            {
                api.prevent_exit();
                if needs_exit_confirmation(app) {
                    confirm_exit(app);
                } else {
                    flush_and_exit(app);
                }
            }
            tauri::RunEvent::Exit => {
                file_jobs::cancel_all(app);
                app.state::<DesktopState>().custom_local.disconnect();
                let _ = devices::disconnect_all(app);
            }
            _ => {}
        });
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

#[cfg(all(test, debug_assertions, unix))]
mod smoke_store_tests {
    use super::*;
    #[test]
    fn smoke_roots_have_distinct_stable_stores_and_aliases_share_one() {
        let base = std::env::temp_dir().join(format!(
            "projection-store-test-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        std::fs::create_dir(&base).unwrap();
        let first = base.join("first");
        let second = base.join("second");
        let alias = base.join("alias");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::os::unix::fs::symlink(&first, &alias).unwrap();
        let id = smoke_store_identifier(&first).unwrap();
        assert_eq!(id, smoke_store_identifier(&first).unwrap());
        assert_eq!(id, smoke_store_identifier(&alias).unwrap());
        assert_ne!(id, smoke_store_identifier(&second).unwrap());
        assert!(smoke_store_identifier(&base.join("absent")).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }
}

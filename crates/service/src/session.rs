//! Device sessions: connecting, and running one device command on a session.
use crate::{Event, Prompt, Result, Service, devices, history, input_text, number};
use serde_json::{Value, json};
use shell_projection_core::{
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, Platform},
    transport::*,
};
use std::sync::{Arc, Mutex, atomic::Ordering};

pub struct Session {
    pub(crate) profile: Value,
    pub(crate) info: Mutex<Value>,
    pub(crate) profile_id: String,
    pub(crate) driver: Driver,
    pub(crate) generation: u64,
    pub(crate) writes: Mutex<()>,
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
    let state = service;
    let _gate = state
        .connect_gate
        .try_lock()
        .map_err(|_| "正在連線，請稍候")?;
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
    if let Ok(current) = devices::session(service, &profile_id) {
        return devices::describe(&current);
    }
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    // Weak: the session (through its transport) owns this sink.
    let events_service = Arc::downgrade(service);
    let event_id = profile_id.clone();
    let events: EventSink = Arc::new(move |event| {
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
        if current.generation != generation {
            return;
        }
        match event {
            TransportEvent::Terminal(data) => {
                if current.profile["type"] == "serial" {
                    state.console_log.append(&event_id, &data);
                }
                state.emit(Event::Terminal {
                    id: event_id.clone(),
                    generation,
                    data,
                });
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
                    let approved = state.confirm(Prompt {
                        title: state
                            .tr("確認 SSH 主機身分", "Verify SSH host identity")
                            .into(),
                        message,
                        accept: state.tr("信任並連線", "Trust and connect").into(),
                        cancel: state.tr("取消", "Cancel").into(),
                    });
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
    history::report_attach(service, &current, warning);
    state.emit(Event::DevicesChanged);
    devices::describe(&current)
}

pub fn dispatch_session(
    service: &Service,
    current: &Arc<Session>,
    command: &str,
    payload: Value,
) -> Result<Value> {
    if !valid_session(service, current) {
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
        if !valid_session(service, current) {
            return Err("連線已變更，請重新操作".into());
        }
        let result = current.driver.write.invoke(op, payload)?;
        history::notify_warning(service, current, &result);
        return Ok(result);
    }
    match command {
        // `false`: back to the console (release the takeover). Waits for an
        // operation in flight; GUI mode can be enabled again afterwards.
        "serial-probe" if payload == json!(false) => {
            current.driver.transport.gui_mode(false)?;
            *current.info.lock().map_err(|_| "裝置資訊鎖錯誤")? = Value::Null;
            service.emit(Event::DevicesChanged);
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
                    service.emit(Event::DevicesChanged);
                    Ok(info)
                }
                Err(e) => {
                    let _ = current.driver.transport.gui_mode(false);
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

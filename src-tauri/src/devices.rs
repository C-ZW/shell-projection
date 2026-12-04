//! PC-owned device sessions. Window focus never selects a command's target.
use crate::{DesktopState, Result, Session, dispatch_session, input_text};
use serde_json::{Value, json};
use std::sync::Arc;
use tauri::{Emitter, Manager};

pub fn session(app: &tauri::AppHandle, id: &str) -> Result<Arc<Session>> {
    app.state::<DesktopState>()
        .sessions
        .lock()
        .map_err(|_| "連線鎖錯誤")?
        .get(id)
        .cloned()
        .filter(|s| s.driver.transport.connected())
        .ok_or_else(|| "STALE_SESSION: 裝置未連線".into())
}
pub fn describe(current: &Session) -> Result<Value> {
    let info = current.info.lock().map_err(|_| "裝置資訊鎖錯誤")?.clone();
    Ok(
        json!({"profile":current.profile,"info":info,"generation":current.generation,"capabilities":current.driver.capabilities(&info),"state":if !current.driver.transport.connected() {"disconnected"} else if info.is_null() || current.serial_console() {"serial-login"} else {"connected"}}),
    )
}
pub fn disconnect(app: &tauri::AppHandle, id: &str) -> Result<()> {
    let state = app.state::<DesktopState>();
    let previous = state.sessions.lock().map_err(|_| "連線鎖錯誤")?.remove(id);
    if let Some(current) = previous {
        current.driver.disconnect();
    }
    let _ = app.emit_to("main", "devices-changed", ());
    Ok(())
}
pub fn disconnect_all(app: &tauri::AppHandle) -> Result<()> {
    let ids: Vec<_> = app
        .state::<DesktopState>()
        .sessions
        .lock()
        .map_err(|_| "連線鎖錯誤")?
        .keys()
        .cloned()
        .collect();
    for id in ids {
        disconnect(app, &id)?;
    }
    Ok(())
}
fn parse_request(payload: Value) -> Result<shell_projection_core::api::DeviceRequest> {
    let request: shell_projection_core::api::DeviceRequest =
        serde_json::from_value(payload).map_err(|_| "INVALID_REQUEST: 裝置請求格式無效")?;
    if request.api_version != 1 {
        return Err("INVALID_REQUEST: 不支援的 API 版本".into());
    }
    Ok(request)
}
pub fn dispatch(app: &tauri::AppHandle, command: &str, payload: Value) -> Result<Value> {
    let state = app.state::<DesktopState>();
    let payload = if command == "device-request" {
        let request = parse_request(payload)?;
        let current = session(app, &request.session.id)?;
        if current.generation != request.session.generation {
            return Err("STALE_SESSION: 裝置連線已變更".into());
        }
        let info = current.info.lock().map_err(|_| "裝置資訊鎖錯誤")?.clone();
        shell_projection_core::api::require(
            &current.driver.capabilities(&info),
            &request.operation,
        )?;
        let command = shell_projection_core::api::command(&request.operation)
            .ok_or("UNSUPPORTED_OPERATION: 未知操作")?;
        json!({"id":request.session.id,"generation":request.session.generation,"command":command,"payload":request.input})
    } else {
        payload
    };
    match command {
        "device-operations" => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Query {
                session: shell_projection_core::api::SessionRef,
                #[serde(default)]
                include_unsupported: bool,
            }
            let query: Query =
                serde_json::from_value(payload).map_err(|e| format!("INVALID_REQUEST: {e}"))?;
            let current = session(app, &query.session.id)?;
            if current.generation != query.session.generation {
                return Err("STALE_SESSION: Obtain a fresh session reference".into());
            }
            let info = current
                .info
                .lock()
                .map_err(|_| "Device info lock failed")?
                .clone();
            let mut result = shell_projection_core::operation_catalog::discover(
                &current.driver,
                &info,
                shell_projection_core::operation_catalog::Surface::Desktop,
                query.include_unsupported,
            );
            result["session"] = json!(query.session);
            Ok(result)
        }
        "device-list" => {
            let profiles = state
                .store
                .lock()
                .map_err(|_| "設定鎖錯誤")?
                .read()?
                .profiles;
            let mut entries = Vec::new();
            for profile in profiles {
                entries.push(match session(app, profile["id"].as_str().unwrap_or("")) {
                    Ok(s) => describe(&s)?,
                    Err(_) => json!({"profile":profile,"state":"disconnected"}),
                });
            }
            Ok(json!(entries))
        }
        "device-connect" => crate::connect(app, payload),
        "device-dirty" => {
            let id = input_text(&payload, "id", 160)?;
            if !id.starts_with("device-") {
                return Err("視窗 ID 無效".into());
            }
            let dirty = payload["dirty"].as_bool().ok_or("編輯狀態無效")?;
            let mut entries = state.device_dirty.lock().map_err(|_| "編輯狀態鎖錯誤")?;
            if dirty {
                entries.insert(id.into());
            } else {
                entries.remove(id);
            }
            Ok(Value::Null)
        }
        "device-disconnect" | "device-request" => {
            let id = input_text(&payload, "id", 80)?;
            let current = session(app, id)?;
            if payload["generation"].as_u64() != Some(current.generation) {
                return Err("STALE_SESSION: 裝置連線已變更，請重新操作".into());
            }
            if command == "device-disconnect" {
                disconnect(app, id)?;
                return Ok(Value::Null);
            }
            let operation = input_text(&payload, "command", 32)?;
            let result = dispatch_session(app, &current, operation, payload["payload"].clone())?;
            if !crate::valid_session(app, &current) {
                return Err("STALE_SESSION: 執行期間裝置已斷線；結果未知，請重新查證".into());
            }
            Ok(result)
        }
        _ => Err("未知的裝置操作".into()),
    }
}

#[cfg(test)]
mod request_tests {
    use super::*;

    #[test]
    fn only_the_current_envelope_is_accepted() {
        let current = json!({"apiVersion":1,"session":{"id":"a","generation":1},"operation":"files.read","input":"/x"});
        assert!(parse_request(current.clone()).is_ok());
        let old = json!({"id":"a","generation":1,"command":"read","payload":"/x"});
        assert!(parse_request(old).is_err());
        assert!(parse_request(Value::Null).is_err());
        let mut version = current;
        version["apiVersion"] = json!(2);
        assert!(parse_request(version).is_err());
    }
}

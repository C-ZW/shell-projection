use crate::{DesktopState, Result, input_text, session};
use serde_json::{Value, json};
use shell_projection_core::custom_apps::*;
use std::{
    collections::BTreeMap,
    io::Read,
    sync::{Arc, atomic::Ordering},
};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;

fn definition(input: &Value) -> Result<AppDefinition> {
    parse_definition(&serde_json::to_vec(input).map_err(|e| e.to_string())?)
}
pub fn dispatch(app: &tauri::AppHandle, command: &str, payload: Value) -> Result<Value> {
    let state = app.state::<DesktopState>();
    match command {
        "custom-dirty" => {
            state.custom_dirty.store(
                payload.as_bool().ok_or("App 草稿狀態無效")?,
                Ordering::SeqCst,
            );
            return Ok(Value::Null);
        }
        "custom-context" => {
            let profiles = state
                .store
                .lock()
                .map_err(|_| "連線設定鎖錯誤")?
                .read()?
                .profiles;
            let active = session(app).ok();
            let generation = active.as_ref().map(|s| s.generation).unwrap_or(0);
            let sessions: BTreeMap<String, u64> = state
                .sessions
                .lock()
                .map_err(|_| "連線鎖錯誤")?
                .iter()
                .filter(|(_, s)| s.driver.transport.connected())
                .map(|(id, s)| (id.clone(), s.generation))
                .collect();
            return Ok(
                json!({"generation":generation,"sessions":sessions,"connected":active.is_some(),"active_profile_id":active.map(|current|current.profile_id.clone()),"profiles":profiles,"local":cfg!(target_os="macos")}),
            );
        }
        "custom-state-load" | "custom-state-save" | "custom-state-reset" => {
            let id = input_text(&payload, "id", 36)?;
            let apps = state.custom_apps.lock().map_err(|_| "App 設定鎖錯誤")?;
            let saved = apps
                .read()?
                .into_iter()
                .find(|entry| entry.id == id)
                .ok_or("找不到 App")?;
            if payload["revision"].as_u64() != Some(saved.revision) {
                return Err("App 定義已變更，請重新開啟視窗".into());
            }
            let store = state.app_state.lock().map_err(|_| "App 使用設定鎖錯誤")?;
            if command == "custom-state-save" {
                store.save(
                    &saved,
                    serde_json::from_value(payload["preferences"].clone())
                        .map_err(|_| "App 使用設定格式無效")?,
                )?;
                return Ok(Value::Null);
            }
            if command == "custom-state-reset" {
                store.remove(id)?;
            }
            let (preferences, changed) = store.load(&saved)?;
            return Ok(json!({"preferences":preferences,"definition_changed":changed}));
        }
        "custom-list" => {
            return Ok(json!(
                state
                    .custom_apps
                    .lock()
                    .map_err(|_| "App 設定鎖錯誤")?
                    .read()?
            ));
        }
        "custom-operations" => return Ok(definition(&payload)?.describe_operations()),
        "custom-validate" => return Ok(json!(definition(&payload)?)),
        "custom-import" => {
            let Some(file) = app
                .dialog()
                .file()
                .set_title(crate::locale::tr(
                    app,
                    "匯入 App 定義",
                    "Import App definition",
                ))
                .add_filter(
                    crate::locale::tr(app, "App 定義", "App definition"),
                    &["json"],
                )
                .blocking_pick_file()
            else {
                return Ok(Value::Null);
            };
            let file = std::fs::File::open(file.into_path().map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            let mut bytes = Vec::new();
            file.take(256 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            return Ok(json!(parse_definition(&bytes)?));
        }
        "custom-export" => {
            let id = input_text(&payload, "id", 36)?;
            let entry = state
                .custom_apps
                .lock()
                .map_err(|_| "App 設定鎖錯誤")?
                .read()?
                .into_iter()
                .find(|a| a.id == id)
                .ok_or("找不到 App")?;
            let Some(file) = app
                .dialog()
                .file()
                .set_title(crate::locale::tr(
                    app,
                    "匯出 App 定義",
                    "Export App definition",
                ))
                .set_file_name("custom-app.json")
                .add_filter(
                    crate::locale::tr(app, "App 定義", "App definition"),
                    &["json"],
                )
                .blocking_save_file()
            else {
                return Ok(json!(false));
            };
            std::fs::write(
                file.into_path().map_err(|e| e.to_string())?,
                serde_json::to_vec_pretty(&entry.definition).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            return Ok(json!(true));
        }
        "custom-save" | "custom-remove" => {
            let _gate = state
                .custom_execution
                .try_lock()
                .map_err(|_| "App 操作執行中，請稍後修改定義")?;
            let store = state.custom_apps.lock().map_err(|_| "App 設定鎖錯誤")?;
            let result = if command == "custom-save" {
                json!(store.save(
                    payload["id"].as_str(),
                    payload["revision"].as_u64(),
                    definition(&payload["definition"])?
                )?)
            } else {
                let id = input_text(&payload, "id", 36)?;
                let revision = payload["revision"].as_u64().ok_or("缺少版本")?;
                if !store
                    .read()?
                    .iter()
                    .any(|entry| entry.id == id && entry.revision == revision)
                {
                    return Err("App 已變更或不存在".into());
                }
                state
                    .app_state
                    .lock()
                    .map_err(|_| "App 使用設定鎖錯誤")?
                    .remove(id)?;
                store.remove(id, revision)?;
                Value::Null
            };
            let _ = app.emit_to("main", "custom-changed", ());
            return Ok(result);
        }
        "custom-read" | "custom-write" | "custom-preview-read" | "custom-preview-write" => {}
        _ => return Err("不支援的自訂 App 操作".into()),
    }
    let _gate = state
        .custom_execution
        .try_lock()
        .map_err(|_| "另一個 App 操作執行中，請稍後重試")?;
    let def = if command.starts_with("custom-preview-") {
        definition(&payload["definition"])?
    } else {
        let id = input_text(&payload, "id", 36)?;
        let saved = state
            .custom_apps
            .lock()
            .map_err(|_| "App 設定鎖錯誤")?
            .read()?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or("找不到 App")?;
        if payload["revision"].as_u64() != Some(saved.revision) {
            return Err("App 定義已變更，請重新開啟視窗".into());
        }
        saved.definition
    };
    let inputs: BTreeMap<String, String> =
        serde_json::from_value(payload["parameters"].clone()).map_err(|_| "表單參數格式無效")?;
    let parameters = def.parameters(&inputs)?;
    let mappings: BTreeMap<String, String> =
        serde_json::from_value(payload["bindings"].clone()).map_err(|_| "Target 綁定格式無效")?;
    if mappings.keys().any(|key| !def.targets.contains_key(key)) {
        return Err("未知的 target 綁定".into());
    }
    let operation = input_text(&payload, "operation", 48)?;
    let write = command.ends_with("-write");
    let binding = if write {
        def.implementation.write.get(operation)
    } else {
        def.implementation.read.get(operation)
    }
    .ok_or("操作不屬於此 source")?;
    let destination = mappings.get(&binding.target).ok_or("請選擇操作的裝置")?;
    let current = if destination.starts_with("profile-") {
        Some(crate::devices::session(app, destination)?)
    } else {
        None
    };
    let expected = payload["generations"][destination]
        .as_u64()
        .or_else(|| payload["generation"].as_u64());
    let target: Arc<dyn CommandTarget> = match destination.as_str() {
        destination if destination.starts_with("profile-") => {
            let session = current.as_ref().unwrap();
            shell_projection_core::app_state::require_profile(destination, &session.profile_id)?;
            if expected != Some(session.generation) || !crate::valid_session(app, session) {
                return Err("裝置連線已變更，請重新選擇 target".into());
            }
            Arc::new(ShellCommandTarget(session.driver.transport.clone()))
        }
        "local" if cfg!(target_os = "macos") => {
            Arc::new(ShellCommandTarget(state.custom_local.clone()))
        }
        _ => return Err("請選擇可用的 target".into()),
    };
    let _writes = if write {
        Some(if let Some(current) = &current {
            current.writes.try_lock().map_err(|_| "裝置修改執行中")?
        } else {
            state
                .custom_local_writes
                .try_lock()
                .map_err(|_| "本機修改執行中")?
        })
    } else {
        None
    };
    // Recheck after acquiring the write guard; never silently follow a new session.
    if let Some(current) = &current
        && !crate::valid_session(app, current)
    {
        return Err("裝置連線已變更".into());
    }
    let targets = BTreeMap::from([(binding.target.clone(), target)]);
    let result = if write {
        AppWriteSource {
            bindings: &def.implementation.write,
            targets: &targets,
        }
        .invoke(operation, &parameters)
    } else {
        AppReadSource {
            bindings: &def.implementation.read,
            targets: &targets,
        }
        .invoke(operation, &parameters)
    }?;
    if let Some(current) = &current
        && !crate::valid_session(app, current)
    {
        return Err("執行期間裝置連線已變更；結果未知，請重新查證".into());
    }
    Ok(
        json!({"result":result,"target":destination,"operation":operation,"source":if write {"write"} else {"read"}}),
    )
}

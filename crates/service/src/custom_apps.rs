use crate::{Event, Result, Service, input_text};
use serde_json::{Value, json};
use shell_projection_core::custom_apps::*;
use std::{
    collections::BTreeMap,
    io::Read,
    path::Path,
    sync::{Arc, atomic::Ordering},
};

fn definition(input: &Value) -> Result<AppDefinition> {
    parse_definition(&serde_json::to_vec(input).map_err(|e| e.to_string())?)
}
/// `custom-import`: the definition in the bytes of a chosen file.
pub fn import_bytes(bytes: &[u8]) -> Result<Value> {
    Ok(json!(parse_definition(bytes)?))
}
/// `custom-import` of a chosen PC file; reads one byte past the parser's limit.
pub fn import_file(path: &Path) -> Result<Value> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(256 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    import_bytes(&bytes)
}
/// `custom-export {id}`: the saved definition, looked up before any picker opens.
pub fn export_definition(service: &Service, payload: &Value) -> Result<AppDefinition> {
    let id = input_text(payload, "id", 36)?;
    let entry = service
        .custom_apps
        .lock()
        .map_err(|_| "App 設定鎖錯誤")?
        .read()?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or("找不到 App")?;
    Ok(entry.definition)
}
/// Write an exported definition (pretty JSON) to a chosen PC file.
pub fn write_definition(definition: &AppDefinition, path: &Path) -> Result<()> {
    crate::preferences::write_private(
        path,
        ".custom-export-",
        &serde_json::to_vec_pretty(definition).map_err(|e| e.to_string())?,
    )
}
pub fn dispatch(service: &Service, command: &str, payload: Value) -> Result<Value> {
    let state = service;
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
            let sessions: BTreeMap<String, u64> = state
                .sessions
                .lock()
                .map_err(|_| "連線鎖錯誤")?
                .iter()
                .filter(|(_, s)| s.driver.transport.connected())
                .map(|(id, s)| (id.clone(), s.generation))
                .collect();
            return Ok(
                json!({"sessions":sessions,"profiles":profiles,"local":cfg!(target_os="macos")}),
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
        "custom-save" | "custom-remove" => {
            let _gate = state
                .custom_execution
                .try_write()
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
            state.emit(Event::CustomChanged);
            return Ok(result);
        }
        "custom-read" | "custom-write" | "custom-preview-read" | "custom-preview-write" => {}
        _ => return Err("不支援的自訂 App 操作".into()),
    }
    // Shared: commands of different apps and devices run side by side (writes
    // to one device stay serial through `Session::writes`). Only a save or
    // remove of a definition excludes them.
    let _gate = state
        .custom_execution
        .try_read()
        .map_err(|_| "App 定義正在修改，請稍後重試")?;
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
        Some(crate::devices::session(service, destination)?)
    } else {
        None
    };
    let expected = payload["generations"][destination].as_u64();
    let target: Arc<dyn CommandTarget> = match destination.as_str() {
        destination if destination.starts_with("profile-") => {
            let session = current.as_ref().unwrap();
            shell_projection_core::app_state::require_profile(destination, &session.profile_id)?;
            if expected != Some(session.generation) || !crate::valid_session(service, session) {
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
        && !crate::valid_session(service, current)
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
        && !crate::valid_session(service, current)
    {
        return Err("執行期間裝置連線已變更；結果未知，請重新查證".into());
    }
    Ok(
        json!({"result":result,"target":destination,"operation":operation,"source":if write {"write"} else {"read"}}),
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn definition() -> AppDefinition {
        parse_definition(serde_json::to_string(&json!({
            "version":1,"name":"Test app","icon":"terminal","targets":{"reader":"Reader"},
            "implementation":{"read":{"read":{"target":"reader","program":"true","args":[],"parser":"text"}},"write":{}},
            "views":[{"label":"Output","kind":"output","source":"read"}]
        })).unwrap().as_bytes()).unwrap()
    }
    struct QuietHost;
    impl crate::Host for QuietHost {
        fn emit(&self, _: Event) -> bool {
            true
        }
        fn confirm(&self, _: crate::Prompt) -> bool {
            false
        }
    }
    const BUSY: &str = "另一個 App 操作執行中，請稍後重試";

    #[test]
    fn a_running_command_does_not_reject_other_commands_but_blocks_saves() {
        let dir = directory("gate");
        let service = Service::new(
            crate::ServiceConfig {
                data_dir: dir.clone(),
                app_dir_override: None,
                #[cfg(debug_assertions)]
                test_root: None,
            },
            Arc::new(QuietHost),
        );
        let preview = json!({
            "definition": definition(),
            "parameters": {},
            "bindings": {"reader": "profile-other"},
            "operation": "read",
        });
        // One command is running (holds the gate).
        let running = service.custom_execution.try_read().unwrap();
        let other = dispatch(&service, "custom-preview-read", preview.clone()).unwrap_err();
        assert_ne!(other, BUSY, "another app must not be rejected as busy");
        // A save or remove is still refused while a command runs.
        let save = dispatch(&service, "custom-save", json!({"definition": definition()}));
        assert_eq!(save.unwrap_err(), "App 操作執行中，請稍後修改定義");
        drop(running);
        dispatch(&service, "custom-save", json!({"definition": definition()})).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn directory(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sp-export-{name}-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn export_is_private_and_replaces_a_regular_file() {
        let dir = directory("regular");
        let path = dir.join("app.json");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_definition(&definition(), &path).unwrap();
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["name"], "Test app");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        write_definition(&definition(), &dir.join("new.json")).unwrap();
        assert_eq!(
            std::fs::metadata(dir.join("new.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(names.len(), 2, "no temporary file is left behind");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_does_not_write_through_a_symbolic_link() {
        let dir = directory("link");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "precious").unwrap();
        let path = dir.join("app.json");
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        write_definition(&definition(), &path).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert!(
            !std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["name"], "Test app");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

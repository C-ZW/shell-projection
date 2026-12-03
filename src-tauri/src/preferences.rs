//! PC-owned desktop preferences; no credentials or file buffers are persisted.
use crate::{DesktopState, Result};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tauri::Manager;
pub struct Preferences {
    path: PathBuf,
}
impl Preferences {
    pub fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("desktop-settings.json"),
        }
    }
    pub fn read(&self) -> Result<Value> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                if bytes.len() > 1024 * 1024 {
                    return Err("設定檔過大".into());
                }
                serde_json::from_slice(&bytes).map_err(|_| "桌面設定檔格式無效".into())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(json!({"version":1,"windows":{},"associations":{}}))
            }
            Err(e) => Err(e.to_string()),
        }
    }
    fn save(&self, value: Value) -> Result<()> {
        if value["version"] != 1
            || !value["windows"].is_object()
            || !value["associations"].is_object()
        {
            return Err("INVALID_REQUEST: 桌面設定格式無效".into());
        }
        if value.as_object().unwrap().keys().any(|key| {
            !matches!(
                key.as_str(),
                "version" | "windows" | "associations" | "serialConsoleLog" | "historyRecording"
            )
        }) {
            return Err("INVALID_REQUEST: 未知桌面設定".into());
        }
        if value
            .get("serialConsoleLog")
            .is_some_and(|v| !v.is_boolean())
        {
            return Err("INVALID_REQUEST: 主控台紀錄設定無效".into());
        }
        if value
            .get("historyRecording")
            .is_some_and(|v| !v.is_boolean())
        {
            return Err("INVALID_REQUEST: Invalid history recording preference".into());
        }
        let windows = value["windows"].as_object().unwrap();
        if windows.len() > 512 {
            return Err("視窗設定數量過多".into());
        }
        for (id, rect) in windows {
            if id.len() > 180 {
                return Err("視窗 ID 過長".into());
            }
            for key in ["x", "y", "width", "height"] {
                if !rect[key]
                    .as_f64()
                    .is_some_and(|n| n.is_finite() && (0.0..=20000.0).contains(&n))
                {
                    return Err("視窗位置無效".into());
                }
            }
        }
        for (ext, app) in value["associations"].as_object().unwrap() {
            if ext.len() > 32
                || !matches!(
                    app.as_str(),
                    Some("editor" | "external" | "download" | "launcher" | "terminal")
                )
            {
                return Err("開啟方式無效".into());
            }
        }
        let bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        if bytes.len() > 1024 * 1024 {
            return Err("設定檔過大".into());
        }
        let parent = self.path.parent().ok_or("設定路徑無效")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let tmp = parent.join(".desktop-settings.tmp");
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        let mut file = opts.open(&tmp).map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(tmp, &self.path).map_err(|e| e.to_string())?;
        Ok(())
    }
}
pub fn dispatch(app: &tauri::AppHandle, command: &str, payload: Value) -> Result<Value> {
    let state = app.state::<DesktopState>();
    let store = state.preferences.lock().map_err(|_| "桌面設定鎖錯誤")?;
    match command {
        "preferences-load" => store.read(),
        "preferences-save" => {
            let enabled = payload["serialConsoleLog"].as_bool().unwrap_or(true);
            let history = payload["historyRecording"].as_bool().unwrap_or(true);
            store.save(payload)?;
            state
                .console_log
                .enabled
                .store(enabled, std::sync::atomic::Ordering::Relaxed);
            // Attach or detach recording on connected sessions only on a change.
            if state
                .history
                .enabled
                .swap(history, std::sync::atomic::Ordering::Relaxed)
                != history
            {
                crate::history::apply_preference(app);
            }
            Ok(Value::Null)
        }
        _ => Err("UNSUPPORTED_OPERATION: 未知設定操作".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Value {
        json!({"version":1,"windows":{},"associations":{}})
    }

    #[test]
    fn history_recording_is_a_validated_boolean_preference() {
        let dir = std::env::temp_dir().join(format!(
            "sp-prefs-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        let prefs = Preferences::new(&dir);
        let mut value = base();
        value["historyRecording"] = json!(false);
        prefs.save(value).unwrap();
        assert_eq!(prefs.read().unwrap()["historyRecording"], json!(false));
        for bad in [json!("no"), json!(0), json!(null)] {
            let mut value = base();
            value["historyRecording"] = bad;
            assert!(
                prefs
                    .save(value)
                    .unwrap_err()
                    .starts_with("INVALID_REQUEST")
            );
        }
        let mut value = base();
        value["somethingElse"] = json!(true);
        assert!(prefs.save(value).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

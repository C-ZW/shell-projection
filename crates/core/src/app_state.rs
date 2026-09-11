//! Per-user runtime preferences. Deliberately excludes command output and credentials.
use crate::{
    Result,
    custom_apps::{InputKind, SavedApp},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    #[serde(default)]
    pub bindings: BTreeMap<String, String>,
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
    #[serde(default)]
    pub auto_refresh: bool,
    pub refresh_seconds: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    definition_revision: u64,
    kinds: BTreeMap<String, InputKind>,
    preferences: Preferences,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    apps: BTreeMap<String, Entry>,
}
pub struct AppStateStore {
    path: PathBuf,
}
pub fn stable_target(value: &str) -> bool {
    value == "local"
        || value
            .strip_prefix("profile-")
            .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}
pub fn require_profile(destination: &str, active: &str) -> Result<()> {
    if !destination.starts_with("profile-") || destination != active {
        return Err("所選裝置尚未連線，或目前連線是另一台裝置；請先連接原裝置".into());
    }
    Ok(())
}
impl AppStateStore {
    pub fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("app-state.json"),
        }
    }
    fn read(&self) -> Result<File> {
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(File {
                    version: 1,
                    apps: BTreeMap::new(),
                });
            }
            Err(e) => return Err(e.to_string()),
        };
        let mut bytes = Vec::new();
        file.take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err("App 使用設定過大".into());
        }
        let file: File =
            serde_json::from_slice(&bytes).map_err(|_| "App 使用設定格式錯誤，原檔案已保留")?;
        if file.version != 1 {
            return Err("不支援的 App 使用設定版本".into());
        }
        Ok(file)
    }
    pub fn load(&self, app: &SavedApp) -> Result<(Preferences, bool)> {
        let mut file = self.read()?;
        let Some(entry) = file.apps.get_mut(&app.id) else {
            return Ok((
                Preferences {
                    refresh_seconds: app.definition.refresh_seconds.max(5),
                    ..Default::default()
                },
                false,
            ));
        };
        let changed = entry.definition_revision != app.revision;
        let before = serde_json::to_vec(&entry.preferences).map_err(|e| e.to_string())?;
        entry.preferences.parameters.retain(|id, value| {
            app.definition.inputs.iter().any(|field| {
                &field.id == id && field.persistable() && entry.kinds.get(id) == Some(&field.kind)
            }) && value.len() <= 8192
                && !value.contains('\0')
        });
        entry.preferences.bindings.retain(|alias, value| {
            app.definition.targets.contains_key(alias) && stable_target(value)
        });
        if !(5..=3600).contains(&entry.preferences.refresh_seconds) {
            entry.preferences.refresh_seconds = app.definition.refresh_seconds.max(5);
        }
        let mut preferences = entry.preferences.clone();
        if changed {
            preferences.auto_refresh = false;
        }
        // Purge values that became sensitive when a definition changed.
        if before != serde_json::to_vec(&entry.preferences).map_err(|e| e.to_string())? {
            self.write(&file)?;
        }
        Ok((preferences, changed))
    }
    pub fn save(&self, app: &SavedApp, mut preferences: Preferences) -> Result<()> {
        if !(5..=3600).contains(&preferences.refresh_seconds) {
            return Err("更新間隔需為 5–3600 秒".into());
        }
        if preferences
            .bindings
            .iter()
            .any(|(key, value)| !app.definition.targets.contains_key(key) || !stable_target(value))
        {
            return Err("裝置綁定需使用固定連線 ID".into());
        }
        if preferences.parameters.iter().any(|(key, value)| {
            !app.definition.inputs.iter().any(|field| &field.id == key)
                || value.len() > 8192
                || value.contains('\0')
        }) {
            return Err("使用設定包含無效的表單值".into());
        }
        preferences.parameters.retain(|id, _| {
            app.definition
                .inputs
                .iter()
                .any(|field| &field.id == id && field.persistable())
        });
        let kinds = app
            .definition
            .inputs
            .iter()
            .filter(|field| field.persistable())
            .map(|field| (field.id.clone(), field.kind.clone()))
            .collect();
        let mut file = self.read()?;
        if !file.apps.contains_key(&app.id) && file.apps.len() >= 64 {
            return Err("App 使用設定數量已達上限".into());
        }
        file.apps.insert(
            app.id.clone(),
            Entry {
                definition_revision: app.revision,
                kinds,
                preferences,
            },
        );
        self.write(&file)
    }
    pub fn remove(&self, id: &str) -> Result<()> {
        let mut file = self.read()?;
        if file.apps.remove(id).is_some() {
            self.write(&file)?;
        }
        Ok(())
    }
    fn write(&self, file: &File) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(file).map_err(|e| e.to_string())?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err("App 使用設定過大".into());
        }
        let parent = self.path.parent().ok_or("設定目錄無效")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let temp = parent.join(format!(".app-state-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut output = options.open(&temp).map_err(|e| e.to_string())?;
            output.write_all(&bytes).map_err(|e| e.to_string())?;
            output.sync_all().map_err(|e| e.to_string())?;
            fs::rename(&temp, &self.path).map_err(|e| e.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

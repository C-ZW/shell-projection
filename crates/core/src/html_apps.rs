//! Personal HTML apps shared by the desktop and stdio MCP processes.
use crate::{Result, store::profile_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, ffi::OsString, fs, io::Write, path::PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub name: String,
    pub html: String,
    #[serde(default)]
    pub css: String,
    #[serde(default)]
    pub javascript: String,
    #[serde(default)]
    pub targets: BTreeMap<String, String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub id: String,
    pub revision: u64,
    pub definition: Definition,
    pub bindings: BTreeMap<String, Value>,
}
impl Definition {
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty()
            || self.name.len() > 240
            || self.targets.len() > 16
            || self.html.len() + self.css.len() + self.javascript.len() > 512 * 1024
        {
            return Err(
                "INVALID_REQUEST: Invalid HTML App name, target count or source size".into(),
            );
        }
        for (alias, label) in &self.targets {
            if alias.is_empty()
                || alias.len() > 48
                || !alias
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
                || label.len() > 240
            {
                return Err("INVALID_REQUEST: Invalid target alias or label".into());
            }
        }
        Ok(())
    }
}
pub fn profile(input: &Value) -> Result<Value> {
    let keys: &[&str] = match input["type"].as_str() {
        Some("local") => &["type"],
        Some("ssh") => &["type", "host", "port", "username", "auth", "keyPath"],
        Some("serial") => &["type", "path", "baudRate"],
        _ => return Err("INVALID_REQUEST: Unknown binding type".into()),
    };
    let mut result = json!({});
    for key in keys {
        if let Some(value) = input.get(key) {
            result[key] = value.clone();
        }
    }
    result["id"] = json!(profile_id(&result)?);
    result["label"] = json!(match result["type"].as_str() {
        Some("local") => "本機".to_owned(),
        Some("ssh") => format!(
            "{}@{}",
            result["username"].as_str().unwrap_or(""),
            result["host"].as_str().unwrap_or("")
        ),
        _ => result["path"].as_str().unwrap_or("").to_owned(),
    });
    Ok(result)
}
/// `identifier` in `src-tauri/tauri.conf.json`: the folder the desktop app,
/// the web server and the MCP server share.
pub const APP_IDENTIFIER: &str = "dev.shell-projection.desktop";
/// The application data directory for `APP_IDENTIFIER`, as Tauri's
/// `app_data_dir()` resolves it: `$HOME/Library/Application Support` on macOS;
/// elsewhere `$XDG_DATA_HOME` when it is an absolute path, else
/// `$HOME/.local/share`. Empty values count as unset. `None` when no base can
/// be found, or when the one that would be used (`HOME`) is not absolute: a
/// relative base would name a different folder, and lock file, per launch
/// directory.
pub fn platform_directory(
    macos: bool,
    xdg_data_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    if !macos
        && let Some(data) = xdg_data_home
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    {
        return Some(data.join(APP_IDENTIFIER));
    }
    let home = PathBuf::from(home.filter(|v| !v.is_empty())?);
    if !home.is_absolute() {
        return None;
    }
    Some(if macos {
        home.join("Library/Application Support")
            .join(APP_IDENTIFIER)
    } else {
        home.join(".local/share").join(APP_IDENTIFIER)
    })
}
/// The data directory of this platform (no `SHELL_PROJECTION_APP_DIR`). The
/// desktop app, the web server and the MCP server all use it.
pub fn data_directory() -> Result<PathBuf> {
    platform_directory(
        cfg!(target_os = "macos"),
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
    )
    .ok_or_else(|| "HOME is not set or not an absolute path; cannot find the profile folder".into())
}
/// `SHELL_PROJECTION_APP_DIR` (history and HTML-app store), else the data directory.
pub fn default_directory() -> Result<PathBuf> {
    match std::env::var_os("SHELL_PROJECTION_APP_DIR") {
        Some(path) => Ok(PathBuf::from(path)),
        None => data_directory(),
    }
}
pub struct Store(pub PathBuf);
impl Store {
    fn file(&self) -> PathBuf {
        self.0.join("html-apps.json")
    }
    pub fn list(&self) -> Result<Vec<App>> {
        match fs::read(self.file()) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| "INVALID_REQUEST: Corrupt HTML App catalog".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(e.to_string()),
        }
    }
    pub fn get(&self, id: &str, revision: Option<u64>) -> Result<App> {
        let app = self
            .list()?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or("INVALID_REQUEST: HTML App not found")?;
        if revision.is_some_and(|r| r != app.revision) {
            return Err("CONFLICT: HTML App changed; reload it".into());
        }
        Ok(app)
    }
    pub fn dispatch(&self, command: &str, input: Value) -> Result<Value> {
        if command == "app_schema" {
            return Ok(schema());
        }
        if command == "app_list" {
            return Ok(json!(self.list()?.iter().map(|a| json!({"id":a.id,"revision":a.revision,"name":a.definition.name,"targets":a.definition.targets})).collect::<Vec<_>>()));
        }
        if command == "app_get" {
            return Ok(json!(self.get(input["id"].as_str().unwrap_or(""), None)?));
        }
        if command == "app_validate" {
            let definition: Definition = serde_json::from_value(input["definition"].clone())
                .map_err(|e| format!("INVALID_REQUEST: {e}"))?;
            definition.validate()?;
            return Ok(json!(definition));
        }
        fs::create_dir_all(&self.0).map_err(|e| e.to_string())?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.0.join("html-apps.lock"))
            .map_err(|e| e.to_string())?;
        lock.lock().map_err(|e| e.to_string())?;
        let mut apps = self.list()?;
        let value = if command == "app_install" || command == "app_update" {
            let definition: Definition = serde_json::from_value(input["definition"].clone())
                .map_err(|e| format!("INVALID_REQUEST: {e}"))?;
            definition.validate()?;
            let bindings: BTreeMap<String, Value> =
                serde_json::from_value(input.get("bindings").cloned().unwrap_or(json!({})))
                    .map_err(|e| format!("INVALID_REQUEST: {e}"))?;
            let mut clean = BTreeMap::new();
            for (alias, binding) in bindings {
                if !definition.targets.contains_key(&alias) {
                    return Err("INVALID_REQUEST: Unknown target alias".into());
                }
                clean.insert(alias, profile(&binding)?);
            }
            let app = if command == "app_update" {
                let old = apps
                    .iter_mut()
                    .find(|a| Some(a.id.as_str()) == input["id"].as_str())
                    .ok_or("INVALID_REQUEST: HTML App not found")?;
                if Some(old.revision) != input["revision"].as_u64() {
                    return Err("CONFLICT: HTML App changed; reload it".into());
                }
                *old = App {
                    id: old.id.clone(),
                    revision: old.revision.checked_add(1).ok_or("Revision overflow")?,
                    definition,
                    bindings: clean,
                };
                old.clone()
            } else {
                if apps.len() >= 64 {
                    return Err("LIMIT_EXCEEDED: At most 64 HTML Apps".into());
                }
                let app = App {
                    id: uuid::Uuid::new_v4().to_string(),
                    revision: 1,
                    definition,
                    bindings: clean,
                };
                apps.push(app.clone());
                app
            };
            json!(app)
        } else if command == "app_remove" {
            let index = apps
                .iter()
                .position(|a| {
                    Some(a.id.as_str()) == input["id"].as_str()
                        && Some(a.revision) == input["revision"].as_u64()
                })
                .ok_or("CONFLICT: HTML App changed or missing")?;
            apps.remove(index);
            Value::Null
        } else {
            return Err("INVALID_REQUEST: Unknown App operation".into());
        };
        let temp = self
            .0
            .join(format!(".html-apps-{}.tmp", uuid::Uuid::new_v4()));
        let write = (|| {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temp).map_err(|e| e.to_string())?;
            file.write_all(&serde_json::to_vec(&apps).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            fs::rename(&temp, self.file()).map_err(|e| e.to_string())
        })();
        if write.is_err() {
            let _ = fs::remove_file(temp);
        }
        write?;
        Ok(value)
    }
}
pub fn schema() -> Value {
    json!({"definition":{"type":"object","additionalProperties":false,"required":["name","html"],"properties":{"name":{"type":"string"},"html":{"type":"string","description":"Body HTML markup. Put JavaScript in javascript, CSS in css; no relative asset URLs."},"css":{"type":"string"},"javascript":{"type":"string"},"targets":{"type":"object","additionalProperties":{"type":"string"}}}},
    "bindings":"Map each declared alias to an explicit local/ssh/serial connection profile. Passwords/passphrases are removed. No default machine. MCP and desktop connections are independent; connect from the App toolbar after opening.",
    "runtime":"window.shellProjection: await session(alias) -> {id,generation}; await operations(session); await read(session, operation, input); await write(session, operation, input). Reuse the SAME session across a read/versioned write; after STALE_SESSION acquire fresh state, never replay writes. onDevicesChanged(callback) subscribes to connection changes. No automatic connections. App JS runs after HTML is parsed. Use DOM textContent for device output. Catch errors and show offline state. No Tauri/parent DOM access. Close unloads the app; opening reruns javascript. Network is disabled; embed assets as data URLs.",
    "example":{"name":"Device info","targets":{"device":"Device"},"html":"<button id='refresh'>Refresh</button><pre id='result'>Connect a device above</pre>","javascript":"async function refresh(){try{const s=await shellProjection.session('device');const data=await shellProjection.read(s,'system.info',null);document.getElementById('result').textContent=JSON.stringify(data,null,2)}catch(e){document.getElementById('result').textContent=e.message}}document.getElementById('refresh').onclick=refresh;shellProjection.onDevicesChanged(refresh);refresh();"}})
}

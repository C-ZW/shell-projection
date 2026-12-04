use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};
const HOST_KEY_CHANGED: &str = "主機金鑰已變更，已拒絕連線。請先向裝置管理者核對身分。";
#[derive(Default, Serialize, Deserialize)]
pub struct SavedConnections {
    pub profiles: Vec<Value>,
    pub hosts: HashMap<String, String>,
}
pub struct ConnectionStore {
    path: PathBuf,
}
impl ConnectionStore {
    pub fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("connections.json"),
        }
    }
    pub fn read(&self) -> Result<SavedConnections> {
        let mut saved: SavedConnections = match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "連線設定檔格式無效")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SavedConnections::default());
            }
            Err(e) => return Err(e.to_string()),
        };
        let mut changed = false;
        for profile in &mut saved.profiles {
            let id = profile_id(profile)?;
            if profile["id"] != id {
                profile["id"] = json!(id);
                changed = true;
            }
        }
        if changed {
            self.write(&saved)?;
        }
        Ok(saved)
    }

    pub fn write(&self, value: &SavedConnections) -> Result<()> {
        let parent = self.path.parent().ok_or("設定目錄無效")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let temp = parent.join(format!(
            ".connections-{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| {
            use std::io::Write;
            let mut file = options.open(&temp).map_err(|e| e.to_string())?;
            file.write_all(&serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            fs::rename(&temp, &self.path).map_err(|e| e.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
    pub fn save_profile(&self, input: &Value) -> Result<Value> {
        // Only explicitly selected non-secret fields can reach disk.
        let mut profile = serde_json::Map::new();
        for name in [
            "type", "label", "host", "port", "username", "auth", "keyPath", "path", "baudRate",
        ] {
            if let Some(value) = input.get(name) {
                profile.insert(name.into(), value.clone());
            }
        }
        let mut profile = Value::Object(profile);
        profile["id"] = json!(profile_id(&profile)?);
        let mut saved = self.read()?;
        saved.profiles.retain(|p| p["id"] != profile["id"]);
        saved.profiles.insert(0, profile.clone());
        if saved.profiles.len() > 128 {
            return Err("最多可保存 128 個連線".into());
        }
        self.write(&saved)?;
        Ok(profile)
    }
    pub fn known_host(&self, host: &str, fingerprint: &str) -> Result<bool> {
        match saved_pin(&self.read()?.hosts, host.trim())? {
            Some(known) if known == fingerprint => Ok(true),
            Some(_) => Err(HOST_KEY_CHANGED.into()),
            None => Ok(false),
        }
    }
    pub fn trust_host(&self, host: &str, fingerprint: &str) -> Result<()> {
        let mut saved = self.read()?;
        let host = pin_key(host);
        if let Some(known) = saved_pin(&saved.hosts, &host)?
            && known != fingerprint
        {
            return Err("主機金鑰已變更".into());
        }
        saved
            .hosts
            .retain(|key, _| !key.trim().eq_ignore_ascii_case(&host));
        saved.hosts.insert(host, fingerprint.into());
        self.write(&saved)
    }
}

/// Older releases kept the host's original spelling. Keep honoring those
/// pins even before that host's entry is next written. If the old spellings
/// disagree, never pick one based on the order in the hash map.
fn saved_pin<'a>(hosts: &'a HashMap<String, String>, host: &str) -> Result<Option<&'a str>> {
    let mut pins = hosts
        .iter()
        .filter(|(key, _)| key.trim().eq_ignore_ascii_case(host))
        .map(|(_, pin)| pin.as_str());
    let first = pins.next();
    if let Some(pin) = first
        && pins.any(|other| other != pin)
    {
        return Err(HOST_KEY_CHANGED.into());
    }
    Ok(first)
}

/// The key of a host-key pin. The host is compared as `profile_id` compares it
/// (trimmed, ASCII case-insensitive), so every spelling of one saved profile
/// shares one pin; a changed key can never look like a first connection.
fn pin_key(host: &str) -> String {
    host.trim().to_ascii_lowercase()
}

/// Stable endpoint identity, independent of labels, authentication method and secrets.
pub fn profile_id(profile: &Value) -> Result<String> {
    let number = |name: &str, default: u64| -> Result<u64> {
        match profile.get(name) {
            None => Ok(default),
            Some(value) => value
                .as_u64()
                .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
                .ok_or_else(|| format!("{name} 無效")),
        }
    };
    let identity = match profile["type"].as_str() {
        Some("local") => json!(["local"]),
        Some("ssh") => json!([
            "ssh",
            profile["host"]
                .as_str()
                .ok_or("缺少主機")?
                .trim()
                .to_ascii_lowercase(),
            number("port", 22)?,
            profile["username"].as_str().unwrap_or("").trim()
        ]),
        Some("serial") => json!([
            "serial",
            profile["path"].as_str().ok_or("缺少 Serial 路徑")?,
            number("baudRate", 115200)?
        ]),
        _ => return Err("連線類型無效".into()),
    };
    Ok(format!(
        "profile-{:x}",
        Sha256::digest(serde_json::to_vec(&identity).map_err(|e| e.to_string())?)
    ))
}

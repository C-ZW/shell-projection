//! PC-owned web application metadata, independent of any target connection.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use url::Url;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebApp {
    pub id: String,
    pub name: String,
    pub url: String,
}
pub fn web_url(input: &str) -> Result<Url> {
    let text = input.trim();
    if text.is_empty()
        || text.len() > 4096
        || text.chars().any(char::is_control)
        || text.contains('\\')
    {
        return Err("請輸入有效的 HTTP 或 HTTPS 網址".into());
    }
    let normalized = if text.contains("://") {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let url = Url::parse(&normalized).map_err(|_| "網址格式無效")?;
    if !allowed_navigation(&url) {
        return Err("僅支援 HTTP／HTTPS，網址不可包含帳號或密碼".into());
    }
    Ok(url)
}
/// The hosts of the app's own origins (Tauri's asset and IPC origins on
/// Windows/Linux, the `htmlapp:` scheme's): a web app never opens them.
const OWN_HOSTS: [&str; 3] = ["tauri.localhost", "ipc.localhost", "htmlapp.localhost"];
pub fn allowed_navigation(url: &Url) -> bool {
    // A trailing dot names the same host.
    let host = url.host_str().map(|host| host.trim_end_matches('.'));
    matches!(url.scheme(), "http" | "https")
        && host.is_some_and(|host| !host.is_empty() && !OWN_HOSTS.contains(&host))
        && url.username().is_empty()
        && url.password().is_none()
}
pub struct WebAppStore {
    path: PathBuf,
}
impl WebAppStore {
    pub fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("web-apps.json"),
        }
    }
    pub fn read(&self) -> Result<Vec<WebApp>> {
        let apps: Vec<WebApp> = match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "網頁應用設定檔格式無效")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.to_string()),
        };
        let mut ids = std::collections::HashSet::new();
        for app in &apps {
            if uuid::Uuid::parse_str(&app.id).is_err()
                || !ids.insert(&app.id)
                || app.name.trim().is_empty()
                || app.name.chars().count() > 80
                || app.name.chars().any(char::is_control)
                || web_url(&app.url)?.as_str() != app.url
            {
                return Err("網頁應用設定檔格式無效".into());
            }
        }
        Ok(apps)
    }
    pub fn save(&self, id: Option<&str>, name: &str, address: &str) -> Result<WebApp> {
        let url = web_url(address)?;
        let name = if name.trim().is_empty() {
            url.host_str().unwrap()
        } else {
            name.trim()
        };
        if name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err("名稱最多 80 字，不可包含控制字元".into());
        }
        let mut apps = self.read()?;
        let index = match id {
            Some(id) => Some(
                apps.iter()
                    .position(|app| app.id == id)
                    .ok_or("找不到網頁應用")?,
            ),
            None => None,
        };
        if apps
            .iter()
            .any(|app| app.url == url.as_str() && Some(app.id.as_str()) != id)
        {
            return Err("這個網址已經加入網頁應用".into());
        }
        if index.is_none() && apps.len() >= 64 {
            return Err("最多可加入 64 個網頁應用".into());
        }
        let app = WebApp {
            id: id
                .map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            name: name.to_owned(),
            url: url.into(),
        };
        if let Some(index) = index {
            apps[index] = app.clone();
        } else {
            apps.push(app.clone());
        }
        self.write(&apps)?;
        Ok(app)
    }
    pub fn remove(&self, id: &str) -> Result<()> {
        let mut apps = self.read()?;
        let index = apps
            .iter()
            .position(|app| app.id == id)
            .ok_or("找不到網頁應用")?;
        apps.remove(index);
        self.write(&apps)
    }
    fn write(&self, apps: &[WebApp]) -> Result<()> {
        let parent = self.path.parent().ok_or("設定目錄無效")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let temp = parent.join(format!(".web-apps-{}.tmp", uuid::Uuid::new_v4()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| {
            let mut file = options.open(&temp).map_err(|e| e.to_string())?;
            file.write_all(&serde_json::to_vec_pretty(apps).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            fs::rename(&temp, &self.path).map_err(|e| e.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

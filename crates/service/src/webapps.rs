use crate::{Event, Result, Service, input_text};
use serde_json::{Value, json};
use shell_projection_core::webapps::{WebApp, web_url};
/// The URL type of [`WebAppWindows`], for front ends that do not depend on `url`.
pub use url::Url;

/// The front end's windows for web apps (the desktop opens native windows).
/// Each call names the app by its registry ID.
pub trait WebAppWindows {
    fn is_open(&self, id: &str) -> bool;
    /// Bring the open window of `id` to the front; nothing if it is gone.
    fn focus(&self, id: &str) -> Result<()>;
    /// Open a new window for `entry` at `url`.
    fn open(&self, entry: &WebApp, url: Url) -> Result<()>;
    /// Close the window of `id`; nothing if it is gone.
    fn close(&self, id: &str) -> Result<()>;
    /// Navigate the window of `id` to `url`; nothing if it is gone.
    fn home(&self, id: &str, url: Url) -> Result<()>;
}

pub fn dispatch(
    service: &Service,
    windows: &dyn WebAppWindows,
    command: &str,
    payload: Value,
) -> Result<Value> {
    let state = service;
    // Serialize registry changes and window creation to prevent duplicate windows.
    let store = state.webapps.lock().map_err(|_| "網頁應用設定鎖錯誤")?;
    if command == "webapps-list" {
        return Ok(json!(store.read()?.iter().map(|entry| json!({"id":entry.id,"name":entry.name,"url":entry.url,"running":windows.is_open(&entry.id)})).collect::<Vec<_>>()));
    }
    if command == "webapps-save" {
        let id = payload.get("id").and_then(Value::as_str);
        if let Some(id) = id
            && windows.is_open(id)
        {
            return Err("請先關閉應用程式視窗再編輯".into());
        }
        let saved = store.save(
            id,
            input_text(&payload, "name", 320)?,
            input_text(&payload, "url", 4096)?,
        )?;
        state.emit(Event::WebappsChanged);
        return Ok(json!(saved));
    }
    let id = input_text(&payload, "id", 36)?;
    let entry = store
        .read()?
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or("找不到網頁應用")?;
    let open = windows.is_open(&entry.id);
    match command {
        "webapps-remove" => {
            if open {
                return Err("請先關閉應用程式視窗再移除".into());
            }
            store.remove(id)?;
        }
        "webapps-close" => {
            if open {
                windows.close(&entry.id)?;
            }
        }
        "webapps-home" => {
            if open {
                windows.home(&entry.id, web_url(&entry.url)?)?;
            }
        }
        "webapps-open" => {
            if open {
                windows.focus(&entry.id)?;
            } else {
                windows.open(&entry, web_url(&entry.url)?)?;
            }
        }
        _ => return Err("不支援的網頁應用操作".into()),
    }
    state.emit(Event::WebappsChanged);
    Ok(Value::Null)
}

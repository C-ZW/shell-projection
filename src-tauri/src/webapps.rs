use crate::{DesktopState, Result, input_text};
use serde_json::{Value, json};
use shell_projection_core::webapps::{allowed_navigation, web_url};
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

pub fn dispatch(app: &tauri::AppHandle, command: &str, payload: Value) -> Result<Value> {
    let state = app.state::<DesktopState>();
    // Serialize registry changes and window creation to prevent duplicate windows.
    let store = state.webapps.lock().map_err(|_| "網頁應用設定鎖錯誤")?;
    if command == "webapps-list" {
        return Ok(json!(store.read()?.iter().map(|entry| json!({"id":entry.id,"name":entry.name,"url":entry.url,"running":app.get_webview_window(&format!("webapp-{}",entry.id)).is_some()})).collect::<Vec<_>>()));
    }
    if command == "webapps-save" {
        let id = payload.get("id").and_then(Value::as_str);
        if let Some(id) = id
            && app.get_webview_window(&format!("webapp-{id}")).is_some()
        {
            return Err("請先關閉應用程式視窗再編輯".into());
        }
        let saved = store.save(
            id,
            input_text(&payload, "name", 320)?,
            input_text(&payload, "url", 4096)?,
        )?;
        let _ = app.emit_to("main", "webapps-changed", ());
        return Ok(json!(saved));
    }
    let id = input_text(&payload, "id", 36)?;
    let entry = store
        .read()?
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or("找不到網頁應用")?;
    let label = format!("webapp-{}", entry.id);
    let window = app.get_webview_window(&label);
    match command {
        "webapps-remove" => {
            if window.is_some() {
                return Err("請先關閉應用程式視窗再移除".into());
            }
            store.remove(id)?;
        }
        "webapps-close" => {
            if let Some(window) = window {
                window.close().map_err(|e| e.to_string())?;
            }
        }
        "webapps-home" => {
            if let Some(window) = window {
                window
                    .navigate(web_url(&entry.url)?)
                    .map_err(|e| e.to_string())?;
            }
        }
        "webapps-open" => {
            if let Some(window) = window {
                window.unminimize().map_err(|e| e.to_string())?;
                window.show().map_err(|e| e.to_string())?;
                window.set_focus().map_err(|e| e.to_string())?;
            } else {
                let handle = app.clone();
                let link_label = label.clone();
                let name = entry.name.clone();
                WebviewWindowBuilder::new(app, &label, WebviewUrl::External(web_url(&entry.url)?))
                    .title(&entry.name)
                    .inner_size(1120.0, 800.0)
                    .min_inner_size(480.0, 360.0)
                    .on_navigation(allowed_navigation)
                    // Open new-tab links in this app; no uncontrolled popup webviews.
                    .on_new_window(move |url, _| {
                        if allowed_navigation(&url)
                            && let Some(window) = handle.get_webview_window(&link_label)
                        {
                            let _ = window.navigate(url);
                        }
                        tauri::webview::NewWindowResponse::Deny
                    })
                    .on_page_load(move |window, payload| {
                        let host = payload.url().host_str().unwrap_or("");
                        let _ = window.set_title(&format!("{name} — {host}"));
                    })
                    .build()
                    .map_err(|e| e.to_string())?;
            }
        }
        _ => return Err("不支援的網頁應用操作".into()),
    }
    let _ = app.emit_to("main", "webapps-changed", ());
    Ok(Value::Null)
}

//! In-memory native UI locale. The renderer's localStorage is the only preference store.
use crate::{DesktopState, Result};
use serde::Deserialize;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{
    Manager, Runtime,
    menu::{Menu, MenuItem, PredefinedMenuItem as NativeItem, Submenu},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
pub enum Language {
    #[default]
    #[serde(rename = "zh-TW")]
    TraditionalChinese,
    #[serde(rename = "en")]
    English,
}
impl Language {
    pub fn choose<T>(self, zh: T, en: T) -> T {
        match self {
            Self::TraditionalChinese => zh,
            Self::English => en,
        }
    }
}
#[derive(Default)]
pub struct Locale(AtomicBool);
impl Locale {
    fn language(&self) -> Language {
        if self.0.load(Ordering::Acquire) {
            Language::English
        } else {
            Language::TraditionalChinese
        }
    }
    fn set(&self, language: Language) {
        self.0
            .store(language == Language::English, Ordering::Release);
    }
}
pub fn language(app: &tauri::AppHandle) -> Language {
    app.state::<DesktopState>().locale.language()
}
pub fn tr<'a>(app: &tauri::AppHandle, zh: &'a str, en: &'a str) -> &'a str {
    language(app).choose(zh, en)
}
fn parse(value: Value) -> Result<Language> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        language: Language,
    }
    serde_json::from_value::<Request>(value)
        .map(|request| request.language)
        .map_err(|_| "INVALID_REQUEST: language must be en or zh-TW".into())
}
pub fn set(app: &tauri::AppHandle, payload: Value) -> Result<Value> {
    let language = parse(payload)?;
    let handle = app.clone();
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    // Apply both menu and locale on the UI thread so concurrent requests cannot
    // leave dialogs using a different language from the final native menu.
    app.run_on_main_thread(move || {
        let result = menu(&handle, language).and_then(|menu| handle.set_menu(menu));
        if result.is_ok() {
            handle.state::<DesktopState>().locale.set(language);
        }
        let _ = send.send(result.map(|_| Value::Null).map_err(|e| e.to_string()));
    })
    .map_err(|e| e.to_string())?;
    receive.recv().map_err(|e| e.to_string())?
}
pub fn menu<R: Runtime, M: Manager<R>>(app: &M, language: Language) -> tauri::Result<Menu<R>> {
    // Keep Cmd+W / Cmd+M available for projected desktop windows.
    Menu::with_items(
        app,
        &[
            &Submenu::with_items(
                app,
                "Shell Projection",
                true,
                &[
                    &NativeItem::about(
                        app,
                        Some(language.choose("關於 Shell Projection", "About Shell Projection")),
                        None,
                    )?,
                    &NativeItem::separator(app)?,
                    &NativeItem::quit(
                        app,
                        Some(language.choose("結束 Shell Projection", "Quit Shell Projection")),
                    )?,
                ],
            )?,
            &Submenu::with_items(
                app,
                language.choose("編輯", "Edit"),
                true,
                &[
                    &NativeItem::undo(app, Some(language.choose("復原", "Undo")))?,
                    &NativeItem::redo(app, Some(language.choose("重做", "Redo")))?,
                    &NativeItem::separator(app)?,
                    &NativeItem::cut(app, Some(language.choose("剪下", "Cut")))?,
                    &NativeItem::copy(app, Some(language.choose("複製", "Copy")))?,
                    &NativeItem::paste(app, Some(language.choose("貼上", "Paste")))?,
                    &NativeItem::select_all(app, Some(language.choose("全選", "Select All")))?,
                ],
            )?,
            &Submenu::with_items(
                app,
                language.choose("網頁", "Web"),
                true,
                &[
                    &MenuItem::with_id(
                        app,
                        "web-back",
                        language.choose("上一頁", "Back"),
                        true,
                        Some("Alt+Left"),
                    )?,
                    &MenuItem::with_id(
                        app,
                        "web-forward",
                        language.choose("下一頁", "Forward"),
                        true,
                        Some("Alt+Right"),
                    )?,
                    &MenuItem::with_id(
                        app,
                        "web-reload",
                        language.choose("重新整理", "Reload"),
                        true,
                        Some("CmdOrCtrl+R"),
                    )?,
                    &MenuItem::with_id(
                        app,
                        "web-home",
                        language.choose("應用程式首頁", "App Home"),
                        true,
                        None::<&str>,
                    )?,
                ],
            )?,
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_explicit_supported_language_requests_are_accepted() {
        assert_eq!(parse(json!({"language":"en"})).unwrap(), Language::English);
        assert_eq!(
            parse(json!({"language":"zh-TW"})).unwrap(),
            Language::TraditionalChinese
        );
        for request in [
            json!({}),
            json!({"language":"zh-CN"}),
            json!({"language":"EN"}),
            json!({"language":null}),
            json!({"language":"en","extra":true}),
            json!("en"),
        ] {
            assert!(parse(request).unwrap_err().starts_with("INVALID_REQUEST:"));
        }
        assert_eq!(Locale::default().language(), Language::TraditionalChinese);
    }
}

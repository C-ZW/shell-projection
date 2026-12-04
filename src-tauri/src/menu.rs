//! The native menu, in the UI language.
use crate::Desktop;
use serde_json::Value;
use shell_projection_service::{Result, locale};
use tauri::{
    Manager, Runtime,
    menu::{Menu, MenuItem, PredefinedMenuItem as NativeItem, Submenu},
};

/// `language-set`: rebuild the native menu, then switch the service's language.
pub fn set_language(app: &tauri::AppHandle, payload: Value) -> Result<Value> {
    let language = locale::parse(payload)?;
    let handle = app.clone();
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    // Apply both menu and locale on the UI thread so concurrent requests cannot
    // leave dialogs using a different language from the final native menu.
    app.run_on_main_thread(move || {
        let result = menu(&handle, language).and_then(|menu| handle.set_menu(menu));
        if result.is_ok() {
            handle.state::<Desktop>().service.set_language(language);
        }
        let _ = send.send(result.map(|_| Value::Null).map_err(|e| e.to_string()));
    })
    .map_err(|e| e.to_string())?;
    receive.recv().map_err(|e| e.to_string())?
}
pub fn menu<R: Runtime, M: Manager<R>>(
    app: &M,
    language: locale::Language,
) -> tauri::Result<Menu<R>> {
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

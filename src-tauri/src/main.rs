#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod dialogs;
mod menu;
mod webapp_windows;
use serde_json::{Value, json};
#[cfg(debug_assertions)]
use shell_projection_service::smoke;
use shell_projection_service::{
    Event, Host, Prompt, Result, Service, ServiceConfig, locale,
    locale::Language,
    lock::{FrontEnd, FrontEndLock, LockError},
};
#[cfg(debug_assertions)]
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use webapp_windows::TauriWindows;

/// The desktop front end's state: the shared service plus what only the
/// native shell needs.
struct Desktop {
    service: Arc<Service>,
    confirming: AtomicBool,
    /// This profile's front-end lock, held until the process ends.
    _lock: FrontEndLock,
}
/// `None` while the app is being set up, and for good when another front end
/// holds the profile (the app then only shows why and exits).
fn desktop(app: &tauri::AppHandle) -> Option<tauri::State<'_, Desktop>> {
    app.try_state::<Desktop>()
}
/// Another front end uses this profile: say so in both languages (the UI
/// language is not known yet) and exit without touching the profile.
fn refuse_to_start(app: &tauri::App, error: &LockError) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    let handle = app.handle().clone();
    app.dialog()
        .message(format!(
            "{}\n\n{}",
            error.message(Language::TraditionalChinese),
            error.message(Language::English)
        ))
        .title("Shell Projection")
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::Ok)
        .show(move |_| handle.exit(1));
}

/// Events go to the main window; the SSH host-key question is a native dialog.
struct TauriHost(tauri::AppHandle);
impl Host for TauriHost {
    fn emit(&self, event: Event) -> bool {
        let topic = event.topic();
        self.0.emit_to("main", topic, event.into_payload()).is_ok()
    }
    fn confirm(&self, prompt: Prompt) -> bool {
        self.0
            .dialog()
            .message(prompt.message)
            .title(prompt.title)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                prompt.accept,
                prompt.cancel,
            ))
            .blocking_show()
    }
}

/// The desktop router: native commands here, everything else in the service.
fn dispatch(app: &tauri::AppHandle, command: &str, payload: Value) -> Result<Value> {
    let desktop = desktop(app).ok_or("程式正在結束")?;
    let service = &desktop.service;
    match command {
        "language-set" => menu::set_language(app, payload),
        "finish-exit" => {
            service.finish_exit(&payload)?;
            app.exit(0);
            Ok(Value::Null)
        }
        "choose-key" => dialogs::choose_key(app, service),
        "device-pick-files" => dialogs::pick_files(app, service),
        "device-pick-folder" => dialogs::pick_folder(app, service),
        "custom-import" => dialogs::import_custom_app(app, service),
        "custom-export" => dialogs::export_custom_app(app, service, &payload),
        _ if command.starts_with("webapps-") => {
            service.webapps(&TauriWindows(app), command, payload)
        }
        _ => service.dispatch(command, payload),
    }
}
#[tauri::command]
async fn request(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    command: String,
    payload: Option<Value>,
) -> std::result::Result<Value, shell_projection_core::api::ApiError> {
    if window.label() != "main" {
        return Err("未授權的視窗".into());
    }
    let url = window.url().map_err(|e| e.to_string())?;
    if !((url.scheme() == "tauri" && url.host_str() == Some("localhost"))
        || (matches!(url.scheme(), "http" | "https") && url.host_str() == Some("tauri.localhost")))
    {
        return Err("未授權的來源".into());
    }
    let service = desktop(&app).ok_or("程式正在結束")?.service.clone();
    let admission = service.admit()?;
    // Test runs log each request's name (never its payload) so a hung call is visible.
    #[cfg(debug_assertions)]
    let (label, started) = {
        let inner = payload
            .as_ref()
            .and_then(|p| p.get("operation").and_then(Value::as_str));
        let label = match inner {
            Some(inner) => format!("{command} {}", inner.chars().take(40).collect::<String>()),
            None => command.clone(),
        };
        service.test_log(&format!("> {label}"));
        (label, std::time::Instant::now())
    };
    let worker = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        dispatch(&worker, &command, payload.unwrap_or(Value::Null))
    })
    .await
    .map_err(|e| e.to_string());
    drop(admission);
    #[cfg(debug_assertions)]
    service.test_log(&format!(
        "< {label} {} {}ms",
        if matches!(result, Ok(Ok(_))) {
            "ok"
        } else {
            "error"
        },
        started.elapsed().as_millis()
    ));
    result?.map_err(Into::into)
}
#[cfg(debug_assertions)]
#[tauri::command]
fn smoke_progress(app: tauri::AppHandle, window: tauri::WebviewWindow, line: String) -> Result<()> {
    if window.label() != "main" {
        return Err("未授權的視窗".into());
    }
    if let Some(desktop) = desktop(&app) {
        desktop.service.test_log(&line);
    }
    Ok(())
}
#[cfg(debug_assertions)]
#[tauri::command]
fn smoke_report(app: tauri::AppHandle, window: tauri::WebviewWindow, result: Value) -> Result<()> {
    if window.label() != "main" {
        return Err("未授權的視窗".into());
    }
    let desktop = desktop(&app).ok_or("僅限測試模式")?;
    let service = &desktop.service;
    let root = service.test_root().ok_or("僅限測試模式")?;
    service.test_log(&format!("report ok={}", result["ok"] == true));
    std::fs::write(
        root.join("result.json"),
        serde_json::to_vec_pretty(&result).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if result["ok"] == true && result["verify_exit_flush"] == true {
        service.begin_exit_flush();
        return Ok(());
    }
    service.mark_closing();
    app.exit(if result["ok"] == true { 0 } else { 1 });
    Ok(())
}
fn confirm_exit(app: &tauri::AppHandle, state: &Desktop) {
    if state.confirming.swap(true, Ordering::SeqCst) {
        return;
    }
    let service = &state.service;
    let handle = app.clone();
    app.dialog()
        .message(service.tr("未儲存的文字會遺失。連線將關閉，遠端程序可能繼續執行。", "Unsaved text will be lost. Connections will close; remote processes may continue running."))
        .title(service.tr("結束 Shell Projection？", "Quit Shell Projection?"))
        .buttons(MessageDialogButtons::OkCancelCustom(
            service.tr("結束", "Quit").into(),
            service.tr("取消", "Cancel").into(),
        ))
        .show(move |approved| {
            if let Some(desktop) = desktop(&handle) {
                desktop.confirming.store(false, Ordering::SeqCst);
                if approved {
                    desktop.service.begin_exit_flush();
                }
            }
        });
}
/// Closing the main window or quitting: confirm when something could be lost,
/// then ask the renderer to flush its settings.
fn request_exit(app: &tauri::AppHandle, state: &Desktop) {
    if state.service.needs_exit_confirmation() {
        confirm_exit(app, state);
    } else {
        state.service.begin_exit_flush();
    }
}
#[cfg(debug_assertions)]
fn smoke_store_identifier(root: &std::path::Path) -> Result<[u8; 16]> {
    let root = root
        .canonicalize()
        .map_err(|e| format!("Invalid UI test root: {e}"))?;
    // Stable, non-secret namespace hash. Canonicalization keeps /var and
    // /private/var aliases on the same store across test-process restarts.
    let mut hash = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58du128;
    for byte in root.as_os_str().as_encoded_bytes() {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    Ok(hash.to_be_bytes())
}
#[cfg(debug_assertions)]
fn isolate_smoke_webview(config: &mut tauri::Config, root: &std::path::Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    let supported = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|version| version.trim().split('.').next()?.parse::<u32>().ok())
        .is_some_and(|major| major >= 14);
    #[cfg(not(target_os = "macos"))]
    let supported = false;
    if !supported {
        return Err(
            "isolated UI tests require macOS 14+; refusing to use the normal WebView data store"
                .into(),
        );
    }
    let identifier = smoke_store_identifier(root)?;
    let main = config
        .app
        .windows
        .iter_mut()
        .find(|window| window.label == "main")
        .ok_or("Missing main UI test window")?;
    main.data_store_identifier = Some(identifier);
    // tauri-runtime 2.11.3's WindowConfig conversion drops this identifier.
    // Build the smoke window explicitly below so it cannot use the default store.
    main.create = false;
    Ok(())
}
fn main() {
    let context = tauri::generate_context!();
    #[cfg(debug_assertions)]
    let context = {
        let mut context = context;
        if let Some(root) = std::env::var_os("SHELL_PROJECTION_SMOKE")
            && let Err(error) =
                isolate_smoke_webview(context.config_mut(), std::path::Path::new(&root))
        {
            eprintln!("{error}");
            std::process::exit(1);
        }
        context
    };
    let builder = tauri::Builder::default()
        .register_uri_scheme_protocol("htmlapp", |context, request| {
            let result = match desktop(context.app_handle()) {
                Some(desktop) => desktop.service.html_document(request.uri().path(), request.uri().query().unwrap_or("")),
                None => Err("程式正在結束".into()),
            };
            let status = if result.is_ok() { 200 } else { 404 };
            tauri::http::Response::builder().status(status)
                .header("Content-Type", "text/html; charset=utf-8")
                .header("Cache-Control", "no-store")
                .header("Referrer-Policy", "no-referrer")
                .header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-src 'none'; sandbox allow-scripts")
                .body(result.unwrap_or_else(|_| "HTML App unavailable".into()).into_bytes()).unwrap()
        })
        .plugin(tauri_plugin_dialog::init())
        .menu(|app| menu::menu(app, locale::Language::TraditionalChinese))
        .on_menu_event(|app, event| {
            for (label, window) in app.webview_windows() {
                if !label.starts_with("webapp-") || !window.is_focused().unwrap_or(false) {
                    continue;
                }
                match event.id().as_ref() {
                    "web-back" => {
                        let _ = window.eval("history.back()");
                    }
                    "web-forward" => {
                        let _ = window.eval("history.forward()");
                    }
                    "web-reload" => {
                        let _ = window.eval("location.reload()");
                    }
                    "web-home" => {
                        // Never block the UI thread on the registry lock: a builder may be waiting for it.
                        let handle = app.clone();
                        let id = label.trim_start_matches("webapp-").to_owned();
                        tauri::async_runtime::spawn_blocking(move || {
                            if let Some(desktop) = desktop(&handle) {
                                let _ = desktop.service.webapps(
                                    &TauriWindows(&handle),
                                    "webapps-home",
                                    json!({"id":id}),
                                );
                            }
                        });
                    }
                    _ => {}
                }
                break;
            }
        });
    #[cfg(debug_assertions)]
    let builder = builder.invoke_handler(tauri::generate_handler![
        request,
        smoke_report,
        smoke_progress
    ]);
    #[cfg(not(debug_assertions))]
    let builder = builder.invoke_handler(tauri::generate_handler![request]);
    builder
        .setup(|app| {
            // The one resolver the web server and the MCP server use too (on
            // macOS and Linux it is the path Tauri's `app_data_dir()` gave).
            let directory = shell_projection_core::html_apps::data_directory()?;
            #[cfg(debug_assertions)]
            let smoke = std::env::var_os("SHELL_PROJECTION_SMOKE").map(PathBuf::from);
            #[cfg(debug_assertions)]
            let directory = smoke
                .as_ref()
                .map(|r| r.join("profile"))
                .unwrap_or(directory);
            let lock = match FrontEndLock::acquire(&directory, FrontEnd::Desktop) {
                Ok(lock) => lock,
                Err(error) => {
                    refuse_to_start(app, &error);
                    return Ok(());
                }
            };
            let service = Service::new(
                ServiceConfig {
                    data_dir: directory,
                    app_dir_override: std::env::var_os("SHELL_PROJECTION_APP_DIR"),
                    #[cfg(debug_assertions)]
                    test_root: smoke.clone(),
                },
                Arc::new(TauriHost(app.handle().clone())),
            );
            app.manage(Desktop {
                service,
                confirming: AtomicBool::new(false),
                _lock: lock,
            });
            #[cfg(debug_assertions)]
            if let Some(root) = &smoke {
                let config = app
                    .config()
                    .app
                    .windows
                    .iter()
                    .find(|window| window.label == "main")
                    .ok_or("Missing main UI test window")?;
                let identifier = config
                    .data_store_identifier
                    .ok_or("Missing isolated UI test data store identifier")?;
                tauri::WebviewWindowBuilder::from_config(app, config)?
                    .data_store_identifier(identifier)
                    .data_directory(root.join("webview"))
                    // WebKit suspends an inactive (covered or background) web view on macOS 14+,
                    // which stalls an unattended test run until the window is shown again.
                    .background_throttling(
                        tauri::utils::config::BackgroundThrottlingPolicy::Disabled,
                    )
                    .build()?;
            }
            Ok(())
        })
        .on_page_load(|window, payload| {
            #[cfg(debug_assertions)]
            if window.label() == "main"
                && matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
                && let Some(desktop) = desktop(window.app_handle())
                && let Some(root) = desktop.service.test_root()
                && !root.join("demo-mode").exists()
            {
                // Evaluated separately so a scenario that fails to parse is still reported.
                let _ = window.eval(include_str!("smoke_progress.js"));
                let script = smoke::scenario_script(root);
                let _ = window.eval(&script);
            }
            #[cfg(not(debug_assertions))]
            let _ = (window, payload);
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    let _ = window.app_handle().emit_to("main", "webapps-changed", ());
                }
                return;
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && let Some(desktop) = desktop(window.app_handle())
            {
                api.prevent_close();
                request_exit(window.app_handle(), &desktop);
            }
        })
        .build(context)
        .expect("無法啟動 Shell Projection")
        .run(|app, event| match event {
            tauri::RunEvent::ExitRequested { api, .. } => {
                if let Some(desktop) = desktop(app)
                    && !desktop.service.closing()
                {
                    api.prevent_exit();
                    request_exit(app, &desktop);
                }
            }
            tauri::RunEvent::Exit => {
                if let Some(desktop) = desktop(app) {
                    desktop.service.shutdown();
                }
            }
            _ => {}
        });
}

#[cfg(all(test, debug_assertions, unix))]
mod smoke_store_tests {
    use super::*;
    #[test]
    fn smoke_roots_have_distinct_stable_stores_and_aliases_share_one() {
        let base = std::env::temp_dir().join(format!(
            "projection-store-test-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        std::fs::create_dir(&base).unwrap();
        let first = base.join("first");
        let second = base.join("second");
        let alias = base.join("alias");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::os::unix::fs::symlink(&first, &alias).unwrap();
        let id = smoke_store_identifier(&first).unwrap();
        assert_eq!(id, smoke_store_identifier(&first).unwrap());
        assert_eq!(id, smoke_store_identifier(&alias).unwrap());
        assert_ne!(id, smoke_store_identifier(&second).unwrap());
        assert!(smoke_store_identifier(&base.join("absent")).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }
}

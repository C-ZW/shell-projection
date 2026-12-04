//! The web router (see `docs/web.md`): web-only commands
//! here, every shared command in [`Service::dispatch`]. Runs on the blocking pool.
use crate::{
    page::ConnId,
    server::{HtmlDocument, Shared},
    socket::page_inactive,
};
use serde_json::{Value, json};
use shell_projection_core::{api::ApiError, webapps::WebApp};
use shell_projection_service::{
    Result, locale,
    webapps::{Url, WebAppWindows},
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// How long an HTML-app document address stays valid.
pub const HTMLAPP_TTL: Duration = Duration::from_secs(60);
const UNSUPPORTED: &str = "UNSUPPORTED_OPERATION: 不支援的操作";
const NOT_ABSOLUTE: &str = "INVALID_REQUEST: 需要有效的絕對路徑";

pub(crate) struct Outcome {
    pub result: std::result::Result<Value, ApiError>,
    /// The answer to `finish-exit` during the exit handshake: the server
    /// shuts down once this response is queued.
    pub finished_exit: bool,
}
impl Outcome {
    pub(crate) fn error(message: String) -> Self {
        Self {
            result: Err(message.into()),
            finished_exit: false,
        }
    }
}

/// The browser has no server-side windows: web apps open as browser tabs.
struct NoWindows;
impl WebAppWindows for NoWindows {
    fn is_open(&self, _: &str) -> bool {
        false
    }
    fn focus(&self, _: &str) -> Result<()> {
        Err(UNSUPPORTED.into())
    }
    fn open(&self, _: &WebApp, _: Url) -> Result<()> {
        Err(UNSUPPORTED.into())
    }
    fn close(&self, _: &str) -> Result<()> {
        Err(UNSUPPORTED.into())
    }
    fn home(&self, _: &str, _: Url) -> Result<()> {
        Err(UNSUPPORTED.into())
    }
}

pub(crate) fn dispatch(shared: &Shared, conn: ConnId, command: &str, payload: Value) -> Outcome {
    let service = &shared.service;
    let mut finished_exit = false;
    let result: std::result::Result<Value, ApiError> = match command {
        "language-set" => locale::parse(payload)
            .map(|language| {
                service.set_language(language);
                Value::Null
            })
            .map_err(Into::into),
        "finish-exit" => {
            let result = service.finish_exit(&payload);
            if result.is_ok() {
                shared.exit.flushed();
            }
            if shared.exit.pending() {
                // The web server exits whether or not the page saved.
                finished_exit = true;
                Ok(Value::Null)
            } else {
                result.map(|()| Value::Null).map_err(Into::into)
            }
        }
        // Handled in the page (its own chooser, window.open); never sent.
        "choose-key" | "device-pick-files" | "device-pick-folder" | "webapps-open"
        | "webapps-close" | "webapps-home" => Err(UNSUPPORTED.into()),
        "custom-import" => absolute_path(&payload)
            .and_then(|path| service.custom_import_file(&path))
            .map_err(Into::into),
        "custom-export" => custom_export(shared, &payload).map_err(Into::into),
        "device-connect" => {
            shell_projection_service::connect_with_prompt(service, payload, |prompt| {
                shared.page.confirm_for(conn, prompt)
            })
            .map_err(Into::into)
        }
        // The dirty mirrors belong to the controlling page; the lease check
        // and the update happen under one lock (see `Page::close`).
        "device-dirty" | "custom-dirty" => {
            match shared
                .page
                .with_controller(conn, || service.dispatch(command, payload))
            {
                Some(result) => result.map_err(Into::into),
                None => Err(page_inactive()),
            }
        }
        "pc-list" => pc_list(&payload).map_err(Into::into),
        "web-htmlapp-url" => html_app_url(shared, &payload).map_err(Into::into),
        _ if command.starts_with("webapps-") => service
            .webapps(&NoWindows, command, payload)
            .map_err(Into::into),
        _ => service.dispatch(command, payload).map_err(Into::into),
    };
    Outcome {
        result,
        finished_exit,
    }
}

/// `payload.path`: an absolute PC path, as the page's chooser returns it.
fn absolute_path(payload: &Value) -> Result<PathBuf> {
    match payload.get("path").and_then(Value::as_str) {
        Some(path) if path.starts_with('/') && !path.contains('\0') => Ok(PathBuf::from(path)),
        _ => Err(NOT_ABSOLUTE.into()),
    }
}

fn custom_export(shared: &Shared, payload: &Value) -> Result<Value> {
    let path = absolute_path(payload)?;
    let definition = shared.service.custom_export(payload)?;
    shared.service.write_custom_definition(&definition, &path)?;
    Ok(json!(true))
}

fn read_failure(detail: impl std::fmt::Display) -> String {
    format!("無法讀取資料夾：{detail}")
}

/// `pc-list {path}`: one directory of this PC for the page's path chooser.
/// `null` lists the home directory. Hidden entries are included; names that
/// are not UTF-8 are skipped (they could not be joined back into a path).
pub fn pc_list(payload: &Value) -> Result<Value> {
    let requested = match payload.get("path") {
        None | Some(Value::Null) => match std::env::var_os("HOME") {
            Some(home) if !home.is_empty() => PathBuf::from(home),
            _ => return Err(read_failure("HOME is not set")),
        },
        Some(Value::String(path)) if path.starts_with('/') && !path.contains('\0') => {
            PathBuf::from(path)
        }
        Some(_) => return Err(NOT_ABSOLUTE.into()),
    };
    let directory = requested.canonicalize().map_err(read_failure)?;
    let Some(path) = directory.to_str() else {
        return Err(read_failure("the path is not valid UTF-8"));
    };
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&directory).map_err(read_failure)? {
        let Ok(entry) = entry else { continue };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // Follows symbolic links; a broken link is not a directory.
        let dir = std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir());
        entries.push(json!({"name":name,"dir":dir}));
    }
    let parent = directory.parent().and_then(Path::to_str);
    Ok(json!({"path":path,"parent":parent,"entries":entries}))
}

/// `web-htmlapp-url {id, channel}`: a single-use, 60-second address of the
/// app's document. The document is built now, so its errors come back here.
fn html_app_url(shared: &Shared, payload: &Value) -> Result<Value> {
    let id = payload["id"].as_str().unwrap_or("");
    let channel = payload["channel"].as_str().unwrap_or("");
    let html = shared.service.html_document(id, channel)?;
    let capability = shared
        .html_documents
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .issue(
            HtmlDocument {
                channel: channel.to_owned(),
                html,
            },
            HTMLAPP_TTL,
            Instant::now(),
        )
        .map_err(|e| e.to_string())?;
    Ok(json!(format!("/htmlapp/{capability}?{channel}")))
}

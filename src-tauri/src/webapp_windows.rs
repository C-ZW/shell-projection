//! Web apps open in native windows labelled `webapp-<id>`.
use shell_projection_core::webapps::{WebApp, allowed_navigation};
use shell_projection_service::{Result, webapps::WebAppWindows};
use tauri::{Manager, Url, WebviewUrl, WebviewWindowBuilder};

pub struct TauriWindows<'a>(pub &'a tauri::AppHandle);

fn label(id: &str) -> String {
    format!("webapp-{id}")
}

impl WebAppWindows for TauriWindows<'_> {
    fn is_open(&self, id: &str) -> bool {
        self.0.get_webview_window(&label(id)).is_some()
    }
    fn focus(&self, id: &str) -> Result<()> {
        if let Some(window) = self.0.get_webview_window(&label(id)) {
            window.unminimize().map_err(|e| e.to_string())?;
            window.show().map_err(|e| e.to_string())?;
            window.set_focus().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn open(&self, entry: &WebApp, url: Url) -> Result<()> {
        let app = self.0;
        let label = label(&entry.id);
        let handle = app.clone();
        let link_label = label.clone();
        let name = entry.name.clone();
        WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url))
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
        Ok(())
    }
    fn close(&self, id: &str) -> Result<()> {
        if let Some(window) = self.0.get_webview_window(&label(id)) {
            window.close().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn home(&self, id: &str, url: Url) -> Result<()> {
        if let Some(window) = self.0.get_webview_window(&label(id)) {
            window.navigate(url).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

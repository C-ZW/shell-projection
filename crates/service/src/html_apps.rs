use crate::{Result, Service, devices};
use serde_json::{Value, json};
use shell_projection_core::{
    api::SessionRef,
    operation_catalog::{self, SourceKind},
};
use std::sync::Arc;

pub fn document(service: &Service, path: &str, token: &str) -> Result<String> {
    if token.len() != 36 || !token.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err("Invalid frame token".into());
    }
    let id = path.trim_start_matches('/');
    let entry = service.html_apps.get(id, None)?;
    let css = entry.definition.css.replace("</", "<\\/");
    let js = entry.definition.javascript.replace("</", "<\\/");
    #[cfg(debug_assertions)]
    let js = if service
        .test_root
        .as_ref()
        .is_some_and(|root| root.join("html-agent.json").exists())
    {
        format!(
            "{js}\n{}",
            include_str!("../../../src-tauri/src/smoke_html_observer.js")
        )
    } else {
        js
    };
    Ok(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><style>{css}</style><script>window.__shellProjectionToken='{token}';{}</script></head><body>{}<script>{js}</script></body></html>",
        include_str!("../../../src/renderer/html-app-sdk.js"),
        entry.definition.html
    ))
}

pub fn dispatch(service: &Arc<Service>, command: &str, payload: Value) -> Result<Value> {
    let state = service;
    if command == "html-catalog" {
        let operation = payload["operation"].as_str().unwrap_or("");
        let mut input = payload["input"].clone();
        // The page installs an App only by importing a file, and a file must
        // not choose which machines the App may operate: it installs unbound,
        // and the user binds devices afterwards (`app_update`). An agent's
        // `app_install` through MCP is the user's own request and keeps its
        // bindings.
        if operation == "app_install"
            && let Some(input) = input.as_object_mut()
        {
            input.remove("bindings");
        }
        return state.html_apps.dispatch(operation, input);
    }
    let entry = state.html_apps.get(
        payload["id"].as_str().unwrap_or(""),
        Some(
            payload["revision"]
                .as_u64()
                .ok_or("INVALID_REQUEST: Missing revision")?,
        ),
    )?;
    if command == "html-session" {
        let binding = entry
            .bindings
            .get(payload["alias"].as_str().unwrap_or(""))
            .ok_or("INVALID_REQUEST: Target is not bound")?;
        let session = devices::session(service, binding["id"].as_str().unwrap_or(""))?;
        return Ok(json!({"id":session.profile_id,"generation":session.generation}));
    }
    let reference: SessionRef = serde_json::from_value(payload["session"].clone())
        .map_err(|e| format!("INVALID_REQUEST: {e}"))?;
    if !entry.bindings.values().any(|b| b["id"] == reference.id) {
        return Err("INVALID_REQUEST: Session is not bound to this App".into());
    }
    if command == "html-operations" {
        let mut result = devices::dispatch(
            service,
            "device-operations",
            json!({"session":reference,"includeUnsupported":true}),
        )?;
        if let Some(operations) = result["operations"].as_array_mut() {
            for operation in operations {
                if operation["descriptor"]["source"] == "session"
                    || operation["descriptor"]["resultKind"] != "json"
                {
                    operation["capability"] = json!({"supported":false,"reason":"Use desktop tools for interactive sessions and binary transfers."});
                }
            }
        }
        return Ok(result);
    }
    let operation = payload["operation"]
        .as_str()
        .ok_or("INVALID_REQUEST: Missing operation")?;
    let source = match command {
        "html-read" => SourceKind::Read,
        "html-write" => SourceKind::Write,
        _ => return Err("INVALID_REQUEST: Unknown HTML bridge call".into()),
    };
    if !operation_catalog::builtins().iter().any(|o| {
        o.operation == operation
            && o.source == source
            && o.result_kind == operation_catalog::ResultKind::Json
    }) {
        return Err("UNSUPPORTED_OPERATION: Wrong read/write source".into());
    }
    devices::dispatch(
        service,
        "device-request",
        json!({"apiVersion":1,"session":reference,"operation":operation,"input":payload["input"]}),
    )
}

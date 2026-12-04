pub mod operations;
pub mod store;
pub mod target;
pub mod transport;
pub type Result<T> = std::result::Result<T, String>;
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub fn serial_ports() -> Result<serde_json::Value> {
    let ports = serialport::available_ports().map_err(|e| e.to_string())?;
    Ok(serde_json::json!(
        ports
            .into_iter()
            .map(|p| serde_json::json!({"path":p.port_name}))
            .collect::<Vec<_>>()
    ))
}

pub mod webapps;

pub mod custom_apps;

pub mod app_state;

pub mod api;
pub mod capability;
pub mod file_jobs;
pub mod file_ops;
mod substitute;

pub mod history;
pub mod html_apps;
pub mod operation_catalog;
mod path_identity;

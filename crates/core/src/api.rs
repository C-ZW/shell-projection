//! Versioned device API. Drivers declare operations; transports do not choose targets.
use crate::capability::{Resolution, Strategies, Strategy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub const VERSION: u32 = 1;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRef {
    pub id: String,
    pub generation: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceRequest {
    pub api_version: u32,
    pub session: SessionRef,
    pub operation: String,
    #[serde(default)]
    pub input: Value,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    pub supported: bool,
    pub reason: Option<String>,
    /// How this session performs the operation (see `capability.rs`).
    pub strategy: Strategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub precision: Vec<String>,
    /// Per-mode resolutions, e.g. `files.search` name/content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<BTreeMap<String, Capability>>,
}
impl Capability {
    pub fn available() -> Self {
        Self {
            supported: true,
            reason: None,
            strategy: Strategy::Native,
            via: None,
            precision: Vec::new(),
            modes: None,
        }
    }
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            supported: false,
            reason: Some(reason.into()),
            strategy: Strategy::Unsupported,
            via: None,
            precision: Vec::new(),
            modes: None,
        }
    }
}
impl From<&Resolution> for Capability {
    fn from(r: &Resolution) -> Self {
        Self {
            supported: r.supported(),
            reason: r.reason.clone(),
            strategy: r.strategy,
            via: (!r.via.is_empty()).then(|| r.via.clone()),
            precision: r.precision.clone(),
            modes: None,
        }
    }
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub code: String,
    pub message: String,
    pub recovery: String,
}
impl From<String> for ApiError {
    fn from(message: String) -> Self {
        let code = message
            .split_once(':')
            .map(|(prefix, _)| prefix)
            .filter(|prefix| {
                matches!(
                    *prefix,
                    "UNSUPPORTED_OPERATION"
                        | "STALE_SESSION"
                        | "INVALID_REQUEST"
                        | "CANCELLED"
                        | "CONFLICT"
                        | "LIMIT_EXCEEDED"
                )
            })
            .unwrap_or("OPERATION_FAILED")
            .to_owned();
        let recovery = match code.as_str() {
            "STALE_SESSION" => "List or reconnect sessions and explicitly select a fresh session reference. Do not retarget or replay a write automatically.",
            "UNSUPPORTED_OPERATION" => "Discover operations for this session and adapter. Choose a supported operation or report the missing capability.",
            "INVALID_REQUEST" => "Inspect the operation input schema and correct the request before trying again.",
            "CONFLICT" => "Read the affected state again and resolve the conflict before submitting a new write.",
            "LIMIT_EXCEEDED" => "Reduce the request size or narrow its scope; inspect state if a write may have started.",
            _ => "Inspect affected state before retrying. A failed or cancelled write may have partially completed.",
        }.to_owned();
        Self {
            code,
            message,
            recovery,
        }
    }
}
impl From<&str> for ApiError {
    fn from(value: &str) -> Self {
        value.to_owned().into()
    }
}
pub fn require(capabilities: &Value, operation: &str) -> crate::Result<()> {
    if capabilities["operations"][operation]["supported"] == true {
        return Ok(());
    }
    Err(format!(
        "UNSUPPORTED_OPERATION: 此裝置不支援 {operation}。{}",
        capabilities["operations"][operation]["reason"]
            .as_str()
            .unwrap_or("此 session 未提供此操作")
    ))
}
pub fn command(operation: &str) -> Option<&'static str> {
    Some(match operation {
        "system.info" => "info",
        "files.list" => "list",
        "files.read" => "read",
        "files.stat" => "stat",
        "files.search" => "search",
        "files.write" => "save",
        "files.create" => "create",
        "files.mkdir" => "mkdir",
        "files.rename" => "rename",
        "files.remove" => "remove",
        "files.chmod" => "chmod",
        "files.download" => "download",
        "processes.list" => "processes",
        "processes.terminate" => "terminate",
        "programs.run" => "run",
        "terminal.open" => "terminal-open",
        "terminal.write" => "terminal-write",
        "terminal.resize" => "terminal-resize",
        "serial.probe" => "serial-probe",
        _ => return None,
    })
}
impl crate::target::Driver {
    pub fn capabilities(&self, info: &Value) -> Value {
        let mut operations = BTreeMap::new();
        for entry in self
            .read
            .describe()
            .as_array()
            .into_iter()
            .flatten()
            .chain(self.write.describe().as_array().into_iter().flatten())
        {
            if let Some(op) = entry["operation"].as_str() {
                operations.insert(op.to_string(), Capability::available());
            }
        }
        // Shell targets resolve one strategy per operation at probe time.
        // Other implementations report their bindings as native.
        let strategies: Strategies =
            serde_json::from_value(info["strategies"].clone()).unwrap_or_default();
        for (op, capability) in operations.iter_mut() {
            if let Some(resolution) = strategies.get(op) {
                *capability = resolution.into();
            }
        }
        if let (Some(search), Some(content)) = (
            operations.get_mut("files.search"),
            strategies.get("files.search.content"),
        ) {
            search.modes = Some(BTreeMap::from([
                ("name".to_string(), search.clone()),
                ("content".to_string(), content.into()),
            ]));
        }
        // Shell targets decide per operation through their resolved strategy;
        // the coarse `writable` flag only gates implementations without one.
        if info["writable"] == false {
            for op in [
                "files.write",
                "files.create",
                "files.append",
                "files.install",
                "files.chmod",
            ] {
                if strategies.contains_key(op) {
                    continue;
                }
                operations.insert(
                    op.into(),
                    Capability::unavailable("此連線未提供檔案寫入能力"),
                );
            }
        }
        if info["processes"] != true {
            for op in ["processes.list", "processes.terminate"] {
                operations.insert(op.into(), Capability::unavailable("未提供程序管理能力"));
            }
        }
        for op in ["terminal.open", "terminal.write", "terminal.resize"] {
            operations.insert(
                op.into(),
                if self.transport.supports_terminal() {
                    Capability::available()
                } else {
                    Capability::unavailable("此 driver 未實作互動終端機")
                },
            );
        }
        operations.insert(
            "serial.probe".into(),
            if self.transport.supports_gui_mode() {
                Capability::available()
            } else {
                Capability::unavailable("僅供 Serial 登入後使用")
            },
        );
        let content_strategy = strategies.get("files.search.content");
        let content = operations.get("files.search").is_some_and(|c| c.supported)
            && content_strategy.is_none_or(|r| r.supported());
        let mut limits = json!({"textBytes":crate::target::MAX_FILE,"chunkBytes":crate::file_ops::CHUNK,"searchResults":2000,"searchContent":content,"searchScope":"session-folder","followSymlinks":false});
        if content_strategy.is_some_and(|r| r.strategy == Strategy::HostEmulated) {
            limits["searchContentBytes"] = json!(crate::capability::content_search_budget(
                info["type"] == "serial"
            ));
        }
        json!({"apiVersion":VERSION,"operations":operations,"limits":limits,"strategies":strategies})
    }
}

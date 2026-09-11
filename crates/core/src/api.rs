//! Versioned device API. Drivers declare operations; transports do not choose targets.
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
pub struct Capability {
    pub supported: bool,
    pub reason: Option<String>,
}
impl Capability {
    pub fn available() -> Self {
        Self {
            supported: true,
            reason: None,
        }
    }
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            supported: false,
            reason: Some(reason.into()),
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
        let tools: Vec<_> = info["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for (op, required) in [
            ("files.stat", vec!["stat"]),
            ("files.chunk", vec!["dd"]),
            ("files.append", vec!["cat", "wc"]),
            ("files.create", vec!["cat", "head"]),
            ("files.chmod", vec!["chmod", "stat"]),
            ("files.search", vec!["find"]),
            ("files.mkdir", vec!["mkdir"]),
            ("files.rename", vec!["mv"]),
            ("files.remove", vec!["rm", "rmdir"]),
        ] {
            if operations.contains_key(op)
                && let Some(missing) = required.iter().find(|tool| !tools.contains(tool))
            {
                operations.insert(
                    op.into(),
                    Capability::unavailable(format!("缺少必要工具 {missing}")),
                );
            }
        }
        if info["type"] == "serial" || info["writable"] == false {
            for op in [
                "files.write",
                "files.create",
                "files.append",
                "files.install",
                "files.chmod",
            ] {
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
        let content =
            operations.get("files.search").is_some_and(|c| c.supported) && tools.contains(&"grep");
        json!({"apiVersion":VERSION,"operations":operations,"limits":{"textBytes":crate::target::MAX_FILE,"chunkBytes":crate::file_ops::CHUNK,"searchResults":2000,"searchContent":content,"searchScope":"session-folder","followSymlinks":false}})
    }
}

//! Single-user MCP stdio adapter. stdout contains JSON-RPC only.
use serde_json::{Value, json};
use shell_projection_core::{
    Result,
    api::{ApiError, DeviceRequest, SessionRef, require},
    history::{self, History, HistoryRequest},
    operation_catalog::{self as catalog, SourceKind, Surface},
    operations::{ReadOperation, WriteOperation},
    store::profile_id,
    target::{Driver, Platform},
    transport::{SerialTransport, SshConfig, SshTransport, silent_events},
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::{self, BufRead, Read, Write},
    sync::Arc,
};
type GuiActive = Arc<dyn Fn() -> bool + Send + Sync>;

struct Session {
    driver: Driver,
    generation: u64,
    info: Value,
    fingerprint: Option<String>,
    recording: Result<()>,
    /// Serial sessions: whether the shell taken over at connect is still the one
    /// in use (false once the transport fell back to its console).
    gui_active: Option<GuiActive>,
}
impl Session {
    fn connect_result(&self, id: &str) -> Value {
        let mut result = describe(id, self);
        result["history"] = match &self.recording {
            Ok(()) => json!({"enabled":true,"device":id}),
            Err(reason) => json!({"enabled":false,"reason":reason}),
        };
        result
    }
}
struct Server {
    sessions: BTreeMap<String, Session>,
    generation: u64,
    initialized: bool,
    history: Option<Arc<History>>,
}
impl Default for Server {
    /// Generations start at the wall clock (milliseconds since the Unix
    /// epoch), so a reference kept from an earlier process is never current.
    fn default() -> Self {
        Self {
            sessions: BTreeMap::new(),
            generation: shell_projection_core::now(),
            initialized: false,
            history: None,
        }
    }
}
/// The local driver drives the Mac the server runs on, and exists on macOS
/// only. The message is the desktop's (service `connect`).
fn local_driver(macos: bool) -> Result<Driver> {
    if !macos {
        return Err("本機 driver 目前支援 macOS".into());
    }
    Driver::macos()
}
/// A session as `session_list` shows it. A serial session whose shell was
/// lost (logout, reboot), or whose takeover found no shell, waits for a login:
/// `current()` refuses its reference (or it offers nothing), so neither the
/// old shell's information nor its capabilities are shown.
fn describe(id: &str, s: &Session) -> Value {
    let waiting = s
        .gui_active
        .as_ref()
        .is_some_and(|active| !active() || s.info.is_null());
    let info = if waiting { &Value::Null } else { &s.info };
    let state = if !s.driver.transport.connected() {
        "disconnected"
    } else if waiting {
        "serial-login"
    } else {
        "connected"
    };
    json!({"session":{"id":id,"generation":s.generation},"info":info,"state":state,"capabilities":catalog::capabilities(&s.driver, info, Surface::Mcp)})
}
fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
fn tools() -> Value {
    let reference = catalog::session_schema();
    let definitions = [
        (
            "operations_list",
            "Discover operations on an exact session: descriptions, input/output JSON Schemas, examples, retry guidance and adapter availability. Call after session_connect. includeUnsupported reveals missing features and alternatives.",
            schema(
                json!({"session":reference,"includeUnsupported":{"type":"boolean","default":false},"operation":{"type":"string","description":"Optional exact operation ID to describe."}}),
                &["session"],
            ),
            true,
        ),
        (
            "app_describe",
            "Validate a declarative custom App definition and describe its read/write operations using the same descriptor contract as device operations. Does not install, bind or execute the App. Parameters are strings; target aliases still require explicit session bindings.",
            schema(json!({"definition":{"type":"object"}}), &["definition"]),
            true,
        ),
        (
            "session_connect",
            "Connect a local Mac, SSH, or serial device. SSH requires a verified SHA256 host fingerprint. Secrets stay in process memory.",
            schema(
                json!({"type":{"enum":["local","ssh","serial"]},"host":{"type":"string"},"port":{"type":"integer","minimum":1,"maximum":65535},"username":{"type":"string"},"auth":{"enum":["password","key","agent"]},"password":{"type":"string"},"keyPath":{"type":"string"},"passphrase":{"type":"string"},"fingerprint":{"type":"string"},"path":{"type":"string"},"baudRate":{"type":"integer","minimum":1,"maximum":u32::MAX}}),
                &["type"],
            ),
            false,
        ),
        (
            "session_list",
            "List this MCP process's sessions and capabilities. These are separate from desktop sessions.",
            schema(json!({}), &[]),
            true,
        ),
        (
            "session_disconnect",
            "Disconnect exactly the supplied session generation.",
            schema(json!({"session":reference}), &["session"]),
            false,
        ),
        (
            "device_read",
            "Invoke a read operation discovered through operations_list. Every call requires the complete envelope {apiVersion: 1, session: {id, generation}, operation, input}; do not omit apiVersion or session. The input shape depends on operation: files.read/list/stat take a path string, files.search takes an object, system.info/processes.list take null.",
            catalog::request_schema(SourceKind::Read),
            true,
        ),
        (
            "device_write",
            "Invoke a write operation discovered through operations_list. Every call requires the complete envelope {apiVersion: 1, session: {id, generation}, operation, input}; do not omit apiVersion or session. Obtain version/signature/startTime preconditions from reads. Never automatically replay a failed write; use error.recovery to inspect state.",
            catalog::request_schema(SourceKind::Write),
            false,
        ),
        (
            "history_read",
            "Read PC-side file history and snapshots kept by this project: history.devices, history.files, history.versions, history.get, history.snapshots, history.snapshot.get, history.diff. Envelope {apiVersion: 1, operation, device | session, input}. PC-side operations need only device (the session id, which is stable across reconnects); history.diff against {current: true} needs a live session. operations_list returns these descriptors under history.",
            history::request_schema(SourceKind::Read),
            true,
        ),
        (
            "history_write",
            "Change state using PC-side history: history.snapshot.create (reads the device, writes the PC), history.restore (writes the device through verified writes; recorded, so undoable), history.snapshot.delete (PC only). Same envelope as history_read; snapshot.create and restore need a live session. Never automatically replay a failed restore; inspect per-path results.",
            history::request_schema(SourceKind::Write),
            false,
        ),
        (
            "files_transfer",
            "Copy or cut files/directories between explicit sessions. Verify destination bytes before removing cut sources. Conflict: error, skip, rename, overwrite (files only). Reports completed and skipped source paths separately.",
            schema(
                json!({"source":reference,"destination":reference,"input":schema(json!({"paths":{"type":"array","items":{"type":"string"}},"directory":{"type":"string"},"conflict":{"enum":["error","skip","rename","overwrite"]},"cut":{"type":"boolean"}}),&["paths","directory","conflict"])}),
                &["source", "destination", "input"],
            ),
            false,
        ),
    ];
    let mut entries: Vec<Value> = definitions.into_iter().map(|(name,description,input_schema,read_only)|json!({"name":name,"description":description,"inputSchema":input_schema,"annotations":{"readOnlyHint":read_only,"destructiveHint":!read_only,"openWorldHint":true}})).collect();
    let definition = shell_projection_core::html_apps::schema()["definition"].clone();
    for (name, description, required) in [
        (
            "app_schema",
            "Discover personal HTML App source format, JavaScript bridge API, binding semantics and an executable example. Call before authoring an App.",
            vec![],
        ),
        (
            "app_list",
            "List installed HTML Apps in the shared desktop catalog without executing them.",
            vec![],
        ),
        (
            "app_get",
            "Read HTML/CSS/JavaScript source and saved device bindings for an installed App.",
            vec!["id"],
        ),
        (
            "app_validate",
            "Validate HTML App structure. Does not execute or syntax-check JavaScript.",
            vec!["definition"],
        ),
        (
            "app_install",
            "Install a personal HTML App into the desktop catalog. It appears in the desktop/Dock without executing code. Bind aliases explicitly with connection profiles; no credentials are saved. Desktop connects separately.",
            vec!["definition"],
        ),
        (
            "app_update",
            "Replace an HTML App and bindings using its exact revision. Omitted bindings mean unbound. Existing open windows require reload.",
            vec!["id", "revision", "definition"],
        ),
        (
            "app_remove",
            "Remove an HTML App using its exact revision. Device files are untouched.",
            vec!["id", "revision"],
        ),
    ] {
        let read = !matches!(name, "app_install" | "app_update" | "app_remove");
        entries.push(json!({"name":name,"description":description,"inputSchema":schema(json!({"id":{"type":"string"},"revision":{"type":"integer","minimum":1},"definition":definition,"bindings":{"type":"object","description":"Alias to connection profile, e.g. {near:{type:local},far:{type:ssh,host:...,port:22,username:...,auth:password}}. Never include passwords.","additionalProperties":{"type":"object"}}}),&required),"annotations":{"readOnlyHint":read,"destructiveHint":!read,"openWorldHint":true}}));
    }
    json!({"tools":entries})
}
impl Server {
    fn history(&mut self) -> Result<Arc<History>> {
        if let Some(history) = &self.history {
            return Ok(history.clone());
        }
        let history = Arc::new(History::default_location()?);
        self.history = Some(history.clone());
        Ok(history)
    }
    fn register_session(
        &mut self,
        id: String,
        args: &Value,
        driver: Driver,
        info: Value,
        fingerprint: Option<String>,
        gui_active: Option<GuiActive>,
    ) -> Value {
        // Device writes made through this session record PC-side history
        // under the stable endpoint id, so it survives reconnects.
        let mut identity = serde_json::Map::new();
        for key in ["type", "host", "port", "username", "path", "baudRate"] {
            if let Some(value) = args.get(key) {
                identity.insert(key.into(), value.clone());
            }
        }
        identity.insert("hostname".into(), info["hostname"].clone());
        let recording = self
            .history()
            .and_then(|history| history::attach(&driver, history, &id, &Value::Object(identity)));
        self.generation += 1;
        let session = Session {
            driver,
            generation: self.generation,
            info,
            fingerprint,
            recording,
            gui_active,
        };
        let result = session.connect_result(&id);
        self.sessions.insert(id, session);
        result
    }
    fn current(&self, reference: &SessionRef) -> Result<&Session> {
        let session = self
            .sessions
            .get(&reference.id)
            .ok_or("STALE_SESSION: Session is not connected")?;
        if session.generation != reference.generation || !session.driver.transport.connected() {
            return Err("STALE_SESSION: Reconnect and obtain a fresh session reference".into());
        }
        // A serial console that fell back (reboot, logout) no longer has the
        // shell this generation was issued for.
        if session.gui_active.as_ref().is_some_and(|active| !active()) {
            return Err("STALE_SESSION: The serial shell of this session was lost (logout or reboot). Call session_connect to take the console over again and obtain a fresh session reference".into());
        }
        Ok(session)
    }
    fn list(&self) -> Value {
        json!(
            self.sessions
                .iter()
                .map(|(id, s)| describe(id, s))
                .collect::<Vec<_>>()
        )
    }
    fn call(&mut self, name: &str, args: Value) -> Result<Value> {
        if matches!(
            name,
            "app_schema"
                | "app_list"
                | "app_get"
                | "app_validate"
                | "app_install"
                | "app_update"
                | "app_remove"
        ) {
            return shell_projection_core::html_apps::Store(
                shell_projection_core::html_apps::default_directory()?,
            )
            .dispatch(name, args);
        }
        match name {
            "operations_list" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct Query {
                    session: SessionRef,
                    #[serde(default)]
                    include_unsupported: bool,
                    operation: Option<String>,
                }
                let query: Query =
                    serde_json::from_value(args).map_err(|e| format!("INVALID_REQUEST: {e}"))?;
                let session = self.current(&query.session)?;
                let mut result = catalog::discover(
                    &session.driver,
                    &session.info,
                    Surface::Mcp,
                    query.include_unsupported,
                );
                let mut history = history::operations_for_session(&session.driver, &session.info);
                if let Some(id) = query.operation {
                    if catalog::builtins().iter().any(|op| op.operation == id) {
                        result["operations"]
                            .as_array_mut()
                            .unwrap()
                            .retain(|op| op["descriptor"]["operation"] == id);
                    } else if history
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|op| op["descriptor"]["operation"] == id)
                    {
                        result["operations"] = json!([]);
                        history.as_array_mut().unwrap().retain(|op| {
                            op["descriptor"]["operation"] == id
                                && (query.include_unsupported
                                    || op["capability"]["supported"] == true)
                        });
                    } else {
                        return Err("UNSUPPORTED_OPERATION: Unknown operation ID".into());
                    }
                }
                result["session"] = json!(query.session);
                result["history"] = history;
                Ok(result)
            }
            "app_describe" => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Query {
                    definition: Value,
                }
                let query: Query =
                    serde_json::from_value(args).map_err(|e| format!("INVALID_REQUEST: {e}"))?;
                let definition = shell_projection_core::custom_apps::parse_definition(
                    &serde_json::to_vec(&query.definition)
                        .map_err(|e| format!("INVALID_REQUEST: {e}"))?,
                )
                .map_err(|e| format!("INVALID_REQUEST: {e}"))?;
                Ok(definition.describe_operations())
            }
            "session_list" => Ok(self.list()),
            "session_connect" => {
                // Validate before endpoint identity or reuse: malformed numbers must
                // never identify one endpoint while connecting to a default port.
                let number = |key: &str, default: u64, maximum: u64| -> Result<u64> {
                    match args.get(key) {
                        None => Ok(default),
                        Some(value) => value
                            .as_u64()
                            .filter(|n| *n > 0 && *n <= maximum)
                            .ok_or_else(|| format!("INVALID_REQUEST: {key} must be an integer between 1 and {maximum}")),
                    }
                };
                let port = number("port", 22, u16::MAX.into())? as u16;
                let baud_rate = number("baudRate", 115200, u32::MAX.into())? as u32;
                let fingerprint = if args["type"] == "ssh" {
                    Some(args["fingerprint"].as_str()
                        .filter(|pin| pin.starts_with("SHA256:") && pin.len() > 7)
                        .ok_or("INVALID_REQUEST: Supply the device's verified SHA256 host fingerprint")?
                        .to_owned())
                } else {
                    None
                };
                let id = profile_id(&args)?;
                if let Some(s) = self.sessions.get_mut(&id)
                    && s.driver.transport.connected()
                {
                    // A serial session falls back to console mode when the
                    // device reboots or its shell is logged out: connecting
                    // again takes the (auto-)logged-in console over anew.
                    // A no-op while GUI mode is still active. A replacement
                    // shell is a new login, so it gets a fresh generation and
                    // references from the previous login stop working. The
                    // generation changes before the takeover: if the takeover
                    // or the probe fails, the previous login's references are
                    // stale all the same (a retry then finds GUI mode held,
                    // by the new shell, under the new generation).
                    if args["type"] == "serial" {
                        let held = s.gui_active.as_ref().is_some_and(|active| active());
                        if !held {
                            self.generation += 1;
                            s.generation = self.generation;
                            s.info = Value::Null;
                        }
                        s.driver.transport.gui_mode(true)?;
                        s.info = s
                            .driver
                            .read
                            .invoke(ReadOperation::Info, Value::Null)?
                            .json()?;
                    }
                    if s.fingerprint != fingerprint {
                        return Err("INVALID_REQUEST: SSH host fingerprint does not match the connected session".into());
                    }
                    return Ok(s.connect_result(&id));
                }
                self.sessions.remove(&id);
                if self.sessions.len() >= 16 {
                    return Err("LIMIT_EXCEEDED: At most 16 sessions".into());
                }
                let text = |key: &str| args[key].as_str().unwrap_or("").to_owned();
                let mut gui_active: Option<GuiActive> = None;
                let driver = match args["type"].as_str() {
                    Some("local") => local_driver(cfg!(target_os = "macos"))?,
                    Some("ssh") => {
                        let config = SshConfig {
                            host: text("host"),
                            port,
                            username: text("username"),
                            auth: args["auth"].as_str().unwrap_or("agent").into(),
                            password: text("password").into(),
                            key_path: text("keyPath"),
                            passphrase: text("passphrase").into(),
                        };
                        Driver::new(
                            Arc::new(SshTransport::connect(
                                config,
                                |actual| Ok(Some(actual) == fingerprint.as_deref()),
                                silent_events(),
                            )?),
                            Platform::Linux,
                            "ssh",
                        )?
                    }
                    Some("serial") => {
                        let transport = Arc::new(SerialTransport::connect(
                            &text("path"),
                            baud_rate,
                            silent_events(),
                        )?);
                        let observed = transport.clone();
                        gui_active = Some(Arc::new(move || observed.gui_active()));
                        Driver::new(transport, Platform::Linux, "serial")?
                    }
                    _ => return Err("INVALID_REQUEST: Unknown connection type".into()),
                };
                // Serial requires an already authenticated shell; MCP does not expose interactive PTY.
                if args["type"] == "serial" {
                    driver.transport.gui_mode(true)?;
                }
                let info = driver
                    .read
                    .invoke(ReadOperation::Info, Value::Null)?
                    .json()?;
                Ok(self.register_session(id, &args, driver, info, fingerprint, gui_active))
            }
            "session_disconnect" => {
                let reference: SessionRef = serde_json::from_value(args["session"].clone())
                    .map_err(|_| "INVALID_REQUEST: Invalid session reference")?;
                let session = self
                    .sessions
                    .get(&reference.id)
                    .ok_or("STALE_SESSION: Session is not registered")?;
                if session.generation != reference.generation {
                    return Err(
                        "STALE_SESSION: Cannot disconnect a different session generation".into(),
                    );
                }
                self.sessions.remove(&reference.id);
                Ok(Value::Null)
            }
            "device_read" | "device_write" => {
                let request: DeviceRequest = serde_json::from_value(args)
                    .map_err(|error| format!("INVALID_REQUEST: Invalid device request: {error}"))?;
                if request.api_version != 1 {
                    return Err("INVALID_REQUEST: Unsupported API version".into());
                }
                let session = self.current(&request.session)?;
                require(
                    &catalog::capabilities(&session.driver, &session.info, Surface::Mcp),
                    &request.operation,
                )?;
                // Restore-only inputs (history calls the driver itself) stop here.
                catalog::check_public_input(&request.operation, &request.input)?;
                if name == "device_read" {
                    let operation:ReadOperation=serde_json::from_value(json!(request.operation)).map_err(|_|"UNSUPPORTED_OPERATION: Operation does not belong to the read source")?;
                    if operation == ReadOperation::Search
                        && request.input["mode"] == "content"
                        && catalog::capabilities(&session.driver, &session.info, Surface::Mcp)["limits"]
                            ["searchContent"]
                            != true
                    {
                        return Err("UNSUPPORTED_OPERATION: Content search requires grep".into());
                    }
                    match session.driver.read.invoke(operation, request.input)? {
                        shell_projection_core::operations::ReadOutput::Json(value) => Ok(value),
                        shell_projection_core::operations::ReadOutput::Bytes(_) => {
                            Err("UNSUPPORTED_OPERATION: Use files_transfer for binary data".into())
                        }
                    }
                } else {
                    let operation: WriteOperation = serde_json::from_value(json!(
                        request.operation
                    ))
                    .map_err(
                        |_| "UNSUPPORTED_OPERATION: Operation does not belong to the write source",
                    )?;
                    session.driver.write.invoke(operation, request.input)
                }
            }
            "history_read" | "history_write" => {
                let request: HistoryRequest = serde_json::from_value(args).map_err(|error| {
                    format!("INVALID_REQUEST: Invalid history request: {error}")
                })?;
                if request.api_version != 1 {
                    return Err("INVALID_REQUEST: Unsupported API version".into());
                }
                let device = request.device()?;
                let store = self.history()?;
                let driver = match &request.session {
                    Some(reference) => Some(&self.current(reference)?.driver),
                    None => None,
                };
                history::dispatch(
                    &store,
                    if name == "history_read" {
                        SourceKind::Read
                    } else {
                        SourceKind::Write
                    },
                    &request.operation,
                    device.as_deref(),
                    driver,
                    request.input,
                )
            }
            "files_transfer" => {
                let source: SessionRef = serde_json::from_value(args["source"].clone())
                    .map_err(|_| "INVALID_REQUEST: Invalid source")?;
                let destination: SessionRef =
                    serde_json::from_value(args["destination"].clone())
                        .map_err(|_| "INVALID_REQUEST: Invalid destination")?;
                let s = self.current(&source)?;
                let d = self.current(&destination)?;
                for op in ["files.stat", "files.list", "files.chunk"] {
                    require(&s.driver.capabilities(&s.info), op)?;
                }
                for op in [
                    "files.stat",
                    "files.chunk",
                    "files.create",
                    "files.append",
                    "files.install",
                    "files.chmod",
                    "files.mkdir",
                    "files.remove",
                ] {
                    require(&d.driver.capabilities(&d.info), op)?;
                }
                let options = shell_projection_core::file_jobs::TransferOptions::deserialize_value(
                    args["input"].clone(),
                )?;
                if options.cut {
                    require(&s.driver.capabilities(&s.info), "files.remove")?;
                }
                let completed_paths = RefCell::new(Vec::new());
                let skipped_paths = RefCell::new(Vec::new());
                shell_projection_core::file_jobs::transfer(
                    &s.driver,
                    &d.driver,
                    &options,
                    source.id == destination.id,
                    &|| Ok(()),
                    &|progress| {
                        if let Some(path) = progress["completed"].as_str() {
                            completed_paths.borrow_mut().push(path.to_owned());
                        }
                        if let Some(path) = progress["skipped"].as_str() {
                            skipped_paths.borrow_mut().push(path.to_owned());
                        }
                    },
                )?;
                Ok(json!({
                    "completed":true,
                    "completedPaths":completed_paths.into_inner(),
                    "skippedPaths":skipped_paths.into_inner(),
                }))
            }
            _ => Err("UNSUPPORTED_OPERATION: Unknown tool".into()),
        }
    }
    fn handle(&mut self, message: Value) -> Option<Value> {
        let id = message.get("id")?.clone();
        if message["jsonrpc"] != "2.0" {
            return Some(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"Invalid Request"}}),
            );
        }
        let result = match message["method"].as_str() {
            Some("initialize") => {
                self.initialized = true;
                Ok(
                    json!({"protocolVersion":"2025-11-25","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"shell-projection","version":env!("CARGO_PKG_VERSION")},"instructions":"Single-user local stdio server. Sessions are independent from desktop sessions. After session_connect, call operations_list for schemas and examples. Pass input exactly as described (path string, object or null). Preserve session generations and precondition tokens. Inspect error.code and error.recovery; never automatically replay writes. Commands run with the connected account's permissions."}),
                )
            }
            Some("ping") => Ok(json!({})),
            _ if !self.initialized => Err((-32000, "Initialize first")),
            Some("tools/list") => Ok(tools()),
            Some("tools/call") => {
                let name = message["params"]["name"].as_str().unwrap_or("");
                let args = message["params"]
                    .get("arguments")
                    .cloned()
                    .unwrap_or(json!({}));
                let result = self.call(name, args);
                let (value, error) = match result {
                    Ok(value) => (json!({"data":value}), false),
                    Err(error) => (json!({"error":ApiError::from(error)}), true),
                };
                Ok(
                    json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":value,"isError":error}),
                )
            }
            _ => Err((-32601, "Method not found")),
        };
        Some(match result {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err((code, message)) => {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
            }
        })
    }
}
fn main() {
    let mut server = Server::default();
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = stdout.lock();
    loop {
        let mut line = String::new();
        match input
            .by_ref()
            .take(4 * 1024 * 1024 + 1)
            .read_line(&mut line)
        {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.len() > 4 * 1024 * 1024 {
            break;
        }
        let response = match serde_json::from_str(&line) {
            Ok(value) => server.handle(value),
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ),
        };
        if let Some(response) = response
            && writeln!(output, "{response}")
                .and_then(|_| output.flush())
                .is_err()
        {
            break;
        }
    }
}
trait ParseOptions {
    fn deserialize_value(value: Value) -> Result<Self>
    where
        Self: Sized;
}
impl ParseOptions for shell_projection_core::file_jobs::TransferOptions {
    fn deserialize_value(value: Value) -> Result<Self> {
        serde_json::from_value(value)
            .map_err(|_| "INVALID_REQUEST: Invalid transfer options".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::{fs, path::PathBuf};

    #[cfg(unix)]
    struct Fixture(PathBuf);
    #[cfg(unix)]
    impl Fixture {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "sp-mcp-{name}-{}-{}",
                std::process::id(),
                shell_projection_core::now(),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    #[cfg(unix)]
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn fixture_driver() -> (Driver, Value) {
        let platform = if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Linux
        };
        let driver = Driver::new(
            Arc::new(shell_projection_core::transport::LocalTransport::new(
                silent_events(),
            )),
            platform,
            "local",
        )
        .unwrap();
        let info = driver
            .read
            .invoke(ReadOperation::Info, Value::Null)
            .unwrap()
            .json()
            .unwrap();
        (driver, info)
    }

    #[cfg(unix)]
    fn fixture_connection(fixture: &Fixture, block_history_attach: bool) -> (Server, Value) {
        let args = json!({"type":"local"});
        let id = profile_id(&args).unwrap();
        let store = History::open(&fixture.0).unwrap();
        if block_history_attach {
            // The history store can be opened, but the device path is not a directory.
            fs::create_dir(store.root()).unwrap();
            fs::write(store.root().join(&id), "fixture obstructs device directory").unwrap();
        }
        let mut server = Server {
            history: Some(Arc::new(store)),
            ..Server::default()
        };
        let (driver, info) = fixture_driver();
        let result = server.register_session(id, &args, driver, info, None, None);
        (server, result)
    }

    /// A reference kept from before a server restart must not be accepted by
    /// the next process: generations start from the wall clock, not from 1,
    /// and stay below 2^53 so a JavaScript client holds them exactly.
    #[cfg(unix)]
    #[test]
    fn session_generations_are_seeded_from_the_clock() {
        let before = shell_projection_core::now();
        let fixture = Fixture::new("generation-seed");
        let (server, first) = fixture_connection(&fixture, false);
        let generation = first["session"]["generation"].as_u64().unwrap();
        assert!(generation > before, "{generation} <= {before}");
        assert!(generation < 1 << 53, "{generation}");
        assert!(
            server
                .current(&serde_json::from_value(first["session"].clone()).unwrap())
                .is_ok()
        );
        let stale = SessionRef {
            id: first["session"]["id"].as_str().unwrap().into(),
            generation: 1,
        };
        assert!(server.current(&stale).is_err());
    }

    #[test]
    fn invalid_connection_numbers_are_rejected_before_connecting() {
        for (key, kind, maximum) in [
            ("port", "ssh", u16::MAX as u64),
            ("baudRate", "serial", u32::MAX as u64),
        ] {
            for value in [
                json!("2222"),
                json!(null),
                json!(true),
                json!(-1),
                json!(0),
                json!(1.5),
                json!(maximum + 1),
            ] {
                let mut args = json!({"type":kind,"host":"127.0.0.1","username":"fixture","path":"/nonexistent","fingerprint":"SHA256:test"});
                args[key] = value;
                let error = Server::default().call("session_connect", args).unwrap_err();
                assert!(
                    error.starts_with(&format!("INVALID_REQUEST: {key} must be an integer")),
                    "{error}"
                );
            }
        }
    }
    /// The local driver is macOS only; a connect elsewhere is refused with the
    /// desktop's message instead of building a Mac driver that cannot probe.
    #[test]
    fn local_sessions_are_refused_outside_macos() {
        assert_eq!(
            local_driver(false).err().as_deref(),
            Some("本機 driver 目前支援 macOS")
        );
        assert!(local_driver(true).is_ok());
    }
    #[test]
    fn invalid_device_envelope_identifies_the_missing_field() {
        let error = Server::default()
            .call(
                "device_read",
                json!({"session":{"id":"profile-test","generation":1},"operation":"files.list","input":"/"}),
            )
            .unwrap_err();
        assert!(error.contains("missing field `apiVersion`"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn active_connect_keeps_the_history_attachment_result() {
        for (enabled, label) in [(true, "history-on"), (false, "history-error")] {
            let fixture = Fixture::new(label);
            let (mut server, first) = fixture_connection(&fixture, !enabled);
            assert_eq!(first["history"]["enabled"], enabled);
            if enabled {
                assert_eq!(first["history"]["device"], first["session"]["id"]);
            } else {
                assert!(first["history"]["reason"].is_string());
            }
            let reused = server
                .call("session_connect", json!({"type":"local"}))
                .unwrap();
            assert_eq!(reused, first);
        }
    }

    #[cfg(unix)]
    #[test]
    fn operations_list_can_select_a_history_id_without_changing_builtin_queries() {
        let fixture = Fixture::new("history-discovery");
        let (mut server, connected) = fixture_connection(&fixture, false);
        let session = connected["session"].clone();
        let full = server
            .call("operations_list", json!({"session":session}))
            .unwrap();
        let version = full["history"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["descriptor"]["operation"] == "history.versions")
            .unwrap();
        let exact = server
            .call(
                "operations_list",
                json!({"session":session,"operation":"history.versions"}),
            )
            .unwrap();
        assert_eq!(exact["operations"], json!([]));
        assert_eq!(exact["history"], json!([version]));
        assert_eq!(exact["session"], session);
        assert_eq!(exact["limits"], full["limits"]);

        let builtin = server
            .call(
                "operations_list",
                json!({"session":session,"operation":"system.info"}),
            )
            .unwrap();
        let operations = builtin["operations"].as_array().unwrap();
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0]["descriptor"]["operation"], "system.info");
        assert_eq!(builtin["history"], full["history"]);
        assert!(
            server
                .call(
                    "operations_list",
                    json!({"session":session,"operation":"history.unknown"})
                )
                .unwrap_err()
                .starts_with("UNSUPPORTED_OPERATION:")
        );
    }

    #[cfg(unix)]
    #[test]
    fn restore_discovery_reports_unavailable_without_history_recording() {
        let fixture = Fixture::new("restore-discovery");
        let (mut server, connected) = fixture_connection(&fixture, false);
        let session = connected["session"].clone();
        let query =
            json!({"session":session,"operation":"history.restore","includeUnsupported":true});
        let supported = server.call("operations_list", query.clone()).unwrap();
        assert_eq!(supported["history"][0]["capability"]["supported"], true);

        // An attached store and ordinary file capabilities alone aren't enough.
        server.sessions[session["id"].as_str().unwrap()]
            .driver
            .write
            .set_interceptor(None);
        let detached = server.call("operations_list", query).unwrap();
        assert_eq!(detached["history"][0]["capability"]["supported"], false);
        assert!(
            detached["history"][0]["capability"]["reason"]
                .as_str()
                .unwrap()
                .contains("History recording is not attached")
        );
        let supported_only = server
            .call(
                "operations_list",
                json!({"session":session,"operation":"history.restore"}),
            )
            .unwrap();
        assert_eq!(supported_only["history"], json!([]));
        let snapshots = server
            .call(
                "operations_list",
                json!({"session":session,"operation":"history.snapshots"}),
            )
            .unwrap();
        assert_eq!(snapshots["history"][0]["capability"]["supported"], true);
    }

    #[cfg(unix)]
    #[test]
    fn files_transfer_distinguishes_skipped_and_completed_cuts() {
        let fixture = Fixture::new("transfer");
        let root = fixture.0.canonicalize().unwrap();
        let source = root.join("source");
        let destination = root.join("destination");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&destination).unwrap();
        let skipped = source.join("skipped.txt");
        let completed = source.join("completed.txt");
        fs::write(&skipped, "original skipped source").unwrap();
        fs::write(&completed, "new contents").unwrap();
        fs::write(destination.join("skipped.txt"), "existing destination").unwrap();

        let (driver, info) = fixture_driver();
        let mut server = Server::default();
        server.sessions.insert(
            "fixture".into(),
            Session {
                driver,
                generation: 1,
                info,
                fingerprint: None,
                recording: Err("Not attached in the transfer fixture".into()),
                gui_active: None,
            },
        );
        let reference = json!({"id":"fixture","generation":1});
        let outcome = server.call("files_transfer", json!({
            "source":reference, "destination":reference,
            "input":{"paths":[skipped,completed],"directory":destination,"conflict":"skip","cut":true},
        })).unwrap();
        assert_eq!(
            outcome,
            json!({"completed":true,"completedPaths":[completed],"skippedPaths":[skipped]})
        );
        assert_eq!(
            fs::read_to_string(&skipped).unwrap(),
            "original skipped source"
        );
        assert_eq!(
            fs::read_to_string(destination.join("skipped.txt")).unwrap(),
            "existing destination"
        );
        assert!(!completed.exists());
        assert_eq!(
            fs::read_to_string(destination.join("completed.txt")).unwrap(),
            "new contents"
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn reconnect_and_disconnect_recover_dead_sessions_without_retargeting() {
        let fixture = Fixture::new("reconnect");
        let mut server = Server {
            history: Some(Arc::new(History::open(&fixture.0).unwrap())),
            ..Server::default()
        };
        let first = server
            .call("session_connect", json!({"type":"local"}))
            .unwrap();
        let old: SessionRef = serde_json::from_value(first["session"].clone()).unwrap();
        server.sessions[&old.id].driver.disconnect();
        let listed = server.call("session_list", json!({})).unwrap();
        assert_eq!(listed[0]["state"], "disconnected");
        assert_eq!(
            listed[0]["capabilities"]["operations"]["files.read"]["supported"],
            false
        );
        let second = server
            .call("session_connect", json!({"type":"local"}))
            .unwrap();
        assert_ne!(
            first["session"]["generation"],
            second["session"]["generation"]
        );
        assert!(
            server
                .call("session_disconnect", json!({"session":old}))
                .is_err()
        );
        assert!(
            server
                .current(&serde_json::from_value(second["session"].clone()).unwrap())
                .is_ok()
        );
        server.sessions[&old.id].driver.disconnect();
        server
            .call("session_disconnect", json!({"session":second["session"]}))
            .unwrap();
        assert!(server.sessions.is_empty());
    }

    /// `device_write` refuses inputs only history restores may give: with
    /// `expectedSha256`, files.install would take the restore-only path that
    /// accepts a metadata-only signature, which the published contract
    /// refuses. Nothing reaches the device.
    #[test]
    #[cfg(target_os = "macos")]
    fn device_requests_cannot_carry_restore_only_inputs() {
        let root = std::env::temp_dir().join(format!(
            "sp-mcp-internal-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        std::fs::create_dir_all(root.join("history")).unwrap();
        let mut server = Server {
            history: Some(Arc::new(History::open(&root.join("history")).unwrap())),
            ..Server::default()
        };
        let connected = server
            .call("session_connect", json!({"type":"local"}))
            .unwrap();
        let file = root.join("a.txt").to_string_lossy().into_owned();
        let staged = root.join("staged").to_string_lossy().into_owned();
        std::fs::write(&staged, "staged\n").unwrap();
        let write = |server: &mut Server, operation: &str, input: Value| {
            server.call(
                "device_write",
                json!({"apiVersion":1,"session":connected["session"],"operation":operation,"input":input}),
            )
        };
        let error = write(
            &mut server,
            "files.install",
            json!({"from":staged,"to":file,"expected":null,"expectedSha256":"0".repeat(64)}),
        )
        .unwrap_err();
        assert_eq!(
            error,
            "INVALID_REQUEST: files.install 不接受欄位 expectedSha256"
        );
        let error = write(
            &mut server,
            "files.create",
            json!({"path":file,"content":"x","parents":[{"path":root,"type":"directory"}]}),
        )
        .unwrap_err();
        assert_eq!(ApiError::from(error).code, "INVALID_REQUEST");
        assert!(!std::path::Path::new(&file).exists(), "a refused write ran");
        assert!(std::path::Path::new(&staged).exists());
        // Published inputs still work.
        write(
            &mut server,
            "files.install",
            json!({"from":staged,"to":file,"expected":null}),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "staged\n");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A serial console that fell back (reboot, logout) and is taken over again
    /// is a new login: references from the previous one must stop working.
    #[test]
    #[cfg(target_os = "macos")]
    fn retaking_a_serial_console_after_a_logout_issues_a_fresh_generation() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let args = json!({"type":"serial","path":"/dev/test-console","baudRate":115200});
        let id = profile_id(&args).unwrap();
        let gui = Arc::new(AtomicBool::new(true));
        let mut server = Server {
            generation: 1,
            ..Server::default()
        };
        server.sessions.insert(
            id.clone(),
            Session {
                driver: Driver::macos().unwrap(),
                generation: 1,
                info: json!({}),
                fingerprint: None,
                recording: Err("Not attached in the serial fixture".into()),
                gui_active: Some({
                    let gui = gui.clone();
                    Arc::new(move || gui.load(Ordering::SeqCst))
                }),
            },
        );
        let reference = |generation: u64| -> SessionRef {
            serde_json::from_value(json!({"id":id,"generation":generation})).unwrap()
        };
        // GUI mode still holds the shell: connecting again changes nothing.
        let same = server.call("session_connect", args.clone()).unwrap();
        assert_eq!(same["session"]["generation"], 1);
        assert!(server.current(&reference(1)).is_ok());
        // The shell logged out; the console is taken over again.
        gui.store(false, Ordering::SeqCst);
        assert!(server.current(&reference(1)).is_err(), "the shell was lost");
        let fresh = server.call("session_connect", args).unwrap();
        // The takeover holds the new shell (the local stand-in transport does
        // not track GUI mode; a serial transport would now report it).
        gui.store(true, Ordering::SeqCst);
        let generation = fresh["session"]["generation"].as_u64().unwrap();
        assert_ne!(generation, 1, "the new login kept the old generation");
        assert!(server.current(&reference(1)).is_err());
        assert!(server.current(&reference(generation)).is_ok());
    }

    /// A serial console whose takeover works but whose probe fails.
    struct Console(Arc<std::sync::atomic::AtomicBool>);
    impl shell_projection_core::transport::Transport for Console {
        fn exec(
            &self,
            _: &str,
            _: shell_projection_core::transport::ExecOptions,
        ) -> Result<shell_projection_core::transport::CommandOutput> {
            Err("test: the probe failed".into())
        }
        fn connected(&self) -> bool {
            true
        }
        fn disconnect(&self) {}
        fn supports_gui_mode(&self) -> bool {
            true
        }
        fn gui_mode(&self, value: bool) -> Result<()> {
            self.0.store(value, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    /// A serial session whose shell was lost is listed as waiting for login,
    /// without the old shell's capabilities, as `current()` refuses it.
    #[test]
    fn session_list_shows_a_lost_serial_shell_as_waiting_for_login() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let gui = Arc::new(AtomicBool::new(true));
        let mut server = Server {
            generation: 1,
            ..Server::default()
        };
        server.sessions.insert(
            "profile-serial".into(),
            Session {
                driver: Driver::new(Arc::new(Console(gui.clone())), Platform::Linux, "serial")
                    .unwrap(),
                generation: 1,
                info: json!({"hostname":"login-1","home":"/root"}),
                fingerprint: None,
                recording: Err("Not attached in the serial fixture".into()),
                gui_active: Some({
                    let gui = gui.clone();
                    Arc::new(move || gui.load(Ordering::SeqCst))
                }),
            },
        );
        let listed = server.call("session_list", json!({})).unwrap();
        assert_eq!(listed[0]["state"], "connected");
        assert_eq!(
            listed[0]["capabilities"]["operations"]["files.read"]["supported"],
            true
        );
        // The shell logs out: the console waits for a login again.
        gui.store(false, Ordering::SeqCst);
        let listed = server.call("session_list", json!({})).unwrap();
        assert_eq!(listed[0]["state"], "serial-login");
        let operations = listed[0]["capabilities"]["operations"].as_object().unwrap();
        assert!(
            operations.values().all(|op| op["supported"] == false),
            "{operations:?}"
        );
        let reference: SessionRef = serde_json::from_value(listed[0]["session"].clone()).unwrap();
        assert!(server.current(&reference).is_err());
    }

    /// The previous login's references are stale as soon as its shell is
    /// lost, also when the takeover of the next shell succeeds but its probe
    /// fails (GUI mode then stays active, and a retry finds it held).
    #[test]
    fn a_lost_serial_login_is_stale_even_if_the_next_probe_fails() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let args = json!({"type":"serial","path":"/dev/test-console","baudRate":115200});
        let id = profile_id(&args).unwrap();
        // The shell of login 1 was lost: GUI mode is off.
        let gui = Arc::new(AtomicBool::new(false));
        let mut server = Server {
            generation: 1,
            ..Server::default()
        };
        server.sessions.insert(
            id.clone(),
            Session {
                driver: Driver::new(Arc::new(Console(gui.clone())), Platform::Linux, "serial")
                    .unwrap(),
                generation: 1,
                info: json!({"hostname":"login-1"}),
                fingerprint: None,
                recording: Err("Not attached in the serial fixture".into()),
                gui_active: Some({
                    let gui = gui.clone();
                    Arc::new(move || gui.load(Ordering::SeqCst))
                }),
            },
        );
        let login_1: SessionRef = serde_json::from_value(json!({"id":id,"generation":1})).unwrap();
        assert!(
            server
                .current(&login_1)
                .err()
                .is_some_and(|e| e.starts_with("STALE_SESSION:")),
            "a reference to a lost shell"
        );
        let mut reserved = None;
        for _ in 0..2 {
            let error = server.call("session_connect", args.clone()).unwrap_err();
            assert_eq!(error, "test: the probe failed");
            assert!(gui.load(Ordering::SeqCst), "the takeover stays active");
            assert!(server.current(&login_1).is_err(), "login 1 is still valid");
            assert_ne!(server.sessions[&id].generation, 1);
            // Nothing of login 1's probe is reported for the new shell.
            assert_eq!(server.sessions[&id].info, Value::Null);
            let list = server.list();
            let waiting = &list[0];
            assert_eq!(waiting["state"], "serial-login");
            assert_eq!(waiting["info"], Value::Null);
            assert_eq!(waiting["capabilities"]["limits"]["searchContent"], false);
            let generation = server.sessions[&id].generation;
            assert_eq!(*reserved.get_or_insert(generation), generation);
        }
    }
}

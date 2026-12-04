//! Transport-independent operation descriptions shared by desktop and MCP adapters.
//! JSON Schema describes payloads, not shell commands or transport credentials.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceKind {
    Read,
    Write,
    Session,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResultKind {
    Json,
    Bytes,
    Stream,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationDescriptor {
    pub operation: String,
    pub source: SourceKind,
    pub description: String,
    pub input_schema: Value,
    pub output_schema: Value,
    pub result_kind: ResultKind,
    pub examples: Vec<Value>,
    pub retry_guidance: String,
}
pub fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
pub(crate) fn output(properties: Value, required: &[&str]) -> Value {
    let mut schema = object(properties, required);
    schema["additionalProperties"] = json!(true);
    schema
}
pub fn session_schema() -> Value {
    object(
        json!({"id":{"type":"string","minLength":1},"generation":{"type":"integer","minimum":1}}),
        &["id", "generation"],
    )
}
pub(crate) fn descriptor(
    id: &str,
    source: SourceKind,
    description: &str,
    input: Value,
    result: Value,
    example: Value,
) -> OperationDescriptor {
    OperationDescriptor {
        operation:id.into(), source, description:description.into(), input_schema:input,
        output_schema:result, result_kind:ResultKind::Json, examples:vec![example],
        retry_guidance: match source {
            SourceKind::Read => "May read again using the same live session; results can change.",
            _ => "Do not automatically replay after failure. Inspect affected state and obtain fresh preconditions first."
        }.into(),
    }
}
pub fn builtins() -> Vec<OperationDescriptor> {
    use SourceKind::*;
    let path = json!({"type":"string","minLength":1,"pattern":"^/","description":"Absolute path on the selected session, not necessarily on the PC."});
    let string = json!({"type":"string"});
    let token = json!({"type":"string","minLength":1,"description":"Opaque token from the corresponding read operation. Never invent it."});
    let null = json!({"type":"null"});
    let file = output(
        json!({"path":path,"content":string,"version":token,"bytes":{"type":"integer","minimum":0}}),
        &["path", "content", "version", "bytes"],
    );
    let stat = output(
        json!({"path":path,"exists":{"type":"boolean"},"type":{"enum":["file","directory","link","special"]},"size":{"type":"integer","minimum":0},"mode":string,"modified":string,"signature":token,"sha256":{"type":"string","description":"Content SHA-256; only from a strong stat of a regular file, when computable."},"uid":string,"gid":string,"link":string,"strategy":{"enum":["native","shellFallback","hostEmulated"]},"precision":{"type":"object","description":"modified: seconds|unknown; signature: native|content|metadata; size and link: exact|unknown. Unknown fields are omitted, never invented."}}),
        &["path", "exists"],
    );
    let entry = output(
        json!({"path":path,"name":string,"type":{"enum":["file","directory","link","special","unknown"]},"hidden":{"type":"boolean"},"relative":string}),
        &["path", "name", "type"],
    );
    let listing = output(
        json!({"path":path,"entries":{"type":"array","items":entry},"fetchedAt":{"type":"integer"}}),
        &["path", "entries", "fetchedAt"],
    );
    let info = output(
        json!({"home":path,"hostname":string,"os":string,"user":string,"tools":{"type":"array","items":string},"strategies":{"type":"object","description":"Per-operation strategy chosen at probe time: native, shellFallback, hostEmulated or unsupported, with via, precision and reason."}}),
        &["home", "hostname", "os", "user", "tools"],
    );
    let mut operations = vec![
        descriptor(
            "system.info",
            Read,
            "Read device identity, home directory and available tools.",
            null.clone(),
            info.clone(),
            Value::Null,
        ),
        descriptor(
            "files.list",
            Read,
            "List immediate children. Pass a path string directly; use files.search to recurse.",
            path.clone(),
            listing.clone(),
            json!("/"),
        ),
        descriptor(
            "files.stat",
            Read,
            "Inspect one path, including existence and an opaque metadata signature. Does not follow symbolic links. Pass {path, strong: true} for a signature that changes with the content (needed for files.install over an existing file); on targets without stat this reads or hashes the file, so plain stats skip it and report precision.signature \"metadata\". Strong stats of regular files include sha256 when it could be computed.",
            json!({"oneOf":[path.clone(),object(json!({"path":path,"strong":{"type":"boolean","default":false}}),&["path"])]}),
            stat.clone(),
            json!("/tmp/example.txt"),
        ),
        descriptor(
            "files.read",
            Read,
            "Read a UTF-8 regular file, up to 1 MiB. Preserve the returned version for files.write.",
            path.clone(),
            file.clone(),
            json!("/tmp/example.txt"),
        ),
        descriptor(
            "files.search",
            Read,
            "Search one explicit session folder without following symbolic-link directories. Content mode requires limits.searchContent. Returns at most 2000 paths; inspect truncated and warning. When the capability strategy for content mode is hostEmulated, file contents are pulled and searched on the PC under a byte budget (limits.searchContentBytes; budget may only lower it) and the result carries a budget object.",
            object(
                json!({"root":path,"query":{"type":"string","minLength":1,"maxLength":512},"mode":{"enum":["name","content"]},"recursive":{"type":"boolean","default":true},"budget":{"type":"integer","minimum":1,"description":"Optional lower byte budget for PC-side content search."}}),
                &["root", "query", "mode"],
            ),
            output(
                json!({"path":path,"root":path,"query":string,"mode":{"enum":["name","content"]},"entries":listing["properties"]["entries"],"search":{"const":true},"truncated":{"type":"boolean"},"warning":string,"fetchedAt":{"type":"integer"}}),
                &[
                    "path",
                    "root",
                    "query",
                    "mode",
                    "entries",
                    "search",
                    "truncated",
                    "warning",
                    "fetchedAt",
                ],
            ),
            json!({"root":"/tmp","query":"config","mode":"name","recursive":true}),
        ),
        descriptor(
            "files.create",
            Write,
            "Create a new UTF-8 regular file without overwriting. Content is limited to 1 MiB.",
            object(json!({"path":path,"content":string}), &["path", "content"]),
            file.clone(),
            json!({"path":"/tmp/new-note.txt","content":"Hello\n"}),
        ),
        descriptor(
            "files.write",
            Write,
            "Replace a regular file only when its current content matches version from files.read. Refresh and resolve edits on conflict.",
            object(
                json!({"path":path,"content":string,"version":token}),
                &["path", "content", "version"],
            ),
            file,
            json!({"path":"/tmp/example.txt","content":"Updated\n","version":"<version returned by files.read>"}),
        ),
        descriptor(
            "files.mkdir",
            Write,
            "Create one directory; parent must exist and destination must not exist.",
            path.clone(),
            null.clone(),
            json!("/tmp/new-folder"),
        ),
        descriptor(
            "files.rename",
            Write,
            "Rename or move a path within this session without overwriting an existing destination.",
            object(json!({"from":path,"to":path}), &["from", "to"]),
            null.clone(),
            json!({"from":"/tmp/example.txt","to":"/tmp/renamed.txt"}),
        ),
        descriptor(
            "files.remove",
            Write,
            "Permanently remove a file or an empty directory. No trash or recursive removal. Inspect files.stat first; pass its signature of a regular file as expected to remove the file only while it is unchanged (re-tested in the removing command, CONFLICT otherwise).",
            object(
                json!({"path":path,"directory":{"type":"boolean"},"expected":{"type":["string","null"],"description":"Optional files.stat signature of a regular file (files only, not with directory: true)."}}),
                &["path", "directory"],
            ),
            null.clone(),
            json!({"path":"/tmp/example.txt","directory":false}),
        ),
        descriptor(
            "files.chmod",
            Write,
            "Set the mode (three octal digits, or four with setuid/setgid/sticky, as files.stat reports it) using a fresh signature from files.stat. Symlinks are rejected.",
            object(
                json!({"path":path,"mode":{"type":"string","pattern":"^[0-7]{3,4}$"},"signature":token}),
                &["path", "mode", "signature"],
            ),
            stat,
            json!({"path":"/tmp/example.txt","mode":"600","signature":"<signature returned by files.stat>"}),
        ),
        descriptor(
            "processes.list",
            Read,
            "List processes belonging to this device. Preserve each PID and startTime together before termination.",
            null.clone(),
            output(
                json!({"rows":{"type":"array","items":output(json!({"pid":{"type":"integer"},"ppid":{"type":"integer"},"name":string,"state":string,"startTime":token,"residentBytes":{"type":"integer"},"virtualBytes":{"type":"integer"}}),&["pid","ppid","name","state","startTime"])},"fetchedAt":{"type":"integer"},"memory":{"enum":["rss","vm"]}}),
                &["rows", "fetchedAt", "memory"],
            ),
            Value::Null,
        ),
        descriptor(
            "processes.terminate",
            Write,
            "Send SIGTERM only if the PID still has the startTime returned by processes.list.",
            object(
                json!({"pid":{"type":"integer","minimum":2},"startTime":token}),
                &["pid", "startTime"],
            ),
            null.clone(),
            json!({"pid":1234,"startTime":"<startTime returned by processes.list>"}),
        ),
        descriptor(
            "programs.run",
            Write,
            "Execute a non-interactive shell command on this session. May modify arbitrary state. Check code and stderr; a nonzero exit is a completed command, not an MCP transport failure.",
            object(
                json!({"cwd":path,"command":{"type":"string","minLength":1}}),
                &["cwd", "command"],
            ),
            output(
                json!({"stdout":string,"stderr":string,"code":{"type":"integer"},"finishedAt":{"type":"integer"}}),
                &["stdout", "stderr", "code", "finishedAt"],
            ),
            json!({"cwd":"/tmp","command":"printf 'hello\\n'"}),
        ),
        descriptor(
            "terminal.open",
            Session,
            "Open the desktop interactive PTY. Not available through stdio MCP; use programs.run for non-interactive commands.",
            null.clone(),
            json!({"type":"boolean"}),
            Value::Null,
        ),
        descriptor(
            "terminal.write",
            Session,
            "Send keyboard input to the desktop PTY. Input may execute commands.",
            string.clone(),
            null.clone(),
            json!("pwd\n"),
        ),
        descriptor(
            "terminal.resize",
            Session,
            "Resize the desktop PTY grid.",
            object(
                json!({"cols":{"type":"integer","minimum":1},"rows":{"type":"integer","minimum":1}}),
                &["cols", "rows"],
            ),
            null.clone(),
            json!({"cols":80,"rows":24}),
        ),
        descriptor(
            "serial.probe",
            Session,
            "Switch an authenticated serial shell into desktop GUI command mode (input null), or return to the console (input false). Answers with the session reference the transition registered: adopt it from here, not from a later device list, which may already show another client's next transition.",
            json!({"oneOf":[{"type":"null"},{"const":false}]}),
            output(
                json!({"session":session_schema(),"state":{"enum":["connected","serial-login"]},"info":{"oneOf":[info,{"type":"null"}]}}),
                &["session", "state", "info"],
            ),
            Value::Null,
        ),
        descriptor(
            "files.download",
            Read,
            "Read whole binary file bytes. MCP clients must use files_transfer instead.",
            path.clone(),
            json!({"description":"Raw bytes, not a JSON value."}),
            json!("/tmp/example.bin"),
        ),
        descriptor(
            "files.chunk",
            Read,
            "Internal transfer primitive. Read a 256 KiB binary block. MCP clients must use files_transfer instead.",
            object(
                json!({"path":path,"index":{"type":"integer","minimum":0,"maximum":262144}}),
                &["path", "index"],
            ),
            json!({"description":"Raw bytes, not a JSON value."}),
            json!({"path":"/tmp/example.bin","index":0}),
        ),
        descriptor(
            "files.append",
            Write,
            "Low-level transfer primitive: append base64 bytes only at the expected offset. Prefer files_transfer for verified transfers.",
            object(
                json!({"path":path,"offset":{"type":"integer","minimum":0},"data":{"type":"string","contentEncoding":"base64"}}),
                &["path", "offset", "data"],
            ),
            null.clone(),
            json!({"path":"/tmp/staged.bin","offset":0,"data":"aGVsbG8="}),
        ),
        descriptor(
            "files.install",
            Write,
            "Low-level transfer primitive: install a staged path using an expected destination signature from files.stat with strong: true, or null if absent. Metadata-only signatures are refused for overwrites. Prefer files_transfer.",
            object(
                json!({"from":path,"to":path,"expected":{"type":["string","null"]}}),
                &["from", "to", "expected"],
            ),
            null,
            json!({"from":"/tmp/staged.bin","to":"/tmp/final.bin","expected":null}),
        ),
    ];
    for op in &mut operations {
        if matches!(op.operation.as_str(), "files.download" | "files.chunk") {
            op.result_kind = ResultKind::Bytes;
        }
        if op.operation.starts_with("terminal.") {
            op.result_kind = ResultKind::Stream;
        }
        // With PC-side history attached, a write whose previous content could not
        // be stored still proceeds and reports historyWarning.
        let warning = json!({"type":"string","description":"Present when PC-side history could not store a state for this write. The device write itself succeeded."});
        if matches!(
            op.operation.as_str(),
            "files.rename" | "files.remove" | "files.install"
        ) {
            op.output_schema = json!({"oneOf":[{"type":"null"},output(json!({"historyWarning":warning}),&["historyWarning"])]});
        }
        if matches!(op.operation.as_str(), "files.write" | "files.create") {
            op.output_schema["properties"]["historyWarning"] = warning;
        }
    }
    operations
}
/// Refuse fields a public caller's `input` does not have in the operation's
/// published schema. Device writes also take inputs that only history restores
/// may give (`parents`, `expectedSha256`): the restore code calls the driver
/// directly, while every public request (desktop or web `device-request`, MCP
/// `device_read`/`device_write`) passes this check first, so those inputs are
/// unreachable from outside. Only object inputs are checked; the shape and
/// values are validated by the operation itself.
pub fn check_public_input(operation: &str, input: &Value) -> crate::Result<()> {
    let Some(fields) = input.as_object() else {
        return Ok(());
    };
    let Some(op) = builtins().into_iter().find(|op| op.operation == operation) else {
        return Ok(());
    };
    let schema = &op.input_schema;
    let variants: Vec<&serde_json::Map<String, Value>> = match schema["oneOf"].as_array() {
        Some(variants) => variants.iter().collect(),
        None => vec![schema],
    }
    .into_iter()
    .filter(|variant| variant["type"] == "object")
    .filter_map(|variant| variant["properties"].as_object())
    .collect();
    if variants.is_empty()
        || variants
            .iter()
            .any(|declared| fields.keys().all(|key| declared.contains_key(key)))
    {
        return Ok(());
    }
    let undeclared = fields
        .keys()
        .find(|key| !variants.iter().any(|declared| declared.contains_key(*key)))
        .or_else(|| fields.keys().find(|key| !variants[0].contains_key(*key)))
        .map(String::as_str)
        .unwrap_or_default();
    Err(format!(
        "INVALID_REQUEST: {operation} 不接受欄位 {undeclared}"
    ))
}
#[derive(Debug, Clone, Copy)]
pub enum Surface {
    Desktop,
    Mcp,
}
pub fn surface_reason(op: &OperationDescriptor, surface: Surface) -> Option<&'static str> {
    match surface {
        Surface::Mcp if op.source == SourceKind::Session => Some(
            "Interactive session operations belong to the desktop. Use programs.run for non-interactive commands.",
        ),
        Surface::Mcp if op.result_kind == ResultKind::Bytes => {
            Some("This adapter does not return binary bytes. Use files_transfer.")
        }
        Surface::Desktop
            if matches!(
                op.operation.as_str(),
                "files.chunk" | "files.append" | "files.install"
            ) =>
        {
            Some("Use device-job-start for file transfers.")
        }
        _ => None,
    }
}
pub fn capabilities(driver: &crate::target::Driver, info: &Value, surface: Surface) -> Value {
    let mut result = driver.capabilities(info);
    for op in builtins() {
        if let Some(reason) = surface_reason(&op, surface) {
            result["operations"][&op.operation] =
                json!({"supported":false,"reason":reason,"strategy":"unsupported"});
        }
    }
    if !driver.transport.connected() {
        for capability in result["operations"]
            .as_object_mut()
            .into_iter()
            .flat_map(|ops| ops.values_mut())
        {
            *capability = json!({"supported":false,"reason":"Session is disconnected. Reconnect and obtain a fresh session reference.","strategy":"unsupported"});
        }
    }
    result
}
pub fn discover(
    driver: &crate::target::Driver,
    info: &Value,
    surface: Surface,
    include_unsupported: bool,
) -> Value {
    let caps = capabilities(driver, info, surface);
    let operations:Vec<_>=builtins().into_iter().filter_map(|op| {
        let capability=caps["operations"][&op.operation].clone();
        if !include_unsupported && capability["supported"] != true { return None; }
        Some(json!({"descriptor":op,"capability":if capability.is_null(){json!({"supported":false,"reason":"Not implemented by this session.","strategy":"unsupported"})}else{capability}}))
    }).collect();
    json!({"apiVersion":crate::api::VERSION,"operations":operations,"limits":caps["limits"]})
}
pub fn request_schema(source: SourceKind) -> Value {
    let operations: Vec<_> = builtins()
        .into_iter()
        .filter(|op| op.source == source && surface_reason(op, Surface::Mcp).is_none())
        .collect();
    let ids: Vec<_> = operations.iter().map(|op| op.operation.clone()).collect();
    let mut schema = object(
        json!({"apiVersion":{"const":crate::api::VERSION,"type":"integer"},"session":session_schema(),"operation":{"type":"string","enum":ids},"input":{}}),
        &["apiVersion", "session", "operation", "input"],
    );
    schema["oneOf"]=json!(operations.iter().map(|op|json!({"properties":{"operation":{"const":op.operation},"input":op.input_schema}})).collect::<Vec<_>>());
    schema
}

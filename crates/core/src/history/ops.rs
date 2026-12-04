//! History operations: catalog descriptors, dispatch, snapshots, diff and restore.
//!
//! History lives on the PC, so these operations are addressed by a stable device
//! id rather than a live session. Operations that must touch the device
//! (snapshot creation, diff against current content, restore) additionally take
//! a live session reference whose id is the device id.
use super::{Ancestor, History, Skipped, Snapshot, SnapshotFile, State, Version, hook, sha256};
use crate::{
    Result,
    api::{SessionRef, require},
    file_jobs::potential_path_key,
    file_ops::{CHUNK, canonical_mode},
    operation_catalog::{OperationDescriptor, SourceKind, descriptor, object, output},
    operations::{ReadOperation as R, ReadOutput, WriteOperation as W},
    path_identity::{PathRelation, relations},
    target::{Driver, MAX_FILE, absolute_path, join, parent},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use similar::TextDiffConfig;
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    time::Duration,
};

/// Envelope for `history_read` / `history_write`. Exactly one device is
/// addressed: `device`, or the id of `session` (whose generation is checked by
/// the adapter when the operation needs the device).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryRequest {
    pub api_version: u32,
    pub operation: String,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub session: Option<SessionRef>,
    #[serde(default)]
    pub input: Value,
}
impl HistoryRequest {
    pub fn device(&self) -> Result<Option<String>> {
        match (&self.device, &self.session) {
            (Some(d), Some(s)) if *d != s.id => {
                Err("INVALID_REQUEST: device and session.id address different devices".into())
            }
            (Some(d), _) => Ok(Some(d.clone())),
            (None, Some(s)) => Ok(Some(s.id.clone())),
            (None, None) => Ok(None),
        }
    }
}

/// When an operation needs a live session.
#[derive(Clone, Copy, PartialEq)]
enum Needs {
    NoDevice,
    Device,
    /// Only when one side of a diff is `{"current": true}`.
    SessionForCurrent,
    Session,
}
fn needs(operation: &str) -> Option<Needs> {
    Some(match operation {
        "history.devices" => Needs::NoDevice,
        "history.files"
        | "history.versions"
        | "history.get"
        | "history.snapshots"
        | "history.snapshot.get"
        | "history.snapshot.delete" => Needs::Device,
        "history.diff" => Needs::SessionForCurrent,
        "history.snapshot.create" | "history.restore" => Needs::Session,
        _ => return None,
    })
}
/// Device operations a session must support for each session-bound operation.
fn device_requirements(operation: &str) -> &'static [&'static str] {
    match operation {
        "history.snapshot.create" | "history.diff" => {
            &["files.stat", "files.list", "files.download"]
        }
        // Binary content is staged with append and committed with install.
        "history.restore" => &[
            "files.stat",
            "files.download",
            "files.write",
            "files.create",
            "files.remove",
            "files.chmod",
            "files.append",
            "files.install",
        ],
        _ => &[],
    }
}

pub fn descriptors() -> Vec<OperationDescriptor> {
    use SourceKind::*;
    let path = json!({"type":"string","minLength":1,"pattern":"^/","description":"Absolute path on the device."});
    let id = json!({"type":"string","minLength":2,"maxLength":64});
    let string = json!({"type":"string"});
    let version = output(
        json!({"id":id,"device":string,"path":path,"phase":{"enum":["before","after"]},"state":{"enum":["present","absent","skipped"]},"size":{"type":["integer","null"]},"mode":{"type":["string","null"]},"sha256":{"type":["string","null"]},"timestamp":{"type":"integer"},"operation":string,"change":string,"outcome":{"enum":["pending","completed","failed"]},"cause":string,"reason":string,"error":string}),
        &[
            "id",
            "device",
            "path",
            "phase",
            "state",
            "timestamp",
            "operation",
            "change",
            "outcome",
        ],
    );
    let reference = json!({"oneOf":[
        object(json!({"version":id}),&["version"]),
        object(json!({"snapshot":id}),&["snapshot"]),
        object(json!({"current":{"const":true}}),&["current"]),
    ]});
    let per_path = output(
        json!({"path":path,"outcome":{"enum":["restored","deleted","unchanged","partial","failed"],"description":"partial: content restored but the recorded mode could not be applied (see error)."},"error":{"type":"object"},"historyWarning":string,"before":string,"after":string}),
        &["path", "outcome"],
    );
    let empty = object(json!({}), &[]);
    vec![
        descriptor(
            "history.devices",
            Read,
            "List devices that have PC-side history. Needs no device or session.",
            json!({"type":["null","object"]}),
            json!({"type":"array","items":output(json!({"device":string,"identity":{},"versions":{"type":"integer"},"snapshots":{"type":"integer"},"bytes":{"type":"integer"}}),&["device"])}),
            Value::Null,
        ),
        descriptor(
            "history.files",
            Read,
            "List paths with recorded history for one device, newest change first. PC-side; no connection needed.",
            empty.clone(),
            output(
                json!({"files":{"type":"array","items":output(json!({"path":path,"versions":{"type":"integer"},"latest":version}),&["path","versions","latest"])}}),
                &["files"],
            ),
            json!({}),
        ),
        descriptor(
            "history.versions",
            Read,
            "List recorded versions of one file, newest first. Each write records a before and (on success) an after state; absent means the file did not exist; skipped means content was not stored. PC-side.",
            object(json!({"path":path}), &["path"]),
            output(
                json!({"path":path,"versions":{"type":"array","items":version}}),
                &["path", "versions"],
            ),
            json!({"path":"/etc/config/network"}),
        ),
        descriptor(
            "history.get",
            Read,
            "Read one recorded version and its content. Text is returned as UTF-8; other content as base64. PC-side.",
            object(json!({"version":id}), &["version"]),
            output(
                json!({"version":version,"encoding":{"enum":["utf8","base64"]},"content":{"type":["string","null"]}}),
                &["version", "encoding", "content"],
            ),
            json!({"version":"<id from history.versions>"}),
        ),
        descriptor(
            "history.snapshots",
            Read,
            "List snapshots of one device (without file lists). PC-side.",
            empty.clone(),
            output(json!({"snapshots":{"type":"array"}}), &["snapshots"]),
            json!({}),
        ),
        descriptor(
            "history.snapshot.get",
            Read,
            "Read one snapshot manifest: files with sizes, modes and sha256, plus skipped paths and reasons. PC-side.",
            object(json!({"snapshot":id}), &["snapshot"]),
            output(
                json!({"id":id,"name":string,"roots":{"type":"array"},"files":{"type":"array"},"skipped":{"type":"array"},"truncated":{"type":"boolean"}}),
                &["id", "files", "skipped"],
            ),
            json!({"snapshot":"<id from history.snapshots>"}),
        ),
        descriptor(
            "history.diff",
            Read,
            "Compare on the PC: version vs version, version vs current device content, snapshot vs snapshot, or snapshot vs current device state. A side {current: true} requires a live session. Text files get a unified diff; binary files report changed or unchanged only.",
            object(
                json!({"from":reference,"to":reference,"paths":{"type":"array","items":path,"description":"Optional filter for snapshot diffs."},"context":{"type":"integer","minimum":0,"maximum":20,"default":3}}),
                &["from", "to"],
            ),
            output(
                json!({"files":{"type":"array","items":output(json!({"path":path,"status":{"enum":["unchanged","changed","added","removed","unknown"]},"binary":{"type":"boolean"},"diff":string,"truncated":{"type":"boolean"},"currentSha256":{"type":["string","null"],"description":"Current device content hash for added, changed and removed files when one side is current; pass it as the restore precondition."}}),&["path","status"])},"added":{"type":"array"},"removed":{"type":"array"},"changed":{"type":"array"},"unchanged":{"type":"integer"},"skipped":{"type":"array"}}),
                &["files"],
            ),
            json!({"from":{"version":"<id>"},"to":{"current":true}}),
        ),
        descriptor(
            "history.snapshot.create",
            Write,
            "Capture regular files under explicit paths or directory trees of a live session into a named PC-side snapshot. Symbolic links are not followed and, like special files and oversized files, are recorded as skipped with a reason. Writes only to the PC.",
            object(
                json!({"roots":{"type":"array","minItems":1,"maxItems":64,"items":path},"name":{"type":"string","maxLength":200},"maxFiles":{"type":"integer","minimum":1},"maxBytes":{"type":"integer","minimum":1}}),
                &["roots"],
            ),
            output(
                json!({"id":id,"name":string,"files":{"type":"integer"},"skipped":{"type":"array"},"totalBytes":{"type":"integer"},"truncated":{"type":"boolean"}}),
                &["id", "files", "skipped", "totalBytes", "truncated"],
            ),
            json!({"roots":["/etc/config"],"name":"before upgrade"}),
        ),
        descriptor(
            "history.restore",
            Write,
            "Restore a recorded file version, or selected paths (default: every captured file) from a snapshot, to a live session through the verified write path. Restoring an absent state deletes the file. The restore is itself recorded, so it can be undone by restoring its before version. Optional expected maps path to the current sha256 (or null for absent) obtained from history.diff (currentSha256); mismatches are CONFLICT for that path. Deleting a file added since a snapshot requires its expected hash. Paths below anything the snapshot skipped are not covered and are never touched. Never replay automatically.",
            json!({"oneOf":[
                object(json!({"version":id,"expected":{"type":"object"}}),&["version"]),
                object(json!({"snapshot":id,"paths":{"type":"array","items":path},"expected":{"type":"object"}}),&["snapshot"]),
            ]}),
            output(
                json!({"results":{"type":"array","items":per_path}}),
                &["results"],
            ),
            json!({"version":"<id from history.versions>"}),
        ),
        descriptor(
            "history.snapshot.delete",
            Write,
            "Delete one snapshot manifest from the PC. Blobs still referenced by versions are kept. Device files are untouched.",
            object(json!({"snapshot":id}), &["snapshot"]),
            json!({"type":"null"}),
            json!({"snapshot":"<id>"}),
        ),
    ]
}

/// History descriptors with their session requirement and, when device
/// capabilities are supplied, availability for that session.
pub fn operations(capabilities: Option<&Value>) -> Value {
    operations_with_recording(capabilities, None)
}

/// Discover what this session can actually do, including the recorder that
/// makes a restore undoable.
pub fn operations_for_session(driver: &Driver, info: &Value) -> Value {
    operations_with_recording(
        Some(&driver.capabilities(info)),
        Some(driver.write.intercepted()),
    )
}

fn operations_with_recording(
    capabilities: Option<&Value>,
    recording_attached: Option<bool>,
) -> Value {
    json!(descriptors().into_iter().map(|op| {
        let needs = needs(&op.operation).unwrap_or(Needs::Device);
        let requires = match needs {
            Needs::NoDevice => "none",
            Needs::Device => "device",
            Needs::SessionForCurrent => "sessionForCurrent",
            Needs::Session => "session",
        };
        let capability = match (op.operation.as_str(), recording_attached, capabilities) {
            ("history.restore", Some(false), _) => json!({
                "supported":false,
                "reason":DETACHED.strip_prefix("INVALID_REQUEST: ").unwrap_or(DETACHED),
            }),
            (_, _, Some(caps)) if needs != Needs::NoDevice && needs != Needs::Device => {
                match device_requirements(&op.operation).iter().find(|r| caps["operations"][**r]["supported"] != true) {
                    Some(missing) => json!({"supported":false,"reason":format!("Session does not support {missing}")}),
                    None => json!({"supported":true,"reason":null}),
                }
            }
            _ => json!({"supported":true,"reason":null}),
        };
        json!({"descriptor":op,"requires":requires,"capability":capability})
    }).collect::<Vec<_>>())
}

pub fn request_schema(source: SourceKind) -> Value {
    let operations: Vec<_> = descriptors()
        .into_iter()
        .filter(|op| op.source == source)
        .collect();
    let ids: Vec<_> = operations.iter().map(|op| op.operation.clone()).collect();
    let mut schema = object(
        json!({"apiVersion":{"const":crate::api::VERSION,"type":"integer"},"operation":{"type":"string","enum":ids},"device":{"type":"string","description":"Stable device id (session id, e.g. profile-<hash>). PC-side operations need only this."},"session":crate::operation_catalog::session_schema(),"input":{}}),
        &["apiVersion", "operation"],
    );
    schema["oneOf"] = json!(operations.iter().map(|op| json!({"properties":{"operation":{"const":op.operation},"input":op.input_schema}})).collect::<Vec<_>>());
    schema
}

fn parse<T: for<'de> Deserialize<'de>>(input: Value) -> Result<T> {
    let input = if input.is_null() { json!({}) } else { input };
    serde_json::from_value(input).map_err(|e| format!("INVALID_REQUEST: {e}"))
}

/// Execute one history operation. `source` enforces read/write separation.
/// `driver` must be the live session's driver whose id equals `device` (the
/// adapter checks the generation); it is required only where documented.
pub fn dispatch(
    history: &History,
    source: SourceKind,
    operation: &str,
    device: Option<&str>,
    driver: Option<&Driver>,
    input: Value,
) -> Result<Value> {
    let descriptor = descriptors()
        .into_iter()
        .find(|op| op.operation == operation)
        .ok_or("UNSUPPORTED_OPERATION: Unknown history operation")?;
    if descriptor.source != source {
        return Err(format!(
            "UNSUPPORTED_OPERATION: {operation} does not belong to the history {} source",
            if source == SourceKind::Read {
                "read"
            } else {
                "write"
            }
        ));
    }
    let needs = needs(operation).unwrap_or(Needs::Device);
    if needs == Needs::NoDevice {
        return Ok(json!(history.devices()?));
    }
    let device = device.ok_or("INVALID_REQUEST: Supply device or session")?;
    let session = |name: &str| -> Result<&Driver> {
        let driver = driver.ok_or_else(|| {
            format!("INVALID_REQUEST: {name} needs a live session reference for this device")
        })?;
        let info = driver.read.invoke(R::Info, Value::Null)?.json()?;
        let caps = driver.capabilities(&info);
        for required in device_requirements(operation) {
            require(&caps, required)?;
        }
        Ok(driver)
    };
    match operation {
        "history.files" => {
            parse::<Map<String, Value>>(input)?;
            let mut files: BTreeMap<String, (usize, Version)> = BTreeMap::new();
            for version in history.versions(device)? {
                let entry = files
                    .entry(version.path.clone())
                    .or_insert((0, version.clone()));
                entry.0 += 1;
                entry.1 = version;
            }
            let mut files: Vec<_> = files
                .into_iter()
                .map(|(path, (n, latest))| json!({"path":path,"versions":n,"latest":latest}))
                .collect();
            files.sort_by(|a, b| b["latest"]["id"].as_str().cmp(&a["latest"]["id"].as_str()));
            Ok(json!({ "files": files }))
        }
        "history.versions" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                path: String,
            }
            let path = absolute_path(&parse::<Input>(input)?.path)?;
            let mut versions: Vec<_> = history
                .versions(device)?
                .into_iter()
                .filter(|v| v.path == path)
                .collect();
            versions.reverse();
            Ok(json!({"path":path,"versions":versions}))
        }
        "history.get" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                version: String,
            }
            let (version, bytes) =
                history.version_content(device, &parse::<Input>(input)?.version)?;
            let (encoding, content) = match bytes {
                Some(bytes) => match text(&bytes) {
                    Some(text) => ("utf8", json!(text)),
                    None => ("base64", json!(STANDARD.encode(&bytes))),
                },
                None => ("utf8", Value::Null),
            };
            Ok(json!({"version":version,"encoding":encoding,"content":content}))
        }
        "history.snapshots" => {
            parse::<Map<String, Value>>(input)?;
            Ok(
                json!({"snapshots": history.snapshots(device)?.into_iter().map(|s| json!({"id":s.id,"name":s.name,"createdAt":s.created_at,"roots":s.roots,"files":s.files.len(),"skipped":s.skipped.len(),"totalBytes":s.total_bytes,"truncated":s.truncated})).collect::<Vec<_>>()}),
            )
        }
        "history.snapshot.get" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                snapshot: String,
            }
            Ok(json!(
                history.snapshot(device, &parse::<Input>(input)?.snapshot)?
            ))
        }
        "history.snapshot.delete" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                snapshot: String,
            }
            history.delete_snapshot(device, &parse::<Input>(input)?.snapshot)?;
            Ok(Value::Null)
        }
        "history.diff" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                from: Ref,
                to: Ref,
                #[serde(default)]
                paths: Option<Vec<String>>,
                #[serde(default)]
                context: Option<usize>,
            }
            let input: Input = parse(input)?;
            let driver = if matches!(input.from, Ref::Current { .. })
                || matches!(input.to, Ref::Current { .. })
            {
                Some(session(operation)?)
            } else {
                None
            };
            let filter = input
                .paths
                .map(|p| {
                    p.iter()
                        .map(|p| absolute_path(p))
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?;
            diff(
                history,
                device,
                driver,
                &input.from,
                &input.to,
                filter.as_deref(),
                input.context.unwrap_or(3).min(20),
            )
        }
        "history.snapshot.create" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Input {
                roots: Vec<String>,
                #[serde(default)]
                name: Option<String>,
                #[serde(default)]
                max_files: Option<usize>,
                #[serde(default)]
                max_bytes: Option<u64>,
            }
            let input: Input = parse(input)?;
            let driver = session(operation)?;
            if input.roots.is_empty() || input.roots.len() > 64 {
                return Err("INVALID_REQUEST: roots must contain 1–64 paths".into());
            }
            let name = input.name.unwrap_or_default();
            if name.len() > 200 || name.contains('\0') {
                return Err("INVALID_REQUEST: name is limited to 200 bytes".into());
            }
            create_snapshot(
                history,
                device,
                driver,
                &name,
                &input.roots,
                input
                    .max_files
                    .unwrap_or(history.config.snapshot_max_files)
                    .min(history.config.snapshot_max_files),
                input
                    .max_bytes
                    .unwrap_or(history.config.snapshot_max_bytes)
                    .min(history.config.snapshot_max_bytes),
            )
        }
        "history.restore" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                #[serde(default)]
                version: Option<String>,
                #[serde(default)]
                snapshot: Option<String>,
                #[serde(default)]
                paths: Option<Vec<String>>,
                #[serde(default)]
                expected: Map<String, Value>,
            }
            let input: Input = parse(input)?;
            let targets = match (input.version, input.snapshot) {
                (Some(id), None) if input.paths.is_none() => {
                    let version = history.version(device, &id)?;
                    // Before this was recorded as "skipped", a create or
                    // install that failed (the path existed) left an inferred
                    // "absent": restoring it would delete that file.
                    let refuse = (version.state == State::Absent
                        && version.outcome != super::Outcome::Completed)
                        .then(|| format!(
                            "INVALID_REQUEST: {} was not observed absent: this state belongs to a write that did not complete, so restoring it could delete a file that existed",
                            version.path
                        ));
                    vec![Target {
                        path: version.path,
                        state: version.state,
                        sha: version.sha256,
                        mode: version.mode,
                        cause: format!("history.restore:{id}"),
                        require_expected: false,
                        refuse,
                        alias_checks: Vec::new(),
                        root: None,
                        ancestors: Default::default(),
                    }]
                }
                (None, Some(id)) => snapshot_targets(&history.snapshot(device, &id)?, input.paths)?,
                _ => {
                    return Err(
                        "INVALID_REQUEST: Supply version, or snapshot with optional paths".into(),
                    );
                }
            };
            let mut expected = BTreeMap::new();
            for (path, value) in input.expected {
                if !(value.is_null() || value.as_str().is_some_and(super::valid_sha)) {
                    return Err(
                        "INVALID_REQUEST: expected values are sha256 strings or null".into(),
                    );
                }
                expected.insert(absolute_path(&path)?, value);
            }
            restore(history, device, session(operation)?, targets, &expected)
        }
        _ => Err("UNSUPPORTED_OPERATION: Unknown history operation".into()),
    }
}

fn text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

// ---------- device state ----------

/// Largest file read from the device for comparison or restore checks.
const READ_LIMIT: u64 = 16 * 1024 * 1024;
/// The current device side of a diff of `path`.
fn current_side(driver: &Driver, path: &str) -> Result<Side> {
    let stat = driver.read.invoke(R::Stat, json!(path))?.json()?;
    let kind = stat["type"].as_str().unwrap_or("");
    Ok(if stat["exists"] != true {
        Side::Absent
    } else if kind != "file" {
        Side::Unknown(format!("current path is a {kind}"))
    } else if stat["size"].as_u64().unwrap_or(0) <= READ_LIMIT {
        Side::Content(Arc::new(
            driver.read.invoke(R::Download, json!(path))?.bytes()?,
        ))
    } else {
        Side::Unknown("current file is too large to compare".into())
    })
}

// ---------- snapshots ----------

/// (path, size, mode, content)
type WalkedFile = (String, u64, Option<String>, Arc<Vec<u8>>);
const ENTRY_LIMIT: &str = "entry limit reached (20000)";
/// Skip reason of a walk root that does not exist: nothing is at or below it.
const ABSENT: &str = "does not exist";
struct Walked {
    files: Vec<WalkedFile>,
    directories: HashSet<String>,
    skipped: Vec<Skipped>,
    truncated: bool,
    /// Paths still pending when the entry limit stopped the walk: nothing at
    /// or below them was visited.
    unvisited: Vec<String>,
}
/// Walk regular files under `roots` without following symbolic links, reading
/// their content.
fn walk(
    driver: &Driver,
    roots: &[String],
    max_files: usize,
    max_bytes: u64,
    max_file_bytes: u64,
) -> Result<Walked> {
    let mut walked = Walked {
        files: Vec::new(),
        directories: HashSet::new(),
        skipped: Vec::new(),
        truncated: false,
        unvisited: Vec::new(),
    };
    let mut total = 0u64;
    let mut visited = HashSet::new();
    let mut pending: Vec<(String, Option<String>)> = roots
        .iter()
        .rev()
        .map(|r| absolute_path(r).map(|p| (p, None)))
        .collect::<Result<_>>()?;
    let skip = |walked: &mut Walked, path: &str, reason: &str| {
        walked.skipped.push(Skipped {
            path: path.into(),
            reason: reason.into(),
        })
    };
    while let Some((path, listed)) = pending.pop() {
        // Explicit roots may repeat or overlap. Capture each entry only
        // once so repeated paths cannot consume the file or byte budgets.
        if !visited.insert(path.clone()) {
            continue;
        }
        if visited.len() > 20_000 {
            walked.truncated = true;
            skip(&mut walked, &path, ENTRY_LIMIT);
            walked.unvisited = pending
                .drain(..)
                .map(|(p, _)| p)
                .filter(|p| !visited.contains(p))
                .collect();
            break;
        }
        // Children use the type from their directory listing; roots are stat'ed.
        let stat = if listed.as_deref() == Some("directory") {
            None
        } else {
            match driver
                .read
                .invoke(R::Stat, json!(path))
                .and_then(ReadOutput::json)
            {
                Ok(stat) => Some(stat),
                Err(error) => {
                    skip(&mut walked, &path, &format!("stat failed: {error}"));
                    continue;
                }
            }
        };
        let kind = match &stat {
            None => "directory".to_owned(),
            Some(stat) if stat["exists"] != true => {
                skip(&mut walked, &path, ABSENT);
                continue;
            }
            Some(stat) => stat["type"].as_str().unwrap_or("special").to_owned(),
        };
        match kind.as_str() {
            "link" => skip(&mut walked, &path, "symbolic link (not followed)"),
            "directory" => match driver
                .read
                .invoke(R::List, json!(path))
                .and_then(ReadOutput::json)
            {
                Ok(listing) => {
                    walked.directories.insert(path);
                    let mut children: Vec<_> = listing["entries"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|e| {
                            Some((
                                e["path"].as_str()?.to_owned(),
                                e["type"].as_str().map(str::to_owned),
                            ))
                        })
                        .collect();
                    children.sort();
                    pending.extend(children.into_iter().rev());
                }
                Err(error) => skip(&mut walked, &path, &format!("list failed: {error}")),
            },
            "file" => {
                let stat = stat.unwrap_or_default();
                let size = stat["size"].as_u64().unwrap_or(0);
                if walked.files.len() >= max_files {
                    walked.truncated = true;
                    skip(
                        &mut walked,
                        &path,
                        &format!("maxFiles reached ({max_files})"),
                    );
                    continue;
                }
                if size > max_file_bytes {
                    skip(&mut walked, &path, &super::too_large(max_file_bytes));
                    continue;
                }
                if total + size > max_bytes {
                    walked.truncated = true;
                    skip(
                        &mut walked,
                        &path,
                        &format!("maxBytes reached ({max_bytes} bytes)"),
                    );
                    continue;
                }
                let bytes = match driver
                    .read
                    .invoke(R::Download, json!(path))
                    .and_then(ReadOutput::bytes)
                {
                    Ok(bytes) if bytes.len() as u64 <= max_file_bytes => Arc::new(bytes),
                    Ok(_) => {
                        skip(&mut walked, &path, "grew beyond maxFileBytes while reading");
                        continue;
                    }
                    Err(error) => {
                        skip(&mut walked, &path, &format!("read failed: {error}"));
                        continue;
                    }
                };
                // The stat size is only a forecast (a file can grow, /proc
                // files report 0): the cap holds for the bytes actually read.
                let size = bytes.len() as u64;
                if total + size > max_bytes {
                    walked.truncated = true;
                    skip(
                        &mut walked,
                        &path,
                        &format!("maxBytes reached ({max_bytes} bytes)"),
                    );
                    continue;
                }
                total += size;
                walked
                    .files
                    .push((path, size, stat["mode"].as_str().map(str::to_owned), bytes));
            }
            _ => skip(&mut walked, &path, "not a regular file"),
        }
    }
    walked.files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(walked)
}

/// The directories above `path`, outermost first, without `/`.
fn directories_above(path: &str) -> Vec<String> {
    let names: Vec<&str> = path.split('/').filter(|n| !n.is_empty()).collect();
    (1..names.len())
        .map(|n| format!("/{}", names[..n].join("/")))
        .collect()
}
/// What each directory above `roots` is now, where it is not a plain
/// directory. One that cannot be examined is not recorded, so a restore
/// requires it to be a directory.
fn capture_ancestors(driver: &Driver, roots: &[String]) -> Vec<Ancestor> {
    let mut ancestors: Vec<Ancestor> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in roots.iter().flat_map(|root| directories_above(root)) {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let Ok(stat) = driver
            .read
            .invoke(R::Stat, json!(dir))
            .and_then(ReadOutput::json)
        else {
            continue;
        };
        if stat["exists"] == true && stat["type"] != "directory" {
            ancestors.push(Ancestor {
                kind: stat["type"].as_str().unwrap_or("special").to_owned(),
                link: link_target(&stat),
                path: dir,
            });
        }
    }
    ancestors
}
/// The target of a link from its `files.stat`, when the device read it.
fn link_target(stat: &Value) -> Option<String> {
    if stat["type"] != "link" {
        return None;
    }
    let link = stat["link"].as_str().filter(|l| !l.is_empty());
    link.map(str::to_owned)
}

fn create_snapshot(
    history: &History,
    device: &str,
    driver: &Driver,
    name: &str,
    roots: &[String],
    max_files: usize,
    max_bytes: u64,
) -> Result<Value> {
    let roots: Vec<String> = roots
        .iter()
        .map(|r| absolute_path(r))
        .collect::<Result<_>>()?;
    let ancestors = capture_ancestors(driver, &roots);
    let walked = walk(
        driver,
        &roots,
        max_files,
        max_bytes,
        history.config.max_file_bytes,
    )?;
    let mut blobs = Vec::new();
    let mut files = Vec::new();
    for (path, size, mode, bytes) in walked.files {
        files.push(SnapshotFile {
            path,
            size,
            mode,
            sha256: sha256(&bytes),
        });
        blobs.push(bytes);
    }
    let snapshot = Snapshot {
        id: super::new_id('s'),
        name: name.into(),
        device: device.into(),
        created_at: crate::now(),
        roots,
        max_files,
        max_bytes,
        max_file_bytes: history.config.max_file_bytes,
        total_bytes: files.iter().map(|f| f.size).sum(),
        truncated: walked.truncated,
        files,
        skipped: walked.skipped,
        ancestors,
    };
    history.save_snapshot(&snapshot, &blobs)?;
    Ok(
        json!({"id":snapshot.id,"name":snapshot.name,"files":snapshot.files.len(),"skipped":snapshot.skipped,"totalBytes":snapshot.total_bytes,"truncated":snapshot.truncated}),
    )
}

// ---------- diff ----------

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Ref {
    Version { version: String },
    Snapshot { snapshot: String },
    Current { current: bool },
}
/// One side of a file comparison.
enum Side {
    Absent,
    Unknown(String),
    Content(Arc<Vec<u8>>),
}
fn side_of_version(history: &History, device: &str, version: &Version) -> Result<Side> {
    Ok(match version.state {
        State::Absent => Side::Absent,
        State::Skipped => Side::Unknown(version.reason.clone().unwrap_or_default()),
        State::Present => Side::Content(Arc::new(
            history.blob(device, version.sha256.as_deref().unwrap_or(""))?,
        )),
    })
}
const DIFF_TEXT_LIMIT: usize = 2 * 1024 * 1024;
const DIFF_OUTPUT_LIMIT: usize = 256 * 1024;
fn compare(path: &str, from: &Side, to: &Side, labels: (&str, &str), context: usize) -> Value {
    match (from, to) {
        (Side::Absent, Side::Absent) => json!({"path":path,"status":"unchanged"}),
        (Side::Unknown(reason), _) | (_, Side::Unknown(reason)) => {
            json!({"path":path,"status":"unknown","reason":reason})
        }
        (Side::Absent, Side::Content(b)) | (Side::Content(b), Side::Absent) => {
            let added = matches!(from, Side::Absent);
            let mut result = json!({"path":path,"status":if added {"added"} else {"removed"},"binary":text(b).is_none()});
            if let Some(content) = text(b).filter(|t| t.len() <= DIFF_TEXT_LIMIT) {
                let (old, new) = if added { ("", content) } else { (content, "") };
                set_diff(&mut result, old, new, labels, context);
            }
            result
        }
        (Side::Content(a), Side::Content(b)) => {
            if a == b {
                return json!({"path":path,"status":"unchanged"});
            }
            let mut result = json!({"path":path,"status":"changed","binary":true});
            if let (Some(old), Some(new)) = (text(a), text(b))
                && old.len() <= DIFF_TEXT_LIMIT
                && new.len() <= DIFF_TEXT_LIMIT
            {
                result["binary"] = json!(false);
                set_diff(&mut result, old, new, labels, context);
            }
            result
        }
    }
}
fn set_diff(result: &mut Value, old: &str, new: &str, labels: (&str, &str), context: usize) {
    let diff = TextDiffConfig::default()
        .timeout(Duration::from_secs(2))
        .diff_lines(old, new);
    let mut text = diff
        .unified_diff()
        .context_radius(context)
        .header(labels.0, labels.1)
        .to_string();
    let truncated = text.len() > DIFF_OUTPUT_LIMIT;
    if truncated {
        let mut end = DIFF_OUTPUT_LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    result["diff"] = json!(text);
    result["truncated"] = json!(truncated);
}
fn summarize(files: Vec<Value>, skipped: Vec<Skipped>) -> Value {
    let pick = |status: &str| -> Vec<Value> {
        files
            .iter()
            .filter(|f| f["status"] == status)
            .map(|f| f["path"].clone())
            .collect()
    };
    json!({"added":pick("added"),"removed":pick("removed"),"changed":pick("changed"),"unknown":pick("unknown"),"unchanged":files.iter().filter(|f| f["status"]=="unchanged").count(),"skipped":skipped,"files":files})
}
fn diff(
    history: &History,
    device: &str,
    driver: Option<&Driver>,
    from: &Ref,
    to: &Ref,
    filter: Option<&[String]>,
    context: usize,
) -> Result<Value> {
    match (from, to) {
        (Ref::Version { version: a }, Ref::Version { version: b }) => {
            let (a, b) = (history.version(device, a)?, history.version(device, b)?);
            let file = compare(
                &b.path,
                &side_of_version(history, device, &a)?,
                &side_of_version(history, device, &b)?,
                (&format!("{}@{}", a.path, a.id), &format!("{}@{}", b.path, b.id)),
                context,
            );
            Ok(summarize(vec![file], vec![]))
        }
        (Ref::Version { version }, Ref::Current { current: true }) => {
            let version = history.version(device, version)?;
            let driver = driver.ok_or("INVALID_REQUEST: current needs a session")?;
            let side = current_side(driver, &version.path)?;
            let mut file = compare(
                &version.path,
                &side_of_version(history, device, &version)?,
                &side,
                (&format!("{}@{}", version.path, version.id), &format!("{}@current", version.path)),
                context,
            );
            if let Side::Content(bytes) = &side {
                file["currentSha256"] = json!(sha256(bytes));
            } else if matches!(side, Side::Absent) {
                file["currentSha256"] = Value::Null;
            }
            Ok(summarize(vec![file], vec![]))
        }
        (Ref::Snapshot { snapshot: a }, Ref::Snapshot { snapshot: b }) => {
            let (a, b) = (history.snapshot(device, a)?, history.snapshot(device, b)?);
            let coverage_a = SnapshotCoverage::new(&a);
            let coverage_b = SnapshotCoverage::new(&b);
            let mut paths: BTreeMap<String, (Option<&SnapshotFile>, Option<&SnapshotFile>)> = BTreeMap::new();
            for f in &a.files {
                paths.entry(f.path.clone()).or_default().0 = Some(f);
            }
            for f in &b.files {
                paths.entry(f.path.clone()).or_default().1 = Some(f);
            }
            let mut files = Vec::new();
            for (path, (x, y)) in paths {
                if filter.is_some_and(|f| !f.contains(&path)) {
                    continue;
                }
                let side = |f: Option<&SnapshotFile>| -> Result<Side> {
                    Ok(match f {
                        None => Side::Absent,
                        Some(f) => Side::Content(Arc::new(history.blob(device, &f.sha256)?)),
                    })
                };
                if x.zip(y).is_some_and(|(x, y)| x.sha256 == y.sha256) {
                    files.push(json!({"path":path,"status":"unchanged"}));
                    continue;
                }
                // Captured by one side only: added or removed only if the
                // other side covered the path.
                let other = if x.is_none() { &coverage_a } else { &coverage_b };
                if (x.is_none() || y.is_none())
                    && let Some(why) = other.not_covered(&path, None)
                {
                    files.push(json!({"path":path,"status":"unknown","reason":format!("not covered by snapshot {} ({why})", other.snapshot.id)}));
                    continue;
                }
                files.push(compare(&path, &side(x)?, &side(y)?, (&format!("{path}@{}", a.id), &format!("{path}@{}", b.id)), context));
            }
            Ok(summarize(files, vec![]))
        }
        (Ref::Snapshot { snapshot }, Ref::Current { current: true }) => {
            let snapshot = history.snapshot(device, snapshot)?;
            let coverage = SnapshotCoverage::new(&snapshot);
            let driver = driver.ok_or("INVALID_REQUEST: current needs a session")?;
            let recorded: BTreeMap<&str, &SnapshotFile> =
                snapshot.files.iter().map(|f| (f.path.as_str(), f)).collect();
            let roots: Vec<String> = match filter {
                Some(paths) => paths.to_vec(),
                None => snapshot.roots.clone(),
            };
            let walked = walk(
                driver,
                &roots,
                history.config.snapshot_max_files,
                history.config.snapshot_max_bytes.max(snapshot.max_bytes),
                // Added files are read too: their hash is the precondition for
                // deleting them in a restore.
                history.config.max_file_bytes.max(snapshot.max_file_bytes),
            )?;
            // The device may resolve different spellings to the same entry.
            // Don't turn a path seen only under another spelling into a
            // definite absence, or offer its counterpart for deletion.
            let mut live_spellings = BTreeMap::<String, Vec<&str>>::new();
            for path in walked
                .files
                .iter()
                .map(|(path, ..)| path)
                .chain(&walked.directories)
                .chain(walked.skipped.iter().filter(|s| s.reason != ABSENT).map(|s| &s.path))
            {
                live_spellings.entry(potential_path_key(path)).or_default().push(path);
            }
            let mut files = Vec::new();
            let mut seen = HashSet::new();
            for (path, _, _, bytes) in &walked.files {
                seen.insert(path.clone());
                let labels = (format!("{path}@{}", snapshot.id), format!("{path}@current"));
                let entry = recorded.get(path.as_str());
                // Not captured, and outside its roots, below a path it
                // skipped, or past a truncation: the snapshot knows nothing.
                if entry.is_none()
                    && let Some(why) = coverage.not_covered(path, Some(driver))
                {
                    files.push(json!({"path":path,"status":"unknown","reason":format!("not covered by the snapshot ({why})")}));
                    continue;
                }
                let sha = sha256(bytes);
                let mut file = match entry {
                    None => compare(path, &Side::Absent, &Side::Content(bytes.clone()), (&labels.0, &labels.1), context),
                    Some(entry) if sha == entry.sha256 => json!({"path":path,"status":"unchanged"}),
                    Some(entry) => compare(
                        path,
                        &Side::Content(Arc::new(history.blob(device, &entry.sha256)?)),
                        &Side::Content(bytes.clone()),
                        (&labels.0, &labels.1),
                        context,
                    ),
                };
                file["currentSha256"] = json!(sha);
                files.push(file);
            }
            for entry in &snapshot.files {
                if !roots.iter().any(|r| under(&entry.path, r)) || seen.contains(&entry.path) {
                    continue;
                }
                // Not found as a regular file now: removed, or skipped or
                // never reached by the walk. A walk root (a snapshot root, or
                // a filtered path) that does not exist is a removal of
                // everything captured at or below it.
                if let Some(skip) = walked
                    .skipped
                    .iter()
                    .find(|s| s.reason != ABSENT && under(&entry.path, &s.path))
                {
                    files.push(json!({"path":entry.path,"status":"unknown","reason":skip.reason}));
                } else if walked.unvisited.iter().any(|p| under(&entry.path, p)) {
                    files.push(json!({"path":entry.path,"status":"unknown","reason":ENTRY_LIMIT}));
                } else if walked.directories.contains(&entry.path) {
                    files.push(json!({"path":entry.path,"status":"unknown","reason":"current path is a directory"}));
                } else if let Some(paths) = live_spellings.get(&potential_path_key(&entry.path))
                    && !matches!(relations(driver, &entry.path, paths), Ok(observed)
                        if observed.iter().all(|r| *r == PathRelation::LeftMissing))
                {
                    files.push(json!({"path":entry.path,"status":"unknown","reason":"current path may exist under a different spelling"}));
                } else {
                    let mut file = compare(
                        &entry.path,
                        &Side::Content(Arc::new(history.blob(device, &entry.sha256)?)),
                        &Side::Absent,
                        (&format!("{}@{}", entry.path, snapshot.id), &format!("{}@current", entry.path)),
                        context,
                    );
                    file["currentSha256"] = Value::Null;
                    files.push(file);
                }
            }
            files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
            Ok(summarize(files, walked.skipped))
        }
        _ => Err("INVALID_REQUEST: Supported diffs: version→version, version→current, snapshot→snapshot, snapshot→current".into()),
    }
}

// ---------- restore ----------

struct Target {
    path: String,
    state: State,
    sha: Option<String>,
    mode: Option<String>,
    cause: String,
    /// Deleting needs the caller's `expected` hash (files added since a snapshot).
    require_expected: bool,
    /// The path cannot be restored from this source; reported, never touched.
    refuse: Option<String>,
    /// Alternate spellings to verify on the live filesystem before a delete.
    alias_checks: Vec<AliasCheck>,
    /// Snapshot root the path was captured under: every directory from it
    /// down to the path must still be a directory (not a symbolic link).
    root: Option<String>,
    /// The snapshot's record of the directories above its roots.
    ancestors: Arc<Vec<Ancestor>>,
}
/// `path` equals `base` or lies below it.
fn under(path: &str, base: &str) -> bool {
    path == base || path.starts_with(&format!("{}/", base.trim_end_matches('/')))
}
struct SnapshotCoverage<'a> {
    snapshot: &'a Snapshot,
    captured: BTreeMap<String, Vec<&'a str>>,
    skipped: BTreeMap<String, Vec<&'a Skipped>>,
}
struct AliasCheck {
    /// The live path (or its ancestor, when comparing a skipped subtree).
    path: String,
    /// Each alternate spelling and the reason it cannot be assumed absent.
    candidates: Vec<(String, String)>,
}
fn unresolved_alias<'a>(checks: &'a [AliasCheck], driver: Option<&Driver>) -> Option<&'a str> {
    checks.iter().find_map(|check| {
        let observed = driver.and_then(|driver| {
            let paths: Vec<_> = check
                .candidates
                .iter()
                .map(|(path, _)| path.as_str())
                .collect();
            relations(driver, &check.path, &paths).ok()
        });
        check
            .candidates
            .iter()
            .enumerate()
            .find_map(|(index, (_, reason))| {
                let relation = observed.as_ref().and_then(|observed| observed.get(index));
                (!matches!(
                    relation,
                    Some(PathRelation::Separate | PathRelation::RightMissing)
                ))
                .then_some(reason.as_str())
            })
    })
}
impl<'a> SnapshotCoverage<'a> {
    fn new(snapshot: &'a Snapshot) -> Self {
        let mut captured = BTreeMap::<_, Vec<_>>::new();
        for file in &snapshot.files {
            captured
                .entry(potential_path_key(&file.path))
                .or_default()
                .push(file.path.as_str());
        }
        let mut skipped = BTreeMap::<_, Vec<_>>::new();
        for skip in &snapshot.skipped {
            skipped
                .entry(potential_path_key(&skip.path))
                .or_default()
                .push(skip);
        }
        Self {
            snapshot,
            captured,
            skipped,
        }
    }
    /// Check the manifest's lexical bounds first and collect alternate
    /// spellings that need identity evidence rather than treating case folding
    /// as filesystem equality. A skipped path also protects its descendants.
    fn alias_checks(&self, path: &str) -> Result<Vec<AliasCheck>> {
        if !self.snapshot.roots.iter().any(|r| under(path, r)) {
            return Err("outside its roots".into());
        }
        let mut checks = Vec::new();
        let folded = potential_path_key(path);
        let mut key = folded.as_str();
        let mut prefix = path;
        loop {
            let mut candidates = Vec::new();
            if prefix == path {
                for captured in self.captured.get(key).into_iter().flatten() {
                    let reason = format!("may be the same file as captured path {captured}");
                    if *captured == path {
                        return Err(reason);
                    }
                    candidates.push((captured.to_string(), reason));
                }
            }
            for skip in self.skipped.get(key).into_iter().flatten() {
                let reason = format!("{} was skipped: {}", skip.path, skip.reason);
                if skip.path == prefix {
                    return Err(reason);
                }
                candidates.push((skip.path.clone(), reason));
            }
            if !candidates.is_empty() {
                checks.push(AliasCheck {
                    path: prefix.to_owned(),
                    candidates,
                });
            }
            if prefix == "/" {
                break;
            }
            prefix = parent(prefix);
            key = parent(key);
        }
        if self.snapshot.truncated {
            Err("the snapshot was truncated".into())
        } else {
            Ok(checks)
        }
    }
    /// A historical comparison has no live identity evidence; even a live
    /// filesystem could not tell how those old spellings resolved then.
    fn not_covered(&self, path: &str, driver: Option<&Driver>) -> Option<String> {
        match self.alias_checks(path) {
            Ok(checks) => unresolved_alias(&checks, driver).map(str::to_owned),
            Err(reason) => Some(reason),
        }
    }
}
/// The outermost snapshot root containing `path`: parents are checked from
/// it, since checking from an inner root (possibly the path itself) would
/// skip the directories between them.
fn root_of(snapshot: &Snapshot, path: &str) -> Option<String> {
    snapshot
        .roots
        .iter()
        .filter(|r| under(path, r))
        .min_by_key(|r| r.len())
        .cloned()
}
/// Refuse a snapshot path reached through anything but what the snapshot
/// walked: from its root down, the snapshot walk never followed a symbolic
/// link, so every directory there must still be a directory. Above the root,
/// each directory must still be what it was when the snapshot was taken: a
/// directory, or what `ancestors` recorded (a link to the same target, when
/// the target was read). Otherwise a link now would lead the restore outside
/// what was captured.
fn check_parents(driver: &Driver, root: &str, ancestors: &[Ancestor], path: &str) -> Result<()> {
    for dir in directories_above(path) {
        let recorded = (dir != root && under(root, &dir))
            .then(|| ancestors.iter().find(|a| a.path == dir))
            .flatten();
        let stat = driver.read.invoke(R::Stat, json!(dir))?.json()?;
        if stat["exists"] != true {
            continue;
        }
        let kind = stat["type"].as_str().unwrap_or("special");
        match recorded {
            None if kind == "directory" => {}
            None => {
                return Err(format!(
                    "CONFLICT: {dir} is a {kind} now, not the directory the snapshot captured; {path} is not restored through it"
                ));
            }
            Some(then) if then.kind != kind => {
                return Err(format!(
                    "CONFLICT: {dir} is a {kind} now, not the {} it was when the snapshot was taken; {path} is not restored through it",
                    then.kind
                ));
            }
            Some(then) if then.link.is_some() && link_target(&stat) != then.link => {
                return Err(format!(
                    "CONFLICT: {dir} points to {} now, not to {} as when the snapshot was taken; {path} is not restored through it",
                    link_target(&stat).as_deref().unwrap_or("an unknown target"),
                    then.link.as_deref().unwrap_or_default()
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}
/// The same requirement as [`check_parents`], for the device to re-test in
/// each command that writes `path` (the internal `parents` input of the file
/// writes, see `ShellTarget::parents_guard`): every directory above `path`,
/// outermost first, must be a directory, or what `ancestors` recorded there.
/// Unlike `check_parents`, the device test also refuses a directory that is
/// missing; no write below it could succeed anyway.
fn parents_field(root: &str, ancestors: &[Ancestor], path: &str) -> Value {
    directories_above(path)
        .into_iter()
        .map(|dir| {
            let recorded = (dir != root && under(root, &dir))
                .then(|| ancestors.iter().find(|a| a.path == dir))
                .flatten();
            match recorded {
                Some(then) => json!({"path":dir,"type":then.kind,"link":then.link}),
                None => json!({"path":dir,"type":"directory"}),
            }
        })
        .collect()
}
/// `input` of a restore's device write, with the `parents` the device must
/// re-test (`Value::Null`: none, the restore is not from a snapshot).
fn guarded(mut input: Value, parents: &Value) -> Value {
    if !parents.is_null() {
        input["parents"] = parents.clone();
    }
    input
}
fn snapshot_targets(snapshot: &Snapshot, paths: Option<Vec<String>>) -> Result<Vec<Target>> {
    let cause = format!("history.restore:{}", snapshot.id);
    let ancestors = Arc::new(snapshot.ancestors.clone());
    let target = |f: &SnapshotFile| Target {
        path: f.path.clone(),
        state: State::Present,
        sha: Some(f.sha256.clone()),
        mode: f.mode.clone(),
        cause: cause.clone(),
        require_expected: false,
        refuse: None,
        alias_checks: Vec::new(),
        root: root_of(snapshot, &f.path),
        ancestors: ancestors.clone(),
    };
    let Some(paths) = paths else {
        return Ok(snapshot.files.iter().map(target).collect());
    };
    let coverage = SnapshotCoverage::new(snapshot);
    let mut targets = Vec::new();
    for path in paths {
        let path = absolute_path(&path)?;
        if let Some(file) = snapshot.files.iter().find(|f| f.path == path) {
            targets.push(target(file));
            continue;
        }
        // Inside the roots but not captured means "did not exist then" only
        // when nothing at or above the path was skipped: a skipped directory
        // (unreadable, symbolic link, limits) leaves its whole subtree unknown.
        let (refuse, alias_checks) = match coverage.alias_checks(&path) {
            Ok(checks) => (None, checks),
            Err(why) => (
                Some(format!(
                    "INVALID_REQUEST: {path} is not covered by the snapshot ({why})"
                )),
                Vec::new(),
            ),
        };
        targets.push(Target {
            root: root_of(snapshot, &path),
            path,
            state: State::Absent,
            sha: None,
            mode: None,
            cause: cause.clone(),
            require_expected: true,
            refuse,
            alias_checks,
            ancestors: ancestors.clone(),
        });
    }
    Ok(targets)
}
fn restore(
    history: &History,
    device: &str,
    driver: &Driver,
    targets: Vec<Target>,
    expected: &BTreeMap<String, Value>,
) -> Result<Value> {
    if !driver.write.intercepted() {
        return Err(DETACHED.into());
    }
    let mut results = Vec::new();
    for target in targets {
        let mut result = json!({"path":target.path});
        if let Some(error) = &target.refuse {
            result["outcome"] = json!("failed");
            result["error"] = json!(crate::api::ApiError::from(error.clone()));
            results.push(result);
            continue;
        }
        let (outcome, versions, mut warnings) = hook::recording(&target.cause, || {
            restore_one(history, device, driver, &target, expected)
        });
        let mut previous_mode = None;
        // The path no longer leads to the file the restore wrote (it was
        // replaced, or a directory above it was).
        let mut replaced = false;
        let wrote = match outcome {
            Ok(Restored {
                outcome,
                mode_error,
                mode,
            }) => {
                match mode_error {
                    // The content is in place; the recorded mode was not applied.
                    Some(error) => {
                        replaced = error.starts_with("CONFLICT");
                        result["outcome"] = json!("partial");
                        result["error"] = json!(crate::api::ApiError::from(format!(
                            "Content restored, but the recorded mode could not be applied: {error}"
                        )));
                    }
                    None => result["outcome"] = json!(outcome),
                }
                previous_mode = mode;
                outcome
            }
            Err(error) => {
                result["outcome"] = json!("failed");
                result["error"] = json!(crate::api::ApiError::from(error));
                "failed"
            }
        };
        for version in versions.iter().filter(|v| v.path == target.path) {
            let key = match version.phase {
                super::Phase::Before => "before",
                super::Phase::After => "after",
            };
            result[key] = json!(version.id);
            // files.write records its before content without a mode; the
            // restore observed it, and undoing must put it back.
            if version.phase == super::Phase::Before
                && version.state == State::Present
                && version.mode.is_none()
                && previous_mode.is_some()
                && let Err(error) = history.set_mode(device, &version.id, previous_mode.clone())
            {
                warnings.push(format!("history: previous mode not recorded: {error}"));
            }
            // The after state was recorded when the content landed; the mode
            // fix came later. Record the mode actually on the device, unless
            // what is at the path now is no longer the restored file.
            if wrote == "restored"
                && !replaced
                && version.phase == super::Phase::After
                && version.state == State::Present
                && let Err(error) = driver
                    .read
                    .invoke(R::Stat, json!(target.path))
                    .and_then(ReadOutput::json)
                    .and_then(|stat| {
                        history.set_mode(
                            device,
                            &version.id,
                            stat["mode"].as_str().map(str::to_owned),
                        )
                    })
            {
                warnings.push(format!("history: recorded mode not updated: {error}"));
            }
        }
        // History can be detached between the last check and the write.
        if matches!(wrote, "restored" | "deleted")
            && result.get("before").is_none()
            && warnings.is_empty()
        {
            warnings.push(
                "history: this change was not recorded, so it cannot be undone from history".into(),
            );
        }
        if !warnings.is_empty() {
            result["historyWarning"] = json!(warnings.join("; "));
        }
        results.push(result);
    }
    Ok(json!({ "results": results }))
}
const DETACHED: &str = "INVALID_REQUEST: History recording is not attached to this session, so a restore could not be undone";
/// A restore's recorded device write. History must still be attached: the
/// desktop can detach recording at any time, and a write that ran unrecorded
/// could not be undone.
fn write(driver: &Driver, op: W, input: Value) -> Result<Value> {
    if !driver.write.intercepted() {
        return Err(DETACHED.into());
    }
    driver.write.invoke(op, input)
}
struct Restored {
    outcome: &'static str,
    /// The content is restored but `files.chmod` to the recorded mode failed.
    mode_error: Option<String>,
    /// Mode of the file before the restore wrote it, when it existed.
    mode: Option<String>,
}
/// Current state of a restore target. The content hash comes from a strong
/// `files.stat` (device-side digest, or PC-side within its budget) when the
/// target can provide one; the file is downloaded only when needed.
struct Now {
    exists: bool,
    kind: String,
    size: Option<u64>,
    mode: Option<String>,
    signature: Value,
    sha: Option<String>,
    /// Content in hand when it had to be downloaded for the hash.
    bytes: Option<Vec<u8>>,
}
impl Now {
    /// Hash an existing file the stat gave no hash for by downloading it
    /// (up to `READ_LIMIT`; `sha` stays `None` above that).
    fn hash(&mut self, driver: &Driver, path: &str) -> Result<()> {
        if self.exists && self.sha.is_none() {
            self.bytes = download(driver, path, self, READ_LIMIT)?;
            self.sha = self.bytes.as_deref().map(sha256);
        }
        Ok(())
    }
}
fn now_state(driver: &Driver, path: &str) -> Result<Now> {
    let stat = driver
        .read
        .invoke(R::Stat, json!({"path":path,"strong":true}))?
        .json()?;
    Ok(Now {
        exists: stat["exists"] == true,
        kind: stat["type"].as_str().unwrap_or("").to_owned(),
        size: stat["size"].as_u64(),
        mode: stat["mode"].as_str().map(str::to_owned),
        signature: stat["signature"].clone(),
        sha: stat["sha256"]
            .as_str()
            .filter(|s| super::valid_sha(s))
            .map(str::to_owned),
        bytes: None,
    })
}
/// Current content, downloaded (bounded by `limit`); `None` when larger.
fn download(driver: &Driver, path: &str, now: &Now, limit: u64) -> Result<Option<Vec<u8>>> {
    if now.size.is_none_or(|s| s > limit) {
        return Ok(None);
    }
    Ok(Some(driver.read.invoke(R::Download, json!(path))?.bytes()?))
}
fn restore_one(
    history: &History,
    device: &str,
    driver: &Driver,
    target: &Target,
    expected: &BTreeMap<String, Value>,
) -> Result<Restored> {
    let path = target.path.as_str();
    if hook::staging(path) {
        return Err(format!(
            "INVALID_REQUEST: {path} has the name of an internal staging file, whose changes are not recorded, so a restore could not be undone"
        ));
    }
    // Checked before the path is read, and re-tested by the device in every
    // command that writes the path or the staging copy next to it (`parents`
    // in their input): hashing, recording and staging take time, and a
    // directory replaced by a link meanwhile would lead the write outside
    // the snapshot.
    let parents = match &target.root {
        Some(root) => {
            check_parents(driver, root, &target.ancestors, path)?;
            parents_field(root, &target.ancestors, path)
        }
        None => Value::Null,
    };
    let mut now = now_state(driver, path)?;
    if now.exists && now.kind != "file" {
        return Err(format!(
            "CONFLICT: {path} is a {} now, not a regular file",
            now.kind
        ));
    }
    let expected = expected.get(path);
    if let Some(expected) = expected {
        let actual = if !now.exists {
            Value::Null
        } else {
            now.hash(driver, path)?;
            now.sha.clone().map(Value::String).ok_or_else(|| {
                format!("CONFLICT: {path} is too large to compare with the expected content")
            })?
        };
        if actual != *expected {
            return Err(format!(
                "CONFLICT: {path} no longer matches the expected content"
            ));
        }
    }
    let mode = now.exists.then(|| now.mode.clone()).flatten();
    let done = |outcome| Restored {
        outcome,
        mode_error: None,
        mode: mode.clone(),
    };
    match target.state {
        State::Skipped => Err(format!(
            "INVALID_REQUEST: content of {path} was not captured in this version"
        )),
        State::Absent => {
            if !now.exists {
                return Ok(done("unchanged"));
            }
            if target.require_expected && expected.is_none() {
                return Err(format!(
                    "CONFLICT: {path} was added after the snapshot; deleting it requires its current sha256 (currentSha256 from history.diff) in expected"
                ));
            }
            // A preview is not an identity precondition; resolve alternate
            // spellings again before removing anything.
            if let Some(why) = unresolved_alias(&target.alias_checks, Some(driver)) {
                return Err(format!(
                    "INVALID_REQUEST: {path} is not covered by the snapshot ({why})"
                ));
            }
            // The undo copy history stores must be this content.
            now.hash(driver, path)?;
            // The device re-tests the observed state in the removing command.
            hook::with_observed(path, now.sha.clone(), || {
                write(
                    driver,
                    W::Remove,
                    guarded(
                        json!({"path":path,"directory":false,"expected":now.signature}),
                        &parents,
                    ),
                )
            })?;
            Ok(done("deleted"))
        }
        State::Present => {
            let sha = target
                .sha
                .as_deref()
                .ok_or("history store: version has no content")?;
            let bytes = Arc::new(history.blob(device, sha)?);
            now.hash(driver, path)?;
            if now.exists && now.sha.as_deref() == Some(sha) {
                // Only the mode may differ. Changing it is recorded (the
                // content is known), so it can be undone.
                let Some(want) = target
                    .mode
                    .as_deref()
                    .and_then(canonical_mode)
                    .filter(|want| {
                        now.mode.as_deref().and_then(canonical_mode).as_ref() != Some(want)
                    })
                else {
                    return Ok(done("unchanged"));
                };
                // The chmod is bound to the file whose content was verified:
                // the signature observed with it, re-tested by the device in
                // the command that changes the mode. A file that replaced it
                // since is refused instead of getting the mode, and the
                // recorded before and after content stays true.
                let chmod = guarded(
                    json!({"path":path,"mode":want,"signature":now.signature}),
                    &parents,
                );
                return match hook::with_known(path, bytes.clone(), || {
                    write(driver, W::Chmod, chmod)
                }) {
                    Ok(_) => Ok(done("restored")),
                    // The chmod is this restore's only write: refused because
                    // history was detached or the file changed, nothing
                    // changed and the restore failed.
                    Err(error) if error == DETACHED || error.starts_with("CONFLICT") => Err(error),
                    Err(error) => Ok(Restored {
                        mode_error: Some(error),
                        ..done("restored")
                    }),
                };
            }
            let new_text = text(&bytes).filter(|t| t.len() <= MAX_FILE);
            // Saving needs the current content to be editable text.
            let current_text = now.exists
                && now.sha.is_some()
                && match &now.bytes {
                    Some(b) => text(b).is_some_and(|t| t.len() <= MAX_FILE),
                    None => download(driver, path, &now, MAX_FILE as u64)?
                        .is_some_and(|b| text(&b).is_some() && Some(sha256(&b)) == now.sha),
                };
            let replace = || -> Result<Option<String>> {
                match (new_text, now.exists) {
                    (Some(content), false) => {
                        write(
                            driver,
                            W::Create,
                            guarded(json!({"path":path,"content":content}), &parents),
                        )?;
                    }
                    (Some(content), true) if current_text => {
                        let version = now.sha.clone().ok_or("current version unavailable")?;
                        write(
                            driver,
                            W::Save,
                            guarded(
                                json!({"path":path,"content":content,"version":version}),
                                &parents,
                            ),
                        )?;
                    }
                    _ => {
                        return install_bytes(
                            driver,
                            path,
                            bytes.clone(),
                            &now,
                            target.mode.as_deref(),
                            &parents,
                        );
                    }
                }
                Ok(None)
            };
            // Overwriting: the undo copy history stores must be the content
            // observed here.
            let stage_mode_error = if now.exists {
                hook::with_observed(path, now.sha.clone(), replace)?
            } else {
                replace()?
            };
            // A recorded mode is applied (and checked) here; without one, the
            // previous mode was to be kept by the staged copy.
            let written = fix_written_mode(driver, path, target.mode.as_deref(), sha, &parents);
            let mode_error = match written {
                Err(error) => Some(error),
                Ok(()) if target.mode.as_deref().and_then(canonical_mode).is_none() => {
                    stage_mode_error
                }
                Ok(()) => None,
            };
            Ok(Restored {
                mode_error,
                ..done("restored")
            })
        }
    }
}
/// Apply a recorded mode to the content a restore has just written at
/// `path` (sha256 `sha`), unless the file already has it. Modes are compared
/// in `canonical_mode` form: older records of the `ls` fallback stored mode
/// 000 as `0`.
///
/// The chmod is bound to that content, like the chmod of a mode-only
/// restore: the content is compared on a strong stat taken now, and the
/// device re-tests that stat's signature (and `parents`) in the command that
/// changes the mode. A file that replaced the written one in between (a
/// rotated file, say) keeps its mode, and the error makes the path
/// `partial`. The chmod itself is not recorded: the before version of the
/// content write already covers the mode.
fn fix_written_mode(
    driver: &Driver,
    path: &str,
    mode: Option<&str>,
    sha: &str,
    parents: &Value,
) -> Result<()> {
    let Some(want) = mode.and_then(canonical_mode) else {
        return Ok(());
    };
    let changed = || format!("CONFLICT: 歷史：{path} 在還原寫入內容後已變更，未套用記錄的權限");
    let mut now = now_state(driver, path)?;
    if !now.exists || now.kind != "file" {
        return Err(changed());
    }
    if now.mode.as_deref().and_then(canonical_mode).as_deref() == Some(want.as_str()) {
        return Ok(());
    }
    now.hash(driver, path)?;
    if now.sha.as_deref() != Some(sha) {
        return Err(changed());
    }
    driver.write.invoke(
        W::Chmod,
        guarded(
            json!({"path":path,"mode":want,"signature":now.signature}),
            parents,
        ),
    )?;
    Ok(())
}
/// Give the private staging copy of [`install_bytes`] a mode (not recorded)
/// unless it already has it.
fn fix_stage_mode(driver: &Driver, stage: &str, mode: Option<&str>, parents: &Value) -> Result<()> {
    let Some(want) = mode.and_then(canonical_mode) else {
        return Ok(());
    };
    let stat = driver.read.invoke(R::Stat, json!(stage))?.json()?;
    if stat["mode"].as_str().and_then(canonical_mode).as_deref() == Some(want.as_str()) {
        return Ok(());
    }
    driver.write.invoke(
        W::Chmod,
        guarded(
            json!({"path":stage,"mode":want,"signature":stat["signature"]}),
            parents,
        ),
    )?;
    Ok(())
}
/// Binary or non-text replacement through the transfer primitives: stage next
/// to the destination, install against the observed signature, verify sha256.
/// A failed mode fix on the staged copy does not stop the install (the copy
/// is private, 0600); it is returned so the caller can report it. Every
/// device write here, of the staged copy as of the path, re-tests `parents`.
fn install_bytes(
    driver: &Driver,
    path: &str,
    bytes: Arc<Vec<u8>>,
    now: &Now,
    mode: Option<&str>,
    parents: &Value,
) -> Result<Option<String>> {
    let info = driver.read.invoke(R::Info, Value::Null)?.json()?;
    let caps = driver.capabilities(&info);
    for op in ["files.append", "files.install"] {
        require(&caps, op)?;
    }
    let stage = join(
        parent(path),
        &format!(
            ".shell-projection-restore-{}",
            uuid::Uuid::new_v4().simple()
        ),
    );
    driver.write.invoke(
        W::Create,
        guarded(json!({"path":stage,"content":""}), parents),
    )?;
    let result = (|| -> Result<Option<String>> {
        for (index, chunk) in bytes.chunks(CHUNK).enumerate() {
            driver.write.invoke(
                W::Append,
                guarded(
                    json!({"path":stage,"offset":index * CHUNK,"data":STANDARD.encode(chunk)}),
                    parents,
                ),
            )?;
        }
        let mode = mode.or(now.mode.as_deref()).and_then(canonical_mode);
        let mode_error = fix_stage_mode(driver, &stage, mode.as_deref(), parents).err();
        let mut install = json!({"from":stage,"to":path,"expected":Value::Null});
        if now.exists {
            install["expected"] = now.signature.clone();
            // A metadata-only signature (no device hash tool, file above the
            // PC hashing budget) cannot see a same-size rewrite; install
            // compares the content the PC verified again before the move.
            if let Some(sha) = &now.sha {
                install["expectedSha256"] = json!(sha);
            }
        }
        let install = guarded(install, parents);
        hook::with_known(path, bytes.clone(), || write(driver, W::Install, install))?;
        Ok(mode_error)
    })();
    if result.is_err() {
        let _ = driver.write.invoke(
            W::Remove,
            guarded(json!({"path":stage,"directory":false}), parents),
        );
    }
    let mode_error = result?;
    let written = driver.read.invoke(R::Download, json!(path))?.bytes()?;
    if sha256(&written) != sha256(&bytes) {
        return Err("Restored content failed verification; read the file again".into());
    }
    Ok(mode_error)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        path_identity::PROBE_MARKER,
        target::{Platform, quote},
        transport::{CommandOutput, ExecOptions, LocalTransport, Transport, silent_events},
    };
    use std::{
        fs,
        os::unix::fs::symlink,
        path::Path,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    /// Tool sets these tests run on, as in `tests/history.rs`: the reference
    /// device is BusyBox/OpenWrt without `stat` (signatures from `ls`, path
    /// identities from `test -ef`), sometimes without any hash tool.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Tools {
        Native,
        OpenWrt,
        OpenWrtHashless,
    }
    const PROFILES: [Tools; 3] = [Tools::Native, Tools::OpenWrt, Tools::OpenWrtHashless];
    impl Tools {
        fn keeps(self, tool: &str) -> bool {
            const OPENWRT_MISSING: &[&str] =
                &["stat", "base64", "od", "cksum", "stty", "diff", "hostname"];
            match self {
                Tools::Native => true,
                Tools::OpenWrt => !OPENWRT_MISSING.contains(&tool),
                Tools::OpenWrtHashless => {
                    !OPENWRT_MISSING.contains(&tool) && tool != "sha256sum" && tool != "md5sum"
                }
            }
        }
    }
    /// The local shell seeing only a profile's tools (a PATH of symlinks).
    /// While `unavailable` is set, the path identity script answers
    /// `unknown` for every path; `checks` counts identity commands.
    struct Profiled {
        local: LocalTransport,
        path: String,
        unavailable: AtomicBool,
        checks: AtomicUsize,
        _bin: tempfile::TempDir,
    }
    impl Transport for Profiled {
        fn exec(&self, command: &str, options: ExecOptions) -> Result<CommandOutput> {
            if let Some(rest) = command.strip_prefix(PROBE_MARKER) {
                self.checks.fetch_add(1, Ordering::Relaxed);
                if self.unavailable.load(Ordering::Relaxed) {
                    let count: usize = rest.lines().next().unwrap().trim().parse().unwrap();
                    return Ok(CommandOutput {
                        stdout: "unknown\n".repeat(count).into_bytes(),
                        stderr: Vec::new(),
                        code: 0,
                    });
                }
            }
            self.local.exec(
                &format!("PATH={}; export PATH\n{command}", quote(&self.path)),
                options,
            )
        }
        fn connected(&self) -> bool {
            self.local.connected()
        }
        fn disconnect(&self) {
            self.local.disconnect();
        }
    }
    fn profiled(tools: Tools) -> (Driver, Arc<Profiled>) {
        let bin = tempfile::tempdir().unwrap();
        for source in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            for entry in fs::read_dir(source).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if tools.keeps(&name) && !bin.path().join(&name).exists() {
                    let _ = symlink(entry.path(), bin.path().join(&name));
                }
            }
        }
        let transport = Arc::new(Profiled {
            local: LocalTransport::new(silent_events()),
            path: bin.path().to_str().unwrap().to_owned(),
            unavailable: AtomicBool::new(false),
            checks: AtomicUsize::new(0),
            _bin: bin,
        });
        let platform = if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Linux
        };
        let driver = Driver::new(transport.clone(), platform, "local").unwrap();
        let info = driver
            .read
            .invoke(R::Info, Value::Null)
            .unwrap()
            .json()
            .unwrap();
        let expected = match tools {
            Tools::Native => "native",
            Tools::OpenWrt => "shellFallback",
            Tools::OpenWrtHashless => "hostEmulated",
        };
        assert_eq!(
            info["strategies"]["files.stat"]["strategy"], expected,
            "{tools:?}"
        );
        (driver, transport)
    }

    fn snapshot(history: &History, driver: &Driver, folder: &Path) -> Value {
        create_snapshot(
            history,
            "local",
            driver,
            "",
            &[folder.to_str().unwrap().into()],
            20,
            4096,
        )
        .unwrap()
    }

    fn live_diff(history: &History, driver: &Driver, snapshot: &Value) -> Value {
        dispatch(
            history,
            SourceKind::Read,
            "history.diff",
            Some("local"),
            Some(driver),
            json!({"from":{"snapshot":snapshot["id"]}, "to":{"current":true}}),
        )
        .unwrap()
    }

    fn restore_added(
        history: &History,
        driver: &Driver,
        snapshot: &Value,
        file: &Path,
        bytes: &[u8],
    ) -> Value {
        let path = file.to_str().unwrap();
        let result = dispatch(
            history,
            SourceKind::Write,
            "history.restore",
            Some("local"),
            Some(driver),
            json!({"snapshot":snapshot["id"], "paths":[path], "expected":{(path):sha256(bytes)}}),
        )
        .unwrap();
        result["results"][0].clone()
    }

    #[test]
    fn overlapping_snapshot_roots_only_count_each_file_once() {
        for tools in PROFILES {
            overlapping_snapshot_roots_only_count_each_file_once_on(tools);
        }
    }
    fn overlapping_snapshot_roots_only_count_each_file_once_on(tools: Tools) {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let folder = root.join("files");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a"), b"aaa").unwrap();
        fs::write(folder.join("b"), b"bbbb").unwrap();
        let path = |name| folder.join(name).to_str().unwrap().to_owned();
        let roots = vec![path("a"), folder.to_str().unwrap().to_owned(), path(".")];
        let (driver, _) = profiled(tools);

        let history = History::open(&root.join("store")).unwrap();
        let snapshot =
            create_snapshot(&history, "local", &driver, "overlap", &roots, 2, 7).unwrap();
        assert_eq!(snapshot["truncated"], false);
        assert_eq!(snapshot["totalBytes"], 7);
        assert_eq!(snapshot["skipped"], json!([]));
        let id = snapshot["id"].as_str().unwrap();
        let saved = history.snapshot("local", id).unwrap();
        let captured: Vec<_> = saved.files.into_iter().map(|f| f.path).collect();
        assert_eq!(captured, vec![path("a"), path("b")]);

        let compared = diff(
            &history,
            "local",
            Some(&driver),
            &Ref::Snapshot {
                snapshot: id.into(),
            },
            &Ref::Current { current: true },
            None,
            3,
        )
        .unwrap();
        assert_eq!(compared["unchanged"], 2);
        assert_eq!(compared["files"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn snapshot_diff_and_restore_verify_live_case_only_renames() {
        for tools in PROFILES {
            snapshot_diff_and_restore_verify_live_case_only_renames_on(tools);
        }
    }
    fn snapshot_diff_and_restore_verify_live_case_only_renames_on(tools: Tools) {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let folder = root.join("files");
        fs::create_dir(&folder).unwrap();
        let captured = folder.join("report.txt");
        let alias = folder.join("Report.txt");
        let contents = b"the captured file\n";
        fs::write(&captured, contents).unwrap();
        let (driver, probe) = profiled(tools);
        let history = Arc::new(History::open(&root.join("store")).unwrap());
        super::super::attach(&driver, history.clone(), "local", &json!({})).unwrap();
        let before = snapshot(&history, &driver, &folder);
        // An intermediate name makes the case-only rename unambiguous on
        // either kind of filesystem; only the final spelling has changed.
        let intermediate = folder.join("intermediate");
        fs::rename(&captured, &intermediate).unwrap();
        fs::rename(&intermediate, &alias).unwrap();
        let same = captured.exists();
        let after = snapshot(&history, &driver, &folder);
        let historical = dispatch(
            &history,
            SourceKind::Read,
            "history.diff",
            Some("local"),
            None,
            json!({"from":{"snapshot":before["id"]}, "to":{"snapshot":after["id"]}}),
        )
        .unwrap();
        assert_eq!(historical["unknown"], json!([alias, captured]));

        let compared = live_diff(&history, &driver, &before);
        if same {
            assert_eq!(compared["unknown"], json!([alias, captured]));
            assert!(compared["files"][0].get("currentSha256").is_none());
        } else {
            assert_eq!(compared["added"], json!([alias]));
            assert_eq!(compared["removed"], json!([captured]));
            assert_eq!(compared["files"][0]["currentSha256"], sha256(contents));
            assert_eq!(compared["files"][1]["currentSha256"], Value::Null);
        }

        // A successful preview is not a guarantee. Recheck using the live
        // helper when restoring; an unverified comparison cannot delete.
        probe.unavailable.store(true, Ordering::Relaxed);
        let uncertain = live_diff(&history, &driver, &before);
        assert_eq!(uncertain["unknown"], json!([alias, captured]));
        let checks = probe.checks.load(Ordering::Relaxed);
        let blocked = restore_added(&history, &driver, &before, &alias, contents);
        assert_eq!(blocked["outcome"], "failed", "{blocked}");
        assert!(probe.checks.load(Ordering::Relaxed) > checks);
        assert_eq!(fs::read(&alias).unwrap(), contents);

        probe.unavailable.store(false, Ordering::Relaxed);
        let restored = restore_added(&history, &driver, &before, &alias, contents);
        if same {
            assert_eq!(restored["outcome"], "failed", "{restored}");
            assert_eq!(fs::read(&captured).unwrap(), contents);
        } else {
            assert_eq!(restored["outcome"], "deleted", "{restored}");
            assert!(!alias.exists());
        }
    }

    #[test]
    fn snapshot_checks_every_possible_match_but_allows_distinct_entries() {
        for tools in PROFILES {
            snapshot_checks_every_possible_match_but_allows_distinct_entries_on(tools);
        }
    }
    fn snapshot_checks_every_possible_match_but_allows_distinct_entries_on(tools: Tools) {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let folder = root.join("files");
        fs::create_dir(&folder).unwrap();
        let first = folder.join("REPORT.TXT");
        let last = folder.join("report.txt");
        let added = folder.join("Report.txt");
        let contents = b"same bytes, distinct entries\n";
        fs::write(&first, contents).unwrap();
        if last.exists() {
            // A case-insensitive volume cannot store this fixture's distinct
            // entries. The case-only-rename test covers native aliases there.
            return;
        }
        fs::write(&last, contents).unwrap();
        let (driver, _) = profiled(tools);
        let history = Arc::new(History::open(&root.join("store")).unwrap());
        super::super::attach(&driver, history.clone(), "local", &json!({})).unwrap();
        let before = snapshot(&history, &driver, &folder);
        fs::write(&added, contents).unwrap();
        let compared = live_diff(&history, &driver, &before);
        assert_eq!(compared["added"], json!([added]));
        assert_eq!(compared["unchanged"], 2);
        let result = restore_added(&history, &driver, &before, &added, contents);
        assert_eq!(result["outcome"], "deleted", "{result}");
        assert_eq!(fs::read(&first).unwrap(), contents);
        assert_eq!(fs::read(&last).unwrap(), contents);

        // The two candidate histories share a folding key. The first now
        // names the same object; a later distinct candidate must not hide it.
        fs::hard_link(&first, &added).unwrap();
        let compared = live_diff(&history, &driver, &before);
        assert_eq!(compared["unknown"], json!([added]));
        let result = restore_added(&history, &driver, &before, &added, contents);
        assert_eq!(result["outcome"], "failed", "{result}");
        assert_eq!(fs::read(&added).unwrap(), contents);
    }

    #[test]
    fn snapshot_never_deletes_a_live_canonical_spelling_alias() {
        for tools in PROFILES {
            snapshot_never_deletes_a_live_canonical_spelling_alias_on(tools);
        }
    }
    fn snapshot_never_deletes_a_live_canonical_spelling_alias_on(tools: Tools) {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let folder = root.join("files");
        fs::create_dir(&folder).unwrap();
        let composed = folder.join("caf\u{e9}.txt");
        let decomposed = folder.join("cafe\u{301}.txt");
        let contents = b"captured under one spelling\n";
        fs::write(&composed, contents).unwrap();
        let (driver, _) = profiled(tools);
        let history = Arc::new(History::open(&root.join("store")).unwrap());
        super::super::attach(&driver, history.clone(), "local", &json!({})).unwrap();
        let before = snapshot(&history, &driver, &folder);
        let manifest = history
            .snapshot("local", before["id"].as_str().unwrap())
            .unwrap();
        let recorded = Path::new(&manifest.files[0].path);
        let alias = if recorded == composed {
            decomposed
        } else {
            composed
        };
        if !alias.exists() {
            // On a normalization-sensitive volume, create a second name
            // for the same temporary object to exercise positive identity.
            fs::hard_link(recorded, &alias).unwrap();
        }
        let compared = dispatch(
            &history,
            SourceKind::Read,
            "history.diff",
            Some("local"),
            Some(&driver),
            json!({"from":{"snapshot":before["id"]},"to":{"current":true},"paths":[alias]}),
        )
        .unwrap();
        assert_eq!(compared["unknown"], json!([alias]));
        let result = restore_added(&history, &driver, &before, &alias, contents);
        assert_eq!(result["outcome"], "failed", "{result}");
        assert_eq!(fs::read(&alias).unwrap(), contents);
    }

    #[test]
    fn snapshot_checks_skipped_ancestors_under_alternate_spellings() {
        for tools in PROFILES {
            snapshot_checks_skipped_ancestors_under_alternate_spellings_on(tools);
        }
    }
    fn snapshot_checks_skipped_ancestors_under_alternate_spellings_on(tools: Tools) {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let folder = root.join("files");
        let other = root.join("separate");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(&other).unwrap();
        let skipped = folder.join("ignored");
        let alternate = folder.join("Ignored");
        symlink(&other, &skipped).unwrap();
        let (driver, _) = profiled(tools);
        let history = Arc::new(History::open(&root.join("store")).unwrap());
        super::super::attach(&driver, history.clone(), "local", &json!({})).unwrap();
        let before = snapshot(&history, &driver, &folder);
        assert_eq!(before["skipped"][0]["path"], json!(skipped));

        let same = alternate.exists();
        if same {
            // Replace the skipped symlink with a real directory. Both
            // spellings still name that directory on this filesystem.
            fs::remove_file(&skipped).unwrap();
        }
        fs::create_dir(&alternate).unwrap();
        let added = alternate.join("new");
        let contents = b"introduced after the snapshot\n";
        fs::write(&added, contents).unwrap();
        let compared = live_diff(&history, &driver, &before);
        let result = restore_added(&history, &driver, &before, &added, contents);
        if same {
            assert_eq!(compared["unknown"], json!([added]));
            assert_eq!(result["outcome"], "failed", "{result}");
            assert_eq!(fs::read(&added).unwrap(), contents);
        } else {
            assert_eq!(compared["added"], json!([added]));
            assert_eq!(result["outcome"], "deleted", "{result}");
            assert!(!added.exists());
        }
    }

    #[test]
    fn snapshot_diff_does_not_mark_a_directory_as_absent() {
        for tools in PROFILES {
            snapshot_diff_does_not_mark_a_directory_as_absent_on(tools);
        }
    }
    fn snapshot_diff_does_not_mark_a_directory_as_absent_on(tools: Tools) {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let folder = root.join("files");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("config");
        fs::write(&file, "old config").unwrap();
        let (driver, _) = profiled(tools);
        let history = History::open(&root.join("store")).unwrap();
        let snapshot = create_snapshot(
            &history,
            "local",
            &driver,
            "before directory",
            &[folder.to_str().unwrap().into()],
            20,
            4096,
        )
        .unwrap();
        fs::rename(&file, root.join("previous config")).unwrap();
        fs::create_dir(&file).unwrap();
        let compared = dispatch(
            &history,
            SourceKind::Read,
            "history.diff",
            Some("local"),
            Some(&driver),
            json!({"from":{"snapshot":snapshot["id"]}, "to":{"current":true}}),
        )
        .unwrap();
        assert_eq!(compared["removed"], json!([]));
        assert_eq!(compared["unknown"], json!([file]));
        assert!(compared["files"][0].get("currentSha256").is_none());
    }
}

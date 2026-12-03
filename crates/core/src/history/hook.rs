//! Write interceptor that records file history around device writes.
use super::{Capture, History, Version, sha256};
use crate::{
    Result,
    operations::{ReadOperation as R, ReadOutput, ReadSource, WriteOperation as W},
    target::{Driver, absolute_path},
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{Arc, Mutex},
};

thread_local! {
    /// Label stored as `cause` on versions recorded by this thread (e.g. a restore).
    static CAUSE: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Collects versions recorded by this thread while set.
    static COLLECT: RefCell<Option<Vec<Version>>> = const { RefCell::new(None) };
    /// Collects history warnings of writes made by this thread while set.
    static WARNINGS: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    /// Content a restore is about to install at a path (binary restores).
    static KNOWN: RefCell<Option<(String, Arc<Vec<u8>>)>> = const { RefCell::new(None) };
}
/// Run `f` with a cause label, collecting the versions it records and the
/// history warnings of its writes. Writes made by `f` must stay undoable: a
/// write whose previous state cannot be stored on the PC is refused before
/// the device is touched, instead of proceeding with a warning.
pub(crate) fn recording<T>(cause: &str, f: impl FnOnce() -> T) -> (T, Vec<Version>, Vec<String>) {
    CAUSE.with(|c| *c.borrow_mut() = Some(cause.into()));
    COLLECT.with(|c| *c.borrow_mut() = Some(Vec::new()));
    WARNINGS.with(|w| *w.borrow_mut() = Some(Vec::new()));
    let result = f();
    CAUSE.with(|c| *c.borrow_mut() = None);
    let versions = COLLECT.with(|c| c.borrow_mut().take()).unwrap_or_default();
    let warnings = WARNINGS.with(|w| w.borrow_mut().take()).unwrap_or_default();
    (result, versions, warnings)
}
pub(crate) fn with_known<T>(path: &str, bytes: Arc<Vec<u8>>, f: impl FnOnce() -> T) -> T {
    KNOWN.with(|k| *k.borrow_mut() = Some((path.into(), bytes)));
    let result = f();
    KNOWN.with(|k| *k.borrow_mut() = None);
    result
}
fn collect(version: &Version) {
    COLLECT.with(|c| {
        if let Some(list) = c.borrow_mut().as_mut() {
            list.push(version.clone());
        }
    });
}

/// Recently read content keyed by sha256, so a save whose `version` came from
/// an earlier `files.read` needs no extra device read to capture "before".
#[derive(Default)]
struct Cache {
    entries: VecDeque<(String, Arc<Vec<u8>>)>,
    bytes: usize,
}
const CACHE_BYTES: usize = 4 * 1024 * 1024;
impl Cache {
    fn insert(&mut self, bytes: Vec<u8>) {
        if bytes.len() > CACHE_BYTES {
            return;
        }
        let sha = sha256(&bytes);
        if self.entries.iter().any(|(s, _)| *s == sha) {
            return;
        }
        self.bytes += bytes.len();
        self.entries.push_back((sha, Arc::new(bytes)));
        while self.bytes > CACHE_BYTES {
            let Some((_, old)) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= old.len();
        }
    }
    fn get(&self, sha: &str) -> Option<Arc<Vec<u8>>> {
        self.entries
            .iter()
            .find(|(s, _)| s == sha)
            .map(|(_, b)| b.clone())
    }
}

pub(crate) struct Recorder {
    pub(crate) history: Arc<History>,
    pub(crate) device: String,
    reader: ReadSource,
    cache: Mutex<Cache>,
}

/// Record history for every file-changing write made through `driver`.
/// `device` is the stable connection id; `identity` is a non-secret description.
pub fn attach(
    driver: &Driver,
    history: Arc<History>,
    device: &str,
    identity: &Value,
) -> Result<()> {
    history.describe_device(device, identity)?;
    let recorder = Arc::new(Recorder {
        history,
        device: device.into(),
        reader: driver.read.detached(),
        cache: Mutex::new(Cache::default()),
    });
    let observer = recorder.clone();
    driver
        .read
        .set_observer(Some(Arc::new(move |op, _input, output| {
            let bytes = match (op, output) {
                (R::Read, ReadOutput::Json(value)) => {
                    value["content"].as_str().map(|c| c.as_bytes().to_vec())
                }
                (R::Download, ReadOutput::Bytes(bytes)) => Some(bytes.clone()),
                _ => None,
            };
            if let Some(bytes) = bytes
                && let Ok(mut cache) = observer.cache.lock()
            {
                cache.insert(bytes);
            }
        })));
    let interceptor = recorder.clone();
    driver
        .write
        .set_interceptor(Some(Arc::new(move |op, input, proceed| {
            interceptor.intercept(op, input, proceed)
        })));
    Ok(())
}

/// Internal staging names used by transfers and restores are not history.
fn staging(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with(".shell-projection-"))
}
fn path_of(value: &Value) -> Option<String> {
    value.as_str().and_then(|p| absolute_path(p).ok())
}
fn add_warning(result: Value, warnings: &[String]) -> Value {
    if warnings.is_empty() {
        return result;
    }
    WARNINGS.with(|w| {
        if let Some(list) = w.borrow_mut().as_mut() {
            list.extend(warnings.iter().cloned());
        }
    });
    let warning = warnings.join("; ");
    match result {
        Value::Object(mut map) => {
            map.insert("historyWarning".into(), json!(warning));
            Value::Object(map)
        }
        _ => json!({ "historyWarning": warning }),
    }
}

/// One path whose state is recorded around a write.
struct Pending {
    before: Option<Version>,
    after: Option<Capture>,
}
/// One planned path: (path, before capture, after capture known before the
/// write, after from the result?, before only inferred from the operation?).
/// An inferred "absent" (create, install with `expected: null`, rename
/// destination) holds only if the write succeeds.
type Plan = (String, Capture, Option<Capture>, bool, bool);
/// Close a before version of a write that failed or was not made. An
/// inferred state was never observed, so it is recorded as not captured:
/// restoring "absent" there could delete a file that existed.
fn failed(history: &History, before: &mut Version, inferred: bool, error: &str) -> Result<()> {
    if inferred {
        before.state = super::State::Skipped;
        before.reason = Some("not captured: the write failed, so the path may have existed".into());
    }
    history.finish(before, Err(error)).map(|_| ())
}

impl Recorder {
    fn stat(&self, path: &str) -> Result<Value> {
        self.reader.invoke(R::Stat, json!(path))?.json()
    }
    /// Capture a regular file's current content (text or binary).
    pub(crate) fn capture_regular(&self, path: &str, stat: &Value) -> Capture {
        let size = stat["size"].as_u64().unwrap_or(0);
        let mode = stat["mode"].as_str().map(str::to_owned);
        if size > self.history.config.max_file_bytes {
            return Capture::Skipped {
                reason: format!(
                    "larger than maxFileBytes ({} bytes)",
                    self.history.config.max_file_bytes
                ),
                size: Some(size),
                mode,
            };
        }
        match self
            .reader
            .invoke(R::Download, json!(path))
            .and_then(ReadOutput::bytes)
        {
            Ok(bytes) => Capture::Present {
                sha: sha256(&bytes),
                size: bytes.len() as u64,
                mode,
                bytes: Some(Arc::new(bytes)),
            },
            Err(error) => Capture::Skipped {
                reason: format!("capture failed: {error}"),
                size: Some(size),
                mode,
            },
        }
    }
    /// Current state of a path for recording; `None` for non-regular files.
    fn capture_path(&self, path: &str) -> Option<Capture> {
        match self.stat(path) {
            Ok(stat) if stat["exists"] != true => Some(Capture::Absent),
            Ok(stat) if stat["type"] == "file" => Some(self.capture_regular(path, &stat)),
            Ok(_) => None,
            Err(error) => Some(Capture::Skipped {
                reason: format!("capture failed: {error}"),
                size: None,
                mode: None,
            }),
        }
    }
    fn from_content(content: &str) -> Capture {
        Capture::Present {
            sha: sha256(content.as_bytes()),
            size: content.len() as u64,
            mode: None,
            bytes: Some(Arc::new(content.as_bytes().to_vec())),
        }
    }
    /// "Before" for files.write: reuse content already in hand where possible.
    fn capture_for_save(&self, path: &str, version: &str) -> Capture {
        if let Some(bytes) = self.cache.lock().ok().and_then(|c| c.get(version)) {
            return Capture::Present {
                sha: version.into(),
                size: bytes.len() as u64,
                mode: None,
                bytes: Some(bytes),
            };
        }
        // Keep the bytes: the blob may be pruned by another process before
        // the "before" manifest is written.
        if self.history.has_blob(&self.device, version)
            && let Ok(bytes) = self.history.blob(&self.device, version)
        {
            return Capture::Present {
                sha: version.into(),
                size: bytes.len() as u64,
                mode: None,
                bytes: Some(Arc::new(bytes)),
            };
        }
        match self
            .reader
            .invoke(R::Read, json!(path))
            .and_then(ReadOutput::json)
        {
            Ok(value) => Self::from_content(value["content"].as_str().unwrap_or("")),
            Err(error) => Capture::Skipped {
                reason: format!("capture failed: {error}"),
                size: None,
                mode: None,
            },
        }
    }

    fn intercept(
        &self,
        op: W,
        input: Value,
        proceed: &dyn Fn(Value) -> Result<Value>,
    ) -> Result<Value> {
        let operation = serde_json::to_value(op)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let mut plan: Vec<Plan> = Vec::new();
        match op {
            W::Save => {
                if let (Some(path), Some(version)) =
                    (path_of(&input["path"]), input["version"].as_str())
                    && !staging(&path)
                {
                    let before = self.capture_for_save(&path, version);
                    plan.push((path, before, None, true, false));
                }
            }
            W::Create => {
                if let Some(path) = path_of(&input["path"])
                    && !staging(&path)
                {
                    // Create never overwrites, so success implies the path was absent.
                    plan.push((path, Capture::Absent, None, true, true));
                }
            }
            W::Remove => {
                if let Some(path) = path_of(&input["path"])
                    && input["directory"] != true
                    && !staging(&path)
                    && let Some(before) = self.capture_path(&path)
                    && !matches!(before, Capture::Absent)
                {
                    plan.push((path, before, Some(Capture::Absent), false, false));
                }
            }
            W::Rename => {
                if let (Some(from), Some(to)) = (path_of(&input["from"]), path_of(&input["to"]))
                    && !staging(&from)
                    && let Some(before) = self.capture_path(&from)
                    && !matches!(before, Capture::Absent)
                {
                    plan.push((from, before.clone(), Some(Capture::Absent), false, false));
                    plan.push((to, Capture::Absent, Some(before), false, true));
                }
            }
            W::Install => {
                if let (Some(from), Some(to)) = (path_of(&input["from"]), path_of(&input["to"]))
                    && self.stat(&from).is_ok_and(|s| s["type"] == "file")
                {
                    let inferred = input["expected"].is_null();
                    let before = if inferred {
                        Some(Capture::Absent)
                    } else {
                        self.capture_path(&to)
                    };
                    if let Some(before) = before {
                        let known = KNOWN.with(|k| k.borrow().clone());
                        let after = match known {
                            Some((path, bytes)) if path == to => Capture::Present {
                                sha: sha256(&bytes),
                                size: bytes.len() as u64,
                                mode: None,
                                bytes: Some(bytes),
                            },
                            _ => Capture::Skipped {
                                reason: "content installed by a transfer is not captured".into(),
                                size: None,
                                mode: None,
                            },
                        };
                        plan.push((to, before, Some(after), false, inferred));
                    }
                }
            }
            _ => {}
        }
        if plan.is_empty() {
            return proceed(input);
        }
        let mut warnings = Vec::new();
        let cause = CAUSE.with(|c| c.borrow().clone());
        // Writes made under `recording` (restores) must stay undoable.
        let strict = cause.is_some();
        if strict {
            for (path, before, ..) in &plan {
                let reason = match before {
                    Capture::Skipped { reason, .. } => Some(reason.clone()),
                    Capture::Present { size, .. } if *size > self.history.config.max_file_bytes => {
                        Some(format!(
                            "larger than maxFileBytes ({} bytes)",
                            self.history.config.max_file_bytes
                        ))
                    }
                    _ => None,
                };
                if let Some(reason) = reason {
                    return Err(format!(
                        "history: the current content of {path} cannot be stored on the PC ({reason}), so this change could not be undone; nothing was written"
                    ));
                }
            }
        }
        let change = super::new_id('c');
        let mut pending = Vec::new();
        for (path, before, after, ..) in &plan {
            if let Capture::Skipped { reason, .. } = before
                && reason.starts_with("capture failed")
            {
                warnings.push(format!(
                    "history: previous content of {path} not stored ({reason})"
                ));
            }
            match self.history.begin(
                &self.device,
                path,
                &operation,
                &change,
                before,
                cause.clone(),
            ) {
                Ok(version) => pending.push(Pending {
                    before: Some(version),
                    after: after.clone(),
                }),
                Err(error) if strict => {
                    let refusal = format!(
                        "history: the current state of {path} could not be stored on the PC ({error}), so this change could not be undone; nothing was written"
                    );
                    for ((.., inferred), item) in plan.iter().zip(pending.iter_mut()) {
                        if let Some(before) = item.before.as_mut() {
                            let _ = failed(&self.history, before, *inferred, &refusal);
                        }
                    }
                    return Err(refusal);
                }
                Err(error) => {
                    warnings.push(format!("history: could not record {path}: {error}"));
                    pending.push(Pending {
                        before: None,
                        after: None,
                    });
                }
            }
        }
        let result = proceed(input);
        for ((path, _, _, from_result, inferred), item) in plan.iter().zip(pending.iter_mut()) {
            let Some(before) = item.before.as_mut() else {
                continue;
            };
            let outcome = match &result {
                Err(error) => failed(&self.history, before, *inferred, error).map(|_| None),
                Ok(value) => {
                    let after = if *from_result {
                        // The write already verified and returned the new content.
                        value["content"].as_str().map(Self::from_content)
                    } else {
                        item.after.clone()
                    };
                    self.history.finish(before, Ok(after.as_ref()))
                }
            };
            match outcome {
                Ok(after) => {
                    collect(before);
                    if let Some(after) = after {
                        collect(&after);
                    }
                }
                Err(error) => warnings.push(format!("history: could not record {path}: {error}")),
            }
        }
        result.map(|value| add_warning(value, &warnings))
    }
}

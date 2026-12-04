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
    /// Content a restore is about to install at a path (binary restores), or
    /// already has there while it changes only the mode.
    static KNOWN: RefCell<Option<(String, Arc<Vec<u8>>)>> = const { RefCell::new(None) };
    /// The regular file a restore observed at a path it is about to delete
    /// or overwrite: its sha256, or `None` when it could not be hashed.
    static OBSERVED: RefCell<Option<(String, Option<String>)>> = const { RefCell::new(None) };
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
/// Run `f`, a restore's writes over the regular file it observed at `path`
/// with content `sha`. A recorded write that deletes or overwrites `path`
/// is refused unless the undo copy history stores is that content.
pub(crate) fn with_observed<T>(path: &str, sha: Option<String>, f: impl FnOnce() -> T) -> T {
    OBSERVED.with(|o| *o.borrow_mut() = Some((path.into(), sha)));
    let result = f();
    OBSERVED.with(|o| *o.borrow_mut() = None);
    result
}
/// Why a write that deletes or overwrites the path a restore observed (see
/// [`with_observed`]) must not run: history reads the path again to store
/// the undo copy, and by then it may hold something else (momentarily
/// absent because its directory was moved away, or another file), while the
/// device re-tests only the state the restore observed. `None` when the
/// planned undo copy is the observed content, or when it is not stored at
/// all (`plan` then holds a `skipped` state, which strict mode refuses).
fn unobserved(op: W, input: &Value, plan: &[Plan]) -> Option<String> {
    let (path, observed) = OBSERVED.with(|o| o.borrow().clone())?;
    let target = match op {
        W::Remove | W::Save => path_of(&input["path"]),
        W::Install => path_of(&input["to"]),
        _ => None,
    }?;
    if target != path {
        return None;
    }
    let stored = match plan.iter().find(|p| p.path == path).map(|p| &p.before) {
        Some(Capture::Skipped { .. }) => return None,
        Some(Capture::Present { sha, .. }) => Some(sha),
        Some(Capture::Absent) | None => None,
    };
    match (observed, stored) {
        (Some(observed), Some(stored)) if observed == *stored => None,
        (None, Some(_)) => Some(format!(
            "history: the current content of {path} could not be hashed to compare it with the copy stored on the PC, so this change could not be undone; nothing was written"
        )),
        _ => Some(format!(
            "CONFLICT: history: {path} changed while its current content was being stored on the PC, so the stored copy is not what this change would replace; nothing was written"
        )),
    }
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

/// Internal staging names generated by saves, transfers and restores
/// (`.shell-projection-[transfer-|restore-]<uuid hex>`) are not history,
/// nor is anything below one (a directory transfer builds its tree inside
/// its staging directory). Other names that merely start the same way are
/// ordinary files.
pub(crate) fn staging(path: &str) -> bool {
    path.split('/').any(|name| {
        name.strip_prefix(".shell-projection-").is_some_and(|rest| {
            let id = ["transfer-", "restore-"]
                .iter()
                .find_map(|kind| rest.strip_prefix(kind))
                .unwrap_or(rest);
            id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    })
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
struct Plan {
    path: String,
    before: Capture,
    /// The after state, when it is known before the write.
    after: Option<Capture>,
    /// The after state is the content the write returns.
    after_from_result: bool,
    /// `before` is inferred from the operation, not observed. An inferred
    /// "absent" (create, install with `expected: null`, rename destination)
    /// holds only if the write succeeds.
    inferred: bool,
}
impl Plan {
    fn new(path: String, before: Capture, after: Option<Capture>) -> Self {
        Self {
            path,
            before,
            after,
            after_from_result: false,
            inferred: false,
        }
    }
}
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
                reason: super::too_large(self.history.config.max_file_bytes),
                size: Some(size),
                mode,
            };
        }
        match self
            .reader
            .invoke(R::Download, json!(path))
            .and_then(ReadOutput::bytes)
        {
            Ok(bytes) => Capture::present(sha256(&bytes), Arc::new(bytes), mode),
            Err(error) => Capture::failed(&error, Some(size), mode),
        }
    }
    /// Current state of a path for recording; `None` for non-regular files.
    fn capture_path(&self, path: &str) -> Option<Capture> {
        match self.stat(path) {
            Ok(stat) if stat["exists"] != true => Some(Capture::Absent),
            Ok(stat) if stat["type"] == "file" => Some(self.capture_regular(path, &stat)),
            Ok(_) => None,
            Err(error) => Some(Capture::failed(&error, None, None)),
        }
    }
    fn from_content(content: &str) -> Capture {
        let bytes = content.as_bytes();
        Capture::present(sha256(bytes), Arc::new(bytes.to_vec()), None)
    }
    /// The content a restore declared for `path` with [`with_known`], if any.
    fn known(path: &str) -> Option<Capture> {
        KNOWN
            .with(|k| k.borrow().clone())
            .filter(|(known, _)| known == path)
            .map(|(_, bytes)| Capture::present(sha256(&bytes), bytes, None))
    }
    /// "Before" for files.write: reuse content already in hand where possible.
    fn capture_for_save(&self, path: &str, version: &str) -> Capture {
        if let Some(bytes) = self.cache.lock().ok().and_then(|c| c.get(version)) {
            return Capture::present(version.into(), bytes, None);
        }
        // Keep the bytes: the blob may be pruned by another process before
        // the "before" manifest is written. A blob that is not stored (or
        // an invalid `version`) is an error here.
        if let Ok(bytes) = self.history.blob(&self.device, version) {
            return Capture::present(version.into(), Arc::new(bytes), None);
        }
        match self
            .reader
            .invoke(R::Read, json!(path))
            .and_then(ReadOutput::json)
        {
            Ok(value) => Self::from_content(value["content"].as_str().unwrap_or("")),
            Err(error) => Capture::failed(&error, None, None),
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
        let cause = CAUSE.with(|c| c.borrow().clone());
        // Writes made under `recording` (restores) must stay undoable.
        let strict = cause.is_some();
        let mut plan: Vec<Plan> = Vec::new();
        // Why an install could not be planned for recording, if it could not.
        let mut unplanned: Option<String> = None;
        match op {
            W::Save => {
                if let (Some(path), Some(version)) =
                    (path_of(&input["path"]), input["version"].as_str())
                    && !staging(&path)
                {
                    let before = self.capture_for_save(&path, version);
                    plan.push(Plan {
                        after_from_result: true,
                        ..Plan::new(path, before, None)
                    });
                }
            }
            W::Create => {
                if let Some(path) = path_of(&input["path"])
                    && !staging(&path)
                {
                    // Create never overwrites, so success implies the path was absent.
                    plan.push(Plan {
                        after_from_result: true,
                        inferred: true,
                        ..Plan::new(path, Capture::Absent, None)
                    });
                }
            }
            W::Remove => {
                if let Some(path) = path_of(&input["path"])
                    && input["directory"] != true
                    && !staging(&path)
                    && let Some(before) = self.capture_path(&path)
                    && !matches!(before, Capture::Absent)
                {
                    plan.push(Plan::new(path, before, Some(Capture::Absent)));
                }
            }
            W::Rename => {
                if let (Some(from), Some(to)) = (path_of(&input["from"]), path_of(&input["to"]))
                    && !staging(&from)
                    && let Some(before) = self.capture_path(&from)
                    && !matches!(before, Capture::Absent)
                {
                    plan.push(Plan::new(from, before.clone(), Some(Capture::Absent)));
                    plan.push(Plan {
                        inferred: true,
                        ..Plan::new(to, Capture::Absent, Some(before))
                    });
                }
            }
            W::Install => {
                if let (Some(from), Some(to)) = (path_of(&input["from"]), path_of(&input["to"])) {
                    // Installed directories (transfers) are not recorded.
                    let source = match self.stat(&from) {
                        Ok(stat) if stat["type"] == "file" => Ok(()),
                        Ok(stat) => Err(format!(
                            "the staged copy {from} is a {}, not a regular file",
                            stat["type"].as_str().unwrap_or("missing path")
                        )),
                        Err(error) => Err(format!("the staged copy could not be checked: {error}")),
                    };
                    let inferred = input["expected"].is_null();
                    let before = source.and_then(|()| {
                        if inferred {
                            Ok(Capture::Absent)
                        } else {
                            self.capture_path(&to)
                                .ok_or_else(|| format!("{to} is not a regular file"))
                        }
                    });
                    match before {
                        Ok(before) => {
                            let after = Self::known(&to).unwrap_or_else(|| Capture::Skipped {
                                reason: "content installed by a transfer is not captured".into(),
                                size: None,
                                mode: None,
                            });
                            plan.push(Plan {
                                inferred,
                                ..Plan::new(to, before, Some(after))
                            });
                        }
                        Err(reason) => {
                            unplanned = Some(format!(
                                "history: the current state of {to} could not be stored on the PC ({reason}), so this change could not be undone; nothing was written"
                            ))
                        }
                    }
                }
            }
            W::Chmod => {
                // A restore that only changes the mode of content it knows
                // (`with_known`) records the change, so it can be undone.
                // The restore fills in the modes before and after.
                if let Some(path) = path_of(&input["path"])
                    && let Some(content) = Self::known(&path)
                {
                    plan.push(Plan::new(path, content.clone(), Some(content)));
                }
            }
            _ => {}
        }
        if strict && let Some(refusal) = unobserved(op, &input, &plan) {
            return Err(refusal);
        }
        if plan.is_empty() {
            // A restore installs only regular files, and only recorded.
            if strict && let Some(refusal) = unplanned {
                return Err(refusal);
            }
            return proceed(input);
        }
        let mut warnings = Vec::new();
        if strict {
            for Plan { path, before, .. } in &plan {
                let reason = match before {
                    Capture::Skipped { reason, .. } => Some(reason.clone()),
                    Capture::Present { size, .. } if *size > self.history.config.max_file_bytes => {
                        Some(super::too_large(self.history.config.max_file_bytes))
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
        // The before version recorded for each plan entry (`None`: not recorded).
        let mut recorded: Vec<Option<Version>> = Vec::new();
        for Plan { path, before, .. } in &plan {
            if let Capture::Skipped { reason, .. } = before
                && reason.starts_with(super::CAPTURE_FAILED)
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
                Ok(version) => recorded.push(Some(version)),
                Err(error) if strict => {
                    let refusal = format!(
                        "history: the current state of {path} could not be stored on the PC ({error}), so this change could not be undone; nothing was written"
                    );
                    for (item, before) in plan.iter().zip(recorded.iter_mut()) {
                        if let Some(before) = before.as_mut() {
                            let _ = failed(&self.history, before, item.inferred, &refusal);
                        }
                    }
                    return Err(refusal);
                }
                Err(error) => {
                    warnings.push(format!("history: could not record {path}: {error}"));
                    recorded.push(None);
                }
            }
        }
        let result = proceed(input);
        for (item, before) in plan.iter().zip(recorded.iter_mut()) {
            let Some(before) = before.as_mut() else {
                continue;
            };
            let outcome = match &result {
                Err(error) => failed(&self.history, before, item.inferred, error).map(|_| None),
                Ok(value) => {
                    let after = if item.after_from_result {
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
                Err(error) => {
                    warnings.push(format!("history: could not record {}: {error}", item.path))
                }
            }
        }
        result.map(|value| add_warning(value, &warnings))
    }
}

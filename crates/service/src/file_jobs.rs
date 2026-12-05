use crate::{Event, Result, Service, devices, valid_session};
use serde_json::{Value, json};
use shell_projection_core::{
    api::{SessionRef, require},
    file_jobs::{PendingRemoval, TransferOptions, transfer_with_pending},
    operations::ReadOperation as R,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
pub struct Job {
    pub cancel: AtomicBool,
    pub status: Mutex<Value>,
    /// Held through a publish, emit included, so that the job's events
    /// reach the host in revision order although `status` is not held while
    /// the host emits.
    pub emitting: Mutex<()>,
}
#[derive(Default)]
pub struct Jobs {
    pub entries: Mutex<BTreeMap<u64, Arc<Job>>>,
    next: AtomicU64,
}
/// The job request as submitted. Retry sends these back, so progress never changes them.
const REQUEST: [&str; 5] = ["id", "kind", "source", "destination", "input"];
/// Merge `patch` into the job status and emit the new status. The host may
/// block in `emit`, so it is called after `status` is released (readers such
/// as `device-job-list` do not wait for it) and with `emitting` held.
pub(crate) fn publish(service: &Service, job: &Job, patch: Value) {
    let _emitting = job.emitting.lock();
    let snapshot = if let Ok(mut status) = job.status.lock() {
        for (key, value) in patch.as_object().into_iter().flatten() {
            if REQUEST.contains(&key.as_str()) {
                continue;
            }
            if key == "completed" || key == "skipped" {
                status[format!("{key}Paths")]
                    .as_array_mut()
                    .unwrap()
                    .push(value.clone());
            } else if key == "warning" {
                // Something the job did differently from the request (a
                // setuid bit not kept, a mode the device did not apply).
                if !status["warnings"].is_array() {
                    status["warnings"] = json!([]);
                }
                status["warnings"]
                    .as_array_mut()
                    .unwrap()
                    .push(value.clone());
            } else if key == "copied" {
                // Installed copies. A cut root listed here but not completed
                // still has its source: Retry only finishes the removal.
                if !status["copiedPaths"].is_array() {
                    status["copiedPaths"] = json!([]);
                }
                status["copiedPaths"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"path":value,"target":patch["target"]}));
            } else {
                status[key] = value.clone();
            }
        }
        status["revision"] = json!(status["revision"].as_u64().unwrap_or(0) + 1);
        status.clone()
    } else {
        return;
    };
    service.emit(Event::Job(snapshot));
}
fn current(service: &Service, value: &Value) -> Result<Arc<crate::Session>> {
    let reference: SessionRef = serde_json::from_value(value.clone())
        .map_err(|_| "INVALID_REQUEST: 缺少 session id / generation")?;
    let s = devices::session(service, &reference.id)?;
    if s.generation != reference.generation {
        return Err("STALE_SESSION: 裝置連線已變更".into());
    }
    Ok(s)
}
pub fn dispatch(service: &Arc<Service>, command: &str, payload: Value) -> Result<Value> {
    let state = service;
    match command {
        "device-job-list" => {
            return Ok(json!(
                state
                    .jobs
                    .entries
                    .lock()
                    .map_err(|_| "Job 鎖錯誤")?
                    .values()
                    .filter_map(|j| j.status.lock().ok().map(|v| v.clone()))
                    .collect::<Vec<_>>()
            ));
        }
        "device-job-cancel" => {
            let id = payload["id"].as_u64().ok_or("Job ID 無效")?;
            let jobs = state.jobs.entries.lock().map_err(|_| "Job 鎖錯誤")?;
            let job = jobs.get(&id).ok_or("找不到工作")?;
            job.cancel.store(true, Ordering::SeqCst);
            return Ok(Value::Null);
        }
        "device-job-start" => {}
        _ => return Err("UNSUPPORTED_OPERATION: 未知檔案工作".into()),
    }
    if payload["apiVersion"] != 1 {
        return Err("INVALID_REQUEST: 不支援的 API 版本".into());
    }
    let kind = payload["kind"].as_str().ok_or("工作類型無效")?.to_string();
    let source = current(service, &payload["source"])?;
    let source_caps = source
        .driver
        .capabilities(&*source.info.lock().map_err(|_| "裝置資訊鎖錯誤")?);
    let destination = if kind == "transfer" {
        Some(current(service, &payload["destination"])?)
    } else {
        None
    };
    let options = if kind == "transfer" {
        for op in ["files.stat", "files.list", "files.chunk"] {
            require(&source_caps, op)?;
        }
        let dest = destination.as_ref().unwrap();
        let caps = dest
            .driver
            .capabilities(&*dest.info.lock().map_err(|_| "裝置資訊鎖錯誤")?);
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
            require(&caps, op)?;
        }
        // `finish`: cut roots whose copy an earlier job installed (Retry).
        let mut input = payload["input"].clone();
        let finish = match input.as_object_mut().and_then(|o| o.remove("finish")) {
            None | Some(Value::Null) => Vec::new(),
            Some(value) => serde_json::from_value::<Vec<PendingRemoval>>(value)
                .map_err(|_| "INVALID_REQUEST: 傳輸參數格式無效")?,
        };
        let opts: TransferOptions =
            serde_json::from_value(input).map_err(|_| "INVALID_REQUEST: 傳輸參數格式無效")?;
        if opts.cut {
            require(&source_caps, "files.remove")?;
            if source.profile_id != dest.profile_id {
                // A cut between two sessions renames its source aside to
                // prove it is not its own copy (`remove_across_sessions`).
                require(&source_caps, "files.rename")?;
                require(&source_caps, "files.mkdir")?;
            }
        }
        Some((opts, finish))
    } else if kind == "search" {
        require(&source_caps, "files.search")?;
        if payload["input"]["mode"] == "content" && source_caps["limits"]["searchContent"] != true {
            return Err("UNSUPPORTED_OPERATION: 此 session 未提供內容搜尋（需要 grep）".into());
        }
        None
    } else {
        return Err("INVALID_REQUEST: 未知工作類型".into());
    };
    let mut jobs = state.jobs.entries.lock().map_err(|_| "Job 鎖錯誤")?;
    // `retryOf`: the job this one retries. A job is retried once; a second
    // request would replay its original input.
    let retry_of = match payload["retryOf"].as_u64() {
        Some(id) => jobs.get(&id).cloned(),
        None => None,
    };
    if let Some(original) = &retry_of {
        let status = original.status.lock().map_err(|_| "Job 鎖錯誤")?;
        if status["retriedBy"].is_u64() {
            return Err("CONFLICT: 此工作已重試過".into());
        }
        if !matches!(status["state"].as_str(), Some("failed" | "cancelled")) {
            return Err("CONFLICT: 只有失敗或已取消的工作可以重試".into());
        }
    }
    let running = jobs
        .values()
        .filter(|j| j.status.lock().is_ok_and(|s| s["state"] == "running"))
        .count();
    if running >= 4 {
        return Err("LIMIT_EXCEEDED: 最多同時執行 4 個檔案工作".into());
    }
    if jobs.len() >= 64 {
        let old = jobs
            .iter()
            .find(|(_, j)| j.status.lock().is_ok_and(|s| s["state"] != "running"))
            .map(|(id, _)| *id);
        if let Some(id) = old {
            jobs.remove(&id);
        }
    }
    let id = state.jobs.next.fetch_add(1, Ordering::SeqCst) + 1;
    let job = Arc::new(Job {
        cancel: AtomicBool::new(false),
        status: Mutex::new(
            json!({"id":id,"kind":kind,"state":"running","source":payload["source"],"destination":payload["destination"],"input":payload["input"],"bytes":0,"total":0,"completedPaths":[],"skippedPaths":[],"copiedPaths":[],"warnings":[]}),
        ),
        emitting: Mutex::new(()),
    });
    jobs.insert(id, job.clone());
    if let Some(original) = &retry_of
        && let Ok(mut status) = original.status.lock()
    {
        status["retriedBy"] = json!(id);
    }
    drop(jobs);
    if let Some(original) = retry_of {
        publish(service, &original, json!({"retriedBy":id}));
    }
    let handle = service.clone();
    let input = payload["input"].clone();
    std::thread::spawn(move || {
        let check = || {
            if job.cancel.load(Ordering::SeqCst) {
                return Err("CANCELLED: 使用者取消工作".into());
            }
            if !valid_session(&handle, &source)
                || destination
                    .as_ref()
                    .is_some_and(|d| !valid_session(&handle, d))
            {
                return Err("STALE_SESSION: 連線已變更，工作停止；不會自動重播".into());
            }
            Ok(())
        };
        let result = (|| -> Result<Value> {
            check()?;
            if let Some((options, finish)) = options {
                let dest = destination.as_ref().unwrap();
                let _source = source
                    .writes
                    .try_lock()
                    .map_err(|_| "來源裝置正在修改，請稍後重試")?;
                let _dest = if source.profile_id == dest.profile_id {
                    None
                } else {
                    Some(
                        dest.writes
                            .try_lock()
                            .map_err(|_| "目的裝置正在修改，請稍後重試")?,
                    )
                };
                transfer_with_pending(
                    &source.driver,
                    &dest.driver,
                    &options,
                    &finish,
                    source.profile_id == dest.profile_id,
                    &check,
                    &|patch| publish(&handle, &job, patch),
                )?;
                Ok(Value::Null)
            } else {
                let result = source.driver.read.invoke(R::Search, input)?.json()?;
                check()?;
                Ok(result)
            }
        })();
        match result {
            Ok(result) => publish(&handle, &job, json!({"state":"completed","result":result})),
            Err(error) => {
                let code = shell_projection_core::api::ApiError::from(error.clone()).code;
                publish(
                    &handle,
                    &job,
                    json!({"state":if code=="CANCELLED"{"cancelled"}else{"failed"},"error":error,"code":code}),
                );
            }
        }
    });
    Ok(json!({"id":id}))
}
pub fn active(service: &Service) -> bool {
    service
        .jobs
        .entries
        .lock()
        .map(|jobs| {
            jobs.values()
                .any(|j| j.status.lock().is_ok_and(|s| s["state"] == "running"))
        })
        .unwrap_or(true)
}
pub fn cancel_all(service: &Service) {
    if let Ok(jobs) = service.jobs.entries.lock() {
        for job in jobs.values() {
            job.cancel.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Host, Prompt, ServiceConfig};

    struct QuietHost;
    impl Host for QuietHost {
        fn emit(&self, _: Event) -> bool {
            true
        }
        fn confirm(&self, _: Prompt) -> bool {
            false
        }
    }

    #[test]
    fn warnings_accumulate_in_the_job_status() {
        let data = std::env::temp_dir().join(format!(
            "sp-service-job-warnings-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        let service = Service::new(
            ServiceConfig {
                data_dir: data.clone(),
                app_dir_override: None,
                #[cfg(debug_assertions)]
                test_root: None,
            },
            Arc::new(QuietHost),
        );
        let job = Job {
            cancel: AtomicBool::new(false),
            status: Mutex::new(json!({"id":1,"completedPaths":[],"skippedPaths":[]})),
            emitting: Mutex::new(()),
        };
        publish(&service, &job, json!({"warning":"one"}));
        publish(&service, &job, json!({"warning":"two"}));
        let status = job.status.lock().unwrap().clone();
        assert_eq!(status["warnings"], json!(["one", "two"]));
        assert!(status.get("warning").is_none(), "{status}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn progress_never_rewrites_the_job_request() {
        let data = std::env::temp_dir().join(format!(
            "sp-service-job-request-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        let service = Service::new(
            ServiceConfig {
                data_dir: data.clone(),
                app_dir_override: None,
                #[cfg(debug_assertions)]
                test_root: None,
            },
            Arc::new(QuietHost),
        );
        let request = json!({"id":1,"kind":"transfer","source":{"id":"a","generation":1},"destination":{"id":"b","generation":2},"input":{"paths":["/x"],"directory":"/d","conflict":"error"}});
        let mut status = request.clone();
        status["completedPaths"] = json!([]);
        status["skippedPaths"] = json!([]);
        let job = Job {
            cancel: AtomicBool::new(false),
            status: Mutex::new(status),
            emitting: Mutex::new(()),
        };
        publish(
            &service,
            &job,
            json!({"id":9,"kind":"search","source":"/x","destination":"/d/x","input":null,"completed":"/x","phase":"committed"}),
        );
        let status = job.status.lock().unwrap().clone();
        for key in REQUEST {
            assert_eq!(status[key], request[key], "{key}");
        }
        assert_eq!(status["completedPaths"], json!(["/x"]));
        assert_eq!(status["phase"], "committed");
        let _ = std::fs::remove_dir_all(&data);
    }

    fn service_with(name: &str, host: Arc<dyn Host>) -> (Arc<Service>, std::path::PathBuf) {
        let data = std::env::temp_dir().join(format!(
            "sp-service-job-{name}-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        let service = Service::new(
            ServiceConfig {
                data_dir: data.clone(),
                app_dir_override: None,
                #[cfg(debug_assertions)]
                test_root: None,
            },
            host,
        );
        (service, data)
    }

    /// A front end whose emit does not return (a renderer that stopped
    /// reading) holds up the job that publishes, but not `device-job-list`.
    #[test]
    fn job_list_answers_while_the_host_blocks_an_emit() {
        use std::{sync::mpsc, time::Duration};
        struct Blocking {
            entered: Mutex<mpsc::Sender<()>>,
            release: Mutex<mpsc::Receiver<()>>,
        }
        impl Host for Blocking {
            fn emit(&self, event: Event) -> bool {
                if matches!(event, Event::Job(_)) {
                    let _ = self.entered.lock().unwrap().send(());
                    let _ = self.release.lock().unwrap().recv();
                }
                true
            }
            fn confirm(&self, _: Prompt) -> bool {
                false
            }
        }
        let (entered, emitting) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (service, data) = service_with(
            "blocking-emit",
            Arc::new(Blocking {
                entered: Mutex::new(entered),
                release: Mutex::new(released),
            }),
        );
        let job = Arc::new(Job {
            cancel: AtomicBool::new(false),
            status: Mutex::new(
                json!({"id":1,"state":"running","bytes":0,"completedPaths":[],"skippedPaths":[]}),
            ),
            emitting: Mutex::new(()),
        });
        service.jobs.entries.lock().unwrap().insert(1, job.clone());
        let publisher = {
            let (service, job) = (service.clone(), job.clone());
            std::thread::spawn(move || publish(&service, &job, json!({"bytes":5})))
        };
        emitting
            .recv_timeout(Duration::from_secs(10))
            .expect("the publish reached the host");
        let (answer, answered) = mpsc::channel();
        let lister = {
            let service = service.clone();
            std::thread::spawn(move || {
                let _ = answer.send(dispatch(&service, "device-job-list", Value::Null));
            })
        };
        let listed = answered.recv_timeout(Duration::from_secs(10));
        release.send(()).unwrap();
        publisher.join().unwrap();
        lister.join().unwrap();
        let listed = listed
            .expect("device-job-list hung while the host blocked an emit")
            .unwrap();
        assert_eq!(listed[0]["bytes"], 5, "{listed}");
        assert_eq!(listed[0]["revision"], 1, "{listed}");
        service.shutdown();
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Publishes from two threads (the job and a Retry marking it) reach the
    /// host in revision order.
    #[test]
    fn concurrent_publishes_are_emitted_in_revision_order() {
        struct Recording(Mutex<Vec<u64>>);
        impl Host for Recording {
            fn emit(&self, event: Event) -> bool {
                if let Event::Job(status) = event {
                    std::thread::yield_now();
                    self.0
                        .lock()
                        .unwrap()
                        .push(status["revision"].as_u64().unwrap());
                }
                true
            }
            fn confirm(&self, _: Prompt) -> bool {
                false
            }
        }
        let host = Arc::new(Recording(Mutex::new(Vec::new())));
        let (service, data) = service_with("emit-order", host.clone());
        let job = Arc::new(Job {
            cancel: AtomicBool::new(false),
            status: Mutex::new(json!({"id":1,"completedPaths":[],"skippedPaths":[]})),
            emitting: Mutex::new(()),
        });
        let threads: Vec<_> = (0..2)
            .map(|n| {
                let (service, job) = (service.clone(), job.clone());
                std::thread::spawn(move || {
                    for i in 0..500 {
                        publish(&service, &job, json!({"bytes":i,"thread":n}));
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let revisions = host.0.lock().unwrap().clone();
        assert_eq!(revisions, (1..=1000).collect::<Vec<u64>>());
        service.shutdown();
        let _ = std::fs::remove_dir_all(&data);
    }

    #[cfg(target_os = "macos")]
    fn wait_for_end(service: &Arc<Service>, id: u64) -> Value {
        for _ in 0..600 {
            let jobs = dispatch(service, "device-job-list", Value::Null).unwrap();
            let job = jobs
                .as_array()
                .unwrap()
                .iter()
                .find(|job| job["id"] == id)
                .cloned()
                .unwrap();
            if job["state"] != "running" {
                return job;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("job {id} did not finish");
    }

    /// The renderer's Retry (device-files.js) re-submits the stored job:
    /// `{kind, source: job.source, destination: job.destination, input}` with the
    /// completed roots removed from `input.paths`. For a cut, roots that were
    /// copied (or were already pending) but not completed move to
    /// `input.finish`, so only their removal is finished.
    #[cfg(target_os = "macos")]
    fn retry_request(job: &Value) -> Value {
        let mut input = job["input"].clone();
        let completed = job["completedPaths"].as_array().unwrap().clone();
        let pending: Vec<Value> = if input["cut"] == true {
            input["finish"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(job["copiedPaths"].as_array().into_iter().flatten())
                .filter(|item| !completed.contains(&item["path"]))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        input["paths"] = json!(
            input["paths"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|path| !completed.contains(path)
                    && !pending.iter().any(|item| item["path"] == **path))
                .collect::<Vec<_>>()
        );
        if pending.is_empty() {
            input.as_object_mut().unwrap().remove("finish");
        } else {
            input["finish"] = json!(pending);
        }
        json!({"apiVersion":1,"kind":job["kind"],"source":job["source"],"destination":job["destination"],"input":input})
    }

    /// A local shell that refuses every command naming `forbidden`: the
    /// source endpoint is never sent the destination folder, and the reverse,
    /// so swapped endpoints fail instead of passing unnoticed on one machine.
    #[cfg(target_os = "macos")]
    struct Fenced {
        local: shell_projection_core::transport::LocalTransport,
        forbidden: String,
    }
    #[cfg(target_os = "macos")]
    impl shell_projection_core::transport::Transport for Fenced {
        fn exec(
            &self,
            command: &str,
            options: shell_projection_core::transport::ExecOptions,
        ) -> Result<shell_projection_core::transport::CommandOutput> {
            if command.contains(&self.forbidden) {
                return Err(format!("sent to the wrong endpoint: {command}"));
            }
            self.local.exec(command, options)
        }
        fn connected(&self) -> bool {
            self.local.connected()
        }
        fn disconnect(&self) {
            self.local.disconnect();
        }
    }
    /// Register a connected session `id` whose shell refuses `forbidden`;
    /// returns its session reference.
    #[cfg(target_os = "macos")]
    fn fenced_session(
        service: &Arc<Service>,
        id: &str,
        generation: u64,
        forbidden: &std::path::Path,
    ) -> Value {
        use shell_projection_core::{
            target::{Driver, Platform},
            transport::{LocalTransport, silent_events},
        };
        let driver = Driver::new(
            Arc::new(Fenced {
                local: LocalTransport::new(silent_events()),
                forbidden: forbidden.to_str().unwrap().to_owned(),
            }),
            Platform::Mac,
            "local",
        )
        .unwrap();
        let info = driver
            .read
            .invoke(R::Info, Value::Null)
            .unwrap()
            .json()
            .unwrap();
        service.sessions.lock().unwrap().insert(
            id.into(),
            Arc::new(crate::Session {
                profile: json!({"type":"local","label":id}),
                info: Mutex::new(info),
                profile_id: id.into(),
                driver: Arc::new(driver),
                generation,
                writes: Arc::new(Mutex::new(())),
                serial: None,
            }),
        );
        json!({"id":id,"generation":generation})
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn retry_after_a_committed_root_targets_the_original_destination_session() {
        let root = std::env::temp_dir().join(format!(
            "sp-service-job-retry-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let data = root.join("data");
        let source = root.join("source");
        let destination = root.join("destination");
        for directory in [&data, &source, &destination] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let first = source.join("first.txt");
        let second = source.join("second.txt");
        std::fs::write(&first, "first\n").unwrap();
        // A symbolic link cannot be transferred: the job fails on the second
        // root after the first root has been committed.
        std::os::unix::fs::symlink(&first, &second).unwrap();
        let service = Service::new(
            ServiceConfig {
                data_dir: data,
                app_dir_override: None,
                #[cfg(debug_assertions)]
                test_root: None,
            },
            Arc::new(QuietHost),
        );
        // Two endpoints: the source session never sees the destination
        // folder, the destination session never sees the source folder.
        let from = fenced_session(&service, "source-device", 11, &destination);
        let to = fenced_session(&service, "destination-device", 22, &source);
        let input = json!({
            "paths":[first.to_str().unwrap(),second.to_str().unwrap()],
            "directory":destination.to_str().unwrap(),
            "conflict":"error",
            "cut":false
        });
        let started = dispatch(
            &service,
            "device-job-start",
            json!({"apiVersion":1,"kind":"transfer","source":from,"destination":to,"input":input}),
        )
        .unwrap();
        let job = wait_for_end(&service, started["id"].as_u64().unwrap());
        assert_eq!(job["state"], "failed", "{job}");
        assert_eq!(job["completedPaths"], json!([first.to_str().unwrap()]));
        // The stored request is what Retry sends back; progress must not change it.
        assert_eq!(job["source"], from, "{job}");
        assert_eq!(job["destination"], to, "{job}");
        assert_eq!(job["input"], input, "{job}");

        std::fs::remove_file(&second).unwrap();
        std::fs::write(&second, "second\n").unwrap();
        let retried = dispatch(&service, "device-job-start", retry_request(&job))
            .unwrap_or_else(|error| panic!("Retry was refused: {error}"));
        let job = wait_for_end(&service, retried["id"].as_u64().unwrap());
        assert_eq!(job["state"], "completed", "{job}");
        assert_eq!(job["completedPaths"], json!([second.to_str().unwrap()]));
        assert_eq!(
            std::fs::read_to_string(destination.join("first.txt")).unwrap(),
            "first\n"
        );
        assert_eq!(
            std::fs::read_to_string(destination.join("second.txt")).unwrap(),
            "second\n"
        );
        let mut names = std::fs::read_dir(&destination)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, ["first.txt", "second.txt"]);
        service.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A job that has been retried is not retried again: the second request
    /// would replay the original input, so it is refused, and the original
    /// status says it was retried (the renderer then hides Retry, also after
    /// a reload).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_job_can_be_retried_only_once() {
        let root = std::env::temp_dir().join(format!(
            "sp-service-job-retry-once-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let data = root.join("data");
        let source = root.join("source");
        let destination = root.join("destination");
        for directory in [&data, &source, &destination] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let first = source.join("first.txt");
        let second = source.join("second.txt");
        std::fs::write(&first, "first\n").unwrap();
        std::os::unix::fs::symlink(&first, &second).unwrap();
        let service = Service::new(
            ServiceConfig {
                data_dir: data,
                app_dir_override: None,
                #[cfg(debug_assertions)]
                test_root: None,
            },
            Arc::new(QuietHost),
        );
        let from = fenced_session(&service, "source-device", 11, &destination);
        let to = fenced_session(&service, "destination-device", 22, &source);
        let input = json!({
            "paths":[first.to_str().unwrap(),second.to_str().unwrap()],
            "directory":destination.to_str().unwrap(),
            "conflict":"error",
            "cut":false
        });
        let started = dispatch(
            &service,
            "device-job-start",
            json!({"apiVersion":1,"kind":"transfer","source":from,"destination":to,"input":input}),
        )
        .unwrap();
        let original = started["id"].as_u64().unwrap();
        let job = wait_for_end(&service, original);
        assert_eq!(job["state"], "failed", "{job}");
        assert!(job["retriedBy"].is_null(), "{job}");

        std::fs::remove_file(&second).unwrap();
        std::fs::write(&second, "second\n").unwrap();
        let mut request = retry_request(&job);
        request["retryOf"] = json!(original);
        let retried = dispatch(&service, "device-job-start", request.clone())
            .unwrap_or_else(|error| panic!("Retry was refused: {error}"));
        let retry_id = retried["id"].as_u64().unwrap();
        let listed = dispatch(&service, "device-job-list", Value::Null).unwrap();
        let listed = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == original)
            .unwrap();
        assert_eq!(listed["retriedBy"], retry_id, "{listed}");
        let error = dispatch(&service, "device-job-start", request).unwrap_err();
        assert!(error.starts_with("CONFLICT"), "{error}");
        wait_for_end(&service, retry_id);
        service.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Two profiles can reach one device. A cut from one into the source's
    /// own folder through the other, overwriting, installs the copy over the
    /// source itself; neither that job nor its Retry (which finishes the
    /// removal of copied roots) may then delete the only copy.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_cut_between_two_profiles_of_one_device_keeps_the_only_copy() {
        let root = std::env::temp_dir().join(format!(
            "sp-service-job-two-profiles-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let data = root.join("data");
        let folder = root.join("folder");
        for directory in [&data, &folder] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let file = folder.join("only.txt");
        std::fs::write(&file, "only copy\n").unwrap();
        let service = Service::new(
            ServiceConfig {
                data_dir: data,
                app_dir_override: None,
                #[cfg(debug_assertions)]
                test_root: None,
            },
            Arc::new(QuietHost),
        );
        let unused = root.join("unused");
        let first = fenced_session(&service, "ssh-profile", 1, &unused);
        let second = fenced_session(&service, "serial-profile", 2, &unused);
        let input = json!({
            "paths":[file.to_str().unwrap()],
            "directory":folder.to_str().unwrap(),
            "conflict":"overwrite",
            "cut":true
        });
        let started = dispatch(
            &service,
            "device-job-start",
            json!({"apiVersion":1,"kind":"transfer","source":first,"destination":second,"input":input}),
        )
        .unwrap();
        let job = wait_for_end(&service, started["id"].as_u64().unwrap());
        assert_eq!(
            std::fs::read_to_string(&file).ok().as_deref(),
            Some("only copy\n"),
            "{job}"
        );
        assert_eq!(job["state"], "failed", "{job}");
        if !job["copiedPaths"].as_array().unwrap().is_empty() {
            let retried = dispatch(&service, "device-job-start", retry_request(&job))
                .unwrap_or_else(|error| panic!("Retry was refused: {error}"));
            let job = wait_for_end(&service, retried["id"].as_u64().unwrap());
            assert_eq!(
                std::fs::read_to_string(&file).ok().as_deref(),
                Some("only copy\n"),
                "Retry deleted the only copy: {job}"
            );
            assert_eq!(job["state"], "failed", "{job}");
        }
        let names = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(names, ["only.txt"]);
        service.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A cut whose copy was installed but whose source could not be removed:
    /// Retry finishes the removal; it does not copy the source a second time.
    #[cfg(target_os = "macos")]
    #[test]
    fn retry_of_a_cut_whose_removal_failed_only_removes_the_source() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "sp-service-job-cut-retry-{}-{}",
            std::process::id(),
            shell_projection_core::now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let data = root.join("data");
        let source = root.join("source");
        let destination = root.join("destination");
        for directory in [&data, &source, &destination] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let file = source.join("moved.txt");
        std::fs::write(&file, "moved\n").unwrap();
        // The source folder is read-only: the copy is installed, `rm` fails.
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o555)).unwrap();
        let service = Service::new(
            ServiceConfig {
                data_dir: data,
                app_dir_override: None,
                #[cfg(debug_assertions)]
                test_root: None,
            },
            Arc::new(QuietHost),
        );
        let local = crate::connect(&service, json!({"type":"local"})).unwrap();
        let session = json!({"id":local["profile"]["id"],"generation":local["generation"]});
        let input = json!({
            "paths":[file.to_str().unwrap()],
            "directory":destination.to_str().unwrap(),
            "conflict":"rename",
            "cut":true
        });
        let started = dispatch(
            &service,
            "device-job-start",
            json!({"apiVersion":1,"kind":"transfer","source":session,"destination":session,"input":input}),
        )
        .unwrap();
        let job = wait_for_end(&service, started["id"].as_u64().unwrap());
        assert_eq!(job["state"], "failed", "{job}");
        assert_eq!(
            std::fs::read_to_string(destination.join("moved.txt")).unwrap(),
            "moved\n"
        );
        assert!(file.exists());

        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o755)).unwrap();
        let retried = dispatch(&service, "device-job-start", retry_request(&job))
            .unwrap_or_else(|error| panic!("Retry was refused: {error}"));
        let job = wait_for_end(&service, retried["id"].as_u64().unwrap());
        let names = std::fs::read_dir(&destination)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(names, ["moved.txt"], "Retry copied the source again: {job}");
        assert_eq!(job["state"], "completed", "{job}");
        assert!(!file.exists(), "{job}");
        service.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }
}

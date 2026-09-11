use crate::{DesktopState, Result, devices, valid_session};
use serde_json::{Value, json};
use shell_projection_core::{
    api::{SessionRef, require},
    file_jobs::{TransferOptions, transfer},
    operations::ReadOperation as R,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
pub struct Job {
    pub cancel: AtomicBool,
    pub status: Mutex<Value>,
}
#[derive(Default)]
pub struct Jobs {
    pub entries: Mutex<BTreeMap<u64, Arc<Job>>>,
    next: AtomicU64,
}
fn publish(app: &tauri::AppHandle, job: &Job, patch: Value) {
    if let Ok(mut status) = job.status.lock() {
        for (key, value) in patch.as_object().into_iter().flatten() {
            if key == "completed" || key == "skipped" {
                status[format!("{key}Paths")]
                    .as_array_mut()
                    .unwrap()
                    .push(value.clone());
            } else {
                status[key] = value.clone();
            }
        }
        status["revision"] = json!(status["revision"].as_u64().unwrap_or(0) + 1);
        let _ = app.emit_to("main", "device-job", status.clone());
    }
}
fn current(app: &tauri::AppHandle, value: &Value) -> Result<Arc<crate::Session>> {
    let reference: SessionRef = serde_json::from_value(value.clone())
        .map_err(|_| "INVALID_REQUEST: 缺少 session id / generation")?;
    let s = devices::session(app, &reference.id)?;
    if s.generation != reference.generation {
        return Err("STALE_SESSION: 裝置連線已變更".into());
    }
    Ok(s)
}
pub fn dispatch(app: &tauri::AppHandle, command: &str, payload: Value) -> Result<Value> {
    let state = app.state::<DesktopState>();
    match command {
        "device-pick-files" => {
            return Ok(json!(
                app.dialog()
                    .file()
                    .set_title(crate::locale::tr(
                        app,
                        "選擇要上傳的檔案",
                        "Choose files to upload"
                    ))
                    .blocking_pick_files()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| p
                        .into_path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .map_err(|e| e.to_string()))
                    .collect::<Result<Vec<_>>>()?
            ));
        }
        "device-pick-folder" => {
            return Ok(
                match app
                    .dialog()
                    .file()
                    .set_title(crate::locale::tr(app, "選擇資料夾", "Choose folder"))
                    .blocking_pick_folder()
                {
                    Some(path) => json!(
                        path.into_path()
                            .map_err(|e| e.to_string())?
                            .to_string_lossy()
                    ),
                    None => Value::Null,
                },
            );
        }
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
    let source = current(app, &payload["source"])?;
    let source_caps = source
        .driver
        .capabilities(&*source.info.lock().map_err(|_| "裝置資訊鎖錯誤")?);
    let destination = if kind == "transfer" {
        Some(current(app, &payload["destination"])?)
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
        let opts: TransferOptions = serde_json::from_value(payload["input"].clone())
            .map_err(|_| "INVALID_REQUEST: 傳輸參數格式無效")?;
        if opts.cut {
            require(&source_caps, "files.remove")?;
        }
        Some(opts)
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
            json!({"id":id,"kind":kind,"state":"running","source":payload["source"],"destination":payload["destination"],"input":payload["input"],"bytes":0,"total":0,"completedPaths":[],"skippedPaths":[]}),
        ),
    });
    jobs.insert(id, job.clone());
    drop(jobs);
    let handle = app.clone();
    let input = payload["input"].clone();
    tauri::async_runtime::spawn_blocking(move || {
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
            if let Some(options) = options {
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
                transfer(
                    &source.driver,
                    &dest.driver,
                    &options,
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
pub fn active(app: &tauri::AppHandle) -> bool {
    app.state::<DesktopState>()
        .jobs
        .entries
        .lock()
        .map(|jobs| {
            jobs.values()
                .any(|j| j.status.lock().is_ok_and(|s| s["state"] == "running"))
        })
        .unwrap_or(true)
}
pub fn cancel_all(app: &tauri::AppHandle) {
    if let Ok(jobs) = app.state::<DesktopState>().jobs.entries.lock() {
        for job in jobs.values() {
            job.cancel.store(true, Ordering::SeqCst);
        }
    }
}

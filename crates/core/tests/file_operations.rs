#![cfg(target_os = "macos")]
use serde_json::{Value, json};
use shell_projection_core::{
    api::{DeviceRequest, require},
    file_jobs::{TransferOptions, transfer},
    file_ops::CHUNK,
    operations::{ReadOperation as R, ReadSource, WriteOperation as W},
    target::Driver,
};
use std::{
    collections::HashMap,
    fs,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
fn driver() -> Driver {
    let d = Driver::macos().unwrap();
    d.read.invoke(R::Info, Value::Null).unwrap();
    d
}
#[test]
fn versioned_contract_rejects_unknown_fields_and_missing_capabilities() {
    assert!(serde_json::from_value::<DeviceRequest>(json!({"apiVersion":1,"session":{"id":"p","generation":1},"operation":"files.list","input":"/","target":"other"})).is_err());
    let empty = ReadSource::new(HashMap::new(), HashMap::new()).unwrap();
    assert!(
        empty
            .invoke(R::List, json!("/"))
            .unwrap_err_string()
            .starts_with("UNSUPPORTED_OPERATION:")
    );
    assert!(
        require(&json!({"operations":{}}), "files.list")
            .unwrap_err()
            .starts_with("UNSUPPORTED_OPERATION:")
    );
    let d = driver();
    let info = d.read.invoke(R::Info, Value::Null).unwrap().json().unwrap();
    let caps = d.capabilities(&info);
    assert_eq!(caps["apiVersion"], 1);
    assert_eq!(caps["operations"]["files.search"]["supported"], true);
    assert_eq!(caps["operations"]["terminal.open"]["supported"], false);
}
trait ErrorString {
    fn unwrap_err_string(self) -> String;
}
impl ErrorString for shell_projection_core::Result<shell_projection_core::operations::ReadOutput> {
    fn unwrap_err_string(self) -> String {
        match self {
            Err(e) => e,
            Ok(_) => panic!("expected error"),
        }
    }
}
#[test]
fn create_stat_permissions_and_noclobber_are_real() {
    let dir = tempfile::tempdir().unwrap();
    let d = driver();
    let path = dir.path().join("quote's 中文.txt");
    d.write
        .invoke(W::Create, json!({"path":path,"content":"hello\n"}))
        .unwrap();
    assert!(
        d.write
            .invoke(W::Create, json!({"path":path,"content":"overwrite"}))
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "hello\n");
    let info = d.read.invoke(R::Stat, json!(path)).unwrap().json().unwrap();
    assert_eq!(info["size"], 6);
    let updated = d
        .write
        .invoke(
            W::Chmod,
            json!({"path":path,"mode":"755","signature":info["signature"]}),
        )
        .unwrap();
    assert_eq!(updated["mode"], "755");
    assert!(
        d.write
            .invoke(
                W::Chmod,
                json!({"path":path,"mode":"777; rm -rf /","signature":updated["signature"]})
            )
            .is_err()
    );
}
#[test]
fn find_and_grep_are_folder_scoped_and_preserve_special_names() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("folder's");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("literal*[x]\nname"), "needle\n").unwrap();
    fs::write(root.join("sub/inside"), "needle\n").unwrap();
    fs::write(dir.path().join("outside"), "needle\n").unwrap();
    std::os::unix::fs::symlink(dir.path(), root.join("escape")).unwrap();
    let d = driver();
    let result = d
        .read
        .invoke(R::Search, json!({"root":root,"query":"*[x]","mode":"name"}))
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(result["entries"].as_array().unwrap().len(), 1);
    let result = d
        .read
        .invoke(
            R::Search,
            json!({"root":root,"query":"needle","mode":"content","recursive":true}),
        )
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(result["entries"].as_array().unwrap().len(), 2);
    let result = d
        .read
        .invoke(
            R::Search,
            json!({"root":root,"query":"needle","mode":"content","recursive":false}),
        )
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(result["entries"].as_array().unwrap().len(), 1);
    assert!(!result.to_string().contains("outside"));
}
#[test]
fn transfer_directories_binary_conflicts_cut_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let dest = dir.path().join("dest");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::create_dir(source.join("nested")).unwrap();
    let bytes: Vec<_> = (0..CHUNK * 3 + 19).map(|n| (n % 256) as u8).collect();
    fs::write(source.join("nested/binary"), &bytes).unwrap();
    fs::write(source.join("empty"), []).unwrap();
    let d = driver();
    let opts = TransferOptions {
        paths: vec![source.to_str().unwrap().into()],
        directory: dest.to_str().unwrap().into(),
        conflict: "error".into(),
        cut: false,
    };
    transfer(&d, &d, &opts, true, &|| Ok(()), &|_| {}).unwrap();
    assert_eq!(fs::read(dest.join("source/nested/binary")).unwrap(), bytes);
    assert!(transfer(&d, &d, &opts, true, &|| Ok(()), &|_| {}).is_err());
    let opts = TransferOptions {
        paths: vec![source.join("nested/binary").to_str().unwrap().into()],
        conflict: "rename".into(),
        cut: true,
        ..opts
    };
    transfer(&d, &d, &opts, true, &|| Ok(()), &|_| {}).unwrap();
    assert!(!source.join("nested/binary").exists());
    assert_eq!(fs::read(dest.join("binary")).unwrap(), bytes);
    let cancelled = AtomicBool::new(false);
    let patches = Mutex::new(Vec::new());
    let opts = TransferOptions {
        paths: vec![dest.join("binary").to_str().unwrap().into()],
        directory: source.to_str().unwrap().into(),
        conflict: "error".into(),
        cut: true,
    };
    let result = transfer(
        &d,
        &d,
        &opts,
        true,
        &|| {
            if cancelled.load(Ordering::SeqCst) {
                Err("CANCELLED: test".into())
            } else {
                Ok(())
            }
        },
        &|patch| {
            if patch["phase"] == "copying" {
                cancelled.store(true, Ordering::SeqCst);
            }
            patches.lock().unwrap().push(patch);
        },
    );
    assert!(result.unwrap_err().starts_with("CANCELLED"));
    assert!(dest.join("binary").exists());
    assert!(!source.join("binary").exists());
    assert!(!fs::read_dir(&source).unwrap().any(|p| {
        p.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".shell-projection")
    }));
}

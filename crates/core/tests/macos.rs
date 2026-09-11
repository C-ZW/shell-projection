#![cfg(target_os = "macos")]
use serde_json::{Value, json};
use shell_projection_core::{
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, MAX_FILE},
    transport::{ExecOptions, LocalTransport, Transport, silent_events},
};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Command,
    time::Duration,
};
fn fixture() -> (tempfile::TempDir, Driver) {
    let dir = tempfile::Builder::new()
        .prefix("projection test's ")
        .tempdir()
        .unwrap();
    let driver = Driver::macos().unwrap();
    let info = driver
        .read
        .invoke(R::Info, Value::Null)
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(info["os"], "macOS");
    assert_eq!(info["writable"], true);
    (dir, driver)
}
fn read(driver: &Driver, path: &std::path::Path) -> Value {
    driver
        .read
        .invoke(R::Read, json!(path))
        .unwrap()
        .json()
        .unwrap()
}
#[test]
fn real_listing_preserves_hostile_names_and_empty_directories() {
    let (dir, d) = fixture();
    let names = [
        "quote's.txt",
        "line\nbreak.txt",
        "-leading.txt",
        "$(touch INJECTED).txt",
        "中文.txt",
        ".hidden",
    ];
    for name in names {
        fs::write(dir.path().join(name), "original\n").unwrap();
    }
    let listing = d
        .read
        .invoke(R::List, json!(dir.path()))
        .unwrap()
        .json()
        .unwrap();
    let entries = listing["entries"].as_array().unwrap();
    assert_eq!(entries.len(), names.len());
    for name in names {
        assert!(entries.iter().any(|e| e["name"] == name));
    }
    assert!(!dir.path().join("INJECTED").exists());
    let empty = dir.path().join("empty");
    fs::create_dir(&empty).unwrap();
    assert_eq!(
        d.read
            .invoke(R::List, json!(empty))
            .unwrap()
            .json()
            .unwrap()["entries"],
        json!([])
    );
    assert!(
        d.read
            .invoke(R::List, json!(dir.path().join("absent")))
            .is_err()
    );
}
#[test]
fn save_preserves_bytes_mode_and_detects_conflicts() {
    let (dir, d) = fixture();
    let path = dir.path().join("quote's.txt");
    fs::write(&path, "original\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let file = read(&d, &path);
    let saved = d
        .write
        .invoke(
            W::Save,
            json!({"path":path,"version":file["version"],"content":"\u{feff}中文\r\n"}),
        )
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "\u{feff}中文\r\n");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o640
    );
    fs::write(&path, "external").unwrap();
    assert!(
        d.write
            .invoke(
                W::Save,
                json!({"path":path,"version":saved["version"],"content":"overwrite"})
            )
            .unwrap_err()
            .contains("其他程序修改")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    let file = read(&d, &path);
    d.write
        .invoke(
            W::Save,
            json!({"path":path,"version":file["version"],"content":""}),
        )
        .unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
#[test]
fn independent_read_and_write_instances_share_versions() {
    let (dir, reader) = fixture();
    let (_, writer) = fixture();
    let path = dir.path().join("config");
    fs::write(&path, "old").unwrap();
    let file = read(&reader, &path);
    writer
        .write
        .invoke(
            W::Save,
            json!({"path":path,"version":file["version"],"content":"new"}),
        )
        .unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "new");
}
#[test]
fn binary_invalid_utf8_large_files_and_links_are_not_edited() {
    let (dir, d) = fixture();
    for (name, data) in [
        ("binary", vec![1, 0, 2]),
        ("invalid", vec![255, 254]),
        ("large", vec![65; MAX_FILE + 1]),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, data).unwrap();
        assert!(d.read.invoke(R::Read, json!(path)).is_err());
    }
    let link = dir.path().join("link");
    symlink(dir.path().join("binary"), &link).unwrap();
    assert!(d.read.invoke(R::Read, json!(link)).is_err());
    assert_eq!(
        d.read
            .invoke(R::Download, json!(dir.path().join("binary")))
            .unwrap()
            .bytes()
            .unwrap(),
        vec![1, 0, 2]
    );
}
#[test]
fn directory_mutations_refuse_collisions_and_nonempty_delete() {
    let (dir, d) = fixture();
    let folder = dir.path().join("new folder");
    d.write.invoke(W::Mkdir, json!(folder)).unwrap();
    assert!(folder.is_dir());
    let from = dir.path().join("file");
    let to = dir.path().join("renamed");
    fs::write(&from, "content").unwrap();
    d.write
        .invoke(W::Rename, json!({"from":from,"to":to}))
        .unwrap();
    assert!(!from.exists());
    assert!(to.exists());
    fs::write(&from, "other").unwrap();
    assert!(
        d.write
            .invoke(W::Rename, json!({"from":from,"to":to}))
            .is_err()
    );
    d.write.invoke(W::Remove, json!({"path":to})).unwrap();
    d.write
        .invoke(W::Remove, json!({"path":folder,"directory":true}))
        .unwrap();
    assert!(
        d.write
            .invoke(W::Remove, json!({"path":dir.path(),"directory":true}))
            .is_err()
    );
    assert!(
        d.write
            .invoke(W::Remove, json!({"path":"/","directory":true}))
            .unwrap_err()
            .contains("不能刪除")
    );
}
#[test]
fn execution_reports_real_cwd_stderr_and_exit_status() {
    let (dir, d) = fixture();
    let result = d
        .write
        .invoke(
            W::Run,
            json!({"cwd":dir.path(),"command":"printf '%s' \"$PWD\"; printf 'error' >&2; exit 7"}),
        )
        .unwrap();
    assert_eq!(result["stdout"], dir.path().to_string_lossy().as_ref());
    assert_eq!(result["stderr"], "error");
    assert_eq!(result["code"], 7);
}
#[test]
fn only_test_owned_process_is_terminated_after_identity_check() {
    let (_dir, d) = fixture();
    let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
    let result = (|| {
        let list = d.read.invoke(R::Processes, Value::Null)?.json()?;
        let proc = list["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["pid"] == child.id())
            .unwrap();
        assert!(proc["residentBytes"].is_number());
        assert!(proc["name"].as_str().unwrap().contains("sleep"));
        assert!(
            d.write
                .invoke(W::Terminate, json!({"pid":child.id(),"startTime":"stale"}))
                .unwrap_err()
                .contains("程序已變更")
        );
        assert!(child.try_wait().unwrap().is_none());
        d.write.invoke(
            W::Terminate,
            json!({"pid":child.id(),"startTime":proc["startTime"]}),
        )?;
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
        assert!(
            d.write
                .invoke(W::Terminate, json!({"pid":1,"startTime":"x"}))
                .is_err()
        );
        Ok::<_, String>(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result.unwrap();
}
#[test]
fn transport_limits_output_timeout_and_disconnect() {
    let t = LocalTransport::new(silent_events());
    assert!(
        t.exec(
            "printf 123456789",
            ExecOptions {
                max_bytes: 4,
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("大小限制")
    );
    assert!(
        t.exec(
            "sleep 60",
            ExecOptions {
                timeout: Duration::from_millis(40),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("逾時")
    );
    assert!(
        t.exec(
            "sleep 60 &",
            ExecOptions {
                timeout: Duration::from_millis(40),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("逾時")
    );
    t.disconnect();
    assert!(t.exec("true", ExecOptions::default()).is_err());
}

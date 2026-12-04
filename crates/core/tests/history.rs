#![cfg(target_os = "macos")]
//! PC-side file history with the local transport and a temp directory as the device.
use serde_json::{Value, json};
use shell_projection_core::{
    history::{self, History, HistoryConfig},
    operation_catalog::SourceKind::{self, Read, Write},
    operations::{ReadOperation as R, WriteOperation as W},
    store::profile_id,
    target::{Driver, Platform, quote},
    transport::{CommandOutput, ExecOptions, LocalTransport, Transport, silent_events},
};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Fixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    app: std::path::PathBuf,
    history: Arc<History>,
    device: String,
}
fn fixture(config: HistoryConfig) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("device");
    let app = dir.path().join("app");
    fs::create_dir(&root).unwrap();
    Fixture {
        root: fs::canonicalize(&root).unwrap(),
        history: Arc::new(History::with_config(&app, config)),
        app,
        _dir: dir,
        device: profile_id(&json!({"type":"local"})).unwrap(),
    }
}
impl Fixture {
    fn connect(&self) -> Driver {
        let driver = Driver::macos().unwrap();
        driver.read.invoke(R::Info, Value::Null).unwrap();
        history::attach(
            &driver,
            self.history.clone(),
            &self.device,
            &json!({"type":"local"}),
        )
        .unwrap();
        driver
    }
    fn path(&self, name: &str) -> String {
        self.root.join(name).to_str().unwrap().to_owned()
    }
    fn call(&self, source: SourceKind, op: &str, driver: Option<&Driver>, input: Value) -> Value {
        history::dispatch(&self.history, source, op, Some(&self.device), driver, input)
            .unwrap_or_else(|e| panic!("{op}: {e}"))
    }
    fn versions(&self, path: &str) -> Vec<Value> {
        self.call(Read, "history.versions", None, json!({"path":path}))["versions"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn content(&self, version: &Value) -> Value {
        self.call(Read, "history.get", None, json!({"version":version["id"]}))["content"].clone()
    }
}
fn read(driver: &Driver, path: &str) -> Value {
    driver
        .read
        .invoke(R::Read, json!(path))
        .unwrap()
        .json()
        .unwrap()
}
fn save(driver: &Driver, path: &str, content: &str) -> Value {
    let version = read(driver, path)["version"].clone();
    driver
        .write
        .invoke(
            W::Save,
            json!({"path":path,"content":content,"version":version}),
        )
        .unwrap()
}
/// Newest-first versions as (phase, state, outcome, operation).
fn shape(versions: &[Value]) -> Vec<(String, String, String, String)> {
    versions
        .iter()
        .map(|v| {
            (
                v["phase"].as_str().unwrap().into(),
                v["state"].as_str().unwrap().into(),
                v["outcome"].as_str().unwrap().into(),
                v["operation"].as_str().unwrap().into(),
            )
        })
        .collect()
}
fn s(a: &str, b: &str, c: &str, d: &str) -> (String, String, String, String) {
    (a.into(), b.into(), c.into(), d.into())
}

#[test]
fn write_overwrite_remove_and_rename_are_recorded() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let path = f.path("network.conf");
    d.write
        .invoke(W::Create, json!({"path":path,"content":"one\n"}))
        .unwrap();
    save(&d, &path, "two\n");
    let versions = f.versions(&path);
    assert_eq!(
        shape(&versions),
        vec![
            s("after", "present", "completed", "files.write"),
            s("before", "present", "completed", "files.write"),
            s("after", "present", "completed", "files.create"),
            s("before", "absent", "completed", "files.create"),
        ]
    );
    assert_eq!(f.content(&versions[0]), "two\n");
    assert_eq!(f.content(&versions[1]), "one\n");
    assert_eq!(versions[0]["change"], versions[1]["change"]);

    let renamed = f.path("renamed.conf");
    d.write
        .invoke(W::Rename, json!({"from":path,"to":renamed}))
        .unwrap();
    let from = f.versions(&path);
    assert_eq!(from[0]["state"], "absent");
    assert_eq!(from[1]["state"], "present");
    assert_eq!(from[1]["operation"], "files.rename");
    let to = f.versions(&renamed);
    assert_eq!(
        shape(&to),
        vec![
            s("after", "present", "completed", "files.rename"),
            s("before", "absent", "completed", "files.rename"),
        ]
    );
    assert_eq!(f.content(&to[0]), "two\n");

    // Binary content is captured too.
    fs::write(&renamed, [0u8, 1, 2, 255]).unwrap();
    d.write
        .invoke(W::Remove, json!({"path":renamed,"directory":false}))
        .unwrap();
    assert!(!Path::new(&renamed).exists());
    let removed = f.versions(&renamed);
    assert_eq!(removed[0]["state"], "absent");
    assert_eq!(removed[1]["state"], "present");
    assert_eq!(removed[1]["operation"], "files.remove");
    assert!(removed[1]["mode"].as_str().is_some());
    let got = f.call(
        Read,
        "history.get",
        None,
        json!({"version":removed[1]["id"]}),
    );
    assert_eq!(got["encoding"], "base64");
    assert_eq!(got["content"], "AAEC/w==");

    let files = f.call(Read, "history.files", None, json!({}));
    assert_eq!(files["files"].as_array().unwrap().len(), 2);
    let devices = f.call(Read, "history.devices", None, Value::Null);
    assert_eq!(devices[0]["device"], f.device);
}

#[test]
fn restore_older_version_absent_state_and_undo() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let path = f.path("config");
    d.write
        .invoke(W::Create, json!({"path":path,"content":"good\n"}))
        .unwrap();
    save(&d, &path, "broken\n");
    let versions = f.versions(&path);
    let good = versions
        .iter()
        .find(|v| v["phase"] == "before" && v["operation"] == "files.write")
        .unwrap();

    let result = f.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"version":good["id"]}),
    );
    let entry = &result["results"][0];
    assert_eq!(entry["outcome"], "restored", "{result}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "good\n");
    // The restore itself is recorded and points back at its source.
    let latest = f.versions(&path);
    assert_eq!(latest[0]["id"], entry["after"]);
    assert!(
        latest[0]["cause"]
            .as_str()
            .unwrap()
            .contains(good["id"].as_str().unwrap())
    );

    // Undo the restore by restoring its own before state.
    let undo = f.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"version":entry["before"]}),
    );
    assert_eq!(undo["results"][0]["outcome"], "restored");
    assert_eq!(fs::read_to_string(&path).unwrap(), "broken\n");

    // Restoring an absent state deletes the file; restoring again is a no-op.
    let absent = f
        .versions(&path)
        .into_iter()
        .find(|v| v["state"] == "absent")
        .unwrap();
    let deleted = f.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"version":absent["id"]}),
    );
    assert_eq!(deleted["results"][0]["outcome"], "deleted");
    assert!(!Path::new(&path).exists());
    let again = f.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"version":absent["id"]}),
    );
    assert_eq!(again["results"][0]["outcome"], "unchanged");
    // ...and the deletion can be undone, recreating the file.
    let recreated = f.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"version":deleted["results"][0]["before"]}),
    );
    assert_eq!(recreated["results"][0]["outcome"], "restored");
    assert_eq!(fs::read_to_string(&path).unwrap(), "broken\n");

    // Expected-content preconditions produce a per-path conflict.
    let conflict = f.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"version":good["id"],"expected":{(path.clone()):"0".repeat(64)}}),
    );
    assert_eq!(conflict["results"][0]["outcome"], "failed");
    assert_eq!(conflict["results"][0]["error"]["code"], "CONFLICT");
    assert_eq!(fs::read_to_string(&path).unwrap(), "broken\n");
}

#[test]
fn restore_preserves_recorded_mode_and_binary_content() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let path = f.path("script");
    fs::write(&path, [0u8, 9, 8, 7]).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
    d.write
        .invoke(W::Remove, json!({"path":path,"directory":false}))
        .unwrap();
    let before = &f.versions(&path)[1];
    let result = f.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"version":before["id"]}),
    );
    assert_eq!(result["results"][0]["outcome"], "restored", "{result}");
    assert_eq!(fs::read(&path).unwrap(), [0u8, 9, 8, 7]);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o751
    );
    assert!(!fs::read_dir(&f.root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".shell-projection")
    }));
    // The install was recorded with its known content.
    assert_eq!(f.versions(&path)[0]["state"], "present");
}

#[test]
fn oversized_files_are_skipped_and_old_versions_pruned() {
    let f = fixture(HistoryConfig {
        max_file_bytes: 10,
        max_device_bytes: 40,
        ..Default::default()
    });
    let d = f.connect();
    let big = f.path("big");
    d.write
        .invoke(W::Create, json!({"path":big,"content":"x".repeat(11)}))
        .unwrap();
    let versions = f.versions(&big);
    assert_eq!(versions[0]["state"], "skipped");
    assert!(
        versions[0]["reason"]
            .as_str()
            .unwrap()
            .contains("maxFileBytes")
    );
    assert_eq!(versions[0]["size"], 11);

    let path = f.path("small");
    d.write
        .invoke(W::Create, json!({"path":path,"content":"v0-......"}))
        .unwrap();
    for n in 1..8 {
        save(&d, &path, &format!("v{n}-......"));
    }
    // 10-byte blobs with a 40-byte cap: only the newest few contents remain.
    let blobs: u64 = walk(&f.app.join("history").join(&f.device).join("blobs"));
    assert!(blobs <= 40, "{blobs}");
    let kept = f.versions(&path);
    assert_eq!(f.content(&kept[0]), "v7-......");
    assert!(kept.iter().all(|v| {
        v["state"] != "present"
            || f.history
                .blob(&f.device, v["sha256"].as_str().unwrap())
                .is_ok()
    }));
    assert!(
        !kept
            .iter()
            .any(|v| v["phase"] == "before" && v["operation"] == "files.create")
    );
}
fn walk(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .map(|e| {
                    let e = e.unwrap();
                    if e.path().is_dir() {
                        walk(&e.path())
                    } else {
                        e.metadata().unwrap().len()
                    }
                })
                .sum()
        })
        .unwrap_or(0)
}

#[test]
fn snapshot_skips_symlinks_and_oversized_files_and_diffs_with_current() {
    let f = fixture(HistoryConfig {
        max_file_bytes: 64,
        ..Default::default()
    });
    let d = f.connect();
    let etc = f.root.join("etc");
    fs::create_dir_all(etc.join("config")).unwrap();
    fs::write(etc.join("config/network"), "ip=1\nmask=24\n").unwrap();
    fs::write(etc.join("config/wireless"), "ssid=a\n").unwrap();
    fs::write(etc.join("passwd"), "root:x:0:0\n").unwrap();
    fs::write(etc.join("firmware.bin"), vec![1u8; 100]).unwrap();
    fs::write(etc.join("blob"), [0u8, 1]).unwrap();
    std::os::unix::fs::symlink("/etc/hosts", etc.join("hosts")).unwrap();
    let root = etc.to_str().unwrap();
    let created = f.call(
        Write,
        "history.snapshot.create",
        Some(&d),
        json!({"roots":[root],"name":"baseline"}),
    );
    assert_eq!(created["files"], 4, "{created}");
    let reasons: Vec<_> = created["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["path"]
                    .as_str()
                    .unwrap()
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .to_owned(),
                s["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(
        reasons
            .iter()
            .any(|(p, r)| p == "hosts" && r.contains("symbolic link")),
        "{reasons:?}"
    );
    assert!(
        reasons
            .iter()
            .any(|(p, r)| p == "firmware.bin" && r.contains("maxFileBytes")),
        "{reasons:?}"
    );
    let snapshot = created["id"].clone();
    let listed = f.call(Read, "history.snapshots", None, json!({}));
    assert_eq!(listed["snapshots"][0]["name"], "baseline");

    // Change, add, remove and alter binary content.
    fs::write(etc.join("config/network"), "ip=2\nmask=24\n").unwrap();
    fs::remove_file(etc.join("config/wireless")).unwrap();
    fs::write(etc.join("config/new"), "fresh\n").unwrap();
    fs::write(etc.join("blob"), [0u8, 2]).unwrap();
    let diff = f.call(
        Read,
        "history.diff",
        Some(&d),
        json!({"from":{"snapshot":snapshot},"to":{"current":true}}),
    );
    let names = |key: &str| -> Vec<String> {
        diff[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap().rsplit('/').next().unwrap().to_owned())
            .collect()
    };
    assert_eq!(names("added"), vec!["new"]);
    assert_eq!(names("removed"), vec!["wireless"]);
    assert_eq!(names("changed"), vec!["blob", "network"]);
    assert_eq!(diff["unchanged"], 1);
    let network = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"].as_str().unwrap().ends_with("/network"))
        .unwrap();
    assert!(
        network["diff"].as_str().unwrap().contains("-ip=1\n+ip=2\n"),
        "{network}"
    );
    let blob = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"].as_str().unwrap().ends_with("/blob"))
        .unwrap();
    assert_eq!(blob["binary"], true);
    assert!(blob.get("diff").is_none());

    // Restore selected paths: a changed file and an added file (absent in the
    // snapshot); deleting the added file needs its current hash from the diff.
    let network_path = etc.join("config/network").to_str().unwrap().to_owned();
    let new_path = etc.join("config/new").to_str().unwrap().to_owned();
    let new_sha = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == new_path)
        .unwrap()["currentSha256"]
        .clone();
    let restored = f.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"snapshot":snapshot,"paths":[network_path,new_path],"expected":{(new_path.clone()):new_sha}}),
    );
    assert_eq!(restored["results"][0]["outcome"], "restored", "{restored}");
    assert_eq!(restored["results"][1]["outcome"], "deleted");
    assert_eq!(
        fs::read_to_string(etc.join("config/network")).unwrap(),
        "ip=1\nmask=24\n"
    );
    assert!(!etc.join("config/new").exists());
    // Everything: recreates the removed file and the binary content.
    let all = f.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"snapshot":snapshot}),
    );
    assert!(
        all["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["outcome"] != "failed"),
        "{all}"
    );
    assert_eq!(
        fs::read_to_string(etc.join("config/wireless")).unwrap(),
        "ssid=a\n"
    );
    assert_eq!(fs::read(etc.join("blob")).unwrap(), [0u8, 1]);
    let clean = f.call(
        Read,
        "history.diff",
        Some(&d),
        json!({"from":{"snapshot":snapshot},"to":{"current":true}}),
    );
    assert!(
        clean["changed"].as_array().unwrap().is_empty()
            && clean["removed"].as_array().unwrap().is_empty(),
        "{clean}"
    );
    // Symlinks are not restored or followed.
    assert!(
        etc.join("hosts")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // Snapshot vs snapshot works on the PC.
    let second = f.call(
        Write,
        "history.snapshot.create",
        Some(&d),
        json!({"roots":[root]}),
    );
    let between = f.call(
        Read,
        "history.diff",
        None,
        json!({"from":{"snapshot":snapshot},"to":{"snapshot":second["id"]}}),
    );
    assert!(between["changed"].as_array().unwrap().is_empty());
    f.call(
        Write,
        "history.snapshot.delete",
        None,
        json!({"snapshot":second["id"]}),
    );
    assert_eq!(
        f.call(Read, "history.snapshots", None, json!({}))["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn version_diffs_against_version_and_current_content() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let path = f.path("rc.local");
    d.write
        .invoke(W::Create, json!({"path":path,"content":"a\nb\nc\n"}))
        .unwrap();
    save(&d, &path, "a\nB\nc\n");
    let versions = f.versions(&path);
    let diff = f.call(
        Read,
        "history.diff",
        None,
        json!({"from":{"version":versions[1]["id"]},"to":{"version":versions[0]["id"]}}),
    );
    let text = diff["files"][0]["diff"].as_str().unwrap();
    assert!(text.contains("-b\n+B\n"), "{text}");
    assert!(text.starts_with("--- "));

    fs::write(&path, "a\nB\nc\nd\n").unwrap();
    let current = f.call(
        Read,
        "history.diff",
        Some(&d),
        json!({"from":{"version":versions[0]["id"]},"to":{"current":true}}),
    );
    assert_eq!(current["files"][0]["status"], "changed");
    assert!(
        current["files"][0]["diff"]
            .as_str()
            .unwrap()
            .contains("+d\n")
    );
    assert_eq!(
        current["files"][0]["currentSha256"],
        shell_projection_core::history::sha256(b"a\nB\nc\nd\n")
    );
    // A session is required only for the current side.
    assert!(
        history::dispatch(
            &f.history,
            Read,
            "history.diff",
            Some(&f.device),
            None,
            json!({"from":{"version":versions[0]["id"]},"to":{"current":true}})
        )
        .unwrap_err()
        .starts_with("INVALID_REQUEST")
    );
    // Read/write separation.
    assert!(
        history::dispatch(
            &f.history,
            Read,
            "history.restore",
            Some(&f.device),
            Some(&d),
            json!({"version":versions[0]["id"]})
        )
        .unwrap_err()
        .starts_with("UNSUPPORTED_OPERATION")
    );
}

#[test]
fn history_survives_a_new_session_to_the_same_device() {
    let f = fixture(HistoryConfig::default());
    let path = f.path("persist");
    {
        let d = f.connect();
        d.write
            .invoke(W::Create, json!({"path":path,"content":"first\n"}))
            .unwrap();
        save(&d, &path, "second\n");
        d.disconnect();
    }
    // A new store instance and connection, as after restarting the MCP server.
    let reopened = Fixture {
        history: Arc::new(History::with_config(&f.app, HistoryConfig::default())),
        _dir: tempfile::tempdir().unwrap(),
        root: f.root.clone(),
        app: f.app.clone(),
        device: profile_id(&json!({"type":"local","label":"renamed"})).unwrap(),
    };
    assert_eq!(reopened.device, f.device);
    let d = reopened.connect();
    let versions = reopened.versions(&path);
    assert_eq!(versions.len(), 4);
    let first = versions
        .iter()
        .find(|v| v["phase"] == "after" && v["operation"] == "files.create")
        .unwrap();
    let result = reopened.call(
        Write,
        "history.restore",
        Some(&d),
        json!({"version":first["id"]}),
    );
    assert_eq!(result["results"][0]["outcome"], "restored");
    assert_eq!(fs::read_to_string(&path).unwrap(), "first\n");
}

#[test]
fn failed_writes_leave_consistent_history() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let folder = f.root.join("locked");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("file").to_str().unwrap().to_owned();
    d.write
        .invoke(W::Create, json!({"path":path,"content":"stable\n"}))
        .unwrap();
    // Stale version: CONFLICT, nothing changes, the attempt is marked failed.
    let stale = d
        .write
        .invoke(
            W::Save,
            json!({"path":path,"content":"x","version":"0".repeat(64)}),
        )
        .unwrap_err();
    assert!(stale.starts_with("CONFLICT"), "{stale}");
    // Unwritable parent: the save cannot stage its temporary file.
    let version = read(&d, &path)["version"].clone();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    let failed = d.write.invoke(
        W::Save,
        json!({"path":path,"content":"lost\n","version":version}),
    );
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(failed.is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "stable\n");
    let versions = f.versions(&path);
    assert_eq!(
        shape(&versions),
        vec![
            s("before", "present", "failed", "files.write"),
            s("before", "present", "failed", "files.write"),
            s("after", "present", "completed", "files.create"),
            s("before", "absent", "completed", "files.create"),
        ]
    );
    assert!(versions[0]["error"].as_str().is_some());
    // The failed attempt's before state is the real current content.
    assert_eq!(f.content(&versions[0]), "stable\n");
    // A failed create (path exists) does not claim the path was absent.
    assert!(
        d.write
            .invoke(W::Create, json!({"path":path,"content":"dup"}))
            .is_err()
    );
    assert_eq!(f.versions(&path)[0]["outcome"], "failed");
}

#[test]
fn unreadable_previous_content_warns_but_the_write_proceeds() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let path = f.path("secret");
    fs::write(&path, "hidden").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let result = d
        .write
        .invoke(W::Remove, json!({"path":path,"directory":false}))
        .unwrap();
    assert!(
        result["historyWarning"]
            .as_str()
            .unwrap()
            .contains("not stored"),
        "{result}"
    );
    assert!(!Path::new(&path).exists());
    let versions = f.versions(&path);
    assert_eq!(versions[1]["state"], "skipped");
    assert_eq!(versions[0]["state"], "absent");
}

#[test]
fn transfers_record_overwrites_without_staging_noise() {
    use shell_projection_core::file_jobs::{TransferOptions, transfer};
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    fs::create_dir(f.root.join("in")).unwrap();
    fs::create_dir(f.root.join("out")).unwrap();
    fs::write(f.root.join("in/app.conf"), "new\n").unwrap();
    fs::write(f.root.join("out/app.conf"), "old\n").unwrap();
    transfer(
        &d,
        &d,
        &TransferOptions {
            paths: vec![f.path("in/app.conf")],
            directory: f.path("out"),
            conflict: "overwrite".into(),
            cut: false,
        },
        true,
        &|| Ok(()),
        &|_| {},
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(f.root.join("out/app.conf")).unwrap(),
        "new\n"
    );
    let versions = f.versions(&f.path("out/app.conf"));
    assert_eq!(versions.len(), 2);
    assert_eq!(f.content(&versions[1]), "old\n");
    assert_eq!(versions[0]["state"], "skipped");
    let files = f.call(Read, "history.files", None, json!({}));
    assert_eq!(files["files"].as_array().unwrap().len(), 1, "{files}");
}

#[test]
fn saving_after_a_read_needs_no_extra_device_reads() {
    struct Counting(LocalTransport, Arc<AtomicUsize>);
    impl Transport for Counting {
        fn exec(
            &self,
            command: &str,
            options: ExecOptions,
        ) -> shell_projection_core::Result<CommandOutput> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.exec(command, options)
        }
        fn connected(&self) -> bool {
            self.0.connected()
        }
        fn disconnect(&self) {
            self.0.disconnect()
        }
    }
    let f = fixture(HistoryConfig::default());
    let path = f.path("counted");
    fs::write(&path, "start\n").unwrap();
    let mut costs = Vec::new();
    for attached in [false, true] {
        let count = Arc::new(AtomicUsize::new(0));
        let d = Driver::new(
            Arc::new(Counting(
                LocalTransport::new(silent_events()),
                count.clone(),
            )),
            Platform::Mac,
            "local",
        )
        .unwrap();
        d.read.invoke(R::Info, Value::Null).unwrap();
        if attached {
            history::attach(&d, f.history.clone(), &f.device, &json!({})).unwrap();
        }
        let version = read(&d, &path)["version"].clone();
        let before = count.load(Ordering::SeqCst);
        d.write
            .invoke(
                W::Save,
                json!({"path":path,"content":format!("{attached}\n"),"version":version}),
            )
            .unwrap();
        costs.push(count.load(Ordering::SeqCst) - before);
    }
    assert_eq!(
        costs[0], costs[1],
        "history must reuse content already read"
    );
    assert_eq!(f.versions(&path).len(), 2);
}

/// Local transport that records commands and can fail selected ones.
struct Scripted {
    local: LocalTransport,
    log: Log,
    fail: Fail,
}
type Log = Arc<std::sync::Mutex<Vec<String>>>;
type Fail = Arc<std::sync::Mutex<Option<&'static str>>>;
impl Transport for Scripted {
    fn exec(
        &self,
        command: &str,
        options: ExecOptions,
    ) -> shell_projection_core::Result<CommandOutput> {
        self.log.lock().unwrap().push(command.to_owned());
        // The command itself, or the step after its re-tested precondition.
        if let Some(prefix) = *self.fail.lock().unwrap()
            && (command.starts_with(prefix) || command.contains(&format!("exit 1; }}; {prefix}")))
        {
            return Ok(CommandOutput {
                stdout: vec![],
                stderr: b"injected failure".to_vec(),
                code: 1,
            });
        }
        self.local.exec(command, options)
    }
    fn connected(&self) -> bool {
        self.local.connected()
    }
    fn disconnect(&self) {
        self.local.disconnect()
    }
}
fn scripted(f: &Fixture) -> (Driver, Log, Fail) {
    let log: Log = Default::default();
    let fail: Fail = Default::default();
    let d = Driver::new(
        Arc::new(Scripted {
            local: LocalTransport::new(silent_events()),
            log: log.clone(),
            fail: fail.clone(),
        }),
        Platform::Mac,
        "local",
    )
    .unwrap();
    d.read.invoke(R::Info, Value::Null).unwrap();
    history::attach(&d, f.history.clone(), &f.device, &json!({"type":"local"})).unwrap();
    (d, log, fail)
}
fn snapshot_of(f: &Fixture, d: &Driver, root: &Path) -> Value {
    f.call(
        Write,
        "history.snapshot.create",
        Some(d),
        json!({"roots":[root.to_str().unwrap()]}),
    )
}
fn restore(f: &Fixture, d: &Driver, input: Value) -> Vec<Value> {
    f.call(Write, "history.restore", Some(d), input)["results"]
        .as_array()
        .unwrap()
        .clone()
}

/// Paths below a directory the snapshot skipped (unreadable, symbolic link,
/// limits) are unknown to it: a restore never deletes or overwrites them.
#[test]
fn snapshot_restore_never_touches_paths_under_skipped_directories() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let etc = f.root.join("etc");
    let locked = etc.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(etc.join("a.conf"), "a\n").unwrap();
    fs::write(locked.join("kept"), "kept\n").unwrap();
    let outside = f.root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("victim"), "victim\n").unwrap();
    std::os::unix::fs::symlink(&outside, etc.join("lnk")).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let snapshot = snapshot_of(&f, &d, &etc);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let skipped: Vec<_> = snapshot["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["path"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        skipped.contains(&locked.to_str().unwrap().to_owned()),
        "{snapshot}"
    );
    assert_eq!(snapshot["truncated"], false);
    fs::write(locked.join("new"), "important\n").unwrap();
    let under = [
        locked.join("kept"),
        locked.join("new"),
        etc.join("lnk/victim"),
    ];
    let mut expected = serde_json::Map::new();
    for path in &under {
        expected.insert(
            path.to_str().unwrap().into(),
            json!(history::sha256(&fs::read(path).unwrap())),
        );
    }
    let paths: Vec<_> = under.iter().map(|p| p.to_str().unwrap()).collect();
    let results = restore(
        &f,
        &d,
        json!({"snapshot":snapshot["id"],"paths":paths,"expected":expected}),
    );
    for (path, result) in under.iter().zip(&results) {
        assert_eq!(result["outcome"], "failed", "{path:?}: {result}");
        assert!(
            result["error"]["message"]
                .as_str()
                .unwrap()
                .contains("not covered by the snapshot"),
            "{result}"
        );
        assert!(path.exists(), "{path:?} must not be deleted");
    }
    assert_eq!(
        fs::read_to_string(outside.join("victim")).unwrap(),
        "victim\n"
    );
    // The diff reports them as unknown, not as added.
    let diff = f.call(
        Read,
        "history.diff",
        Some(&d),
        json!({"from":{"snapshot":snapshot["id"]},"to":{"current":true}}),
    );
    assert!(diff["added"].as_array().unwrap().is_empty(), "{diff}");
}

/// Files added since a snapshot carry their current hash in the diff, and a
/// restore deletes them only when that hash still matches.
#[test]
fn added_files_are_deleted_only_with_a_matching_precondition() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let etc = f.root.join("etc");
    fs::create_dir(&etc).unwrap();
    fs::write(etc.join("a.conf"), "a\n").unwrap();
    let snapshot = snapshot_of(&f, &d, &etc);
    let added = etc.join("added");
    let added_path = added.to_str().unwrap().to_owned();
    fs::write(&added, "v1\n").unwrap();
    let diff = f.call(
        Read,
        "history.diff",
        Some(&d),
        json!({"from":{"snapshot":snapshot["id"]},"to":{"current":true}}),
    );
    let entry = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == added_path)
        .unwrap()
        .clone();
    assert_eq!(entry["status"], "added");
    assert_eq!(entry["currentSha256"], history::sha256(b"v1\n"), "{entry}");
    // Edited between preview and restore: CONFLICT, kept.
    fs::write(&added, "v2\n").unwrap();
    let results = restore(
        &f,
        &d,
        json!({"snapshot":snapshot["id"],"paths":[added_path],"expected":{(added_path.clone()):entry["currentSha256"]}}),
    );
    assert_eq!(results[0]["error"]["code"], "CONFLICT", "{results:?}");
    assert_eq!(fs::read_to_string(&added).unwrap(), "v2\n");
    // Without a precondition a snapshot restore does not delete.
    let results = restore(
        &f,
        &d,
        json!({"snapshot":snapshot["id"],"paths":[added_path]}),
    );
    assert_eq!(results[0]["outcome"], "failed", "{results:?}");
    assert_eq!(results[0]["error"]["code"], "CONFLICT");
    assert!(added.exists());
    // With the current hash it is deleted.
    let results = restore(
        &f,
        &d,
        json!({"snapshot":snapshot["id"],"paths":[added_path],"expected":{(added_path.clone()):history::sha256(b"v2\n")}}),
    );
    assert_eq!(results[0]["outcome"], "deleted", "{results:?}");
    assert!(!added.exists());
}

/// Reads racing with pruning by another process never return a manifest
/// whose content is gone without a typed error.
#[test]
fn reads_racing_with_prune_are_consistent() {
    let f = fixture(HistoryConfig {
        max_versions: 4,
        ..Default::default()
    });
    let d = f.connect();
    let path = f.path("busy");
    d.write
        .invoke(W::Create, json!({"path":path,"content":"0\n"}))
        .unwrap();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = {
        let history = Arc::new(History::with_config(&f.app, HistoryConfig::default()));
        let device = f.device.clone();
        let path = path.clone();
        let done = done.clone();
        std::thread::spawn(move || {
            let mut checked = 0usize;
            let mut errors = Vec::new();
            while !done.load(Ordering::SeqCst) {
                let listed = history::dispatch(
                    &history,
                    Read,
                    "history.versions",
                    Some(&device),
                    None,
                    json!({"path":path}),
                )
                .unwrap();
                for v in listed["versions"].as_array().unwrap() {
                    if v["state"] != "present" {
                        continue;
                    }
                    match history::dispatch(
                        &history,
                        Read,
                        "history.get",
                        Some(&device),
                        None,
                        json!({"version":v["id"]}),
                    ) {
                        Ok(got) => {
                            checked += 1;
                            assert_eq!(
                                history::sha256(got["content"].as_str().unwrap().as_bytes()),
                                v["sha256"].as_str().unwrap()
                            );
                        }
                        Err(e) => errors.push(e),
                    }
                }
            }
            (checked, errors)
        })
    };
    for n in 1..120 {
        save(&d, &path, &format!("{n}\n"));
    }
    done.store(true, Ordering::SeqCst);
    let (checked, errors) = reader.join().unwrap();
    assert!(checked > 0);
    eprintln!("checked {checked}, errors {}", errors.len());
    for error in &errors {
        let code = shell_projection_core::api::ApiError::from(error.clone()).code;
        assert!(
            code == "CONFLICT" || code == "INVALID_REQUEST",
            "untyped error: {error}"
        );
    }
}

/// The recorded "after" state carries the mode actually on the device, and a
/// failed mode fix is reported per path instead of a plain failure.
#[test]
fn restore_records_the_final_mode_and_reports_a_failed_mode_fix() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let path = f.path("run.sh");
    fs::write(&path, "#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
    d.write
        .invoke(W::Remove, json!({"path":path,"directory":false}))
        .unwrap();
    let before = f.versions(&path)[1].clone();
    assert_eq!(before["mode"], "751");
    let results = restore(&f, &d, json!({"version":before["id"]}));
    assert_eq!(results[0]["outcome"], "restored", "{results:?}");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o751
    );
    let after = f.versions(&path)[0].clone();
    assert_eq!(after["id"], results[0]["after"]);
    assert_eq!(after["mode"], "751", "{after}");

    // chmod fails on the device: the content is restored, the mode is not.
    let (d, _, fail) = scripted(&f);
    d.write
        .invoke(W::Remove, json!({"path":path,"directory":false}))
        .unwrap();
    *fail.lock().unwrap() = Some("chmod ");
    let results = restore(&f, &d, json!({"version":before["id"]}));
    *fail.lock().unwrap() = None;
    assert_eq!(results[0]["outcome"], "partial", "{results:?}");
    assert!(results[0]["error"]["message"].as_str().is_some());
    assert_eq!(fs::read_to_string(&path).unwrap(), "#!/bin/sh\necho hi\n");
    let actual = format!(
        "{:o}",
        fs::metadata(&path).unwrap().permissions().mode() & 0o777
    );
    assert_ne!(actual, "751");
    let after = f.versions(&path)[0].clone();
    assert_eq!(after["id"], results[0]["after"]);
    assert_eq!(after["mode"], actual, "{after}");
}

/// Checking `expected` uses the device-side digest when one is available
/// instead of downloading the file.
#[test]
fn restore_checks_expected_without_downloading() {
    let f = fixture(HistoryConfig::default());
    let (d, log, _) = scripted(&f);
    let path = f.path("same");
    d.write
        .invoke(W::Create, json!({"path":path,"content":"same\n"}))
        .unwrap();
    let created = f.versions(&path)[0].clone();
    let sha = history::sha256(b"same\n");
    log.lock().unwrap().clear();
    let results = restore(
        &f,
        &d,
        json!({"version":created["id"],"expected":{(path.clone()):sha}}),
    );
    assert_eq!(results[0]["outcome"], "unchanged", "{results:?}");
    let downloads = |log: &Log| {
        log.lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains("head -c 16777217"))
            .count()
    };
    assert_eq!(
        downloads(&log),
        0,
        "the precondition check downloaded the file"
    );
    let absent = f.versions(&path)[1].clone();
    assert_eq!(absent["state"], "absent");
    log.lock().unwrap().clear();
    let results = restore(
        &f,
        &d,
        json!({"version":absent["id"],"expected":{(path.clone()):sha}}),
    );
    assert_eq!(results[0]["outcome"], "deleted", "{results:?}");
    // Only history's capture of the removed content reads the file.
    assert_eq!(downloads(&log), 1);
}

/// Local transport that runs a test hook immediately before each command, so
/// a test can change the device between a check and the mutation it guards.
type Hook = Arc<std::sync::Mutex<Option<Box<dyn FnMut(&str) + Send>>>>;
struct Hooked {
    local: LocalTransport,
    hook: Hook,
}
impl Transport for Hooked {
    fn exec(
        &self,
        command: &str,
        options: ExecOptions,
    ) -> shell_projection_core::Result<CommandOutput> {
        if let Some(hook) = self.hook.lock().unwrap().as_mut() {
            hook(command);
        }
        self.local.exec(command, options)
    }
    fn connected(&self) -> bool {
        self.local.connected()
    }
    fn disconnect(&self) {
        self.local.disconnect()
    }
}
fn hooked(f: &Fixture) -> (Arc<Driver>, Hook) {
    let hook: Hook = Default::default();
    let d = Driver::new(
        Arc::new(Hooked {
            local: LocalTransport::new(silent_events()),
            hook: hook.clone(),
        }),
        Platform::Mac,
        "local",
    )
    .unwrap();
    d.read.invoke(R::Info, Value::Null).unwrap();
    history::attach(&d, f.history.clone(), &f.device, &json!({"type":"local"})).unwrap();
    (Arc::new(d), hook)
}
fn mode(path: &str) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A directory captured by a snapshot that is a symbolic link now must not
/// lead a restore outside the snapshot root (C1).
#[test]
fn snapshot_restore_does_not_write_through_a_parent_that_became_a_symlink() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let etc = f.root.join("etc");
    fs::create_dir_all(etc.join("sub")).unwrap();
    fs::write(etc.join("sub/settings"), "captured\n").unwrap();
    fs::write(etc.join("sub/blob"), [0u8, 1, 2]).unwrap();
    fs::write(etc.join("sub/only-here"), "new\n").unwrap();
    let snapshot = snapshot_of(&f, &d, &etc);
    assert_eq!(snapshot["files"], 3, "{snapshot}");
    let outside = f.root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("settings"), "outside\n").unwrap();
    fs::write(outside.join("blob"), [9u8, 9]).unwrap();
    fs::remove_dir_all(etc.join("sub")).unwrap();
    std::os::unix::fs::symlink(&outside, etc.join("sub")).unwrap();
    let results = restore(&f, &d, json!({"snapshot":snapshot["id"]}));
    assert_eq!(results.len(), 3);
    for result in &results {
        assert_eq!(result["outcome"], "failed", "{results:?}");
        assert_eq!(result["error"]["code"], "CONFLICT", "{results:?}");
    }
    assert_eq!(
        fs::read_to_string(outside.join("settings")).unwrap(),
        "outside\n"
    );
    assert_eq!(fs::read(outside.join("blob")).unwrap(), [9u8, 9]);
    assert!(!outside.join("only-here").exists());
}

/// A restore whose undo copy cannot be stored on the PC is refused before it
/// writes, instead of overwriting the only copy and reporting success (C3).
#[test]
fn restore_is_refused_when_the_undo_copy_cannot_be_stored() {
    let f = fixture(HistoryConfig {
        max_file_bytes: 16,
        ..Default::default()
    });
    let d = f.connect();
    let path = f.path("config");
    d.write
        .invoke(W::Create, json!({"path":path,"content":"old\n"}))
        .unwrap();
    let created = f.versions(&path)[0].clone();
    assert_eq!(created["state"], "present");

    // The store cannot write manifests (read-only versions directory).
    fs::write(&path, "only copy\n").unwrap();
    let versions = f.app.join("history").join(&f.device).join("versions");
    fs::set_permissions(&versions, fs::Permissions::from_mode(0o555)).unwrap();
    let result = history::dispatch(
        &f.history,
        Write,
        "history.restore",
        Some(&f.device),
        Some(&d),
        json!({"version":created["id"]}),
    );
    fs::set_permissions(&versions, fs::Permissions::from_mode(0o700)).unwrap();
    let result = result.unwrap();
    let entry = &result["results"][0];
    assert_eq!(entry["outcome"], "failed", "{result}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "only copy\n");

    // The current content is larger than maxFileBytes: it would not be stored.
    fs::write(&path, "x".repeat(40)).unwrap();
    let results = restore(&f, &d, json!({"version":created["id"]}));
    assert_eq!(results[0]["outcome"], "failed", "{results:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "x".repeat(40));
}

/// A create or install that failed because the path existed must not leave
/// an "absent" before state that a restore would turn into a deletion (C6).
#[test]
fn rejected_create_or_install_records_no_restorable_absent_state() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let path = f.path("existing");
    fs::write(&path, "precious\n").unwrap();
    assert!(
        d.write
            .invoke(W::Create, json!({"path":path,"content":"dup"}))
            .is_err()
    );
    let failed = f.versions(&path)[0].clone();
    assert_eq!(failed["outcome"], "failed");
    assert_ne!(failed["state"], "absent", "{failed}");
    let results = restore(&f, &d, json!({"version":failed["id"]}));
    assert_eq!(results[0]["outcome"], "failed", "{results:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "precious\n");

    let staged = f.path("staged");
    fs::write(&staged, "new").unwrap();
    let target = f.path("installed");
    fs::write(&target, "keep\n").unwrap();
    let refused = d
        .write
        .invoke(
            W::Install,
            json!({"from":staged,"to":target,"expected":null}),
        )
        .unwrap_err();
    assert!(refused.starts_with("CONFLICT"), "{refused}");
    let failed = f.versions(&target)[0].clone();
    assert_eq!(failed["outcome"], "failed");
    assert_ne!(failed["state"], "absent", "{failed}");

    // Manifests written before this fix still say "absent": never delete.
    let manifest = f
        .app
        .join("history")
        .join(&f.device)
        .join("versions")
        .join(format!("{}.json", failed["id"].as_str().unwrap()));
    let mut old: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    old["state"] = json!("absent");
    old.as_object_mut().unwrap().remove("reason");
    fs::write(&manifest, serde_json::to_vec(&old).unwrap()).unwrap();
    let results = restore(&f, &d, json!({"version":failed["id"]}));
    assert_eq!(results[0]["outcome"], "failed", "{results:?}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep\n");
}

/// The precondition of a restore is re-tested inside the device command that
/// deletes or installs, so a change landing just before it is not lost (C2).
#[test]
fn restore_rechecks_its_precondition_in_the_mutating_command() {
    let f = fixture(HistoryConfig::default());
    let (d, hook) = hooked(&f);
    // Deleting a file whose recorded state is absent.
    let path = f.path("added");
    d.write
        .invoke(W::Create, json!({"path":path,"content":"v1\n"}))
        .unwrap();
    let absent = f.versions(&path)[1].clone();
    assert_eq!(absent["state"], "absent");
    let rm = format!("rm {}", quote(&path));
    let competing = path.clone();
    *hook.lock().unwrap() = Some(Box::new(move |command: &str| {
        if command.contains(&rm) {
            fs::write(&competing, "v2 competing\n").unwrap();
        }
    }));
    let results = restore(
        &f,
        &d,
        json!({"version":absent["id"],"expected":{(path.clone()):history::sha256(b"v1\n")}}),
    );
    *hook.lock().unwrap() = None;
    assert_eq!(results[0]["outcome"], "failed", "{results:?}");
    assert_eq!(results[0]["error"]["code"], "CONFLICT", "{results:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "v2 competing\n");

    // Installing binary content over a path that was absent when checked.
    let bin = f.path("firmware");
    fs::write(&bin, [0u8, 1, 2, 3]).unwrap();
    d.write
        .invoke(W::Remove, json!({"path":bin,"directory":false}))
        .unwrap();
    let present = f.versions(&bin)[1].clone();
    assert_eq!(present["state"], "present");
    let target = quote(&bin);
    let competing = bin.clone();
    *hook.lock().unwrap() = Some(Box::new(move |command: &str| {
        if command.contains("mv -f") && command.contains(&target) {
            fs::write(&competing, "competing\n").unwrap();
        }
    }));
    let results = restore(&f, &d, json!({"version":present["id"]}));
    *hook.lock().unwrap() = None;
    assert_eq!(results[0]["outcome"], "failed", "{results:?}");
    assert_eq!(results[0]["error"]["code"], "CONFLICT", "{results:?}");
    assert_eq!(fs::read_to_string(&bin).unwrap(), "competing\n");
    assert!(!fs::read_dir(&f.root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".shell-projection")
    }));
}

/// Undoing a text restore puts back the previous permissions too (C4).
#[test]
fn undoing_a_text_restore_restores_the_previous_mode() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let path = f.path("token");
    fs::write(&path, "public\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    d.write
        .invoke(W::Remove, json!({"path":path,"directory":false}))
        .unwrap();
    let public = f.versions(&path)[1].clone();
    assert_eq!(public["mode"], "644");
    fs::write(&path, "private\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let results = restore(&f, &d, json!({"version":public["id"]}));
    assert_eq!(results[0]["outcome"], "restored", "{results:?}");
    assert_eq!(mode(&path), 0o644);
    let undo = restore(&f, &d, json!({"version":results[0]["before"]}));
    assert_eq!(undo[0]["outcome"], "restored", "{undo:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "private\n");
    assert_eq!(mode(&path), 0o600);
}

/// Paths a snapshot did not cover (skipped, outside its roots, or not seen by
/// a truncated snapshot) are unknown in a diff, never added or removed (A5).
#[test]
fn diff_reports_paths_a_snapshot_did_not_cover_as_unknown() {
    let f = fixture(HistoryConfig::default());
    let d = f.connect();
    let etc = f.root.join("etc");
    fs::create_dir(&etc).unwrap();
    fs::write(etc.join("a"), "a\n").unwrap();
    let secret = etc.join("secret");
    fs::write(&secret, "s\n").unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    let s1 = snapshot_of(&f, &d, &etc);
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(s1["skipped"][0]["path"], secret.to_str().unwrap(), "{s1}");
    let s2 = snapshot_of(&f, &d, &etc);
    let other = f.root.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("x"), "x\n").unwrap();
    let s3 = snapshot_of(&f, &d, &other);
    let status = |diff: &Value, path: &Path| -> String {
        diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["path"] == path.to_str().unwrap())
            .unwrap_or_else(|| panic!("{path:?} missing from {diff}"))["status"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let pc_diff = |from: &Value, to: &Value| {
        f.call(
            Read,
            "history.diff",
            None,
            json!({"from":{"snapshot":from["id"]},"to":{"snapshot":to["id"]}}),
        )
    };
    for (from, to) in [(&s1, &s2), (&s2, &s1)] {
        let diff = pc_diff(from, to);
        assert_eq!(status(&diff, &secret), "unknown", "{diff}");
    }
    for (from, to) in [(&s2, &s3), (&s3, &s2)] {
        let diff = pc_diff(from, to);
        assert_eq!(status(&diff, &other.join("x")), "unknown", "{diff}");
        assert_eq!(status(&diff, &etc.join("a")), "unknown", "{diff}");
    }
    // A filter outside the snapshot roots against the device.
    let diff = f.call(
        Read,
        "history.diff",
        Some(&d),
        json!({"from":{"snapshot":s2["id"]},"to":{"current":true},"paths":[other.join("x").to_str().unwrap()]}),
    );
    assert_eq!(status(&diff, &other.join("x")), "unknown", "{diff}");
    assert!(diff["added"].as_array().unwrap().is_empty(), "{diff}");
    // A truncated snapshot cannot tell that a file is new.
    let truncated = f.call(
        Write,
        "history.snapshot.create",
        Some(&d),
        json!({"roots":[etc.to_str().unwrap()],"maxFiles":1}),
    );
    assert_eq!(truncated["truncated"], true, "{truncated}");
    fs::write(etc.join("zzz"), "later\n").unwrap();
    let diff = f.call(
        Read,
        "history.diff",
        Some(&d),
        json!({"from":{"snapshot":truncated["id"]},"to":{"current":true}}),
    );
    assert_eq!(status(&diff, &etc.join("zzz")), "unknown", "{diff}");
    assert!(diff["added"].as_array().unwrap().is_empty(), "{diff}");
}

/// Binary restores need files.append and files.install, so discovery must
/// say so (A6).
#[test]
fn restore_capability_requires_append_and_install() {
    for missing in ["files.append", "files.install"] {
        let mut caps = json!({"operations":{}});
        for op in [
            "files.stat",
            "files.list",
            "files.download",
            "files.write",
            "files.create",
            "files.remove",
            "files.chmod",
            "files.append",
            "files.install",
        ] {
            caps["operations"][op] = json!({"supported": op != missing});
        }
        let operations = history::operations(Some(&caps));
        let restore = operations
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["descriptor"]["operation"] == "history.restore")
            .unwrap();
        assert_eq!(restore["capability"]["supported"], false, "{missing}");
    }
}

/// A failed mode fix on a binary restore is reported like a text restore:
/// the content is in place, the mode is not (A6).
#[test]
fn binary_restore_with_a_failed_mode_fix_is_partial() {
    let f = fixture(HistoryConfig::default());
    let (d, _, fail) = scripted(&f);
    let path = f.path("tool.bin");
    fs::write(&path, [0u8, 7, 7]).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
    d.write
        .invoke(W::Remove, json!({"path":path,"directory":false}))
        .unwrap();
    let before = f.versions(&path)[1].clone();
    assert_eq!(before["mode"], "751");
    *fail.lock().unwrap() = Some("chmod ");
    let results = restore(&f, &d, json!({"version":before["id"]}));
    *fail.lock().unwrap() = None;
    assert_eq!(results[0]["outcome"], "partial", "{results:?}");
    assert!(results[0]["error"]["message"].as_str().is_some());
    assert_eq!(fs::read(&path).unwrap(), [0u8, 7, 7]);
    let actual = format!("{:o}", mode(&path));
    assert_ne!(actual, "751");
    assert_eq!(f.versions(&path)[0]["mode"], actual);
}

/// Detaching history while a restore runs stops the restore's remaining
/// writes instead of letting them run unrecorded (A2, core side).
#[test]
fn restore_stops_writing_when_recording_is_detached_mid_way() {
    let f = fixture(HistoryConfig::default());
    let (d, hook) = hooked(&f);
    let etc = f.root.join("etc");
    fs::create_dir(&etc).unwrap();
    fs::write(etc.join("a"), "1\n").unwrap();
    fs::write(etc.join("b"), "1\n").unwrap();
    let snapshot = snapshot_of(&f, &d, &etc);
    fs::write(etc.join("a"), "2\n").unwrap();
    fs::write(etc.join("b"), "2\n").unwrap();
    let b = quote(etc.join("b").to_str().unwrap());
    let weak = Arc::downgrade(&d);
    *hook.lock().unwrap() = Some(Box::new(move |command: &str| {
        if command.contains(&b)
            && let Some(d) = weak.upgrade()
        {
            d.write.set_interceptor(None);
        }
    }));
    let results = restore(&f, &d, json!({"snapshot":snapshot["id"]}));
    *hook.lock().unwrap() = None;
    assert_eq!(results[0]["outcome"], "restored", "{results:?}");
    assert!(results[0]["before"].is_string(), "{results:?}");
    assert_eq!(results[1]["outcome"], "failed", "{results:?}");
    assert_eq!(fs::read_to_string(etc.join("b")).unwrap(), "2\n");
}

// ---------- tool profiles ----------

/// Tool sets the restore guards are tested on. The reference device is
/// BusyBox/OpenWrt without `stat` (signatures come from the `ls` fallback),
/// sometimes without any hash tool (the PC hashes content within a budget).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Tools {
    /// Every macOS tool: native `stat`, `sha256sum`.
    Native,
    /// Stock OpenWrt BusyBox: no stat, base64, od, cksum, stty, diff, hostname.
    OpenWrt,
    /// OpenWrt without `sha256sum` and `md5sum`.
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
/// Canned replies: a command answered without running a shell.
type Reply = Arc<std::sync::Mutex<Option<Box<dyn FnMut(&str) -> Option<CommandOutput> + Send>>>>;
/// Local transport whose shell sees only a profile's tools (a PATH of
/// symlinks), with a hook run before each command and optional replies.
struct Profiled {
    local: LocalTransport,
    path: String,
    hook: Hook,
    reply: Reply,
}
impl Transport for Profiled {
    fn exec(
        &self,
        command: &str,
        options: ExecOptions,
    ) -> shell_projection_core::Result<CommandOutput> {
        if let Some(hook) = self.hook.lock().unwrap().as_mut() {
            hook(command);
        }
        if let Some(reply) = self.reply.lock().unwrap().as_mut()
            && let Some(output) = reply(command)
        {
            return Ok(output);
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
        self.local.disconnect()
    }
}
struct Dev {
    driver: Arc<Driver>,
    hook: Hook,
    reply: Reply,
    _bin: tempfile::TempDir,
}
/// A history-attached session limited to `tools`; `scripts` replace tools
/// with shell scripts.
fn profiled(f: &Fixture, tools: Tools, kind: &str, scripts: &[(&str, String)]) -> Dev {
    let bin = tempfile::tempdir().unwrap();
    for source in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        for entry in fs::read_dir(source).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if tools.keeps(&name) && !bin.path().join(&name).exists() {
                let _ = std::os::unix::fs::symlink(entry.path(), bin.path().join(&name));
            }
        }
    }
    for (name, script) in scripts {
        let _ = fs::remove_file(bin.path().join(name));
        fs::write(bin.path().join(name), script).unwrap();
        fs::set_permissions(bin.path().join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let hook: Hook = Default::default();
    let reply: Reply = Default::default();
    let d = Driver::new(
        Arc::new(Profiled {
            local: LocalTransport::new(silent_events()),
            path: bin.path().to_str().unwrap().to_owned(),
            hook: hook.clone(),
            reply: reply.clone(),
        }),
        Platform::Mac,
        kind,
    )
    .unwrap();
    let info = d.read.invoke(R::Info, Value::Null).unwrap().json().unwrap();
    let expected = match tools {
        Tools::Native => "native",
        Tools::OpenWrt => "shellFallback",
        Tools::OpenWrtHashless => "hostEmulated",
    };
    assert_eq!(
        info["strategies"]["files.stat"]["strategy"], expected,
        "{tools:?}"
    );
    history::attach(&d, f.history.clone(), &f.device, &json!({"type":"local"})).unwrap();
    Dev {
        driver: Arc::new(d),
        hook,
        reply,
        _bin: bin,
    }
}
fn no_staging_left(dir: &Path) -> bool {
    !fs::read_dir(dir).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".shell-projection-")
    })
}

/// Restoring an absent state deletes an unchanged file with every stat
/// strategy, including the `ls` fallback of stat-less BusyBox devices, and
/// still keeps a file that changed right before `rm` (R1).
#[test]
fn restore_delete_works_with_every_stat_strategy() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let path = f.path("added");
        let create = || {
            d.driver
                .write
                .invoke(W::Create, json!({"path":path,"content":"v1\n"}))
                .unwrap();
            let absent = f.versions(&path)[1].clone();
            assert_eq!(absent["state"], "absent");
            absent
        };
        let expected = json!({(path.clone()):history::sha256(b"v1\n")});
        let absent = create();
        let results = restore(
            &f,
            &d.driver,
            json!({"version":absent["id"],"expected":expected}),
        );
        assert_eq!(results[0]["outcome"], "deleted", "{tools:?}: {results:?}");
        assert!(!Path::new(&path).exists(), "{tools:?}");
        // A version restore of an absent state needs no expected hash.
        let absent = create();
        let results = restore(&f, &d.driver, json!({"version":absent["id"]}));
        assert_eq!(results[0]["outcome"], "deleted", "{tools:?}: {results:?}");
        // Changed right before rm: kept.
        let absent = create();
        let rm = format!("rm {}", quote(&path));
        let competing = path.clone();
        *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
            if command.contains(&rm) {
                fs::write(&competing, "v2 competing\n").unwrap();
            }
        }));
        let results = restore(
            &f,
            &d.driver,
            json!({"version":absent["id"],"expected":expected}),
        );
        *d.hook.lock().unwrap() = None;
        assert_eq!(
            results[0]["error"]["code"], "CONFLICT",
            "{tools:?}: {results:?}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "v2 competing\n");
    }
}

/// On a serial session without sha256sum/md5sum, binary content between the
/// PC hashing budget (64 KiB) and maxFileBytes is restored after the PC
/// verified the current content; install compares it again right before the
/// move, whose command re-tests the metadata (R2).
#[test]
fn hashless_serial_restore_of_binary_content_is_verified_on_the_pc() {
    for tools in [Tools::OpenWrtHashless, Tools::OpenWrt, Tools::Native] {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "serial", &[]);
        let path = f.path("blob.bin");
        let old: Vec<u8> = (0..100 * 1024).map(|i| (i % 251) as u8).collect();
        let current: Vec<u8> = (0..100 * 1024).map(|i| (i % 241) as u8).collect();
        fs::write(&path, &old).unwrap();
        d.driver
            .write
            .invoke(W::Remove, json!({"path":path,"directory":false}))
            .unwrap();
        let before = f.versions(&path)[1].clone();
        assert_eq!(before["state"], "present");
        fs::write(&path, &current).unwrap();
        let results = restore(&f, &d.driver, json!({"version":before["id"]}));
        assert_eq!(results[0]["outcome"], "restored", "{tools:?}: {results:?}");
        assert!(results[0]["before"].is_string(), "{tools:?}: {results:?}");
        assert_eq!(fs::read(&path).unwrap(), old, "{tools:?}");

        // Rewritten in place while the copy is staged: same size, same inode,
        // same mtime second. Only the content differs.
        fs::write(&path, &current).unwrap();
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        let competing: Vec<u8> = current.iter().map(|b| b ^ 0x5a).collect();
        let (target, bytes) = (path.clone(), competing.clone());
        let once = AtomicUsize::new(0);
        *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
            if command.contains("cat >>") && once.fetch_add(1, Ordering::SeqCst) == 0 {
                fs::write(&target, &bytes).unwrap();
                fs::File::options()
                    .write(true)
                    .open(&target)
                    .unwrap()
                    .set_modified(mtime)
                    .unwrap();
            }
        }));
        let results = restore(&f, &d.driver, json!({"version":before["id"]}));
        *d.hook.lock().unwrap() = None;
        assert_eq!(
            results[0]["error"]["code"], "CONFLICT",
            "{tools:?}: {results:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), competing, "{tools:?}");

        // Changed right before the move: the moving command refuses.
        let target = quote(&path);
        let short = path.clone();
        *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
            if command.contains("mv -f") && command.contains(&target) {
                fs::write(&short, b"short").unwrap();
            }
        }));
        let results = restore(&f, &d.driver, json!({"version":before["id"]}));
        *d.hook.lock().unwrap() = None;
        assert_eq!(
            results[0]["error"]["code"], "CONFLICT",
            "{tools:?}: {results:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"short", "{tools:?}");
        assert!(no_staging_left(&f.root), "{tools:?}");
    }
}

/// With several snapshot roots, the parents of a path are checked from the
/// outermost root containing it, so a root equal to the file does not skip
/// the check (R3).
#[test]
fn restore_checks_parents_from_the_outermost_snapshot_root() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let cfg = f.root.join("cfg");
        fs::create_dir_all(cfg.join("sub")).unwrap();
        let a = cfg.join("sub/a");
        fs::write(&a, "captured\n").unwrap();
        let snapshot = f.call(
            Write,
            "history.snapshot.create",
            Some(&d.driver),
            json!({"roots":[cfg.to_str().unwrap(), a.to_str().unwrap()]}),
        );
        let outside = f.root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("a"), "outside\n").unwrap();
        fs::remove_dir_all(cfg.join("sub")).unwrap();
        std::os::unix::fs::symlink(&outside, cfg.join("sub")).unwrap();
        for input in [
            json!({"snapshot":snapshot["id"]}),
            json!({"snapshot":snapshot["id"],"paths":[a.to_str().unwrap()]}),
        ] {
            let results = restore(&f, &d.driver, input);
            assert!(!results.is_empty());
            for result in &results {
                assert_eq!(
                    result["error"]["code"], "CONFLICT",
                    "{tools:?}: {results:?}"
                );
            }
        }
        assert_eq!(
            fs::read_to_string(outside.join("a")).unwrap(),
            "outside\n",
            "{tools:?}"
        );
    }
}

/// A file whose name merely starts like the tool's staging names is recorded
/// like any other, so a restore over it keeps an undo copy or is refused; a
/// name identical to a generated staging name is refused (R4a).
#[test]
fn restore_records_files_named_like_staging_files() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig {
            max_file_bytes: 16,
            ..Default::default()
        });
        let d = profiled(&f, tools, "local", &[]);
        let dir = f.root.join("etc");
        fs::create_dir(&dir).unwrap();
        let notes = dir.join(".shell-projection-notes");
        fs::write(&notes, "old\n").unwrap();
        let snapshot = snapshot_of(&f, &d.driver, &dir);
        // Too large to store as the undo copy: refused, untouched.
        fs::write(&notes, "x".repeat(40)).unwrap();
        let results = restore(&f, &d.driver, json!({"snapshot":snapshot["id"]}));
        assert_eq!(results[0]["outcome"], "failed", "{tools:?}: {results:?}");
        assert_eq!(fs::read_to_string(&notes).unwrap(), "x".repeat(40));
        // Small enough: restored with a before version.
        fs::write(&notes, "new\n").unwrap();
        let results = restore(&f, &d.driver, json!({"snapshot":snapshot["id"]}));
        assert_eq!(results[0]["outcome"], "restored", "{tools:?}: {results:?}");
        assert!(results[0]["before"].is_string(), "{tools:?}: {results:?}");
        assert!(results[0].get("historyWarning").is_none(), "{results:?}");
        assert_eq!(fs::read_to_string(&notes).unwrap(), "old\n");

        // Exactly a generated staging name: its writes are not recorded, so
        // a restore refuses it instead of writing without an undo copy.
        let other = f.root.join("other");
        fs::create_dir(&other).unwrap();
        let staged = other.join(format!(".shell-projection-restore-{}", "0".repeat(32)));
        fs::write(&staged, "old\n").unwrap();
        let snapshot = snapshot_of(&f, &d.driver, &other);
        fs::write(&staged, "new\n").unwrap();
        let results = restore(&f, &d.driver, json!({"snapshot":snapshot["id"]}));
        assert_eq!(results[0]["outcome"], "failed", "{tools:?}: {results:?}");
        assert_eq!(fs::read_to_string(&staged).unwrap(), "new\n");
    }
}

/// A restore whose content already matches but whose mode differs changes
/// the mode, says so, and records it so it can be undone (R4b).
#[test]
fn restoring_only_the_mode_is_recorded_and_undoable() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let path = f.path("token");
        fs::write(&path, "same\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        d.driver
            .write
            .invoke(W::Remove, json!({"path":path,"directory":false}))
            .unwrap();
        let public = f.versions(&path)[1].clone();
        assert_eq!(public["mode"], "644");
        fs::write(&path, "same\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let results = restore(&f, &d.driver, json!({"version":public["id"]}));
        assert_eq!(results[0]["outcome"], "restored", "{tools:?}: {results:?}");
        assert_eq!(mode(&path), 0o644, "{tools:?}");
        let before = f
            .versions(&path)
            .into_iter()
            .find(|v| v["id"] == results[0]["before"])
            .unwrap_or_else(|| panic!("{tools:?}: no before version: {results:?}"));
        assert_eq!(before["mode"], "600", "{before}");
        let after = f.versions(&path)[0].clone();
        assert_eq!(after["id"], results[0]["after"], "{results:?}");
        assert_eq!(after["mode"], "644", "{after}");
        let undo = restore(&f, &d.driver, json!({"version":results[0]["before"]}));
        assert_eq!(undo[0]["outcome"], "restored", "{tools:?}: {undo:?}");
        assert_eq!(mode(&path), 0o600, "{tools:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "same\n");
        // Nothing to change: unchanged, nothing recorded.
        let count = f.versions(&path).len();
        let again = restore(&f, &d.driver, json!({"version":results[0]["before"]}));
        assert_eq!(again[0]["outcome"], "unchanged", "{tools:?}: {again:?}");
        assert_eq!(f.versions(&path).len(), count);
    }
}

/// A mode-only restore whose recording is detached after the restore began
/// (here: while it reads the target) does not change the mode unrecorded;
/// like every other restore write, the chmod is refused.
#[test]
fn mode_only_restore_stops_when_recording_is_detached_mid_way() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let path = f.path("token");
        fs::write(&path, "same\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        d.driver
            .write
            .invoke(W::Remove, json!({"path":path,"directory":false}))
            .unwrap();
        let public = f.versions(&path)[1].clone();
        assert_eq!(public["mode"], "644");
        fs::write(&path, "same\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let count = f.versions(&path).len();
        let quoted = quote(&path);
        let weak = Arc::downgrade(&d.driver);
        *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
            if command.contains(&quoted)
                && let Some(d) = weak.upgrade()
            {
                d.write.set_interceptor(None);
            }
        }));
        let results = restore(&f, &d.driver, json!({"version":public["id"]}));
        *d.hook.lock().unwrap() = None;
        assert_eq!(results[0]["outcome"], "failed", "{tools:?}: {results:?}");
        assert_eq!(mode(&path), 0o600, "{tools:?}");
        assert_eq!(f.versions(&path).len(), count, "{tools:?}");
    }
}

/// Installing over an existing file re-tests `expected` in the same device
/// command as the move, for files.install and for binary restores (R5).
#[test]
fn install_over_a_file_rechecks_expected_in_the_moving_command() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let target = f.path("target");
        fs::write(&target, "old\n").unwrap();
        let staged = f.path("staged");
        fs::write(&staged, "new\n").unwrap();
        let st = d
            .driver
            .read
            .invoke(R::Stat, json!({"path":target,"strong":true}))
            .unwrap()
            .json()
            .unwrap();
        let quoted = quote(&target);
        let competing = target.clone();
        *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
            if command.contains("mv -f") && command.contains(&quoted) {
                fs::write(&competing, "competing write\n").unwrap();
            }
        }));
        let refused = d
            .driver
            .write
            .invoke(
                W::Install,
                json!({"from":staged,"to":target,"expected":st["signature"]}),
            )
            .unwrap_err();
        *d.hook.lock().unwrap() = None;
        assert!(refused.starts_with("CONFLICT"), "{tools:?}: {refused}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "competing write\n");

        // A binary restore over an existing binary file.
        let bin = f.path("firmware");
        fs::write(&bin, [0u8, 1, 2, 3]).unwrap();
        d.driver
            .write
            .invoke(W::Remove, json!({"path":bin,"directory":false}))
            .unwrap();
        let present = f.versions(&bin)[1].clone();
        fs::write(&bin, [9u8, 0, 9]).unwrap();
        let quoted = quote(&bin);
        let competing = bin.clone();
        *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
            if command.contains("mv -f") && command.contains(&quoted) {
                fs::write(&competing, "competing\n").unwrap();
            }
        }));
        let results = restore(&f, &d.driver, json!({"version":present["id"]}));
        *d.hook.lock().unwrap() = None;
        assert_eq!(
            results[0]["error"]["code"], "CONFLICT",
            "{tools:?}: {results:?}"
        );
        assert_eq!(fs::read_to_string(&bin).unwrap(), "competing\n");
        assert!(no_staging_left(&f.root), "{tools:?}");
    }
}

/// When the walk stops at its entry limit, snapshot files it never reached
/// are unknown in a diff with the device, not removed (R7).
#[test]
fn diff_reports_files_beyond_the_walk_entry_limit_as_unknown() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let etc = f.root.join("etc");
        let a = etc.join("a");
        fs::create_dir_all(&a).unwrap();
        let z = etc.join("z.conf");
        fs::write(&z, "z\n").unwrap();
        let snapshot = snapshot_of(&f, &d.driver, &etc);
        assert_eq!(snapshot["files"], 1, "{snapshot}");
        // The device now lists 20001 directories under etc/a; the listings
        // are answered without a shell to keep the test fast.
        let mut listing = Vec::new();
        for n in 0..20_001 {
            listing.extend_from_slice(format!("directory\0d{n}\0").as_bytes());
        }
        let a = a.to_str().unwrap().to_owned();
        let (big, sub) = (format!("cd {} ||", quote(&a)), format!("cd '{a}/d"));
        *d.reply.lock().unwrap() = Some(Box::new(move |command: &str| {
            let stdout = if command.starts_with(&big) {
                listing.clone()
            } else if command.starts_with(&sub) {
                Vec::new()
            } else {
                return None;
            };
            Some(CommandOutput {
                stdout,
                stderr: Vec::new(),
                code: 0,
            })
        }));
        let diff = f.call(
            Read,
            "history.diff",
            Some(&d.driver),
            json!({"from":{"snapshot":snapshot["id"]},"to":{"current":true}}),
        );
        *d.reply.lock().unwrap() = None;
        let entry = diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["path"] == z.to_str().unwrap())
            .unwrap_or_else(|| panic!("{tools:?}: z.conf missing"))
            .clone();
        assert_eq!(entry["status"], "unknown", "{tools:?}: {entry}");
        assert!(diff["removed"].as_array().unwrap().is_empty(), "{tools:?}");
    }
}

/// Two writers installing to the same absent destination cannot both
/// succeed: the name is claimed atomically (`ln` fails when it exists), so a
/// destination created after the absence test is not overwritten (R8).
#[test]
fn installs_to_the_same_absent_destination_cannot_both_succeed() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let dest = f.path("dest");
        // A competing writer creates the destination right before the tool
        // that places the staged file runs.
        let racer = |tool: &str| {
            format!(
                "#!/bin/sh\nfor last do :; done\nif [ \"$last\" = {} ] && [ ! -e \"$last\" ]; then printf 'competing\\n' > \"$last\"; fi\nexec /bin/{tool} \"$@\"\n",
                quote(&dest)
            )
        };
        let d = profiled(
            &f,
            tools,
            "local",
            &[("mv", racer("mv")), ("ln", racer("ln"))],
        );
        let staged = f.path("staged");
        fs::write(&staged, "mine\n").unwrap();
        let refused = d
            .driver
            .write
            .invoke(W::Install, json!({"from":staged,"to":dest,"expected":null}))
            .unwrap_err();
        assert!(refused.starts_with("CONFLICT"), "{tools:?}: {refused}");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "competing\n");

        // A binary restore to the absent path.
        fs::write(&dest, [0u8, 1, 2]).unwrap();
        d.driver
            .write
            .invoke(W::Remove, json!({"path":dest,"directory":false}))
            .unwrap();
        let present = f.versions(&dest)[1].clone();
        let results = restore(&f, &d.driver, json!({"version":present["id"]}));
        assert_eq!(
            results[0]["error"]["code"], "CONFLICT",
            "{tools:?}: {results:?}"
        );
        assert_eq!(fs::read_to_string(&dest).unwrap(), "competing\n");
        assert!(no_staging_left(&f.root), "{tools:?}");
        // Without a competing writer the install succeeds and leaves no
        // staging name behind.
        let other = f.path("other");
        fs::write(&staged, "mine\n").unwrap();
        d.driver
            .write
            .invoke(
                W::Install,
                json!({"from":staged,"to":other,"expected":null}),
            )
            .unwrap();
        assert_eq!(fs::read_to_string(&other).unwrap(), "mine\n");
        assert!(!Path::new(&staged).exists(), "{tools:?}");
    }
    // Where hard links fail (FAT, no `ln`), the tested `mv` still installs.
    let f = fixture(HistoryConfig::default());
    let d = profiled(
        &f,
        Tools::OpenWrt,
        "local",
        &[("ln", "#!/bin/sh\nexit 1\n".into())],
    );
    let (staged, dest) = (f.path("staged"), f.path("dest"));
    fs::write(&staged, "mine\n").unwrap();
    d.driver
        .write
        .invoke(W::Install, json!({"from":staged,"to":dest,"expected":null}))
        .unwrap();
    assert_eq!(fs::read_to_string(&dest).unwrap(), "mine\n");
    assert!(!Path::new(&staged).exists());
    fs::write(&staged, "again\n").unwrap();
    let refused = d
        .driver
        .write
        .invoke(W::Install, json!({"from":staged,"to":dest,"expected":null}))
        .unwrap_err();
    assert!(refused.starts_with("CONFLICT"), "{refused}");
    assert_eq!(fs::read_to_string(&dest).unwrap(), "mine\n");
}

/// An editor save re-tests the version it was given in the same device
/// command as the final move: an edit by another process while the new
/// content is uploaded wins (CONFLICT, its bytes survive). Without a device
/// hash tool the metadata signature observed before the upload is re-tested.
#[test]
fn editor_save_rechecks_the_version_in_the_moving_command() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let path = f.path("edited.conf");
        fs::write(&path, "v1\n").unwrap();
        // Unraced saves still work.
        save(&d.driver, &path, "v2\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "v2\n", "{tools:?}");
        let mut cases = Vec::new();
        if tools != Tools::OpenWrtHashless {
            // Same size ("v2\n"), same inode, same mtime: only a content
            // digest sees it.
            cases.push(b"v3\n".to_vec());
        }
        cases.push(b"competing, longer\n".to_vec());
        for competing in cases {
            let version = read(&d.driver, &path)["version"].clone();
            let mtime = fs::metadata(&path).unwrap().modified().unwrap();
            let (quoted, target, bytes) = (quote(&path), path.clone(), competing.clone());
            let once = AtomicUsize::new(0);
            *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
                if command.contains("mv -f")
                    && command.contains(&quoted)
                    && once.fetch_add(1, Ordering::SeqCst) == 0
                {
                    let mut file = fs::File::options()
                        .write(true)
                        .truncate(true)
                        .open(&target)
                        .unwrap();
                    std::io::Write::write_all(&mut file, &bytes).unwrap();
                    file.set_modified(mtime).unwrap();
                }
            }));
            let refused = d
                .driver
                .write
                .invoke(
                    W::Save,
                    json!({"path":path,"content":"mine\n","version":version}),
                )
                .unwrap_err();
            *d.hook.lock().unwrap() = None;
            assert!(refused.starts_with("CONFLICT"), "{tools:?}: {refused}");
            assert_eq!(fs::read(&path).unwrap(), competing, "{tools:?}");
            assert!(no_staging_left(&f.root), "{tools:?}");
        }
    }
}

/// A snapshot path that is absent now is `removed` in a diff with the
/// device, also when the path is itself a snapshot root (a file, or a
/// directory that is gone) and when the diff is filtered to it.
#[test]
fn diff_reports_deleted_snapshot_roots_and_filtered_paths_as_removed() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let single = f.root.join("single.conf");
        fs::write(&single, "one\n").unwrap();
        let etc = f.root.join("etc");
        fs::create_dir(&etc).unwrap();
        fs::write(etc.join("a"), "a\n").unwrap();
        fs::write(etc.join("b"), "b\n").unwrap();
        let gone = f.root.join("gone");
        fs::create_dir(&gone).unwrap();
        fs::write(gone.join("c"), "c\n").unwrap();
        let snapshot = f.call(
            Write,
            "history.snapshot.create",
            Some(&d.driver),
            json!({"roots":[single.to_str().unwrap(), etc.to_str().unwrap(), gone.to_str().unwrap()]}),
        );
        assert_eq!(snapshot["files"], 4, "{snapshot}");
        fs::remove_file(&single).unwrap();
        fs::remove_file(etc.join("b")).unwrap();
        fs::remove_dir_all(&gone).unwrap();
        let diff = |paths: Option<Vec<&Path>>| {
            let mut input = json!({"from":{"snapshot":snapshot["id"]},"to":{"current":true}});
            if let Some(paths) = paths {
                input["paths"] = json!(
                    paths
                        .iter()
                        .map(|p| p.to_str().unwrap())
                        .collect::<Vec<_>>()
                );
            }
            f.call(Read, "history.diff", Some(&d.driver), input)
        };
        let removed = [single.clone(), etc.join("b"), gone.join("c")];
        let all = diff(None);
        for path in &removed {
            assert!(
                all["removed"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(path.to_str().unwrap())),
                "{tools:?}: {path:?} not removed in {all}"
            );
        }
        assert!(
            all["unknown"].as_array().unwrap().is_empty(),
            "{tools:?}: {all}"
        );
        for path in &removed {
            let filtered = diff(Some(vec![path]));
            assert_eq!(
                filtered["removed"],
                json!([path.to_str().unwrap()]),
                "{tools:?}: {filtered}"
            );
            assert!(
                filtered["unknown"].as_array().unwrap().is_empty(),
                "{tools:?}: {filtered}"
            );
        }
    }
}

fn full_mode(path: &str) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// `mode` is the same octal text with every stat strategy: at least three
/// digits, a fourth for setuid, setgid or sticky.
#[test]
fn stat_mode_is_canonical_octal_with_every_strategy() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let path = f.path("modes");
        fs::write(&path, "x\n").unwrap();
        for (bits, text) in [
            (0o000, "000"),
            (0o007, "007"),
            (0o070, "070"),
            (0o640, "640"),
            (0o4755, "4755"),
            (0o1644, "1644"),
        ] {
            fs::set_permissions(&path, fs::Permissions::from_mode(bits)).unwrap();
            assert_eq!(full_mode(&path), bits, "{tools:?}: chmod {bits:o}");
            let stat = d
                .driver
                .read
                .invoke(R::Stat, json!(path))
                .unwrap()
                .json()
                .unwrap();
            assert_eq!(stat["mode"], text, "{tools:?}: {stat}");
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }
}

/// Restoring a version whose mode starts with zeros (`000`, `007`, or `0` as
/// older recordings of the `ls` fallback stored it) or carries a setuid digit
/// over identical content applies and records that mode.
#[test]
fn restore_applies_modes_with_leading_zeros_and_special_bits() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let path = f.path("token");
        // A setuid file is readable, so its version is captured normally.
        fs::write(&path, "same\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o4755)).unwrap();
        d.driver
            .write
            .invoke(W::Remove, json!({"path":path,"directory":false}))
            .unwrap();
        let setuid = f.versions(&path)[1].clone();
        assert_eq!(setuid["mode"], "4755", "{tools:?}: {setuid}");
        fs::write(&path, "same\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let results = restore(&f, &d.driver, json!({"version":setuid["id"]}));
        assert_eq!(results[0]["outcome"], "restored", "{tools:?}: {results:?}");
        assert_eq!(full_mode(&path), 0o4755, "{tools:?}");
        assert_eq!(f.versions(&path)[0]["mode"], "4755", "{tools:?}");

        // A file without owner permissions cannot be read (and so captured)
        // without root; such versions are recorded on a root device. Store
        // one by editing a captured version's recorded mode.
        for (recorded, bits, text) in [
            ("000", 0o000, "000"),
            ("0", 0o000, "000"),
            ("007", 0o007, "007"),
        ] {
            fs::write(&path, "same\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            d.driver
                .write
                .invoke(W::Remove, json!({"path":path,"directory":false}))
                .unwrap();
            let version = f.versions(&path)[1].clone();
            assert_eq!(version["mode"], "644", "{tools:?}: {version}");
            set_recorded_mode(&f, version["id"].as_str().unwrap(), recorded);
            fs::write(&path, "same\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            let results = restore(&f, &d.driver, json!({"version":version["id"]}));
            assert_eq!(
                results[0]["outcome"], "restored",
                "{tools:?} {recorded}: {results:?}"
            );
            assert_eq!(full_mode(&path), bits, "{tools:?} {recorded}");
            let versions = f.versions(&path);
            assert_eq!(versions[0]["id"], results[0]["after"], "{results:?}");
            assert_eq!(versions[0]["mode"], text, "{tools:?} {recorded}");
            let before = versions
                .iter()
                .find(|v| v["id"] == results[0]["before"])
                .unwrap_or_else(|| panic!("{tools:?}: no before version: {results:?}"));
            assert_eq!(before["mode"], "644", "{tools:?} {recorded}: {before}");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
}
/// Rewrite the recorded mode of a stored version manifest.
fn set_recorded_mode(f: &Fixture, id: &str, mode: &str) {
    fn find(dir: &Path, name: &str) -> Option<std::path::PathBuf> {
        for entry in fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|n| n == name) {
                return Some(path);
            }
            if path.is_dir()
                && let Some(found) = find(&path, name)
            {
                return Some(found);
            }
        }
        None
    }
    let manifest = find(&f.app, &format!("{id}.json")).expect("version manifest");
    let mut version: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    version["mode"] = json!(mode);
    fs::write(&manifest, serde_json::to_vec(&version).unwrap()).unwrap();
}

/// A binary restore whose staged copy history cannot check (its `stat`
/// fails) is refused: the install would otherwise run unrecorded and leave
/// no undo copy of the content it replaces.
#[test]
fn binary_restore_is_refused_when_the_staged_copy_cannot_be_checked() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let path = f.path("blob.bin");
        let old = vec![0u8, 1, 2, 3, 255];
        let current = vec![9u8, 0, 9, 0, 9];
        fs::write(&path, &old).unwrap();
        d.driver
            .write
            .invoke(W::Remove, json!({"path":path,"directory":false}))
            .unwrap();
        let before = f.versions(&path)[1].clone();
        assert_eq!(before["state"], "present");
        fs::write(&path, &current).unwrap();
        *d.reply.lock().unwrap() = Some(Box::new(|command: &str| {
            (command.contains(".shell-projection-restore-") && command.contains("printf absent"))
                .then(|| CommandOutput {
                    stdout: vec![],
                    stderr: b"injected stat failure".to_vec(),
                    code: 1,
                })
        }));
        let results = restore(&f, &d.driver, json!({"version":before["id"]}));
        *d.reply.lock().unwrap() = None;
        assert_eq!(results[0]["outcome"], "failed", "{tools:?}: {results:?}");
        assert_eq!(fs::read(&path).unwrap(), current, "{tools:?}");
        assert!(no_staging_left(&f.root), "{tools:?}");
    }
}

/// An existing blob counts as the stored undo copy only when it holds exactly
/// that content: a damaged blob is rewritten, so the before version of a
/// restore can be read back.
#[test]
fn a_damaged_blob_is_rewritten_before_it_serves_as_the_undo_copy() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let path = f.path("config");
        fs::write(&path, "precious\n").unwrap();
        save(&d.driver, &path, "edited\n");
        let edited = f.versions(&path)[0].clone();
        assert_eq!(f.content(&edited), "edited\n");
        let sha = history::sha256(b"precious\n");
        let blob = f
            .app
            .join("history")
            .join(&f.device)
            .join("blobs")
            .join(&sha[..2])
            .join(&sha);
        fs::write(&blob, "prec").unwrap();
        fs::write(&path, "precious\n").unwrap();
        let results = restore(&f, &d.driver, json!({"version":edited["id"]}));
        assert_eq!(results[0]["outcome"], "restored", "{tools:?}: {results:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "edited\n");
        let undo = f
            .versions(&path)
            .into_iter()
            .find(|v| v["id"] == results[0]["before"])
            .unwrap_or_else(|| panic!("{tools:?}: no before version: {results:?}"));
        assert_eq!(f.content(&undo), "precious\n", "{tools:?}");
    }
}

/// The directories above a snapshot root keep the kind they had when the
/// snapshot was taken: a parent of a single-file root that became a symbolic
/// link is not written through; a parent that was already a link then keeps
/// working while it points to the same place, and not once it is retargeted.
#[test]
fn snapshot_restore_checks_the_directories_above_its_roots() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let dir = f.root.join("d");
        fs::create_dir(&dir).unwrap();
        let config = dir.join("config.ini");
        fs::write(&config, "captured\n").unwrap();
        let real = f.root.join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("app.conf"), "captured\n").unwrap();
        let alias = f.root.join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let linked = alias.join("app.conf");
        let snapshot = f.call(
            Write,
            "history.snapshot.create",
            Some(&d.driver),
            json!({"roots":[config.to_str().unwrap(), linked.to_str().unwrap()]}),
        );
        assert_eq!(snapshot["files"], 2, "{tools:?}: {snapshot}");

        let outside = f.root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("config.ini"), "outside\n").unwrap();
        fs::remove_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&outside, &dir).unwrap();
        fs::write(real.join("app.conf"), "changed\n").unwrap();
        let results = restore(&f, &d.driver, json!({"snapshot":snapshot["id"]}));
        let result = |p: &Path| {
            results
                .iter()
                .find(|r| r["path"] == p.to_str().unwrap())
                .unwrap_or_else(|| panic!("{tools:?}: {results:?}"))
                .clone()
        };
        assert_eq!(
            result(&config)["error"]["code"],
            "CONFLICT",
            "{tools:?}: {results:?}"
        );
        assert_eq!(
            fs::read_to_string(outside.join("config.ini")).unwrap(),
            "outside\n",
            "{tools:?}"
        );
        assert_eq!(
            result(&linked)["outcome"],
            "restored",
            "{tools:?}: {results:?}"
        );
        assert_eq!(
            fs::read_to_string(real.join("app.conf")).unwrap(),
            "captured\n"
        );

        let other = f.root.join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("app.conf"), "other\n").unwrap();
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&other, &alias).unwrap();
        let results = restore(
            &f,
            &d.driver,
            json!({"snapshot":snapshot["id"],"paths":[linked.to_str().unwrap()]}),
        );
        assert_eq!(
            results[0]["error"]["code"], "CONFLICT",
            "{tools:?}: {results:?}"
        );
        assert_eq!(
            fs::read_to_string(other.join("app.conf")).unwrap(),
            "other\n",
            "{tools:?}"
        );
    }
}

/// `maxBytes` bounds the bytes a snapshot stores, also when files grow
/// between their `stat` and their read (like /proc files that report size 0).
#[test]
fn snapshot_max_bytes_counts_the_bytes_actually_read() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let dir = f.root.join("grow");
        fs::create_dir(&dir).unwrap();
        let files: Vec<(String, std::path::PathBuf)> = ["a", "b", "c"]
            .iter()
            .map(|name| {
                let path = dir.join(name);
                fs::write(&path, "").unwrap();
                (quote(path.to_str().unwrap()), path)
            })
            .collect();
        *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
            if command.contains("printf absent") {
                return;
            }
            for (quoted, path) in &files {
                if command.contains(quoted.as_str()) && fs::metadata(path).unwrap().len() == 0 {
                    fs::write(path, "x".repeat(60)).unwrap();
                }
            }
        }));
        let snapshot = f.call(
            Write,
            "history.snapshot.create",
            Some(&d.driver),
            json!({"roots":[dir.to_str().unwrap()],"maxBytes":100}),
        );
        *d.hook.lock().unwrap() = None;
        assert!(
            snapshot["totalBytes"].as_u64().unwrap() <= 100,
            "{tools:?}: {snapshot}"
        );
        assert_eq!(snapshot["truncated"], true, "{tools:?}: {snapshot}");
    }
}

/// A directory transfer builds its tree inside a staging directory; nothing
/// at or below it is history, so it cannot evict real undo records.
#[test]
fn directory_transfers_record_nothing_inside_the_staging_directory() {
    use shell_projection_core::file_jobs::{TransferOptions, transfer};
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let tree = f.root.join("in/tree");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::write(tree.join("a.conf"), "a\n").unwrap();
        fs::write(tree.join("sub/b.conf"), "b\n").unwrap();
        fs::create_dir(f.root.join("out")).unwrap();
        transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![tree.to_str().unwrap().to_owned()],
                directory: f.path("out"),
                conflict: "rename".into(),
                cut: false,
            },
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{tools:?}: {e}"));
        assert_eq!(
            fs::read_to_string(f.root.join("out/tree/sub/b.conf")).unwrap(),
            "b\n"
        );
        let files = f.call(Read, "history.files", None, json!({}));
        let staged: Vec<_> = files["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                e["path"]
                    .as_str()
                    .unwrap()
                    .contains("/.shell-projection-transfer-")
            })
            .collect();
        assert!(staged.is_empty(), "{tools:?}: {files}");
    }
}

/// The start of the `files.stat` command for `path`, the same with every stat
/// strategy (native `stat` and the `ls` fallback).
fn stat_command(path: &Path) -> String {
    format!(
        "if [ ! -e {0} ] && [ ! -L {0} ]; then printf absent",
        quote(path.to_str().unwrap())
    )
}
/// Replace the directory `dir` by a symbolic link to `outside`, keeping the
/// directory itself at `moved`.
fn swap_for_link(dir: &Path, moved: &Path, outside: &Path) {
    fs::rename(dir, moved).unwrap();
    std::os::unix::fs::symlink(outside, dir).unwrap();
}

/// The directories above a snapshot path are checked again right before
/// every device write of that path (the staging copy next to it included),
/// not only before the restore hashes, records and stages it: a directory
/// replaced by a symbolic link in between does not lead the restore outside
/// the snapshot, whether it creates, saves or installs the path.
#[test]
fn snapshot_restore_rechecks_parents_right_before_writing() {
    for tools in PROFILES {
        for kind in ["created", "saved", "installed"] {
            let f = fixture(HistoryConfig::default());
            let d = profiled(&f, tools, "local", &[]);
            let cfg = f.root.join("cfg");
            let sub = cfg.join("sub");
            fs::create_dir_all(&sub).unwrap();
            let file = sub.join("file");
            let captured: Vec<u8> = if kind == "installed" {
                vec![0, 1, 2, 3]
            } else {
                b"captured\n".to_vec()
            };
            fs::write(&file, &captured).unwrap();
            let snapshot = snapshot_of(&f, &d.driver, &cfg);
            assert_eq!(snapshot["files"], 1, "{tools:?}: {snapshot}");
            let outside = f.root.join("outside");
            fs::create_dir(&outside).unwrap();
            if kind == "created" {
                fs::remove_file(&file).unwrap();
            } else {
                fs::write(&file, "changed\n").unwrap();
                fs::write(outside.join("file"), "outside\n").unwrap();
            }
            // After the first check of the parents, when the restore first
            // looks at the path itself.
            let stat = stat_command(&file);
            let (dir, moved, target) = (sub.clone(), cfg.join("moved"), outside.clone());
            let mut swapped = false;
            *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
                if !swapped && command.contains(&stat) {
                    swapped = true;
                    swap_for_link(&dir, &moved, &target);
                }
            }));
            let results = restore(&f, &d.driver, json!({"snapshot":snapshot["id"]}));
            *d.hook.lock().unwrap() = None;
            assert_eq!(
                results[0]["error"]["code"], "CONFLICT",
                "{tools:?} {kind}: {results:?}"
            );
            if kind == "created" {
                assert!(!outside.join("file").exists(), "{tools:?} {kind}");
            } else {
                assert_eq!(
                    fs::read_to_string(outside.join("file")).unwrap(),
                    "outside\n",
                    "{tools:?} {kind}"
                );
            }
            assert!(no_staging_left(&outside), "{tools:?} {kind}");
        }
    }
}

/// The same check inside the mutating command itself: a directory replaced
/// by a symbolic link at the very last moment, right before the device runs
/// one of the commands that write the path (or the staging copy next to it).
/// Where the path exists, the directory it is swapped for holds a hard link
/// to the same file, so the path's own precondition (signature, content)
/// still holds through the link and only the parent test can refuse.
#[test]
fn snapshot_restore_rechecks_parents_in_the_mutating_command() {
    const STEPS: [&str; 10] = [
        "create",
        "save",
        "save copy",
        "stage",
        "append",
        "stage mode",
        "install",
        "delete",
        "mode only",
        "mode after content",
    ];
    for tools in PROFILES {
        for step in STEPS {
            // Only a device without sha256sum and md5sum copies the file
            // before an editor save.
            if step == "save copy" && tools != Tools::OpenWrtHashless {
                continue;
            }
            let f = fixture(HistoryConfig::default());
            let d = profiled(&f, tools, "local", &[]);
            let cfg = f.root.join("cfg");
            let sub = cfg.join("sub");
            fs::create_dir_all(&sub).unwrap();
            let file = sub.join("file");
            let p = file.to_str().unwrap().to_owned();
            let q = quote(&p);
            let binary = matches!(step, "stage" | "append" | "stage mode" | "install");
            if step != "delete" {
                let captured: &[u8] = if binary { &[0, 1, 2, 3] } else { b"captured\n" };
                fs::write(&file, captured).unwrap();
                fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
            }
            let snapshot = snapshot_of(&f, &d.driver, &cfg);
            let outside = f.root.join("outside");
            fs::create_dir(&outside).unwrap();
            match step {
                "create" => fs::remove_file(&file).unwrap(),
                "delete" => fs::write(&file, "added\n").unwrap(),
                "mode only" => {}
                _ => fs::write(&file, "changed\n").unwrap(),
            }
            if matches!(step, "mode only" | "mode after content") {
                fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            }
            let linked = !matches!(step, "create" | "mode after content");
            if linked {
                fs::hard_link(&file, outside.join("file")).unwrap();
            }
            let before = |path: &Path| fs::read(path).ok();
            let outside_before = before(&outside.join("file"));
            let mut input = json!({"snapshot":snapshot["id"]});
            if step == "delete" {
                let stat = d
                    .driver
                    .read
                    .invoke(R::Stat, json!({"path":p,"strong":true}))
                    .unwrap()
                    .json()
                    .unwrap();
                input["paths"] = json!([p]);
                input["expected"] = json!({ p.clone(): stat["sha256"] });
            }
            let mutating = move |command: &str| -> bool {
                let staging = command.contains(".shell-projection-restore-");
                match step {
                    "create" => {
                        command.contains("set -C") && command.contains(&format!("{q} 2>/dev/null"))
                    }
                    "save" => {
                        command.contains("cat > ")
                            && command.contains("mv -f")
                            && command.contains(&q)
                    }
                    // The bounded device copy: `head -c`, `dd` or `cat`
                    // under `ulimit -f` (see `ShellTarget::save`).
                    "save copy" => {
                        command.contains(&format!("{q} 2>/dev/null > "))
                            || command.contains(&format!("dd if={q} "))
                            || command.contains(&format!("exec cat {q} 2>/dev/null)"))
                    }
                    "stage" => staging && command.contains("set -C"),
                    "append" => staging && command.contains("cat >> "),
                    "stage mode" => staging && command.contains("chmod 644 "),
                    "install" => {
                        staging && command.contains(&q) && !command.contains("printf absent")
                    }
                    "delete" => command.contains(&format!("rm {q}")),
                    _ => command.contains(&format!("chmod 644 {q}")),
                }
            };
            let (dir, moved, target) = (sub.clone(), cfg.join("moved"), outside.clone());
            let (written, q) = (file.clone(), quote(&p));
            let (mut saved, mut hard_linked, mut swapped) = (false, false, false);
            *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
                if step == "mode after content" && !saved {
                    // Once the save has run, link the file it wrote into
                    // `outside` before the restore looks at it again, so the
                    // file seen through the link later is the same file
                    // with the same link count.
                    saved = command.contains("cat > ")
                        && command.contains("mv -f")
                        && command.contains(&q);
                    return;
                }
                if step == "mode after content" && !hard_linked {
                    hard_linked = true;
                    fs::hard_link(&written, target.join("file")).unwrap();
                }
                if !swapped && mutating(command) {
                    swapped = true;
                    swap_for_link(&dir, &moved, &target);
                }
            }));
            let results = restore(&f, &d.driver, input);
            *d.hook.lock().unwrap() = None;
            assert!(
                fs::symlink_metadata(&sub).unwrap().file_type().is_symlink(),
                "{tools:?} {step}: the swap did not happen: {results:?}"
            );
            let real = cfg.join("moved/file");
            if step == "mode after content" {
                // The content was written inside the snapshot tree before the
                // swap; the mode is not applied through the link.
                assert_eq!(
                    results[0]["outcome"], "partial",
                    "{tools:?} {step}: {results:?}"
                );
                assert_eq!(mode(real.to_str().unwrap()), 0o600, "{tools:?} {step}");
            } else {
                assert_eq!(
                    results[0]["outcome"], "failed",
                    "{tools:?} {step}: {results:?}"
                );
                assert_eq!(
                    results[0]["error"]["code"], "CONFLICT",
                    "{tools:?} {step}: {results:?}"
                );
                assert_eq!(
                    before(&outside.join("file")),
                    outside_before,
                    "{tools:?} {step}"
                );
                if linked && step != "delete" {
                    let expected = if step == "mode only" { 0o600 } else { 0o644 };
                    assert_eq!(mode(real.to_str().unwrap()), expected, "{tools:?} {step}");
                }
            }
            assert!(no_staging_left(&outside), "{tools:?} {step}");
        }
    }
}

/// A symbolic link above a snapshot root that the snapshot recorded must
/// still point to the same target in the command that writes: a link
/// re-pointed right before that command does not lead the restore elsewhere.
#[test]
fn snapshot_restore_retests_a_recorded_link_target_in_the_mutating_command() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let real = f.root.join("real");
        let other = f.root.join("other");
        fs::create_dir(&real).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(real.join("app.conf"), "captured\n").unwrap();
        let alias = f.root.join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let linked = alias.join("app.conf");
        let snapshot = f.call(
            Write,
            "history.snapshot.create",
            Some(&d.driver),
            json!({"roots":[linked.to_str().unwrap()]}),
        );
        assert_eq!(snapshot["files"], 1, "{tools:?}: {snapshot}");
        fs::remove_file(real.join("app.conf")).unwrap();
        let claim = format!("{} 2>/dev/null", quote(linked.to_str().unwrap()));
        let (link, target) = (alias.clone(), other.clone());
        let mut swapped = false;
        *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
            if !swapped && command.contains("set -C") && command.contains(&claim) {
                swapped = true;
                fs::remove_file(&link).unwrap();
                std::os::unix::fs::symlink(&target, &link).unwrap();
            }
        }));
        let results = restore(&f, &d.driver, json!({"snapshot":snapshot["id"]}));
        *d.hook.lock().unwrap() = None;
        assert_eq!(
            fs::read_link(&alias).unwrap(),
            other,
            "{tools:?}: no swap: {results:?}"
        );
        assert_eq!(
            results[0]["error"]["code"], "CONFLICT",
            "{tools:?}: {results:?}"
        );
        assert!(!other.join("app.conf").exists(), "{tools:?}");
        assert!(!real.join("app.conf").exists(), "{tools:?}");
    }
}

/// The internal `parents` input of the file writes only adds a condition:
/// it is refused unless it names directories above the path, a wrong
/// expectation refuses the write with nothing written, and a right one does
/// not lift the write's own preconditions.
#[test]
fn parents_input_only_adds_a_condition() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let dir = f.root.join("dir");
        fs::create_dir(&dir).unwrap();
        let file = dir.join("file");
        let p = file.to_str().unwrap().to_owned();
        let up = |path: &Path| path.to_str().unwrap().to_owned();
        let chain = |last: &str| {
            let mut parents: Vec<Value> = Path::new(&p)
                .ancestors()
                .skip(1)
                .filter(|a| *a != Path::new("/"))
                .map(|a| json!({"path":up(a),"type":"directory"}))
                .collect();
            parents.reverse();
            parents.last_mut().unwrap()["type"] = json!(last);
            Value::Array(parents)
        };
        let create = |parents: Value| {
            d.driver.write.invoke(
                W::Create,
                json!({"path":p,"content":"x\n","parents":parents}),
            )
        };
        for invalid in [
            json!("nope"),
            json!([{"path":up(&f.root.join("elsewhere")),"type":"directory"}]),
            json!([{"path":p,"type":"directory"}]),
            json!([{"path":up(&dir),"type":"directory","extra":true}]),
            json!([{"path":up(&dir),"type":"mystery"}]),
        ] {
            let error = create(invalid.clone()).unwrap_err();
            assert!(
                error.starts_with("INVALID_REQUEST"),
                "{tools:?} {invalid}: {error}"
            );
        }
        let error = create(chain("link")).unwrap_err();
        assert!(error.starts_with("CONFLICT"), "{tools:?}: {error}");
        assert!(!file.exists(), "{tools:?}");
        create(chain("directory")).unwrap_or_else(|e| panic!("{tools:?}: {e}"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "x\n");
        let error = create(chain("directory")).unwrap_err();
        assert!(error.starts_with("CONFLICT"), "{tools:?}: {error}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "x\n");
        let error = d
            .driver
            .write
            .invoke(
                W::Remove,
                json!({"path":p,"directory":false,"parents":chain("file")}),
            )
            .unwrap_err();
        assert!(error.starts_with("CONFLICT"), "{tools:?}: {error}");
        assert!(file.exists(), "{tools:?}");
    }
}

/// The recorded mode applied after a content write goes only to the content
/// the restore wrote: a file that replaced it before the mode is applied (a
/// rotated 0600 file, say) keeps its mode, and the path reports `partial`.
#[test]
fn restore_applies_the_recorded_mode_only_to_the_content_it_wrote() {
    for tools in PROFILES {
        for kind in ["created", "saved"] {
            let f = fixture(HistoryConfig::default());
            let d = profiled(&f, tools, "local", &[]);
            let cfg = f.root.join("cfg");
            fs::create_dir(&cfg).unwrap();
            let file = cfg.join("conf");
            fs::write(&file, "captured\n").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
            let snapshot = snapshot_of(&f, &d.driver, &cfg);
            if kind == "created" {
                fs::remove_file(&file).unwrap();
            } else {
                fs::write(&file, "changed\n").unwrap();
                fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            }
            let rotated = f.root.join("rotated");
            fs::write(&rotated, "rotated\n").unwrap();
            fs::set_permissions(&rotated, fs::Permissions::from_mode(0o600)).unwrap();
            let q = quote(file.to_str().unwrap());
            let stat = stat_command(&file);
            let (from, to) = (rotated.clone(), file.clone());
            let (mut wrote, mut swapped) = (false, false);
            *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
                let write = match kind {
                    "created" => {
                        command.contains("set -C") && command.contains(&format!("{q} 2>/dev/null"))
                    }
                    _ => {
                        command.contains("cat > ")
                            && command.contains("mv -f")
                            && command.contains(&q)
                    }
                };
                if write {
                    wrote = true;
                } else if wrote && !swapped && command.contains(&stat) {
                    // The first look at the path after the content landed.
                    swapped = true;
                    fs::rename(&from, &to).unwrap();
                }
            }));
            let results = restore(&f, &d.driver, json!({"snapshot":snapshot["id"]}));
            *d.hook.lock().unwrap() = None;
            assert!(!rotated.exists(), "{tools:?} {kind}: no swap: {results:?}");
            assert_eq!(fs::read_to_string(&file).unwrap(), "rotated\n");
            assert_eq!(
                mode(file.to_str().unwrap()),
                0o600,
                "{tools:?} {kind}: {results:?}"
            );
            assert_eq!(
                results[0]["outcome"], "partial",
                "{tools:?} {kind}: {results:?}"
            );
            // The recorded after state (the restored content) does not take
            // the mode of the file that replaced it.
            let after = f
                .versions(file.to_str().unwrap())
                .into_iter()
                .find(|v| v["id"] == results[0]["after"])
                .unwrap_or_else(|| panic!("{tools:?} {kind}: {results:?}"));
            assert_ne!(after["mode"], "600", "{tools:?} {kind}: {after}");
        }
    }
}

/// A restore that deletes or overwrites a file stores exactly the content it
/// observed there first. When history reads something else (the path was
/// momentarily absent because its directory was moved away, or held another
/// file), the write is refused, even though the observed file is back by the
/// time the device re-tests it in the mutating command.
#[test]
fn restore_refuses_to_delete_or_overwrite_what_history_did_not_store() {
    for tools in PROFILES {
        for case in ["delete, absent", "delete, decoy", "install, absent"] {
            let f = fixture(HistoryConfig::default());
            let d = profiled(&f, tools, "local", &[]);
            let dir = f.root.join("dir");
            fs::create_dir(&dir).unwrap();
            let path = dir.join("file");
            let p = path.to_str().unwrap().to_owned();
            let deleting = case.starts_with("delete");
            let current = if deleting {
                d.driver
                    .write
                    .invoke(W::Create, json!({"path":p,"content":"v1\n"}))
                    .unwrap();
                "v1\n"
            } else {
                fs::write(&path, [0u8, 1, 2]).unwrap();
                d.driver
                    .write
                    .invoke(W::Remove, json!({"path":p,"directory":false}))
                    .unwrap();
                fs::write(&path, "current\n").unwrap();
                "current\n"
            };
            let version = f.versions(&p)[1].clone();
            let state = if deleting { "absent" } else { "present" };
            assert_eq!(version["state"], state, "{tools:?} {case}");
            let real = f.root.join("real");
            let decoy = f.root.join("decoy");
            fs::create_dir(&decoy).unwrap();
            fs::write(decoy.join("file"), "decoy\n").unwrap();
            let with_decoy = case.ends_with("decoy");
            // The restore observes the file (first stat); history's capture
            // (second stat) sees the path absent or another file; the device
            // re-test (third stat) sees the observed file again.
            let stat = stat_command(&path);
            let (d1, r1, k1) = (dir.clone(), real.clone(), decoy.clone());
            let mut seen = 0;
            *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
                if !command.contains(&stat) {
                    return;
                }
                seen += 1;
                if seen == 2 {
                    fs::rename(&d1, &r1).unwrap();
                    if with_decoy {
                        fs::rename(&k1, &d1).unwrap();
                    }
                } else if seen == 3 {
                    if with_decoy {
                        fs::rename(&d1, &k1).unwrap();
                    }
                    fs::rename(&r1, &d1).unwrap();
                }
            }));
            let results = restore(&f, &d.driver, json!({"version":version["id"]}));
            *d.hook.lock().unwrap() = None;
            // Put the directory back if the restore stopped before the re-test.
            if real.exists() {
                if with_decoy {
                    fs::rename(&dir, &decoy).unwrap();
                }
                fs::rename(&real, &dir).unwrap();
            }
            assert_eq!(
                results[0]["outcome"], "failed",
                "{tools:?} {case}: {results:?}"
            );
            assert_eq!(
                results[0]["error"]["code"], "CONFLICT",
                "{tools:?} {case}: {results:?}"
            );
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                current,
                "{tools:?} {case}"
            );
        }
    }
}

/// A mode-only restore changes the mode of the file whose content it
/// verified, and nothing else: a file that replaced it after the check (a
/// rotated 0600 file, say) keeps its mode, and no completed change is
/// recorded for it.
#[test]
fn mode_only_restore_changes_only_the_file_it_verified() {
    for tools in PROFILES {
        let f = fixture(HistoryConfig::default());
        let d = profiled(&f, tools, "local", &[]);
        let path = f.path("token");
        fs::write(&path, "same\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        d.driver
            .write
            .invoke(W::Remove, json!({"path":path,"directory":false}))
            .unwrap();
        let public = f.versions(&path)[1].clone();
        assert_eq!(public["mode"], "644");
        fs::write(&path, "same\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let rotated = f.path("token.new");
        fs::write(&rotated, "rotated secret\n").unwrap();
        fs::set_permissions(&rotated, fs::Permissions::from_mode(0o600)).unwrap();
        let completed = |f: &Fixture| {
            f.versions(&path)
                .iter()
                .filter(|v| v["outcome"] == "completed")
                .count()
        };
        let before = completed(&f);
        // Replaced after the restore verified the content (its first stat).
        let stat = stat_command(Path::new(&path));
        let (from, to) = (rotated.clone(), path.clone());
        let mut seen = 0;
        *d.hook.lock().unwrap() = Some(Box::new(move |command: &str| {
            if command.contains(&stat) {
                seen += 1;
                if seen == 2 {
                    fs::rename(&from, &to).unwrap();
                }
            }
        }));
        let results = restore(&f, &d.driver, json!({"version":public["id"]}));
        *d.hook.lock().unwrap() = None;
        assert_eq!(results[0]["outcome"], "failed", "{tools:?}: {results:?}");
        assert_eq!(
            results[0]["error"]["code"], "CONFLICT",
            "{tools:?}: {results:?}"
        );
        assert_eq!(mode(&path), 0o600, "{tools:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "rotated secret\n");
        assert_eq!(completed(&f), before, "{tools:?}");
    }
}

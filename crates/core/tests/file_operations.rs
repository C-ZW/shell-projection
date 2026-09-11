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

#[test]
fn transfer_keeps_staging_private_and_preserves_directory_modes() {
    use std::os::unix::fs::PermissionsExt;
    for (mode, cut) in [(0o700, false), (0o550, false), (0o700, true)] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("private");
        let nested = source.join("nested");
        let dest = dir.path().join("destination");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(nested.join("secret"), "private content").unwrap();
        fs::set_permissions(nested.join("secret"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&nested, fs::Permissions::from_mode(mode)).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(mode)).unwrap();
        let d = driver();
        let observed = AtomicBool::new(false);
        transfer(
            &d,
            &d,
            &TransferOptions {
                paths: vec![source.to_str().unwrap().into()],
                directory: dest.to_str().unwrap().into(),
                conflict: "error".into(),
                cut,
            },
            true,
            &|| {
                for entry in fs::read_dir(&dest).unwrap() {
                    let path = entry.unwrap().path();
                    if path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(".shell-projection-transfer-")
                    {
                        assert_eq!(
                            fs::metadata(path).unwrap().permissions().mode() & 0o777,
                            0o700,
                            "staging root must stay private and writable until installation"
                        );
                    }
                }
                Ok(())
            },
            &|patch| {
                if patch["phase"] == "copying" {
                    let stage = fs::read_dir(&dest).unwrap().next().unwrap().unwrap().path();
                    assert_eq!(
                        fs::metadata(&stage).unwrap().permissions().mode() & 0o777,
                        0o700
                    );
                    assert_eq!(
                        fs::metadata(stage.join("nested"))
                            .unwrap()
                            .permissions()
                            .mode()
                            & 0o777,
                        0o700
                    );
                    observed.store(true, Ordering::SeqCst);
                }
            },
        )
        .unwrap();
        assert!(observed.load(Ordering::SeqCst));
        for path in [dest.join("private"), dest.join("private/nested")] {
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                mode
            );
            // Let the temporary directory remove read-only fixtures afterwards.
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(
            fs::read_to_string(dest.join("private/nested/secret")).unwrap(),
            "private content"
        );
        assert_eq!(source.exists(), !cut);
        if !cut {
            fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&nested, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
}

#[test]
fn failed_install_cleans_staging_after_read_only_modes_are_restored() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let dest = dir.path().join("destination");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(source.join("nested/file"), "keep source").unwrap();
    for path in [&source, &source.join("nested")] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o550)).unwrap();
    }
    let d = driver();
    let injected = AtomicBool::new(false);
    let result = transfer(
        &d,
        &d,
        &TransferOptions {
            paths: vec![source.to_str().unwrap().into()],
            directory: dest.to_str().unwrap().into(),
            conflict: "error".into(),
            cut: false,
        },
        true,
        &|| {
            for entry in fs::read_dir(&dest).unwrap() {
                let path = entry.unwrap().path();
                if path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".shell-projection-transfer-")
                    && fs::metadata(path.join("nested"))
                        .is_ok_and(|metadata| metadata.permissions().mode() & 0o777 == 0o550)
                    && !injected.swap(true, Ordering::SeqCst)
                {
                    fs::write(dest.join("source"), "concurrent destination").unwrap();
                }
            }
            Ok(())
        },
        &|_| {},
    );
    assert!(injected.load(Ordering::SeqCst));
    assert!(result.unwrap_err().starts_with("CONFLICT:"));
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(dest.join("source")).unwrap(),
        "concurrent destination"
    );
    assert_eq!(
        fs::read_to_string(source.join("nested/file")).unwrap(),
        "keep source"
    );
    fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(source.join("nested"), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn ordinary_mkdir_preserves_the_process_umask() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let control = dir.path().join("control");
    let created = dir.path().join("created");
    fs::create_dir(&control).unwrap();
    driver().write.invoke(W::Mkdir, json!(created)).unwrap();
    assert_eq!(
        fs::metadata(control).unwrap().permissions().mode() & 0o777,
        fs::metadata(created).unwrap().permissions().mode() & 0o777
    );
}

#[test]
fn cut_preserves_edits_during_later_hashes_and_during_the_current_hash() {
    use shell_projection_core::{
        target::{Platform, quote},
        transport::{CommandOutput, ExecOptions, LocalTransport, Transport, silent_events},
    };
    use std::sync::{Arc, atomic::AtomicUsize};

    struct ConcurrentEdit {
        local: LocalTransport,
        committed: Arc<AtomicBool>,
        edited: Arc<AtomicBool>,
        reads: AtomicUsize,
        edit_on_read: usize,
        new_content: &'static str,
        watched_read: String,
        changed_path: std::path::PathBuf,
    }
    impl Transport for ConcurrentEdit {
        fn exec(
            &self,
            command: &str,
            options: ExecOptions,
        ) -> shell_projection_core::Result<CommandOutput> {
            let result = self.local.exec(command, options)?;
            // Model an external editor saving after the requested chunk was read.
            if self.committed.load(Ordering::SeqCst)
                && command.contains(&self.watched_read)
                && self.reads.fetch_add(1, Ordering::SeqCst) + 1 == self.edit_on_read
                && !self.edited.swap(true, Ordering::SeqCst)
            {
                fs::write(&self.changed_path, self.new_content).unwrap();
            }
            Ok(result)
        }
        fn connected(&self) -> bool {
            self.local.connected()
        }
        fn disconnect(&self) {
            self.local.disconnect();
        }
    }

    for (changed_name, edit_on_read, new_content) in [
        ("z", 1, "new content from another process"),
        ("a", 1, "new content from another process"),
        // Equal-length change after the final pre-delete hash read: seconds-only
        // metadata can miss this even though the hash still contains old bytes.
        ("a", 2, "modified a"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(source.join("a"), "original a").unwrap();
        fs::write(source.join("z"), "original z").unwrap();
        let committed = Arc::new(AtomicBool::new(false));
        let edited = Arc::new(AtomicBool::new(false));
        let d = Driver::new(
            Arc::new(ConcurrentEdit {
                local: LocalTransport::new(silent_events()),
                committed: committed.clone(),
                edited: edited.clone(),
                reads: AtomicUsize::new(0),
                edit_on_read,
                new_content,
                watched_read: format!("dd if={} ", quote(source.join("a").to_str().unwrap())),
                changed_path: source.join(changed_name),
            }),
            Platform::Mac,
            "local",
        )
        .unwrap();
        d.read.invoke(R::Info, Value::Null).unwrap();
        // Enumeration visits z before a. Updating z while a is hashed exercises
        // the gap between whole-tree validation and deletion of an earlier file.
        // Updating a instead exercises the signature check after its own hash.
        let result = transfer(
            &d,
            &d,
            &TransferOptions {
                paths: vec![source.to_str().unwrap().into()],
                directory: destination.to_str().unwrap().into(),
                conflict: "error".into(),
                cut: true,
            },
            true,
            &|| Ok(()),
            &|patch| {
                if patch["phase"] == "committed" {
                    committed.store(true, Ordering::SeqCst);
                }
            },
        );
        assert!(edited.load(Ordering::SeqCst));
        assert!(result.unwrap_err().starts_with("CONFLICT:"));
        assert_eq!(
            fs::read_to_string(source.join(changed_name)).unwrap(),
            new_content
        );
        assert_eq!(
            fs::read_to_string(destination.join("source/a")).unwrap(),
            "original a"
        );
        assert_eq!(
            fs::read_to_string(destination.join("source/z")).unwrap(),
            "original z"
        );
    }
}

#[test]
fn stat_signature_retains_subsecond_times_without_changing_modified_or_links() {
    use std::time::{Duration, UNIX_EPOCH};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    fs::write(&path, "original").unwrap();
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    let second = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let d = driver();
    let mut signatures = Vec::new();
    for nanos in [125_000_000, 875_000_000] {
        file.set_modified(second + Duration::from_nanos(nanos))
            .unwrap();
        let value = d.read.invoke(R::Stat, json!(path)).unwrap().json().unwrap();
        assert_eq!(value["modified"], "1700000000");
        signatures.push(value["signature"].as_str().unwrap().to_owned());
    }
    assert_ne!(signatures[0], signatures[1]);
    // The opaque token must include the precision-bearing part, independently
    // of whether this test's two stat calls happened across a clock second.
    assert!(signatures[0].contains("1700000000.125000000"));
    assert!(signatures[1].contains("1700000000.875000000"));
    let link = dir.path().join("link");
    let target = "a target\nwith a newline";
    std::os::unix::fs::symlink(target, &link).unwrap();
    let value = d.read.invoke(R::Stat, json!(link)).unwrap().json().unwrap();
    assert_eq!(value["type"], "link");
    assert_eq!(value["link"], target);
}

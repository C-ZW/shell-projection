use serde_json::{Value, json};
use shell_projection_core::{
    operations::*,
    store::ConnectionStore,
    target::{absolute_path, parse_linux_processes, parse_macos_processes},
    transport::{DigestTool, posix_cksum},
};
use std::{collections::HashMap, sync::Arc};
struct Reader;
impl ReadTarget for Reader {
    fn read(&self, _: ReadOperation, input: Value) -> shell_projection_core::Result<ReadOutput> {
        Ok(ReadOutput::Json(json!({"read":input})))
    }
}
struct Writer;
impl WriteTarget for Writer {
    fn write(&self, _: WriteOperation, input: Value) -> shell_projection_core::Result<Value> {
        Ok(json!({"write":input}))
    }
}
#[test]
fn sources_route_independently_and_allow_per_operation_handlers() {
    let mut implementation = Implementation::posix("reader", "writer");
    implementation.read.insert(
        ReadOperation::Processes,
        ReadBinding {
            target: "metrics".into(),
            execute: Arc::new(|target, _| {
                target.read(ReadOperation::Processes, json!("metrics-input"))
            }),
        },
    );
    let read = ReadSource::new(
        implementation.read,
        HashMap::from([
            ("reader".into(), Arc::new(Reader) as Arc<dyn ReadTarget>),
            ("metrics".into(), Arc::new(Reader) as Arc<dyn ReadTarget>),
        ]),
    )
    .unwrap();
    let write = WriteSource::new(
        implementation.write,
        HashMap::from([("writer".into(), Arc::new(Writer) as Arc<dyn WriteTarget>)]),
    )
    .unwrap();
    assert_eq!(
        read.invoke(ReadOperation::Read, json!("/file"))
            .unwrap()
            .json()
            .unwrap(),
        json!({"read":"/file"})
    );
    assert_eq!(
        write
            .invoke(WriteOperation::Save, json!("content"))
            .unwrap(),
        json!({"write":"content"})
    );
    assert_eq!(
        read.invoke(ReadOperation::Processes, Value::Null)
            .unwrap()
            .json()
            .unwrap(),
        json!({"read":"metrics-input"})
    );
    assert!(
        read.describe()
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["target"] == "metrics")
    );
}
#[test]
fn classification_unknown_bindings_and_paths_are_validated() {
    assert!(serde_json::from_value::<ReadOperation>(json!("files.write")).is_err());
    assert!(serde_json::from_value::<WriteOperation>(json!("files.read")).is_err());
    assert!(
        ReadSource::new(
            Implementation::posix("absent", "absent").read,
            HashMap::new()
        )
        .is_err()
    );
    let empty = ReadSource::new(HashMap::new(), HashMap::new()).unwrap();
    assert!(empty.invoke(ReadOperation::Read, Value::Null).is_err());
    assert_eq!(absolute_path("/a/../b//./").unwrap(), "/b");
    assert!(absolute_path("relative").is_err());
    assert!(absolute_path("/bad\0path").is_err());
}
#[test]
fn host_pins_follow_the_profile_identity_not_the_spelling_of_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(dir.path());
    let profile = |host: &str| json!({"type":"ssh","host":host,"username":"root"});
    // `ROUTER` and `router` are one saved profile ...
    assert_eq!(
        shell_projection_core::store::profile_id(&profile("ROUTER")).unwrap(),
        shell_projection_core::store::profile_id(&profile(" router ")).unwrap()
    );
    // ... so they are also one pin: a changed key is refused, not asked about as a first connection.
    store.trust_host("[router]:22", "SHA256:first").unwrap();
    assert!(store.known_host("[ROUTER]:22", "SHA256:first").unwrap());
    assert!(store.known_host("[ROUTER]:22", "SHA256:changed").is_err());
    assert!(store.trust_host("[Router]:22", "SHA256:changed").is_err());
    store.trust_host("[Router]:22", "SHA256:first").unwrap();
    let saved = std::fs::read_to_string(dir.path().join("connections.json")).unwrap();
    assert!(
        !saved.contains("Router") && !saved.contains("ROUTER"),
        "{saved}"
    );
    // A different port is a different pin.
    assert!(!store.known_host("[ROUTER]:2222", "SHA256:first").unwrap());
}
#[test]
fn previously_saved_mixed_case_host_pins_still_match() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("connections.json");
    let legacy = json!({"profiles":[],"hosts":{"[Router.Example]:22":"SHA256:first","[Router.Example]:2222":"SHA256:second"}});
    std::fs::write(&file, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let store = ConnectionStore::new(dir.path());
    assert!(
        store
            .known_host("[router.example]:22", "SHA256:first")
            .unwrap()
    );
    assert!(
        store
            .known_host("[ROUTER.EXAMPLE]:2222", "SHA256:second")
            .unwrap()
    );
    assert!(
        !store
            .known_host("[router.example]:2200", "SHA256:first")
            .unwrap()
    );

    store
        .trust_host("[router.example]:22", "SHA256:first")
        .unwrap();
    let pins = store.read().unwrap().hosts;
    assert_eq!(pins["[router.example]:22"], "SHA256:first");
    assert!(!pins.contains_key("[Router.Example]:22"));
    assert_eq!(pins["[Router.Example]:2222"], "SHA256:second");
}
#[test]
fn conflicting_old_pin_spellings_are_not_accepted_or_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("connections.json");
    let legacy = json!({"profiles":[],"hosts":{"[Router.Example]:22":"SHA256:first","[router.example]:22":"SHA256:second"}});
    let original = serde_json::to_vec(&legacy).unwrap();
    std::fs::write(&file, &original).unwrap();
    let store = ConnectionStore::new(dir.path());
    for candidate in ["SHA256:first", "SHA256:second"] {
        assert!(store.known_host("[router.example]:22", candidate).is_err());
        assert!(store.trust_host("[router.example]:22", candidate).is_err());
    }
    assert_eq!(std::fs::read(&file).unwrap(), original);
}
#[test]
fn credentials_never_persist_and_changed_host_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(dir.path());
    store.save_profile(&json!({"type":"ssh","host":"test","label":"user@test","password":"secret","passphrase":"secret-key","privateKey":"private"})).unwrap();
    let bytes = std::fs::read_to_string(dir.path().join("connections.json")).unwrap();
    assert!(!bytes.contains("secret"));
    assert!(!bytes.contains("private"));
    assert!(!store.known_host("test", "SHA256:first").unwrap());
    store.trust_host("test", "SHA256:first").unwrap();
    assert!(store.known_host("test", "SHA256:first").unwrap());
    assert!(store.known_host("test", "SHA256:changed").is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(dir.path().join("connections.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
#[test]
fn parsers_preserve_process_names_and_driver_identity() {
    let mac = parse_macos_processes(
        " 100 1 S 2048 Thu Sep 10 14:00:00 2026 /Applications/My App.app/run\nbad",
    );
    assert_eq!(mac.len(), 1);
    assert_eq!(mac[0]["residentBytes"], 2097152);
    assert_eq!(mac[0]["name"], "/Applications/My App.app/run");
    let mut fields = vec!["0"; 24];
    fields[0] = "S";
    fields[1] = "1";
    fields[19] = "1234";
    fields[20] = "9876";
    let linux = parse_linux_processes(&format!("42 (a tricky ) name) {}\0", fields.join(" ")));
    assert_eq!(linux[0]["name"], "a tricky ) name");
    assert_eq!(linux[0]["startTime"], "1234");
    assert_eq!(linux[0]["virtualBytes"], 9876);
}
#[test]
fn serial_checksums_match_posix_cksum_and_sha256sum() {
    // Reference values from POSIX cksum / sha256sum.
    assert_eq!(posix_cksum(b""), 4294967295);
    assert_eq!(posix_cksum(b"abc"), 1219131554);
    assert_eq!(posix_cksum(b"123456789"), 930766865);
    assert_eq!(
        DigestTool::Sha256.digest(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(DigestTool::Cksum.digest(b"abc"), "1219131554");
}

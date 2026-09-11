use serde_json::{Value, json};
use shell_projection_core::{
    operations::*,
    store::ConnectionStore,
    target::{absolute_path, parse_linux_processes, parse_macos_processes},
    transport::decode_frame,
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
fn serial_frame_handles_echo_crlf_fragmentation_and_invalid_status() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let id = "fixture";
    let encoded = STANDARD.encode(b"a\0b\n\0fixture:7");
    let frame = format!(
        "echo \\036fixture:START\\037\r\n\x1efixture:START\x1f{}\r\n\x1efixture:END\x1f",
        encoded
    );
    for length in 0..frame.len() {
        assert!(
            decode_frame(&frame.as_bytes()[..length], id)
                .unwrap()
                .is_none()
        );
    }
    let result = decode_frame(frame.as_bytes(), id).unwrap().unwrap();
    assert_eq!(result.stdout, b"a\0b\n");
    assert_eq!(result.code, 7);
    assert!(decode_frame(b"\x1efixture:START\x1f***\x1efixture:END\x1f", id).is_err());
}

use serde_json::json;
use shell_projection_core::{
    Result,
    custom_apps::*,
    transport::{LocalTransport, silent_events},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
fn definition() -> AppDefinition {
    parse_definition(serde_json::to_string(&json!({
        "version":1,"name":"Test app","icon":"terminal","targets":{"reader":"Reader","writer":"Writer"},
        "inputs":[{"id":"text","label":"文字","kind":"text","default":"","required":true}],
        "implementation":{"read":{"read":{"target":"reader","program":"printf","args":["%s","{{text}}"],"parser":"text"}},"write":{"write":{"target":"writer","program":"printf","args":["%s","{{text}}"],"parser":"text"}}},
        "views":[{"label":"Output","kind":"output","source":"read"}],"actions":[{"id":"save","label":"Save","operation":"write","refresh":["read"]}]
    })).unwrap().as_bytes()).unwrap()
}
struct RecordingTarget {
    name: &'static str,
    calls: Arc<Mutex<Vec<String>>>,
}
impl CommandTarget for RecordingTarget {
    fn execute(&self, _: &Binding, parameters: &BTreeMap<String, String>) -> Result<Execution> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("{}:{}", self.name, parameters["text"]));
        Ok(Execution {
            stdout: self.name.into(),
            stderr: String::new(),
            code: 0,
            data: json!(self.name),
            parse_error: None,
            finished_at: 0,
        })
    }
}
#[test]
fn reads_and_writes_route_independently_and_reject_wrong_source() {
    let def = definition();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let targets: Targets = BTreeMap::from([
        (
            "reader".into(),
            Arc::new(RecordingTarget {
                name: "A",
                calls: calls.clone(),
            }) as Arc<dyn CommandTarget>,
        ),
        (
            "writer".into(),
            Arc::new(RecordingTarget {
                name: "B",
                calls: calls.clone(),
            }) as Arc<dyn CommandTarget>,
        ),
    ]);
    let parameters = def
        .parameters(&BTreeMap::from([("text".into(), "hello".into())]))
        .unwrap();
    let read = AppReadSource {
        bindings: &def.implementation.read,
        targets: &targets,
    };
    let write = AppWriteSource {
        bindings: &def.implementation.write,
        targets: &targets,
    };
    assert_eq!(read.invoke("read", &parameters).unwrap().stdout, "A");
    assert_eq!(write.invoke("write", &parameters).unwrap().stdout, "B");
    assert!(read.invoke("write", &parameters).is_err());
    assert!(write.invoke("read", &parameters).is_err());
    assert_eq!(*calls.lock().unwrap(), ["A:hello", "B:hello"]);
}
#[test]
fn native_arguments_preserve_shell_metacharacters_without_execution() {
    let mut def = definition();
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("must-not-exist");
    let text = format!(
        "' ; touch {}; $(touch {}) `touch {}`\n--你好",
        marker.display(),
        marker.display(),
        marker.display()
    );
    let parameters = def
        .parameters(&BTreeMap::from([("text".into(), text.clone())]))
        .unwrap();
    let target = ShellCommandTarget(Arc::new(LocalTransport::new(silent_events())));
    assert_eq!(
        target
            .execute(&def.implementation.read["read"], &parameters)
            .unwrap()
            .stdout,
        text
    );
    let binding = def.implementation.read.get_mut("read").unwrap();
    binding.program = "sh".into();
    binding.args = vec![
        "-c".into(),
        "printf '%s' \"$1\"".into(),
        "app".into(),
        "{{text}}".into(),
    ];
    def.validate().unwrap();
    assert_eq!(
        target
            .execute(&def.implementation.read["read"], &parameters)
            .unwrap()
            .stdout,
        text
    );
    assert!(!marker.exists());
    def.implementation.read.get_mut("read").unwrap().args[1] = "echo {{text}}".into();
    assert!(def.validate().is_err());
}
#[test]
fn status_and_invalid_json_do_not_report_success_or_discard_stdout() {
    let mut binding = definition().implementation.read.remove("read").unwrap();
    binding.program = "sh".into();
    binding.args = vec![
        "-c".into(),
        "printf 'not json'; printf 'failure' >&2; exit 7".into(),
    ];
    binding.parser = Parser::Json;
    let target = ShellCommandTarget(Arc::new(LocalTransport::new(silent_events())));
    let result = target.execute(&binding, &BTreeMap::new()).unwrap();
    assert_eq!(result.code, 7);
    assert_eq!(result.stdout, "not json");
    assert_eq!(result.stderr, "failure");
    assert!(result.parse_error.is_some());
}
#[test]
fn definition_references_and_parameters_are_validated_before_execution() {
    let def = definition();
    assert!(def.parameters(&BTreeMap::new()).is_err());
    let mut invalid = def.clone();
    invalid.views[0].source = "write".into();
    assert!(invalid.validate().is_err());
    let mut invalid = def.clone();
    invalid.implementation.read.get_mut("read").unwrap().target = "missing".into();
    assert!(invalid.validate().is_err());
    let mut invalid = def.clone();
    invalid.implementation.read.get_mut("read").unwrap().args = vec!["{{missing}}".into()];
    assert!(invalid.validate().is_err());
    let mut number = def;
    number.inputs[0].kind = InputKind::Number;
    number.inputs[0].min = Some(1);
    number.inputs[0].max = Some(100);
    for value in ["0", "101", "1; touch /tmp/no", "1.5"] {
        assert!(
            number
                .parameters(&BTreeMap::from([("text".into(), value.into())]))
                .is_err()
        );
    }
    assert!(
        number
            .parameters(&BTreeMap::from([("text".into(), "5".into())]))
            .is_ok()
    );
}
#[test]
fn persistence_round_trip_conflicts_and_corruption_are_handled() {
    let root = tempfile::tempdir().unwrap();
    let store = CustomAppStore::new(root.path());
    let saved = store.save(None, None, definition()).unwrap();
    let reopened = CustomAppStore::new(root.path());
    assert_eq!(reopened.read().unwrap()[0].id, saved.id);
    let bytes = serde_json::to_vec(&saved.definition).unwrap();
    let imported = parse_definition(&bytes).unwrap();
    let next = reopened.save(Some(&saved.id), Some(1), imported).unwrap();
    assert_eq!(next.revision, 2);
    assert!(store.save(Some(&saved.id), Some(1), definition()).is_err());
    assert!(store.remove(&saved.id, 1).is_err());
    store.remove(&saved.id, 2).unwrap();
    assert!(store.read().unwrap().is_empty());
    std::fs::write(root.path().join("custom-apps.json"), "invalid").unwrap();
    assert!(store.save(None, None, definition()).is_err());
    assert_eq!(
        std::fs::read_to_string(root.path().join("custom-apps.json")).unwrap(),
        "invalid"
    );
}
#[test]
fn native_write_then_read_uses_real_file_and_preserves_payload() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a ' 文件.txt");
    let target = Arc::new(ShellCommandTarget(Arc::new(LocalTransport::new(
        silent_events(),
    )))) as Arc<dyn CommandTarget>;
    let targets = Targets::from([("reader".into(), target.clone()), ("writer".into(), target)]);
    let write = BTreeMap::from([(
        "save".into(),
        Binding {
            target: "writer".into(),
            program: "sh".into(),
            args: vec![
                "-c".into(),
                "printf '%s' \"$2\" > \"$1\"".into(),
                "app".into(),
                "{{path}}".into(),
                "{{text}}".into(),
            ],
            parser: Parser::Text,
            timeout_seconds: 5,
        },
    )]);
    let read = BTreeMap::from([(
        "read".into(),
        Binding {
            target: "reader".into(),
            program: "cat".into(),
            args: vec!["{{path}}".into()],
            parser: Parser::Text,
            timeout_seconds: 5,
        },
    )]);
    let parameters = BTreeMap::from([
        ("path".into(), path.to_string_lossy().into_owned()),
        ("text".into(), "$(echo nope)\nhello ' world".into()),
    ]);
    assert_eq!(
        AppWriteSource {
            bindings: &write,
            targets: &targets
        }
        .invoke("save", &parameters)
        .unwrap()
        .code,
        0
    );
    assert_eq!(
        AppReadSource {
            bindings: &read,
            targets: &targets
        }
        .invoke("read", &parameters)
        .unwrap()
        .stdout,
        parameters["text"]
    );
}

#[test]
fn shell_scripts_may_not_embed_placeholders_however_the_shell_is_reached() {
    let with = |program: &str, args: &[&str]| {
        let mut def = definition();
        let binding = def.implementation.read.get_mut("read").unwrap();
        binding.program = program.into();
        binding.args = args.iter().map(|a| a.to_string()).collect();
        def.validate()
    };
    // Refused: the script embeds a placeholder.
    for (program, args) in [
        ("sh", &["-c", "echo {{text}}"][..]),
        ("bash", &["-ec", "echo {{text}}"]),
        ("/bin/dash", &["-x", "-c", "echo {{text}}"]),
        ("ash", &["-c", "echo {{text}}"]),
        ("busybox", &["sh", "-c", "echo {{text}}"]),
        ("busybox", &["ash", "-c", "echo {{text}}"]),
        ("sh", &["-c", "--", "echo {{text}}"]),
        ("sh", &["-c", "-e", "echo {{text}}"]),
        ("sh", &["-c", "-o", "pipefail", "echo {{text}}"]),
        ("env", &["sh", "-c", "echo {{text}}"]),
        ("env", &["-i", "A=1", "bash", "-c", "echo {{text}}"]),
        ("nice", &["-n", "5", "env", "sh", "-c", "echo {{text}}"]),
        ("sh", &["-c", "{{text}}"]),
        ("timeout", &["-s", "KILL", "5", "sh", "-c", "echo {{text}}"]),
        ("nohup", &["sh", "-c", "echo {{text}}"]),
        ("sudo", &["-u", "root", "sh", "-c", "echo {{text}}"]),
    ] {
        assert!(with(program, args).is_err(), "{program} {args:?}");
    }
    // Allowed: the script is fixed, values arrive as positional parameters.
    for (program, args) in [
        ("sh", &["-c", "echo \"$1\"", "app", "{{text}}"][..]),
        ("busybox", &["sh", "-c", "echo \"$1\"", "app", "{{text}}"]),
        ("env", &["sh", "-c", "echo \"$1\"", "app", "{{text}}"]),
        ("sh", &["./script.sh", "{{text}}"]),
        ("printf", &["%s", "{{text}}"]),
        ("printf", &["%s %s %s", "sh", "-c", "{{text}}"]),
        ("grep", &["sh", "-c", "{{text}}"]),
        ("timeout", &["5", "printf", "sh", "-c", "{{text}}"]),
    ] {
        assert!(with(program, args).is_ok(), "{program} {args:?}");
    }
}

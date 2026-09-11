use serde_json::{Value, json};
use shell_projection_core::{
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, Platform, quote},
    transport::*,
};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[test]
#[ignore = "requires isolated Docker OpenSSH fixture: npm run test:ssh"]
fn real_openssh_linux_driver_and_terminal() {
    let port = std::env::var("PROJECTION_SSH_TEST_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let config = || SshConfig {
        host: "127.0.0.1".into(),
        port,
        username: "fixture".into(),
        auth: "password".into(),
        password: "test-only".to_string().into(),
        key_path: String::new(),
        passphrase: String::new().into(),
    };
    let (send, receive) = mpsc::channel();
    let mut fingerprint = String::new();
    let ssh = Arc::new(
        SshTransport::connect(
            config(),
            |value| {
                assert!(value.starts_with("SHA256:"));
                fingerprint = value.into();
                Ok(true)
            },
            Arc::new(move |event| {
                let _ = send.send(event);
            }),
        )
        .unwrap(),
    );
    assert!(SshTransport::connect(config(), |_| Ok(false), silent_events()).is_err());
    let mut wrong = config();
    wrong.password = "incorrect".to_string().into();
    assert!(
        SshTransport::connect(wrong, |value| Ok(value == fingerprint), silent_events()).is_err()
    );
    let reconnect =
        SshTransport::connect(config(), |value| Ok(value == fingerprint), silent_events()).unwrap();
    reconnect.disconnect();
    println!("PASS: password authentication, host fingerprint acceptance/rejection, reconnect");
    let d = Driver::new(ssh.clone(), Platform::Linux, "ssh").unwrap();
    let read = |op, input| d.read.invoke(op, input).unwrap().json().unwrap();
    let info = read(R::Info, Value::Null);
    assert_eq!(info["os"], "Linux");
    assert_eq!(info["user"], "fixture");
    assert_eq!(info["writable"], true);
    let root = "/home/fixture/Desktop/test's 中文";
    d.write.invoke(W::Mkdir, json!(root)).unwrap();
    let file = format!("{root}/line\nbreak $(touch INJECTED).txt");
    let run = |command: String| {
        d.write
            .invoke(W::Run, json!({"cwd":root,"command":command}))
            .unwrap()
    };
    assert_eq!(
        run(format!("printf original > {}", quote(&file)))["code"],
        0
    );
    let entries = read(R::List, json!(root));
    assert_eq!(entries["entries"].as_array().unwrap().len(), 1);
    assert_eq!(
        entries["entries"][0]["name"],
        "line\nbreak $(touch INJECTED).txt"
    );
    let old = read(R::Read, json!(file));
    d.write
        .invoke(
            W::Save,
            json!({"path":file,"version":old["version"],"content":"中文\r\n"}),
        )
        .unwrap();
    assert_eq!(
        d.read
            .invoke(R::Download, json!(file))
            .unwrap()
            .bytes()
            .unwrap(),
        "中文\r\n".as_bytes()
    );
    assert!(
        d.write
            .invoke(
                W::Save,
                json!({"path":file,"version":old["version"],"content":"stale"})
            )
            .is_err()
    );
    let renamed = format!("{root}/renamed");
    d.write
        .invoke(W::Rename, json!({"from":file,"to":renamed}))
        .unwrap();
    assert!(
        d.write
            .invoke(W::Remove, json!({"path":root,"directory":true}))
            .is_err()
    );
    d.write.invoke(W::Remove, json!({"path":renamed})).unwrap();
    assert!(
        read(R::List, json!(root))["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let output = run("printf '%s' \"$PWD\"; printf failure >&2; exit 7".into());
    assert_eq!(output["stdout"], root);
    assert_eq!(output["stderr"], "failure");
    assert_eq!(output["code"], 7);
    println!(
        "PASS: Linux probe, hostile filenames, read/save/download, conflict, rename/remove, cwd and exit status"
    );
    let bytes = vec![0, 255, 10, 13, 128];
    let binary = ssh
        .exec(
            "cat",
            ExecOptions {
                input: bytes.clone(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(binary.stdout, bytes);
    let processes = read(R::Processes, Value::Null);
    assert!(!processes["rows"].as_array().unwrap().is_empty());
    ssh.terminal_open().unwrap();
    ssh.terminal_resize(120, 40).unwrap();
    ssh.terminal_write("printf '\\120\\124\\131\\137\\117\\113\\n'\n")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    while !text.contains("PTY_OK") && Instant::now() < deadline {
        if let Ok(TransportEvent::Terminal(chunk)) =
            receive.recv_timeout(Duration::from_millis(100))
        {
            text.push_str(&chunk);
        }
    }
    assert!(text.contains("PTY_OK"), "PTY output: {text}");
    assert!(
        ssh.exec(
            "sleep 2",
            ExecOptions {
                timeout: Duration::from_millis(100),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        ssh.exec(
            "printf 123456789",
            ExecOptions {
                max_bytes: 4,
                ..Default::default()
            }
        )
        .is_err()
    );
    d.write
        .invoke(W::Remove, json!({"path":root,"directory":true}))
        .unwrap();
    d.disconnect();
    assert!(ssh.exec("true", ExecOptions::default()).is_err());
    println!(
        "PASS: binary transport, /proc processes, PTY shell/resize, timeout/output limits, disconnect"
    );
}

use shell_projection_core::transport::*;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
struct Fixture(std::process::Child);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[test]
fn rust_ssh_client_verifies_host_and_preserves_binary_streams() {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/ssh-fixture.cjs");
    let mut fixture = Fixture(
        Command::new("node")
            .arg(script)
            .stdout(Stdio::piped())
            .stdin(Stdio::piped())
            .spawn()
            .expect("npm ci installs the test-only SSH fixture"),
    );
    let mut line = String::new();
    BufReader::new(fixture.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port: u16 = line.trim().parse().unwrap();
    let config = || SshConfig {
        host: "127.0.0.1".into(),
        port,
        username: "fixture".into(),
        auth: "password".into(),
        password: "test-only".to_string().into(),
        key_path: String::new(),
        passphrase: String::new().into(),
    };
    let ssh = SshTransport::connect(
        config(),
        |fingerprint| {
            assert!(fingerprint.starts_with("SHA256:"));
            Ok(true)
        },
        silent_events(),
    )
    .unwrap();
    let result = ssh
        .exec(
            "cat; printf 'error' >&2; exit 9",
            ExecOptions {
                input: vec![0, 10, 255, 13],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(result.stdout, vec![0, 10, 255, 13]);
    assert_eq!(result.stderr, b"error");
    assert_eq!(result.code, 9);
    assert!(SshTransport::connect(config(), |_| Ok(false), silent_events()).is_err());
    ssh.disconnect();

    // A real abrupt socket loss must invalidate every access path, while a
    // normal shell exit and nonzero command status leave SSH reusable.
    let mut connections = Vec::new();
    let mut receivers = Vec::new();
    for _ in 0..3 {
        let (send, receive) = mpsc::channel();
        let transport = Arc::new(
            SshTransport::connect(
                config(),
                |_| Ok(true),
                Arc::new(move |event| {
                    let _ = send.send(event);
                }),
            )
            .unwrap(),
        );
        connections.push(transport);
        receivers.push(receive);
    }
    connections[2].terminal_open().unwrap();
    connections[2].terminal_write("exit\n").unwrap();
    loop {
        if let TransportEvent::Terminal(text) =
            receivers[2].recv_timeout(Duration::from_secs(5)).unwrap()
            && text.contains("Shell 已結束")
        {
            break;
        }
    }
    assert!(connections[2].connected());
    assert_eq!(
        connections[2]
            .exec("exit 7", ExecOptions::default())
            .unwrap()
            .code,
        7
    );
    connections[2].terminal_open().unwrap();
    connections[2].terminal_write("printf READY\n").unwrap();
    loop {
        if let TransportEvent::Terminal(text) =
            receivers[2].recv_timeout(Duration::from_secs(5)).unwrap()
            && text.contains("READY")
        {
            break;
        }
    }
    let executing = connections[1].clone();
    let pending = thread::spawn(move || {
        executing.exec(
            "sleep 2",
            ExecOptions {
                timeout: Duration::from_secs(4),
                ..Default::default()
            },
        )
    });
    thread::sleep(Duration::from_millis(150));
    fixture
        .0
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"disconnect\n")
        .unwrap();
    thread::sleep(Duration::from_millis(100));
    assert!(connections[0].exec("true", ExecOptions::default()).is_err());
    assert!(pending.join().unwrap().is_err());
    for (connection, receiver) in connections.iter().zip(&receivers) {
        loop {
            if matches!(
                receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
                TransportEvent::Disconnected
            ) {
                break;
            }
        }
        assert!(!connection.connected());
        connection.disconnect();
        assert!(
            !receiver
                .try_iter()
                .any(|event| matches!(event, TransportEvent::Disconnected)),
            "one disconnect event per session"
        );
    }
    let reconnected = SshTransport::connect(config(), |_| Ok(true), silent_events()).unwrap();
    assert_eq!(
        reconnected
            .exec("printf reconnected", ExecOptions::default())
            .unwrap()
            .stdout,
        b"reconnected"
    );
    reconnected.disconnect();
}

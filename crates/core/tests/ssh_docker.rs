use serde_json::{Value, json};
use shell_projection_core::{
    file_jobs::{TransferOptions, transfer},
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, Platform, quote},
    transport::*,
};
use std::sync::{Arc, Barrier, mpsc};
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
    // Nonblocking channel_open uses session-wide state in libssh2. Parallel
    // reads and opening a PTY must not share a partially opened channel.
    for round in 0..20 {
        let barrier = Arc::new(Barrier::new(6));
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for index in 0..4 {
                let ssh = ssh.clone();
                let barrier = barrier.clone();
                workers.push(scope.spawn(move || {
                    barrier.wait();
                    let expected = format!("parallel-{round}-{index}");
                    let output = ssh
                        .exec(&format!("printf {expected}"), ExecOptions::default())
                        .unwrap();
                    assert_eq!(output.stdout, expected.as_bytes());
                }));
            }
            let terminal = ssh.clone();
            let ready = barrier.clone();
            let opening = scope.spawn(move || {
                ready.wait();
                terminal.terminal_open().unwrap();
            });
            barrier.wait();
            for worker in workers {
                worker.join().unwrap();
            }
            opening.join().unwrap();
        });
        assert!(ssh.connected());
    }
    // The gate protects only channel negotiation, not a whole command: the
    // interactive terminal must still deliver output during a slow exec.
    let transport = ssh.clone();
    let slow = std::thread::spawn(move || {
        transport
            .exec("sleep 2; printf EXEC_DONE", ExecOptions::default())
            .unwrap()
    });
    std::thread::sleep(Duration::from_millis(100));
    ssh.terminal_write("printf 'PTY_%s\\n' LIVE\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut terminal_text = String::new();
    while Instant::now() < deadline && !terminal_text.contains("PTY_LIVE") {
        if let Ok(TransportEvent::Terminal(text)) = receive.recv_timeout(Duration::from_millis(50))
        {
            terminal_text.push_str(&text);
        }
    }
    assert!(
        terminal_text.contains("PTY_LIVE"),
        "PTY stalled during exec: {terminal_text}"
    );
    assert!(
        !slow.is_finished(),
        "Slow command finished before PTY responsiveness check"
    );
    assert_eq!(slow.join().unwrap().stdout, b"EXEC_DONE");
    println!(
        "PASS: parallel exec and PTY negotiation preserve output and interactive responsiveness"
    );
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
    let metadata = read(R::Stat, json!(file));
    assert!(
        metadata["modified"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .is_ok()
    );
    let signature_fields: Vec<_> = metadata["signature"].as_str().unwrap().split('|').collect();
    assert_eq!(signature_fields.len(), 3);
    assert!(signature_fields[1].contains('.'));
    assert!(signature_fields[2].contains('.'));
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
    assert_eq!(run("mkdir private destination; mkdir private/nested; printf secret > private/nested/file; chmod 644 private/nested/file; chmod 550 private private/nested".into())["code"], 0);
    let rwx_mode = |path: &str| {
        u32::from_str_radix(read(R::Stat, json!(path))["mode"].as_str().unwrap(), 8).unwrap()
            & 0o777
    };
    transfer(
        &d,
        &d,
        &TransferOptions {
            paths: vec![format!("{root}/private")],
            directory: format!("{root}/destination"),
            conflict: "error".into(),
            cut: false,
        },
        true,
        &|| Ok(()),
        &|patch| {
            if patch["phase"] == "copying" {
                let listing = read(R::List, json!(format!("{root}/destination")));
                let stage = listing["entries"][0]["path"].as_str().unwrap();
                assert_eq!(rwx_mode(stage), 0o700);
                assert_eq!(rwx_mode(&format!("{stage}/nested")), 0o700);
            }
        },
    )
    .unwrap();
    assert_eq!(rwx_mode(&format!("{root}/destination/private")), 0o550);
    assert_eq!(
        rwx_mode(&format!("{root}/destination/private/nested")),
        0o550
    );
    assert_eq!(
        read(
            R::Read,
            json!(format!("{root}/destination/private/nested/file"))
        )["content"],
        "secret"
    );
    assert_eq!(run("chmod 700 private private/nested destination/private destination/private/nested; rm private/nested/file destination/private/nested/file; rmdir private/nested private destination/private/nested destination/private destination".into())["code"], 0);
    println!(
        "PASS: SSH transfer staging stays private and read-only directory modes are preserved"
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

#[test]
#[ignore = "requires isolated Docker OpenSSH fixture: npm run test:ssh"]
fn pending_upload_packet_does_not_block_a_concurrent_channel_open() {
    use std::{
        io::{Read, Write},
        net::{Shutdown, TcpListener, TcpStream},
        os::fd::AsRawFd,
    };
    let target_port: u16 = std::env::var("PROJECTION_SSH_TEST_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let (paused_send, paused_receive) = mpsc::channel();
    let proxy = std::thread::spawn(move || {
        let (mut client, _) = listener.accept().unwrap();
        let mut server = TcpStream::connect(("127.0.0.1", target_port)).unwrap();
        for stream in [&client, &server] {
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(15)))
                .unwrap();
        }
        // A small receive window and paused forwarding force an unfinished
        // outbound libssh2 packet, rather than merely an SSH channel window wait.
        let size: libc::c_int = 32 * 1024;
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    client.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_RCVBUF,
                    (&size as *const libc::c_int).cast(),
                    std::mem::size_of_val(&size) as libc::socklen_t,
                )
            },
            0
        );
        let mut server_read = server.try_clone().unwrap();
        let mut client_write = client.try_clone().unwrap();
        let downstream = std::thread::spawn(move || {
            let _ = std::io::copy(&mut server_read, &mut client_write);
        });
        let mut buf = [0u8; 32 * 1024];
        let mut forwarded = 0;
        let mut paused = false;
        while let Ok(n) = client.read(&mut buf) {
            if n == 0 || server.write_all(&buf[..n]).is_err() {
                break;
            }
            forwarded += n;
            if forwarded >= 512 * 1024 && !paused {
                paused = true;
                let _ = paused_send.send(());
                std::thread::sleep(Duration::from_millis(600));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = server.shutdown(Shutdown::Both);
        let _ = client.shutdown(Shutdown::Both);
        downstream.join().unwrap();
    });
    let ssh = Arc::new(
        SshTransport::connect(
            SshConfig {
                host: "127.0.0.1".into(),
                port: proxy_port,
                username: "fixture".into(),
                auth: "password".into(),
                password: "test-only".to_string().into(),
                key_path: String::new(),
                passphrase: String::new().into(),
            },
            |_| Ok(true),
            silent_events(),
        )
        .unwrap(),
    );
    let uploading = ssh.clone();
    let upload = std::thread::spawn(move || {
        uploading.exec(
            "cat >/dev/null; printf UPLOADED",
            ExecOptions {
                input: vec![b'x'; 8 * 1024 * 1024],
                timeout: Duration::from_secs(12),
                ..Default::default()
            },
        )
    });
    paused_receive.recv_timeout(Duration::from_secs(5)).unwrap();
    // Let the socket fill while forwarding is paused, then contend for the gate.
    std::thread::sleep(Duration::from_millis(150));
    let second = ssh.exec(
        "printf SECOND",
        ExecOptions {
            timeout: Duration::from_secs(3),
            ..Default::default()
        },
    );
    let uploaded = upload.join().unwrap();
    ssh.disconnect();
    proxy.join().unwrap();
    assert_eq!(second.unwrap().stdout, b"SECOND");
    assert_eq!(uploaded.unwrap().stdout, b"UPLOADED");
}

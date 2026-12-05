use super::*;
use std::{
    collections::HashMap,
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};
#[cfg(unix)]
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::ExitStatus,
    sync::mpsc,
};

/// Wakes the `exec` that owns it from `poll`: written once its child has
/// exited and by `disconnect`.
#[cfg(unix)]
type Waker = Arc<UnixStream>;
#[cfg(not(unix))]
type Waker = ();

pub struct LocalTransport {
    live: AtomicBool,
    /// Running commands: process group and the waker of their `exec`.
    jobs: Mutex<HashMap<u32, Waker>>,
    events: EventSink,
}
impl LocalTransport {
    pub fn new(events: EventSink) -> Self {
        Self {
            live: AtomicBool::new(true),
            jobs: Mutex::new(HashMap::new()),
            events,
        }
    }
}
#[cfg(unix)]
fn nonblocking(pipe: &impl AsRawFd) {
    unsafe {
        let fd = pipe.as_raw_fd();
        libc::fcntl(
            fd,
            libc::F_SETFL,
            libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK,
        );
    }
}
fn kill_group(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}
#[cfg(unix)]
fn pipe(end: impl Into<OwnedFd>) -> File {
    let file = File::from(end.into());
    nonblocking(&file);
    file
}
/// One output stream of the child: open until end of file or a read error.
#[cfg(unix)]
struct Output {
    pipe: Option<File>,
    data: Vec<u8>,
    error: Option<String>,
}
#[cfg(unix)]
fn poll_entry(fd: &impl AsRawFd, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    }
}
#[cfg(unix)]
fn retry_later(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}
impl LocalTransport {
    /// Feed `input` to the child and collect its output until it has exited
    /// and closed both outputs. Waits in `poll`, woken by a ready pipe, the
    /// child's exit, `disconnect` or the deadline. On a failure the process
    /// group is killed; the child is always reaped before this returns.
    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        pid: u32,
        wake: &UnixStream,
        exited: &mpsc::Receiver<io::Result<ExitStatus>>,
        waiter: thread::JoinHandle<()>,
        stdin: File,
        stdout: File,
        stderr: File,
        options: &ExecOptions,
    ) -> Result<CommandOutput> {
        let (input, max) = (&options.input, options.max_bytes);
        let mut stdin = (!input.is_empty()).then_some(stdin);
        let mut offset = 0;
        let mut outputs = [stdout, stderr].map(|pipe| Output {
            pipe: Some(pipe),
            data: Vec::new(),
            error: None,
        });
        let mut total = 0usize;
        let mut exit = None;
        let mut buf = vec![0u8; 65536];
        let deadline = Instant::now() + options.timeout;
        let status = loop {
            let failure = if !self.connected() {
                Some("本機連線中斷，操作結果未知")
            } else if total > max {
                Some("輸出超過大小限制；操作結果未知")
            } else if Instant::now() >= deadline {
                Some("本機命令逾時，程序群組已停止；操作結果未知")
            } else {
                None
            };
            if let Some(message) = failure {
                kill_group(pid);
                break Err(message.to_string());
            }
            match exited.try_recv() {
                Ok(Ok(status)) => exit = Some(status),
                Ok(Err(e)) => {
                    kill_group(pid);
                    break Err(e.to_string());
                }
                Err(_) => {}
            }
            if let Some(status) = exit
                && stdin.is_none()
                && outputs.iter().all(|output| output.pipe.is_none())
            {
                break status
                    .code()
                    .ok_or_else(|| "程序被訊號中止，結果未知".to_string());
            }
            // Tags: 0 the waker, 1 stdin, 2 + n output n.
            let mut fds = vec![poll_entry(wake, libc::POLLIN)];
            let mut tags = vec![0];
            if let Some(pipe) = &stdin {
                fds.push(poll_entry(pipe, libc::POLLOUT));
                tags.push(1);
            }
            for (n, output) in outputs.iter().enumerate() {
                if let Some(pipe) = &output.pipe {
                    fds.push(poll_entry(pipe, libc::POLLIN));
                    tags.push(2 + n);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let ms = left.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as libc::c_int;
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) } < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                kill_group(pid);
                break Err(e.to_string());
            }
            for (entry, tag) in fds.iter().zip(tags) {
                if entry.revents == 0 {
                    continue;
                }
                match tag {
                    0 => {
                        let mut sink = [0u8; 64];
                        while matches!((&*wake).read(&mut sink), Ok(n) if n > 0) {}
                    }
                    1 => {
                        let Some(pipe) = &mut stdin else { continue };
                        match pipe.write(&input[offset..]) {
                            Ok(0) => stdin = None,
                            Ok(n) => {
                                offset += n;
                                if offset == input.len() {
                                    stdin = None;
                                }
                            }
                            Err(e) if retry_later(&e) => {}
                            // The child closed its input or exited: stop writing.
                            Err(_) => stdin = None,
                        }
                    }
                    _ => {
                        let output = &mut outputs[tag - 2];
                        let Some(pipe) = &mut output.pipe else {
                            continue;
                        };
                        match pipe.read(&mut buf) {
                            Ok(0) => output.pipe = None,
                            Ok(n) => {
                                total += n;
                                if total <= max {
                                    output.data.extend_from_slice(&buf[..n]);
                                }
                            }
                            Err(e) if retry_later(&e) => {}
                            Err(e) => {
                                output.error = Some(e.to_string());
                                output.pipe = None;
                            }
                        }
                    }
                }
            }
        };
        // After a kill the child exits, so the waiter returns.
        let _ = waiter.join();
        let [stdout, stderr] = outputs;
        if let Some(error) = stdout.error.or(stderr.error) {
            return Err(error);
        }
        Ok(CommandOutput {
            stdout: stdout.data,
            stderr: stderr.data,
            code: status?,
        })
    }
}
impl Transport for LocalTransport {
    fn connected(&self) -> bool {
        self.live.load(Ordering::SeqCst)
    }
    #[cfg(unix)]
    fn exec(&self, command: &str, options: ExecOptions) -> Result<CommandOutput> {
        if !self.connected() {
            return Err("本機 driver 已中斷".into());
        }
        let (wake, waker) = UnixStream::pair().map_err(|e| e.to_string())?;
        nonblocking(&wake);
        nonblocking(&waker);
        let waker = Arc::new(waker);
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", command])
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let pid = child.id();
        self.jobs
            .lock()
            .map_err(|_| "程序鎖錯誤")?
            .insert(pid, waker.clone());
        let stdin = pipe(child.stdin.take().ok_or("無法開啟 stdin")?);
        let stdout = pipe(child.stdout.take().ok_or("無法開啟 stdout")?);
        let stderr = pipe(child.stderr.take().ok_or("無法開啟 stderr")?);
        let (report, exited) = mpsc::channel();
        let wake_on_exit = waker.clone();
        let waiter = thread::spawn(move || {
            // Report before waking, so a woken `run` finds the status.
            let _ = report.send(child.wait());
            let _ = (&*wake_on_exit).write(&[0]);
        });
        let result = self.run(pid, &wake, &exited, waiter, stdin, stdout, stderr, &options);
        self.jobs.lock().map_err(|_| "程序鎖錯誤")?.remove(&pid);
        result
    }
    /// The local driver runs `/bin/sh`; it is built for Unix only.
    #[cfg(not(unix))]
    fn exec(&self, _: &str, _: ExecOptions) -> Result<CommandOutput> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported).to_string())
    }
    fn disconnect(&self) {
        if self.live.swap(false, Ordering::SeqCst) {
            if let Ok(jobs) = self.jobs.lock() {
                #[cfg_attr(not(unix), allow(unused_variables))]
                for (pid, waker) in jobs.iter() {
                    kill_group(*pid);
                    #[cfg(unix)]
                    let _ = (&**waker).write(&[0]);
                }
            }
            (self.events)(TransportEvent::Disconnected);
        }
    }
}
impl Drop for LocalTransport {
    fn drop(&mut self) {
        self.disconnect();
    }
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    const MIB: usize = 1024 * 1024;
    fn local() -> LocalTransport {
        LocalTransport::new(silent_events())
    }
    fn options(input: Vec<u8>, max_bytes: usize) -> ExecOptions {
        ExecOptions {
            input,
            max_bytes,
            ..Default::default()
        }
    }
    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }
    fn alive(pid: &str) -> bool {
        Command::new("/bin/kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    fn read_pid(path: &std::path::Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(pid) = std::fs::read_to_string(path)
                && !pid.trim().is_empty()
            {
                return pid.trim().to_string();
            }
            assert!(Instant::now() < deadline, "no pid written");
            thread::sleep(Duration::from_millis(20));
        }
    }
    fn kill(pid: &str) {
        let _ = Command::new("/bin/kill").args(["-9", pid]).status();
    }

    #[test]
    fn exit_code_streams_and_environment_are_returned() {
        let out = local()
            .exec(
                "printf 'out %s' \"$LC_ALL\"; printf err >&2; exit 7",
                ExecOptions::default(),
            )
            .unwrap();
        assert_eq!(out.stdout, b"out C");
        assert_eq!(out.stderr, b"err");
        assert_eq!(out.code, 7);
    }

    #[test]
    fn empty_input_closes_stdin_at_once() {
        let out = local()
            .exec("cat; echo end", ExecOptions::default())
            .unwrap();
        assert_eq!(out.stdout, b"end\n");
        assert_eq!(out.code, 0);
    }

    #[test]
    fn large_input_reaches_a_slow_reader_in_full() {
        let input = pattern(8 * MIB + 7);
        let out = local()
            .exec(
                "sleep 0.5; dd bs=4096 2>/dev/null",
                options(input.clone(), 16 * MIB),
            )
            .unwrap();
        assert_eq!(out.code, 0);
        assert!(out.stdout == input, "{} bytes back", out.stdout.len());
    }

    #[test]
    fn child_that_does_not_read_input_returns_its_exit_status() {
        let t = local();
        let out = t.exec("exit 3", options(pattern(8 * MIB), MIB)).unwrap();
        assert_eq!((out.code, out.stdout.len(), out.stderr.len()), (3, 0, 0));
        let out = t
            .exec("head -c 10", options(pattern(8 * MIB), MIB))
            .unwrap();
        assert_eq!((out.code, out.stdout), (0, pattern(10)));
        let out = t
            .exec(
                "exec 0<&-; sleep 0.2; echo done",
                options(pattern(8 * MIB), MIB),
            )
            .unwrap();
        assert_eq!((out.code, out.stdout), (0, b"done\n".to_vec()));
    }

    #[test]
    fn stderr_flood_while_input_is_still_being_written_does_not_deadlock() {
        let input = pattern(4 * MIB);
        let out = local()
            .exec(
                "head -c 3000000 /dev/zero >&2; cat",
                options(input.clone(), 8 * MIB),
            )
            .unwrap();
        assert_eq!(out.code, 0);
        assert!(out.stdout == input, "{} bytes back", out.stdout.len());
        assert_eq!(out.stderr.len(), 3_000_000);
        assert!(out.stderr.iter().all(|b| *b == 0));
    }

    #[test]
    fn large_stdout_and_stderr_together() {
        let out = local()
            .exec(
                "head -c 3000000 /dev/zero & head -c 2000000 /dev/zero | tr '\\0' x >&2; wait",
                options(vec![], 8 * MIB),
            )
            .unwrap();
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout.len(), 3_000_000);
        assert_eq!(out.stderr.len(), 2_000_000);
        assert!(out.stderr.iter().all(|b| *b == b'x'));
    }

    #[test]
    fn output_limit_counts_both_streams_and_is_inclusive() {
        let t = local();
        let out = t
            .exec("printf 12; printf 34 >&2", options(vec![], 4))
            .unwrap();
        assert_eq!((out.stdout, out.stderr), (b"12".to_vec(), b"34".to_vec()));
        let err = t
            .exec("printf 123; printf 45 >&2", options(vec![], 4))
            .unwrap_err();
        assert_eq!(err, "輸出超過大小限制；操作結果未知");
        let err = t
            .exec("head -c 10000000 /dev/zero; sleep 30", options(vec![], MIB))
            .unwrap_err();
        assert_eq!(err, "輸出超過大小限制；操作結果未知");
    }

    #[test]
    fn signal_exit_is_an_error() {
        let err = local()
            .exec("kill -9 $$", ExecOptions::default())
            .unwrap_err();
        assert_eq!(err, "程序被訊號中止，結果未知");
    }

    #[test]
    fn timeout_kills_and_reaps_the_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let started = Instant::now();
        let err = local()
            .exec(
                &format!("sleep 60 & echo $! > '{}'; wait", file.display()),
                ExecOptions {
                    timeout: Duration::from_millis(300),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(err, "本機命令逾時，程序群組已停止；操作結果未知");
        assert!(started.elapsed() < Duration::from_secs(30));
        let pid = read_pid(&file);
        let deadline = Instant::now() + Duration::from_secs(10);
        while alive(&pid) {
            assert!(Instant::now() < deadline, "process group survived");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// A process that left the group keeps the pipes open; the timeout still
    /// returns instead of waiting for the pipes to close.
    #[test]
    fn timeout_returns_while_an_escaped_process_holds_the_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let started = Instant::now();
        let err = local()
            .exec(
                &format!(
                    "perl -MPOSIX -e 'setsid(); sleep 60' & echo $! > '{}'; wait",
                    file.display()
                ),
                ExecOptions {
                    input: pattern(MIB),
                    timeout: Duration::from_millis(500),
                    ..Default::default()
                },
            )
            .unwrap_err();
        let pid = read_pid(&file);
        kill(&pid);
        assert_eq!(err, "本機命令逾時，程序群組已停止；操作結果未知");
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn disconnect_stops_a_running_command() {
        let t = Arc::new(local());
        let other = t.clone();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            other.disconnect();
        });
        let started = Instant::now();
        let err = t
            .exec(
                "sleep 60",
                ExecOptions {
                    timeout: Duration::from_secs(60),
                    ..Default::default()
                },
            )
            .unwrap_err();
        stopper.join().unwrap();
        assert_eq!(err, "本機連線中斷，操作結果未知");
        assert!(started.elapsed() < Duration::from_secs(30));
        assert_eq!(
            t.exec("true", ExecOptions::default()).unwrap_err(),
            "本機 driver 已中斷"
        );
    }

    #[test]
    fn disconnect_returns_while_an_escaped_process_holds_the_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let t = Arc::new(local());
        let other = t.clone();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            other.disconnect();
        });
        let started = Instant::now();
        let err = t
            .exec(
                &format!(
                    "perl -MPOSIX -e 'setsid(); sleep 60' & echo $! > '{}'",
                    file.display()
                ),
                ExecOptions {
                    timeout: Duration::from_secs(60),
                    ..Default::default()
                },
            )
            .unwrap_err();
        stopper.join().unwrap();
        let pid = read_pid(&file);
        kill(&pid);
        assert_eq!(err, "本機連線中斷，操作結果未知");
        assert!(started.elapsed() < Duration::from_secs(30));
    }
}

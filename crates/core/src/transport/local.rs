use super::*;
#[cfg(unix)]
use std::os::{fd::AsRawFd, unix::process::CommandExt};
use std::{
    collections::HashSet,
    io::{Read, Write},
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Instant,
};

pub struct LocalTransport {
    live: AtomicBool,
    jobs: Mutex<HashSet<u32>>,
    events: EventSink,
}
impl LocalTransport {
    pub fn new(events: EventSink) -> Self {
        Self {
            live: AtomicBool::new(true),
            jobs: Mutex::new(HashSet::new()),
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
fn collect(
    mut pipe: impl Read,
    total: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    limit: usize,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut buf = [0u8; 8192];
    while !stop.load(Ordering::SeqCst) {
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if total.fetch_add(n, Ordering::SeqCst) + n > limit {
                    return Err("輸出超過大小限制；操作結果未知".into());
                }
                output.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(3))
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(output)
}
impl Transport for LocalTransport {
    fn connected(&self) -> bool {
        self.live.load(Ordering::SeqCst)
    }
    fn exec(&self, command: &str, options: ExecOptions) -> Result<CommandOutput> {
        if !self.connected() {
            return Err("本機 driver 已中斷".into());
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", command])
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let pid = child.id();
        self.jobs.lock().map_err(|_| "程序鎖錯誤")?.insert(pid);
        let mut stdin = child.stdin.take().ok_or("無法開啟 stdin")?;
        let stdout = child.stdout.take().ok_or("無法開啟 stdout")?;
        let stderr = child.stderr.take().ok_or("無法開啟 stderr")?;
        #[cfg(unix)]
        {
            nonblocking(&stdin);
            nonblocking(&stdout);
            nonblocking(&stderr);
        }
        let total = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (out_total, out_stop, err_total, err_stop) =
            (total.clone(), stop.clone(), total.clone(), stop.clone());
        let max = options.max_bytes;
        let out = thread::spawn(move || collect(stdout, out_total, out_stop, max));
        let err = thread::spawn(move || collect(stderr, err_total, err_stop, max));
        let input_stop = stop.clone();
        let writer = thread::spawn(move || {
            let mut offset = 0;
            while offset < options.input.len() && !input_stop.load(Ordering::SeqCst) {
                match stdin.write(&options.input[offset..]) {
                    Ok(0) => break,
                    Ok(n) => offset += n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(3))
                    }
                    Err(_) => break,
                }
            }
        });
        let deadline = Instant::now() + options.timeout;
        let status = loop {
            let failure = if !self.connected() {
                Some("本機連線中斷，操作結果未知")
            } else if total.load(Ordering::SeqCst) > max {
                Some("輸出超過大小限制；操作結果未知")
            } else if Instant::now() >= deadline {
                Some("本機命令逾時，程序群組已停止；操作結果未知")
            } else {
                None
            };
            if let Some(message) = failure {
                kill_group(pid);
                stop.store(true, Ordering::SeqCst);
                let _ = child.wait();
                break Err(message.to_string());
            }
            match child.try_wait() {
                Ok(Some(status))
                    if out.is_finished() && err.is_finished() && writer.is_finished() =>
                {
                    break status
                        .code()
                        .ok_or_else(|| "程序被訊號中止，結果未知".to_string());
                }
                Err(e) => {
                    kill_group(pid);
                    stop.store(true, Ordering::SeqCst);
                    let _ = child.wait();
                    break Err(e.to_string());
                }
                _ => thread::sleep(Duration::from_millis(4)),
            }
        };
        stop.store(true, Ordering::SeqCst);
        let _ = writer.join();
        let stdout = out.join().map_err(|_| "stdout 執行緒錯誤")?;
        let stderr = err.join().map_err(|_| "stderr 執行緒錯誤")?;
        self.jobs.lock().map_err(|_| "程序鎖錯誤")?.remove(&pid);
        Ok(CommandOutput {
            stdout: stdout?,
            stderr: stderr?,
            code: status?,
        })
    }
    fn disconnect(&self) {
        if self.live.swap(false, Ordering::SeqCst) {
            if let Ok(jobs) = self.jobs.lock() {
                for pid in jobs.iter() {
                    kill_group(*pid);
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

//! PC-side retention of serial console output (boot messages, last kernel error).
//!
//! Event path -> bounded channel -> one writer thread. The event path never touches the
//! disk and never blocks: when the channel is full the chunk is dropped and counted for its
//! own device, and the writer records the loss in that device's log. The stream is stored as received (ANSI escape
//! sequences are kept); the only additions are session header lines, a UTC timestamp at
//! the start of each output line, and drop markers.
use crate::{Result, Service};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, SyncSender, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex};

pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
pub const TAIL_BYTES: u64 = 256 * 1024;
const CHANNEL_CAPACITY: usize = 1024;

enum Msg {
    Header {
        id: String,
        text: String,
    },
    Data {
        id: String,
        data: String,
    },
    Clear {
        id: String,
        done: Sender<Result<()>>,
    },
    Barrier(Sender<()>),
    /// Everything before this is written; then the writer thread ends.
    Stop(Sender<()>),
}

pub struct ConsoleLog {
    dir: PathBuf,
    tx: SyncSender<Msg>,
    dropped: Dropped,
    pub enabled: AtomicBool,
}

struct Open {
    file: File,
    size: u64,
    line_start: bool,
    ends_newline: bool,
}

struct Writer {
    dir: PathBuf,
    cap: u64,
    open: HashMap<String, Open>,
    dropped: Dropped,
    failed: bool,
    notify: Box<dyn Fn(String) + Send>,
}

/// Chunks lost per device: a loss is reported only in the log it happened to.
type Dropped = Arc<Mutex<HashMap<String, u64>>>;

pub fn valid_id(id: &str) -> bool {
    id.strip_prefix("profile-").is_some_and(|h| {
        !h.is_empty() && h.len() <= 128 && h.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

pub fn timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    iso8601(secs)
}

/// Civil-from-days (Howard Hinnant); avoids a date dependency.
fn iso8601(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn log_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.log"))
}

fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    fs::create_dir_all(dir)
}

fn open_append(path: &Path) -> std::io::Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

impl Writer {
    fn error(&mut self, e: impl std::fmt::Display) {
        if !self.failed {
            self.failed = true;
            (self.notify)(format!(
                "Console log write failed (further errors suppressed): {e}"
            ));
        }
    }
    fn entry(&mut self, id: &str) -> std::io::Result<&mut Open> {
        if !self.open.contains_key(id) {
            ensure_dir(&self.dir)?;
            let path = log_path(&self.dir, id);
            let file = open_append(&path)?;
            let size = file.metadata()?.len();
            let ends_newline = size == 0 || {
                let mut f = File::open(&path)?;
                f.seek(SeekFrom::End(-1))?;
                let mut b = [0u8; 1];
                f.read_exact(&mut b)?;
                b[0] == b'\n'
            };
            self.open.insert(
                id.to_owned(),
                Open {
                    file,
                    size,
                    line_start: true,
                    ends_newline,
                },
            );
        }
        Ok(self.open.get_mut(id).expect("inserted"))
    }
    /// A chunk larger than the cap is split across rotations, so no file ever
    /// exceeds it (only the last two cap-sized pieces of such a chunk remain).
    fn write(&mut self, id: &str, mut bytes: &[u8]) -> std::io::Result<()> {
        let cap = self.cap.max(1);
        let dir = self.dir.clone();
        loop {
            let needs_rotate = {
                let e = self.entry(id)?;
                e.size > 0 && e.size + bytes.len() as u64 > cap
            };
            if needs_rotate {
                self.open.remove(id);
                let path = log_path(&dir, id);
                fs::rename(&path, dir.join(format!("{id}.log.1")))?;
            }
            let e = self.entry(id)?;
            let room = usize::try_from(cap.saturating_sub(e.size)).unwrap_or(usize::MAX);
            let (piece, rest) = bytes.split_at(bytes.len().min(room));
            e.file.write_all(piece)?;
            e.size += piece.len() as u64;
            if let Some(last) = piece.last() {
                e.ends_newline = *last == b'\n';
            }
            if rest.is_empty() {
                return Ok(());
            }
            bytes = rest;
        }
    }
    fn report_drops(&mut self, id: &str) {
        let n = self
            .dropped
            .lock()
            .map(|mut dropped| dropped.remove(id).unwrap_or(0))
            .unwrap_or(0);
        if n > 0 {
            let text = format!(
                "\n[{}] [console log: {n} chunk(s) dropped under load]\n",
                timestamp()
            );
            self.append_raw(id, text.as_bytes(), true);
        }
    }
    fn append_raw(&mut self, id: &str, bytes: &[u8], resets_line: bool) {
        if let Err(e) = self.write(id, bytes) {
            self.error(e);
        } else if resets_line && let Some(o) = self.open.get_mut(id) {
            o.line_start = o.ends_newline;
        }
    }
    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Header { id, text } => {
                self.report_drops(&id);
                let lead = match self.entry(&id) {
                    Ok(e) if !e.ends_newline => "\n",
                    Ok(_) => "",
                    Err(e) => return self.error(e),
                };
                self.append_raw(&id, format!("{lead}{text}\n").as_bytes(), true);
                if let Some(o) = self.open.get_mut(&id) {
                    o.line_start = true;
                }
            }
            Msg::Data { id, data } => {
                self.report_drops(&id);
                let ts = timestamp();
                let line_start = match self.entry(&id) {
                    Ok(e) => e.line_start,
                    Err(e) => return self.error(e),
                };
                let (out, line_start) = stamp(&data, &ts, line_start);
                self.append_raw(&id, out.as_bytes(), false);
                if let Some(o) = self.open.get_mut(&id) {
                    o.line_start = line_start;
                }
            }
            Msg::Clear { id, done } => {
                self.open.remove(&id);
                let result = clear_files(&self.dir, &id);
                let _ = done.send(result);
            }
            Msg::Barrier(done) => {
                let _ = done.send(());
            }
            Msg::Stop(done) => {
                // Losses with no later chunk to carry their report.
                let ids: Vec<String> = self
                    .dropped
                    .lock()
                    .map(|dropped| dropped.keys().cloned().collect())
                    .unwrap_or_default();
                for id in ids {
                    self.report_drops(&id);
                }
                let _ = done.send(());
            }
        }
    }
}

/// Prefix `[ts] ` at the first visible character of each line. A prefix is only ever
/// inserted at a line boundary (after `\n`), never inside a line, so partial lines and
/// escape sequences split across chunks are untouched. Blank/CR-only lines get no prefix.
fn stamp(data: &str, ts: &str, mut line_start: bool) -> (String, bool) {
    let mut out = String::with_capacity(data.len() + 32);
    for ch in data.chars() {
        if line_start && ch != '\n' && ch != '\r' {
            out.push('[');
            out.push_str(ts);
            out.push_str("] ");
            line_start = false;
        }
        out.push(ch);
        if ch == '\n' {
            line_start = true;
        }
    }
    (out, line_start)
}

fn clear_files(dir: &Path, id: &str) -> Result<()> {
    for name in [format!("{id}.log"), format!("{id}.log.1")] {
        match fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

impl ConsoleLog {
    pub fn new(dir: PathBuf, cap: u64, notify: impl Fn(String) + Send + 'static) -> Self {
        Self::with_capacity(dir, cap, CHANNEL_CAPACITY, notify)
    }
    pub fn with_capacity(
        dir: PathBuf,
        cap: u64,
        capacity: usize,
        notify: impl Fn(String) + Send + 'static,
    ) -> Self {
        let (tx, rx) = sync_channel(capacity);
        let dropped = Dropped::default();
        let mut writer = Writer {
            dir: dir.clone(),
            cap,
            open: HashMap::new(),
            dropped: dropped.clone(),
            failed: false,
            notify: Box::new(notify),
        };
        std::thread::Builder::new()
            .name("console-log".into())
            .spawn(move || {
                while let Ok(msg) = rx.recv() {
                    let stop = matches!(msg, Msg::Stop(_));
                    writer.handle(msg);
                    if stop {
                        break;
                    }
                }
            })
            .expect("spawn console-log writer");
        Self {
            dir,
            tx,
            dropped,
            enabled: AtomicBool::new(true),
        }
    }
    fn offer(&self, id: &str, msg: Msg) {
        match self.tx.try_send(msg) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                if let Ok(mut dropped) = self.dropped.lock() {
                    *dropped.entry(id.to_owned()).or_insert(0) += 1;
                }
            }
        }
    }
    pub fn start_session(&self, id: &str, label: &str, path: &str, baud: u32) {
        if !self.enabled.load(Ordering::Relaxed) || !valid_id(id) {
            return;
        }
        let clean = |s: &str| s.chars().filter(|c| !c.is_control()).collect::<String>();
        self.offer(
            id,
            Msg::Header {
                id: id.to_owned(),
                text: format!(
                    "===== session start {} | {} | {} | {baud} baud =====",
                    timestamp(),
                    clean(label),
                    clean(path)
                ),
            },
        );
    }
    /// Never blocks. Returns immediately even when the writer is saturated.
    pub fn append(&self, id: &str, data: &str) {
        if !self.enabled.load(Ordering::Relaxed) || data.is_empty() || !valid_id(id) {
            return;
        }
        self.offer(
            id,
            Msg::Data {
                id: id.to_owned(),
                data: data.to_owned(),
            },
        );
    }
    pub fn path(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            return Err("INVALID_REQUEST: 裝置 ID 無效".into());
        }
        Ok(log_path(&self.dir, id))
    }
    pub fn info(&self, id: &str) -> Result<Value> {
        let path = self.path(id)?;
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Ok(json!({
            "path": path.to_string_lossy(),
            "size": size,
            "exists": path.exists(),
            "enabled": self.enabled.load(Ordering::Relaxed),
            "maxBytes": MAX_LOG_BYTES,
        }))
    }
    pub fn tail(&self, id: &str, max: u64) -> Result<Value> {
        self.sync();
        let path = self.path(id)?;
        let max = max.min(TAIL_BYTES);
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(json!({"text":"","size":0,"truncated":false}));
            }
            Err(e) => return Err(e.to_string()),
        };
        let size = file.metadata().map_err(|e| e.to_string())?.len();
        let start = size.saturating_sub(max);
        file.seek(SeekFrom::Start(start))
            .map_err(|e| e.to_string())?;
        let mut buf = Vec::with_capacity((size - start) as usize);
        file.take(max)
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        Ok(json!({
            "text": String::from_utf8_lossy(&buf),
            "size": size,
            "truncated": start > 0,
        }))
    }
    pub fn clear(&self, id: &str) -> Result<()> {
        self.path(id)?;
        let (done, wait) = channel();
        self.tx
            .send(Msg::Clear {
                id: id.to_owned(),
                done,
            })
            .map_err(|_| "主控台紀錄寫入器已停止")?;
        wait.recv().map_err(|_| "主控台紀錄寫入器已停止")?
    }
    /// At process exit: refuse new chunks (the producers are gone by now: the
    /// sessions are closed), write everything already queued and end the
    /// writer thread. Each phase (enqueueing Stop behind a full queue, then
    /// waiting for the acknowledgement) gets its own `limit`: a stuck disk must
    /// not hold the exit, and the error says which phase gave up.
    pub fn shutdown(&self, limit: std::time::Duration) -> Result<()> {
        self.enabled.store(false, Ordering::Relaxed);
        let (done, wait) = channel();
        let mut stop = Msg::Stop(done);
        let deadline = std::time::Instant::now() + limit;
        // `send` would block on a full queue behind a stuck writer: retry
        // until the deadline instead.
        loop {
            match self.tx.try_send(stop) {
                Ok(()) => break,
                Err(TrySendError::Disconnected(_)) => return Ok(()),
                Err(TrySendError::Full(back)) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(
                            "主控台紀錄佇列已滿，寫入器沒有回應；未寫入的紀錄可能遺失".into()
                        );
                    }
                    stop = back;
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
        match wait.recv_timeout(limit) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Err("主控台紀錄寫入器未在期限內確認結束；未寫入的紀錄可能遺失".into())
            }
        }
    }
    /// Wait until everything queued so far is on disk (tests, tail reads).
    pub fn sync(&self) {
        let (done, wait) = channel();
        if self.tx.send(Msg::Barrier(done)).is_ok() {
            let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
        }
    }
}

pub fn dispatch(service: &Service, command: &str, payload: Value) -> Result<Value> {
    let log = &service.console_log;
    let id = payload.get("id").and_then(Value::as_str).unwrap_or("");
    match command {
        "console-log-info" => log.info(id),
        "console-log-tail" => log.tail(id, TAIL_BYTES),
        "console-log-clear" => log.clear(id).map(|()| Value::Null),
        "console-log-reveal" => {
            let path = log.path(id)?;
            if !path.exists() {
                return Err("尚無主控台紀錄檔".into());
            }
            #[cfg(target_os = "macos")]
            {
                let out = std::process::Command::new("/usr/bin/open")
                    .arg("-R")
                    .arg(&path)
                    .output()
                    .map_err(|e| e.to_string())?;
                if !out.status.success() {
                    return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
                }
                Ok(Value::Null)
            }
            #[cfg(not(target_os = "macos"))]
            Err("在 Finder 顯示目前僅支援 macOS".into())
        }
        _ => Err("UNSUPPORTED_OPERATION: 未知主控台紀錄操作".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};

    const ID: &str = "profile-00ff";
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "sp-console-log-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn read(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(name)).unwrap()
    }

    #[test]
    fn iso_timestamp_is_correct() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_709_164_800 + 86399), "2024-02-29T23:59:59Z");
    }

    #[test]
    fn rejects_unsafe_ids() {
        for bad in ["", "../x", "profile-", "profile-zz", "profile-1/2", "x"] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert!(valid_id(ID));
    }

    #[cfg(unix)]
    #[test]
    fn creates_dir_and_file_with_private_modes() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmp("modes");
        let dir = root.join("serial-logs");
        let log = ConsoleLog::new(dir.clone(), MAX_LOG_BYTES, |_| {});
        log.start_session(ID, "tty", "/dev/tty.x", 115200);
        log.sync();
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let f = dir.join(format!("{ID}.log"));
        assert_eq!(fs::metadata(f).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn appends_across_sessions_with_headers_and_keeps_stream_raw() {
        let dir = tmp("append").join("serial-logs");
        let log = ConsoleLog::new(dir.clone(), MAX_LOG_BYTES, |_| {});
        log.start_session(ID, "board", "/dev/a", 115200);
        log.append(ID, "boot \x1b[31mred\x1b[0m\r\nlogin: ");
        log.append(ID, "root\r\n");
        log.start_session(ID, "board", "/dev/a", 9600);
        log.append(ID, "second\n");
        log.sync();
        let text = read(&dir, &format!("{ID}.log"));
        assert_eq!(text.matches("===== session start ").count(), 2);
        assert!(text.contains("| board | /dev/a | 115200 baud ====="));
        assert!(text.contains("9600 baud"));
        assert!(text.contains("boot \x1b[31mred\x1b[0m\r\n"), "ANSI kept");
        // Partial line "login: " continued by "root" gets one prefix only.
        assert!(text.contains("] login: root\r\n"));
        assert!(!text.contains("login: [20"));
        assert!(text.contains("] second\n"));
    }

    #[test]
    fn stamp_does_not_split_lines_or_escapes() {
        let (a, ls) = stamp("ab\x1b[3", "T", true);
        assert_eq!(a, "[T] ab\x1b[3");
        assert!(!ls);
        let (b, ls) = stamp("1mx\r\n\r\n", "T", ls);
        assert_eq!(b, "1mx\r\n\r\n");
        assert!(ls);
    }

    #[test]
    fn rotates_at_cap_keeping_one_file() {
        let dir = tmp("rotate").join("serial-logs");
        let log = ConsoleLog::new(dir.clone(), 200, |_| {});
        for i in 0..20 {
            log.append(ID, &format!("line number {i:02} xxxxxxxxxxxxxxxxxxxx\n"));
        }
        log.sync();
        let cur = fs::metadata(dir.join(format!("{ID}.log"))).unwrap().len();
        let old = fs::metadata(dir.join(format!("{ID}.log.1"))).unwrap().len();
        assert!(cur <= 200 && old <= 200 && cur > 0 && old > 0);
        assert!(!dir.join(format!("{ID}.log.2")).exists());
        assert!(read(&dir, &format!("{ID}.log")).contains("line number 19"));
    }

    /// One append whose timestamps expand it past the cap (220,000 `x\n` lines
    /// are 440,000 bytes received but about 5.5 MB stamped) never makes a file
    /// larger than the cap.
    #[test]
    fn one_oversized_chunk_stays_within_the_cap() {
        let dir = tmp("oversized").join("serial-logs");
        let log = ConsoleLog::new(dir.clone(), MAX_LOG_BYTES, |_| {});
        log.append(ID, "first\n");
        log.append(ID, &"x\n".repeat(220_000));
        log.append(ID, "last\n");
        log.sync();
        for name in [format!("{ID}.log"), format!("{ID}.log.1")] {
            let size = fs::metadata(dir.join(&name)).unwrap().len();
            assert!(size <= MAX_LOG_BYTES, "{name} is {size} bytes");
        }
        assert!(!dir.join(format!("{ID}.log.2")).exists());
        assert!(read(&dir, &format!("{ID}.log")).ends_with("] last\n"));
    }

    #[test]
    fn clear_removes_both_files() {
        let dir = tmp("clear").join("serial-logs");
        let log = ConsoleLog::new(dir.clone(), 100, |_| {});
        for _ in 0..10 {
            log.append(ID, "0123456789012345678901234567890123456789\n");
        }
        log.sync();
        assert!(dir.join(format!("{ID}.log.1")).exists());
        log.clear(ID).unwrap();
        assert!(!dir.join(format!("{ID}.log")).exists());
        assert!(!dir.join(format!("{ID}.log.1")).exists());
        log.append(ID, "after\n");
        log.sync();
        assert!(read(&dir, &format!("{ID}.log")).contains("after"));
        log.clear("../evil").unwrap_err();
    }

    #[test]
    fn tail_is_bounded_and_lossy_utf8() {
        let dir = tmp("tail").join("serial-logs");
        let log = ConsoleLog::new(dir.clone(), MAX_LOG_BYTES, |_| {});
        fs::create_dir_all(&dir).unwrap();
        // Multi-byte chars so the tail window starts mid-codepoint.
        fs::write(dir.join(format!("{ID}.log")), "終端".repeat(100_000)).unwrap();
        let v = log.tail(ID, u64::MAX).unwrap();
        let text = v["text"].as_str().unwrap();
        assert!(text.len() as u64 <= TAIL_BYTES + 6);
        assert!(v["truncated"].as_bool().unwrap());
        assert!(text.contains('終'));
        assert_eq!(log.tail("profile-aa", 10).unwrap()["text"], "");
    }

    #[test]
    fn burst_larger_than_channel_never_blocks_caller() {
        let dir = tmp("burst").join("serial-logs");
        let log = ConsoleLog::with_capacity(dir.clone(), MAX_LOG_BYTES, 4, |_| {});
        let start = Instant::now();
        for i in 0..50_000 {
            log.append(ID, &format!("burst {i}\n"));
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        log.sync();
        log.append(ID, "tail\n");
        log.sync();
        assert!(read(&dir, &format!("{ID}.log")).contains("tail"));
    }

    /// A log with a one-slot queue and no writer thread: the test runs the
    /// writer by hand, so which chunks are dropped is exact.
    fn manual(dir: &Path) -> (ConsoleLog, Writer, std::sync::mpsc::Receiver<Msg>) {
        let (tx, rx) = sync_channel(1);
        let dropped = Dropped::default();
        let log = ConsoleLog {
            dir: dir.to_path_buf(),
            tx,
            dropped: dropped.clone(),
            enabled: AtomicBool::new(true),
        };
        let writer = Writer {
            dir: dir.to_path_buf(),
            cap: MAX_LOG_BYTES,
            open: HashMap::new(),
            dropped,
            failed: false,
            notify: Box::new(|_| {}),
        };
        (log, writer, rx)
    }

    #[test]
    fn a_drop_on_one_device_is_reported_in_that_devices_log_only() {
        const A: &str = "profile-aa";
        const B: &str = "profile-bb";
        let dir = tmp("drops").join("serial-logs");
        let (log, mut writer, rx) = manual(&dir);
        // B's chunk takes the only slot; A's chunk finds the queue full and is lost.
        log.append(B, "b one\n");
        log.append(A, "a lost\n");
        writer.handle(rx.try_recv().unwrap());
        log.append(B, "b two\n");
        writer.handle(rx.try_recv().unwrap());
        let b = read(&dir, &format!("{B}.log"));
        assert!(b.contains("b one") && b.contains("b two"));
        assert!(!b.contains("dropped"), "A's loss shows in B's log: {b}");
        // A hears of its own loss with its next chunk.
        log.append(A, "a two\n");
        writer.handle(rx.try_recv().unwrap());
        let a = read(&dir, &format!("{A}.log"));
        assert!(
            a.contains("[console log: 1 chunk(s) dropped under load]"),
            "{a}"
        );
        assert!(a.contains("a two"));
        // And it is reported once.
        log.append(A, "a three\n");
        writer.handle(rx.try_recv().unwrap());
        assert_eq!(
            read(&dir, &format!("{A}.log")).matches("dropped").count(),
            1
        );
    }

    #[test]
    fn stop_writes_outstanding_drop_counts_before_acknowledging() {
        const A: &str = "profile-aa";
        let dir = tmp("stop-drops").join("serial-logs");
        let (log, mut writer, rx) = manual(&dir);
        log.append(A, "a one\n");
        writer.handle(rx.try_recv().unwrap());
        // B takes the only slot, so A's last chunk is lost with no later A
        // message to report it.
        log.append("profile-bb", "b one\n");
        log.append(A, "a lost\n");
        writer.handle(rx.try_recv().unwrap());
        let (done, wait) = channel();
        writer.handle(Msg::Stop(done));
        wait.try_recv().expect("acknowledged");
        let a = read(&dir, &format!("{A}.log"));
        assert!(
            a.contains("[console log: 1 chunk(s) dropped under load]"),
            "{a}"
        );
    }

    #[test]
    fn shutdown_reports_a_stuck_writer_for_each_phase() {
        let dir = tmp("stuck").join("serial-logs");
        // The queue is full and nobody reads it: Stop cannot be enqueued.
        let (log, _writer, _rx) = manual(&dir);
        log.append(ID, "fills the queue\n");
        let err = log.shutdown(Duration::from_millis(50)).unwrap_err();
        assert!(err.contains("佇列"), "{err}");
        // Stop is enqueued but never acknowledged.
        let (log, _writer, _rx) = manual(&dir);
        let err = log.shutdown(Duration::from_millis(50)).unwrap_err();
        assert!(err.contains("確認"), "{err}");
    }

    #[test]
    fn disabled_writes_nothing_and_io_error_notifies_once() {
        let root = tmp("err");
        let blocker = root.join("serial-logs");
        fs::write(&blocker, b"a file, not a dir").unwrap();
        let count = Arc::new(AtomicU64::new(0));
        let c = count.clone();
        let log = ConsoleLog::new(blocker.clone(), MAX_LOG_BYTES, move |_| {
            c.fetch_add(1, Ordering::SeqCst);
        });
        for _ in 0..5 {
            log.append(ID, "x\n");
        }
        log.sync();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let dir = root.join("off");
        let log = ConsoleLog::new(dir.clone(), MAX_LOG_BYTES, |_| {});
        log.enabled.store(false, Ordering::Relaxed);
        log.start_session(ID, "a", "b", 1);
        log.append(ID, "x\n");
        log.sync();
        assert!(!dir.exists());
    }
}

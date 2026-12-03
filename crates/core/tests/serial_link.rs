//! Serial transport against a real shell on a pseudo-terminal.
//!
//! The pty slave runs `/bin/sh` as an interactive login-like shell (echo on,
//! canonical mode, prompts), exactly as a serial console would. The transport
//! gets the pty master through a fault-injecting, throttling link adapter.
#![cfg(target_os = "macos")]
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use shell_projection_core::{
    file_jobs::{TransferOptions, transfer},
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, Platform},
    transport::{
        ExecOptions, FdLink, SerialConfig, SerialLink, SerialTransport, Transport, silent_events,
    },
};
use std::{
    collections::VecDeque,
    fs, io,
    os::fd::{FromRawFd, OwnedFd},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
struct Faults {
    /// Simulated line rate in baud (10 bits per byte); 0 = unthrottled.
    baud: AtomicU32,
    /// Fault rates in parts per million bytes.
    tx_corrupt: AtomicU32,
    tx_drop: AtomicU32,
    rx_corrupt: AtomicU32,
    rx_drop: AtomicU32,
    rx_noise: AtomicU32,
    /// Drop the next N `B` (started) / `S` (status) frames from the target.
    drop_b: AtomicU32,
    drop_s: AtomicU32,
    /// Drop the next guarded frame written by the host (the run request).
    drop_guarded: AtomicBool,
    injected: AtomicU64,
    rng: Mutex<u64>,
}
impl Faults {
    fn new() -> Arc<Self> {
        let f = Self::default();
        *f.rng.lock().unwrap() = 0x9e37_79b9_7f4a_7c15
            ^ std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64;
        Arc::new(f)
    }
    fn rand(&self) -> u64 {
        let mut s = self.rng.lock().unwrap();
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }
    fn hit(&self, ppm: &AtomicU32) -> bool {
        let p = ppm.load(Ordering::Relaxed);
        p > 0 && self.rand() % 1_000_000 < p as u64
    }
}

struct TestLink {
    inner: FdLink,
    faults: Arc<Faults>,
    backlog: VecDeque<u8>,
    tokens: f64,
    last: Instant,
    pending_rs: bool,
    dropping: bool,
    // A write of the guarded line is being discarded (the transport writes
    // a line in several pieces).
    dropping_tx: bool,
}
impl TestLink {
    fn rx_filter(&mut self, data: &[u8]) {
        let f = self.faults.clone();
        for &byte in data {
            if self.dropping {
                if byte == 0x1f {
                    self.dropping = false;
                }
                continue;
            }
            if self.pending_rs {
                self.pending_rs = false;
                let counter = match byte {
                    b'B' => Some(&f.drop_b),
                    b'S' => Some(&f.drop_s),
                    _ => None,
                };
                if let Some(c) = counter
                    && c.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                        .is_ok()
                {
                    self.dropping = true;
                    continue;
                }
                self.backlog.push_back(0x1e);
            }
            if byte == 0x1e
                && (f.drop_b.load(Ordering::SeqCst) > 0 || f.drop_s.load(Ordering::SeqCst) > 0)
            {
                self.pending_rs = true;
                continue;
            }
            if f.hit(&f.rx_noise) {
                f.injected.fetch_add(1, Ordering::Relaxed);
                self.backlog
                    .extend(b"\r\n[  42.123456] usb 1-1: noise line between frames\r\n\x1b[6n");
            }
            if f.hit(&f.rx_drop) {
                f.injected.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let mut b = byte;
            if f.hit(&f.rx_corrupt) {
                f.injected.fetch_add(1, Ordering::Relaxed);
                b ^= 1 << (f.rand() % 8);
            }
            self.backlog.push_back(b);
        }
    }
}
impl SerialLink for TestLink {
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let deadline = Instant::now() + timeout;
        let mut tmp = [0u8; 4096];
        loop {
            let wait = if self.backlog.is_empty() {
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(20))
            } else {
                Duration::ZERO
            };
            let n = self.inner.read(&mut tmp, wait)?;
            self.rx_filter(&tmp[..n]);
            let baud = self.faults.baud.load(Ordering::Relaxed);
            let now = Instant::now();
            let allowance = if baud == 0 {
                usize::MAX
            } else {
                self.tokens = (self.tokens
                    + now.duration_since(self.last).as_secs_f64() * baud as f64 / 10.0)
                    .min(64.0);
                self.tokens as usize
            };
            self.last = now;
            let count = allowance.min(self.backlog.len()).min(buf.len());
            if count > 0 {
                for slot in buf.iter_mut().take(count) {
                    *slot = self.backlog.pop_front().unwrap();
                }
                if baud != 0 {
                    self.tokens -= count as f64;
                }
                return Ok(count);
            }
            if now >= deadline {
                return Ok(0);
            }
            if baud != 0 && !self.backlog.is_empty() {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let f = self.faults.clone();
        if data.starts_with(b"base64 -d>${_spd:?}/g")
            && f.drop_guarded.swap(false, Ordering::SeqCst)
        {
            self.dropping_tx = true;
        }
        if self.dropping_tx {
            // The guarded frame ends with ":\r:\r"; drop it whole.
            self.dropping_tx = !data.ends_with(b":\r:\r");
            return Ok(());
        }
        let mut out = Vec::with_capacity(data.len());
        for &byte in data {
            if f.hit(&f.tx_drop) {
                f.injected.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let mut b = byte;
            if f.hit(&f.tx_corrupt) {
                f.injected.fetch_add(1, Ordering::Relaxed);
                b ^= 1 << (f.rand() % 7);
                // Line noise turning into VINTR would legitimately interrupt the
                // target; that is reported (not silent) but makes runs flaky.
                // Likewise VEOF (logs the shell out when stty is missing),
                // VSUSP and VQUIT: real hazards, documented, not recoverable.
                if matches!(b, 0x03 | 0x04 | 0x1a | 0x1c) {
                    b = byte;
                }
            }
            out.push(b);
        }
        let baud = f.baud.load(Ordering::Relaxed);
        if baud == 0 {
            return self.inner.write_all(&out);
        }
        for piece in out.chunks(16) {
            self.inner.write_all(piece)?;
            std::thread::sleep(Duration::from_micros(
                piece.len() as u64 * 10_000_000 / baud as u64,
            ));
        }
        Ok(())
    }
}

struct Rig {
    driver: Driver,
    transport: Arc<SerialTransport>,
    /// The pty master must be closed before the shell can exit cleanly.
    closed: bool,
    faults: Arc<Faults>,
    child: Child,
    dir: PathBuf,
    _tmp: tempfile::TempDir,
}
impl Drop for Rig {
    fn drop(&mut self) {
        self.transport.disconnect();
        let _ = self.child.kill();
        // Do not wait: the shell may block in tty close until the master (held
        // by the transport) is gone. Reap it in the background.
        if !self.closed {
            let mut child = std::mem::replace(
                &mut self.child,
                Command::new("/usr/bin/true").spawn().unwrap(),
            );
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        let _ = self.child.wait();
    }
}

/// Which tools the target shell can see. Hidden tools are removed from a
/// private PATH so the transport genuinely negotiates its fallbacks.
#[derive(Clone, Copy, Debug)]
enum Profile {
    /// Everything macOS provides (base64 + cksum + stty).
    Full,
    /// Like stock OpenWrt: no base64, od, cksum, stty; hexdump + md5sum.
    OpenWrt,
    /// No checksum tool and no hexdump: printf upload, od download, host read-back.
    Bare,
}
impl Profile {
    fn hidden(self) -> &'static [&'static str] {
        match self {
            Profile::Full => &[],
            Profile::OpenWrt => &["base64", "od", "cksum", "stty", "sha256sum"],
            Profile::Bare => &[
                "base64",
                "cksum",
                "md5sum",
                "sha256sum",
                "hexdump",
                "shasum",
            ],
        }
    }
}

fn path_for(dir: &Path, profile: Profile) -> String {
    let system = "/usr/bin:/bin:/usr/sbin:/sbin";
    if profile.hidden().is_empty() {
        return system.into();
    }
    let bin = dir.join(".bin");
    fs::create_dir(&bin).unwrap();
    for source in system.split(':') {
        for entry in fs::read_dir(source).unwrap().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !profile.hidden().contains(&name.as_ref()) && !bin.join(name.as_ref()).exists() {
                let _ = std::os::unix::fs::symlink(entry.path(), bin.join(name.as_ref()));
            }
        }
    }
    bin.to_string_lossy().into_owned()
}

fn spawn_shell(dir: &Path, profile: Profile) -> (OwnedFd, Child) {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty writes two descriptors; null name/termios/winsize.
    unsafe {
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut()
            ),
            0
        );
        libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
    }
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    let mut command = Command::new("/bin/sh");
    command
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()))
        .env_clear()
        .env("PATH", path_for(dir, profile))
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .env("PS1", "test$ ")
        .env("TERM", "dumb")
        .env("BASH_SILENCE_DEPRECATION_WARNING", "1")
        .current_dir(dir);
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let child = command.spawn().unwrap();
    drop(slave);
    (unsafe { OwnedFd::from_raw_fd(master) }, child)
}

fn rig(baud: u32, latency: Duration, faults: Arc<Faults>) -> Rig {
    rig_with(Profile::Full, baud, latency, faults)
}

fn rig_with(profile: Profile, baud: u32, latency: Duration, faults: Arc<Faults>) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let (master, child) = spawn_shell(&dir, profile);
    faults.baud.store(baud, Ordering::SeqCst);
    let link = TestLink {
        inner: FdLink::from_fd(master).unwrap(),
        faults: faults.clone(),
        backlog: VecDeque::new(),
        tokens: 0.0,
        last: Instant::now(),
        pending_rs: false,
        dropping: false,
        dropping_tx: false,
    };
    let config = SerialConfig {
        baud: if baud == 0 { 115200 } else { baud },
        latency,
    };
    let transport =
        Arc::new(SerialTransport::with_link(Box::new(link), config, silent_events()).unwrap());
    let started = Instant::now();
    transport.gui_mode(true).unwrap();
    eprintln!(
        "{profile:?}: takeover at {baud} baud: {:?}",
        started.elapsed()
    );
    let driver = Driver::new(transport.clone(), Platform::Mac, "serial").unwrap();
    driver.read.invoke(R::Info, Value::Null).unwrap();
    Rig {
        driver,
        transport,
        closed: false,
        faults,
        child,
        dir,
        _tmp: tmp,
    }
}

fn random_bytes(faults: &Faults, n: usize) -> Vec<u8> {
    let mut v: Vec<u8> = (0..n).map(|_| faults.rand() as u8).collect();
    // Make sure the awkward bytes are present.
    for (i, b) in [
        0u8, 0x1e, 0x1f, b'\r', b'\n', 0x03, 0x04, 0x15, b'\'', b'"', b':',
    ]
    .iter()
    .enumerate()
    {
        if i < v.len() {
            v[i * 7 % n] = *b;
        }
    }
    v
}

fn write_binary(d: &Driver, path: &str, data: &[u8]) -> Result<(), String> {
    d.write
        .invoke(W::Create, json!({"path":path,"content":""}))?;
    for (i, chunk) in data.chunks(256 * 1024).enumerate() {
        d.write.invoke(
            W::Append,
            json!({"path":path,"offset":i * 256 * 1024,"data":STANDARD.encode(chunk)}),
        )?;
    }
    Ok(())
}

fn read_binary(d: &Driver, path: &str, len: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for index in 0..len.div_ceil(256 * 1024).max(1) {
        out.extend(
            d.read
                .invoke(R::Chunk, json!({"path":path,"index":index}))?
                .bytes()?,
        );
    }
    Ok(out)
}

fn staging_dirs(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".shell-projection-serial-"))
        .collect()
}

#[test]
fn serial_driver_full_toolset() {
    functional(Profile::Full);
}
#[test]
fn serial_driver_openwrt_toolset_hexdump_md5_printf() {
    functional(Profile::OpenWrt);
}
#[test]
fn serial_driver_bare_toolset_od_without_checksums() {
    functional(Profile::Bare);
}

fn functional(profile: Profile) {
    let r = rig_with(profile, 0, Duration::from_secs(2), Faults::new());
    let d = &r.driver;
    let info = d.read.invoke(R::Info, Value::Null).unwrap().json().unwrap();
    assert_eq!(info["type"], "serial");
    assert_eq!(info["writable"], true);
    let caps = d.capabilities(&info);
    for op in [
        "files.write",
        "files.create",
        "files.append",
        "files.install",
        "files.chmod",
    ] {
        assert_eq!(caps["operations"][op]["supported"], true, "{op}");
    }
    assert_eq!(staging_dirs(&r.dir).len(), 1, "one private staging dir");

    // Small text create, then the editor save path.
    let text = r.dir.join("note.txt");
    let path = text.to_str().unwrap();
    let created = d
        .write
        .invoke(W::Create, json!({"path":path,"content":"hello\n"}))
        .unwrap();
    assert_eq!(fs::read(&text).unwrap(), b"hello\n");
    let content: String = (0..400)
        .map(|i| format!("第 {i} 行 'quote' \"dq\" $HOME `x` \\ :\n"))
        .collect();
    let saved = d
        .write
        .invoke(
            W::Save,
            json!({"path":path,"content":content,"version":created["version"]}),
        )
        .unwrap();
    assert_eq!(fs::read_to_string(&text).unwrap(), content);
    assert_eq!(saved["content"], content);

    // 64 KiB binary write and read-back.
    let data = random_bytes(&r.faults, 64 * 1024);
    let bin = r.dir.join("blob.bin");
    let started = Instant::now();
    write_binary(d, bin.to_str().unwrap(), &data).unwrap();
    let up = started.elapsed();
    assert_eq!(fs::read(&bin).unwrap(), data);
    let started = Instant::now();
    assert_eq!(
        read_binary(d, bin.to_str().unwrap(), data.len()).unwrap(),
        data
    );
    eprintln!(
        "unthrottled 64 KiB: write {up:?}, read {:?}",
        started.elapsed()
    );

    // Every byte value through the driver's binary write/read operations.
    let every: Vec<u8> = (0..=255u8).collect();
    let all_path = r.dir.join("all256.bin");
    write_binary(d, all_path.to_str().unwrap(), &every).unwrap();
    assert_eq!(fs::read(&all_path).unwrap(), every);
    assert_eq!(
        read_binary(d, all_path.to_str().unwrap(), 256).unwrap(),
        every
    );

    // chmod through the operation layer.
    let stat = d.read.invoke(R::Stat, json!(path)).unwrap().json().unwrap();
    d.write
        .invoke(
            W::Chmod,
            json!({"path":path,"mode":"751","signature":stat["signature"]}),
        )
        .unwrap();
    assert_eq!(
        fs::metadata(&text).unwrap().permissions().mode() & 0o777,
        0o751
    );

    // Commands far beyond the old 3000-byte line limit.
    let filler = "x".repeat(5000);
    let result = d
        .write
        .invoke(
            W::Run,
            json!({"command":format!("printf '%s' '{filler}' | wc -c; echo err >&2; exit 3"),"cwd":r.dir}),
        )
        .unwrap();
    assert_eq!(result["code"], 3);
    let out = result["stdout"].as_str().unwrap();
    assert!(out.contains("5000") && out.contains("err"), "{out}");
    let long = format!("v='{}'; printf '%s' \"${{#v}}\"", "y".repeat(20000));
    let raw = r.transport.exec(&long, ExecOptions::default()).unwrap();
    assert_eq!(raw.stdout, b"20000");

    // stdin with every byte value through raw exec.
    let all: Vec<u8> = (0..=255u8).cycle().take(3000).collect();
    let echoed = r
        .transport
        .exec(
            "cat",
            ExecOptions {
                input: all.clone(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(echoed.stdout, all);

    // Folder transfer from the local Mac driver into the serial device.
    let source = r.dir.join("src");
    fs::create_dir(&source).unwrap();
    let big = random_bytes(
        &r.faults,
        if matches!(profile, Profile::Full) {
            300 * 1024
        } else {
            40 * 1024
        },
    );
    fs::write(source.join("big.bin"), &big).unwrap();
    fs::write(source.join("small.txt"), "small").unwrap();
    let dest = r.dir.join("dest");
    fs::create_dir(&dest).unwrap();
    let local = Driver::macos().unwrap();
    local.read.invoke(R::Info, Value::Null).unwrap();
    let started = Instant::now();
    transfer(
        &local,
        d,
        &TransferOptions {
            paths: vec![source.to_str().unwrap().into()],
            directory: dest.to_str().unwrap().into(),
            conflict: "error".into(),
            cut: false,
        },
        false,
        &|| Ok(()),
        &|_| {},
    )
    .unwrap();
    eprintln!(
        "unthrottled transfer of 300 KiB folder: {:?}",
        started.elapsed()
    );
    assert_eq!(fs::read(dest.join("src/big.bin")).unwrap(), big);
    assert_eq!(fs::read(dest.join("src/small.txt")).unwrap(), b"small");

    // Leaving GUI mode removes staging; re-entering works again.
    r.transport.gui_mode(false).unwrap();
    assert!(staging_dirs(&r.dir).is_empty(), "staging removed");
    r.transport.gui_mode(true).unwrap();
    let again = r
        .transport
        .exec("echo again", ExecOptions::default())
        .unwrap();
    assert_eq!(again.stdout, b"again\n");
    eprintln!(
        "{profile:?}: recovered errors: {}",
        r.transport.recovered_errors()
    );
}

fn throughput(profile: Profile, baud: u32, size: usize) {
    let r = rig_with(profile, baud, Duration::from_secs(1), Faults::new());
    let d = &r.driver;
    let data = random_bytes(&r.faults, size);
    let bin = r.dir.join("rate.bin");
    let started = Instant::now();
    write_binary(d, bin.to_str().unwrap(), &data).unwrap();
    let up = started.elapsed();
    assert_eq!(fs::read(&bin).unwrap(), data);
    let started = Instant::now();
    assert_eq!(read_binary(d, bin.to_str().unwrap(), size).unwrap(), data);
    let down = started.elapsed();
    let started = Instant::now();
    let small = r.transport.exec("echo ok", ExecOptions::default()).unwrap();
    assert_eq!(small.stdout, b"ok\n");
    let rtt = started.elapsed();
    eprintln!(
        "{profile:?} {baud} baud, {size} bytes: write {up:?} ({:.0} B/s incl. create), read {down:?} ({:.0} B/s), small command {rtt:?}, line max {} B/s",
        size as f64 / up.as_secs_f64(),
        size as f64 / down.as_secs_f64(),
        baud / 10
    );
}

#[test]
fn serial_throughput_at_115200_baud() {
    throughput(Profile::Full, 115200, 16 * 1024);
}

#[test]
fn serial_throughput_at_115200_baud_openwrt_toolset() {
    throughput(Profile::OpenWrt, 115200, 8 * 1024);
}

#[test]
fn serial_throughput_at_9600_baud() {
    throughput(Profile::Full, 9600, 2048);
}

#[test]
fn serial_faults_full_toolset() {
    faults_case(Profile::Full);
}
#[test]
fn serial_faults_openwrt_toolset() {
    faults_case(Profile::OpenWrt);
}
#[test]
fn serial_faults_bare_toolset() {
    faults_case(Profile::Bare);
}

fn faults_case(profile: Profile) {
    let faults = Faults::new();
    // Without a checksum tool every reply is long (echoed hex) and must be
    // read twice, so 100 ppm per byte exhausts retries now and then (the
    // failure is reported, never silent). Use a lower rate for that profile.
    let (rate, noise) = if matches!(profile, Profile::Bare) {
        (30, 50)
    } else {
        (100, 150)
    };
    faults.rx_noise.store(noise, Ordering::SeqCst);
    // 1.5 s latency: the suite runs many shells in parallel, and a loaded
    // machine must not turn slow replies into consecutive timeouts.
    let r = rig_with(profile, 0, Duration::from_millis(1500), faults.clone());
    let d = &r.driver;
    for (level, slot) in [
        (rate, &faults.tx_corrupt),
        (rate, &faults.tx_drop),
        (rate, &faults.rx_corrupt),
        (rate, &faults.rx_drop),
    ] {
        slot.store(level, Ordering::SeqCst);
    }
    let text = r.dir.join("edit.txt");
    let path = text.to_str().unwrap().to_string();
    fs::write(&text, "initial\n").unwrap();
    let (mut ok, mut failed) = (0, 0);
    let started = Instant::now();
    // Without a checksum tool every byte is read back, which is slow; fewer
    // rounds keep the suite within a few minutes.
    let rounds = if matches!(profile, Profile::Bare) {
        4
    } else {
        8
    };
    for i in 0..rounds {
        if !r.transport.connected() {
            break;
        }
        eprintln!(
            "{profile:?} iteration {i}: {:?}, {} faults injected, {} recovered",
            started.elapsed(),
            faults.injected.load(Ordering::Relaxed),
            r.transport.recovered_errors()
        );
        // Editor save: destination holds exactly the old or the new bytes.
        let old = fs::read_to_string(&text).unwrap();
        let new: String = (0..(30 + i * 20))
            .map(|n| format!("iteration {i} line {n} {}\n", faults.rand()))
            .collect();
        let outcome = d
            .read
            .invoke(R::Read, json!(path))
            .and_then(|o| o.json())
            .and_then(|current| {
                assert_eq!(current["content"], old, "read returned wrong data");
                d.write.invoke(
                    W::Save,
                    json!({"path":path,"content":new,"version":current["version"]}),
                )
            });
        let disk = fs::read_to_string(&text).unwrap();
        match outcome {
            Ok(v) => {
                assert_eq!(disk, new, "save reported success with wrong bytes");
                assert_eq!(v["content"], new);
                ok += 1;
            }
            Err(e) => {
                assert!(disk == old || disk == new, "partial destination after: {e}");
                eprintln!("iteration {i} save reported: {e}");
                failed += 1;
            }
        }
        // Binary write + read-back on a fresh file.
        let data = random_bytes(&faults, 3000 + i * 500);
        let bin = r.dir.join(format!("bin{i}"));
        match write_binary(d, bin.to_str().unwrap(), &data) {
            Ok(()) => {
                assert_eq!(
                    fs::read(&bin).unwrap(),
                    data,
                    "write reported success with wrong bytes"
                );
                ok += 1;
            }
            Err(e) => {
                let disk = fs::read(&bin).unwrap_or_default();
                assert!(disk.is_empty() || disk == data, "partial binary after: {e}");
                eprintln!("iteration {i} binary write reported: {e}");
                failed += 1;
            }
        }
        if bin.exists() {
            let disk = fs::read(&bin).unwrap();
            match read_binary(d, bin.to_str().unwrap(), disk.len()) {
                Ok(back) => {
                    assert_eq!(back, disk, "read reported success with wrong bytes");
                    ok += 1;
                }
                Err(e) => {
                    eprintln!("iteration {i} binary read reported: {e}");
                    failed += 1;
                }
            }
        }
        // Exit status and output stay exact.
        let token = format!("token-{i}-{}", faults.rand());
        match d.write.invoke(
            W::Run,
            json!({"command":format!("printf %s {token}; exit 7"),"cwd":r.dir}),
        ) {
            Ok(v) => {
                assert_eq!(v["stdout"], token);
                assert_eq!(v["code"], 7);
                ok += 1;
            }
            Err(e) => {
                eprintln!("iteration {i} run reported: {e}");
                failed += 1;
            }
        }
    }
    eprintln!(
        "{profile:?} faults: {} injected, {} recovered errors, {ok} ok, {failed} reported failures, connected={}, {:?}",
        faults.injected.load(Ordering::Relaxed),
        r.transport.recovered_errors(),
        r.transport.connected(),
        started.elapsed()
    );
    assert!(faults.injected.load(Ordering::Relaxed) > 20);
    assert!(ok >= rounds * 3, "too few successful operations");
    assert!(
        r.transport.connected(),
        "faults at this rate must be recovered without disconnecting"
    );
}

#[test]
fn serial_lost_run_ack_full_toolset() {
    lost_ack(Profile::Full);
}
#[test]
fn serial_lost_run_ack_bare_toolset() {
    lost_ack(Profile::Bare);
}

fn lost_ack(profile: Profile) {
    let faults = Faults::new();
    let r = rig_with(profile, 0, Duration::from_millis(700), faults.clone());
    let counter = r.dir.join("counter");
    let cmd = format!("echo x >> {}; echo hi", counter.display());
    // Both the "started" and the final status frame of the run are lost: the
    // host must learn the outcome from the status file, without re-running.
    faults.drop_b.store(1, Ordering::SeqCst);
    faults.drop_s.store(1, Ordering::SeqCst);
    let out = r.transport.exec(&cmd, ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"hi\n");
    assert_eq!(fs::read_to_string(&counter).unwrap(), "x\n");
    // Only the final status frame is lost.
    faults.drop_s.store(1, Ordering::SeqCst);
    let out = r.transport.exec(&cmd, ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"hi\n");
    assert_eq!(fs::read_to_string(&counter).unwrap(), "x\nx\n");
    // The run request itself is lost: the status says it never ran, so the
    // host sends it again; it still runs exactly once.
    faults.drop_guarded.store(true, Ordering::SeqCst);
    let out = r.transport.exec(&cmd, ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"hi\n");
    assert_eq!(fs::read_to_string(&counter).unwrap(), "x\nx\nx\n");
    assert!(r.transport.connected());
}

#[test]
fn serial_command_timeout_interrupts_and_keeps_session() {
    let r = rig(0, Duration::from_millis(700), Faults::new());
    let started = Instant::now();
    let error = r
        .transport
        .exec(
            "sleep 30",
            ExecOptions {
                timeout: Duration::from_secs(2),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(error, "Serial 命令逾時，已中斷命令");
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(r.transport.connected());
    let out = r
        .transport
        .exec("echo alive", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"alive\n");
}

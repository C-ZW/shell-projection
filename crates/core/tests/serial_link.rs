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
        ExecOptions, FdLink, SerialConfig, SerialLink, SerialTransport, Transport, TransportEvent,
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
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

type WriteHook = (fn(&[u8]) -> bool, Box<dyn FnOnce() + Send>);

/// Frame start and end markers of the serial protocol.
const RS: u8 = 0x1e;
const US: u8 = 0x1f;
/// What the transport types to check that the target still reads.
const PING: &[u8] = b"\r";
/// The test shell (macOS `/bin/sh`, bash 3.2, with job control as on a
/// console) prints `sh: child setpgid (<pid> to <pid>): Operation not
/// permitted` when a child it starts exits before the shell has set the
/// child's process group. Whether it does depends on scheduling, and the
/// message lands wherever the shell's output is, a frame included, which
/// damages that frame (see `TestLink::setpgid`).
const SETPGID: &[u8] = b"child setpgid (";
/// The whole start of that message.
const SETPGID_LINE: &[u8] = b"sh: child setpgid (";
/// An injected noise line (a kernel message and a terminal query).
const NOISE: &[u8] = b"\r\n[  42.123456] usb 1-1: noise line between frames\r\n\x1b[6n";

/// Positions inside and after a checksum of uploaded content (see
/// `Faults::hit_number`): `(a, NUMBER)` is the number, `(a, NUMBER + 1)`
/// the byte after it, and so on.
const NUMBER: u64 = 1 << 40;
/// The most digits such a checksum has (`cksum` prints a 32-bit value).
const NUMBER_DIGITS: u64 = 10;
/// What precedes the checksum the host compares with an upload's.
const NUMBER_AFTER: &[u8] = b"[ $1 = ";

/// Where a byte sits, for the fault plan. A fault decision depends on the
/// seed, the stream, the position `(a, b)` in it and the kind of fault, and
/// on nothing else (see `Faults::draw`): no generator state is consumed, so
/// a byte's decision does not depend on what came before it. Positions are
/// counted on the bytes before any fault, in units that stay the same
/// whenever the target sends the same frames and the host the same lines,
/// however the rest of the traffic is timed.
///
/// One value in those frames and lines is not the same in every run: the
/// checksum of an uploaded piece of script, which contains the transport's
/// random session id. The target reports it in `A` and `F` frames (the last
/// field) and the host compares it in a line (after `NUMBER_AFTER`). It has
/// 10 digits in most runs and fewer in some, so it is one position,
/// `NUMBER`, and the bytes after it count from there (see
/// `Faults::hit_number`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    /// Host bytes other than pings: (line number, offset in the line). A
    /// line ends with CR.
    Line,
    /// A lone CR typed at the start of a line (`PING`): (ping number, 0).
    /// The transport pings after 500 ms of silence, so how many pings there
    /// are depends on timing; they get their own numbers so that the line
    /// positions do not.
    Ping,
    /// Target bytes from a start marker through its end marker: (frame
    /// number, offset in the frame).
    Frame,
    /// Other target bytes (prompts, echo, continuation prompts, answers to
    /// pings, a stray end marker): (frames started before, offset since the
    /// last frame). Their order and number depend on timing: the shell's
    /// echo and its continuation prompt arrive in either order, and every
    /// ping adds an answer.
    Chatter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Drop,
    Corrupt,
    Noise,
    /// Which bit a corruption flips (a draw, not a fault).
    Bit,
}

/// What the replay check compares (see `serial_fault_seed_replays_the_same_faults`).
#[derive(Clone, Debug, Default)]
struct FaultTrace {
    /// Every injected fault: stream, position, kind.
    faults: Vec<(Stream, u64, u64, Kind)>,
    /// Kind and tag of every frame the target sent (the transport's random
    /// session id masked, see `mask_header_id`).
    headers: Vec<Vec<u8>>,
    /// Frames started and lines completed at the first event whose effect on
    /// the transport depends on timing (see `Faults::leak`).
    leak: Option<(u64, u64)>,
}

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
    /// Drop the next join of a staged upload written by the host.
    drop_join: AtomicBool,
    /// Damage the next join of a staged upload so that its loop never ends:
    /// `i=$((i+1))` becomes `i=$((i+0))` (one flipped bit), and the target
    /// appends and prints `PROGRESS` without end.
    endless_join: AtomicBool,
    /// Damage the next download request so that its `dd` becomes `ed`
    /// (one flipped bit, as seed 0x18ee0a0ce6cc7d48 did in the fault
    /// rounds): the target starts the line editor, which ignores Ctrl-C
    /// and reads the console.
    dd_to_ed: AtomicBool,
    /// Damage the next N target frames of this kind (inserts ESC after the
    /// kind byte, so the frame no longer parses).
    mangle_kind: AtomicU8,
    mangle_count: AtomicU32,
    /// Turn the kind byte of the next N target frames of kind `retype_from`
    /// into `retype_to` (line noise on the kind, which no checksum covers).
    retype_from: AtomicU8,
    retype_to: AtomicU8,
    retype_count: AtomicU32,
    /// Resync probe lines and interrupts (Ctrl-C, Ctrl-U) written by the host.
    probes: AtomicU32,
    /// Every byte the host wrote (pings, console input and protocol lines).
    tx_bytes: AtomicU64,
    /// One-shot hook: runs before the first host write that `matches`.
    on_write: Mutex<Option<WriteHook>>,
    injected: AtomicU64,
    seed: u64,
    /// Derived from the seed; keys every fault decision (see `draw`).
    key: u64,
    /// Test data (payloads, tokens), a stream of its own.
    data_rng: Mutex<u64>,
    /// For seeded fault-injection runs: a fault that hits a random name has
    /// the same effect in every run of the seed. A flipped bit of a random
    /// letter would make a different character each run (a letter in one, a
    /// shell operator in another). The rig's directory gets a name derived
    /// from the seed. The transport's session id (8 random lowercase
    /// letters in every tag, staging name and here-document delimiter, also
    /// inside uploads, where the rig cannot replace it) is kept, and a
    /// corruption of one of its letters flips a bit that makes the same
    /// class of character whatever the letter was: bit 5 (another letter)
    /// on the way to the target, bit 5 or bit 7 (a byte that is not ASCII)
    /// in a frame (tag or staging path) on the way back. (Uploads that carry
    /// the id are handled whether or not names are pinned: see
    /// `corrupt_base64`.)
    pinned: bool,
    trace: Mutex<FaultTrace>,
    /// Keep the raw log of a passing rig too (its temporary file is then
    /// left in `kept_log` for the test to remove or report).
    keep_log: AtomicBool,
    kept_log: Mutex<Option<PathBuf>>,
}

/// Environment variable that sets the seed of a fault-injection run: every
/// test prints the seed it uses at start (`fault seed: 0x...`). What a seed
/// reproduces is described in docs/testing.md.
const SEED_VAR: &str = "SP_FAULT_SEED";

/// SplitMix64 step: advances `x` and returns the next output.
fn splitmix(x: &mut u64) -> u64 {
    *x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Stateless hash of `x` (one SplitMix64 output).
fn mix(x: u64) -> u64 {
    let mut s = x;
    splitmix(&mut s)
}

fn xorshift(state: &Mutex<u64>) -> u64 {
    let mut s = state.lock().unwrap();
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

fn seed_from_env() -> u64 {
    match std::env::var(SEED_VAR) {
        Ok(text) => {
            let text = text.trim();
            match text.strip_prefix("0x") {
                Some(hex) => u64::from_str_radix(hex, 16),
                None => text.parse(),
            }
            .unwrap_or_else(|_| panic!("{SEED_VAR}={text} is not a number"))
        }
        Err(_) => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64,
    }
}

impl Faults {
    /// Seeded from `SP_FAULT_SEED` (decimal or `0x` hex) if set, else from
    /// the clock. The seed is printed.
    fn new() -> Arc<Self> {
        Self::with_seed(seed_from_env(), false)
    }
    /// For seeded fault-injection runs: like `new`, with `pinned` names.
    fn new_pinned() -> Arc<Self> {
        Self::with_seed(seed_from_env(), true)
    }
    fn with_seed(seed: u64, pinned: bool) -> Arc<Self> {
        eprintln!(
            "fault seed: {seed:#x} (replay with {SEED_VAR}={seed:#x}; thread {:?})",
            std::thread::current().name().unwrap_or("?")
        );
        let mut mix = seed;
        let key = splitmix(&mut mix);
        // xorshift must not start at zero.
        let data = splitmix(&mut mix) | 1;
        Arc::new(Self {
            seed,
            key,
            data_rng: Mutex::new(data),
            pinned,
            ..Self::default()
        })
    }
    /// Test data (payloads, tokens).
    fn rand(&self) -> u64 {
        xorshift(&self.data_rng)
    }
    /// The draw for `kind` at position `(a, b)` of `stream`: a function of
    /// these and the seed only.
    fn draw(&self, stream: Stream, a: u64, b: u64, kind: Kind) -> u64 {
        let h = mix(self.key ^ ((stream as u64) << 8 | kind as u64));
        mix(mix(h ^ a) ^ b)
    }
    fn hit(&self, stream: Stream, a: u64, b: u64, kind: Kind, ppm: &AtomicU32) -> bool {
        let p = ppm.load(Ordering::Relaxed);
        p > 0 && self.draw(stream, a, b, kind) % 1_000_000 < p as u64
    }
    /// A checksum whose length differs between runs (see `Stream`), at
    /// `(stream, a, NUMBER)`: whether `kind` hits it, and which of its `len`
    /// digits. One decision for the whole number, at the rate of its longest
    /// form (`NUMBER_DIGITS` bytes), so that it is hit in the same runs
    /// whatever its length, and at least as often as byte by byte.
    fn hit_number(
        &self,
        stream: Stream,
        a: u64,
        len: usize,
        kind: Kind,
        ppm: &AtomicU32,
    ) -> Option<usize> {
        let p = ppm.load(Ordering::Relaxed) as u64 * NUMBER_DIGITS;
        (len > 0 && p > 0 && self.draw(stream, a, NUMBER, kind) % 1_000_000 < p)
            .then(|| (self.draw(stream, a, NUMBER + 1, kind) % len as u64) as usize)
    }
    /// `len` characters from `alphabet` for the name `salt`.
    fn name(&self, salt: &[u8], len: usize, alphabet: &[u8]) -> Vec<u8> {
        let base = salt
            .iter()
            .fold(mix(self.key ^ 0x6e61_6d65), |h, b| mix(h ^ *b as u64));
        (0..len as u64)
            .map(|i| alphabet[(mix(base ^ i) % alphabet.len() as u64) as usize])
            .collect()
    }
    /// The rig's directory: with `pinned`, its name is derived from the
    /// seed and the test (several tests run with one seed at a time).
    fn tempdir(&self) -> tempfile::TempDir {
        if !self.pinned {
            return tempfile::tempdir().unwrap();
        }
        let test = std::thread::current().name().unwrap_or("rig").to_string();
        let name = format!(
            ".tmp{}",
            String::from_utf8(self.name(
                test.as_bytes(),
                6,
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"
            ))
            .unwrap()
        );
        tempfile::Builder::new()
            .prefix(&name)
            .rand_bytes(0)
            .tempdir()
            .unwrap_or_else(|e| {
                eprintln!("pinned directory {name}: {e}; using a random name, so this run is not a replay of the seed");
                tempfile::tempdir().unwrap()
            })
    }
    fn record(&self, stream: Stream, a: u64, b: u64, kind: Kind) {
        self.injected.fetch_add(1, Ordering::Relaxed);
        self.trace.lock().unwrap().faults.push((stream, a, b, kind));
    }
    /// An event whose effect on the transport depends on timing, so that
    /// from here on two runs of a seed may differ:
    /// - a fault that hit a ping (how many there are depends on timing);
    /// - a fault that hit a stray end marker or turned a byte into a marker
    ///   outside a well-formed frame (where it lands depends on the order of
    ///   the chatter around it); the transport counts a stray marker as a
    ///   damaged frame and may retry at once. Recorded conservatively: a
    ///   marker made inside a frame counts too;
    /// - the test shell's own `child setpgid (...): Operation not permitted`
    ///   where it can change what the transport does (see
    ///   `TestLink::setpgid`).
    fn leak(&self, frames: u64, lines: u64) {
        self.trace
            .lock()
            .unwrap()
            .leak
            .get_or_insert((frames, lines));
    }
}

/// Raw byte log of one test link: every byte the target received (after
/// injected faults) and sent (before them), with timestamps, and every
/// injected fault (lines starting with `!`). It is always written: to
/// `SP_SERIAL_RAWLOG=<dir>` if set (kept), else to a temporary file that
/// `Rig::drop` removes when the test passes and keeps, printing where it is
/// and its last lines, when it fails.
struct RawLog {
    out: io::BufWriter<fs::File>,
    temp: Option<tempfile::NamedTempFile>,
    path: PathBuf,
    start: Instant,
    /// Bytes written, and how many there were when the test failed.
    written: usize,
    failed_at: Option<usize>,
}
impl RawLog {
    fn new() -> Self {
        let test = std::thread::current()
            .name()
            .unwrap_or("rig")
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_");
        let start = Instant::now();
        if let Some(dir) = std::env::var_os("SP_SERIAL_RAWLOG") {
            // One file per link, also when a test builds several.
            for n in 1.. {
                let suffix = if n == 1 {
                    String::new()
                } else {
                    format!("-{n}")
                };
                let path =
                    Path::new(&dir).join(format!("{test}-{}{suffix}.log", std::process::id()));
                match fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                {
                    Ok(file) => {
                        return Self {
                            out: io::BufWriter::new(file),
                            temp: None,
                            path,
                            start,
                            written: 0,
                            failed_at: None,
                        };
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("SP_SERIAL_RAWLOG {}: {e}", path.display()),
                }
            }
        }
        let temp = tempfile::Builder::new()
            .prefix(&format!("sp-serial-rawlog-{test}-"))
            .suffix(".log")
            .tempfile()
            .unwrap();
        Self {
            out: io::BufWriter::new(temp.as_file().try_clone().unwrap()),
            path: temp.path().to_path_buf(),
            temp: Some(temp),
            start,
            written: 0,
            failed_at: None,
        }
    }
    fn line(&mut self, dir: &str, text: &dyn std::fmt::Display) {
        let line = format!("{:.3} {dir} {text}\n", self.start.elapsed().as_secs_f64());
        let _ = io::Write::write_all(&mut self.out, line.as_bytes());
        self.written += line.len();
    }
    /// The test failed: what follows is the rig shutting the link down.
    fn mark_failure(&mut self) {
        if self.failed_at.is_none() {
            self.line(
                "!",
                &"the test failed here; the rest is the rig closing the link",
            );
            self.failed_at = Some(self.written);
        }
    }
    /// End of the rig: remove the temporary log of a passing test (or with
    /// `keep`, keep it and return its path); for a failing one keep it and
    /// print where it is, the seed, and the last lines before the failure.
    fn finish(&mut self, failed: bool, keep: bool, seed: u64) -> Option<PathBuf> {
        let _ = io::Write::flush(&mut self.out);
        if !failed {
            let temp = self.temp.take()?;
            if keep {
                return temp.keep().ok().map(|(_, path)| path);
            }
            let _ = temp.close();
            return None;
        }
        if let Some(temp) = self.temp.take() {
            match temp.keep() {
                Ok((_, path)) => self.path = path,
                Err(e) => eprintln!("could not keep the raw log: {e}"),
            }
        }
        const LINES: usize = 40;
        const WIDTH: usize = 240;
        let data = fs::read(&self.path).unwrap_or_default();
        let end = self.failed_at.unwrap_or(data.len()).min(data.len());
        let text = String::from_utf8_lossy(&data[end.saturating_sub(64 * 1024)..end]);
        let lines: Vec<&str> = text.lines().collect();
        let tail: Vec<String> = lines[lines.len().saturating_sub(LINES)..]
            .iter()
            .map(|l| match l.char_indices().nth(WIDTH) {
                Some((at, _)) => format!("{}...", &l[..at]),
                None => l.to_string(),
            })
            .collect();
        eprintln!(
            "serial raw log of this link kept at {} ({} bytes); fault seed {seed:#x} \
             (rerun with {SEED_VAR}={seed:#x}; docs/testing.md says what that reproduces); \
             the last {} lines before the failure (`>` to the target after faults, \
             `<` from the target before faults, `!` injected faults):\n{}",
            self.path.display(),
            data.len(),
            tail.len(),
            tail.join("\n")
        );
        None
    }
}

/// Whether the last bytes in `recent` (the latest in the low byte) are
/// `pattern` (at most 16 bytes).
fn recent_ends_with(recent: u128, pattern: &[u8]) -> bool {
    let bits = pattern.len() as u32 * 8;
    let want = pattern.iter().fold(0u128, |v, b| v << 8 | *b as u128);
    let mask = u128::MAX.checked_shr(128 - bits).unwrap_or(0);
    recent & mask == want
}

#[test]
fn rig_recent_bytes_match_patterns() {
    let feed = |text: &[u8]| text.iter().fold(0u128, |v, b| v << 8 | *b as u128);
    let shell = feed(b"\x1eDabc1:0:1:sh: child setpgid (");
    assert!(recent_ends_with(shell, SETPGID));
    assert!(!recent_ends_with(shell, b"-serial-"));
    let path = feed(b"/T/.tmpAbc123/.shell-projection-serial-");
    assert!(recent_ends_with(path, b"-serial-"));
    assert!(!recent_ends_with(path, SETPGID));
    assert!(!recent_ends_with(
        feed(b"child setpgid ("),
        b"xchild setpgid ("
    ));
}

/// Another digit than `digit`, picked by `draw`: a corrupted checksum digit
/// is still a digit, so the checksum is wrong in the same way whichever
/// digit was hit.
fn other_digit(digit: u8, draw: u64) -> u8 {
    b'0' + ((digit - b'0') as u64 + 1 + draw % 9) as u8 % 10
}

#[test]
fn rig_checksum_faults_do_not_depend_on_its_length() {
    for digit in b'0'..=b'9' {
        for draw in 0..9 {
            let v = other_digit(digit, draw);
            assert!(v.is_ascii_digit() && v != digit);
        }
    }
    let f = Faults::with_seed(1, true);
    f.rx_drop.store(50_000, Ordering::Relaxed);
    let mut hits = 0;
    for frame in 0..200 {
        let ten = f.hit_number(Stream::Frame, frame, 10, Kind::Drop, &f.rx_drop);
        for len in 1..10 {
            let short = f.hit_number(Stream::Frame, frame, len, Kind::Drop, &f.rx_drop);
            assert_eq!(ten.is_some(), short.is_some());
            assert!(short.is_none_or(|i| i < len));
        }
        hits += usize::from(ten.is_some());
    }
    // 10 digits at 5 % each: about half the numbers.
    assert!((60..140).contains(&hits), "{hits}");
}

/// What a host byte is, for the corruption it gets (see `TestLink::tx_fault`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TxClass {
    /// Any bit but bit 7 may flip.
    Plain,
    /// A letter of the transport's session id (see `Faults::pinned`).
    IdLetter,
    /// A character of a base64 here-document body (see `corrupt_base64`).
    Base64,
}

/// The base64 alphabet, in the order of the values it encodes.
const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/// A host line holding both of these starts a base64 here-document (the
/// transport's upload writer); its body lines follow, up to a line that is
/// only the delimiter.
const BASE64_WRITER: &[u8] = b"base64 -d>";
const HEREDOC_START: &[u8] = br"<<\:";
const HEREDOC_END_LINE: &[u8] = b":";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// A corrupted character of a base64 here-document body, picked by `draw`.
///
/// The content of some uploads differs between runs: a script carries the
/// transport's session id and a checksum of another such script, whose
/// length (9 or 10 digits) moves every later byte, so the same position
/// holds a different character in each run. A flipped bit then makes a
/// character of the alphabet in one run and something else in another
/// (`y` to `{`, `X` to `Z`), and the decoder fails in one run only: the
/// write status in the target's reply differs, and so does what the
/// transport does next (a staging probe or a plain retry). The macOS
/// decoder (`base64 -d`) counts alphabet characters to find whole groups of
/// four, decodes those and drops a partial group at the end, and fails when
/// a group holds a character outside the alphabet or a padded group has
/// bits left over; so whether a damaged body decodes depends on the
/// positions and on whether the damaged character is in the alphabet, and,
/// before padding, on its low bits.
///
/// So the class of the result depends on `draw` alone: either `.`, outside
/// the alphabet whatever the character was, or the character whose value
/// differs in bit 4 or 5 (the low bits stay, so padding stays valid). The
/// decoded content is wrong either way, as with any corruption.
fn corrupt_base64(byte: u8, draw: u64) -> u8 {
    let value = BASE64
        .iter()
        .position(|&c| c == byte)
        .expect("a base64 character");
    if draw.is_multiple_of(2) {
        b'.'
    } else {
        BASE64[value ^ (0x10 << (draw >> 1 & 1))]
    }
}

#[test]
fn rig_base64_faults_do_not_depend_on_the_character() {
    for draw in 0..64 {
        let valid = draw % 2 == 1;
        for (value, &c) in BASE64.iter().enumerate() {
            let v = corrupt_base64(c, draw);
            assert_ne!(v, c);
            assert_eq!(BASE64.contains(&v), valid, "{c} {draw}");
            if valid {
                let w = BASE64.iter().position(|&x| x == v).unwrap();
                assert_eq!(w & 0xf, value & 0xf);
            }
        }
    }
    // The decoder the test shell uses: at a given position, every character
    // that may be there decodes or fails the same way once corrupted.
    let decodes = |line: &[u8]| -> bool {
        let mut child = Command::new("/usr/bin/base64")
            .arg("-d")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        io::Write::write_all(child.stdin.as_mut().unwrap(), &[line, b"\n"].concat()).unwrap();
        child.wait().unwrap().success()
    };
    let data: Vec<u8> = (0..225u64).map(|i| mix(i) as u8).collect();
    let whole = STANDARD.encode(&data).into_bytes();
    // One `=` of padding: the character before it has two low bits unused.
    let padded = STANDARD.encode(&data[..224]).into_bytes();
    let cases = [
        (&whole, 0, 0),
        (&whole, 150, 0),
        (&whole, 299, 0),
        (&padded, padded.len() - 2, 3),
    ];
    for (line, at, unused) in cases {
        for draw in 0..4 {
            let outcomes: Vec<bool> = BASE64
                .iter()
                .enumerate()
                .filter(|(value, _)| value & unused == 0)
                .map(|(_, &c)| {
                    let mut l = line.clone();
                    l[at] = corrupt_base64(c, draw);
                    decodes(&l)
                })
                .collect();
            assert!(
                outcomes.iter().all(|o| *o == outcomes[0]),
                "position {at}, draw {draw}: {outcomes:?}"
            );
        }
    }
}

/// The transport's session id in what the host writes (see `Faults::pinned`).
#[derive(Default)]
struct SessionId {
    /// Learned from the transport's first probe line.
    id: Option<[u8; 8]>,
    /// A written tail that may be the start of the id, held until the next
    /// write shows whether it is. The transport writes a line's pieces back
    /// to back, so this waits microseconds.
    hold: Vec<u8>,
    since: Option<Instant>,
}

/// Which bytes of `buf` are inside an occurrence of `id`, and where the last
/// occurrence ends (0 for none).
fn id_bytes(buf: &[u8], id: &[u8; 8]) -> (Vec<bool>, usize) {
    let mut mask = vec![false; buf.len()];
    let (mut at, mut end) = (0, 0);
    while at + 8 <= buf.len() {
        if buf[at..at + 8] == id[..] {
            mask[at..at + 8].fill(true);
            at += 8;
            end = at;
        } else {
            at += 1;
        }
    }
    (mask, end)
}

/// A frame header (kind and tag) with the transport's session id `id`
/// masked: each of its letters becomes `*`. The tag is what the host sent,
/// and a host fault may have damaged the id in it on the way (see
/// `Faults::pinned`): one letter dropped, or one letter with bit 5 flipped
/// (the only corruption the rig applies to an id letter towards the
/// target). Such an id is masked too, with what the fault left: seven `*`
/// for a dropped letter, `+` at the position of a flipped one. Both runs of
/// a seed then show the same header when they had the same fault at the
/// same position, whatever the random letters were, and anything else
/// about the header still shows.
fn mask_header_id(h: &[u8], id: &[u8; 8]) -> Vec<u8> {
    let (mask, end) = id_bytes(h, id);
    if end > 0 {
        return h
            .iter()
            .zip(mask)
            .map(|(b, m)| if m { b'*' } else { *b })
            .collect();
    }
    let splice = |at: usize, len: usize, with: Vec<u8>| {
        let mut out = h[..at].to_vec();
        out.extend(with);
        out.extend_from_slice(&h[at + len..]);
        out
    };
    // One letter flipped by bit 5.
    for at in 0..h.len().saturating_sub(7) {
        let w = &h[at..at + 8];
        let differ: Vec<usize> = (0..8).filter(|&j| w[j] != id[j]).collect();
        if let [j] = differ[..]
            && w[j] == id[j] ^ 0x20
        {
            let mut with = vec![b'*'; 8];
            with[j] = b'+';
            return splice(at, 8, with);
        }
    }
    // One letter dropped.
    for at in 0..h.len().saturating_sub(6) {
        let w = &h[at..at + 7];
        if (0..8).any(|k| w[..k] == id[..k] && w[k..] == id[k + 1..]) {
            return splice(at, 7, vec![b'*'; 7]);
        }
    }
    h.to_vec()
}

#[test]
fn rig_masks_the_session_id_in_headers() {
    let id = b"fwaefcdz";
    let mask = |h: &[u8]| String::from_utf8(mask_header_id(h, id)).unwrap();
    assert_eq!(mask(b"Dfwaefcdz253"), "D********253");
    // A letter dropped on the way to the target, wherever it was.
    assert_eq!(mask(b"Dfaefcdz253"), "D*******253");
    assert_eq!(mask(b"Dwaefcdz253"), "D*******253");
    assert_eq!(mask(b"Dfwaefcd253"), "D*******253");
    // A letter with bit 5 flipped.
    assert_eq!(mask(b"DfwaEfcdz253"), "D***+****253");
    // Anything else is left as it is: another id, a letter replaced by
    // something other than its bit-5 twin, two letters damaged.
    assert_eq!(mask(b"Duwtwxvcq253"), "Duwtwxvcq253");
    assert_eq!(mask(b"Dfwaexcdz253"), "Dfwaexcdz253");
    assert_eq!(mask(b"DfaEfcdz253"), "DfaEfcdz253");
    assert_eq!(mask(b"Dfwaef253"), "Dfwaef253");
    // The rest of the header still counts.
    assert_eq!(mask(b"Sfwaefcdz253"), "S********253");
    assert_eq!(mask(b"Dfaefcdz254"), "D*******254");
}

#[test]
fn rig_setpgid_message_leaks_only_where_it_can_matter() {
    let leaks = |pinged: bool, bytes: &[u8]| -> bool {
        let f = Faults::with_seed(1, true);
        let (master, _slave) = open_pty();
        let mut link = test_link(master, f.clone(), Arc::new(Mutex::new(RawLog::new())));
        link.tx_pinged = pinged;
        link.rx_filter(bytes);
        f.trace.lock().unwrap().leak.is_some()
    };
    let msg: &[u8] = b"sh: child setpgid (5 to 5): Operation not permitted\r\n";
    // Between frames after a typed line: output the transport ignores.
    assert!(!leaks(
        false,
        &[b"\x1eKabc1\x1fsh-3.2$ ", msg, b"\x1eDabc2:x\x1f"].concat()
    ));
    // While the answer to a ping is awaited.
    assert!(leaks(true, &[b"\x1eKabc1\x1fsh-3.2$ ", msg].concat()));
    // Inside a frame.
    assert!(leaks(false, &[b"\x1eDabc2:", msg, b"\x1f"].concat()));
    // A frame starting before its line ends.
    assert!(leaks(
        false,
        &[&msg[..30], b"\x1eDabc2:x\x1f", &msg[30..]].concat()
    ));
    // Its `sh: ` inside the frame before it.
    assert!(leaks(false, &[b"\x1eDabc2:sh: \x1f", &msg[4..]].concat()));
}

/// Length of the longest proper prefix of `id` that `buf` ends with, after
/// `after`.
fn id_prefix_at_end(buf: &[u8], id: &[u8; 8], after: usize) -> usize {
    (1..8)
        .rev()
        .find(|k| buf.len() >= after + k && buf.ends_with(&id[..*k]))
        .unwrap_or(0)
}

struct TestLink {
    inner: FdLink,
    faults: Arc<Faults>,
    backlog: VecDeque<u8>,
    tokens: f64,
    last: Instant,
    pending_rs: bool,
    dropping: bool,
    // A write of the guarded line or of a join is being discarded until a
    // piece that ends with this (the transport writes a line in several
    // pieces).
    dropping_tx: Option<&'static [u8]>,
    // The line written so far (since the last CR, before injected faults).
    // The transport writes a line in pieces of varying size; the hooks
    // below look at the whole line, not at one piece.
    line: Vec<u8>,
    // 1 right after a frame start byte (for `mangle_kind`).
    mangle: u8,
    /// Position of the next target byte (see `Stream`): frames started,
    /// whether inside one, offset in the frame or the chatter after it, and
    /// the header of the current frame while it is read.
    rx_frames: u64,
    in_frame: bool,
    rx_off: u64,
    header: Option<Vec<u8>>,
    /// The last 16 target bytes, and how many of the next ones are a
    /// session id in a staging path (after `-serial-`, see
    /// `Faults::pinned`).
    rx_recent: u128,
    rx_id_left: u8,
    /// The last target bytes since a line end or frame marker (at most
    /// 32), and whether a setpgid message is under way between frames (see
    /// `setpgid`).
    rx_segment: Vec<u8>,
    setpgid_open: bool,
    /// Whether the host's last write was a ping: the transport is waiting
    /// for its answer.
    tx_pinged: bool,
    /// Kind byte of the current frame, and the digits after a field
    /// separator in an `A` or `F` frame, held until the next byte shows
    /// whether they are its checksum (see `Stream`).
    rx_kind: u8,
    rx_digits: Vec<(u8, (Stream, u64, u64), bool)>,
    rx_digits_since: Option<Instant>,
    /// Position of the next host byte: lines completed, offset in the
    /// current line, pings typed.
    tx_lines: u64,
    tx_off: u64,
    pings: u64,
    /// The last 16 host bytes, and the digits of a checksum the host
    /// compares (after `NUMBER_AFTER`), held until it ends.
    tx_recent: u128,
    tx_number: Vec<u8>,
    tx_number_since: Option<Instant>,
    /// The current host line as the transport wrote it (before faults), and
    /// whether it is a line of a base64 here-document body (see
    /// `corrupt_base64`).
    tx_text: Vec<u8>,
    tx_base64: bool,
    sid: SessionId,
    rawlog: Arc<Mutex<RawLog>>,
}
impl TestLink {
    fn log(&mut self, dir: &str, data: &[u8]) {
        if !data.is_empty() {
            self.rawlog.lock().unwrap().line(dir, &data.escape_ascii());
        }
    }
    fn fault(&mut self, at: (Stream, u64, u64), kind: Kind, change: String) {
        let (stream, a, b) = at;
        self.faults.record(stream, a, b, kind);
        self.rawlog
            .lock()
            .unwrap()
            .line("!", &format_args!("{kind:?} {stream:?} {a}+{b} {change}"));
    }
    /// Learns the transport's session id from its first probe line.
    fn learn_session_id(&mut self) {
        const HEAD: &[u8] = br"printf \\036P%s:%s:%s\\037 ";
        if !self.faults.pinned || self.sid.id.is_some() {
            return;
        }
        let Some(at) = self.line.windows(HEAD.len()).position(|w| w == HEAD) else {
            return;
        };
        let tag = &self.line[at + HEAD.len()..];
        if tag.len() > 8 && tag[..8].iter().all(u8::is_ascii_lowercase) && tag[8].is_ascii_digit() {
            let mut id = [0u8; 8];
            id.copy_from_slice(&tag[..8]);
            self.sid.id = Some(id);
        }
    }
    /// Host bytes other than pings: line faults, the session id's letters
    /// marked (see `Faults::pinned`). A tail that may be the start of the
    /// id is held for the next write.
    fn tx_line(&mut self, data: &[u8]) -> Vec<u8> {
        let mut bytes = std::mem::take(&mut self.sid.hold);
        bytes.extend_from_slice(data);
        let mask = match self.sid.id {
            Some(id) => {
                let (mut mask, end) = id_bytes(&bytes, &id);
                let keep = id_prefix_at_end(&bytes, &id, end);
                self.sid.hold = bytes.split_off(bytes.len() - keep);
                mask.truncate(bytes.len());
                self.sid.since = (keep > 0).then(Instant::now);
                mask
            }
            None => vec![false; bytes.len()],
        };
        self.tx_bytes(&bytes, &mask)
    }
    fn tx_bytes(&mut self, bytes: &[u8], in_id: &[bool]) -> Vec<u8> {
        let f = self.faults.clone();
        let mut out = Vec::with_capacity(bytes.len());
        for (&byte, &in_id) in bytes.iter().zip(in_id) {
            let class = if in_id {
                TxClass::IdLetter
            } else if self.tx_base64 && BASE64.contains(&byte) {
                TxClass::Base64
            } else {
                TxClass::Plain
            };
            if byte == b'\r' {
                let text = std::mem::take(&mut self.tx_text);
                self.tx_base64 = if self.tx_base64 {
                    text != HEREDOC_END_LINE
                } else {
                    contains(&text, BASE64_WRITER) && contains(&text, HEREDOC_START)
                };
            } else {
                self.tx_text.push(byte);
            }
            // A checksum the host compares: held until it ends (see `Stream`).
            let starts = recent_ends_with(self.tx_recent, NUMBER_AFTER);
            self.tx_recent = self.tx_recent << 8 | byte as u128;
            if byte.is_ascii_digit() && (starts || !self.tx_number.is_empty()) {
                self.tx_number.push(byte);
                self.tx_number_since.get_or_insert_with(Instant::now);
                continue;
            }
            out.extend(self.tx_number_end());
            let at = (Stream::Line, self.tx_lines, self.tx_off);
            self.tx_off += 1;
            if byte == b'\r' {
                self.tx_lines += 1;
                self.tx_off = 0;
            }
            if let Some(b) = self.tx_fault(&f, at, byte, class) {
                out.push(b);
            }
        }
        out
    }
    /// The held checksum the host compares, with its faults (see
    /// `Faults::hit_number`); the bytes after it count from `NUMBER + 1`.
    fn tx_number_end(&mut self) -> Vec<u8> {
        if self.tx_number.is_empty() {
            return Vec::new();
        }
        let f = self.faults.clone();
        let digits = std::mem::take(&mut self.tx_number);
        self.tx_number_since = None;
        let (s, a, len) = (Stream::Line, self.tx_lines, digits.len());
        let at = (s, a, NUMBER);
        let drop = f.hit_number(s, a, len, Kind::Drop, &f.tx_drop);
        let corrupt = f.hit_number(s, a, len, Kind::Corrupt, &f.tx_corrupt);
        let mut out = Vec::with_capacity(len);
        for (i, &d) in digits.iter().enumerate() {
            if drop == Some(i) {
                self.fault(
                    at,
                    Kind::Drop,
                    format!("digit {i} of {len}: {:?}", d as char),
                );
                continue;
            }
            let mut v = d;
            if corrupt == Some(i) {
                v = other_digit(d, f.draw(s, a, NUMBER, Kind::Bit));
                self.fault(
                    at,
                    Kind::Corrupt,
                    format!("digit {i} of {len}: {:?}->{:?}", d as char, v as char),
                );
            }
            out.push(v);
        }
        self.tx_off = NUMBER + 1;
        out
    }
    /// Drop or corrupt one host byte at `at`; None if dropped.
    fn tx_fault(
        &mut self,
        f: &Faults,
        at: (Stream, u64, u64),
        byte: u8,
        class: TxClass,
    ) -> Option<u8> {
        let (s, a, b) = at;
        if f.hit(s, a, b, Kind::Drop, &f.tx_drop) {
            self.fault(at, Kind::Drop, format!("{:?}", byte as char));
            return None;
        }
        let mut v = byte;
        if f.hit(s, a, b, Kind::Corrupt, &f.tx_corrupt) {
            let draw = f.draw(s, a, b, Kind::Bit);
            v = match class {
                TxClass::Plain => byte ^ 1 << (draw % 7),
                TxClass::IdLetter => byte ^ 1 << 5,
                TxClass::Base64 => corrupt_base64(byte, draw),
            };
            // Line noise turning into VINTR would legitimately interrupt the
            // target; that is reported (not silent) but makes runs flaky.
            // Likewise VEOF (logs the shell out when stty is missing),
            // VSUSP and VQUIT: real hazards, documented, not recoverable.
            if matches!(v, 0x03 | 0x04 | 0x1a | 0x1c) {
                v = byte;
            }
            self.fault(
                at,
                Kind::Corrupt,
                format!("{:?}->{:?}", byte as char, v as char),
            );
        }
        Some(v)
    }
    /// The test shell's own setpgid message (see `SETPGID`), called for
    /// every target byte after `rx_recent` took it: a leak (see
    /// `Faults::leak`) when it can change what the transport does, that is
    /// when any of it lands in a frame (`in_frame` when it is recognised, the
    /// `sh: ` before it not in the same stretch of output, or a frame marker
    /// before its line ends) or while the transport waits for the answer to
    /// a ping (the answer from which it learns the prompt at takeover
    /// included). Wholly between frames otherwise, it is output the
    /// transport ignores, like the shell's echo and prompts.
    fn setpgid(&mut self, byte: u8) {
        let f = self.faults.clone();
        if matches!(byte, RS | US | b'\n') {
            if self.setpgid_open && byte != b'\n' {
                f.leak(self.rx_frames, self.tx_lines);
            }
            self.setpgid_open = false;
            self.rx_segment.clear();
            return;
        }
        if self.rx_segment.len() == 32 {
            self.rx_segment.remove(0);
        }
        self.rx_segment.push(byte);
        if recent_ends_with(self.rx_recent, SETPGID) {
            if self.in_frame || self.tx_pinged || !self.rx_segment.ends_with(SETPGID_LINE) {
                f.leak(self.rx_frames, self.tx_lines);
            } else {
                self.setpgid_open = true;
            }
        }
    }
    /// Records the header (kind and tag) of the frame being read, with the
    /// transport's random session id masked (see `mask_header_id`).
    fn end_header(&mut self) {
        let Some(mut h) = self.header.take() else {
            return;
        };
        if let Some(id) = self.sid.id {
            h = mask_header_id(&h, &id);
        }
        self.faults.trace.lock().unwrap().headers.push(h);
    }
    fn rx_filter(&mut self, data: &[u8]) {
        for &byte in data {
            // The position, from the target's bytes before any fault.
            if byte == RS {
                self.end_header();
                self.header = Some(Vec::new());
                self.rx_frames += 1;
                self.in_frame = true;
                self.rx_off = 0;
            }
            let at = if self.in_frame {
                (Stream::Frame, self.rx_frames - 1, self.rx_off)
            } else {
                (Stream::Chatter, self.rx_frames, self.rx_off)
            };
            let stray_end = byte == US && !self.in_frame;
            let after_separator = self.rx_recent & 0xff == b':' as u128;
            if at.0 == Stream::Frame && at.2 == 1 {
                self.rx_kind = byte;
            }
            self.rx_off += 1;
            // A session id in a staging path: the 8 bytes after `-serial-`.
            let in_path_id = self.rx_id_left > 0;
            self.rx_id_left = self.rx_id_left.saturating_sub(1);
            self.rx_recent = self.rx_recent << 8 | byte as u128;
            if recent_ends_with(self.rx_recent, b"-serial-") {
                self.rx_id_left = 8;
            }
            self.setpgid(byte);
            if let Some(h) = self.header.as_mut() {
                if byte == b':' || byte == US || at.2 >= 24 {
                    self.end_header();
                } else if byte != RS {
                    h.push(byte);
                }
            }
            if byte == US && self.in_frame {
                self.in_frame = false;
                self.rx_off = 0;
            }
            // Digits after a separator in an `A` or `F` frame: held until
            // the next byte shows whether they are its checksum (see
            // `Stream`).
            if at.0 == Stream::Frame
                && matches!(self.rx_kind, b'A' | b'F')
                && byte.is_ascii_digit()
                && (after_separator || !self.rx_digits.is_empty())
                && !self.dropping
                && !self.pending_rs
            {
                self.rx_digits.push((byte, at, in_path_id));
                self.rx_digits_since.get_or_insert_with(Instant::now);
                continue;
            }
            let mut at = at;
            if !self.rx_digits.is_empty() {
                if byte == US && at.0 == Stream::Frame {
                    self.rx_checksum(at.1);
                    at.2 = NUMBER + 1;
                } else {
                    self.rx_digits_flush();
                }
            }
            self.rx_byte(byte, at, stray_end, in_path_id);
        }
    }
    /// Held digits that were not a checksum, each at its own position.
    fn rx_digits_flush(&mut self) {
        self.rx_digits_since = None;
        for (byte, at, in_path_id) in std::mem::take(&mut self.rx_digits) {
            self.rx_byte(byte, at, false, in_path_id);
        }
    }
    /// The held digits are the checksum of frame `frame`, with its faults
    /// (see `Faults::hit_number`).
    fn rx_checksum(&mut self, frame: u64) {
        let f = self.faults.clone();
        let digits: Vec<u8> = std::mem::take(&mut self.rx_digits)
            .into_iter()
            .map(|(b, _, _)| b)
            .collect();
        self.rx_digits_since = None;
        let (s, a, len) = (Stream::Frame, frame, digits.len());
        let at = (s, a, NUMBER);
        let noise = f.hit_number(s, a, len, Kind::Noise, &f.rx_noise);
        let drop = f.hit_number(s, a, len, Kind::Drop, &f.rx_drop);
        let corrupt = f.hit_number(s, a, len, Kind::Corrupt, &f.rx_corrupt);
        for (i, &d) in digits.iter().enumerate() {
            if noise == Some(i) {
                self.fault(
                    at,
                    Kind::Noise,
                    format!("noise line before digit {i} of {len}"),
                );
                self.backlog.extend(NOISE);
            }
            if drop == Some(i) {
                self.fault(
                    at,
                    Kind::Drop,
                    format!("digit {i} of {len}: {:?}", d as char),
                );
                continue;
            }
            let mut v = d;
            if corrupt == Some(i) {
                v = other_digit(d, f.draw(s, a, NUMBER, Kind::Bit));
                self.fault(
                    at,
                    Kind::Corrupt,
                    format!("digit {i} of {len}: {:?}->{:?}", d as char, v as char),
                );
            }
            self.backlog.push_back(v);
        }
        self.mangle = 0;
    }
    /// One target byte at `at`, after the position bookkeeping: the frame
    /// drops and damage the test asked for, then the planned faults.
    fn rx_byte(&mut self, byte: u8, at: (Stream, u64, u64), stray_end: bool, in_path_id: bool) {
        let f = self.faults.clone();
        let (s, a, b) = at;
        if self.dropping {
            if byte == US {
                self.dropping = false;
            }
            return;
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
                return;
            }
            self.backlog.push_back(RS);
            self.mangle = 1;
        }
        if byte == RS
            && (f.drop_b.load(Ordering::SeqCst) > 0 || f.drop_s.load(Ordering::SeqCst) > 0)
        {
            self.pending_rs = true;
            return;
        }
        if f.hit(s, a, b, Kind::Noise, &f.rx_noise) {
            self.fault(at, Kind::Noise, "noise line".into());
            self.backlog.extend(NOISE);
        }
        if f.hit(s, a, b, Kind::Drop, &f.rx_drop) {
            self.fault(at, Kind::Drop, format!("{:?}", byte as char));
            if stray_end {
                f.leak(self.rx_frames, self.tx_lines);
            }
            return;
        }
        let mut v = byte;
        if f.hit(s, a, b, Kind::Corrupt, &f.rx_corrupt) {
            let bit = f.draw(s, a, b, Kind::Bit);
            // A session id letter in a frame: in the tag or in a staging
            // path (see `Faults::pinned`).
            let in_id = f.pinned
                && s == Stream::Frame
                && byte.is_ascii_lowercase()
                && ((2..10).contains(&b) || in_path_id);
            v ^= 1
                << if in_id {
                    [5, 7][bit as usize % 2]
                } else {
                    bit % 8
                };
            self.fault(
                at,
                Kind::Corrupt,
                format!("{:?}->{:?}", byte as char, v as char),
            );
            if stray_end || v == RS || v == US {
                f.leak(self.rx_frames, self.tx_lines);
            }
        }
        if self.mangle == 1
            && v != 0
            && v == f.retype_from.load(Ordering::SeqCst)
            && f.retype_count
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                .is_ok()
        {
            let to = f.retype_to.load(Ordering::SeqCst);
            self.fault(
                at,
                Kind::Corrupt,
                format!("kind {:?}->{:?}", v as char, to as char),
            );
            v = to;
        }
        self.backlog.push_back(v);
        let kind = f.mangle_kind.load(Ordering::SeqCst);
        if self.mangle == 1
            && kind != 0
            && v == kind
            && f.mangle_count
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                .is_ok()
        {
            self.backlog.push_back(0x1b);
        }
        self.mangle = u8::from(v == RS);
    }
    /// Writes to the target at the simulated line rate.
    fn transmit(&mut self, out: &[u8]) -> io::Result<()> {
        self.log(">", out);
        let baud = self.faults.baud.load(Ordering::Relaxed);
        if baud == 0 {
            return self.inner.write_all(out);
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
            self.log("<", &tmp[..n]);
            self.rx_filter(&tmp[..n]);
            // Held digits whose next byte never came (see `Stream`).
            if self
                .rx_digits_since
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(2))
            {
                self.rx_digits_flush();
            }
            if self
                .tx_number_since
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(2))
            {
                let out = self.tx_number_end();
                self.transmit(&out)?;
            }
            // A held tail (see `SessionId`) whose write never came.
            if self
                .sid
                .since
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(2))
            {
                let held = std::mem::take(&mut self.sid.hold);
                self.sid.since = None;
                let out = self.tx_bytes(&held, &vec![false; held.len()]);
                self.transmit(&out)?;
            }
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
        f.tx_bytes.fetch_add(data.len() as u64, Ordering::SeqCst);
        let start = self.line.len();
        self.line.extend_from_slice(data);
        let line = &self.line[self.line.iter().take_while(|b| **b < 0x20).count()..];
        if self.line[start.saturating_sub(9)..]
            .windows(10)
            .any(|w| w == b"036P%s:%s:")
            || data.contains(&0x03)
            || data.contains(&0x15)
        {
            f.probes.fetch_add(1, Ordering::SeqCst);
        }
        let hook = {
            let mut slot = f.on_write.lock().unwrap();
            match slot.as_ref() {
                Some((matches, _)) if matches(line) => slot.take(),
                _ => None,
            }
        };
        if let Some((_, run)) = hook {
            run();
        }
        // The guarded upload is the only line that starts like this; drop it
        // from its first piece on, however short that piece is.
        const GUARDED: &[u8] = b"w=0;base64 -d>${_spd:?}/g";
        if start == 0
            && line.len() >= 14
            && GUARDED.starts_with(&line[..line.len().min(GUARDED.len())])
            && f.drop_guarded.swap(false, Ordering::SeqCst)
        {
            // The guarded frame ends with ":\r:\r"; drop it whole.
            self.dropping_tx = Some(b":\r:\r");
        }
        // The join of a staged upload is the only line that starts like
        // this (the first piece holds it whole); it ends with its one CR.
        const JOIN: &[u8] = b"x=${_spd:?}/";
        if start == 0 && line.starts_with(JOIN) && f.drop_join.swap(false, Ordering::SeqCst) {
            self.dropping_tx = Some(b"\r");
        }
        // The join's counter step, in whichever piece its `1` arrives.
        const STEP: &[u8] = b"i=$((i+1))";
        let one = line
            .starts_with(JOIN)
            .then(|| self.line.windows(STEP.len()).position(|w| w == STEP))
            .flatten()
            .map(|at| at + STEP.len() - 3)
            .filter(|at| *at >= start);
        let endless;
        let data = match one {
            Some(at) if f.endless_join.swap(false, Ordering::SeqCst) => {
                let mut d = data.to_vec();
                d[at - start] = b'0';
                endless = d;
                &endless[..]
            }
            _ => data,
        };
        // The `dd` of a download request, in whichever piece it arrives.
        const DOWNLOAD: &[u8] = b";dd if=$x/";
        let dd = self
            .line
            .windows(DOWNLOAD.len())
            .position(|w| w == DOWNLOAD)
            .map(|at| at + 1)
            .filter(|at| *at >= start && *at < start + data.len());
        let editor;
        let data = match dd {
            Some(at) if f.dd_to_ed.swap(false, Ordering::SeqCst) => {
                let mut d = data.to_vec();
                d[at - start] = b'e';
                editor = d;
                &editor[..]
            }
            _ => data,
        };
        self.learn_session_id();
        if let Some(end) = self.line.iter().rposition(|b| *b == b'\r') {
            self.line.drain(..=end);
        }
        if let Some(end) = self.dropping_tx {
            if data.ends_with(end) {
                self.dropping_tx = None;
            }
            self.tx_pinged = false;
            return Ok(());
        }
        self.tx_pinged = start == 0 && data == PING && self.sid.hold.is_empty();
        if self.tx_pinged && self.setpgid_open {
            // The rest of the message may land in the answer (see `setpgid`).
            f.leak(self.rx_frames, self.tx_lines);
        }
        let out = if self.tx_pinged {
            // A ping (see `Stream::Ping`).
            let at = (Stream::Ping, self.pings, 0);
            self.pings += 1;
            let before = f.injected.load(Ordering::Relaxed);
            let out: Vec<u8> = self
                .tx_fault(&f, at, PING[0], TxClass::Plain)
                .into_iter()
                .collect();
            if f.injected.load(Ordering::Relaxed) != before {
                f.leak(self.rx_frames, self.tx_lines);
            }
            out
        } else {
            self.tx_line(data)
        };
        self.transmit(&out)
    }
}

struct Rig {
    driver: Driver,
    transport: Arc<SerialTransport>,
    faults: Arc<Faults>,
    child: Child,
    /// Kept open for the lifetime of the rig.
    _slave: OwnedFd,
    dir: PathBuf,
    events: Arc<Mutex<Vec<String>>>,
    /// Dropped after `drop` below has closed the link.
    rawlog: RawLogGuard,
    _tmp: Option<tempfile::TempDir>,
}
/// Finishes a link's raw log (see `RawLog::finish`) when dropped: at the end
/// of the rig, or while `build` unwinds from a failed takeover.
struct RawLogGuard(Arc<Mutex<RawLog>>, Arc<Faults>);
impl Drop for RawLogGuard {
    fn drop(&mut self) {
        let f = &self.1;
        let kept = self.0.lock().unwrap_or_else(|e| e.into_inner()).finish(
            std::thread::panicking(),
            f.keep_log.load(Ordering::SeqCst),
            f.seed,
        );
        if kept.is_some() {
            *f.kept_log.lock().unwrap_or_else(|e| e.into_inner()) = kept;
        }
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.rawlog
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .mark_failure();
        }
        self.transport.disconnect();
        let _ = self.child.kill();
        // Do not wait here: the shell may block in tty close. Reap it in the
        // background.
        let mut child = std::mem::replace(
            &mut self.child,
            Command::new("/usr/bin/true").spawn().unwrap(),
        );
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}
impl Rig {
    /// Kills the login shell behind the pty; the rig's init starts a new one
    /// on the same tty, printing `banner` first if given (a reboot). The
    /// transport keeps its descriptor and only sees different bytes.
    fn replace_shell(&mut self, banner: Option<&str>) {
        if let Some(banner) = banner {
            fs::write(self.dir.join(".next-banner"), banner).unwrap();
        }
        let status = Command::new("/usr/bin/pkill")
            .args(["-KILL", "-P", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success(), "no login shell to replace");
        std::thread::sleep(Duration::from_millis(300));
    }
    fn terminal_text(&self) -> String {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| e.strip_prefix("T:"))
            .collect()
    }
    fn notices(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| e.strip_prefix("N:").map(str::to_string))
            .collect()
    }
    /// Waits until the console stream shows `needle`.
    fn wait_terminal(&self, needle: &str, within: Duration) -> bool {
        let end = Instant::now() + within;
        while Instant::now() < end {
            if self.terminal_text().contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

/// Which tools the target shell can see. Hidden tools are removed from a
/// private PATH so the transport genuinely negotiates its fallbacks.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Profile {
    /// Everything macOS provides (base64 + cksum + stty).
    Full,
    /// Like stock OpenWrt: no base64, od, cksum, stty; hexdump + md5sum.
    OpenWrt,
    /// No checksum tool and no hexdump: printf upload, od download, host read-back.
    Bare,
    /// OpenWrt-like, and `head` exists but rejects `-c` (some BusyBox builds).
    HeadWithoutC,
    /// Bare, and no `cat` either (`dd` is there): the transport accepts it.
    NoCat,
    /// Bare, and no `wc` either: stream lengths are unknown to the host.
    NoWc,
}
impl Profile {
    fn hidden(self) -> &'static [&'static str] {
        match self {
            Profile::Full => &[],
            Profile::OpenWrt => &["base64", "od", "cksum", "stty", "sha256sum"],
            Profile::HeadWithoutC => &["base64", "od", "cksum", "stty", "sha256sum", "head"],
            Profile::Bare => &[
                "base64",
                "cksum",
                "md5sum",
                "sha256sum",
                "hexdump",
                "shasum",
            ],
            Profile::NoCat => &[
                "base64",
                "cksum",
                "md5sum",
                "sha256sum",
                "hexdump",
                "shasum",
                "cat",
            ],
            Profile::NoWc => &[
                "base64",
                "cksum",
                "md5sum",
                "sha256sum",
                "hexdump",
                "shasum",
                "wc",
            ],
        }
    }
}

fn path_for(dir: &Path, profile: Profile) -> String {
    let system = "/usr/bin:/bin:/usr/sbin:/sbin";
    if profile.hidden().is_empty() {
        return system.into();
    }
    let bin = dir.join(format!(".bin-{profile:?}"));
    if fs::create_dir(&bin).is_ok() {
        for source in system.split(':') {
            for entry in fs::read_dir(source).unwrap().flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !profile.hidden().contains(&name.as_ref()) && !bin.join(name.as_ref()).exists() {
                    let _ = std::os::unix::fs::symlink(entry.path(), bin.join(name.as_ref()));
                }
            }
        }
        if profile == Profile::HeadWithoutC {
            let head = bin.join("head");
            fs::write(
                &head,
                "#!/bin/sh\nfor a; do case $a in -c*) echo \"head: invalid option -- 'c'\" >&2; exit 1;; esac; done\nexec /usr/bin/head \"$@\"\n",
            )
            .unwrap();
            fs::set_permissions(&head, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    bin.to_string_lossy().into_owned()
}

fn open_pty() -> (OwnedFd, OwnedFd) {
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
        libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    }
}

/// Starts an interactive `/bin/sh` with `slave` as its controlling tty and
/// `path` (see `path_for`) as its PATH.
fn spawn_on(slave: &OwnedFd, dir: &Path, tmpdir: &Path, path: &str) -> Child {
    // The session leader is a tiny "init" that respawns the login shell,
    // printing a banner first if one was left in `$HOME/.next-banner`. Only
    // the inner shell is ever killed: on macOS the death of the session
    // leader revokes the tty for everyone. Job control (`set -m`) hands the
    // terminal to each new shell.
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("set -m; while :; do /bin/sh; if [ -f \"$HOME/.next-banner\" ]; then /bin/cat \"$HOME/.next-banner\"; /bin/rm -f \"$HOME/.next-banner\"; fi; done");
    command
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()))
        .env_clear()
        .env("PATH", path)
        .env("HOME", dir)
        .env("TMPDIR", tmpdir)
        .env("PS1", "test$ ")
        .env("TERM", "dumb")
        .env("BASH_SILENCE_DEPRECATION_WARNING", "1")
        .current_dir(dir);
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        command.pre_exec(|| {
            // A console login shell starts with default signal handling. A
            // harness launched from a non-interactive shell with `&` inherits
            // SIGINT/SIGQUIT ignored, and the target's commands would inherit
            // that too: Ctrl-C (resync) could then not stop a program that a
            // corrupted line left reading the console.
            for signal in [
                libc::SIGINT,
                libc::SIGQUIT,
                libc::SIGTERM,
                libc::SIGHUP,
                libc::SIGTSTP,
                libc::SIGTTIN,
                libc::SIGTTOU,
            ] {
                libc::signal(signal, libc::SIG_DFL);
            }
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    command.spawn().unwrap()
}

fn test_link(master: OwnedFd, faults: Arc<Faults>, rawlog: Arc<Mutex<RawLog>>) -> TestLink {
    TestLink {
        inner: FdLink::from_fd(master).unwrap(),
        faults,
        backlog: VecDeque::new(),
        tokens: 0.0,
        last: Instant::now(),
        pending_rs: false,
        dropping: false,
        dropping_tx: None,
        line: Vec::new(),
        mangle: 0,
        rx_frames: 0,
        in_frame: false,
        rx_off: 0,
        header: None,
        rx_recent: 0,
        rx_id_left: 0,
        rx_segment: Vec::new(),
        setpgid_open: false,
        tx_pinged: false,
        rx_kind: 0,
        rx_digits: Vec::new(),
        rx_digits_since: None,
        tx_lines: 0,
        tx_off: 0,
        pings: 0,
        tx_recent: 0,
        tx_number: Vec::new(),
        tx_number_since: None,
        tx_text: Vec::new(),
        tx_base64: false,
        sid: SessionId::default(),
        rawlog,
    }
}

fn rig(baud: u32, latency: Duration, faults: Arc<Faults>) -> Rig {
    rig_with(Profile::Full, baud, latency, faults)
}

fn rig_with(profile: Profile, baud: u32, latency: Duration, faults: Arc<Faults>) -> Rig {
    build(Opts {
        profile,
        baud,
        latency,
        faults: Some(faults),
        ..Opts::default()
    })
}

struct Opts {
    profile: Profile,
    baud: u32,
    latency: Duration,
    /// A fresh (seeded, see `Faults::new`) set when None.
    faults: Option<Arc<Faults>>,
    /// Share an existing directory (HOME and default TMPDIR) instead of a
    /// fresh one, e.g. two shells on one "device".
    dir: Option<PathBuf>,
    /// TMPDIR (staging candidate) other than `dir`.
    tmpdir: Option<PathBuf>,
    takeover: bool,
    /// A target slow to join a staged upload (slow flash, say): appending
    /// each staged piece takes this long more (see `slow_join_path`).
    slow_join: Option<Duration>,
}
impl Default for Opts {
    fn default() -> Self {
        Self {
            profile: Profile::Full,
            baud: 0,
            latency: Duration::from_secs(2),
            faults: None,
            dir: None,
            tmpdir: None,
            takeover: true,
            slow_join: None,
        }
    }
}

/// `path` with a directory in front whose `cat` sleeps `delay` before
/// copying a staged upload piece (`<run>.s.<n>`, `<run>.i.<n>`, `g.<n>`),
/// which only the transport's join of an upload reads, and is the real
/// `cat` otherwise. Time on the target, not load on the machine.
fn slow_join_path(dir: &Path, path: &str, delay: Duration) -> String {
    let bin = dir.join(".slow-join");
    fs::create_dir_all(&bin).unwrap();
    let cat = bin.join("cat");
    fs::write(
        &cat,
        format!(
            "#!/bin/sh\ncase $1 in */[0-9]*.[si].[0-9]*|*/g.[0-9]*) /bin/sleep {:.3};; esac\nexec /bin/cat \"$@\"\n",
            delay.as_secs_f64()
        ),
    )
    .unwrap();
    fs::set_permissions(&cat, fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:{path}", bin.display())
}

fn build(opts: Opts) -> Rig {
    // Not `unwrap_or_default`: only `Faults::new` seeds the fault streams
    // and prints the seed.
    #[allow(clippy::unwrap_or_default)]
    let faults = opts.faults.unwrap_or_else(Faults::new);
    let (tmp, dir) = match opts.dir {
        Some(dir) => (None, dir),
        None => {
            let tmp = faults.tempdir();
            let dir = fs::canonicalize(tmp.path()).unwrap();
            (Some(tmp), dir)
        }
    };
    let tmpdir = opts.tmpdir.unwrap_or_else(|| dir.clone());
    let profile = opts.profile;
    let mut path = path_for(&dir, profile);
    if let Some(delay) = opts.slow_join {
        path = slow_join_path(&dir, &path, delay);
    }
    let (master, slave) = open_pty();
    let child = spawn_on(&slave, &dir, &tmpdir, &path);
    faults.baud.store(opts.baud, Ordering::SeqCst);
    let config = SerialConfig {
        baud: if opts.baud == 0 { 115200 } else { opts.baud },
        latency: opts.latency,
    };
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = {
        let events = events.clone();
        Arc::new(move |event: TransportEvent| {
            events.lock().unwrap().push(match event {
                TransportEvent::Terminal(text) => format!("T:{text}"),
                TransportEvent::Notice(text) => format!("N:{text}"),
                TransportEvent::Disconnected => "D".into(),
            })
        })
    };
    let rawlog = RawLogGuard(Arc::new(Mutex::new(RawLog::new())), faults.clone());
    let transport = Arc::new(
        SerialTransport::with_link(
            Box::new(test_link(master, faults.clone(), rawlog.0.clone())),
            config,
            sink,
        )
        .unwrap(),
    );
    if opts.takeover {
        // Let the shell print its first prompt.
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        transport.gui_mode(true).unwrap();
        eprintln!(
            "{profile:?}: takeover at {} baud: {:?}",
            opts.baud,
            started.elapsed()
        );
    }
    let driver = Driver::new(transport.clone(), Platform::Mac, "serial").unwrap();
    if opts.takeover {
        driver.read.invoke(R::Info, Value::Null).unwrap();
    }
    Rig {
        driver,
        transport,
        faults,
        child,
        _slave: slave,
        dir,
        events,
        rawlog,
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
/// `head` is chosen by trying `head -c`, not by its presence: output capture
/// (and so system.info) must work when it rejects the flag.
#[test]
fn serial_driver_head_without_c_flag() {
    functional(Profile::HeadWithoutC);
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
    // stderr is captured separately (it used to be merged into stdout).
    assert!(out.contains("5000") && !out.contains("err"), "{out}");
    assert_eq!(result["stderr"], "err\n");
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

    // stdout and stderr come back separately, like local and SSH.
    let split = r
        .transport
        .exec(
            "echo to-stdout; echo to-stderr >&2; exit 3",
            ExecOptions::default(),
        )
        .unwrap();
    assert_eq!(split.stdout, b"to-stdout\n");
    assert_eq!(split.stderr, b"to-stderr\n");
    assert_eq!(split.code, 3);
    // Interleaved writes: each stream is exact, their relative order is not kept.
    let mixed = r
        .transport
        .exec(
            "echo a; echo b >&2; echo c; echo d >&2",
            ExecOptions::default(),
        )
        .unwrap();
    assert_eq!(
        (mixed.stdout.as_slice(), mixed.stderr.as_slice()),
        (&b"a\nc\n"[..], &b"b\nd\n"[..])
    );
    // stderr only, larger than one pull.
    let lines = if matches!(profile, Profile::Full) {
        3000
    } else {
        600
    };
    let big_err = r
        .transport
        .exec(
            &format!(
                "i=0; while [ $i -lt {lines} ]; do echo \"stderr line $i\" >&2; i=$((i+1)); done"
            ),
            ExecOptions::default(),
        )
        .unwrap();
    let expected: String = (0..lines).map(|i| format!("stderr line {i}\n")).collect();
    assert!(big_err.stdout.is_empty());
    assert_eq!(String::from_utf8(big_err.stderr).unwrap(), expected);
    // max_bytes bounds stdout + stderr together.
    let over = r
        .transport
        .exec(
            "printf 1234567890; printf abcdefghij >&2",
            ExecOptions {
                max_bytes: 15,
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(over, "Serial 命令輸出超過限制");
    let fits = r
        .transport
        .exec(
            "printf 12345; printf abcde >&2",
            ExecOptions {
                max_bytes: 10,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        (fits.stdout.as_slice(), fits.stderr.as_slice()),
        (&b"12345"[..], &b"abcde"[..])
    );

    // A background child holding stdout/stderr open does not delay the run.
    let started = Instant::now();
    let daemon = r
        .transport
        .exec("sleep 30 & echo foreground; exit 4", ExecOptions::default())
        .unwrap();
    assert_eq!(daemon.stdout, b"foreground\n");
    assert_eq!(daemon.code, 4);
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "background child delayed the run: {:?}",
        started.elapsed()
    );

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

// Eight rounds per profile, with payloads growing by round. The rounds are
// split over several tests (each its own session and shell) so they run in
// parallel; rates and sizes are those of one eight-round session.
#[test]
fn serial_faults_full_toolset_rounds_0_to_3() {
    faults_case(Profile::Full, 0..4);
}
#[test]
fn serial_faults_full_toolset_rounds_4_to_7() {
    faults_case(Profile::Full, 4..8);
}
#[test]
fn serial_faults_openwrt_toolset_rounds_0_to_3() {
    faults_case(Profile::OpenWrt, 0..4);
}
#[test]
fn serial_faults_openwrt_toolset_rounds_4_to_7() {
    faults_case(Profile::OpenWrt, 4..8);
}
#[test]
fn serial_faults_bare_toolset_rounds_0_to_1() {
    faults_case(Profile::Bare, 0..2);
}
#[test]
fn serial_faults_bare_toolset_rounds_2_to_3() {
    faults_case(Profile::Bare, 2..4);
}
#[test]
fn serial_faults_bare_toolset_rounds_4_to_5() {
    faults_case(Profile::Bare, 4..6);
}
#[test]
fn serial_faults_bare_toolset_rounds_6_to_7() {
    faults_case(Profile::Bare, 6..8);
}

/// Fault rates of the seeded fault-injection runs, in parts per million
/// bytes: (drop and corruption each way, noise lines). The same for every
/// profile, including the one without any checksum tool (long hex replies,
/// read twice).
const FAULT_RATE: u32 = 100;
const NOISE_RATE: u32 = 150;

/// A rig for a seeded fault-injection run. Noise is on from the start
/// (takeover included); drops and corruption once the session is up.
fn fault_rig(profile: Profile, latency: Duration, faults: &Arc<Faults>) -> Rig {
    faults.rx_noise.store(NOISE_RATE, Ordering::SeqCst);
    let r = rig_with(profile, 0, latency, faults.clone());
    for slot in [
        &faults.tx_corrupt,
        &faults.tx_drop,
        &faults.rx_corrupt,
        &faults.rx_drop,
    ] {
        slot.store(FAULT_RATE, Ordering::SeqCst);
    }
    fs::write(r.dir.join("edit.txt"), "initial\n").unwrap();
    r
}

/// One round of operations under faults: an editor save, a binary write and
/// read-back, a command. Returns (successes, reported failures); a wrong
/// result reported as success fails the test.
fn fault_round(r: &Rig, i: usize) -> (usize, usize) {
    let (d, faults) = (&r.driver, &r.faults);
    let text = r.dir.join("edit.txt");
    let path = text.to_str().unwrap().to_string();
    let (mut ok, mut failed) = (0, 0);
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
    let data = random_bytes(faults, 3000 + i * 500);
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
    (ok, failed)
}

fn faults_case(profile: Profile, rounds: std::ops::Range<usize>) {
    let faults = Faults::new_pinned();
    // 1.5 s latency: the suite runs many shells in parallel, and a loaded
    // machine must not turn slow replies into consecutive timeouts.
    let r = fault_rig(profile, Duration::from_millis(1500), &faults);
    let (mut ok, mut failed) = (0, 0);
    let started = Instant::now();
    for i in rounds.clone() {
        if !r.transport.connected() {
            break;
        }
        eprintln!(
            "{profile:?} iteration {i}: {:?}, {} faults injected, {} recovered",
            started.elapsed(),
            faults.injected.load(Ordering::Relaxed),
            r.transport.recovered_errors()
        );
        let (o, f) = fault_round(&r, i);
        ok += o;
        failed += f;
    }
    eprintln!(
        "{profile:?} faults: {} injected, {} recovered errors, {ok} ok, {failed} reported failures, connected={}, {:?}",
        faults.injected.load(Ordering::Relaxed),
        r.transport.recovered_errors(),
        r.transport.connected(),
        started.elapsed()
    );
    assert!(faults.injected.load(Ordering::Relaxed) > 20);
    assert!(ok >= rounds.len() * 3, "too few successful operations");
    assert!(
        r.transport.connected(),
        "faults at this rate must be recovered without disconnecting"
    );
}

/// A seed replays the faults of a run: two runs of one seed, at the rates
/// of the fault tests, inject the same faults at the same positions of the
/// same frames and lines, and the target sends the same frames (kind and
/// tag), up to the first fault whose effect depends on timing
/// (`Faults::leak`). Noise, the only fault during takeover, never leaks, so
/// at least the takeover is always compared, unless the test shell's own
/// setpgid message hits one of its frames or ping answers (see
/// `TestLink::setpgid`); the test then fails, as nothing showed that the
/// takeover replays. The rest of the timing
/// dependence (see docs/testing.md) is not recorded and is kept out of this
/// run instead: a fixed seed whose run was checked to replay in full, and a
/// 4 s latency (the fault tests use 1.5 s) so that a slow reply on a busy
/// machine does not time out.
#[test]
fn serial_fault_seed_replays_the_same_faults() {
    const SEED: u64 = 0x005e_ed0f_fa17;
    let run = || {
        let faults = Faults::with_seed(SEED, true);
        // Kept until the runs are compared.
        faults.keep_log.store(true, Ordering::SeqCst);
        let r = fault_rig(Profile::Full, Duration::from_secs(4), &faults);
        let takeover = faults.trace.lock().unwrap().headers.len();
        for i in 0..2 {
            fault_round(&r, i);
        }
        let trace = faults.trace.lock().unwrap().clone();
        assert!(r.transport.connected());
        let dir = r.dir.clone();
        drop(r);
        // The second run uses the same (pinned) directory name.
        let end = Instant::now() + Duration::from_secs(5);
        while dir.exists() && Instant::now() < end {
            let _ = fs::remove_dir_all(&dir);
            std::thread::sleep(Duration::from_millis(50));
        }
        let log = faults.kept_log.lock().unwrap().take();
        (trace, takeover, log)
    };
    let (first, takeover, log1) = run();
    let (second, _, log2) = run();
    // Compare frames before the one in progress at the first leak of either
    // run, and lines completed before it. Frames still arriving when a run
    // ended are not compared (the shorter run decides).
    let leak = |t: &FaultTrace| t.leak.unwrap_or((u64::MAX, u64::MAX));
    let (a, b) = (leak(&first), leak(&second));
    let frames = (a.0.min(b.0).saturating_sub(1))
        .min(first.headers.len() as u64)
        .min(second.headers.len() as u64);
    let lines = a.1.min(b.1);
    let part = |t: &FaultTrace| {
        let faults: Vec<_> = t
            .faults
            .iter()
            .filter(|(s, a, _, _)| match s {
                Stream::Frame => *a < frames,
                Stream::Line => *a < lines,
                Stream::Ping | Stream::Chatter => false,
            })
            .copied()
            .collect();
        (t.headers[..frames as usize].to_vec(), faults)
    };
    let (one, two) = (part(&first), part(&second));
    eprintln!(
        "replay of {SEED:#x}: leaks {:?} / {:?}; compared {frames} frames (takeover {takeover}) and {} lines: {} of {} / {} faults",
        first.leak,
        second.leak,
        if lines == u64::MAX {
            "all".to_string()
        } else {
            lines.to_string()
        },
        one.1.len(),
        first.faults.len(),
        second.faults.len()
    );
    // Where the runs part, with some context.
    fn first_difference<T: PartialEq + std::fmt::Debug>(x: &[T], y: &[T]) -> Option<String> {
        let at = (0..x.len().max(y.len())).find(|i| x.get(*i) != y.get(*i))?;
        let window = |v: &[T]| format!("{:?}", &v[at.saturating_sub(3)..(at + 3).min(v.len())]);
        Some(format!("at {at}: {} / {}", window(x), window(y)))
    }
    let headers = |h: &[Vec<u8>]| -> Vec<String> {
        h.iter()
            .map(|h| String::from_utf8_lossy(h).into_owned())
            .collect()
    };
    let failure = if frames < takeover as u64 {
        Some("the takeover was not compared".to_string())
    } else if let Some(at) = first_difference(&headers(&one.0), &headers(&two.0)) {
        Some(format!("the target sent different frames {at}"))
    } else {
        first_difference(&one.1, &two.1).map(|at| format!("different faults {at}"))
    };
    let logs = [log1, log2];
    match failure {
        None => {
            for log in logs.iter().flatten() {
                let _ = fs::remove_file(log);
            }
        }
        Some(failure) => panic!("{failure}; raw logs of the two runs kept: {logs:?}"),
    }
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

// ---- a program that ignores Ctrl-C reads the console ----------------------

/// Every process: (pid, parent pid, command).
fn processes() -> Vec<(u32, u32, String)> {
    let out = Command::new("/bin/ps")
        .args(["-ax", "-o", "pid=,ppid=,comm="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((
                f.next()?.parse().ok()?,
                f.next()?.parse().ok()?,
                f.next()?.to_string(),
            ))
        })
        .collect()
}

/// The rig's login shells (started by its init, see `spawn_on`).
fn login_shells(r: &Rig) -> Vec<u32> {
    processes()
        .into_iter()
        .filter(|(_, ppid, _)| *ppid == r.child.id())
        .map(|(pid, _, _)| pid)
        .collect()
}

/// Whether a line editor (`ed`) started by the rig's login shell still runs.
fn editor_running(r: &Rig) -> bool {
    let shells = login_shells(r);
    processes()
        .iter()
        .any(|(_, ppid, comm)| shells.contains(ppid) && (comm == "ed" || comm.ends_with("/ed")))
}

/// A download request damaged so that `dd` becomes `ed` (one flipped bit;
/// seed 0x18ee0a0ce6cc7d48 did this in `serial_faults_full_toolset_rounds_0_to_3`
/// and the link was closed). The line editor gets the request's redirections,
/// so it prints nothing; it ignores Ctrl-C and reads every probe. The
/// resync then types EOF, which ends `ed` (the session shell ignores EOF),
/// and the pull is retried in the same session. With `stty` (full toolset)
/// the setup leaves the `eof` key defined because the shell ignores EOF;
/// without it (OpenWrt-like) the key is the tty's default.
fn editor_from_a_damaged_line(profile: Profile) {
    let r = build(Opts {
        profile,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let file = r.dir.join("lines.txt");
    let data: String = (0..300).map(|n| format!("line {n}\n")).collect();
    fs::write(&file, &data).unwrap();
    r.faults.dd_to_ed.store(true, Ordering::SeqCst);
    let out = r
        .transport
        .exec(&format!("cat {}", file.display()), ExecOptions::default());
    assert!(
        !r.faults.dd_to_ed.load(Ordering::SeqCst),
        "no download request was sent"
    );
    let out = out.unwrap();
    assert_eq!(out.stdout, data.as_bytes());
    assert!(r.transport.connected() && r.transport.gui_active());
    assert!(
        !editor_running(&r),
        "the line editor still reads the console"
    );
    let out = r
        .transport
        .exec("echo next", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"next\n");
}

#[test]
fn serial_editor_from_a_damaged_line_is_ended_full_toolset() {
    editor_from_a_damaged_line(Profile::Full);
}
#[test]
fn serial_editor_from_a_damaged_line_is_ended_openwrt_toolset() {
    editor_from_a_damaged_line(Profile::OpenWrt);
}

/// The EOF of a resync must not log out a session shell that sits at its
/// prompt (it ignores EOF for the session). Here a command runs past its
/// timeout; the replies to the six interrupt probes that follow are damaged,
/// so the resync goes on to EOF with the shell at its prompt. A logged-out
/// shell would be replaced by a new one (the rig's init starts it), whose
/// missing session marker returns the session to the console.
fn eof_at_the_prompt(profile: Profile) {
    let r = build(Opts {
        profile,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let shells = login_shells(&r);
    assert_eq!(shells.len(), 1, "{shells:?}");
    r.faults.mangle_kind.store(b'P', Ordering::SeqCst);
    r.faults.mangle_count.store(6, Ordering::SeqCst);
    let error = r
        .transport
        .exec(
            "sleep 30",
            ExecOptions {
                timeout: Duration::from_secs(1),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(r.faults.mangle_count.load(Ordering::SeqCst), 0);
    assert_eq!(error, "Serial 命令逾時，已中斷命令");
    assert!(r.transport.connected() && r.transport.gui_active());
    assert!(r.notices().is_empty(), "{:?}", r.notices());
    assert_eq!(login_shells(&r), shells, "the session shell was replaced");
    let out = r
        .transport
        .exec("echo alive", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"alive\n");
    // Leaving GUI mode turns `ignoreeof` off again: EOF at the prompt then
    // ends the shell, as it did before the session.
    r.transport.gui_mode(false).unwrap();
    r.transport.terminal_write("\x04").unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while login_shells(&r) == shells && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_ne!(
        login_shells(&r),
        shells,
        "EOF at the prompt after the session did not end the shell"
    );
}

#[test]
fn serial_eof_at_the_prompt_keeps_the_shell_full_toolset() {
    eof_at_the_prompt(Profile::Full);
}
#[test]
fn serial_eof_at_the_prompt_keeps_the_shell_openwrt_toolset() {
    eof_at_the_prompt(Profile::OpenWrt);
}

// ---- exclusive access ---------------------------------------------------

const BUSY: &str = "Serial 連接埠正由另一個 Shell Projection 程序使用";

fn pty_name(slave: &OwnedFd) -> String {
    use std::os::fd::AsRawFd;
    // SAFETY: ttyname on a valid descriptor; the result is copied at once.
    unsafe {
        std::ffi::CStr::from_ptr(libc::ttyname(slave.as_raw_fd()))
            .to_string_lossy()
            .into_owned()
    }
}

/// Child-process side of the cross-process tests (a no-op in a normal run).
#[test]
fn serial_lock_helper() {
    let Some(path) = std::env::var_os("SP_LOCK_HELPER") else {
        return;
    };
    let result = SerialTransport::connect(
        path.to_str().unwrap(),
        115200,
        shell_projection_core::transport::silent_events(),
    );
    match &result {
        Ok(_) => println!("LOCK-RESULT:OPEN"),
        Err(e) => println!("LOCK-RESULT:BUSY:{e}"),
    }
    if result.is_ok() && std::env::var_os("SP_LOCK_HOLD").is_some() {
        std::thread::sleep(Duration::from_secs(120));
    }
}

fn helper(path: &str, hold: bool) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "serial_lock_helper",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("SP_LOCK_HELPER", path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if hold {
        command.env("SP_LOCK_HOLD", "1");
    }
    command.spawn().unwrap()
}

fn helper_result(child: &mut Child) -> String {
    use std::io::BufRead;
    let stdout = child.stdout.take().unwrap();
    for line in io::BufReader::new(stdout).lines() {
        let line = line.unwrap();
        // The harness may print "test name ... " on the same line.
        if let Some(at) = line.find("LOCK-RESULT:") {
            return line[at + "LOCK-RESULT:".len()..].to_string();
        }
    }
    panic!("helper printed no result");
}

#[test]
fn serial_port_is_exclusive_in_process_and_across_processes() {
    let (_master, slave) = open_pty();
    let path = pty_name(&slave);
    let silent = shell_projection_core::transport::silent_events;

    // Two transports in one process.
    let first = SerialTransport::connect(&path, 115200, silent()).unwrap();
    let started = Instant::now();
    let second = SerialTransport::connect(&path, 115200, silent())
        .err()
        .unwrap();
    assert!(second.starts_with(BUSY), "{second}");
    assert!(
        second.contains(&format!("PID {}", std::process::id())),
        "{second}"
    );
    assert!(started.elapsed() < Duration::from_secs(1), "must fail fast");

    // Another process is refused while this one holds the port.
    let mut child = helper(&path, false);
    let result = helper_result(&mut child);
    let _ = child.wait();
    assert!(result.starts_with(&format!("BUSY:{BUSY}")), "{result}");

    // disconnect() releases the locks even while the object lives on.
    first.disconnect();
    let third = SerialTransport::connect(&path, 115200, silent()).unwrap();
    // ... and so does drop.
    drop(third);
    drop(first);

    // A process holding the port blocks this one; its death releases it.
    let mut holder = helper(&path, true);
    assert_eq!(helper_result(&mut holder), "OPEN");
    let refused = SerialTransport::connect(&path, 115200, silent())
        .err()
        .unwrap();
    assert!(refused.starts_with(BUSY), "{refused}");
    assert!(
        refused.contains(&format!("PID {}", holder.id())),
        "{refused}"
    );
    // SIGKILL: no cleanup code runs in the holder.
    holder.kill().unwrap();
    holder.wait().unwrap();
    let after = SerialTransport::connect(&path, 115200, silent()).unwrap();
    after.disconnect();
}

const E_NOT_READING: &str = "Target 沒有讀取 Serial 輸入（可能正在關機或重新開機），已捨棄未送達的輸入並返回主控台模式；請等 Target 就緒後再啟用 Serial GUI";

/// A target that takes no input (a virtual console whose guest is
/// rebooting: nothing reads the pty master) must not be left with queued
/// protocol text. The transport notices within about half a second,
/// discards what was not taken and stays connected in console mode.
#[test]
fn serial_target_not_reading_input_is_left_without_a_backlog() {
    use std::os::fd::AsRawFd;
    let (master, slave) = open_pty();
    let path = pty_name(&slave);
    let transport = SerialTransport::connect(
        &path,
        115200,
        shell_projection_core::transport::silent_events(),
    )
    .unwrap();
    let started = Instant::now();
    let error = transport.gui_mode(true).unwrap_err();
    assert_eq!(error, E_NOT_READING);
    // Given up after two unanswered pings (2.5 s each), not after reply
    // timeouts and resync rounds.
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    assert!(transport.connected() && !transport.gui_active());
    // Whatever the "guest" reads now is at most the first piece of one line.
    let mut buf = [0u8; 4096];
    // SAFETY: non-blocking read into a local buffer.
    let n = unsafe {
        libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        libc::read(master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
    };
    assert!(n <= 16, "{n} bytes were left queued for the target");
    transport.disconnect();
}

// ---- stale staging --------------------------------------------------------

#[test]
fn serial_stale_staging_cleanup_spares_live_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let prefix = ".shell-projection-serial-";
    // A session whose owner shell is alive, one whose owner is gone, and one
    // without a marker (just created by someone else): only the dead one goes.
    struct Reap(Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut alive = Reap(
        Command::new("/bin/sleep")
            .arg("300")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut gone = Command::new("/usr/bin/true").spawn().unwrap();
    let gone_pid = gone.id();
    gone.wait().unwrap();
    for (name, owner) in [
        ("aliveaaa", Some(alive.0.id())),
        ("goneaaaa", Some(gone_pid)),
        ("freshaaa", None),
    ] {
        let d = dir.join(format!("{prefix}{name}"));
        fs::create_dir(&d).unwrap();
        // A captured output file: only staging file names count as staging.
        fs::write(d.join("1.o"), "x").unwrap();
        if let Some(pid) = owner {
            fs::write(d.join("o"), format!("{pid} -\n")).unwrap();
        }
    }
    let a = build(Opts {
        dir: Some(dir.clone()),
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let names = staging_dirs(&dir);
    assert!(names.contains(&format!("{prefix}aliveaaa")), "{names:?}");
    assert!(names.contains(&format!("{prefix}freshaaa")), "{names:?}");
    assert!(!names.contains(&format!("{prefix}goneaaaa")), "{names:?}");
    assert_eq!(names.len(), 3, "{names:?}");

    // The same device reached through a second port: a second live session
    // must not remove the first one's staging directory.
    let b = build(Opts {
        dir: Some(dir.clone()),
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    assert_eq!(staging_dirs(&dir).len(), 4);
    let out = a
        .transport
        .exec("echo a-alive", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"a-alive\n");
    let out = b
        .transport
        .exec("echo b-alive", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"b-alive\n");

    // Once the owner of "alive" dies, the next takeover removes it.
    alive.0.kill().unwrap();
    alive.0.wait().unwrap();
    b.transport.gui_mode(false).unwrap();
    b.transport.gui_mode(true).unwrap();
    let names = staging_dirs(&dir);
    assert!(!names.contains(&format!("{prefix}aliveaaa")), "{names:?}");
    assert!(names.contains(&format!("{prefix}freshaaa")), "{names:?}");
    assert_eq!(names.len(), 3, "a, b and the fresh one: {names:?}");
    let out = a
        .transport
        .exec("echo still", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"still\n");
}

// ---- soft failures --------------------------------------------------------

const E_RETRY: &str = "Serial 傳輸錯誤過多，操作未完成也未執行命令；連線仍可使用，請重試";
const E_OUTPUT_LOST: &str = "Serial 命令已執行，但輸出未能完整取回；連線仍可使用";

#[test]
fn serial_exhausted_retries_fail_softly_and_keep_the_session() {
    let faults = Faults::new();
    let r = rig_with(Profile::Full, 0, Duration::from_millis(700), faults.clone());
    let counter = r.dir.join("counter");
    let cmd = format!("echo x >> {}; cat", counter.display());
    let input: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
    let options = || ExecOptions {
        input: input.clone(),
        ..Default::default()
    };
    // Every upload acknowledgement is damaged: staging cannot complete. The
    // shell still answers a resync, so the operation fails softly and the
    // command does not run.
    faults.mangle_kind.store(b'A', Ordering::SeqCst);
    faults.mangle_count.store(1000, Ordering::SeqCst);
    let error = r.transport.exec(&cmd, options()).unwrap_err();
    assert_eq!(error, E_RETRY);
    assert!(r.transport.connected() && r.transport.gui_active());
    assert!(!counter.exists(), "the command must not have run");
    faults.mangle_count.store(0, Ordering::SeqCst);
    let out = r.transport.exec(&cmd, options()).unwrap();
    assert_eq!(out.stdout, input);
    assert_eq!(fs::read_to_string(&counter).unwrap(), "x\n");

    // Every download reply is damaged: the command ran (exactly once) but
    // its output cannot be fetched; the error says so.
    faults.mangle_kind.store(b'D', Ordering::SeqCst);
    faults.mangle_count.store(1000, Ordering::SeqCst);
    let error = r
        .transport
        .exec(
            &format!("echo x >> {}; echo hello", counter.display()),
            ExecOptions::default(),
        )
        .unwrap_err();
    assert_eq!(error, E_OUTPUT_LOST);
    assert_eq!(fs::read_to_string(&counter).unwrap(), "x\nx\n");
    faults.mangle_count.store(0, Ordering::SeqCst);
    assert!(r.transport.connected() && r.transport.gui_active());
    let out = r
        .transport
        .exec("echo next", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"next\n");
    assert_eq!(fs::read_to_string(&counter).unwrap(), "x\nx\n");
}

// ---- full staging area ------------------------------------------------------

/// A 16 MiB HFS+ disk image mounted for the test (detached on drop).
struct SmallDisk {
    mount: PathBuf,
    _tmp: tempfile::TempDir,
}
impl SmallDisk {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let image = tmp.path().join("staging.dmg");
        let mount = tmp.path().join("mnt");
        fs::create_dir(&mount).unwrap();
        let ok = Command::new("hdiutil")
            .args([
                "create",
                "-quiet",
                "-size",
                "16m",
                "-fs",
                "HFS+",
                "-volname",
                "spstaging",
            ])
            .arg(&image)
            .status()
            .unwrap()
            .success()
            && Command::new("hdiutil")
                .args(["attach", "-quiet", "-nobrowse", "-noverify", "-mountpoint"])
                .arg(&mount)
                .arg(&image)
                .status()
                .unwrap()
                .success();
        assert!(ok, "hdiutil could not create the size-limited disk");
        Self {
            mount: fs::canonicalize(&mount).unwrap(),
            _tmp: tmp,
        }
    }
    /// Fills the disk until `leave` bytes (or less) are free and stays that
    /// way. A single `write` of "all free bytes" is not enough on HFS+: with
    /// the free space fragmented (staged files just removed) it can stop with
    /// ENOSPC after one block although most of the space is still free (seen
    /// under load: 139264 of 143360 bytes free after the "full" fill). So fill
    /// in further files until nothing is left, and require the free space to
    /// stay at or below `leave` for a moment, since blocks released by a
    /// late `rm` on the device would show up only afterwards.
    fn fill(&self, name: &str, leave: u64) -> Vec<PathBuf> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut files = Vec::new();
        let mut settled = 0;
        let mut block = u64::MAX;
        while settled < 5 {
            let free = available(&self.mount);
            assert!(
                Instant::now() < deadline,
                "could not fill the disk down to {leave} bytes: {free} free after {} files",
                files.len()
            );
            if free <= leave {
                settled += 1;
                std::thread::sleep(Duration::from_millis(40));
                continue;
            }
            settled = 0;
            let filler = self.mount.join(format!("{name}.{}", files.len()));
            let size = (free - leave).min(block);
            let _ = fs::write(&filler, vec![0u8; size as usize]);
            files.push(filler);
            if available(&self.mount) >= free {
                // No progress with this size: go block by block.
                block = 4096;
            }
        }
        files
    }
}
impl Drop for SmallDisk {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(&self.mount)
            .status();
    }
}

fn available(path: &Path) -> u64 {
    let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: statvfs on a valid path into a zeroed struct.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        assert_eq!(libc::statvfs(c.as_ptr(), &mut s), 0);
        s.f_bavail as u64 * s.f_frsize
    }
}

const E_FULL: &str = "Target 暫存目錄無法寫入（空間不足？）";
/// The output copy failed after the command ran: the error must say it ran.
const E_RAN_FULL: &str =
    "Serial 命令已執行，但輸出無法寫入 Target 暫存目錄（空間不足？），未取回輸出";

#[test]
fn serial_full_staging_area_is_reported_and_keeps_the_session() {
    let disk = SmallDisk::new();
    let r = build(Opts {
        tmpdir: Some(disk.mount.clone()),
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let staging = staging_dirs(&disk.mount);
    assert_eq!(staging.len(), 1, "staging must live on the small disk");
    let staging = disk.mount.join(&staging[0]);
    let fillers = disk.fill("filler", 96 * 1024);
    eprintln!("free after fill: {} bytes", available(&disk.mount));
    let data = random_bytes(&r.faults, 300 * 1024);
    let target = r.dir.join("big.bin");
    let error = write_binary(&r.driver, target.to_str().unwrap(), &data).unwrap_err();
    assert!(
        error.starts_with(E_FULL)
            && error.contains(staging.to_str().unwrap())
            && error.contains("KiB"),
        "{error}"
    );
    assert!(r.transport.connected() && r.transport.gui_active());
    // What was staged for the failed operation is gone again. (No extra
    // command here to wait for the device: a successful command leaves its
    // own `g` behind, and rewriting an existing file needs no new block, so
    // the "completely full" step below would stop being a full disk for it.)
    // `h.n` is the session's own bookkeeping: the temporary the high-water
    // mark is written to before it is renamed over `h`.
    let left: Vec<String> = fs::read_dir(&staging)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        left.iter()
            .all(|n| ["h", "h.n", "o", "q", "y"].contains(&n.as_str())),
        "{left:?}"
    );
    // Completely full: even a small command (one guarded frame) reports it.
    let fillers2 = disk.fill("filler2", 0);
    let error = r
        .transport
        .exec("echo hi", ExecOptions::default())
        .unwrap_err();
    assert!(error.starts_with(E_FULL), "{error}");
    assert!(r.transport.connected() && r.transport.gui_active());
    for file in fillers2.iter().chain(&fillers) {
        let _ = fs::remove_file(file);
    }
    // With space again, the same write succeeds (to a new file: the failed
    // attempt had already created the first one, empty).
    assert!(fs::read(&target).unwrap_or_default().is_empty());
    let target = r.dir.join("big2.bin");
    write_binary(&r.driver, target.to_str().unwrap(), &data).unwrap();
    assert_eq!(fs::read(&target).unwrap(), data);
}

/// A target that joins the pieces of a staged upload slowly (slow flash; a
/// slow CI disk image once) is busy, not silent: the join must not be taken
/// for a lost reply. Here each piece takes 60 ms more to append, so joining
/// the 30 to 40 pieces of this write takes over 2 s, well past the latency
/// plus any fixed allowance per piece; a retry would take as long again
/// (the join starts over), so it could never succeed.
#[test]
fn serial_slow_join_of_an_upload_is_awaited_full_toolset() {
    slow_join(Profile::Full, 16 * 1024);
}
#[test]
fn serial_slow_join_of_an_upload_is_awaited_bare_toolset() {
    slow_join(Profile::Bare, 8 * 1024);
}
fn slow_join(profile: Profile, size: usize) {
    let r = build(Opts {
        profile,
        latency: Duration::from_millis(700),
        slow_join: Some(Duration::from_millis(60)),
        ..Opts::default()
    });
    let data = random_bytes(&r.faults, size);
    let target = r.dir.join("slow.bin");
    let probes = r.faults.probes.load(Ordering::SeqCst);
    let started = Instant::now();
    write_binary(&r.driver, target.to_str().unwrap(), &data).unwrap();
    eprintln!("{profile:?}: write took {:?}", started.elapsed());
    assert_eq!(fs::read(&target).unwrap(), data, "{profile:?}");
    // No resync (Ctrl-U, Ctrl-C, probe) at all: nothing was taken for lost.
    assert_eq!(
        r.faults.probes.load(Ordering::SeqCst),
        probes,
        "{profile:?}: a slow join was taken for a lost reply"
    );
}

/// Waiting for a slow join must not hide a join request that was lost: it
/// prints no progress, so it times out after the latency like any other
/// request, and the join sent again (it starts over) succeeds.
#[test]
fn serial_lost_join_of_a_slow_upload_is_sent_again() {
    let r = build(Opts {
        latency: Duration::from_millis(700),
        slow_join: Some(Duration::from_millis(60)),
        ..Opts::default()
    });
    let data = random_bytes(&r.faults, 16 * 1024);
    let target = r.dir.join("slow.bin");
    let path = target.to_str().unwrap();
    r.driver
        .write
        .invoke(W::Create, json!({"path":path,"content":""}))
        .unwrap();
    let probes = r.faults.probes.load(Ordering::SeqCst);
    r.faults.drop_join.store(true, Ordering::SeqCst);
    let started = Instant::now();
    r.driver
        .write
        .invoke(
            W::Append,
            json!({"path":path,"offset":0,"data":STANDARD.encode(&data)}),
        )
        .unwrap();
    eprintln!("append took {:?}", started.elapsed());
    assert!(
        !r.faults.drop_join.load(Ordering::SeqCst),
        "no join was sent"
    );
    assert!(
        r.faults.probes.load(Ordering::SeqCst) > probes,
        "the lost join was never noticed"
    );
    assert_eq!(fs::read(&target).unwrap(), data);
    // Uploading the pieces, one timeout at the latency, a resync and a
    // slow join of about 2.5 s: well under this.
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

/// A join whose loop was damaged so that it never ends (here its counter
/// no longer advances) prints `PROGRESS` without end. The host credits at
/// most one per piece and then the allowance for the report, so the wait
/// ends, the resync stops the loop, and the join sent again succeeds. The
/// test bounds its own time: a wait that never ends fails it instead of
/// hanging it.
#[test]
fn serial_endless_join_of_an_upload_is_given_up() {
    let r = build(Opts {
        latency: Duration::from_millis(700),
        slow_join: Some(Duration::from_millis(60)),
        ..Opts::default()
    });
    let data = random_bytes(&r.faults, 16 * 1024);
    let target = r.dir.join("endless.bin");
    let path = target.to_str().unwrap().to_string();
    r.driver
        .write
        .invoke(W::Create, json!({"path":path,"content":""}))
        .unwrap();
    let probes = r.faults.probes.load(Ordering::SeqCst);
    r.faults.endless_join.store(true, Ordering::SeqCst);
    let transport = r.transport.clone();
    let r = Arc::new(r);
    let (done, result) = std::sync::mpsc::channel();
    let started = Instant::now();
    {
        let (r, data, path) = (r.clone(), data.clone(), path.clone());
        std::thread::spawn(move || {
            let out = r.driver.write.invoke(
                W::Append,
                json!({"path":path,"offset":0,"data":STANDARD.encode(&data)}),
            );
            let _ = done.send(out.map(|_| ()).map_err(|e| e.to_string()));
        });
    }
    // Uploading the pieces, about 40 credited steps of 60 ms, the report's
    // allowance, a resync and a second join: well under this.
    let bound = Duration::from_secs(40);
    let out = match result.recv_timeout(bound) {
        Ok(out) => out,
        Err(_) => {
            // Stops the wait (see `Rig::drop`) so the thread ends.
            transport.disconnect();
            panic!("the endless join was still awaited after {bound:?}");
        }
    };
    eprintln!("append took {:?}", started.elapsed());
    out.unwrap();
    assert!(
        !r.faults.endless_join.load(Ordering::SeqCst),
        "no join was sent"
    );
    assert!(
        r.faults.probes.load(Ordering::SeqCst) > probes,
        "the endless join was never given up"
    );
    assert_eq!(fs::read(&target).unwrap(), data);
}

/// Without a checksum tool, staged files are verified by reading them back.
/// A staged file longer than intended (here: 64 bytes appended on the
/// target right before the read-back, input length a multiple of the block
/// size) must be rejected, not accepted as a matching prefix.
#[test]
fn serial_readback_rejects_a_longer_staged_file() {
    let r = build(Opts {
        profile: Profile::Bare,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let spd = r.dir.join(&staging_dirs(&r.dir)[0]);
    *r.faults.on_write.lock().unwrap() = Some((
        |data| data.starts_with(b"o=0;") && data.windows(8).any(|w| w == b".i bs=64"),
        Box::new(move || {
            for entry in fs::read_dir(&spd).unwrap().flatten() {
                if entry.file_name().to_string_lossy().ends_with(".i") {
                    let mut file = fs::OpenOptions::new()
                        .append(true)
                        .open(entry.path())
                        .unwrap();
                    io::Write::write_all(&mut file, &[b'Z'; 64]).unwrap();
                }
            }
        }),
    ));
    let input: Vec<u8> = (0..640u32).map(|i| b'a' + (i % 26) as u8).collect();
    let out = r
        .transport
        .exec(
            "cat",
            ExecOptions {
                input: input.clone(),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        r.faults.on_write.lock().unwrap().is_none(),
        "the read-back hook never fired"
    );
    assert_eq!(
        out.stdout.len(),
        input.len(),
        "a longer staged file was accepted"
    );
    assert_eq!(out.stdout, input);
}

const E_ID_WRITE: &str = "Target 暫存目錄無法寫入執行編號，命令未執行；連線仍可使用";

/// The run id must be recorded in the high-water file before the command
/// starts; if that write fails (full disk, here a read-only `h` with its
/// temporary name blocked), the command must not run at all.
#[test]
fn serial_run_id_write_failure_never_runs_the_command() {
    let r = build(Opts {
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let spd = r.dir.join(&staging_dirs(&r.dir)[0]);
    let h = spd.join("h");
    let before: u64 = fs::read_to_string(&h).unwrap().trim().parse().unwrap();
    fs::set_permissions(&h, fs::Permissions::from_mode(0o444)).unwrap();
    fs::create_dir(spd.join("h.n")).unwrap();
    let runs = r.dir.join("runs");
    let command = format!("echo ran >>{}", runs.display());
    let result = r.transport.exec(&command, ExecOptions::default());
    let ran = fs::read_to_string(&runs).unwrap_or_default();
    let after: u64 = fs::read_to_string(&h).unwrap().trim().parse().unwrap_or(0);
    assert!(
        ran.is_empty(),
        "ran although its id was not recorded (h {before} -> {after}): {result:?}"
    );
    assert_eq!(after, before, "high-water mark changed or was truncated");
    assert_eq!(result.unwrap_err(), E_ID_WRITE);
    // Clear the obstacle: the session is still usable and runs exactly once.
    fs::remove_dir(spd.join("h.n")).unwrap();
    fs::set_permissions(&h, fs::Permissions::from_mode(0o644)).unwrap();
    let out = r.transport.exec(&command, ExecOptions::default()).unwrap();
    assert_eq!(out.code, 0);
    assert_eq!(fs::read_to_string(&runs).unwrap(), "ran\n");
    let last: u64 = fs::read_to_string(&h).unwrap().trim().parse().unwrap();
    assert!(last > before);
}

// ---- shell replaced, reboot, console round trip ----------------------------

const E_SHELL_REPLACED: &str =
    "Target shell 已登出或被取代，已返回主控台模式；請重新登入後再啟用 Serial GUI";
const E_REBOOTED: &str =
    "Target 已重新開機或回到登入提示，已返回主控台模式；請重新登入後再啟用 Serial GUI";
const E_BOOTING: &str =
    "Target 正在開機，未送出任何輸入；請等開機完成並登入 shell 後再啟用 Serial GUI";

#[test]
fn serial_takeover_waits_while_the_device_is_booting() {
    let r = build(Opts {
        takeover: false,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    std::thread::sleep(Duration::from_millis(200));
    // Kernel-style lines every 30 ms for about 2.4 s. The pattern is built
    // at run time so the echoed command line does not contain it.
    r.transport
        .terminal_write(
            "k='[    0.0000''00]'; i=0; while [ $i -lt 80 ]; do echo \"$k boot line $i\"; sleep 0.03; i=$((i+1)); done; echo boot-done-$((3+4))\r",
        )
        .unwrap();
    assert!(r.wait_terminal("boot line 5", Duration::from_secs(5)));
    let probes = r.faults.probes.load(Ordering::SeqCst);
    assert_eq!(r.transport.gui_mode(true).unwrap_err(), E_BOOTING);
    assert_eq!(r.faults.probes.load(Ordering::SeqCst), probes);
    assert!(!r.transport.gui_active() && r.transport.connected());
    assert!(r.wait_terminal("boot-done-7", Duration::from_secs(10)));
    r.transport.gui_mode(true).unwrap();
    let out = r.transport.exec("echo up", ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"up\n");
}

/// A takeover that fails while saving the tty settings (every `stty -g`
/// reply damaged) leaves no half-ready session behind: the next takeover
/// runs the whole setup (owner marker with boot id, stale staging cleanup).
#[test]
fn serial_failed_tty_save_leaves_the_next_takeover_complete_full_toolset() {
    failed_tty_save(Profile::Full);
}
#[test]
fn serial_failed_tty_save_leaves_the_next_takeover_complete_bare_toolset() {
    failed_tty_save(Profile::Bare);
}
fn failed_tty_save(profile: Profile) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let mut gone = Command::new("/usr/bin/true").spawn().unwrap();
    let gone_pid = gone.id();
    gone.wait().unwrap();
    let stale = dir.join(".shell-projection-serial-goneaaaa");
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("1.o"), "x").unwrap();
    fs::write(stale.join("o"), format!("{gone_pid} -\n")).unwrap();
    let r = build(Opts {
        profile,
        dir: Some(dir.clone()),
        takeover: false,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    std::thread::sleep(Duration::from_millis(100));
    r.faults.mangle_kind.store(b'G', Ordering::SeqCst);
    r.faults.mangle_count.store(1000, Ordering::SeqCst);
    let error = r.transport.gui_mode(true).unwrap_err();
    assert_eq!(error, E_RETRY, "{profile:?}");
    assert!(
        r.transport.connected() && !r.transport.gui_active(),
        "{profile:?}"
    );
    r.faults.mangle_count.store(0, Ordering::SeqCst);
    r.transport.gui_mode(true).unwrap();
    assert!(
        !stale.exists(),
        "{profile:?}: stale staging was not cleaned up"
    );
    let own: Vec<String> = staging_dirs(&dir);
    assert_eq!(own.len(), 1, "{profile:?}: {own:?}");
    let marker = fs::read_to_string(dir.join(&own[0]).join("o")).unwrap();
    assert_eq!(
        marker.split_whitespace().count(),
        2,
        "{profile:?}: owner marker without boot id: {marker:?}"
    );
    let out = r.transport.exec("echo up", ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"up\n", "{profile:?}");
}

#[test]
fn serial_replaced_shell_returns_to_console() {
    let mut r = build(Opts {
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    // Logout and a fresh login: a new shell on the same tty, no banner.
    r.replace_shell(None);
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    let error = r
        .transport
        .exec("echo hi", ExecOptions::default())
        .unwrap_err();
    assert_eq!(error, E_SHELL_REPLACED);
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(r.transport.connected(), "the link stays up");
    assert!(!r.transport.gui_active(), "back in console mode");
    assert!(r.notices().iter().any(|n| n == E_SHELL_REPLACED));
    // The console works again, and GUI mode can be re-enabled.
    r.transport
        .terminal_write("echo console-$((6*7))\r")
        .unwrap();
    assert!(r.wait_terminal("console-42", Duration::from_secs(5)));
    r.transport.gui_mode(true).unwrap();
    let out = r
        .transport
        .exec("echo again", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"again\n");
}

#[test]
fn serial_reboot_during_command_returns_to_console() {
    let mut r = build(Opts {
        profile: Profile::OpenWrt,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let transport = r.transport.clone();
    let started = Instant::now();
    let running = std::thread::spawn(move || {
        transport.exec(
            "sleep 20; echo late",
            ExecOptions {
                timeout: Duration::from_secs(40),
                ..Default::default()
            },
        )
    });
    std::thread::sleep(Duration::from_secs(2));
    let probes = r.faults.probes.load(Ordering::SeqCst);
    r.replace_shell(Some(
        "\r\n[    0.000000] Booting Linux on physical CPU 0x0\r\n[    0.000000] Linux version 6.12.0 (builder@buildhost)\r\nPlease press Enter to activate this console.\r\n",
    ));
    let error = running.join().unwrap().unwrap_err();
    assert_eq!(error, E_REBOOTED);
    // Nothing is typed into a restarting device (it could stop autoboot).
    assert_eq!(r.faults.probes.load(Ordering::SeqCst), probes);
    assert!(
        started.elapsed() < Duration::from_secs(18),
        "noticed before the command could have finished: {:?}",
        started.elapsed()
    );
    assert!(
        r.transport.connected() && !r.transport.gui_active(),
        "connected={} gui={} events={:?}",
        r.transport.connected(),
        r.transport.gui_active(),
        r.events.lock().unwrap()
    );
    assert!(r.notices().iter().any(|n| n == E_REBOOTED));
    r.transport.terminal_write("echo after-$((1+1))\r").unwrap();
    assert!(r.wait_terminal("after-2", Duration::from_secs(5)));
    r.transport.gui_mode(true).unwrap();
    let out = r
        .transport
        .exec("echo booted", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"booted\n");
}

#[test]
fn serial_gui_console_gui_round_trip() {
    let r = build(Opts {
        takeover: false,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let before = r.dir.join("stty-before");
    let after = r.dir.join("stty-after");
    std::thread::sleep(Duration::from_millis(200));
    r.transport
        .terminal_write(&format!(
            "stty -g >{}; echo saved-$((2+3))\r",
            before.display()
        ))
        .unwrap();
    assert!(r.wait_terminal("saved-5", Duration::from_secs(5)));
    r.transport.gui_mode(true).unwrap();
    assert!(r.transport.gui_active());
    assert_eq!(staging_dirs(&r.dir).len(), 1);
    assert!(
        r.transport.terminal_write("echo x\r").is_err(),
        "console paused"
    );
    let out = r
        .transport
        .exec("echo gui", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"gui\n");
    // Back to the console: staging removed, tty restored, stream resumes.
    r.transport.gui_mode(false).unwrap();
    assert!(!r.transport.gui_active());
    assert!(staging_dirs(&r.dir).is_empty());
    assert!(r.transport.exec("echo no", ExecOptions::default()).is_err());
    r.transport
        .terminal_write(&format!(
            "stty -g >{}; echo back-$((3+4))\r",
            after.display()
        ))
        .unwrap();
    assert!(r.wait_terminal("back-7", Duration::from_secs(5)));
    assert_eq!(
        fs::read_to_string(&before).unwrap(),
        fs::read_to_string(&after).unwrap(),
        "tty settings restored"
    );
    // ... and GUI mode again.
    r.transport.gui_mode(true).unwrap();
    let out = r
        .transport
        .exec("echo gui-again", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"gui-again\n");
}

#[test]
fn serial_takeover_waiting_for_release_keeps_gui_active() {
    use std::sync::mpsc;

    let r = build(Opts::default());
    let (restore_started, waiting) = mpsc::channel();
    let (resume, resume_rx) = mpsc::channel();
    // Pause the release at its first link write, with the protocol lock held.
    *r.faults.on_write.lock().unwrap() = Some((
        |_| true,
        Box::new(move || {
            restore_started.send(()).unwrap();
            resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }),
    ));
    std::thread::scope(|scope| {
        let release = scope.spawn(|| r.transport.gui_mode(false));
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        let (entering, enter_rx) = mpsc::channel();
        let transport = &r.transport;
        let enable = scope.spawn(move || {
            entering.send(()).unwrap();
            transport.gui_mode(true)
        });
        enter_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Give the competing caller time to reach the locked protocol.
        std::thread::sleep(Duration::from_millis(50));
        resume.send(()).unwrap();
        release.join().unwrap().unwrap();
        enable.join().unwrap().unwrap();
    });
    assert!(r.transport.gui_active());
    assert!(r.transport.terminal_write("echo console\r").is_err());
    let out = r
        .transport
        .exec("echo GUI", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"GUI\n");
}

// ---- long silent commands -------------------------------------------------

/// A healthy foreground command that prints nothing until it ends (the
/// shell reads no input meanwhile, so it answers no ping) must not pass for
/// a target that stopped reading: the result comes back and GUI mode stays,
/// with the operation layer's 60 s timeout and the default 2 s latency.
fn silent_commands(profile: Profile) {
    let r = build(Opts {
        profile,
        ..Opts::default()
    });
    for secs in [3u64, 15, 40] {
        let started = Instant::now();
        let result = r.driver.write.invoke(
            W::Run,
            json!({"command":format!("sleep {secs}; echo slept-{secs}"),"cwd":r.dir}),
        );
        let elapsed = started.elapsed();
        let v = result.unwrap_or_else(|e| {
            panic!(
                "{profile:?}: sleep {secs} failed after {elapsed:?}: {e}; gui={} connected={}",
                r.transport.gui_active(),
                r.transport.connected()
            )
        });
        assert_eq!(v["stdout"], format!("slept-{secs}\n"), "{profile:?}");
        assert_eq!(v["code"], 0, "{profile:?}");
        assert!(
            r.transport.connected() && r.transport.gui_active(),
            "{profile:?}: sleep {secs} left GUI mode"
        );
        assert!(
            elapsed < Duration::from_secs(secs + 15),
            "{profile:?}: sleep {secs} took {elapsed:?}"
        );
        eprintln!("{profile:?}: silent sleep {secs}: {elapsed:?}");
    }
    let out = r
        .transport
        .exec("echo after", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"after\n");
}
#[test]
fn serial_silent_long_commands_keep_gui_mode_full_toolset() {
    silent_commands(Profile::Full);
}
#[test]
fn serial_silent_long_commands_keep_gui_mode_openwrt_toolset() {
    silent_commands(Profile::OpenWrt);
}
#[test]
fn serial_silent_long_commands_keep_gui_mode_bare_toolset() {
    silent_commands(Profile::Bare);
}
#[test]
fn serial_silent_long_commands_keep_gui_mode_head_without_c_flag() {
    silent_commands(Profile::HeadWithoutC);
}

// ---- output copy on a full staging area -----------------------------------

/// stdout and stderr are captured to raw files, then copied for transfer. A
/// staging area with room for the raw capture but not for its copy as well
/// must not turn into a shorter output with exit code 0: it is reported as
/// a full staging area, saying that the command ran, and the session stays
/// usable.
fn output_copy_on_full_staging(profile: Profile) {
    let disk = SmallDisk::new();
    let r = build(Opts {
        profile,
        tmpdir: Some(disk.mount.clone()),
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    assert_eq!(
        staging_dirs(&disk.mount).len(),
        1,
        "staging must live on the small disk"
    );
    let size = 192 * 1024;
    let dd = format!("dd if=/dev/zero bs=1024 count={} 2>/dev/null", size / 1024);
    // A large stderr after a small stdout (on HFS+, a copy file cannot even
    // be created once the disk is full, so stdout must be the small one to
    // show a truncated copy), then a large stdout.
    let ran = r.dir.join("ran");
    let mark = format!("echo x >> {}", ran.display());
    let commands = [
        format!("{mark}; echo out; {{ {dd}; }} >&2"),
        format!("{mark}; {dd}"),
    ];
    let filler = disk.fill("output-filler", 256 * 1024);
    eprintln!(
        "{profile:?}: free after fill: {} bytes",
        available(&disk.mount)
    );
    for (runs, command) in commands.iter().enumerate() {
        match r.transport.exec(command, ExecOptions::default()) {
            Ok(out) => panic!(
                "{profile:?}: `{command}` returned {} stdout and {} stderr bytes (of {size}) with exit code {}",
                out.stdout.len(),
                out.stderr.len(),
                out.code
            ),
            Err(error) => assert!(
                error.starts_with(E_RAN_FULL) && error.contains("KiB"),
                "{profile:?}: {error}"
            ),
        }
        assert_eq!(
            fs::read_to_string(&ran).unwrap(),
            "x\n".repeat(runs + 1),
            "{profile:?}: the command ran exactly once"
        );
        assert!(r.transport.connected() && r.transport.gui_active());
    }
    let out = r
        .transport
        .exec("echo still-here", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"still-here\n");
    // With space again, the same commands return all of their output.
    for file in &filler {
        fs::remove_file(file).unwrap();
    }
    let out = r
        .transport
        .exec(&commands[0], ExecOptions::default())
        .unwrap();
    assert_eq!(
        (out.stdout.as_slice(), out.stderr.len(), out.code),
        (&b"out\n"[..], size, 0),
        "{profile:?}"
    );
    let out = r
        .transport
        .exec(&commands[1], ExecOptions::default())
        .unwrap();
    assert_eq!((out.stdout.len(), out.code), (size, 0), "{profile:?}");
    assert!(out.stdout.iter().all(|b| *b == 0));
}
#[test]
fn serial_output_copy_on_full_staging_is_reported_full_toolset() {
    output_copy_on_full_staging(Profile::Full);
}
/// The copy goes through `dd` here (`head -c` is rejected).
#[test]
fn serial_output_copy_on_full_staging_is_reported_head_without_c_flag() {
    output_copy_on_full_staging(Profile::HeadWithoutC);
}

// ---- stale staging: only what this tool provably created -------------------

/// Stale-staging cleanup at takeover removes a directory only if this tool
/// provably created it: exactly the generated name (the prefix and eight
/// lowercase letters), an owner marker, nothing but staging files in it,
/// and an owner that is gone. Anything else in a candidate directory (here
/// `$HOME`) stays, however old: in particular a user's own
/// `$HOME/.shell-projection-serial-notes`.
#[test]
fn serial_stale_staging_cleanup_never_removes_other_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let prefix = ".shell-projection-serial-";
    let mut gone = Command::new("/usr/bin/true").spawn().unwrap();
    let dead = gone.id();
    gone.wait().unwrap();
    let marker = format!("{dead} -\n");
    let marker = marker.as_str();
    type Fixture<'a> = (&'a str, Vec<(&'a str, &'a str)>);
    let keep: Vec<Fixture> = vec![
        // The reviewer's example: a user's directory, no marker.
        ("notes", vec![("todo.txt", "buy milk\n")]),
        // A generated-looking name without a marker.
        ("abcdefgh", vec![("photo.jpg", "jpeg")]),
        // A dead owner marker, but names this tool never generates.
        ("my-backup", vec![("o", marker), ("1.o", "x")]),
        ("abcdefg", vec![("o", marker)]),
        ("abcdefghi", vec![("o", marker)]),
        ("upperCas", vec![("o", marker)]),
        ("abcd1fgh", vec![("o", marker)]),
        // The generated name and a dead owner, but contents that are not
        // staging files.
        (
            "bcdefghi",
            vec![("o", marker), ("h", "3\n"), ("notes.txt", "mine\n")],
        ),
        ("cdefghij", vec![("o", marker), ("sub/keep.txt", "mine\n")]),
        ("defghijk", vec![("o", marker), ("3.s.x", "")]),
        ("ijklmnop", vec![("o", marker), (".profile", "mine\n")]),
        ("jklmnopq", vec![("o", "notapid\n"), ("h", "3\n")]),
    ];
    let reap: Vec<Fixture> = vec![
        // What dead sessions really leave behind.
        (
            "efghijkl",
            vec![
                ("o", marker),
                ("h", "3\n"),
                ("h.n", "3\n"),
                ("y", "gfmt1:cflag=4b00\n"),
                ("q", "done:0:2:x:0:x"),
                ("g", "echo\n"),
                ("g.0", "echo\n"),
                ("t", ""),
                ("p", ""),
                ("3.s", "echo hi\n"),
                ("3.s.0", "echo hi\n"),
                ("3.i.12", "in"),
                ("3.o", "hi\n"),
                ("3.e", ""),
                ("3.r", "0\n"),
                ("3.b", ""),
            ],
        ),
        ("fghijklm", vec![("o", marker)]),
    ];
    for (name, files) in keep.iter().chain(&reap) {
        let d = dir.join(format!("{prefix}{name}"));
        fs::create_dir(&d).unwrap();
        for (file, content) in files {
            let path = d.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
        }
    }
    // A symlink with the generated name, to a directory that looks stale.
    let elsewhere = dir.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("o"), marker).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join(format!("{prefix}ghijklmn"))).unwrap();
    // Everything is two days old or more.
    for name in staging_dirs(&dir) {
        let status = Command::new("/usr/bin/touch")
            .args(["-h", "-t", "202001010000"])
            .arg(dir.join(name))
            .status()
            .unwrap();
        assert!(status.success());
    }
    let r = build(Opts {
        dir: Some(dir.clone()),
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let names = staging_dirs(&dir);
    for (name, files) in &keep {
        let d = dir.join(format!("{prefix}{name}"));
        assert!(
            names.contains(&format!("{prefix}{name}")),
            "{name} removed: {names:?}"
        );
        for (file, content) in files {
            assert_eq!(
                fs::read_to_string(d.join(file)).unwrap(),
                *content,
                "{name}/{file}"
            );
        }
    }
    assert!(
        names.contains(&format!("{prefix}ghijklmn")),
        "symlink removed: {names:?}"
    );
    assert_eq!(fs::read_to_string(elsewhere.join("o")).unwrap(), marker);
    for (name, _) in &reap {
        assert!(
            !names.contains(&format!("{prefix}{name}")),
            "{name} kept: {names:?}"
        );
    }
    // The kept ones, the symlink and this session's own directory.
    assert_eq!(names.len(), keep.len() + 2, "{names:?}");
    let out = r.transport.exec("echo ok", ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"ok\n");
}

// ---- review findings: run evidence, staging ownership, boot, trace, UTF-8 --

const E_EVIDENCE_LOST: &str =
    "Serial 命令的執行紀錄在 Target 上遺失，結果未知，未重新執行；已返回主控台模式，請先查證再重試";

/// The one staging directory with an owner marker: the active session's.
fn active_staging(dir: &Path) -> PathBuf {
    let active: Vec<PathBuf> = staging_dirs(dir)
        .into_iter()
        .map(|n| dir.join(n))
        .filter(|d| d.join("o").is_file())
        .collect();
    assert_eq!(active.len(), 1, "{active:?}");
    active[0].clone()
}

/// Deletes every regular file in a staging directory (a cleaner on the
/// target that does not know the files are in use).
fn wipe_staging(spd: &Path) {
    for entry in fs::read_dir(spd).unwrap().flatten() {
        if entry.file_type().unwrap().is_file() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// A status query typed by the host (never inside an encoded upload).
fn status_query(line: &[u8]) -> bool {
    line.starts_with(b"x=${_spd:?}/") && line.windows(15).any(|w| w == b";if [ -f $x.r ]")
}

/// The evidence that a run started (its start mark, status file and the
/// high-water mark) is lost on the target while the staging directory and
/// the shell survive. "Not started" can then no longer be told from "ran
/// and its files were deleted": the outcome is unknown and the command must
/// never be sent again.
fn lost_evidence(profile: Profile) {
    let faults = Faults::new();
    let r = rig_with(profile, 0, Duration::from_millis(700), faults.clone());
    let spd = active_staging(&r.dir);
    // 1. The run finished, but both of its replies (started, status) were
    // lost, and then its files were deleted.
    let counter = r.dir.join("counter");
    faults.drop_b.store(1, Ordering::SeqCst);
    faults.drop_s.store(1, Ordering::SeqCst);
    let wiped = spd.clone();
    *faults.on_write.lock().unwrap() = Some((
        status_query,
        Box::new(move || {
            // Once the run has finished (its status file exists).
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end
                && !fs::read_dir(&wiped)
                    .unwrap()
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().ends_with(".r"))
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            wipe_staging(&wiped);
        }),
    ));
    let result = r.transport.exec(
        &format!("echo x >> {}; echo hi", counter.display()),
        ExecOptions::default(),
    );
    assert!(
        faults.on_write.lock().unwrap().is_none(),
        "{profile:?}: no status query was typed"
    );
    assert_eq!(
        fs::read_to_string(&counter).unwrap(),
        "x\n",
        "{profile:?}: ran again after its evidence was lost: {result:?}"
    );
    assert_eq!(result.unwrap_err(), E_EVIDENCE_LOST, "{profile:?}");
    assert!(r.transport.connected() && !r.transport.gui_active());
    assert!(r.notices().iter().any(|n| n == E_EVIDENCE_LOST));

    // 2. The run was acknowledged as started and timed out; its files are
    // gone when the host asks after the interrupt.
    r.transport.gui_mode(true).unwrap();
    let spd = active_staging(&r.dir);
    let counter = r.dir.join("counter2");
    *faults.on_write.lock().unwrap() = Some((status_query, Box::new(move || wipe_staging(&spd))));
    let result = r.transport.exec(
        &format!("echo x >> {}; sleep 30", counter.display()),
        ExecOptions {
            timeout: Duration::from_secs(2),
            ..Default::default()
        },
    );
    assert!(
        faults.on_write.lock().unwrap().is_none(),
        "{profile:?}: no status query was typed"
    );
    assert_eq!(
        fs::read_to_string(&counter).unwrap(),
        "x\n",
        "{profile:?}: ran again after a start acknowledgement: {result:?}"
    );
    assert_eq!(result.unwrap_err(), E_EVIDENCE_LOST, "{profile:?}");
    assert!(r.transport.connected() && !r.transport.gui_active());
    // A fresh session works.
    r.transport.gui_mode(true).unwrap();
    let out = r
        .transport
        .exec("echo again", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"again\n");
}
#[test]
fn serial_lost_run_evidence_is_never_rerun_full_toolset() {
    lost_evidence(Profile::Full);
}
#[test]
fn serial_lost_run_evidence_is_never_rerun_bare_toolset() {
    lost_evidence(Profile::Bare);
}

/// `dd` without `cat` is a supported toolset. A short script embedded in the
/// run request must still reach the target and run; it must never pass for
/// a command that ran (exit 0, no output) when it was not stored.
#[test]
fn serial_dd_without_cat_runs_the_real_command() {
    let r = build(Opts {
        profile: Profile::NoCat,
        takeover: false,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    std::thread::sleep(Duration::from_millis(100));
    r.transport.gui_mode(true).unwrap();
    let ran = r.dir.join("ran");
    let result = r.transport.exec(
        &format!("echo x >> {}; echo hi", ran.display()),
        ExecOptions::default(),
    );
    assert_eq!(
        fs::read_to_string(&ran).unwrap_or_default(),
        "x\n",
        "the command did not run: {result:?}"
    );
    let out = result.unwrap();
    assert_eq!((out.stdout.as_slice(), out.code), (&b"hi\n"[..], 0));
    let out = r
        .transport
        .exec(
            "read a; echo got-$a",
            ExecOptions {
                input: b"value\n".to_vec(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(out.stdout, b"got-value\n");
}

/// Without `wc` and without a checksum tool, output blocks are verified by
/// reading them twice. A read of the staged output that fails on the target
/// (here: the file becomes unreadable after the first block) gives the same
/// short answer twice; it must not pass for the end of the output.
#[test]
fn serial_output_read_error_is_not_end_of_file() {
    let r = build(Opts {
        profile: Profile::NoWc,
        takeover: false,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    std::thread::sleep(Duration::from_millis(100));
    r.transport.gui_mode(true).unwrap();
    let spd = active_staging(&r.dir);
    *r.faults.on_write.lock().unwrap() = Some((
        |line| {
            line.starts_with(b"o=")
                && !line.starts_with(b"o=0;")
                && line.windows(8).any(|w| w == b".o bs=64")
        },
        Box::new(move || {
            for entry in fs::read_dir(&spd).unwrap().flatten() {
                if entry.file_name().to_string_lossy().ends_with(".o") {
                    fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o000)).unwrap();
                }
            }
        }),
    ));
    let ran = r.dir.join("ran");
    // About 13 KB: more than one read (at most 64 blocks of 64 bytes).
    let lines = 400;
    let result = r.transport.exec(
        &format!(
            "echo x >> {}; i=0; while [ $i -lt {lines} ]; do echo line-$i-0123456789abcdefghij; i=$((i+1)); done",
            ran.display()
        ),
        ExecOptions::default(),
    );
    assert!(
        r.faults.on_write.lock().unwrap().is_none(),
        "the output was read in one block"
    );
    assert_eq!(fs::read_to_string(&ran).unwrap(), "x\n");
    match result {
        Ok(out) => panic!(
            "{} bytes of output returned as complete (exit {}): {:?}",
            out.stdout.len(),
            out.code,
            String::from_utf8_lossy(&out.stdout[out.stdout.len().saturating_sub(40)..])
        ),
        Err(error) => assert_eq!(error, E_OUTPUT_LOST),
    }
    assert!(r.transport.connected() && r.transport.gui_active());
    let out = r
        .transport
        .exec("echo next", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"next\n");
}

/// Back to the console removes only what this tool created in its active
/// staging directory (staging files, by name, regular files only), then the
/// directory if it is empty. Anything else stays, and so does the directory.
#[test]
fn serial_release_removes_only_staging_files() {
    let r = build(Opts {
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let spd = active_staging(&r.dir);
    let out = r.transport.exec("echo hi", ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"hi\n");
    let staged: Vec<String> = fs::read_dir(&spd)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(staged.iter().any(|n| n == "h"), "{staged:?}");
    fs::write(spd.join("notes.txt"), "mine\n").unwrap();
    fs::create_dir(spd.join("keep")).unwrap();
    fs::write(spd.join("keep").join("file"), "mine\n").unwrap();
    let outside = r.dir.join("outside.txt");
    fs::write(&outside, "outside\n").unwrap();
    std::os::unix::fs::symlink(&outside, spd.join("9.o")).unwrap();
    r.transport.gui_mode(false).unwrap();
    assert!(
        spd.is_dir(),
        "the directory with foreign content was removed"
    );
    assert_eq!(fs::read_to_string(spd.join("notes.txt")).unwrap(), "mine\n");
    assert_eq!(
        fs::read_to_string(spd.join("keep").join("file")).unwrap(),
        "mine\n"
    );
    assert!(fs::symlink_metadata(spd.join("9.o")).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "outside\n");
    for name in &staged {
        assert!(!spd.join(name).exists(), "staging file {name} left behind");
    }
    // A session whose directory holds only staging files leaves nothing.
    r.transport.gui_mode(true).unwrap();
    let out = r.transport.exec("echo hi", ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"hi\n");
    r.transport.gui_mode(false).unwrap();
    assert_eq!(
        staging_dirs(&r.dir),
        vec![spd.file_name().unwrap().to_string_lossy().into_owned()]
    );
}

/// A takeover never adopts a directory it did not create, even one with the
/// name an earlier session of the same connection used.
#[test]
fn serial_takeover_never_adopts_an_existing_directory() {
    let r = build(Opts {
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let first = active_staging(&r.dir);
    r.transport.gui_mode(false).unwrap();
    fs::create_dir_all(&first).unwrap();
    fs::write(first.join("mine.txt"), "mine\n").unwrap();
    r.transport.gui_mode(true).unwrap();
    let names = staging_dirs(&r.dir);
    assert_eq!(names.len(), 2, "adopted {first:?}: {names:?}");
    let out = r.transport.exec("echo hi", ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"hi\n");
    r.transport.gui_mode(false).unwrap();
    assert_eq!(
        fs::read_to_string(first.join("mine.txt")).unwrap(),
        "mine\n"
    );
    assert_eq!(
        staging_dirs(&r.dir),
        vec![first.file_name().unwrap().to_string_lossy().into_owned()]
    );
}

/// A bootloader that printed its countdown and now waits silently for a key
/// must not get one: the takeover goes by what the console showed before,
/// not only by the last 100 ms, and types nothing.
#[test]
fn serial_takeover_waits_for_a_silent_bootloader() {
    let r = build(Opts {
        takeover: false,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    std::thread::sleep(Duration::from_millis(200));
    // Built at run time, so the echoed command line does not contain it.
    r.transport
        .terminal_write(
            "b=U-Bo; printf \"${b}ot 2024.01\\r\\n\\r\\nHit any key to stop auto%s:  3 \" boot; sleep 4; echo; echo boot-done-$((3+4))\r",
        )
        .unwrap();
    assert!(r.wait_terminal("stop autoboot", Duration::from_secs(5)));
    let sent = r.faults.tx_bytes.load(Ordering::SeqCst);
    let result = r.transport.gui_mode(true);
    assert_eq!(
        r.faults.tx_bytes.load(Ordering::SeqCst),
        sent,
        "typed into a waiting bootloader: {result:?}"
    );
    assert_eq!(result.unwrap_err(), E_BOOTING);
    assert!(!r.transport.gui_active() && r.transport.connected());
    // The shell prompt after it shows that the boot is over.
    assert!(r.wait_terminal("boot-done-7", Duration::from_secs(10)));
    r.transport.gui_mode(true).unwrap();
    let out = r.transport.exec("echo up", ExecOptions::default()).unwrap();
    assert_eq!(out.stdout, b"up\n");
}

/// Child-process side of `serial_trace_logs_no_payload` (a no-op in a
/// normal run).
#[test]
fn serial_trace_helper() {
    if std::env::var_os("SP_TRACE_HELPER").is_none() {
        return;
    }
    let r = build(Opts {
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let out = r
        .transport
        .exec("printf %s SP-TRACE-SECRET-$((6*7))", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"SP-TRACE-SECRET-42");
    println!("TRACE-STAGING:{}", active_staging(&r.dir).display());
}

/// The opt-in protocol trace names frame kinds and lengths only: no command
/// text, no output, no staging path.
#[test]
fn serial_trace_logs_no_payload() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "serial_trace_helper",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("SP_TRACE_HELPER", "1")
        .env("SHELL_PROJECTION_SERIAL_TRACE", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "helper failed: {stdout}\n{stderr}");
    let staging = stdout
        .lines()
        .find_map(|l| l.split("TRACE-STAGING:").nth(1))
        .expect("helper printed no staging path")
        .trim()
        .to_string();
    let id = &staging[staging.len() - 8..];
    let secret = STANDARD.encode(b"SP-TRACE-SECRET-42");
    let traced: Vec<&str> = stderr.lines().filter(|l| l.starts_with("serial")).collect();
    assert!(traced.len() > 10, "no trace: {stderr}");
    for line in &traced {
        for bad in ["SP-TRACE-SECRET", &secret[..12], "_spd", "printf", id] {
            assert!(!line.contains(bad), "trace shows {bad:?}: {line}");
        }
    }
}

/// A multibyte character split across two reads of the console reaches the
/// console stream whole, as over SSH.
#[test]
fn serial_console_keeps_characters_split_across_reads() {
    let r = build(Opts {
        takeover: false,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    std::thread::sleep(Duration::from_millis(200));
    r.transport
        .terminal_write("printf 'A\\344\\270'; sleep 0.5; printf '\\255B-%s\\n' $((5*5))\r")
        .unwrap();
    assert!(r.wait_terminal("B-25", Duration::from_secs(5)));
    let text = r.terminal_text();
    assert!(text.contains("A中B-25"), "{text:?}");
}

// ---- review round: run acknowledgement, empty streams, boot, cleanup, races --

/// The kind byte of a reply frame has no checksum of its own. Line noise
/// that turns the run's start acknowledgement (`B`) into "the run id could
/// not be recorded" (`Z`) must not make a command that ran pass for one that
/// did not run: a caller would run it again.
fn corrupted_start_ack(profile: Profile) {
    let r = build(Opts {
        profile,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let runs = r.dir.join("runs");
    r.faults.retype_from.store(b'B', Ordering::SeqCst);
    r.faults.retype_to.store(b'Z', Ordering::SeqCst);
    r.faults.retype_count.store(1, Ordering::SeqCst);
    let result = r.transport.exec(
        &format!("echo ran >>{}; echo hi", runs.display()),
        ExecOptions::default(),
    );
    assert_eq!(
        r.faults.retype_count.load(Ordering::SeqCst),
        0,
        "{profile:?}: no start acknowledgement arrived"
    );
    assert_eq!(
        fs::read_to_string(&runs).unwrap_or_default(),
        "ran\n",
        "{profile:?}: {result:?}"
    );
    let out = result.unwrap_or_else(|e| panic!("{profile:?}: a command that ran failed: {e}"));
    assert_eq!((out.stdout.as_slice(), out.code), (&b"hi\n"[..], 0));
    assert!(r.transport.connected() && r.transport.gui_active());
}
#[test]
fn serial_corrupted_start_ack_is_resolved_by_the_run_status_full_toolset() {
    corrupted_start_ack(Profile::Full);
}
#[test]
fn serial_corrupted_start_ack_is_resolved_by_the_run_status_openwrt_toolset() {
    corrupted_start_ack(Profile::OpenWrt);
}
#[test]
fn serial_corrupted_start_ack_is_resolved_by_the_run_status_bare_toolset() {
    corrupted_start_ack(Profile::Bare);
}

/// A finished run whose saved stdout disappeared while its completion
/// record survived: output is never returned truncated, so this is never an
/// empty stdout with the exit code. Without `wc` (and without a checksum
/// tool) the status only says whether a stream is empty; with `wc` it gives
/// the length. The run's own status reply is dropped so that the host asks,
/// and the file is deleted right before it does.
fn missing_output_file(profile: Profile) {
    let r = build(Opts {
        profile,
        takeover: false,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    std::thread::sleep(Duration::from_millis(100));
    r.transport.gui_mode(true).unwrap();
    let spd = active_staging(&r.dir);
    r.faults.drop_s.store(1, Ordering::SeqCst);
    *r.faults.on_write.lock().unwrap() = Some((
        status_query,
        Box::new(move || {
            for entry in fs::read_dir(&spd).unwrap().flatten() {
                if entry.file_name().to_string_lossy().ends_with(".o") {
                    fs::remove_file(entry.path()).unwrap();
                }
            }
        }),
    ));
    let ran = r.dir.join("ran");
    let result = r.transport.exec(
        &format!("echo x >> {}; echo hello", ran.display()),
        ExecOptions {
            timeout: Duration::from_secs(5),
            ..Default::default()
        },
    );
    assert!(
        r.faults.on_write.lock().unwrap().is_none(),
        "{profile:?}: no status query was typed"
    );
    assert_eq!(fs::read_to_string(&ran).unwrap(), "x\n", "{profile:?}");
    match result {
        Ok(out) => panic!(
            "{profile:?}: lost output returned as {} bytes of stdout with exit code {}",
            out.stdout.len(),
            out.code
        ),
        Err(error) => assert_eq!(error, E_OUTPUT_LOST, "{profile:?}"),
    }
    assert!(r.transport.connected() && r.transport.gui_active());
    let out = r
        .transport
        .exec("echo next", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"next\n");
}
#[test]
fn serial_missing_output_file_is_never_an_empty_stream_without_wc() {
    missing_output_file(Profile::NoWc);
}
#[test]
fn serial_missing_output_file_is_never_an_empty_stream_full_toolset() {
    missing_output_file(Profile::Full);
}
#[test]
fn serial_missing_output_file_is_never_an_empty_stream_openwrt_toolset() {
    missing_output_file(Profile::OpenWrt);
}

/// A reboot banner that arrives while a long line is being typed piece by
/// piece stops the typing: nothing more is written once the console showed
/// that the device is restarting.
fn boot_banner_between_pieces(profile: Profile) {
    let r = build(Opts {
        profile,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let console = fs::File::from(r._slave.try_clone().unwrap());
    let faults = r.faults.clone();
    let typed = Arc::new(AtomicU64::new(u64::MAX));
    let seen = typed.clone();
    *r.faults.on_write.lock().unwrap() = Some((
        // The first piece of the first staged piece of the run request.
        |line| line.starts_with(b"f=${_spd:?}/g."),
        Box::new(move || {
            let mut console = console;
            io::Write::write_all(
                &mut console,
                b"\r\n[    0.000000] Booting Linux on physical CPU 0x0\r\n",
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(100));
            // Everything written so far, the piece being written included.
            seen.store(faults.tx_bytes.load(Ordering::SeqCst), Ordering::SeqCst);
        }),
    ));
    let result = r.transport.exec("echo hi", ExecOptions::default());
    let at_banner = typed.load(Ordering::SeqCst);
    assert_ne!(
        at_banner,
        u64::MAX,
        "{profile:?}: the run request was never typed"
    );
    assert_eq!(
        r.faults.tx_bytes.load(Ordering::SeqCst) - at_banner,
        0,
        "{profile:?}: typed on after the boot banner: {result:?}"
    );
    assert_eq!(result.unwrap_err(), E_REBOOTED, "{profile:?}");
    assert!(r.transport.connected() && !r.transport.gui_active());
}
#[test]
fn serial_boot_banner_between_pieces_stops_typing_full_toolset() {
    boot_banner_between_pieces(Profile::Full);
}
#[test]
fn serial_boot_banner_between_pieces_stops_typing_bare_toolset() {
    boot_banner_between_pieces(Profile::Bare);
}

/// The run files of the previous command are removed by exact staging name
/// only: a file in the staging directory that merely starts with the run id
/// (`12.notes`) is not this tool's and stays.
fn previous_run_cleanup(profile: Profile) {
    let r = build(Opts {
        profile,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let spd = active_staging(&r.dir);
    let out = r
        .transport
        .exec("echo one", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"one\n");
    let xid: u64 = fs::read_dir(&spd)
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".r").and_then(|id| id.parse().ok())
        })
        .max()
        .expect("no status file of the run");
    let foreign = [
        format!("{xid}.notes"),
        format!("{xid}.s.notes"),
        format!("{xid}.o.1"),
        format!("{xid}.ss"),
    ];
    for name in &foreign {
        fs::write(spd.join(name), "mine\n").unwrap();
    }
    let out = r
        .transport
        .exec("echo two", ExecOptions::default())
        .unwrap();
    assert_eq!(out.stdout, b"two\n");
    for name in &foreign {
        assert_eq!(
            fs::read_to_string(spd.join(name)).unwrap_or_default(),
            "mine\n",
            "{profile:?}: {name} was removed"
        );
    }
    for own in ["r", "o", "e", "b"] {
        assert!(
            !spd.join(format!("{xid}.{own}")).exists(),
            "{profile:?}: {xid}.{own} of the previous run left behind"
        );
    }
}
#[test]
fn serial_previous_run_cleanup_removes_only_staging_names_full_toolset() {
    previous_run_cleanup(Profile::Full);
}
#[test]
fn serial_previous_run_cleanup_removes_only_staging_names_openwrt_toolset() {
    previous_run_cleanup(Profile::OpenWrt);
}
#[test]
fn serial_previous_run_cleanup_removes_only_staging_names_bare_toolset() {
    previous_run_cleanup(Profile::Bare);
}

/// The cleanup after a full staging area removes staging files by exact
/// name too: names the generated-name rule rejects stay, even where a
/// shorter pattern (`[0-9]*.s`, `g.[0-9]*`) would match them.
#[test]
fn serial_full_staging_cleanup_removes_only_staging_names() {
    let disk = SmallDisk::new();
    let r = build(Opts {
        tmpdir: Some(disk.mount.clone()),
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let spd = active_staging(&disk.mount);
    // Ids no run of this test reaches (the previous run's cleanup is
    // another test's subject).
    let foreign = [
        "999999.notes.s",
        "1x.o",
        "g.1x",
        "999999.s.1x",
        "999999.i.2.4",
    ];
    for name in foreign {
        fs::write(spd.join(name), "mine\n").unwrap();
    }
    let fillers = disk.fill("filler", 96 * 1024);
    let data = random_bytes(&r.faults, 300 * 1024);
    let target = r.dir.join("big.bin");
    let error = write_binary(&r.driver, target.to_str().unwrap(), &data).unwrap_err();
    assert!(error.starts_with(E_FULL), "{error}");
    assert!(r.transport.connected() && r.transport.gui_active());
    for name in foreign {
        assert_eq!(
            fs::read_to_string(spd.join(name)).unwrap_or_default(),
            "mine\n",
            "{name} was removed"
        );
    }
    let left: Vec<String> = fs::read_dir(&spd)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !foreign.contains(&n.as_str()))
        .collect();
    assert!(
        left.iter()
            .all(|n| ["h", "h.n", "o", "q", "y"].contains(&n.as_str())),
        "{left:?}"
    );
    for file in &fillers {
        let _ = fs::remove_file(file);
    }
}

/// Two disconnects at the same time: one of them restores and closes, and
/// the disconnection is reported once.
#[test]
fn serial_concurrent_disconnects_report_once() {
    let r = build(Opts {
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let callers: Vec<_> = (0..2)
        .map(|_| {
            let (transport, barrier) = (r.transport.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                transport.disconnect();
            })
        })
        .collect();
    for caller in callers {
        caller.join().unwrap();
    }
    assert!(!r.transport.connected());
    let reported = r
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| *e == "D")
        .count();
    assert_eq!(reported, 1, "{:?}", r.events.lock().unwrap());
}

/// Console input typed while a takeover is under way is not refused as "GUI
/// mode active" when the takeover then fails: GUI mode never became active.
#[test]
fn serial_console_input_during_a_failed_takeover_is_not_refused() {
    let r = build(Opts {
        takeover: false,
        latency: Duration::from_millis(700),
        ..Opts::default()
    });
    std::thread::sleep(Duration::from_millis(200));
    // Kernel-style lines for about 2.4 s: the takeover finds a booting
    // device (after listening for at least 100 ms) and fails.
    r.transport
        .terminal_write(
            "k='[    0.0000''00]'; i=0; while [ $i -lt 80 ]; do echo \"$k boot line $i\"; sleep 0.03; i=$((i+1)); done; echo boot-done-$((3+4))\r",
        )
        .unwrap();
    assert!(r.wait_terminal("boot line 5", Duration::from_secs(5)));
    let transport = r.transport.clone();
    let takeover = std::thread::spawn(move || transport.gui_mode(true));
    std::thread::sleep(Duration::from_millis(40));
    // Nothing is typed (an empty write): only the check is exercised.
    let typed = r.transport.terminal_write("");
    assert_eq!(takeover.join().unwrap().unwrap_err(), E_BOOTING);
    assert!(
        typed.is_ok(),
        "console input refused during a takeover that failed: {typed:?}"
    );
    assert!(!r.transport.gui_active() && r.transport.connected());
    assert!(r.wait_terminal("boot-done-7", Duration::from_secs(10)));
    r.transport.gui_mode(true).unwrap();
    assert!(
        r.transport.terminal_write("echo x\r").is_err(),
        "console input accepted while GUI mode is active"
    );
}

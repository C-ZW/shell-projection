//! Verified, staged command protocol over a login shell on a serial console.
//!
//! Design summary (see docs/drivers.md for the user-facing description):
//! - Every line sent to the target is short (here-document body lines at most
//!   `LINE` characters, command lines under 500 bytes), and everything the
//!   host sends before the target answers (one "frame") is at most ~900 bytes,
//!   below small tty input queues. Lines contain no shell quote characters, so a
//!   corrupted or dropped byte cannot open a quote that a later line closes.
//!   Payloads travel inside `<<\:` here-documents, which the shell never runs.
//! - Codecs are negotiated at takeover. Upload: `base64 -d`, else `printf`
//!   octal escapes (built into every POSIX shell). Download: `base64`, else
//!   `od -An -v -tx1`, else `hexdump`.
//! - Checksums are negotiated too: `cksum`, else `sha256sum`, else `md5sum`.
//!   Without any of them, uploads are verified by reading the stored bytes back
//!   to the host, and downloads by reading each block twice.
//! - Target replies are frames `RS kind tag ':' fields... US`, emitted with
//!   `printf \\036...\\037`, so the tty echo of the command line (which contains
//!   the literal text `\\036`) never looks like a frame. Bytes between frames
//!   (prompts, printk lines, `ESC[6n`, echo) are ignored.
//! - Anything that can change state beyond a staging file is *guarded*: its
//!   text is stored in a staging file, verified (checksum on the target, or
//!   read back by the host), and only then sourced.
//! - Commands are staged: script and stdin are uploaded in acknowledged chunks
//!   (one file per chunk, so duplicates are harmless), verified, then run once
//!   (enforced by a per-session high-water mark) with output captured to a
//!   stdout and stderr files (no pipe, so background children cannot delay
//!   it) and the exit status written to a status file. The host pulls both
//!   streams in verified blocks; an empty stream costs no exchange.
//! - Failures are graded (`Fail`): soft (retries ran out, shell still
//!   answers), console (session marker gone: logout, reboot), fatal/link.
use super::link::{ClosedLink, SerialLink};
use crate::transport::CommandOutput;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest as _, Sha256};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const RS: u8 = 0x1e;
const US: u8 = 0x1f;
/// Maximum characters of one here-document body line.
const LINE: usize = 300;
/// Maximum bytes sent before the target answers.
const FRAME: usize = 900;
/// Ends a here-document body: the delimiter line, then a spare one in case
/// line noise hit the first (on its own, `:` is a no-op command).
const HEREDOC_END: &str = ":\r:\r";
const MAX_FRAME_IN: usize = 512 * 1024;
const TRIES: usize = 8;
/// Download block unit (dd bs). Small, so block counts can adapt finely.
const BLOCK: usize = 64;
const RUN_ATTEMPTS: usize = 4;
const STAGING_PREFIX: &str = ".shell-projection-serial-";
const CANDIDATES: &str = "${TMPDIR:-/tmp} /tmp /var/tmp /run /dev/shm $HOME /";

pub(super) const E_SYNC: &str = "Serial 無法與 Target shell 同步，請確認已登入 shell";
pub(super) const E_BOOTING: &str =
    "Target 正在開機，未送出任何輸入；請等開機完成並登入 shell 後再啟用 Serial GUI";
pub(super) const E_NO_CODEC: &str = "Target 缺少 base64、od 或 hexdump，無法啟用 Serial GUI 模式";
pub(super) const E_NO_TOOLS: &str =
    "Target 缺少 Serial 傳輸必要工具（printf、cat 或 dd、rm、mv、mkdir）";
pub(super) const E_NO_STAGING: &str =
    "Target 沒有可寫入的暫存目錄（/tmp、/var/tmp、/run、/dev/shm、$HOME、/）";
pub(super) const E_EXHAUSTED: &str = "Serial 傳輸重試次數已用盡，已關閉連線";
pub(super) const E_UNKNOWN: &str = "Serial 逾時或中斷，結果未知；已關閉連線";
pub(super) const E_TIMEOUT: &str = "Serial 命令逾時，已中斷命令";
pub(super) const E_NO_STATUS: &str = "Serial 命令已執行，但無法取得結束狀態";
pub(super) const E_NOT_RUN: &str = "Serial 命令未能送達 Target，未執行";
pub(super) const E_OUTPUT: &str = "Serial 命令輸出超過限制";
/// Soft failures: retries ran out, but the shell answered a resync afterwards.
pub(super) const E_RETRY: &str =
    "Serial 傳輸錯誤過多，操作未完成也未執行命令；連線仍可使用，請重試";
pub(super) const E_RETRY_UNKNOWN: &str =
    "Serial 傳輸錯誤過多，命令結果未知；連線仍可使用，請先查證再重試";
pub(super) const E_OUTPUT_LOST: &str = "Serial 命令已執行，但輸出未能完整取回；連線仍可使用";
/// Console fallbacks: the session stays connected, GUI mode is left.
pub(super) const E_SHELL_REPLACED: &str =
    "Target shell 已登出或被取代，已返回主控台模式；請重新登入後再啟用 Serial GUI";
pub(super) const E_REBOOTED: &str =
    "Target 已重新開機或回到登入提示，已返回主控台模式；請重新登入後再啟用 Serial GUI";
/// The target stopped taking input (a console closed during shutdown or
/// reboot, flow control held off): what it had not taken was discarded.
pub(super) const E_NOT_READING: &str = "Target 沒有讀取 Serial 輸入（可能正在關機或重新開機），已捨棄未送達的輸入並返回主控台模式；請等 Target 就緒後再啟用 Serial GUI";
/// Staging write failure (full disk, quota, read-only): formatted with the
/// directory and free space.
pub(super) const E_STAGING_FULL: &str = "Target 暫存目錄無法寫入（空間不足？）";
/// The run id could not be recorded in the high-water file: nothing ran.
pub(super) const E_ID_WRITE: &str = "Target 暫存目錄無法寫入執行編號，命令未執行；連線仍可使用";

pub(super) enum Fail {
    /// The byte link failed: disconnect.
    Link(String),
    /// Protocol state cannot be trusted any more: disconnect.
    Fatal(String),
    /// Reported to the caller; the session stays usable.
    Soft(String),
    /// The shell behind the console is gone (logout, reboot, replaced): GUI
    /// mode is left and the console stream resumes; the link stays open.
    Console(String),
}

/// An I/O error on the byte link is a link failure.
impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::Link(e.to_string())
    }
}

/// Result of waiting for one reply frame.
enum Wait<R> {
    Got(R),
    Timeout,
    /// A damaged frame arrived after the request: retry without waiting.
    Broken,
}

/// Text that only appears when the device rebooted or a login prompt replaced
/// the shell: [`BOOT_IN_PROGRESS`] and these prompts. None of it can occur in
/// an echoed protocol line (bodies are base64 or octal escapes, where `:` and
/// space are escaped).
const LOGIN_PROMPTS: [&str; 3] = [
    "login: ",
    "Password: ",
    "Please press Enter to activate this console",
];
/// Printed while the device is restarting (bootloader or kernel), before any
/// shell or login prompt exists. Input then lands in a bootloader ("Hit any
/// key to stop autoboot") or an early boot prompt, so the transport must not
/// type probes into it.
const BOOT_IN_PROGRESS: [&str; 6] = [
    "Booting Linux",
    "Linux version ",
    "U-Boot ",
    "[    0.000000]",
    "reboot: Restarting system",
    "Restarting system.",
];
const SEEN_MAX: usize = 16 * 1024;
/// Kernel log lines stamped earlier than this after power-on mean the device
/// is still booting, even when none of [`BOOT_IN_PROGRESS`] is in view (the
/// first lines scrolled by before the transport looked).
const EARLY_UPTIME_S: u64 = 30;

/// True if `text` holds at least two kernel log lines (`[    1.234567]
/// ...`) stamped earlier than [`EARLY_UPTIME_S`]. Two, so that one line
/// altered by line noise cannot pass for a boot.
fn early_kernel_lines(text: &str) -> bool {
    let early = text.match_indices('[').filter(|(at, _)| {
        let rest = &text[at + 1..];
        let Some(end) = rest.find(']') else {
            return false;
        };
        let stamp = rest[..end].trim_start_matches(' ');
        let Some((secs, frac)) = stamp.split_once('.') else {
            return false;
        };
        end >= 12
            && !secs.is_empty()
            && secs.bytes().all(|b| b.is_ascii_digit())
            && frac.len() == 6
            && frac.bytes().all(|b| b.is_ascii_digit())
            && secs.parse::<u64>().is_ok_and(|s| s < EARLY_UPTIME_S)
    });
    early.count() >= 2
}
/// Largest piece written before the transport checks that the target took
/// the previous one; each request starts with a smaller piece.
const PIECE: usize = 128;
const FIRST_PIECE: usize = 16;
/// How long a target may take no input at all before what is queued for it
/// is discarded. QEMU notices a reopened pty only on its next once-a-second
/// poll and takes no input until then.
const STALL: Duration = Duration::from_millis(2500);
/// After this long without a byte from the target, a new line is typed only
/// once the target answers `PING` (it may have stopped reading meanwhile).
const IDLE: Duration = Duration::from_millis(500);
/// One byte: a shell answers it with its prompt (and with the echo, if echo
/// is on). One byte is also all a QEMU guest that stopped reading can be
/// given without losing its console input (see `send`).
const PING: &[u8] = b"\r";
/// After the target was found not reading, nothing more is typed until it
/// prints something or this much time has passed.
const MUTE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DigestTool {
    Cksum,
    Sha256,
    Md5,
}
impl DigestTool {
    fn name(self) -> &'static str {
        match self {
            Self::Cksum => "cksum",
            Self::Sha256 => "sha256sum",
            Self::Md5 => "md5sum",
        }
    }
    /// The first output token the target tool prints for `data`.
    pub fn digest(self, data: &[u8]) -> String {
        match self {
            Self::Cksum => posix_cksum(data).to_string(),
            Self::Sha256 => format!("{:x}", Sha256::digest(data)),
            Self::Md5 => format!("{:x}", md5::Md5::digest(data)),
        }
    }
}

/// POSIX `cksum`: CRC-32/CKSUM (crc-catalog) over the data followed by its
/// length in octets, least significant first, without leading zero octets.
pub fn posix_cksum(data: &[u8]) -> u32 {
    const CKSUM: crc::Crc<u32> = crc::Crc::<u32>::new(&crc::CRC_32_CKSUM);
    let mut digest = CKSUM.digest();
    digest.update(data);
    let mut n = data.len() as u64;
    while n > 0 {
        digest.update(&[(n & 0xff) as u8]);
        n >>= 8;
    }
    digest.finalize()
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Up {
    Base64,
    Printf,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Down {
    Base64,
    Od,
    Hexdump,
}

/// Capabilities negotiated at takeover.
#[derive(Clone, Copy, Debug)]
struct Caps {
    up: Up,
    down: Down,
    tool: Option<DigestTool>,
    dd: bool,
    cat: bool,
    head: bool,
    wc: bool,
}
impl Caps {
    /// Chooses codecs and tools from what `discover_tools` found, or the
    /// error to report when something essential is missing.
    fn select(tools: &[String]) -> Result<Caps, &'static str> {
        let has = |t: &str| tools.iter().any(|x| x == t);
        if !has("printf")
            || !(has("cat") || has("dd"))
            || !["rm", "mkdir", "mv", "sh"].iter().all(|t| has(t))
        {
            return Err(E_NO_TOOLS);
        }
        let down = if has("base64") && has("dd") {
            Down::Base64
        } else if has("od") {
            Down::Od
        } else if has("hexdump") {
            Down::Hexdump
        } else if has("base64") {
            Down::Base64
        } else {
            return Err(E_NO_CODEC);
        };
        Ok(Caps {
            up: if has("base64") {
                Up::Base64
            } else {
                Up::Printf
            },
            down,
            tool: if has("cksum") {
                Some(DigestTool::Cksum)
            } else if has("sha256sum") {
                Some(DigestTool::Sha256)
            } else if has("md5sum") {
                Some(DigestTool::Md5)
            } else {
                None
            },
            dd: has("dd"),
            cat: has("cat"),
            head: has("head"),
            wc: has("wc"),
        })
    }
    /// Encoder writing the file `f` (a shell word) to stdout.
    fn enc(&self, f: &str) -> String {
        match self.down {
            Down::Base64 => format!("base64<{f}"),
            Down::Od => format!("od -An -v -tx1 {f}"),
            Down::Hexdump => format!(r#"hexdump -v -e 1/1\ \"%02x\" {f}"#),
        }
    }
    fn decode(&self, text: &str) -> Option<Vec<u8>> {
        let clean: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        match self.down {
            Down::Base64 => STANDARD.decode(clean).ok(),
            Down::Od | Down::Hexdump => {
                if !clean.len().is_multiple_of(2) {
                    return None;
                }
                (0..clean.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(clean.get(i..i + 2)?, 16).ok())
                    .collect()
            }
        }
    }
    /// Shell prefix that stores the following here-document in `f`. `w` is
    /// left at 1 when the file could not be written (full disk, quota,
    /// read-only), so a write failure is reported as such instead of looking
    /// like line noise.
    fn writer(&self, f: &str) -> String {
        match self.up {
            Up::Base64 => format!(r"w=0;base64 -d>{f}<<\:||w=1"),
            Up::Printf => format!(r"w=0;while read -r l;do printf $l||w=1;done>{f}<<\:||w=1"),
        }
    }
    /// Encodes a prefix of `data` into here-document lines of at most
    /// `budget` bytes. Returns (bytes consumed, body with `\r` line ends).
    fn body(&self, data: &[u8], budget: usize) -> (usize, String) {
        match self.up {
            Up::Base64 => {
                let lines = (budget / (LINE + 1)).max(1);
                let max = lines * LINE / 4 * 3;
                let take = data.len().min(max).min(budget.max(8) / 4 * 3);
                let take = take.max(1).min(data.len());
                (take, wrap_b64(&data[..take]))
            }
            Up::Printf => {
                let mut body = String::new();
                let mut line = String::new();
                let mut used = 0;
                let mut escaped = false;
                for &b in data {
                    // Plain bytes must stay inert in `printf $l` (no IFS,
                    // glob, printf or here-doc specials) and keep the line a
                    // single harmless word even if it were ever executed.
                    let plain = b.is_ascii_alphabetic()
                        || (b.is_ascii_digit() && !escaped)
                        || (b"/._=,+{}]~@#".contains(&b))
                        || (b == b'-' && !line.is_empty());
                    let mut token = if plain {
                        (b as char).to_string()
                    } else {
                        format!("\\{b:03o}")
                    };
                    if line.len() + token.len() > LINE {
                        body.push_str(&line);
                        body.push('\r');
                        line.clear();
                        // A line must not start with `-` (`printf --` would
                        // swallow it as an option terminator).
                        if b == b'-' {
                            token = format!("\\{b:03o}");
                        }
                    }
                    escaped = token.len() > 1;
                    if used > 0 && body.len() + line.len() + token.len() + 1 > budget {
                        break;
                    }
                    line.push_str(&token);
                    used += 1;
                }
                if !line.is_empty() {
                    body.push_str(&line);
                    body.push('\r');
                }
                (used, body)
            }
        }
    }
    /// Shell text setting `$1` to the digest of file `f`, or to `-` without
    /// a checksum tool.
    fn digest_of(&self, f: &str) -> String {
        match self.tool {
            Some(t) => format!("set -- $({}<{f});", t.name()),
            None => "set -- -;".into(),
        }
    }
    /// Downloads read whole files: `base64` cannot read a range without `dd`.
    fn whole_files(&self) -> bool {
        !self.dd && self.down == Down::Base64
    }
    /// Command appending file `src` to `dst`.
    fn append(&self, src: &str, dst: &str) -> String {
        if self.cat {
            format!("cat {src}>>{dst}")
        } else {
            format!("dd if={src} 2>/dev/null>>{dst}")
        }
    }
}

struct Ready {
    caps: Caps,
    /// Staging directory; also the session marker (`$_spd`) checked after
    /// every resync to tell a replaced shell from line noise.
    dir: String,
    tty: Tty,
    prev: Option<u64>,
}

/// How `restore` puts the tty settings back.
enum Tty {
    /// The target has no `stty`: nothing was changed.
    NoStty,
    /// `stty sane`: no `stty -g` snapshot was taken.
    Sane,
    /// The `stty -g` snapshot taken at takeover.
    Saved(String),
}

#[derive(Debug)]
struct Frame {
    kind: u8,
    tag: String,
    fields: Vec<String>,
}

/// Extracts the next complete frame from `rx`, discarding unrelated bytes.
/// Evidence of a damaged frame (an end marker without a start, or a second
/// start before the end) increments `broken`.
fn take_frame(rx: &mut Vec<u8>, broken: &mut u64) -> Option<Vec<u8>> {
    loop {
        let Some(start) = rx.iter().position(|b| *b == RS) else {
            if rx.contains(&US) {
                *broken += 1;
            }
            rx.clear();
            return None;
        };
        if rx[..start].contains(&US) {
            *broken += 1;
        }
        rx.drain(..start);
        match rx[1..].iter().position(|b| *b == US || *b == RS) {
            Some(i) if rx[i + 1] == RS => {
                // A new start marker before the end: the earlier frame is broken.
                *broken += 1;
                rx.drain(..=i);
            }
            Some(i) => {
                let frame = rx[1..i + 1].to_vec();
                rx.drain(..i + 2);
                return Some(frame);
            }
            None => {
                if rx.len() > MAX_FRAME_IN {
                    rx.clear();
                }
                return None;
            }
        }
    }
}

fn parse_frame(raw: &[u8]) -> Option<Frame> {
    if raw.is_empty()
        || !raw
            .iter()
            .all(|b| (0x20..0x7f).contains(b) || *b == b'\r' || *b == b'\n')
    {
        return None;
    }
    let text = std::str::from_utf8(&raw[1..]).ok()?;
    let mut parts = text.split(':');
    let tag = parts.next()?.to_string();
    if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(Frame {
        kind: raw[0],
        tag,
        fields: parts.map(str::to_string).collect(),
    })
}

fn wrap_b64(data: &[u8]) -> String {
    let encoded = STANDARD.encode(data);
    let mut out = String::with_capacity(encoded.len() + encoded.len() / LINE + 2);
    for line in encoded.as_bytes().chunks(LINE) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\r');
    }
    out
}

fn safe_path(value: &str) -> bool {
    value.starts_with('/')
        && value.len() <= 200
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
}

/// Length and digest of one captured stream. `len` is `None` when `wc` is
/// missing and the stream is non-empty (emptiness is always reported).
#[derive(Clone, PartialEq, Debug)]
struct Stream {
    len: Option<usize>,
    digest: Option<String>,
}
#[derive(Clone, PartialEq, Debug)]
struct Status {
    code: i32,
    out: Stream,
    err: Stream,
}
#[derive(Clone, PartialEq, Debug)]
enum RunState {
    Done(Status),
    Started,
    None,
    NoSpace,
    /// The script ran, but copying its output for transfer failed.
    CopyFailed,
}

/// Status query. The reply content is
/// `done:code:out_len:out_digest:err_len:err_digest`, `started` or `none`; it
/// is checksummed when a tool exists (else the host confirms it by asking
/// twice). Without `wc`, a length is `0` for an empty stream and `-` otherwise,
/// so an empty stderr never costs a pull.
fn status_line(caps: &Caps, tag: &str, xid: u64) -> String {
    let lens = if caps.wc {
        "lo=$(wc -c<$x.o);le=$(wc -c<$x.e);"
    } else {
        "lo=0;le=0;[ -s $x.o ]&&lo=-;[ -s $x.e ]&&le=-;"
    };
    let digs = match caps.tool {
        Some(_) => format!(
            "{}po=$1;{}pe=$1;",
            caps.digest_of("$x.o"),
            caps.digest_of("$x.e")
        ),
        None => "po=-;pe=-;".to_string(),
    };
    let dig_q = caps.digest_of("${_spd}/q");
    format!(
        r"x=${{_spd:?}}/{xid};if [ -f $x.r ];then c=;read c<$x.r;{lens}{digs}printf done:%s:%s:%s:%s:%s ${{c:-e}} ${{lo:-x}} ${{po:-x}} ${{le:-x}} ${{pe:-x}};elif [ -f $x.b ];then printf started;else printf none;fi>${{_spd}}/q;{dig_q}v=;read v<${{_spd}}/q;printf \\036S%s:%s:%s:%s\\037 {tag} {xid} $1 $v;"
    )
}

fn parse_stream(caps: &Caps, len: &str, digest: &str) -> Option<Stream> {
    let len = match len {
        "-" if !caps.wc => None,
        n => Some(n.parse::<usize>().ok()?),
    };
    let digest = match (caps.tool, digest) {
        (None, "-") => None,
        (Some(_), d) if !d.is_empty() && d != "-" => Some(d.to_string()),
        _ => return None,
    };
    Some(Stream { len, digest })
}

fn parse_status(sid: &str, caps: &Caps, xid: u64, f: &Frame) -> Option<Result<RunState, ()>> {
    if f.kind != b'S' || !f.tag.starts_with(sid) || f.fields.first()? != &xid.to_string() {
        return None;
    }
    if f.fields.len() < 3 {
        return Some(Err(()));
    }
    let content = f.fields[2..].join(":");
    if let Some(tool) = caps.tool
        && f.fields[1] != tool.digest(content.as_bytes())
    {
        return Some(Err(()));
    }
    Some(match content.as_str() {
        "none" => Ok(RunState::None),
        "started" => Ok(RunState::Started),
        _ => {
            let parts: Vec<&str> = f.fields[2..].iter().map(String::as_str).collect();
            if parts.len() != 6 || parts[0] != "done" {
                return Some(Err(()));
            }
            match parts[1] {
                // Capture files could not be created: the script did not run.
                "f" => return Some(Ok(RunState::NoSpace)),
                // The script ran, but its output could not be copied.
                "c" => return Some(Ok(RunState::CopyFailed)),
                // The status file exists but is empty or unreadable.
                "e" => return Some(Ok(RunState::Started)),
                _ => {}
            }
            let (Some(out), Some(err)) = (
                parse_stream(caps, parts[2], parts[3]),
                parse_stream(caps, parts[4], parts[5]),
            ) else {
                return Some(Err(()));
            };
            match parts[1].parse::<i32>() {
                Ok(code) if (0..=255).contains(&code) => {
                    Ok(RunState::Done(Status { code, out, err }))
                }
                _ => Err(()),
            }
        }
    })
}

/// `a:a` → `a`; anything else (a damaged probe reply) → None.
fn doubled(text: &str) -> Option<String> {
    let mid = text.len().checked_sub(1)? / 2;
    let (a, rest) = text.split_at_checked(mid)?;
    (rest.strip_prefix(':')? == a).then(|| a.to_string())
}

/// Shell condition that records `xid` as the high-water mark: written to a
/// temporary file, renamed over `h` (a failed write never truncates `h`) and
/// read back. True only if `h` now holds exactly `xid`.
fn record_id(xid: u64) -> String {
    format!(
        "{{ echo {xid} >${{_spd:?}}/h.n && mv -f ${{_spd}}/h.n ${{_spd}}/h && v= && read v <${{_spd}}/h && [ \"$v\" = {xid} ]; }} 2>/dev/null"
    )
}

#[allow(clippy::too_many_arguments)]
fn run_inner(
    caps: &Caps,
    sid: &str,
    prev: Option<u64>,
    tag: &str,
    xid: u64,
    script: &[u8],
    embed_script: bool,
    input: &[u8],
    embed_input: bool,
    max_bytes: usize,
) -> String {
    let mut s = format!("x=${{_spd:?}}/{xid}\n");
    if let Some(prev) = prev {
        s += &format!("rm -f ${{_spd:?}}/{prev}.*\n");
    }
    // Reset first: a failed read keeps a stale value from an earlier session.
    s += "h=0;read h 2>/dev/null <${_spd}/h\n";
    s += &format!("if [ \"${{h:-0}}\" -lt {xid} ]; then\n:\n");
    if embed_script {
        let delimiter = format!("SP_EOF_{sid}");
        s += &format!(
            "cat >$x.s <<'{delimiter}'\n{}\n{delimiter}\n",
            String::from_utf8_lossy(script)
        );
    }
    if embed_input {
        // Octal escapes through printf work with or without base64.
        s += "printf '";
        for b in input {
            s += &format!("\\{b:03o}");
        }
        s += "' >$x.i\n";
    }
    s += "fi\n";
    let check = match caps.tool {
        Some(tool) => {
            let t = tool.name();
            let script_digest = tool.digest(&if embed_script {
                [script, b"\n"].concat()
            } else {
                script.to_vec()
            });
            let input_digest = if input.is_empty() {
                "-".to_string()
            } else {
                tool.digest(input)
            };
            let b = if input.is_empty() {
                "b=-".to_string()
            } else {
                format!("set -- $({t}<$x.i); b=$1")
            };
            format!(
                "set -- $({t}<$x.s); a=$1\n{b}\n[ \"$a:$b\" = \"{script_digest}:{input_digest}\" ]"
            )
        }
        // No tool: staged files were read back by the host; the embedded
        // ones are part of this inner, which the host verified as a whole.
        None => "[ -f $x.s ]".to_string(),
    };
    let stdin = if input.is_empty() {
        "/dev/null"
    } else {
        "$x.i"
    };
    // Each stream is snapshotted to at most max_bytes + 1 bytes once the
    // script exits; the host rejects stdout + stderr above max_bytes.
    let bound = |src: &str| {
        if caps.head {
            format!("head -c {} <{src}", max_bytes + 1)
        } else if caps.dd {
            format!(
                "dd if={src} bs=1024 count={} 2>/dev/null",
                (max_bytes + 1).div_ceil(1024) + 1
            )
        } else {
            format!("cat {src}")
        }
    };
    // A snapshot copy must be complete: one cut short by a staging area
    // that filled up meanwhile must not pass for the output. It must
    // succeed and, where `wc` exists, hold at least what the raw file held
    // just before (up to the bound; a background child may still append).
    let copy = |src: &str, dst: &str| {
        let take = format!("{} >{dst}", bound(src));
        if caps.wc {
            let cap = max_bytes + 1;
            format!(
                "n=$(wc -c <{src})&&{{ [ $n -le {cap} ]||n={cap};}}&&{take}&&[ $(wc -c <{dst}) -ge $n ]"
            )
        } else {
            take
        }
    };
    // stdout and stderr go straight to files (no pipe), so the shell waits
    // for the script only: a background child that inherits them cannot
    // delay the status file. The snapshot copies make the pulled bytes stable
    // even if such a child keeps writing to the raw files. If the capture
    // files cannot even be created (full staging), the status is `f` and the
    // script does not run; if a copy fails, the copies are emptied and the
    // status is `c` (the script ran). The subshell dies with the script on
    // Ctrl-C (a timeout), so an interrupted run leaves no status: "started".
    // At most once: the run id must be in `h` (written aside, renamed over
    // it, read back) before anything starts. A failed write (full disk)
    // leaves the old `h` intact and reports `Z`: nothing ran.
    s += &format!(
        "if [ \"${{h:-0}}\" -lt {xid} ]; then\nif {check}; then\nif {}; then\n: >$x.b\nprintf '\\036B%s\\037' {tag}\n(\nif : >$x.p && : >$x.q; then\nsh $x.s <{stdin} >$x.p 2>$x.q\necho $? >$x.t\nif {}&&{};then :;else : >$x.o;: >$x.e;echo c >$x.t;fi\nelse\necho f >$x.t\nfi\nrm -f $x.p $x.q\nmv $x.t $x.r\n) 2>/dev/null\nelse\nrm -f ${{_spd}}/h.n 2>/dev/null\nprintf '\\036Z%s\\037' {tag}\nfi\nelse\nprintf '\\036E%s\\037' {tag}\nfi\nfi\n",
        record_id(xid),
        copy("$x.p", "$x.o"),
        copy("$x.q", "$x.e")
    );
    s += &status_line(caps, tag, xid);
    s.push('\n');
    s
}

/// Session setup, run guarded at takeover: tty settings (`stty`: the
/// target has it), the owner marker (shell PID and boot id), then cleanup
/// of staging directories that are provably dead: from another boot, from
/// an earlier session of this very shell, or whose owner shell no longer
/// exists. Only what this tool provably created is ever removed: the exact
/// generated name (prefix and eight lowercase letters, not a symlink), an
/// owner marker, and nothing in it but regular files with the names
/// staging uses. Anything else stays, however old (a user's
/// `$HOME/.shell-projection-serial-notes`, say). The current directory
/// (`sid`) is never touched.
fn setup_script(stty: bool, sid: &str, tag: &str) -> String {
    let stty = if stty {
        "stty -echo -ixon 2>/dev/null\nfor a in eof quit susp dsusp discard lnext; do stty $a undef 2>/dev/null; done\n"
    } else {
        ""
    };
    format!(
        r#"{stty}b=;read b 2>/dev/null </proc/sys/kernel/random/boot_id
echo $$ ${{b:--}} >$_spd/o
for d in {CANDIDATES}; do for f in $d/{STAGING_PREFIX}*; do
case $f in *-{sid}) continue;; esac
n=${{f##*/}}; n=${{n#{STAGING_PREFIX}}}
case $n in ????????) ;; *) continue;; esac
case $n in *[!abcdefghijklmnopqrstuvwxyz]*) continue;; esac
[ -d "$f" ] && [ ! -L "$f" ] || continue
p=; q=; read p q 2>/dev/null <"$f/o"
case $p in ''|*[!0-9]*) continue;; esac
k=1
for e in "$f"/* "$f"/.[!.]* "$f"/..?*; do
[ -e "$e" ] || [ -L "$e" ] || continue
[ -f "$e" ] && [ ! -L "$e" ] || k=
n=${{e##*/}}
case $n in
o|y|h|h.n|q|g|t|p) ;;
g.*) case ${{n#g.}} in ''|*[!0-9]*) k=;; esac;;
*) case ${{n%%.*}} in ''|*[!0-9]*) k=;; esac
case ${{n#*.}} in [sioerbtpq]) ;; [si].*) case ${{n#*.?.}} in ''|*[!0-9]*) k=;; esac;; *) k=;; esac;;
esac
done
[ -n "$k" ] || continue
z=
if [ "$p" = "$$" ]; then z=1
elif [ -n "$b" ] && [ -n "$q" ] && [ "$q" != - ] && [ "$q" != "$b" ]; then z=1
elif [ -d /proc/self ]; then [ -d /proc/$p ] || z=1
else kill -0 $p 2>/dev/null || z=1
fi
[ -n "$z" ] && rm -rf "$f"
done; done 2>/dev/null
printf '\036K%s\037' {tag}
"#
    )
}

pub(super) struct Proto {
    link: Box<dyn SerialLink>,
    baud: u32,
    latency: Duration,
    rx: Vec<u8>,
    sid: String,
    counter: u64,
    ready: Option<Ready>,
    /// Adaptive fraction (1/8 units) of the frame budget used per upload chunk.
    up_scale: usize,
    pull_blocks: usize,
    max_pull_blocks: usize,
    /// Recovered frame errors (retransmissions and resyncs).
    pub(super) retries: u64,
    /// Damaged frames seen so far (see `take_frame`).
    broken: u64,
    /// Recent raw bytes from the target, for reboot / login detection.
    seen: Vec<u8>,
    /// Cleared by the transport on disconnect, so long waits stop at once.
    live: Arc<AtomicBool>,
    /// `SHELL_PROJECTION_SERIAL_TRACE=1` prints protocol traffic to stderr.
    trace: bool,
    /// When the target last sent a byte.
    last_rx: Option<Instant>,
    /// What the session shell answers to `PING`, learned at takeover.
    prompt: Prompt,
    /// When the target was found not taking input (see `not_reading`).
    mute: Option<Instant>,
}

/// The session shell's answer to `PING`.
enum Prompt {
    /// Not learned yet (takeover): any answer counts.
    Unknown,
    /// None: echo is off and the prompt is empty, so `send` cannot ping.
    Silent,
    /// The end of the prompt. Only an answer that holds it counts: a kernel
    /// message printed meanwhile (as during a shutdown) must not pass for
    /// the shell.
    Ends(Vec<u8>),
}
impl Prompt {
    fn pings(&self) -> bool {
        !matches!(self, Prompt::Silent)
    }
}

/// Retry budget of one exchange. A damaged or negative reply costs one
/// round trip to retry, a timeout costs a resync: they are counted apart.
#[derive(Default)]
struct Budget {
    damaged: usize,
    timeouts: usize,
}
impl Budget {
    /// Counts a damaged reply; false once the budget is spent.
    fn damaged(&mut self) -> bool {
        self.damaged += 1;
        self.damaged < TRIES * 2
    }
    /// Counts a timeout; false once the budget is spent.
    fn timeout(&mut self) -> bool {
        self.timeouts += 1;
        self.timeouts < TRIES
    }
}

/// How a staged file write was acknowledged.
enum Ack {
    Ok,
    Bad,
    /// The target reported that writing the staging file failed.
    WriteFailed,
}

impl Proto {
    pub(super) fn new(
        link: Box<dyn SerialLink>,
        baud: u32,
        latency: Duration,
        live: Arc<AtomicBool>,
    ) -> Self {
        let sid: String = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .bytes()
            .take(8)
            .map(|b| (b'a' + b % 26) as char)
            .collect();
        let max_pull_blocks = if baud <= 19200 { 16 } else { 64 };
        Self {
            link,
            baud: baud.max(300),
            latency,
            rx: Vec::new(),
            sid,
            counter: 0,
            ready: None,
            up_scale: 8,
            pull_blocks: max_pull_blocks / 4,
            max_pull_blocks,
            retries: 0,
            broken: 0,
            seen: Vec::new(),
            live,
            trace: std::env::var_os("SHELL_PROJECTION_SERIAL_TRACE").is_some(),
            last_rx: None,
            prompt: Prompt::Unknown,
            mute: None,
        }
    }

    pub(super) fn is_ready(&self) -> bool {
        self.ready.is_some()
    }

    /// Drops the device descriptor now (releasing the port locks), even if
    /// other handles to the transport live on.
    pub(super) fn close(&mut self) {
        self.link = Box::new(ClosedLink);
        self.ready = None;
    }

    /// Forgets GUI state without talking to the target (the shell is gone).
    /// Protocol input the target has not taken yet is discarded: it would
    /// reach whatever reads the console next (a bootloader, early boot).
    fn abandon(&mut self) {
        self.ready = None;
        self.seen.clear();
        let _ = self.link.discard_output();
    }

    fn caps(&self) -> Caps {
        self.ready.as_ref().map(|r| r.caps).unwrap_or(Caps {
            up: Up::Printf,
            down: Down::Base64,
            tool: None,
            dd: false,
            cat: true,
            head: false,
            wc: false,
        })
    }

    // ---- raw I/O -------------------------------------------------------

    /// Terminal-mode passthrough read.
    pub(super) fn read_raw(&mut self, timeout: Duration) -> std::io::Result<Vec<u8>> {
        let mut buf = [0u8; 4096];
        let n = self.link.read(&mut buf, timeout)?;
        if n > 0 {
            self.heard();
        }
        Ok(buf[..n].to_vec())
    }

    pub(super) fn write_raw(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.link.write_all(data)
    }

    /// The target sent something: it is alive and (for echoed input)
    /// reading.
    fn heard(&mut self) {
        self.last_rx = Some(Instant::now());
        self.mute = None;
    }

    fn absorb(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.heard();
        }
        self.rx.extend_from_slice(bytes);
        self.seen.extend_from_slice(bytes);
        if self.seen.len() > SEEN_MAX {
            let cut = self.seen.len() - SEEN_MAX / 2;
            self.seen.drain(..cut);
        }
    }

    fn check_live(&self) -> Result<(), Fail> {
        if self.live.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(Fail::Link("serial link closed".into()))
        }
    }

    /// Reads from the link for at most `timeout` and keeps what arrived (see
    /// `absorb`). Returns the number of bytes read into `buf`.
    fn receive(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, Fail> {
        let n = self.link.read(buf, timeout)?;
        self.absorb(&buf[..n]);
        Ok(n)
    }

    fn take_pending(&mut self) -> Result<(), Fail> {
        let mut buf = [0u8; 4096];
        while self.receive(&mut buf, Duration::ZERO)? > 0 {}
        Ok(())
    }

    /// Input typed into a console nobody reads is not lost: it waits, and
    /// whatever reads the console next gets it (a bootloader, early boot).
    /// In QEMU it is worse. Measured with OpenWrt 25.12 (armsr, QEMU 11.1,
    /// PL011 on a host pty): once the guest closed its console during
    /// shutdown it takes 2 bytes; if more are waiting, QEMU passes no console
    /// input to the guest again, not after the reboot, not after the waiting
    /// bytes are discarded, not after reopening the pty. 1 byte is harmless.
    /// OpenWrt's `reboot` returns at once and its console stays silent for
    /// about 4 s before the kernel restarts, so the next request easily
    /// lands in that window. Hence:
    ///
    /// - nothing is typed once a restart is visible on the console;
    /// - after `IDLE` without output, a line is typed only once the target
    ///   answered `PING`;
    /// - what the host side still queues after `STALL` is discarded;
    /// - after the target was found not reading, nothing is typed until it
    ///   prints something or `MUTE` has passed.
    ///
    /// Not covered: a shell that dies while a request is in flight. The rest
    /// of the current piece, and the resync that follows the missing reply
    /// (preludes and probes, no ping: a program reading the console answers
    /// nothing until a prelude interrupts it), still reach the console.
    fn send(&mut self, text: &str) -> Result<(), Fail> {
        self.send_as(text, true)
    }

    /// `send`; `may_ping: false` for resync probes (see above).
    fn send_as(&mut self, text: &str, may_ping: bool) -> Result<(), Fail> {
        self.check_live()?;
        // Output already waiting may be old (the prompt printed after the
        // last reply), so it does not count as a sign of life here.
        let idle = self.last_rx.is_none_or(|t| t.elapsed() > IDLE);
        self.take_pending()?;
        if self.mute.is_some_and(|t| t.elapsed() < MUTE) {
            return Err(Fail::Console(E_NOT_READING.into()));
        }
        if self.ready.is_some() && self.restarted() {
            self.abandon();
            return Err(Fail::Console(E_REBOOTED.into()));
        }
        let typed = text.bytes().next().is_some_and(|b| b >= 0x20);
        if may_ping && typed && idle && self.prompt.pings() {
            self.ping()?;
        }
        if self.trace {
            eprintln!("serial> {:?}", text.chars().take(240).collect::<String>());
        }
        // Write in small pieces and collect whatever the target echoed in
        // between. Otherwise, with echo still on, the target can block on a
        // full output queue, stop reading input, and stall this write.
        // Each piece must be taken by the target before the next one is
        // written (see `drained`); pieces grow from FIRST_PIECE to PIECE.
        let mut rest = text.as_bytes();
        let mut size = FIRST_PIECE;
        while !rest.is_empty() {
            let (piece, tail) = rest.split_at(size.min(rest.len()));
            self.take_pending()?;
            self.link.write_all(piece)?;
            self.drained()?;
            rest = tail;
            size = (size * 2).min(PIECE);
        }
        Ok(())
    }

    /// Types `PING` (twice at most: line noise can eat the first) and waits
    /// for the answer.
    fn ping(&mut self) -> Result<(), Fail> {
        for _ in 0..2 {
            if self.pinged(STALL)? {
                return Ok(());
            }
        }
        Err(self.not_reading(PING.len() * 2))
    }

    /// Types `PING` and reads for at most `wait` until the answer: one that
    /// holds the learned prompt or ends in the continuation prompt, or
    /// (before a prompt is known) any byte.
    fn pinged(&mut self, wait: Duration) -> Result<bool, Fail> {
        if self.trace {
            eprintln!("serial> {:?} (ping)", String::from_utf8_lossy(PING));
        }
        self.link.write_all(PING)?;
        let end = Instant::now() + wait;
        let mut answer = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            self.check_live()?;
            let now = Instant::now();
            if now >= end {
                if self.trace {
                    eprintln!(
                        "serial: no answer to ping: {:?}",
                        String::from_utf8_lossy(&answer)
                    );
                }
                return Ok(false);
            }
            let n = self.receive(&mut buf, (end - now).min(Duration::from_millis(100)))?;
            answer.extend_from_slice(&buf[..n]);
            // A line left open by noise answers with the continuation
            // prompt (PS2, "> ") instead.
            let done = match &self.prompt {
                Prompt::Ends(p) => {
                    answer.windows(p.len()).any(|w| w == p.as_slice()) || answer.ends_with(b"> ")
                }
                Prompt::Unknown | Prompt::Silent => !answer.is_empty(),
            };
            if done {
                return Ok(true);
            }
        }
    }

    /// Whether a status query may be typed while the command may still
    /// run. The shell reads no input until the command ends, so a silent
    /// target that does not answer `PING` is expected then, not a target
    /// that stopped reading: the query waits for a later round as long as
    /// the target took the ping byte. Only a ping still queued for the
    /// target after `STALL` (see `drained`) means it stopped reading.
    fn may_query(&mut self) -> Result<bool, Fail> {
        let idle = self.last_rx.is_none_or(|t| t.elapsed() > IDLE);
        // Nothing is typed once output waiting shows a restart (the run
        // loop stops at it).
        self.take_pending()?;
        if self.boot_evidence() {
            return Ok(false);
        }
        if !idle || !self.prompt.pings() || self.pinged(STALL)? {
            return Ok(true);
        }
        match self.link.pending()? {
            Some(left) if left > 0 => Err(self.not_reading(left)),
            _ => Ok(false),
        }
    }

    /// Learns what the session shell prints for `PING`: the end of its
    /// prompt (see `prompt`), or nothing if it prints no prompt.
    fn learn_prompt(&mut self) -> Result<(), Fail> {
        self.link.write_all(PING)?;
        let end = Instant::now() + self.reply_timeout(PING.len(), 64);
        let mut answer: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        while Instant::now() < end {
            self.check_live()?;
            // Once the answer started, it is complete after 150 ms of quiet.
            let wait = if answer.is_empty() {
                end - Instant::now()
            } else {
                Duration::from_millis(150)
            };
            let n = self.receive(&mut buf, wait.min(Duration::from_millis(150)))?;
            if n == 0 && !answer.is_empty() {
                break;
            }
            answer.extend_from_slice(&buf[..n]);
        }
        let line = answer
            .rsplit(|b| *b == b'\n')
            .next()
            .unwrap_or_default()
            .iter()
            .copied()
            .filter(|b| *b != b'\r')
            .collect::<Vec<u8>>();
        let end = (line.len() >= 2).then(|| line[line.len().saturating_sub(4)..].to_vec());
        if self.trace {
            eprintln!(
                "serial: ping answer {:?}, prompt end {:?}",
                String::from_utf8_lossy(&answer),
                end.as_deref().map(String::from_utf8_lossy)
            );
        }
        self.prompt = end.map_or(Prompt::Silent, Prompt::Ends);
        Ok(())
    }

    /// The target takes no input: drop what is queued for it, leave GUI
    /// mode, and type nothing more for a while (see `send`).
    fn not_reading(&mut self, unanswered: usize) -> Fail {
        if self.trace {
            eprintln!("serial: target took no input for {STALL:?} ({unanswered} bytes unanswered)");
        }
        self.abandon();
        self.mute = Some(Instant::now());
        Fail::Console(E_NOT_READING.into())
    }

    /// Waits until the target has taken everything written so far, when the
    /// link can tell (`TIOCOUTQ`). A real UART drains at the line rate
    /// whether or not anyone reads; a virtual console drains only while the
    /// guest reads it. A target that stops taking input must not be left
    /// with queued protocol text: it would be delivered later, to whatever
    /// reads the console then. (QEMU's PL011, for one, stops taking console
    /// input for good when such a backlog meets the next boot.) So after
    /// `STALL` without progress the rest is discarded and GUI mode is left.
    fn drained(&mut self) -> Result<(), Fail> {
        let Some(mut left) = self.link.pending()? else {
            return Ok(());
        };
        let mut deadline = Instant::now() + STALL + self.wire(left) * 2;
        let mut buf = [0u8; 4096];
        while left > 0 {
            self.check_live()?;
            if Instant::now() >= deadline {
                return Err(self.not_reading(left));
            }
            // Keep reading meanwhile (doubles as the 1 ms poll interval).
            self.receive(&mut buf, Duration::from_millis(1))?;
            let now = self.link.pending()?.unwrap_or(0);
            if now < left {
                // Progress (a slow line): allow for the rest.
                deadline = deadline.max(Instant::now() + self.wire(now) * 2 + STALL);
            }
            left = now;
        }
        Ok(())
    }

    fn wire(&self, bytes: usize) -> Duration {
        Duration::from_micros(bytes as u64 * 10_000_000 / self.baud as u64)
    }

    fn reply_timeout(&self, sent: usize, expected: usize) -> Duration {
        self.latency + self.wire(sent + expected) * 2
    }

    fn tag(&mut self) -> String {
        self.counter += 1;
        format!("{}{}", self.sid, self.counter)
    }

    fn next_raw(&mut self, deadline: Instant) -> Result<Option<Vec<u8>>, Fail> {
        let mut buf = [0u8; 8192];
        loop {
            if let Some(frame) = take_frame(&mut self.rx, &mut self.broken) {
                if self.trace {
                    eprintln!(
                        "serial< {:?}",
                        String::from_utf8_lossy(&frame[..frame.len().min(160)])
                    );
                }
                return Ok(Some(frame));
            }
            self.check_live()?;
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            self.receive(&mut buf, (deadline - now).min(Duration::from_millis(100)))?;
        }
    }

    /// Waits for a frame accepted by `accept` until `deadline`. With
    /// `early`, a damaged frame arriving meanwhile ends the wait at once: the
    /// reply was most likely hit by line noise, and waiting out the timeout
    /// would only delay the retry. Only idempotent requests use `early`.
    fn wait_frame<R>(
        &mut self,
        deadline: Instant,
        early: bool,
        mut accept: impl FnMut(&Frame) -> Option<R>,
    ) -> Result<Wait<R>, Fail> {
        let start = self.broken;
        loop {
            let step = deadline.min(Instant::now() + Duration::from_millis(100));
            match self.next_raw(step)? {
                Some(raw) => match parse_frame(&raw) {
                    Some(frame) => {
                        if let Some(result) = accept(&frame) {
                            return Ok(Wait::Got(result));
                        }
                    }
                    None => self.broken += 1,
                },
                None if Instant::now() >= deadline => return Ok(Wait::Timeout),
                None => {}
            }
            if early && self.broken != start {
                return Ok(Wait::Broken);
            }
        }
    }

    /// Sends the idempotent request `text` and waits (`early`, see
    /// `wait_frame`) for the reply `accept` takes, allowing for `expect`
    /// reply bytes and `extra` time on the target.
    fn exchange<R>(
        &mut self,
        text: &str,
        expect: usize,
        extra: Duration,
        accept: impl FnMut(&Frame) -> Option<R>,
    ) -> Result<Wait<R>, Fail> {
        self.send(text)?;
        let deadline = Instant::now() + self.reply_timeout(text.len(), expect) + extra;
        self.wait_frame(deadline, true, accept)
    }

    /// Counts a missed reply against `budget`: a damaged one (retried at
    /// once) or, with `timeout`, none at all (resync first). Fails once the
    /// budget is spent.
    fn missed(&mut self, budget: &mut Budget, timeout: bool) -> Result<(), Fail> {
        let more = if timeout {
            self.recover()?;
            budget.timeout()
        } else {
            self.retries += 1;
            budget.damaged()
        };
        if more { Ok(()) } else { Err(self.exhausted()) }
    }

    fn drain(&mut self, quiet: Duration) -> Result<(), Fail> {
        let mut buf = [0u8; 4096];
        let end = Instant::now() + quiet * 4;
        // What arrives is kept for boot detection (`seen`); callers clear it
        // as needed.
        while Instant::now() < end && self.receive(&mut buf, quiet)? > 0 {}
        self.rx.clear();
        Ok(())
    }

    // ---- synchronisation ---------------------------------------------

    /// Sends `prelude`, then a probe. Returns the session marker (`$_spd`,
    /// or `-`) of the shell that answered, or None without an answer.
    fn probe(&mut self, prelude: &str) -> Result<Option<String>, Fail> {
        if !prelude.is_empty() {
            self.send(prelude)?;
            std::thread::sleep(Duration::from_millis(60));
        }
        let tag = self.tag();
        // The marker is sent twice: the reply has no checksum, and a marker
        // altered by line noise must not pass for a different shell.
        let line = format!(
            r"printf \\036P%s:%s:%s\\037 {tag} ${{_spd:--}} ${{_spd:--}};{}",
            "\r"
        );
        self.send_as(&line, false)?;
        let deadline = Instant::now() + self.reply_timeout(line.len() + prelude.len(), 340);
        Ok(
            match self.wait_frame(deadline, true, |f| {
                (f.kind == b'P' && f.tag == tag).then(|| doubled(&f.fields.join(":")))
            })? {
                Wait::Got(Some(marker)) => Some(marker),
                _ => None,
            },
        )
    }

    /// Re-establishes a clean prompt: kill line, interrupt, then close
    /// constructs a damaged line may have left open.
    fn resync(&mut self) -> Result<Option<String>, Fail> {
        self.retries += 1;
        for prelude in [
            "\x15",
            "\x03",
            "\x03\r:\r",
            "\x03\r)\r",
            "\x03\rfi\r",
            "\x03\r",
        ] {
            if let Some(marker) = self.probe(prelude)? {
                return Ok(Some(marker));
            }
        }
        Ok(None)
    }

    fn seen_any(&self, patterns: &[&str]) -> bool {
        let text = String::from_utf8_lossy(&self.seen);
        patterns.iter().any(|p| text.contains(p))
    }

    /// Bootloader or kernel output: the device restarted.
    fn restarted(&self) -> bool {
        self.seen_any(&BOOT_IN_PROGRESS)
    }

    /// A restart, or early kernel log lines: the device is still booting.
    fn booting(&self) -> bool {
        self.restarted() || early_kernel_lines(&String::from_utf8_lossy(&self.seen))
    }

    /// The device booted or a login prompt replaced the shell.
    fn boot_evidence(&self) -> bool {
        self.booting() || self.seen_any(&LOGIN_PROMPTS)
    }

    /// The shell stopped answering. A boot banner or login prompt means the
    /// device rebooted or logged out: fall back to the console. Otherwise
    /// nothing can be trusted any more.
    fn lost(&mut self) -> Fail {
        if self.boot_evidence() {
            self.abandon();
            Fail::Console(E_REBOOTED.into())
        } else {
            Fail::Fatal(E_EXHAUSTED.into())
        }
    }

    /// Resync, then make sure the shell that answered is still ours (its
    /// `$_spd` marker). A different or unset marker means the session shell
    /// was logged out or replaced: fall back to the console.
    fn recover(&mut self) -> Result<(), Fail> {
        // A restart is under way: probing would type into the bootloader or
        // an early boot prompt (and can stop autoboot). Write nothing more.
        if self.booting() {
            self.abandon();
            return Err(Fail::Console(E_REBOOTED.into()));
        }
        let Some(marker) = self.resync()? else {
            return Err(self.lost());
        };
        let Some(expect) = self.ready.as_ref().map(|r| r.dir.clone()) else {
            return Ok(());
        };
        if marker != expect {
            // The probe reply is not checksummed: line noise can alter the
            // marker. Conclude that the shell changed only when the same
            // other marker comes back twice in a row.
            let mut confirmed = false;
            let mut last = marker;
            for _ in 0..4 {
                match self.probe("")? {
                    Some(m) if m == expect => {
                        confirmed = true;
                        break;
                    }
                    Some(m) if m != last => last = m,
                    Some(_) => {
                        let message = if self.boot_evidence() {
                            E_REBOOTED
                        } else {
                            E_SHELL_REPLACED
                        };
                        self.abandon();
                        return Err(Fail::Console(message.into()));
                    }
                    None => {}
                }
            }
            if !confirmed {
                return Err(self.lost());
            }
        }
        // Whatever looked like a boot banner did not replace the shell.
        self.seen.clear();
        Ok(())
    }

    /// Retries ran out. If the shell answers a resync, the operation fails
    /// softly (nothing ran, retryable) and the session stays usable.
    fn exhausted(&mut self) -> Fail {
        match self.recover() {
            Ok(()) => Fail::Soft(E_RETRY.into()),
            Err(fail) => fail,
        }
    }

    /// Simple request/response with retries. `accept` returns Some(Ok) on
    /// success, Some(Err) for a negative/garbled answer (retry at once).
    /// Requests must be idempotent: a damaged reply is retried at once.
    fn request<R>(
        &mut self,
        expect: usize,
        line: impl FnMut(&str) -> String,
        accept: impl FnMut(&str, &Frame) -> Option<Result<R, ()>>,
    ) -> Result<R, Fail> {
        self.request_slow(expect, Duration::ZERO, line, accept)
    }

    /// `request` for commands that take `extra` time on the target.
    fn request_slow<R>(
        &mut self,
        expect: usize,
        extra: Duration,
        mut line: impl FnMut(&str) -> String,
        mut accept: impl FnMut(&str, &Frame) -> Option<Result<R, ()>>,
    ) -> Result<R, Fail> {
        let mut budget = Budget::default();
        loop {
            let tag = self.tag();
            let text = line(&tag);
            match self.exchange(&text, expect, extra, |f| accept(&tag, f))? {
                Wait::Got(Ok(result)) => return Ok(result),
                Wait::Got(Err(())) | Wait::Broken => self.missed(&mut budget, false)?,
                Wait::Timeout => self.missed(&mut budget, true)?,
            }
        }
    }

    /// Like `request`, but without a checksum tool the answer must be the
    /// same twice in a row before it is trusted.
    fn confirmed<R: PartialEq + Clone>(
        &mut self,
        expect: usize,
        mut line: impl FnMut(&str) -> String,
        mut accept: impl FnMut(&str, &Frame) -> Option<Result<R, ()>>,
    ) -> Result<R, Fail> {
        let first = self.request(expect, &mut line, &mut accept)?;
        if self.caps().tool.is_some() {
            return Ok(first);
        }
        let mut last = first;
        for _ in 0..TRIES {
            let next = self.request(expect, &mut line, &mut accept)?;
            if next == last {
                return Ok(next);
            }
            self.retries += 1;
            last = next;
        }
        Err(self.exhausted())
    }

    // ---- takeover ----------------------------------------------------

    pub(super) fn takeover(&mut self) -> Result<(), Fail> {
        self.ready = None;
        self.prompt = Prompt::Unknown;
        self.seen.clear();
        self.drain(Duration::from_millis(100))?;
        // Kernel or bootloader output still arriving: typing now could stop
        // autoboot or land in an early boot prompt.
        let booting = self.booting();
        self.seen.clear();
        if booting {
            return Err(Fail::Soft(E_BOOTING.into()));
        }
        // The console must be read before anything longer than `PING` is
        // typed (see `send`); any answer counts (no prompt is known yet).
        if self.mute.is_some_and(|t| t.elapsed() < MUTE) {
            return Err(Fail::Console(E_NOT_READING.into()));
        }
        self.ping()?;
        if self.resync()?.is_none() {
            return Err(Fail::Soft(E_SYNC.into()));
        }
        let tools = self.discover_tools()?;
        let has = |t: &str| tools.iter().any(|x| x == t);
        let caps = Caps::select(&tools).map_err(|e| Fail::Soft(e.into()))?;
        if self.trace {
            eprintln!("serial caps: {caps:?}");
        }
        let dir = self.make_staging()?;
        self.ready = Some(Ready {
            caps,
            dir,
            tty: if has("stty") { Tty::Sane } else { Tty::NoStty },
            prev: None,
        });
        if has("stty") {
            let saved = self.save_tty(&caps)?;
            if let Some(r) = self.ready.as_mut() {
                r.tty = Tty::Saved(saved);
            }
        }
        let (stty, sid) = (has("stty"), self.sid.clone());
        let setup = move |tag: &str| setup_script(stty, &sid, tag);
        if let Err(e) = self.guarded_simple(b'K', setup) {
            if !matches!(e, Fail::Console(_) | Fail::Link(_)) {
                self.restore();
            }
            return Err(e);
        }
        self.drain(Duration::from_millis(50))?;
        // With echo now off, does the shell still answer `PING` (with its
        // prompt)? If not, requests cannot ping it (see `send`).
        self.learn_prompt()?;
        self.drain(Duration::from_millis(50))?;
        self.seen.clear();
        Ok(())
    }

    /// Tool discovery, validated against a fixed vocabulary. A garbled
    /// request reads as "absent", so the scan is repeated and merged.
    fn discover_tools(&mut self) -> Result<Vec<String>, Fail> {
        const GENERAL: [&str; 9] = [
            "wc", "dd", "cat", "rm", "mkdir", "mv", "stty", "sh", "printf",
        ];
        let mut tools: Vec<String> = Vec::new();
        for round in 0..3 {
            let found = self.request(
                200,
                |tag| {
                    format!(
                        r"hash -r 2>/dev/null;printf \\036T%s: {tag};for t in {};do command -v $t>/dev/null 2>&1&&printf %s, $t;done;printf \\037;{}",
                        GENERAL.join(" "),
                        "\r"
                    )
                },
                |tag, f| {
                    if f.kind != b'T' || f.tag != tag || f.fields.len() != 1 {
                        return None;
                    }
                    let list: Vec<String> = f.fields[0]
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    if list.iter().all(|t| GENERAL.contains(&t.as_str())) {
                        Some(Ok(list))
                    } else {
                        Some(Err(()))
                    }
                },
            )?;
            // Codecs, checksum tools and `head -c` are tested by use, not by
            // name: a cached path, a broken applet or a `head` without `-c`
            // (some BusyBox builds) must not be selected.
            let a = (
                DigestTool::Cksum.digest(b"A"),
                DigestTool::Sha256.digest(b"A"),
                DigestTool::Md5.digest(b"A"),
            );
            let working = self.request(
                300,
                |tag| {
                    format!(
                        r#"printf \\036U%s: {tag};case $(printf A|base64 2>/dev/null)$(printf QUJD|base64 -d 2>/dev/null) in QQ==ABC) printf base64,;;esac;case $(printf A|od -An -v -tx1 2>/dev/null) in *41*) printf od,;;esac;case $(printf A|hexdump -v -e 1/1\ \"%02x\" 2>/dev/null) in 41) printf hexdump,;;esac;case $(printf ABC|head -c 2 2>/dev/null) in AB) printf head,;;esac;for t in cksum sha256sum md5sum;do set -- $(printf A|$t 2>/dev/null);printf %s=%s, $t $1;done;printf \\037;{}"#,
                        "\r"
                    )
                },
                |tag, f| {
                    if f.kind != b'U' || f.tag != tag || f.fields.len() != 1 {
                        return None;
                    }
                    let mut list = Vec::new();
                    for item in f.fields[0].split(',').filter(|s| !s.is_empty()) {
                        match item.split_once('=') {
                            None if ["base64", "od", "hexdump", "head"].contains(&item) => {
                                list.push(item.to_string())
                            }
                            Some(("cksum", d)) if d == a.0 => list.push("cksum".into()),
                            Some(("sha256sum", d)) if d == a.1 => list.push("sha256sum".into()),
                            Some(("md5sum", d)) if d == a.2 => list.push("md5sum".into()),
                            Some(("cksum" | "sha256sum" | "md5sum", _)) => {}
                            _ => return Some(Err(())),
                        }
                    }
                    Some(Ok(list))
                },
            )?;
            for t in found.into_iter().chain(working) {
                if !tools.contains(&t) {
                    tools.push(t);
                }
            }
            let has = |t: &str| tools.iter().any(|x| x == t);
            let complete = has("base64") && has("cksum") && has("dd") && has("wc") && has("head");
            if complete || round == 2 {
                break;
            }
        }
        Ok(tools)
    }

    /// Finds or creates the staging directory and sets `$_spd` to it. The
    /// owner marker (`o`: shell PID) is written together with the
    /// directory, so another session's cleanup can tell it is alive.
    fn make_staging(&mut self) -> Result<String, Fail> {
        let sid = self.sid.clone();
        let mut base = String::new();
        for _ in 0..3 {
            base = self.request(
                120,
                |tag| {
                    format!(
                        r"w=;for d in {CANDIDATES};do if [ -d $d ]&&[ -w $d ]&&{{ [ -d $d/{STAGING_PREFIX}{sid} ]||(umask 077;mkdir $d/{STAGING_PREFIX}{sid}&&echo $$ >$d/{STAGING_PREFIX}{sid}/o) 2>/dev/null;}};then w=$d;break;fi;done;printf \\036W%s:%s\\037 {tag} $w;{}",
                        "\r"
                    )
                },
                |tag, f| {
                    if f.kind != b'W' || f.tag != tag || f.fields.len() != 1 {
                        return None;
                    }
                    let w = &f.fields[0];
                    if w.is_empty() || safe_path(w) {
                        Some(Ok(w.clone()))
                    } else {
                        Some(Err(()))
                    }
                },
            )?;
            if !base.is_empty() {
                break;
            }
        }
        if base.is_empty() {
            return Err(Fail::Soft(E_NO_STAGING.into()));
        }
        let trimmed = base.trim_end_matches('/');
        let dir = format!("{trimmed}/{STAGING_PREFIX}{sid}");
        if !safe_path(&dir) {
            return Err(Fail::Soft(E_NO_STAGING.into()));
        }
        let expect = dir.clone();
        self.request(
            dir.len() + 40,
            |tag| {
                format!(
                    r"_spd={dir};[ -d $_spd ]&&[ -w $_spd ]&&printf \\036V%s:%s\\037 {tag} $_spd;{}",
                    "\r"
                )
            },
            |tag, f| {
                if f.kind != b'V' || f.tag != tag {
                    None
                } else if f.fields.len() == 1 && f.fields[0] == expect {
                    Some(Ok(()))
                } else {
                    Some(Err(()))
                }
            },
        )?;
        Ok(dir)
    }

    /// Saves the tty settings (`stty -g`), verified like any other reply.
    fn save_tty(&mut self, caps: &Caps) -> Result<String, Fail> {
        let dig = caps.digest_of("${_spd}/y");
        self.confirmed(
            700,
            |tag| {
                format!(
                    r"stty -g >${{_spd:?}}/y 2>/dev/null;{dig}v=;read v<${{_spd}}/y;printf \\036G%s:%s:%s\\037 {tag} $1 $v;{}",
                    "\r"
                )
            },
            |tag, f| {
                if f.kind != b'G' || f.tag != tag {
                    return None;
                }
                let digest = f.fields.first()?;
                let value = f.fields[1..].join(":");
                let ok = !value.is_empty()
                    && value.len() <= 600
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b":=,._-".contains(&b));
                let verified = match caps.tool {
                    Some(t) => *digest == t.digest(format!("{value}\n").as_bytes()),
                    None => digest == "-",
                };
                if ok && verified {
                    Some(Ok(value))
                } else {
                    Some(Err(()))
                }
            },
        )
    }

    /// Best effort: remove the staging directory and restore tty settings.
    pub(super) fn restore(&mut self) {
        let Some(ready) = self.ready.as_ref() else {
            return;
        };
        let stty = match &ready.tty {
            Tty::Saved(s) => format!("stty {s} 2>/dev/null\n"),
            Tty::Sane => "stty sane 2>/dev/null\n".to_string(),
            Tty::NoStty => String::new(),
        };
        let inner = move |tag: &str| {
            format!("rm -rf ${{_spd:?}}\n{stty}printf '\\036Z%s\\037' {tag}\nunset _spd\n")
        };
        let _ = self.guarded_simple_tries(b'Z', inner, 2);
        self.ready = None;
    }

    // ---- staging failures ----------------------------------------------

    /// Called when the target said a staging write failed. Writes a known
    /// 4 KiB file to tell a full or read-only staging area from a write that
    /// failed for another reason (a corrupted line). Returns the error to
    /// report if the staging area is the problem.
    fn check_staging(&mut self) -> Result<Option<Fail>, Fail> {
        self.staging_failure(false)
    }

    /// `check_staging`, with the error to report when the staging area is
    /// not the problem.
    fn staging_or(&mut self, otherwise: &str) -> Result<Fail, Fail> {
        Ok(self
            .check_staging()?
            .unwrap_or_else(|| Fail::Soft(otherwise.into())))
    }

    /// The command ran, but a copy of its output failed (status `c`,
    /// verified like any status): a staging write is known to have failed,
    /// so this is reported as a full staging area, never as shorter output.
    fn copy_failed(&mut self) -> Result<Fail, Fail> {
        Ok(self
            .staging_failure(true)?
            .unwrap_or_else(|| Fail::Soft(E_OUTPUT_LOST.into())))
    }

    /// `check_staging`; with `known`, the target already reported a failed
    /// staging write in a verified reply, and the probe only measures the
    /// free space (the report is always made).
    fn staging_failure(&mut self, known: bool) -> Result<Option<Fail>, Fail> {
        let caps = self.caps();
        let size = if caps.wc { "n=$(wc -c<$t);" } else { "" };
        let line = |tag: &str| {
            format!(
                r"t=${{_spd:?}}/t;rm -f $t;r=0;n=-;{{ i=0;while [ $i -lt 64 ];do printf 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef||r=1;i=$((i+1));done;}}>$t 2>/dev/null||r=1;{size}rm -f $t;printf \\036X%s:%s:%s:\\n {tag} $r ${{n:-0}};df -k $_spd 2>/dev/null;printf \\037;{}",
                "\r"
            )
        };
        // The reply is not checksummed: only two failed probes in a row
        // count, so line noise cannot fake a full disk.
        let mut df = String::new();
        for _ in 0..2 {
            let result = self.request(400, line, |tag, f| {
                if f.kind != b'X' || f.tag != tag || f.fields.len() < 3 {
                    return None;
                }
                let failed =
                    f.fields[0] != "0" || (f.fields[1] != "-" && f.fields[1].trim() != "4096");
                Some(Ok((failed, f.fields[2..].join(":"))))
            });
            match result {
                Ok((true, text)) => df = text,
                Ok((false, text)) if known => {
                    df = text;
                    break;
                }
                Ok((false, _)) => return Ok(None),
                Err(Fail::Soft(_)) if known => break,
                // Could not even ask: treat the original failure as noise.
                Err(Fail::Soft(_)) => return Ok(None),
                Err(fail) => return Err(fail),
            }
        }
        let dir = self
            .ready
            .as_ref()
            .map(|r| r.dir.clone())
            .unwrap_or_default();
        // Remove everything staged except the session's own bookkeeping.
        let _ = self.request(
            40,
            |tag| {
                format!(
                    r"for f in ${{_spd:?}}/*;do case ${{f##*/}} in h|o|y|q) ;; *) rm -f $f;; esac;done;printf \\036C%s\\037 {tag};{}",
                    "\r"
                )
            },
            |tag, f| (f.kind == b'C' && f.tag == tag).then_some(Ok(())),
        );
        let free = match df_available(&df) {
            Some(kib) => format!("可用 {kib} KiB"),
            None => "可用空間未知".to_string(),
        };
        Ok(Some(Fail::Soft(format!(
            "{E_STAGING_FULL}：{dir}（{free}）；已清除本次暫存檔，連線仍可使用"
        ))))
    }

    // ---- verified staging files --------------------------------------

    /// Stores a prefix of `rest` in `${_spd}/<name>` and verifies it.
    /// Returns the number of bytes stored.
    fn put_chunk(&mut self, name: &str, rest: &[u8]) -> Result<usize, Fail> {
        let caps = self.caps();
        let mut tries = Budget::default();
        loop {
            let tag = self.tag();
            let writer = caps.writer("$f");
            let ack = match caps.tool {
                Some(t) => format!(
                    r"set -- $({}<$f);printf \\036A%s:%s:%s:%s\\037 {tag} ${{f##*/}} $w $1;",
                    t.name()
                ),
                None => format!(
                    r"printf \\036A%s:%s:%s: {tag} ${{f##*/}} $w;{};printf \\037;",
                    caps.enc("$f")
                ),
            };
            let header = format!("f=${{_spd:?}}/{name};{writer};{ack}\r");
            let budget = FRAME.saturating_sub(header.len() + HEREDOC_END.len()) * self.up_scale / 8;
            let (size, body) = caps.body(rest, budget.max(64));
            let part = &rest[..size];
            let text = format!("{header}{body}{HEREDOC_END}");
            let expect = if caps.tool.is_some() {
                80
            } else {
                size * 3 + 80
            };
            let result = self.exchange(&text, expect, Duration::ZERO, |f| {
                if f.kind != b'A' || f.tag != tag {
                    return None;
                }
                if f.fields.len() != 3 || f.fields[0] != name {
                    return Some(Ack::Bad);
                }
                // The content decides; the write status only explains a
                // mismatch (`printf` may report errors on bytes it did write).
                let good = match caps.tool {
                    Some(t) => f.fields[2] == t.digest(part),
                    None => caps.decode(&f.fields[2]).as_deref() == Some(part),
                };
                Some(if good {
                    Ack::Ok
                } else if f.fields[1] == "1" {
                    Ack::WriteFailed
                } else {
                    Ack::Bad
                })
            })?;
            match result {
                Wait::Got(Ack::Ok) => {
                    self.up_scale = (self.up_scale + 1).min(8);
                    return Ok(size);
                }
                Wait::Got(Ack::WriteFailed) => {
                    self.retries += 1;
                    if let Some(fail) = self.check_staging()? {
                        return Err(fail);
                    }
                    if !tries.damaged() {
                        return Err(self.exhausted());
                    }
                }
                Wait::Got(Ack::Bad) | Wait::Broken => {
                    self.up_scale = (self.up_scale / 2).max(1);
                    self.missed(&mut tries, false)?;
                }
                Wait::Timeout => {
                    self.up_scale = (self.up_scale / 2).max(1);
                    self.missed(&mut tries, true)?;
                }
            }
        }
    }

    /// Uploads `data` to `${_spd}/<name>`, verified end to end.
    fn upload(&mut self, name: &str, data: &[u8]) -> Result<(), Fail> {
        let caps = self.caps();
        for _ in 0..2 {
            let mut offset = 0;
            let mut parts = 0;
            while offset < data.len() || parts == 0 {
                offset += self.put_chunk(&format!("{name}.{parts}"), &data[offset..])?;
                parts += 1;
            }
            let append = caps.append("$x.$i", "$x");
            let whole = caps.tool.map(|t| t.digest(data));
            let report = caps.digest_of("$x");
            // Assembly runs one `cat` per part: allow for it.
            let (written, ok) = self.request_slow(
                64,
                Duration::from_millis(10) * parts as u32,
                |tag| {
                    format!(
                        r"x=${{_spd:?}}/{name};w=0;: >$x||w=1;i=0;while [ $i -lt {parts} ];do {append}||{{ w=1;break;}};i=$((i+1));done;{report}printf \\036F%s:%s:%s\\037 {tag} $w $1;{}",
                        "\r"
                    )
                },
                |tag, f| {
                    (f.kind == b'F' && f.tag == tag).then(|| {
                        let ok = f.fields.len() == 2
                            && match &whole {
                                Some(w) => &f.fields[1] == w,
                                None => f.fields[1] == "-",
                            };
                        Ok((f.fields.first().is_none_or(|w| w != "1"), ok))
                    })
                },
            )?;
            if !ok
                && !written
                && let Some(fail) = self.check_staging()?
            {
                return Err(fail);
            }
            // Without a checksum tool, read the assembled file back.
            if ok && (caps.tool.is_some() || self.readback(name, data)?) {
                return Ok(());
            }
            self.retries += 1;
        }
        Err(self.exhausted())
    }

    /// Fetches `count` BLOCK-byte blocks of staging file `name` from block
    /// `offset`. Returns the decoded bytes and whether a checksum verified them.
    fn fetch(
        &mut self,
        name: &str,
        offset: usize,
        count: usize,
        exact: Option<usize>,
    ) -> Result<Option<(Vec<u8>, bool)>, Fail> {
        let caps = self.caps();
        let tag = self.tag();
        let digest_ok = caps.tool.is_some() && caps.dd;
        let line = if caps.dd {
            let report = caps.digest_of("$x/p");
            format!(
                r"o={offset};n={count};x=${{_spd:?}};rm -f $x/p;dd if=$x/{name} bs={BLOCK} skip=$o count=$n 2>/dev/null >$x/p&&{report}printf \\036D%s:%s:%s: {tag} $o $1;{};printf \\037;{}",
                caps.enc("$x/p"),
                "\r"
            )
        } else {
            let range = match caps.down {
                Down::Od => format!(
                    "od -An -v -tx1 -j {} -N {} $x/{name}",
                    offset * BLOCK,
                    count * BLOCK
                ),
                Down::Hexdump => format!(
                    r#"hexdump -v -s {} -n {} -e 1/1\ \"%02x\" $x/{name}"#,
                    offset * BLOCK,
                    count * BLOCK
                ),
                // base64 without dd: whole file only (count covers it).
                Down::Base64 => format!("base64<$x/{name}"),
            };
            format!(
                r"x=${{_spd:?}};printf \\036D%s:%s:-: {tag} {offset};{range};printf \\037;{}",
                "\r"
            )
        };
        let expect = count * BLOCK * 4 + 100;
        let off = offset.to_string();
        let got = self.exchange(&line, expect, Duration::ZERO, |f| {
            if f.kind != b'D' || f.tag != tag {
                return None;
            }
            if f.fields.len() != 3 || f.fields[0] != off {
                return Some(None);
            }
            let Some(data) = caps.decode(&f.fields[2]) else {
                return Some(None);
            };
            if data.len() > count * BLOCK || exact.is_some_and(|n| n != data.len()) {
                return Some(None);
            }
            if digest_ok {
                let t = caps.tool?;
                Some((t.digest(&data) == f.fields[1]).then_some((data, true)))
            } else {
                Some(Some((data, false)))
            }
        })?;
        match got {
            Wait::Got(Some(result)) => Ok(Some(result)),
            Wait::Got(None) | Wait::Broken => {
                self.retries += 1;
                Ok(None)
            }
            Wait::Timeout => {
                self.recover()?;
                Ok(None)
            }
        }
    }

    fn block_count(&self) -> usize {
        if self.caps().whole_files() {
            1 << 18
        } else {
            self.pull_blocks
        }
    }

    /// Grows the download block count after a good read, shrinks it after a
    /// bad one.
    fn adapt_blocks(&mut self, good: bool) {
        self.pull_blocks = if good {
            (self.pull_blocks * 2).min(self.max_pull_blocks)
        } else {
            (self.pull_blocks / 2).max(1)
        };
    }

    /// Counts a block read that brought nothing usable; fails after too
    /// many in a row.
    fn fetch_failed(&mut self, failures: &mut usize) -> Result<(), Fail> {
        self.adapt_blocks(false);
        *failures += 1;
        if *failures > TRIES * 2 {
            return Err(self.exhausted());
        }
        Ok(())
    }

    /// Reads a staging file of unknown or known length, verified per block
    /// (checksum, or two identical reads). Stops at end of file.
    fn pull(&mut self, name: &str, len: Option<usize>, max: usize) -> Result<Vec<u8>, Fail> {
        let mut out: Vec<u8> = Vec::new();
        let mut failures = 0;
        loop {
            if let Some(len) = len
                && out.len() >= len
            {
                return Ok(out);
            }
            let offset = out.len() / BLOCK;
            let mut count = self.block_count();
            let mut exact = None;
            if let Some(len) = len {
                count = count.min((len - offset * BLOCK).div_ceil(BLOCK)).max(1);
                exact = Some((len - offset * BLOCK).min(count * BLOCK));
            }
            let mut block = self.fetch(name, offset, count, exact)?;
            if let Some((data, false)) = &block {
                // Unverified: accept only if a second read agrees.
                let again = self.fetch(name, offset, count, exact)?;
                if again.as_ref().map(|a| &a.0) != Some(data) {
                    block = None;
                }
            }
            match block {
                Some((data, _)) => {
                    let short = data.len() < count.saturating_mul(BLOCK);
                    out.extend_from_slice(&data);
                    failures = 0;
                    self.adapt_blocks(true);
                    if out.len() > max {
                        return Err(Fail::Soft(E_OUTPUT.into()));
                    }
                    if short || self.caps().whole_files() {
                        return Ok(out);
                    }
                }
                None => self.fetch_failed(&mut failures)?,
            }
        }
    }

    /// Without a checksum tool: read a staged file back and compare.
    fn readback(&mut self, name: &str, expected: &[u8]) -> Result<bool, Fail> {
        let mut offset = 0;
        let mut mismatches = 0;
        let mut failures = 0;
        // A decoded block that differs may be line noise in the reply, not a
        // bad file: only two identical wrong reads condemn the file.
        let mut wrong: Option<Vec<u8>> = None;
        // Whole-file reads (base64 without dd) see any extra bytes directly;
        // block reads end with a read just past the expected end, which must
        // come back empty (a longer file is not a match).
        let whole = self.caps().whole_files();
        let blocks = expected.len().div_ceil(BLOCK);
        let eof_probe = !whole && expected.len().is_multiple_of(BLOCK);
        let last = if eof_probe { blocks + 1 } else { blocks.max(1) };
        while offset < last {
            let start = (offset * BLOCK).min(expected.len());
            let count = if offset >= blocks {
                1
            } else {
                self.block_count().min(blocks - offset).max(1)
            };
            let want = &expected[start..(start + count * BLOCK).min(expected.len())];
            // No `exact` length: a longer reply is a mismatch, not noise.
            match self.fetch(name, offset, count, None)? {
                Some((data, _)) if data == want => {
                    offset += count;
                    mismatches = 0;
                    failures = 0;
                    wrong = None;
                    self.adapt_blocks(true);
                    if whole {
                        return Ok(true);
                    }
                }
                Some((data, _)) => {
                    mismatches += 1;
                    self.retries += 1;
                    self.adapt_blocks(false);
                    // Blocks shrink after a mismatch, so compare the overlap.
                    let repeated = wrong
                        .as_ref()
                        .is_some_and(|w| w.starts_with(&data) || data.starts_with(w));
                    if repeated || mismatches >= TRIES {
                        return Ok(false);
                    }
                    wrong = Some(data);
                }
                None => self.fetch_failed(&mut failures)?,
            }
        }
        Ok(true)
    }

    /// Runs `inner` (shell text) only after it is verified on the target.
    /// Small inners travel in one frame; larger ones are staged first.
    /// Returns the tag the inner was built with and the frame's text length.
    /// A failed verification answers `N` with the write status (`1` when the
    /// staging file could not be written).
    fn send_guarded(&mut self, inner: &dyn Fn(&str) -> String) -> Result<(String, usize), Fail> {
        let caps = self.caps();
        let tag = self.tag();
        let text = inner(&tag);
        if let Some(t) = caps.tool {
            let check = format!(
                r"set -- $({}<${{_spd:?}}/g);if [ $1 = {} ];then . ${{_spd:?}}/g;else printf \\036N%s:%s\\037 {tag} ${{w:-0}};fi;",
                t.name(),
                t.digest(text.as_bytes())
            );
            let header = format!("{};{check}\r", caps.writer("${_spd:?}/g"));
            let budget = FRAME.saturating_sub(header.len() + HEREDOC_END.len());
            let (size, body) = caps.body(text.as_bytes(), budget);
            if size == text.len() {
                let frame = format!("{header}{body}{HEREDOC_END}");
                self.send(&frame)?;
                return Ok((tag, frame.len()));
            }
            self.upload("g", text.as_bytes())?;
            let line = format!("w=0;{check}\r");
            self.send(&line)?;
            Ok((tag, line.len()))
        } else {
            // Verified on the host by read-back before it is sourced.
            self.upload("g", text.as_bytes())?;
            let line = "x=${_spd:?};. $x/g;\r".to_string();
            self.send(&line)?;
            Ok((tag, line.len()))
        }
    }

    fn guarded_simple(&mut self, kind: u8, inner: impl Fn(&str) -> String) -> Result<(), Fail> {
        self.guarded_simple_tries(kind, inner, TRIES)
    }

    fn guarded_simple_tries(
        &mut self,
        kind: u8,
        inner: impl Fn(&str) -> String,
        tries: usize,
    ) -> Result<(), Fail> {
        for _ in 0..tries {
            let (tag, sent) = self.send_guarded(&inner)?;
            let deadline = Instant::now() + self.reply_timeout(sent, 32);
            // Not `early`: a guarded command is not idempotent.
            match self.wait_frame(deadline, false, |f| {
                if f.tag != tag {
                    None
                } else if f.kind == kind {
                    Some(None)
                } else if f.kind == b'N' {
                    Some(Some(f.fields.first().is_some_and(|w| w == "1")))
                } else {
                    None
                }
            })? {
                Wait::Got(None) => return Ok(()),
                Wait::Got(Some(write_failed)) => {
                    self.retries += 1;
                    if write_failed && let Some(fail) = self.check_staging()? {
                        return Err(fail);
                    }
                }
                Wait::Timeout | Wait::Broken => self.recover()?,
            }
        }
        Err(self.exhausted())
    }

    // ---- staged execution ----------------------------------------------

    fn query(&mut self, xid: u64) -> Result<RunState, Fail> {
        let sid = self.sid.clone();
        let caps = self.caps();
        self.confirmed(
            140,
            |tag| format!("{}\r", status_line(&caps, tag, xid)),
            |_, f| parse_status(&sid, &caps, xid, f),
        )
    }

    /// Types a status query for run `xid` without waiting for the answer.
    fn send_query(&mut self, caps: &Caps, xid: u64, may_ping: bool) -> Result<(), Fail> {
        let tag = self.tag();
        let line = format!("{}\r", status_line(caps, &tag, xid));
        self.send_as(&line, may_ping)
    }

    /// Makes sure a late copy of run `xid` can never start it.
    fn seal(&mut self, xid: u64) -> Result<(), Fail> {
        let line = format!(
            r"h=0;read h 2>/dev/null <${{_spd:?}}/h;[ ${{h:-0}} -lt {xid} ]&&{};{}",
            record_id(xid),
            "\r"
        );
        self.send(&line)
    }

    pub(super) fn exec(
        &mut self,
        command: &str,
        input: &[u8],
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<CommandOutput, Fail> {
        self.counter += 1;
        let xid = self.counter;
        let result = self.exec_staged(xid, command.as_bytes(), input, timeout, max_bytes);
        if let Some(r) = self.ready.as_mut() {
            r.prev = Some(xid);
        }
        if let Err(Fail::Soft(_)) = &result {
            // Nothing of this run may start later (best effort; the session
            // shell answered a resync just before).
            let _ = self.seal(xid);
        }
        result
    }

    /// Retries ran out while a run request may have reached the target: after
    /// a resync, ask the target what happened instead of guessing.
    fn settle(&mut self, xid: u64) -> Result<Status, Fail> {
        self.recover()?;
        let state = self.ask(xid)?;
        self.outcome(state, E_NO_STATUS)
    }

    /// `query` once the run request may have reached the target: if that
    /// runs out of retries, the command's result is unknown.
    fn ask(&mut self, xid: u64) -> Result<RunState, Fail> {
        self.query(xid).map_err(|fail| match fail {
            Fail::Soft(_) => Fail::Soft(E_RETRY_UNKNOWN.into()),
            other => other,
        })
    }

    /// What run state `state` means for the caller: the status of a finished
    /// run, or the error to report. `started` is the error for a run that
    /// started but left no status. A run that never started (`None`) is
    /// reported as not run; callers that may still retry it check first.
    fn outcome(&mut self, state: RunState, started: &str) -> Result<Status, Fail> {
        match state {
            RunState::Done(status) => Ok(status),
            RunState::Started => Err(Fail::Soft(started.into())),
            RunState::None => Err(Fail::Soft(E_NOT_RUN.into())),
            RunState::NoSpace => Err(self.staging_or(E_NOT_RUN)?),
            RunState::CopyFailed => Err(self.copy_failed()?),
        }
    }

    fn exec_staged(
        &mut self,
        xid: u64,
        script: &[u8],
        input: &[u8],
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<CommandOutput, Fail> {
        let caps = self.caps();
        let delimiter = format!("SP_EOF_{}", self.sid);
        let embed_script = script.len() <= 1500
            && !script.contains(&0)
            && std::str::from_utf8(script).is_ok()
            && !String::from_utf8_lossy(script).contains(&delimiter);
        let embed_input = !input.is_empty() && input.len() <= 300;
        let mut uploads_left = 2;
        let mut uploaded = false;
        let mut attempts = 0;
        // Phase 1: stage and run. Until a run frame was sent, every failure
        // means "not run"; afterwards the target is asked (`settle`).
        let status = 'run: loop {
            if !uploaded {
                if !embed_script {
                    self.upload(&format!("{xid}.s"), script)?;
                }
                if !input.is_empty() && !embed_input {
                    self.upload(&format!("{xid}.i"), input)?;
                }
                uploaded = true;
            }
            attempts += 1;
            if attempts > RUN_ATTEMPTS {
                break 'run self.settle(xid)?;
            }
            let (sid, prev) = (self.sid.clone(), self.ready.as_ref().and_then(|r| r.prev));
            let inner = |tag: &str| {
                run_inner(
                    &caps,
                    &sid,
                    prev,
                    tag,
                    xid,
                    script,
                    embed_script,
                    input,
                    embed_input,
                    max_bytes,
                )
            };
            let (tag, sent) = match self.send_guarded(&inner) {
                Ok(sent) => sent,
                // Earlier attempts were confirmed not to have run.
                Err(Fail::Soft(m)) if m == E_RETRY && attempts > 1 => {
                    break 'run self.settle(xid)?;
                }
                Err(fail) => return Err(fail),
            };
            let start = Instant::now();
            let full = start + self.wire(sent) * 2 + timeout + self.latency * 2;
            let mut next_query = start + self.reply_timeout(sent, 40);
            let mut backoff = (self.latency * 2).max(Duration::from_secs(4));
            let mut queued: u32 = 0;
            let mut started = false;
            let mut seen: Option<RunState> = None;
            loop {
                let now = Instant::now();
                if now >= full || self.boot_evidence() {
                    break;
                }
                if now >= next_query {
                    if queued < 3 && self.may_query()? {
                        self.send_query(&caps, xid, false)?;
                        queued += 1;
                    }
                    next_query = now + backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(20));
                }
                let step = next_query.min(full).min(now + Duration::from_millis(250));
                let Some(raw) = self.next_raw(step)? else {
                    continue;
                };
                let Some(f) = parse_frame(&raw) else {
                    // Broken frame: ask for the status again soon.
                    if started {
                        next_query = next_query.min(Instant::now() + Duration::from_millis(200));
                    }
                    continue;
                };
                if f.tag == tag {
                    match f.kind {
                        b'N' => {
                            self.retries += 1;
                            if f.fields.first().is_some_and(|w| w == "1")
                                && let Some(fail) = self.check_staging()?
                            {
                                return Err(fail);
                            }
                            continue 'run;
                        }
                        b'E' => {
                            // Staged files failed verification on the target:
                            // nothing ran.
                            self.retries += 1;
                            uploads_left -= 1;
                            if uploads_left < 0 {
                                return Err(self.exhausted());
                            }
                            if !(embed_script && (input.is_empty() || embed_input)) {
                                uploaded = false;
                            }
                            continue 'run;
                        }
                        // The run id could not be recorded: nothing ran.
                        b'Z' => return Err(self.staging_or(E_ID_WRITE)?),
                        b'B' => {
                            started = true;
                            next_query = Instant::now() + backoff;
                            continue;
                        }
                        _ => {}
                    }
                }
                match parse_status(&self.sid, &caps, xid, &f) {
                    Some(Ok(state)) => {
                        // Without a checksum tool, act only on a status seen twice.
                        if caps.tool.is_none() && seen.as_ref() != Some(&state) {
                            seen = Some(state);
                            self.send_query(&caps, xid, true)?;
                            continue;
                        }
                        match state {
                            RunState::None if !started => {
                                self.retries += 1;
                                continue 'run;
                            }
                            RunState::None => {
                                // The run's files vanished: is it still our shell?
                                self.recover()?;
                                return Err(Fail::Soft(E_RETRY_UNKNOWN.into()));
                            }
                            state => break 'run self.outcome(state, E_NO_STATUS)?,
                        }
                    }
                    Some(Err(())) => {
                        next_query = next_query.min(Instant::now() + Duration::from_millis(200));
                        queued = queued.saturating_sub(1);
                    }
                    None => {}
                }
            }
            // Deadline passed (or the device rebooted) with no status:
            // interrupt, resync, then ask.
            // Not into a restarting device: recover() reports the reboot.
            if !self.booting() {
                self.send("\x03")?;
            }
            match self.recover() {
                Ok(()) => {}
                Err(Fail::Fatal(_)) => return Err(Fail::Fatal(E_UNKNOWN.into())),
                Err(fail) => return Err(fail),
            }
            match self.ask(xid)? {
                RunState::None if attempts < RUN_ATTEMPTS => {
                    self.retries += 1;
                    continue 'run;
                }
                state => break 'run self.outcome(state, E_TIMEOUT)?,
            }
        };
        self.collect(&caps, xid, status, max_bytes)
    }

    /// Phase 2 of `exec_staged`: run `xid` finished with `status`. Pulls
    /// stdout and stderr; any soft failure from here on must say that the
    /// command ran.
    fn collect(
        &mut self,
        caps: &Caps,
        xid: u64,
        mut status: Status,
        max_bytes: usize,
    ) -> Result<CommandOutput, Fail> {
        let ran = |fail: Fail| match fail {
            Fail::Soft(m) if m == E_RETRY => Fail::Soft(E_OUTPUT_LOST.into()),
            other => other,
        };
        for round in 0..3 {
            let total = status.out.len.unwrap_or(0) + status.err.len.unwrap_or(0);
            if total > max_bytes {
                return Err(Fail::Soft(E_OUTPUT.into()));
            }
            let stdout = match status.out.len {
                Some(0) => vec![],
                len => self
                    .pull(&format!("{xid}.o"), len, max_bytes)
                    .map_err(ran)?,
            };
            let stderr = match status.err.len {
                Some(0) => vec![],
                len => self
                    .pull(
                        &format!("{xid}.e"),
                        len,
                        max_bytes.saturating_sub(stdout.len()),
                    )
                    .map_err(ran)?,
            };
            let exact = |stream: &Stream, data: &[u8]| {
                stream.len.is_none_or(|l| l == data.len())
                    && match (&stream.digest, caps.tool) {
                        (Some(d), Some(t)) => *d == t.digest(data),
                        _ => true,
                    }
            };
            if exact(&status.out, &stdout) && exact(&status.err, &stderr) {
                if stdout.len() + stderr.len() > max_bytes {
                    return Err(Fail::Soft(E_OUTPUT.into()));
                }
                return Ok(CommandOutput {
                    stdout,
                    stderr,
                    code: status.code,
                });
            }
            self.retries += 1;
            self.pull_blocks = 1;
            if round < 2 {
                match self.query(xid).map_err(ran)? {
                    RunState::Done(fresh) => status = fresh,
                    _ => return Err(ran(self.exhausted())),
                }
            }
        }
        Err(ran(self.exhausted()))
    }
}

/// Free KiB from `df -k` output: the "Avail..." column of the last line.
fn df_available(text: &str) -> Option<u64> {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let header = lines.iter().position(|l| l.contains("Avail"))?;
    let column = lines[header]
        .split_whitespace()
        .position(|w| w.starts_with("Avail"))?;
    // busybox wraps a long device name onto its own line: join the words.
    let data: Vec<&str> = lines
        .get(header + 1..)?
        .iter()
        .flat_map(|l| l.split_whitespace())
        .collect();
    data.get(column)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubled_markers() {
        assert_eq!(doubled("-:-").as_deref(), Some("-"));
        assert_eq!(doubled("/tmp/a:b:/tmp/a:b").as_deref(), Some("/tmp/a:b"));
        assert_eq!(doubled("/tmp/x:/tmp/y"), None);
        assert_eq!(doubled("/tmp/x"), None);
        assert_eq!(doubled(""), None);
        assert_eq!(doubled("中:中").as_deref(), Some("中"));
        assert_eq!(doubled("中:a"), None);
    }

    #[test]
    fn md5_rfc1321_vectors() {
        for (input, hex) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ] {
            assert_eq!(DigestTool::Md5.digest(input.as_bytes()), hex);
        }
    }

    /// POSIX cksum against the system's `cksum` (POSIX on macOS and GNU),
    /// across lengths whose octet count encodes in 0, 1, 2 and 3 bytes.
    #[test]
    fn posix_cksum_matches_system_cksum() {
        // Empty input: CRC of nothing, complemented.
        assert_eq!(posix_cksum(b""), 4_294_967_295);
        for len in [1usize, 9, 255, 256, 4096, 70_000] {
            let data: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            let mut child = std::process::Command::new("cksum")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            std::io::Write::write_all(child.stdin.as_mut().unwrap(), &data).unwrap();
            drop(child.stdin.take());
            let out = child.wait_with_output().unwrap();
            let text = String::from_utf8(out.stdout).unwrap();
            let expected: u32 = text.split_whitespace().next().unwrap().parse().unwrap();
            assert_eq!(posix_cksum(&data), expected, "length {len}");
        }
    }

    #[test]
    fn df_parsing() {
        let mac = "Filesystem   1024-blocks Used Available Capacity iused      ifree %iused  Mounted on\n/dev/disk7s1        3032  140      2892     5%       2 4294967277    0%   /tmp/x\n";
        assert_eq!(df_available(mac), Some(2892));
        let busybox = "Filesystem           1K-blocks      Used Available Use% Mounted on\ntmpfs                   123      4       119   3% /tmp\n";
        assert_eq!(df_available(busybox), Some(119));
        let wrapped = "Filesystem           1K-blocks      Used Available Use% Mounted on\n/dev/very/long/device/name\n                        123      4       119   3% /tmp\n";
        assert_eq!(df_available(wrapped), Some(119));
        assert_eq!(df_available(""), None);
    }

    /// The printf upload codec reproduces arbitrary text through `/bin/sh`.
    #[cfg(unix)]
    #[test]
    fn printf_codec_round_trip() {
        let caps = Caps {
            up: Up::Printf,
            down: Down::Od,
            tool: None,
            dd: true,
            cat: true,
            head: true,
            wc: true,
        };
        let mut data: Vec<u8> = (0..=255u8).collect();
        data.extend_from_slice(
            run_inner(
                &caps,
                "abc",
                Some(1),
                "t1",
                2,
                b"echo hi",
                true,
                b"",
                false,
                1000,
            )
            .as_bytes(),
        );
        data.extend_from_slice(b"-x 0-1 \\0101 \\c %s %% -- 00 a-1-");
        // Lines are split every 300 characters: one must start at a `-`.
        data.push(b'x');
        data.extend_from_slice(&[b'-'; 700]);
        let (used, body) = caps.body(&data, 1 << 20);
        assert_eq!(used, data.len());
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let script = format!(
            "w=0;while read -r l;do printf $l||w=1;done>{}<<\\:\n{}:\nprintf %s $w\n",
            out.display(),
            body.replace('\r', "\n")
        );
        let result = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .output()
            .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), data);
        assert_eq!(
            result.stdout,
            b"0",
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn early_kernel_lines_mean_booting() {
        let boot = "[    0.318823] init: Console is alive\r\n[    0.330686] init: - preinit -\r\n";
        assert!(early_kernel_lines(boot));
        // One line (possibly altered by noise) is not enough.
        assert!(!early_kernel_lines(
            "[    2.123456] usb 1-1: new device\r\n"
        ));
        // Late kernel messages are not a boot.
        assert!(!early_kernel_lines(
            "[   42.123456] usb 1-1: a\r\n[ 1234.000001] usb 1-1: b\r\n"
        ));
        // Shell text with brackets.
        assert!(!early_kernel_lines(
            "[ -d $d ]&&[ 1.5 = 2 ]&&[    1.23] [ 12.123456]"
        ));
    }

    #[test]
    fn frames_count_damage() {
        let mut broken = 0;
        let mut rx = b"noise\x1fmore\x1eSa1:x\x1f".to_vec();
        assert_eq!(take_frame(&mut rx, &mut broken).unwrap(), b"Sa1:x");
        assert_eq!(broken, 1);
        let mut rx = b"\x1eSa1:x\x1eSa2:y\x1f".to_vec();
        assert_eq!(take_frame(&mut rx, &mut broken).unwrap(), b"Sa2:y");
        assert_eq!(broken, 2);
    }
}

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
use super::codec::{Caps, DigestTool, Down, Frame, Up, parse_frame, take_frame};
use super::link::{ClosedLink, SerialLink};
use crate::transport::CommandOutput;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Maximum bytes sent before the target answers.
const FRAME: usize = 900;
/// Ends a here-document body: the delimiter line, then a spare one in case
/// line noise hit the first (on its own, `:` is a no-op command).
const HEREDOC_END: &str = ":\r:\r";
const TRIES: usize = 8;
/// EOFs a failed resync types at most (see `Proto::resync`): one ends a
/// program reading lines from the console (`ed` with an unchanged buffer,
/// `cat`); `ed` wants a second one when its buffer was changed.
const EOF_STEPS: usize = 2;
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
/// The shell answered no resync, not after Ctrl-C nor (where it is safe)
/// EOF, and nothing showed a reboot or login prompt.
pub(super) const E_EXHAUSTED: &str = "Serial 傳輸重試次數已用盡：Target shell 對中斷與同步探測都沒有回應（可能有程式正在讀取主控台輸入），已關閉連線";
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
/// The same failure while copying the output of a command that already ran
/// (formatted the same way): the caller must not take it for "not run".
pub(super) const E_COPY_FULL: &str =
    "Serial 命令已執行，但輸出無法寫入 Target 暫存目錄（空間不足？），未取回輸出";
/// The run id could not be recorded in the high-water file (`Z`, confirmed
/// by the run status): nothing ran.
pub(super) const E_ID_WRITE: &str = "Target 暫存目錄無法寫入執行編號，命令未執行；連線仍可使用";
/// The files that tell whether a run started (start mark, status, the
/// high-water mark) are gone from the staging directory after the run
/// request may have reached the target: whether it ran cannot be known, and
/// it is never sent again. The staging session is retired (GUI mode left).
pub(super) const E_EVIDENCE_LOST: &str =
    "Serial 命令的執行紀錄在 Target 上遺失，結果未知，未重新執行；已返回主控台模式，請先查證再重試";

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
/// key to stop autoboot") or an early boot prompt (OpenWrt's failsafe
/// prompt), so the transport must not type probes into it. Every pattern
/// holds a space, which never appears literally in an echoed protocol line.
const BOOT_IN_PROGRESS: [&str; 9] = [
    "Booting Linux",
    "Linux version ",
    "U-Boot ",
    "[    0.000000]",
    "reboot: Restarting system",
    "Restarting system.",
    "Hit any key to stop autoboot",
    "Press any key to stop autoboot",
    "to enter failsafe mode",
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
    early_stamps(text).len() >= 2
}

/// Where kernel log stamps earlier than [`EARLY_UPTIME_S`] start in `text`.
fn early_stamps(text: &str) -> Vec<usize> {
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
    early.map(|(at, _)| at).collect()
}

/// True if `text` (what the console showed, oldest first) shows a boot that
/// has not visibly finished: after the last bootloader or kernel start
/// message ([`BOOT_IN_PROGRESS`]; failing that, after the first of at least
/// two early kernel log lines, see [`early_kernel_lines`]) there is neither
/// a login prompt ([`LOGIN_PROMPTS`]) nor a line that starts with a shell
/// prompt (see [`shell_prompt_line`]). A bootloader that printed its
/// countdown and now waits silently for a key is such a boot.
fn boot_unfinished(text: &str) -> bool {
    let strong = BOOT_IN_PROGRESS
        .iter()
        .filter_map(|p| text.rfind(p).map(|at| at + p.len()))
        .max();
    let early = early_stamps(text);
    let start = match strong {
        Some(at) => at,
        None if early.len() >= 2 => early[0] + 1,
        None => return false,
    };
    let rest = &text[start..];
    if LOGIN_PROMPTS.iter().any(|p| rest.contains(p)) {
        return false;
    }
    // The line the boot message is on is not a prompt.
    !rest
        .split(['\n', '\r'])
        .skip(1)
        .any(|line| shell_prompt_line(&strip_csi(line)))
}

/// A line that starts with a shell prompt: one word of at most 64
/// characters, with a letter, digit, `/` or `~` in it, followed by `# `,
/// `$ ` or `% ` (`root@OpenWrt:~# `, `/ # `, `sh-5.2$ `). Not a kernel log
/// line (`[...`), and not U-Boot's `## Booting kernel` or a bootloader
/// prompt ending in `> `.
fn shell_prompt_line(line: &str) -> bool {
    ["# ", "$ ", "% "].iter().any(|end| {
        line.find(end).is_some_and(|at| {
            let head = line[..at].trim_end_matches(' ');
            head.len() <= 64
                && !head.starts_with('[')
                && head.bytes().all(|b| b.is_ascii_graphic())
                && head
                    .bytes()
                    .any(|b| b.is_ascii_alphanumeric() || b == b'/' || b == b'~')
        })
    })
}

/// `line` without terminal control sequences (`ESC [ ... letter`) and other
/// control characters, so a coloured prompt still reads as a prompt.
fn strip_csi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// A random session id: eight lowercase letters. Every takeover gets a new
/// one, so its staging directory name was never used before.
fn new_sid() -> String {
    uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .bytes()
        .take(8)
        .map(|b| (b'a' + b % 26) as char)
        .collect()
}

/// Shell text that sets `_s=1` if the file name `$n` is one this tool
/// generates in the staging directory and may remove, and clears `_s`
/// otherwise: a run's files (`<id>.<s|i|o|e|r|b|t|p|q>`, upload pieces
/// `<id>.<s|i>.<n>`), a guarded script and its pieces (`g`, `g.<n>`), and
/// the bookkeeping that is rewritten as needed (`t`, `p`, `h.n`); not the
/// session's bookkeeping that must stay (`o`, `y`, `h`, `q`). Every number
/// is ASCII digits, at least one. Usable in a typed line (no quotes, no `!`,
/// see `typed_lines_are_short_and_inert`): `$n` and its parts are expanded
/// only in assignments and `case` words, never word-split or globbed, so a
/// name with spaces or glob characters is only ever rejected. The numeric
/// parts are checked by stripping one leading digit at a time (no `[!`); an
/// empty part is `x`. Sets `_a`, `_b`, `_d` and `_s`, nothing else.
macro_rules! disposable_name_rule {
    () => {
        "_a=;_b=0;case $n in g|t|p|h.n) _a=0;;g.*) _a=${n#g.};;*) _a=${n%%.*};case ${n#*.} in [sioerbtpq]) ;;[si].*) _b=${n#*.?.};;*) _a=;;esac;;esac;_d=${_a:-x}${_b:-x};while case $_d in [0-9]*) _d=${_d#?};;*) false;;esac;do :;done;_s=;case x$_d in x) _s=1;;esac;"
    };
}
/// Shell text that clears `k` unless the file name `$n` is one the staging
/// directory uses: [`STAGING_NAME_TYPED`]'s names and the session's
/// bookkeeping. It never sets `k` (the stale-directory sweep accumulates it
/// over a directory's files).
const STAGING_NAME: &str = concat!(
    disposable_name_rule!(),
    "case $n in o|y|h|q) _s=1;;esac;case $_s in 1) ;;*) k=;;esac"
);
/// The rule for a typed line, used where nothing more can be staged (a full
/// staging area): sets `_s=1` for the generated names that may be removed
/// (see `disposable_name_rule`).
const STAGING_NAME_TYPED: &str = disposable_name_rule!();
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
/// Printed (ACK) by a request for each step of work whose number grows with
/// its input: the join of an upload prints one per piece appended. How long
/// such work takes depends on the target (slow flash, a slow disk), so the
/// host paces its wait by these, as file transfer protocols over serial
/// lines time each packet rather than the whole transfer: it credits at most
/// one per step the request has (the host knows how many), and each credited
/// one gives the next step the request's own reply time from its arrival.
/// The last step gives, from its arrival, that time plus as long as the
/// request has run so far (what is left after the last step, the checksum
/// of the joined file, reads what the steps wrote). Bytes beyond the steps
/// (a loop damaged so that it never ends, line noise) extend nothing, so
/// the wait is bounded. A lost request prints none and times out after the
/// latency like any other. The host never types this byte (no echo holds
/// it), the shell prints it for nothing else, and no single bit flip turns
/// it into a frame marker.
const PROGRESS: u8 = 0x06;

/// How a request that prints `PROGRESS` is waited for (see `PROGRESS`).
struct Paced {
    /// When the request was typed.
    sent: Instant,
    /// The time its reply needs, given to each step from its `PROGRESS`.
    step: Duration,
    /// How many steps it has: no more `PROGRESS` than this is credited.
    steps: u64,
    /// `PROGRESS` bytes seen before the request was typed.
    base: u64,
}

impl Paced {
    /// The deadline once the `credited`th `PROGRESS` arrived at `at`: the
    /// next step's allowance, or after the last step that allowance plus
    /// as long as the request has run.
    fn step_deadline(&self, at: Instant, credited: u64) -> Instant {
        if credited >= self.steps {
            at + self.step + at.saturating_duration_since(self.sent)
        } else {
            at + self.step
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
    /// A value the high-water mark `h` is known to have reached (it starts
    /// at 0 at takeover and only grows). A status reply showing `h` below
    /// it, or no `h` at all, means the run evidence was lost.
    floor: u64,
    /// The session shell ignores end-of-file (`set -o ignoreeof`, confirmed
    /// by the setup) and the console's `eof` key is left defined: the
    /// resync may then type EOF (see `resync`).
    eof: bool,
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
    /// Never started: the high-water mark is intact and below the run id.
    None,
    NoSpace,
    /// The script ran, but copying its output for transfer failed.
    CopyFailed,
    /// The script ran, but a capture file is missing or unreadable.
    OutputGone,
    /// No start mark and no status, and the high-water mark is missing or
    /// went back: whether the run started cannot be known.
    Lost,
}

/// Status query. The reply content is
/// `done:code:out_len:out_digest:err_len:err_digest`, `started` or
/// `none:<high-water mark, or - if unreadable>`; it is checksummed when a
/// tool exists (else the host confirms it by asking twice). Without `wc`, a
/// length is `0` for an empty stream and `-` otherwise, so an empty stderr
/// never costs a pull. A length is `m` when the capture file is missing or
/// unreadable: the output is lost, never an empty stream.
fn status_line(caps: &Caps, tag: &str, xid: u64) -> String {
    let len = |v: &str, f: &str| {
        let size = if caps.wc {
            format!("{v}=$(wc -c<{f})")
        } else {
            format!("{v}=0&&[ -s {f} ]&&{v}=-")
        };
        format!("{v}=m;[ -r {f} ]&&{size};")
    };
    let lens = len("lo", "$x.o") + &len("le", "$x.e");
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
        r"x=${{_spd:?}}/{xid};if [ -f $x.r ];then c=;read c<$x.r;{lens}{digs}printf done:%s:%s:%s:%s:%s ${{c:-e}} ${{lo:-x}} ${{po:-x}} ${{le:-x}} ${{pe:-x}};elif [ -f $x.b ];then printf started;else m=-;read m 2>/dev/null <${{_spd}}/h;printf none:%s ${{m:--}};fi>${{_spd}}/q;{dig_q}v=;read v<${{_spd}}/q;printf \\036S%s:%s:%s:%s\\037 {tag} {xid} $1 $v;"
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

/// Parses a status reply for run `xid`. `floor` is a value the high-water
/// mark is known to have reached: `none` counts as "never started" only if
/// the mark is still readable, at least `floor` and below `xid` (the run id
/// is recorded in it before anything starts); otherwise the evidence is
/// lost.
fn parse_status(
    sid: &str,
    caps: &Caps,
    xid: u64,
    floor: u64,
    f: &Frame,
) -> Option<Result<RunState, ()>> {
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
    if let Some(mark) = content.strip_prefix("none:") {
        return Some(match mark {
            "-" => Ok(RunState::Lost),
            m if !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()) => match m.parse::<u64>() {
                Ok(h) if (floor..xid).contains(&h) => Ok(RunState::None),
                _ => Ok(RunState::Lost),
            },
            _ => Err(()),
        });
    }
    Some(match content.as_str() {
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
            // A capture file is missing or unreadable: the script ran, its
            // output is lost (never an empty stream).
            if parts[2] == "m" || parts[4] == "m" {
                return Some(Ok(RunState::OutputGone));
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

/// Typed line that removes what was staged after a staging write failed for
/// lack of space: regular files with exact staging names (see
/// `STAGING_NAME_TYPED`), not the session's bookkeeping; answers `C` with
/// `0`, or `1` if an `rm` failed. `$f` is expanded unquoted only once the
/// name passed the rule, which accepts only digits, dots and letters (and
/// `$_spd` is a generated path of the same kind).
fn full_staging_cleanup(tag: &str) -> String {
    format!(
        r"_e=0;for f in ${{_spd:?}}/*;do n=${{f##*/}};{STAGING_NAME_TYPED}case $_s in 1) [ -f $f ]&&[ ! -L $f ]&&{{ rm -f $f||_e=1;}};;esac;done;printf \\036C%s:%s\\037 {tag} $_e;",
    )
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
        // The previous run's files: regular files with staging names only
        // (`12.notes` is not one of them).
        s += &format!(
            "for e in ${{_spd:?}}/{prev}.*; do\n[ -f \"$e\" ] && [ ! -L \"$e\" ] || continue\nn=${{e##*/}}; k=1\n{STAGING_NAME}\n[ -n \"$k\" ] && rm -f \"$e\"\ndone\n"
        );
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
        // Writing them can still fail on the target: each must exist and
        // have its exact length (`wc`), or at least not be empty.
        None => {
            let sized = |f: &str, n: usize| match (caps.wc, n) {
                (true, n) => format!("[ $(wc -c 2>/dev/null <{f}) -eq {n} ] 2>/dev/null"),
                (false, 0) => format!("[ -f {f} ]"),
                (false, _) => format!("[ -s {f} ]"),
            };
            let script_len = script.len() + usize::from(embed_script);
            let mut check = sized("$x.s", script_len);
            if !input.is_empty() {
                check += &format!(" && {}", sized("$x.i", input.len()));
            }
            check
        }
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
    // leaves the old `h` intact and reports `Z`: nothing ran. The host takes
    // `Z` for that only once the status below confirms it (`none` with the
    // old mark): the kind byte has no checksum, and noise could turn `B`
    // into `Z`.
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

/// Setup part: `ignoreeof` only where `set +o` lists it (a shell without
/// the option would abort the script at `set -o`); `_spi` remembers that
/// the session turned it on, for `RESTORE_IGNOREEOF`. `e` is `eof` unless
/// the shell now ignores EOF: that key is then left defined (`stty`), and
/// the reply says which (see `Ready::eof`).
const SETUP_IGNOREEOF: &str = "case $(set +o) in *+o\\ ignoreeof*) set -o ignoreeof;_spi=1;;esac\ne=eof;case $(set +o) in *-o\\ ignoreeof*) e=;;esac\n";
/// Release part (see `restore`): `ignoreeof` off again if the session
/// turned it on.
const RESTORE_IGNOREEOF: &str = "[ -z \"$_spi\" ] || set +o ignoreeof\nunset _spi\n";

/// Session setup, run guarded at takeover: `ignoreeof` for the session
/// shell, tty settings (`stty`: the target has it), the owner marker (shell
/// PID and boot id), then cleanup of staging directories that are provably
/// dead: from another boot, from
/// an earlier session of this very shell, or whose owner shell no longer
/// exists. Only what this tool provably created is ever removed: the exact
/// generated name (prefix and eight lowercase letters, not a symlink), an
/// owner marker, and nothing in it but regular files with the names
/// staging uses. Anything else stays, however old (a user's
/// `$HOME/.shell-projection-serial-notes`, say). The current directory
/// (`sid`) is never touched. The high-water mark starts at 0: from now on a
/// missing `h` means the run evidence was lost (see `parse_status`).
fn setup_script(stty: bool, sid: &str, tag: &str) -> String {
    let stty = if stty {
        "stty -echo -ixon 2>/dev/null\nfor a in $e quit susp dsusp discard lnext; do stty $a undef 2>/dev/null; done\n"
    } else {
        ""
    };
    format!(
        r#"{SETUP_IGNOREEOF}{stty}b=;read b 2>/dev/null </proc/sys/kernel/random/boot_id
echo $$ ${{b:--}} >$_spd/o
echo 0 >$_spd/h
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
{STAGING_NAME}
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
printf '\036K%s:%s\037' {tag} ${{e:-ignoreeof}}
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
    /// Recent raw bytes from the target, for reboot / login detection. In
    /// console mode it is the console tail the raw reader saw, which the
    /// next takeover checks for a boot that has not finished.
    seen: Vec<u8>,
    /// Cleared by the transport on disconnect, so long waits stop at once.
    live: Arc<AtomicBool>,
    /// `SHELL_PROJECTION_SERIAL_TRACE=1` prints protocol events to stderr:
    /// frame kinds and lengths, never their content.
    trace: bool,
    /// When the target last sent a byte.
    last_rx: Option<Instant>,
    /// When the target last sent `PROGRESS`, and how many it has sent.
    progress: Option<Instant>,
    progress_count: u64,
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
        let sid = new_sid();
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
            progress: None,
            progress_count: 0,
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
    /// What the console showed (`seen`, a reboot banner say) is kept: the
    /// next takeover waits until a prompt follows it.
    fn abandon(&mut self) {
        self.ready = None;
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

    /// Terminal-mode passthrough read. What arrives is also kept in the
    /// console tail (`seen`) for the next takeover.
    pub(super) fn read_raw(&mut self, timeout: Duration) -> std::io::Result<Vec<u8>> {
        let mut buf = [0u8; 4096];
        let n = self.link.read(&mut buf, timeout)?;
        if n > 0 {
            self.heard();
            self.remember(&buf[..n]);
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
        let progress = bytes.iter().filter(|b| **b == PROGRESS).count() as u64;
        if progress > 0 {
            self.progress = self.last_rx;
            self.progress_count += progress;
        }
        self.rx.extend_from_slice(bytes);
        self.remember(bytes);
    }

    /// Keeps `bytes` in `seen`, of which the last `SEEN_MAX / 2` to
    /// `SEEN_MAX` bytes are kept.
    fn remember(&mut self, bytes: &[u8]) {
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
    /// - nothing is typed once a restart is visible on the console (checked
    ///   before every piece of a line);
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
        self.stop_if_booting()?;
        let typed = text.bytes().next().is_some_and(|b| b >= 0x20);
        if may_ping && typed && idle && self.prompt.pings() {
            self.ping()?;
        }
        if self.trace {
            eprintln!("serial> line of {} bytes", text.len());
        }
        // Write in small pieces and collect whatever the target echoed in
        // between. Otherwise, with echo still on, the target can block on a
        // full output queue, stop reading input, and stall this write.
        // Each piece must be taken by the target before the next one is
        // written (see `drained`); pieces grow from FIRST_PIECE to PIECE.
        // A restart can show between two pieces (or in the answer to the
        // ping): what arrived is checked before every piece.
        let mut rest = text.as_bytes();
        let mut size = FIRST_PIECE;
        while !rest.is_empty() {
            let (piece, tail) = rest.split_at(size.min(rest.len()));
            self.take_pending()?;
            self.stop_if_booting()?;
            self.link.write_all(piece)?;
            self.drained()?;
            rest = tail;
            size = (size * 2).min(PIECE);
        }
        Ok(())
    }

    /// Nothing is typed once the console showed a restart (see `booting`):
    /// GUI mode is left, and what the target has not taken yet is
    /// discarded. The takeover checked what came before it and starts with
    /// an empty `seen`, so whatever shows up here is new.
    fn stop_if_booting(&mut self) -> Result<(), Fail> {
        if self.booting() {
            if self.trace {
                eprintln!("serial: restart on the console, typing stopped");
            }
            self.abandon();
            return Err(Fail::Console(E_REBOOTED.into()));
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
            eprintln!("serial> ping");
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
                    eprintln!("serial: no answer to ping ({} bytes heard)", answer.len());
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
                "serial: ping answer of {} bytes, prompt end of {} bytes",
                answer.len(),
                end.as_ref().map_or(0, Vec::len)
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
                    // The kind byte only: tags hold the session id.
                    let kind = frame.first().copied().unwrap_or(b'?');
                    let kind = if kind.is_ascii_uppercase() {
                        kind
                    } else {
                        b'?'
                    };
                    eprintln!("serial< frame {} of {} bytes", kind as char, frame.len());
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
    /// With `paced`, the request prints `PROGRESS` for each of its steps,
    /// and each one up to the number of steps moves the deadline (see
    /// `PROGRESS`).
    fn wait_frame<R>(
        &mut self,
        mut deadline: Instant,
        early: bool,
        paced: Option<Paced>,
        mut accept: impl FnMut(&Frame) -> Option<R>,
    ) -> Result<Wait<R>, Fail> {
        let start = self.broken;
        let mut credited = 0;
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
                None => {
                    if let Some(p) = &paced {
                        let seen = (self.progress_count - p.base).min(p.steps);
                        if seen > credited
                            && let Some(at) = self.progress
                        {
                            credited = seen;
                            deadline = deadline.max(p.step_deadline(at, seen));
                        }
                    }
                    if Instant::now() >= deadline {
                        return Ok(Wait::Timeout);
                    }
                }
            }
            if early && self.broken != start {
                return Ok(Wait::Broken);
            }
        }
    }

    /// Sends the idempotent request `text` and waits (`early`, see
    /// `wait_frame`) for the reply `accept` takes, allowing for `expect`
    /// reply bytes. A request with `steps` prints `PROGRESS` for each of
    /// that many steps of its work.
    fn exchange<R>(
        &mut self,
        text: &str,
        expect: usize,
        steps: Option<usize>,
        accept: impl FnMut(&Frame) -> Option<R>,
    ) -> Result<Wait<R>, Fail> {
        // Counted from before the request is typed: nothing it prints can
        // come earlier.
        let base = self.progress_count;
        self.send(text)?;
        let sent = Instant::now();
        let deadline = sent + self.reply_timeout(text.len(), expect);
        let paced = steps.map(|steps| Paced {
            sent,
            step: self.reply_timeout(0, expect),
            steps: steps as u64,
            base,
        });
        self.wait_frame(deadline, true, paced, accept)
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
            match self.wait_frame(deadline, true, None, |f| {
                (f.kind == b'P' && f.tag == tag).then(|| doubled(&f.fields.join(":")))
            })? {
                Wait::Got(Some(marker)) => Some(marker),
                _ => None,
            },
        )
    }

    /// Re-establishes a clean prompt: kill line, interrupt, then close
    /// constructs a damaged line may have left open. If that fails, a
    /// program that ignores Ctrl-C may be reading the console: a damaged
    /// line can turn a command into another one (`dd` into the line editor
    /// `ed`, one flipped bit). Like `expect`-style automation (Ctrl-C, then
    /// EOF, then give up), the resync then types EOF on an empty line (kill
    /// line first), at most `EOF_STEPS` times, before the caller declares
    /// the shell lost. Only in a GUI session whose shell ignores EOF
    /// (`Ready::eof`): EOF at the prompt of any other shell logs it out.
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
        if self.ready.as_ref().is_some_and(|r| r.eof) {
            for _ in 0..EOF_STEPS {
                if self.trace {
                    eprintln!("serial: no answer to interrupts, typing EOF");
                }
                if let Some(marker) = self.probe("\x15\x04")? {
                    return Ok(Some(marker));
                }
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

    /// Simple request/response with retries. `line` builds the command line
    /// for a tag (sent with a `\r` appended); `accept` returns Some(Ok) on
    /// success, Some(Err) for a negative/garbled answer (retry at once).
    /// Requests must be idempotent: a damaged reply is retried at once.
    fn request<R>(
        &mut self,
        expect: usize,
        line: impl FnMut(&str) -> String,
        accept: impl FnMut(&str, &Frame) -> Option<Result<R, ()>>,
    ) -> Result<R, Fail> {
        self.request_paced(expect, None, line, accept)
    }

    /// `request`; a command with `steps` prints `PROGRESS` for each of them
    /// (see `exchange`).
    fn request_paced<R>(
        &mut self,
        expect: usize,
        steps: Option<usize>,
        mut line: impl FnMut(&str) -> String,
        mut accept: impl FnMut(&str, &Frame) -> Option<Result<R, ()>>,
    ) -> Result<R, Fail> {
        let mut budget = Budget::default();
        loop {
            let tag = self.tag();
            let text = format!("{}\r", line(&tag));
            match self.exchange(&text, expect, steps, |f| accept(&tag, f))? {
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
        // What the console showed before (the raw reader's tail), then
        // 100 ms of listening.
        let tail = std::mem::take(&mut self.seen);
        self.drain(Duration::from_millis(100))?;
        // Kernel or bootloader output still arriving: typing now could stop
        // autoboot or land in an early boot prompt.
        let booting = self.booting();
        let window = std::mem::replace(&mut self.seen, tail);
        self.remember(&window);
        // Or a boot the console showed earlier and no prompt since: a
        // bootloader waiting silently for a key, say.
        if booting || boot_unfinished(&String::from_utf8_lossy(&self.seen)) {
            return Err(Fail::Soft(E_BOOTING.into()));
        }
        self.seen.clear();
        // A staging directory name never used before (see `make_staging`).
        self.sid = new_sid();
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
            floor: 0,
            eof: false,
        });
        if has("stty") {
            // `ready` is set already because the request needs its caps.
            match self.save_tty(&caps) {
                Ok(saved) => {
                    if let Some(r) = self.ready.as_mut() {
                        r.tty = Tty::Saved(saved);
                    }
                }
                Err(e) => {
                    // Not ready: the next takeover must run the setup. The
                    // tty is untouched so far; only the staging goes.
                    if let Some(r) = self.ready.as_mut() {
                        r.tty = Tty::NoStty;
                    }
                    if !matches!(e, Fail::Console(_) | Fail::Link(_)) {
                        self.restore();
                    }
                    self.ready = None;
                    return Err(e);
                }
            }
        }
        let (stty, sid) = (has("stty"), self.sid.clone());
        let setup = move |tag: &str| setup_script(stty, &sid, tag);
        match self.guarded_simple(b'K', setup) {
            Ok(fields) => {
                // The reply has no checksum: only the exact word counts, and
                // noise cannot make it out of `eof`.
                let eof = fields.first().is_some_and(|f| f == "ignoreeof");
                if let Some(r) = self.ready.as_mut() {
                    r.eof = eof;
                }
            }
            Err(e) => {
                if !matches!(e, Fail::Console(_) | Fail::Link(_)) {
                    self.restore();
                }
                return Err(e);
            }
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
                        r"hash -r 2>/dev/null;printf \\036T%s: {tag};for t in {};do command -v $t>/dev/null 2>&1&&printf %s, $t;done;printf \\037;",
                        GENERAL.join(" "),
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
                        r#"printf \\036U%s: {tag};case $(printf A|base64 2>/dev/null)$(printf QUJD|base64 -d 2>/dev/null) in QQ==ABC) printf base64,;;esac;case $(printf A|od -An -v -tx1 2>/dev/null) in *41*) printf od,;;esac;case $(printf A|hexdump -v -e 1/1\ \"%02x\" 2>/dev/null) in 41) printf hexdump,;;esac;case $(printf ABC|head -c 2 2>/dev/null) in AB) printf head,;;esac;for t in cksum sha256sum md5sum;do set -- $(printf A|$t 2>/dev/null);printf %s=%s, $t $1;done;printf \\037;"#,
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

    /// Creates the staging directory and sets `$_spd` to it. The owner
    /// marker (`o`: shell PID) is written together with the directory, so
    /// another session's cleanup can tell it is alive. The name is new for
    /// every takeover, and a directory that already exists is used only if
    /// this request created it (a retry after a lost reply): not a symlink,
    /// and its owner marker names this shell. Anything else that happens to
    /// have the name is left alone and the next candidate is tried.
    fn make_staging(&mut self) -> Result<String, Fail> {
        let sid = self.sid.clone();
        let mut base = String::new();
        for _ in 0..3 {
            base = self.request(
                120,
                |tag| {
                    format!(
                        r"w=;s={STAGING_PREFIX}{sid};for d in {CANDIDATES};do if [ -d $d ]&&[ -w $d ]&&{{ {{ [ -d $d/$s ]&&[ ! -L $d/$s ]&&p=&&read p q <$d/$s/o&&[ x$p = x$$ ];}}||(umask 077;mkdir $d/$s&&echo $$ >$d/$s/o);}} 2>/dev/null;then w=$d;break;fi;done;printf \\036W%s:%s\\037 {tag} $w;",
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
                    r"_spd={dir};[ -d $_spd ]&&[ ! -L $_spd ]&&[ -w $_spd ]&&printf \\036V%s:%s\\037 {tag} $_spd;",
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
                    r"stty -g >${{_spd:?}}/y 2>/dev/null;{dig}v=;read v<${{_spd}}/y;printf \\036G%s:%s:%s\\037 {tag} $1 $v;",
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

    /// Best effort: remove the staging files, then the staging directory if
    /// nothing else is left in it, restore tty settings, and turn
    /// `ignoreeof` off if the session turned it on. Only regular
    /// files with the names staging uses are removed (the same rule as the
    /// stale cleanup at takeover): anything else found in the directory
    /// stays, and so does the directory.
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
            format!(
                "for e in ${{_spd:?}}/* $_spd/.[!.]* $_spd/..?*; do\n[ -f \"$e\" ] && [ ! -L \"$e\" ] || continue\nn=${{e##*/}}; k=1\n{STAGING_NAME}\n[ -n \"$k\" ] && rm -f \"$e\"\ndone\nrmdir $_spd 2>/dev/null\n{stty}{RESTORE_IGNOREEOF}printf '\\036Z%s\\037' {tag}\nunset _spd\n"
            )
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
    /// so this is reported as a full staging area, never as shorter output,
    /// and the report says that the command ran.
    fn copy_failed(&mut self) -> Result<Fail, Fail> {
        Ok(self
            .staging_failure(true)?
            .unwrap_or_else(|| Fail::Soft(E_OUTPUT_LOST.into())))
    }

    /// `check_staging`; with `known`, the target already reported a failed
    /// staging write in a verified reply, and the probe only measures the
    /// free space (the report is always made). `known` is the output copy of
    /// a command that already ran (`copy_failed`), and the report says so.
    fn staging_failure(&mut self, known: bool) -> Result<Option<Fail>, Fail> {
        let caps = self.caps();
        let size = if caps.wc { "n=$(wc -c<$t);" } else { "" };
        let line = |tag: &str| {
            format!(
                r"t=${{_spd:?}}/t;rm -f $t;r=0;n=-;{{ i=0;while [ $i -lt 64 ];do printf 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef||r=1;i=$((i+1));done;}}>$t 2>/dev/null||r=1;{size}rm -f $t;printf \\036X%s:%s:%s:\\n {tag} $r ${{n:-0}};df -k $_spd 2>/dev/null;printf \\037;",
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
        // Remove what was staged, except the session's own bookkeeping:
        // regular files with exact staging names only (a typed line: nothing
        // more can be staged, see `STAGING_NAME_TYPED`).
        // Reported as cleared only if the target said every `rm` succeeded.
        let cleared = self.request(40, full_staging_cleanup, |tag, f| {
            if f.kind != b'C' || f.tag != tag {
                return None;
            }
            match f.fields.as_slice() {
                [e] if e == "0" => Some(Ok(true)),
                [e] if e == "1" => Some(Ok(false)),
                _ => Some(Err(())),
            }
        });
        let cleanup = match cleared {
            Ok(true) => "已清除本次暫存檔",
            Ok(false) | Err(Fail::Soft(_)) => "未能確認已清除本次暫存檔",
            Err(fail) => return Err(fail),
        };
        let free = match df_available(&df) {
            Some(kib) => format!("可用 {kib} KiB"),
            None => "可用空間未知".to_string(),
        };
        let lead = if known { E_COPY_FULL } else { E_STAGING_FULL };
        Ok(Some(Fail::Soft(format!(
            "{lead}：{dir}（{free}）；{cleanup}，連線仍可使用"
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
            let result = self.exchange(&text, expect, None, |f| {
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
            // The join appends every part and reports each (`PROGRESS`): its
            // time grows with the parts and with the target's storage, and
            // a retry starts it over, so no fixed allowance would do. No
            // more than `parts` reports extend the wait (a damaged loop
            // may never end).
            let (written, ok) = self.request_paced(
                64,
                Some(parts),
                |tag| {
                    format!(
                        r"x=${{_spd:?}}/{name};w=0;: >$x||w=1;i=0;while [ $i -lt {parts} ];do {append}||{{ w=1;break;}};printf \\{PROGRESS:03o};i=$((i+1));done;{report}printf \\036F%s:%s:%s\\037 {tag} $w $1;",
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
    /// The reply ends with the exit status of the read on the target (the
    /// sum of `dd`'s and the encoder's): a read that failed part way is a
    /// failed fetch, never a short block (which would mean end of file).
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
                r"o={offset};n={count};x=${{_spd:?}};rm -f $x/p;dd if=$x/{name} bs={BLOCK} skip=$o count=$n 2>/dev/null >$x/p;r=$?;{report}printf \\036D%s:%s:%s: {tag} $o $1;{};printf :%s\\037 $((r+$?));{}",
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
                r"x=${{_spd:?}};printf \\036D%s:%s:-: {tag} {offset};{range};printf :%s\\037 $?;{}",
                "\r"
            )
        };
        let expect = count * BLOCK * 4 + 100;
        let off = offset.to_string();
        let got = self.exchange(&line, expect, None, |f| {
            if f.kind != b'D' || f.tag != tag {
                return None;
            }
            if f.fields.len() != 4 || f.fields[0] != off {
                return Some(None);
            }
            let Some(data) = caps.decode(&f.fields[2]) else {
                return Some(None);
            };
            // Without `dd`, `od -j`/`hexdump -s` may fail when asked to skip
            // to the very end of the file: nothing read there is the end.
            let skipped_to_end = !caps.dd && offset > 0 && data.is_empty();
            if f.fields[3] != "0" && !skipped_to_end {
                return Some(None);
            }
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

    /// Runs a guarded script that answers with a frame of `kind`; returns
    /// that frame's fields (not checksummed).
    fn guarded_simple(
        &mut self,
        kind: u8,
        inner: impl Fn(&str) -> String,
    ) -> Result<Vec<String>, Fail> {
        self.guarded_simple_tries(kind, inner, TRIES)
    }

    fn guarded_simple_tries(
        &mut self,
        kind: u8,
        inner: impl Fn(&str) -> String,
        tries: usize,
    ) -> Result<Vec<String>, Fail> {
        for _ in 0..tries {
            let (tag, sent) = self.send_guarded(&inner)?;
            let deadline = Instant::now() + self.reply_timeout(sent, 32);
            // Not `early`: a guarded command is not idempotent.
            match self.wait_frame(deadline, false, None, |f| {
                if f.tag != tag {
                    None
                } else if f.kind == kind {
                    Some(Ok(f.fields.clone()))
                } else if f.kind == b'N' {
                    Some(Err(f.fields.first().is_some_and(|w| w == "1")))
                } else {
                    None
                }
            })? {
                Wait::Got(Ok(fields)) => return Ok(fields),
                Wait::Got(Err(write_failed)) => {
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
        let floor = self.floor();
        self.confirmed(
            140,
            |tag| status_line(&caps, tag, xid),
            |_, f| parse_status(&sid, &caps, xid, floor, f),
        )
    }

    /// See `Ready::floor`.
    fn floor(&self) -> u64 {
        self.ready.as_ref().map_or(0, |r| r.floor)
    }

    /// The run evidence is gone (see `RunState::Lost`): the outcome is
    /// unknown and the command is not sent again. The staging session is
    /// retired: its files are removed and the tty restored (best effort),
    /// GUI mode is left, and a new takeover starts a fresh one.
    fn evidence_lost(&mut self) -> Fail {
        self.restore();
        Fail::Console(E_EVIDENCE_LOST.into())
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
            RunState::OutputGone => Err(Fail::Soft(E_OUTPUT_LOST.into())),
            RunState::Lost => Err(self.evidence_lost()),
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
        // An embedded script is stored with `cat`; without it, it is
        // uploaded like a long one (`dd` assembles the pieces).
        let embed_script = caps.cat
            && script.len() <= 1500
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
            // The target answered `Z` (run id not recorded) for this attempt.
            let mut refused = false;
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
                        // The run id could not be recorded: nothing ran. Or
                        // line noise turned the start acknowledgement into
                        // this (no checksum covers the kind byte): the run
                        // status, printed next by the request (asked for if
                        // it does not come), decides.
                        b'Z' => {
                            refused = true;
                            next_query =
                                next_query.min(Instant::now() + self.reply_timeout(0, 140));
                            continue;
                        }
                        b'B' => {
                            started = true;
                            next_query = Instant::now() + backoff;
                            continue;
                        }
                        _ => {}
                    }
                }
                match parse_status(&self.sid, &caps, xid, self.floor(), &f) {
                    Some(Ok(state)) => {
                        // Without a checksum tool, act only on a status seen twice.
                        if caps.tool.is_none() && seen.as_ref() != Some(&state) {
                            seen = Some(state);
                            self.send_query(&caps, xid, true)?;
                            continue;
                        }
                        match settled(state, started) {
                            RunState::None if refused => {
                                return Err(self.staging_or(E_ID_WRITE)?);
                            }
                            RunState::None => {
                                self.retries += 1;
                                continue 'run;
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
            let state = self.ask(xid)?;
            match settled(state, started) {
                RunState::None if refused => return Err(self.staging_or(E_ID_WRITE)?),
                RunState::None if attempts < RUN_ATTEMPTS => {
                    self.retries += 1;
                    continue 'run;
                }
                state => break 'run self.outcome(state, E_TIMEOUT)?,
            }
        };
        // The run id was recorded in `h` before the run started.
        if let Some(r) = self.ready.as_mut() {
            r.floor = r.floor.max(xid);
        }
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
            // An unknown length (no `wc`) means a stream that is not empty.
            let exact = |stream: &Stream, data: &[u8]| {
                stream.len.map_or(!data.is_empty(), |l| l == data.len())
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
                    RunState::OutputGone => return Err(Fail::Soft(E_OUTPUT_LOST.into())),
                    _ => return Err(ran(self.exhausted())),
                }
            }
        }
        Err(ran(self.exhausted()))
    }
}

/// A status for a run whose start was acknowledged (`started`, a `B`
/// frame) cannot be "never started": that is lost evidence too.
fn settled(state: RunState, started: bool) -> RunState {
    match state {
        RunState::None if started => RunState::Lost,
        state => state,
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
    fn console_tail_shows_an_unfinished_boot() {
        // A countdown, then silence.
        assert!(boot_unfinished(
            "root@x:~# reboot\r\nU-Boot 2024.01\r\nHit any key to stop autoboot:  3 "
        ));
        // U-Boot's own `## ` lines and prompt are not a shell prompt.
        assert!(boot_unfinished(
            "U-Boot 2024.01\r\n## Booting kernel from Legacy Image\r\n=> "
        ));
        // A login prompt or a shell prompt after it: finished.
        assert!(!boot_unfinished(
            "[    0.000000] Booting Linux\r\nPlease press Enter to activate this console.\r\n[   12.100000] br-lan: up\r\n[   12.200000] br-lan: up\r\n"
        ));
        assert!(!boot_unfinished(
            "U-Boot 2024.01\r\n[    0.000000] Linux version 6\r\nmy-host login: "
        ));
        assert!(!boot_unfinished(
            "Linux version 6\r\n\x1b[01;32mroot@OpenWrt\x1b[00m:~# ls\r\n"
        ));
        assert!(!boot_unfinished("Linux version 6\r\n/ # "));
        // Early kernel lines alone (the banner scrolled away): unfinished
        // until a prompt follows.
        assert!(boot_unfinished("[    3.100000] a\r\n[    3.200000] b\r\n"));
        assert!(!boot_unfinished(
            "[    3.100000] a\r\n[    3.200000] b\r\nsh-5.2$ "
        ));
        // Nothing boot-like at all.
        assert!(!boot_unfinished("test$ echo hi\r\nhi\r\n"));
        assert!(!boot_unfinished(""));
    }

    /// Typed lines stay short, hold no quotes and no `!` that could start a
    /// history expansion.
    #[test]
    fn typed_lines_are_short_and_inert() {
        for tool in [None, Some(DigestTool::Cksum), Some(DigestTool::Md5)] {
            for wc in [false, true] {
                let caps = Caps {
                    up: Up::Printf,
                    down: Down::Od,
                    tool,
                    dd: true,
                    cat: true,
                    head: true,
                    wc,
                };
                let line = status_line(&caps, "abcdefgh123", 123456);
                assert!(line.len() < 500, "{}", line.len());
                assert!(!line.contains(['\'', '"']), "{line}");
                assert!(!line.contains("[!"), "{line}");
            }
        }
        let line = full_staging_cleanup("abcdefgh123");
        assert!(line.len() < 500, "{}", line.len());
        assert!(!line.contains(['\'', '"']), "{line}");
        assert!(!line.contains("[!"), "{line}");
    }

    /// The staging-name grammar, written independently of the shell rules:
    /// every name the staging directory uses (bookkeeping `o y h h.n q g t
    /// p`, `g.<n>`, `<id>.<s|i|o|e|r|b|t|p|q>`, `<id>.<s|i>.<n>`, all
    /// numbers ASCII digits, at least one).
    fn generated_staging_name(n: &str) -> bool {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        match n {
            "o" | "y" | "h" | "h.n" | "q" | "g" | "t" | "p" => true,
            _ => match n.strip_prefix("g.") {
                Some(id) => digits(id),
                None => match n.split_once('.') {
                    Some((id, rest)) => {
                        digits(id)
                            && match rest.as_bytes() {
                                [c] => b"sioerbtpq".contains(c),
                                [b's' | b'i', b'.', ..] => digits(&rest[2..]),
                                _ => false,
                            }
                    }
                    None => false,
                },
            },
        }
    }

    /// Names the full-staging cleanup may remove: generated names other than
    /// the session's bookkeeping that must stay.
    fn disposable_staging_name(n: &str) -> bool {
        generated_staging_name(n) && !matches!(n, "o" | "y" | "h" | "q")
    }

    /// Every generated-name form for each id in `ids` (pieces numbered by
    /// `pieces`).
    fn generated_forms(ids: &[String], pieces: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = ["o", "y", "h", "h.n", "q", "g", "t", "p"]
            .map(String::from)
            .to_vec();
        for id in ids {
            out.push(format!("g.{id}"));
            for c in "sioerbtpq".chars() {
                out.push(format!("{id}.{c}"));
            }
            for c in ["s", "i"] {
                for p in pieces {
                    out.push(format!("{id}.{c}.{p}"));
                }
            }
        }
        out
    }

    /// Generated names and systematic mutations of them: every deletion,
    /// insertion and replacement of one character (dots, spaces, glob and
    /// shell characters, dashes, digits, letters, control characters), extra
    /// suffixes and prefixes, plus names reviewers found.
    fn staging_name_candidates(
        ids: &[String],
        pieces: &[&str],
        chars: &[char],
    ) -> std::collections::BTreeSet<String> {
        let valid = generated_forms(ids, pieces);
        let mut names = std::collections::BTreeSet::new();
        for v in &valid {
            names.insert(v.clone());
            for suffix in [
                ".", ".x", ".3", ".s", ".s.1", "x", " ", "*", "-", "..", ".extra.3",
            ] {
                names.insert(format!("{v}{suffix}"));
            }
            for prefix in ["-", " ", ".", "x", "0", "*", "-rf "] {
                names.insert(format!("{prefix}{v}"));
            }
            let cs: Vec<char> = v.chars().collect();
            for i in 0..=cs.len() {
                if i < cs.len() {
                    let mut d = cs.clone();
                    d.remove(i);
                    names.insert(d.into_iter().collect());
                }
                for &c in chars {
                    let mut d = cs.clone();
                    d.insert(i, c);
                    names.insert(d.into_iter().collect());
                    if i < cs.len() {
                        let mut d = cs.clone();
                        d[i] = c;
                        names.insert(d.into_iter().collect());
                    }
                }
            }
        }
        for n in [
            "12.s.extra.3",
            "1.s. = x -o x",
            "1.s.2 3",
            "1..s.2",
            "1.s..2",
            "1.s.2.",
            "g.1 -o x",
            "x -o 1.s",
            "1 2.s",
            "1.s.* *",
            "1.s.$(id)",
            "1.s.`id`",
            "1.s.;id",
            "1.s.2\n3",
            "-1.s",
            "1-2.s",
            "12.notes",
            "12.notes.s",
            "1x.o",
            "g.1x",
            "g.1.2",
            "3.i.2.4",
            "h.n.1",
            "t.s",
            "notes.txt",
            "9.o ",
            "g x",
            "s",
            "12",
            "12.",
            ".s",
            "*",
            "?.s",
            "[1].s",
            "1.[s]",
            "1.s.[0-9]",
            "=",
            "-o",
            "x",
            "1.s.\\",
            "1.s.'",
            "1.s.\"",
        ] {
            names.insert(n.to_string());
        }
        names
    }

    /// The POSIX shells installed here among `/bin/sh`, `dash`, `bash
    /// --posix` and `busybox sh`, as a label and an argv.
    #[cfg(unix)]
    fn posix_shells() -> Vec<(&'static str, Vec<std::ffi::OsString>)> {
        let find = |name: &str| {
            std::env::var_os("PATH").and_then(|path| {
                std::env::split_paths(&path)
                    .map(|d| d.join(name))
                    .find(|p| p.is_file())
            })
        };
        let mut shells = vec![("/bin/sh", vec!["/bin/sh".into()])];
        if let Some(p) = find("dash") {
            shells.push(("dash", vec![p.into()]));
        }
        if let Some(p) = find("bash") {
            shells.push(("bash --posix", vec![p.into(), "--posix".into()]));
        }
        if let Some(p) = find("busybox") {
            shells.push(("busybox sh", vec![p.into(), "sh".into()]));
        }
        shells
    }

    /// Runs `script` (fed on stdin, it can be large) in `shell`.
    #[cfg(unix)]
    fn run_shell(
        shell: &[std::ffi::OsString],
        script: &str,
        cwd: &std::path::Path,
    ) -> std::process::Output {
        use std::io::Write;
        let mut child = std::process::Command::new(&shell[0])
            .args(&shell[1..])
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let script = script.to_string();
        let writer = std::thread::spawn(move || stdin.write_all(script.as_bytes()));
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap().unwrap();
        out
    }

    fn sh_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', r"'\''"))
    }

    /// Both staging-name rules agree with the name grammar on generated
    /// names and their mutations, in every POSIX shell installed here, and
    /// print nothing on stderr. The guarded rule only ever clears `k` (the
    /// stale-directory sweep accumulates it over a directory's files).
    #[cfg(unix)]
    #[test]
    fn staging_name_rules_match_the_grammar_in_every_shell() {
        let mut ids: Vec<String> = [
            "0",
            "1",
            "9",
            "10",
            "07",
            "4294967295",
            "18446744073709551615",
            "18446744073709551616",
        ]
        .map(String::from)
        .to_vec();
        let chars = [
            '.', ' ', '*', '?', '[', ']', '-', 'x', '0', 's', 'S', '\n', '\t', '\\', '$', ';', '=',
            '!',
        ];
        let mut names = staging_name_candidates(&ids, &["0", "1", "10", "99999"], &chars);
        // Very long numbers: generated forms and a few mutations.
        ids = vec!["9".repeat(1000)];
        for v in generated_forms(&ids, &["7", &"3".repeat(1000)]) {
            names.insert(format!("{v}x"));
            names.insert(format!("{v} "));
            names.insert(format!("{v}.3"));
            names.insert(v);
        }
        let names: Vec<String> = names.into_iter().collect();
        let mut script = format!(
            "c() {{ n=$1; k=1\n{STAGING_NAME}\nr1=$k; k=\n{STAGING_NAME}\nr2=$k; k=7; _s=x\n{STAGING_NAME_TYPED}\necho \"$2 ${{r1:-0}}${{r2:-0}}${{k}}${{_s:-0}}\"\n}}\n"
        );
        for (i, n) in names.iter().enumerate() {
            script += &format!("c {} {i}\n", sh_quote(n));
        }
        let dir = tempfile::tempdir().unwrap();
        let shells = posix_shells();
        println!(
            "staging-name rules checked under: {:?} ({} names)",
            shells.iter().map(|s| s.0).collect::<Vec<_>>(),
            names.len()
        );
        for (label, shell) in &shells {
            let out = run_shell(shell, &script, dir.path());
            assert!(out.status.success(), "{label}: {:?}", out.status);
            let text = String::from_utf8_lossy(&out.stdout);
            assert_eq!(text.lines().count(), names.len(), "{label}");
            let mut wrong = Vec::new();
            for (i, (line, name)) in text.lines().zip(&names).enumerate() {
                // Guarded rule from k=1, guarded rule from k= (must stay
                // empty), `k` after the typed rule (untouched), typed rule.
                let g = u8::from(generated_staging_name(name));
                let d = u8::from(disposable_staging_name(name));
                let expect = format!("{i} {g}07{d}");
                if line != expect {
                    wrong.push(format!("{name:?}: got {line:?}, grammar says {expect:?}"));
                }
            }
            assert!(wrong.is_empty(), "{label}: {}", wrong.join("\n"));
            assert_eq!(
                String::from_utf8_lossy(&out.stderr),
                "",
                "{label}: stderr is not empty"
            );
        }
    }

    /// The full-staging cleanup line, run for real on a directory holding a
    /// file of every candidate name: removes exactly the disposable names,
    /// nothing outside the directory (a word-split name could name files in
    /// the working directory), prints nothing on stderr and reports success.
    #[cfg(unix)]
    #[test]
    fn full_staging_cleanup_removes_exactly_disposable_names_in_every_shell() {
        let ids: Vec<String> = ["0", "12"].map(String::from).to_vec();
        // Lower case only: the host file system may ignore case.
        let chars = [
            '.', ' ', '*', '?', '[', '-', 'x', '0', 's', '\n', '\t', '\\', '$', ';', '=',
        ];
        let names: Vec<String> = staging_name_candidates(&ids, &["0", "3"], &chars)
            .into_iter()
            .filter(|n| {
                !n.is_empty()
                    && !n.contains('/')
                    && n != "."
                    && n != ".."
                    && n.len() < 250
                    && *n == n.to_lowercase()
            })
            .collect();
        let decoys = ["x", "=", "-o", "1.s.", "3", "-rf", "1.s.2", "id"];
        let shells = posix_shells();
        println!(
            "full-staging cleanup checked under: {:?} ({} files)",
            shells.iter().map(|s| s.0).collect::<Vec<_>>(),
            names.len()
        );
        for (label, shell) in &shells {
            let root = tempfile::tempdir().unwrap();
            let spd = root.path().join("spd");
            let cwd = root.path().join("cwd");
            std::fs::create_dir(&spd).unwrap();
            std::fs::create_dir(&cwd).unwrap();
            for n in &names {
                std::fs::write(spd.join(n), "x").unwrap();
            }
            for n in decoys {
                std::fs::write(cwd.join(n), "x").unwrap();
            }
            assert_eq!(std::fs::read_dir(&spd).unwrap().count(), names.len());
            let tag = "abcdefgh123";
            let script = format!("_spd={}\n{}\n", spd.display(), full_staging_cleanup(tag));
            let out = run_shell(shell, &script, &cwd);
            assert!(out.status.success(), "{label}: {:?}", out.status);
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                format!("\x1eC{tag}:0\x1f"),
                "{label}"
            );
            let mut wrong = Vec::new();
            for n in &names {
                let kept = spd.join(n).exists();
                if kept == disposable_staging_name(n) {
                    wrong.push(format!("{n:?} kept: {kept}"));
                }
            }
            assert!(wrong.is_empty(), "{label}: {}", wrong.join("\n"));
            assert_eq!(
                String::from_utf8_lossy(&out.stderr),
                "",
                "{label}: stderr is not empty"
            );
            for n in decoys {
                assert!(cwd.join(n).exists(), "{label}: decoy {n:?} removed");
            }
        }
    }

    /// The setup turns `ignoreeof` on and says so (`e`), and the release
    /// turns it off again, in every POSIX shell here.
    #[cfg(unix)]
    #[test]
    fn ignoreeof_is_on_for_the_session_and_put_back_in_every_shell() {
        let dir = tempfile::tempdir().unwrap();
        let state = "case $(set +o) in *-o\\ ignoreeof*) echo on;; *) echo off;; esac\n";
        for (label, shell) in posix_shells() {
            // A shell that had the option on keeps it after the release.
            for (before, after) in [("", "off"), ("set -o ignoreeof\n", "on")] {
                let script = format!(
                    "{before}{SETUP_IGNOREEOF}echo ${{e:-ignoreeof}}\n{state}{RESTORE_IGNOREEOF}{state}"
                );
                let out = run_shell(&shell, &script, dir.path());
                assert_eq!(
                    String::from_utf8_lossy(&out.stdout),
                    format!("ignoreeof\non\n{after}\n"),
                    "{label} {before:?}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }

    /// A staged file the cleanup could not remove is reported (`1`), so the
    /// caller does not claim the staged files were cleared.
    #[cfg(unix)]
    #[test]
    fn full_staging_cleanup_reports_a_file_it_could_not_remove() {
        use std::os::unix::fs::PermissionsExt;
        for (label, shell) in &posix_shells() {
            let root = tempfile::tempdir().unwrap();
            let spd = root.path().join("spd");
            std::fs::create_dir(&spd).unwrap();
            std::fs::write(spd.join("12.o"), "x").unwrap();
            std::fs::write(spd.join("o"), "x").unwrap();
            std::fs::set_permissions(&spd, std::fs::Permissions::from_mode(0o555)).unwrap();
            let tag = "abcdefgh123";
            let script = format!("_spd={}\n{}\n", spd.display(), full_staging_cleanup(tag));
            let out = run_shell(shell, &script, root.path());
            std::fs::set_permissions(&spd, std::fs::Permissions::from_mode(0o755)).unwrap();
            // As root the `rm` succeeds; either way the answer is the truth.
            let left = spd.join("12.o").exists();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                format!("\x1eC{tag}:{}\x1f", if left { 1 } else { 0 }),
                "{label}"
            );
            assert!(spd.join("o").exists(), "{label}");
        }
    }

    #[test]
    fn none_needs_an_intact_high_water_mark() {
        let caps = Caps {
            up: Up::Base64,
            down: Down::Base64,
            tool: None,
            dd: true,
            cat: true,
            head: true,
            wc: true,
        };
        let frame = |content: &str| Frame {
            kind: b'S',
            tag: "abcdefgh9".into(),
            fields: ["7", "-"]
                .into_iter()
                .map(String::from)
                .chain(content.split(':').map(String::from))
                .collect(),
        };
        let state = |content: &str, floor| {
            parse_status("abcdefgh", &caps, 7, floor, &frame(content))
                .unwrap()
                .unwrap()
        };
        assert_eq!(state("none:5", 3), RunState::None);
        assert_eq!(state("none:0", 0), RunState::None);
        // Missing, gone back below what it reached, or already at the run.
        assert_eq!(state("none:-", 0), RunState::Lost);
        assert_eq!(state("none:2", 3), RunState::Lost);
        assert_eq!(state("none:7", 3), RunState::Lost);
        assert_eq!(settled(RunState::None, true), RunState::Lost);
        assert_eq!(state("started", 3), RunState::Started);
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
}

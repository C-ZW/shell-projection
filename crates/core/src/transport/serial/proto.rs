//! Verified, staged command protocol over a login shell on a serial console.
//!
//! Design summary (see docs/drivers.md for the user-facing description):
//! - Every line sent to the target is at most ~400 bytes, and everything the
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
//!   bounded file and the exit status written to a status file. The host pulls
//!   output in verified blocks.
use super::link::SerialLink;
use crate::transport::CommandOutput;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest as _, Sha256};
use std::time::{Duration, Instant};

const RS: u8 = 0x1e;
const US: u8 = 0x1f;
/// Maximum characters of one here-document body line.
const LINE: usize = 300;
/// Maximum bytes sent before the target answers.
const FRAME: usize = 900;
const MAX_FRAME_IN: usize = 512 * 1024;
const TRIES: usize = 8;
/// Download block unit (dd bs). Small, so block counts can adapt finely.
const BLOCK: usize = 64;
const RUN_ATTEMPTS: usize = 4;
const STAGING_PREFIX: &str = ".shell-projection-serial-";
const CANDIDATES: &str = "${TMPDIR:-/tmp} /tmp /var/tmp /run /dev/shm $HOME /";

pub(super) const E_SYNC: &str = "Serial 無法與 Target shell 同步，請確認已登入 shell";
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

pub(super) enum Fail {
    /// The byte link failed: disconnect.
    Link(String),
    /// Protocol state cannot be trusted any more: disconnect.
    Fatal(String),
    /// Reported to the caller; the session stays usable.
    Soft(String),
}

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
            Self::Md5 => md5(data).iter().map(|b| format!("{b:02x}")).collect(),
        }
    }
}

/// POSIX `cksum` CRC (polynomial 0x04C11DB7, length appended, complemented).
pub fn posix_cksum(data: &[u8]) -> u32 {
    fn step(crc: u32, byte: u8) -> u32 {
        let mut c = crc ^ ((byte as u32) << 24);
        for _ in 0..8 {
            c = if c & 0x8000_0000 != 0 {
                (c << 1) ^ 0x04C1_1DB7
            } else {
                c << 1
            };
        }
        c
    }
    let mut crc = data.iter().fold(0u32, |c, b| step(c, *b));
    let mut n = data.len() as u64;
    while n > 0 {
        crc = step(crc, (n & 0xff) as u8);
        n >>= 8;
    }
    !crc
}

/// RFC 1321 MD5 (only to match a target's `md5sum`; not used for security).
pub fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32)
        .collect();
    let mut state: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());
    for block in msg.chunks(64) {
        let m: Vec<u32> = block
            .chunks(4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect();
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0u8; 16];
    for (i, s) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&s.to_le_bytes());
    }
    out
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
    /// Shell prefix that stores the following here-document in `f`.
    fn writer(&self, f: &str) -> String {
        match self.up {
            Up::Base64 => format!(r"base64 -d>{f}<<\:"),
            Up::Printf => format!(r"while read -r l;do printf $l;done>{f}<<\:"),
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
                    let token = if plain {
                        escaped = false;
                        (b as char).to_string()
                    } else {
                        escaped = true;
                        format!("\\{b:03o}")
                    };
                    if line.len() + token.len() > LINE {
                        body.push_str(&line);
                        body.push('\r');
                        line.clear();
                    }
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
    stty: Option<String>,
    prev: Option<u64>,
}

#[derive(Debug)]
struct Frame {
    kind: u8,
    tag: String,
    fields: Vec<String>,
}

/// Extracts the next complete frame from `rx`, discarding unrelated bytes.
fn take_frame(rx: &mut Vec<u8>) -> Option<Vec<u8>> {
    loop {
        let Some(start) = rx.iter().position(|b| *b == RS) else {
            rx.clear();
            return None;
        };
        rx.drain(..start);
        match rx[1..].iter().position(|b| *b == US || *b == RS) {
            Some(i) if rx[i + 1] == RS => {
                // A new start marker before the end: the earlier frame is broken.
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

#[derive(Clone, PartialEq, Debug)]
struct Status {
    code: i32,
    len: Option<usize>,
    digest: Option<String>,
}
#[derive(Clone, PartialEq, Debug)]
enum RunState {
    Done(Status),
    Started,
    None,
}

/// Status query. The reply content is `done:code:len:digest`, `started` or
/// `none`; it is checksummed when a tool exists (else the host confirms it by
/// asking twice).
fn status_line(caps: &Caps, tag: &str, xid: u64) -> String {
    let len = if caps.wc { "$(wc -c<$x.o)" } else { "-" };
    let (dig_o, dig_q, dig_v) = match caps.tool {
        Some(t) => {
            let t = t.name();
            (
                format!("set -- $({t}<$x.o);"),
                format!("set -- $({t}<${{_spd}}/q);"),
                "$1",
            )
        }
        None => (String::new(), "set -- -;".to_string(), "-"),
    };
    format!(
        r"x=${{_spd:?}}/{xid};if [ -f $x.r ];then c=;read c<$x.r;{dig_o}printf done:%s:%s:%s $c {len} {dig_v};elif [ -f $x.b ];then printf started;else printf none;fi>${{_spd}}/q;{dig_q}v=;read v<${{_spd}}/q;printf \\036S%s:%s:%s:%s\\037 {tag} {xid} $1 $v;"
    )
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
            if parts.len() != 4 || parts[0] != "done" {
                return Some(Err(()));
            }
            let len = match parts[2] {
                "-" if !caps.wc => None,
                n => match n.parse::<usize>() {
                    Ok(n) => Some(n),
                    Err(_) => return Some(Err(())),
                },
            };
            let digest = match (caps.tool, parts[3]) {
                (None, "-") => None,
                (Some(_), d) if !d.is_empty() && d != "-" => Some(d.to_string()),
                _ => return Some(Err(())),
            };
            match parts[1].parse::<i32>() {
                Ok(code) if (0..=255).contains(&code) => {
                    Ok(RunState::Done(Status { code, len, digest }))
                }
                // The status file exists but is empty or unreadable.
                _ if parts[1].is_empty() => Ok(RunState::Started),
                _ => Err(()),
            }
        }
    })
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
    let bound = if caps.head {
        format!("head -c {}", max_bytes + 1)
    } else if caps.dd {
        format!(
            "dd bs=1024 count={} 2>/dev/null",
            (max_bytes + 1).div_ceil(1024) + 1
        )
    } else {
        "cat".into()
    };
    s += &format!(
        "if [ \"${{h:-0}}\" -lt {xid} ]; then\nif {check}; then\necho {xid} >${{_spd}}/h\n: >$x.b\nprintf '\\036B%s\\037' {tag}\n{{ sh $x.s <{stdin} 2>&1; echo $? >$x.t; }} | {bound} >$x.o\nmv $x.t $x.r\nelse\nprintf '\\036E%s\\037' {tag}\nfi\nfi\n"
    );
    s += &status_line(caps, tag, xid);
    s.push('\n');
    s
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
    /// `SHELL_PROJECTION_SERIAL_TRACE=1` prints protocol traffic to stderr.
    trace: bool,
}

impl Proto {
    pub(super) fn new(link: Box<dyn SerialLink>, baud: u32, latency: Duration) -> Self {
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
            trace: std::env::var_os("SHELL_PROJECTION_SERIAL_TRACE").is_some(),
        }
    }

    pub(super) fn is_ready(&self) -> bool {
        self.ready.is_some()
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
        Ok(buf[..n].to_vec())
    }

    pub(super) fn write_raw(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.link.write_all(data)
    }

    fn send(&mut self, text: &str) -> Result<(), Fail> {
        if self.trace {
            eprintln!("serial> {:?}", text.chars().take(240).collect::<String>());
        }
        // Write in small pieces and collect whatever the target echoed in
        // between. Otherwise, with echo still on, the target can block on a
        // full output queue, stop reading input, and stall this write.
        let mut buf = [0u8; 4096];
        for piece in text.as_bytes().chunks(128) {
            loop {
                let n = self
                    .link
                    .read(&mut buf, Duration::ZERO)
                    .map_err(|e| Fail::Link(e.to_string()))?;
                if n == 0 {
                    break;
                }
                self.rx.extend_from_slice(&buf[..n]);
            }
            self.link
                .write_all(piece)
                .map_err(|e| Fail::Link(e.to_string()))?;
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
            if let Some(frame) = take_frame(&mut self.rx) {
                if self.trace {
                    eprintln!(
                        "serial< {:?}",
                        String::from_utf8_lossy(&frame[..frame.len().min(160)])
                    );
                }
                return Ok(Some(frame));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let n = self
                .link
                .read(&mut buf, (deadline - now).min(Duration::from_millis(100)))
                .map_err(|e| Fail::Link(e.to_string()))?;
            self.rx.extend_from_slice(&buf[..n]);
        }
    }

    /// Waits for a frame accepted by `accept` (Some(result)) until `deadline`.
    fn wait<R>(
        &mut self,
        deadline: Instant,
        mut accept: impl FnMut(&Frame) -> Option<R>,
    ) -> Result<Option<R>, Fail> {
        while let Some(raw) = self.next_raw(deadline)? {
            if let Some(frame) = parse_frame(&raw)
                && let Some(result) = accept(&frame)
            {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    fn drain(&mut self, quiet: Duration) -> Result<(), Fail> {
        let mut buf = [0u8; 4096];
        let end = Instant::now() + quiet * 4;
        while Instant::now() < end {
            if self
                .link
                .read(&mut buf, quiet)
                .map_err(|e| Fail::Link(e.to_string()))?
                == 0
            {
                break;
            }
        }
        self.rx.clear();
        Ok(())
    }

    // ---- synchronisation ---------------------------------------------

    fn probe(&mut self, prelude: &str) -> Result<bool, Fail> {
        if !prelude.is_empty() {
            self.send(prelude)?;
            std::thread::sleep(Duration::from_millis(60));
        }
        let tag = self.tag();
        let line = format!(r"printf \\036P%s\\037 {tag};{}", "\r");
        self.send(&line)?;
        let deadline = Instant::now() + self.reply_timeout(line.len() + prelude.len(), 32);
        Ok(self
            .wait(deadline, |f| (f.kind == b'P' && f.tag == tag).then_some(()))?
            .is_some())
    }

    /// Re-establishes a clean prompt: kill line, interrupt, then close
    /// constructs a damaged line may have left open.
    fn resync(&mut self) -> Result<bool, Fail> {
        self.retries += 1;
        for prelude in [
            "\x15",
            "\x03",
            "\x03\r:\r",
            "\x03\r)\r",
            "\x03\rfi\r",
            "\x03\r",
        ] {
            if self.probe(prelude)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn resync_or_fail(&mut self) -> Result<(), Fail> {
        if self.resync()? {
            Ok(())
        } else {
            Err(Fail::Fatal(E_EXHAUSTED.into()))
        }
    }

    /// Simple request/response with retries. `accept` returns Some(Ok) on
    /// success, Some(Err) for a negative/garbled answer (retry at once).
    fn request<R>(
        &mut self,
        expect: usize,
        mut line: impl FnMut(&str) -> String,
        mut accept: impl FnMut(&str, &Frame) -> Option<Result<R, ()>>,
    ) -> Result<R, Fail> {
        for _ in 0..TRIES {
            let tag = self.tag();
            let text = line(&tag);
            self.send(&text)?;
            let deadline = Instant::now() + self.reply_timeout(text.len(), expect);
            match self.wait(deadline, |f| accept(&tag, f))? {
                Some(Ok(result)) => return Ok(result),
                Some(Err(())) => self.retries += 1,
                None => self.resync_or_fail()?,
            }
        }
        Err(Fail::Fatal(E_EXHAUSTED.into()))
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
        Err(Fail::Fatal(E_EXHAUSTED.into()))
    }

    // ---- takeover ----------------------------------------------------

    pub(super) fn takeover(&mut self) -> Result<(), Fail> {
        self.ready = None;
        self.drain(Duration::from_millis(100))?;
        if !self.resync()? {
            return Err(Fail::Soft(E_SYNC.into()));
        }
        // Tool discovery, validated against a fixed vocabulary. A garbled
        // request reads as "absent", so the scan is repeated and merged.
        const GENERAL: [&str; 10] = [
            "wc", "dd", "head", "cat", "rm", "mkdir", "mv", "stty", "sh", "printf",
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
            // Codecs and checksum tools are tested by use, not by name: a
            // cached path or a broken applet must not be selected.
            let a = (
                DigestTool::Cksum.digest(b"A"),
                DigestTool::Sha256.digest(b"A"),
                DigestTool::Md5.digest(b"A"),
            );
            let working = self.request(
                300,
                |tag| {
                    format!(
                        r#"printf \\036U%s: {tag};case $(printf A|base64 2>/dev/null)$(printf QUJD|base64 -d 2>/dev/null) in QQ==ABC) printf base64,;;esac;case $(printf A|od -An -v -tx1 2>/dev/null) in *41*) printf od,;;esac;case $(printf A|hexdump -v -e 1/1\ \"%02x\" 2>/dev/null) in 41) printf hexdump,;;esac;for t in cksum sha256sum md5sum;do set -- $(printf A|$t 2>/dev/null);printf %s=%s, $t $1;done;printf \\037;{}"#,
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
                            None if ["base64", "od", "hexdump"].contains(&item) => {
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
        let has = |t: &str| tools.iter().any(|x| x == t);
        if !has("printf")
            || !(has("cat") || has("dd"))
            || !["rm", "mkdir", "mv", "sh"].iter().all(|t| has(t))
        {
            return Err(Fail::Soft(E_NO_TOOLS.into()));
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
            return Err(Fail::Soft(E_NO_CODEC.into()));
        };
        let caps = Caps {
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
        };
        if self.trace {
            eprintln!("serial caps: {caps:?}");
        }
        // Staging directory discovery.
        let sid = self.sid.clone();
        let mut base = String::new();
        for _ in 0..3 {
            base = self.request(
                120,
                |tag| {
                    format!(
                        r"w=;for d in {CANDIDATES};do if [ -d $d ]&&[ -w $d ]&&{{ [ -d $d/{STAGING_PREFIX}{sid} ]||(umask 077;mkdir $d/{STAGING_PREFIX}{sid}) 2>/dev/null;}};then w=$d;break;fi;done;printf \\036W%s:%s\\037 {tag} $w;{}",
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
        self.ready = Some(Ready {
            caps,
            stty: None,
            prev: None,
        });
        // Save tty settings (verified like any other reply).
        let mut saved = None;
        if has("stty") {
            let dig = caps
                .tool
                .map(|t| format!("set -- $({}<${{_spd}}/y);", t.name()))
                .unwrap_or_else(|| "set -- -;".into());
            saved = self.confirmed(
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
                        Some(Ok(Some(value)))
                    } else {
                        Some(Err(()))
                    }
                },
            )?;
        }
        if let Some(r) = self.ready.as_mut() {
            r.stty = saved;
        }
        let stty = if has("stty") {
            "stty -echo -ixon 2>/dev/null\nfor a in eof quit susp dsusp discard lnext; do stty $a undef 2>/dev/null; done\n"
        } else {
            ""
        };
        let setup = move |tag: &str| {
            format!(
                "{stty}for d in {CANDIDATES}; do for f in $d/{STAGING_PREFIX}*; do case $f in *-{sid}) ;; *) [ -d \"$f\" ] && rm -rf \"$f\";; esac; done; done 2>/dev/null\nprintf '\\036K%s\\037' {tag}\n"
            )
        };
        if let Err(e) = self.guarded_simple(b'K', setup) {
            self.restore();
            return Err(e);
        }
        self.drain(Duration::from_millis(50))?;
        Ok(())
    }

    /// Best effort: remove the staging directory and restore tty settings.
    pub(super) fn restore(&mut self) {
        let Some(ready) = self.ready.as_ref() else {
            return;
        };
        let stty = ready
            .stty
            .as_ref()
            .map(|s| format!("stty {s} 2>/dev/null\n"))
            .unwrap_or_default();
        let inner = move |tag: &str| {
            format!("rm -rf ${{_spd:?}}\n{stty}printf '\\036Z%s\\037' {tag}\nunset _spd\n")
        };
        let _ = self.guarded_simple_tries(b'Z', inner, 2);
        self.ready = None;
    }

    // ---- verified staging files --------------------------------------

    /// Stores a prefix of `rest` in `${_spd}/<name>` and verifies it.
    /// Returns the number of bytes stored.
    fn put_chunk(&mut self, name: &str, rest: &[u8]) -> Result<usize, Fail> {
        let caps = self.caps();
        for _ in 0..TRIES {
            let tag = self.tag();
            let writer = caps.writer("$f");
            let ack = match caps.tool {
                Some(t) => format!(
                    r"set -- $({}<$f);printf \\036A%s:%s:%s\\037 {tag} ${{f##*/}} $1;",
                    t.name()
                ),
                None => format!(
                    r"printf \\036A%s:%s: {tag} ${{f##*/}};{};printf \\037;",
                    caps.enc("$f")
                ),
            };
            let header = format!("f=${{_spd:?}}/{name};{writer};{ack}\r");
            let budget = (FRAME.saturating_sub(header.len() + 4)) * self.up_scale / 8;
            let (size, body) = caps.body(rest, budget.max(64));
            let part = &rest[..size];
            let text = format!("{header}{body}:\r:\r");
            self.send(&text)?;
            let expect = if caps.tool.is_some() {
                80
            } else {
                size * 3 + 80
            };
            let deadline = Instant::now() + self.reply_timeout(text.len(), expect);
            let result = self.wait(deadline, |f| {
                if f.kind != b'A' || f.tag != tag {
                    return None;
                }
                Some(
                    f.fields.len() == 2
                        && f.fields[0] == name
                        && match caps.tool {
                            Some(t) => f.fields[1] == t.digest(part),
                            None => caps.decode(&f.fields[1]).as_deref() == Some(part),
                        },
                )
            })?;
            match result {
                Some(true) => {
                    self.up_scale = (self.up_scale + 1).min(8);
                    return Ok(size);
                }
                Some(false) => {
                    self.retries += 1;
                    self.up_scale = (self.up_scale / 2).max(1);
                }
                None => {
                    self.up_scale = (self.up_scale / 2).max(1);
                    self.resync_or_fail()?;
                }
            }
        }
        Err(Fail::Fatal(E_EXHAUSTED.into()))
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
            let report = match caps.tool {
                Some(t) => format!(r"set -- $({}<$x);", t.name()),
                None => "set -- -;".into(),
            };
            let ok = self.request(
                64,
                |tag| {
                    format!(
                        r"x=${{_spd:?}}/{name};: >$x;i=0;while [ $i -lt {parts} ];do {append}||break;i=$((i+1));done;{report}printf \\036F%s:%s\\037 {tag} $1;{}",
                        "\r"
                    )
                },
                |tag, f| {
                    (f.kind == b'F' && f.tag == tag).then(|| {
                        Ok(f.fields.len() == 1
                            && match &whole {
                                Some(w) => &f.fields[0] == w,
                                None => f.fields[0] == "-",
                            })
                    })
                },
            )?;
            // Without a checksum tool, read the assembled file back.
            if ok && (caps.tool.is_some() || self.readback(name, data)?) {
                return Ok(());
            }
            self.retries += 1;
        }
        Err(Fail::Fatal(E_EXHAUSTED.into()))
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
            let report = match caps.tool {
                Some(t) => format!("set -- $({}<$x/p);", t.name()),
                None => "set -- -;".into(),
            };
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
        self.send(&line)?;
        let expect = count * BLOCK * 4 + 100;
        let deadline = Instant::now() + self.reply_timeout(line.len(), expect);
        let off = offset.to_string();
        let got = self.wait(deadline, |f| {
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
            Some(Some(result)) => Ok(Some(result)),
            Some(None) => {
                self.retries += 1;
                Ok(None)
            }
            None => {
                self.resync_or_fail()?;
                Ok(None)
            }
        }
    }

    fn block_count(&self) -> usize {
        let caps = self.caps();
        if !caps.dd && caps.down == Down::Base64 {
            1 << 18
        } else {
            self.pull_blocks
        }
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
                    self.pull_blocks = (self.pull_blocks * 2).min(self.max_pull_blocks);
                    if out.len() > max {
                        return Err(Fail::Soft(E_OUTPUT.into()));
                    }
                    if short || (!self.caps().dd && self.caps().down == Down::Base64) {
                        return Ok(out);
                    }
                }
                None => {
                    self.pull_blocks = (self.pull_blocks / 2).max(1);
                    failures += 1;
                    if failures > TRIES * 2 {
                        return Err(Fail::Fatal(E_EXHAUSTED.into()));
                    }
                }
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
        while offset * BLOCK < expected.len() || (expected.is_empty() && offset == 0) {
            let count = self
                .block_count()
                .min((expected.len() - offset * BLOCK).div_ceil(BLOCK))
                .max(1);
            let want =
                &expected[offset * BLOCK..(offset * BLOCK + count * BLOCK).min(expected.len())];
            match self.fetch(name, offset, count, Some(want.len()))? {
                Some((data, _)) if data == want => {
                    offset += count;
                    mismatches = 0;
                    failures = 0;
                    wrong = None;
                    self.pull_blocks = (self.pull_blocks * 2).min(self.max_pull_blocks);
                    if expected.is_empty() {
                        return Ok(true);
                    }
                }
                Some((data, _)) => {
                    mismatches += 1;
                    self.retries += 1;
                    self.pull_blocks = (self.pull_blocks / 2).max(1);
                    // Blocks shrink after a mismatch, so compare the overlap.
                    let repeated = wrong
                        .as_ref()
                        .is_some_and(|w| w.starts_with(&data) || data.starts_with(w));
                    if repeated || mismatches >= TRIES {
                        return Ok(false);
                    }
                    wrong = Some(data);
                }
                None => {
                    self.pull_blocks = (self.pull_blocks / 2).max(1);
                    failures += 1;
                    if failures > TRIES * 2 {
                        return Err(Fail::Fatal(E_EXHAUSTED.into()));
                    }
                }
            }
        }
        Ok(true)
    }

    /// Runs `inner` (shell text) only after it is verified on the target.
    /// Small inners travel in one frame; larger ones are staged first.
    /// Returns the tag the inner was built with and the frame's text length.
    fn send_guarded(&mut self, inner: &dyn Fn(&str) -> String) -> Result<(String, usize), Fail> {
        let caps = self.caps();
        let tag = self.tag();
        let text = inner(&tag);
        if let Some(t) = caps.tool {
            let check = format!(
                r"set -- $({}<${{_spd:?}}/g);if [ $1 = {} ];then . ${{_spd:?}}/g;else printf \\036N%s\\037 {tag};fi;",
                t.name(),
                t.digest(text.as_bytes())
            );
            let header = format!("{};{check}\r", caps.writer("${_spd:?}/g"));
            let budget = FRAME.saturating_sub(header.len() + 4);
            let (size, body) = caps.body(text.as_bytes(), budget);
            if size == text.len() {
                let frame = format!("{header}{body}:\r:\r");
                self.send(&frame)?;
                return Ok((tag, frame.len()));
            }
            self.upload("g", text.as_bytes())?;
            let line = format!("{check}\r");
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
            match self.wait(deadline, |f| {
                if f.tag != tag {
                    None
                } else if f.kind == kind {
                    Some(true)
                } else if f.kind == b'N' {
                    Some(false)
                } else {
                    None
                }
            })? {
                Some(true) => return Ok(()),
                Some(false) => self.retries += 1,
                None => self.resync_or_fail()?,
            }
        }
        Err(Fail::Fatal(E_EXHAUSTED.into()))
    }

    // ---- staged execution ----------------------------------------------

    fn query(&mut self, xid: u64) -> Result<RunState, Fail> {
        let sid = self.sid.clone();
        let caps = self.caps();
        self.confirmed(
            100,
            |tag| format!("{}\r", status_line(&caps, tag, xid)),
            |_, f| parse_status(&sid, &caps, xid, f),
        )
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
        result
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
                return Err(Fail::Fatal(E_EXHAUSTED.into()));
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
            let (tag, sent) = self.send_guarded(&inner)?;
            let start = Instant::now();
            let full = start + self.wire(sent) * 2 + timeout + self.latency * 2;
            let mut next_query = start + self.reply_timeout(sent, 40);
            let mut backoff = (self.latency * 2).max(Duration::from_secs(4));
            let mut queued: u32 = 0;
            let mut started = false;
            let mut seen: Option<RunState> = None;
            loop {
                let now = Instant::now();
                if now >= full {
                    break;
                }
                if now >= next_query {
                    if queued < 3 {
                        let q = self.tag();
                        let line = format!("{}\r", status_line(&caps, &q, xid));
                        self.send(&line)?;
                        queued += 1;
                    }
                    next_query = now + backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(20));
                }
                let Some(raw) = self.next_raw(next_query.min(full))? else {
                    continue;
                };
                let Some(f) = parse_frame(&raw) else {
                    // Broken frame: ask for the status again soon.
                    if started {
                        next_query = next_query.min(Instant::now() + Duration::from_millis(200));
                    }
                    continue;
                };
                if f.tag == tag && f.kind == b'N' {
                    self.retries += 1;
                    continue 'run;
                }
                if f.tag == tag && f.kind == b'E' {
                    // Staged files failed verification on the target: nothing ran.
                    self.retries += 1;
                    uploads_left -= 1;
                    if uploads_left < 0 {
                        return Err(Fail::Fatal(E_EXHAUSTED.into()));
                    }
                    if !(embed_script && (input.is_empty() || embed_input)) {
                        uploaded = false;
                    }
                    continue 'run;
                }
                if f.tag == tag && f.kind == b'B' {
                    started = true;
                    next_query = Instant::now() + backoff;
                    continue;
                }
                match parse_status(&self.sid, &caps, xid, &f) {
                    Some(Ok(state)) => {
                        // Without a checksum tool, act only on a status seen twice.
                        if caps.tool.is_none() && seen.as_ref() != Some(&state) {
                            seen = Some(state);
                            let q = self.tag();
                            let line = format!("{}\r", status_line(&caps, &q, xid));
                            self.send(&line)?;
                            continue;
                        }
                        match state {
                            RunState::Done(status) => break 'run status,
                            RunState::Started => return Err(Fail::Soft(E_NO_STATUS.into())),
                            RunState::None => {
                                if started {
                                    return Err(Fail::Fatal(E_UNKNOWN.into()));
                                }
                                self.retries += 1;
                                continue 'run;
                            }
                        }
                    }
                    Some(Err(())) => {
                        next_query = next_query.min(Instant::now() + Duration::from_millis(200));
                        queued = queued.saturating_sub(1);
                    }
                    None => {}
                }
            }
            // Deadline passed with no status: interrupt, resync, then ask.
            self.send("\x03")?;
            if !self.resync()? {
                return Err(Fail::Fatal(E_UNKNOWN.into()));
            }
            match self.query(xid)? {
                RunState::Done(status) => break 'run status,
                RunState::Started => return Err(Fail::Soft(E_TIMEOUT.into())),
                RunState::None if attempts < RUN_ATTEMPTS => {
                    self.retries += 1;
                    continue 'run;
                }
                RunState::None => {
                    // Make sure a late copy of the run frame can never start it.
                    let line = format!(r"echo {xid} >${{_spd:?}}/h;{}", "\r");
                    self.send(&line)?;
                    return Err(Fail::Soft(E_NOT_RUN.into()));
                }
            }
        };
        let mut status = status;
        for round in 0..3 {
            if status.len.is_some_and(|l| l > max_bytes) {
                return Err(Fail::Soft(E_OUTPUT.into()));
            }
            let stdout = match status.len {
                Some(0) => vec![],
                len => self.pull(&format!("{xid}.o"), len, max_bytes)?,
            };
            let length_ok = status.len.is_none_or(|l| l == stdout.len());
            let digest_ok = match (&status.digest, caps.tool) {
                (Some(d), Some(t)) => *d == t.digest(&stdout),
                _ => true,
            };
            if length_ok && digest_ok {
                return Ok(CommandOutput {
                    stdout,
                    stderr: vec![],
                    code: status.code,
                });
            }
            self.retries += 1;
            self.pull_blocks = 1;
            if round < 2 {
                match self.query(xid)? {
                    RunState::Done(fresh) => status = fresh,
                    _ => return Err(Fail::Fatal(E_EXHAUSTED.into())),
                }
            }
        }
        Err(Fail::Fatal(E_EXHAUSTED.into()))
    }
}

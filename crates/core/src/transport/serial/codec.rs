//! The wire format of the serial protocol: upload and download codecs,
//! checksum tools, and the reply frames the target prints.
use super::proto::{E_NO_CODEC, E_NO_TOOLS};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest as _, Sha256};

const RS: u8 = 0x1e;
const US: u8 = 0x1f;
/// Maximum characters of one here-document body line.
const LINE: usize = 300;
const MAX_FRAME_IN: usize = 512 * 1024;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DigestTool {
    Cksum,
    Sha256,
    Md5,
}
impl DigestTool {
    pub(super) fn name(self) -> &'static str {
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
pub(super) enum Up {
    Base64,
    Printf,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Down {
    Base64,
    Od,
    Hexdump,
}

/// Capabilities negotiated at takeover.
#[derive(Clone, Copy, Debug)]
pub(super) struct Caps {
    pub(super) up: Up,
    pub(super) down: Down,
    pub(super) tool: Option<DigestTool>,
    pub(super) dd: bool,
    pub(super) cat: bool,
    pub(super) head: bool,
    pub(super) wc: bool,
}
impl Caps {
    /// Chooses codecs and tools from what `discover_tools` found, or the
    /// error to report when something essential is missing.
    pub(super) fn select(tools: &[String]) -> Result<Caps, &'static str> {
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
    pub(super) fn enc(&self, f: &str) -> String {
        match self.down {
            Down::Base64 => format!("base64<{f}"),
            Down::Od => format!("od -An -v -tx1 {f}"),
            Down::Hexdump => format!(r#"hexdump -v -e 1/1\ \"%02x\" {f}"#),
        }
    }
    pub(super) fn decode(&self, text: &str) -> Option<Vec<u8>> {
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
    pub(super) fn writer(&self, f: &str) -> String {
        match self.up {
            Up::Base64 => format!(r"w=0;base64 -d>{f}<<\:||w=1"),
            Up::Printf => format!(r"w=0;while read -r l;do printf $l||w=1;done>{f}<<\:||w=1"),
        }
    }
    /// Encodes a prefix of `data` into here-document lines of at most
    /// `budget` bytes. Returns (bytes consumed, body with `\r` line ends).
    pub(super) fn body(&self, data: &[u8], budget: usize) -> (usize, String) {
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
    pub(super) fn digest_of(&self, f: &str) -> String {
        match self.tool {
            Some(t) => format!("set -- $({}<{f});", t.name()),
            None => "set -- -;".into(),
        }
    }
    /// Downloads read whole files: `base64` cannot read a range without `dd`.
    pub(super) fn whole_files(&self) -> bool {
        !self.dd && self.down == Down::Base64
    }
    /// Command appending file `src` to `dst`.
    pub(super) fn append(&self, src: &str, dst: &str) -> String {
        if self.cat {
            format!("cat {src}>>{dst}")
        } else {
            format!("dd if={src} 2>/dev/null>>{dst}")
        }
    }
}

#[derive(Debug)]
pub(super) struct Frame {
    pub(super) kind: u8,
    pub(super) tag: String,
    pub(super) fields: Vec<String>,
}

/// Extracts the next complete frame from `rx`, discarding unrelated bytes.
/// Evidence of a damaged frame (an end marker without a start, or a second
/// start before the end) increments `broken`.
pub(super) fn take_frame(rx: &mut Vec<u8>, broken: &mut u64) -> Option<Vec<u8>> {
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

pub(super) fn parse_frame(raw: &[u8]) -> Option<Frame> {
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

#[cfg(test)]
mod tests {
    use super::*;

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

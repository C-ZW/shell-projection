//! Capability substitution.
//!
//! Every shell-backed operation is resolved once, at probe time, to exactly
//! one [`Strategy`]: the target's own tool (`Native`), an equivalent built from
//! the primitive floor (`ShellFallback`), the PC doing the work from data pulled
//! through primitives (`HostEmulated`), or `Unsupported` with a reason naming
//! what is missing. The same [`Resolution`] drives discovery (`api.rs`) and
//! execution (`file_ops.rs`, `substitute.rs`, `target.rs`), so the two cannot
//! disagree.
//!
//! Adding a fallback is one candidate function in [`RULES`] plus its executor
//! arm (matched on [`Resolution::method`]) and a test profile assertion.
use crate::{Result, target::ShellTarget};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Strategy {
    /// The target's own tool does the work.
    Native,
    /// A substitute built from primitives the target has.
    ShellFallback,
    /// The PC does the work from data pulled through primitives.
    HostEmulated,
    /// No implementation; `reason` names what is missing.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resolution {
    pub strategy: Strategy,
    /// Stable implementation id matched by the executor.
    pub method: String,
    /// Commands used, for people and agents.
    pub via: String,
    /// Machine-readable precision markers, e.g. `mtime-seconds`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub precision: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
impl Resolution {
    pub fn supported(&self) -> bool {
        self.strategy != Strategy::Unsupported
    }
    fn new(strategy: Strategy, method: &str, via: impl Into<String>) -> Self {
        Self {
            strategy,
            method: method.into(),
            via: via.into(),
            precision: Vec::new(),
            reason: None,
        }
    }
    fn native(method: &str, via: impl Into<String>) -> Self {
        Self::new(Strategy::Native, method, via)
    }
    fn precision(mut self, markers: &[&str]) -> Self {
        self.precision.extend(markers.iter().map(|m| m.to_string()));
        self
    }
    fn unsupported(reason: String) -> Self {
        Self {
            reason: Some(reason),
            ..Self::new(Strategy::Unsupported, "none", "")
        }
    }
}
pub type Strategies = BTreeMap<String, Resolution>;

/// `stat` commands behind a native signature, as probed and as executed.
pub(crate) const STAT_GNU: &str = "stat -c '%s %Y %Z %i %a %u %g|%y|%z'";
/// `%Mp` adds the setuid/setgid/sticky digit that `%Lp` leaves out.
pub(crate) const STAT_BSD: &str = "stat -f '%z %m %c %i %Mp%Lp %u %g|%.9Fm|%.9Fc'";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatFlavor {
    /// GNU coreutils / BusyBox `stat -c`.
    Gnu,
    /// BSD / macOS `stat -f`.
    Bsd,
}

/// What the probe learnt by using the target's tools, not just naming them.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub tools: Vec<String>,
    pub stat: Option<StatFlavor>,
    /// `ls -lnd` output parses; `Some(true)` when `-i` (inode) also works.
    pub ls_inode: Option<bool>,
    /// `date -r FILE +%s` prints the file's mtime.
    pub date_r: bool,
    /// `head -c N` (BusyBox FEATURE_FANCY_HEAD).
    pub head_c: bool,
    /// `tail -c +N` (BusyBox FEATURE_FANCY_TAIL).
    pub tail_c: bool,
    /// `find -maxdepth N … -print0`.
    pub find_print0: bool,
    /// `find -maxdepth N … -exec CMD {} +`.
    pub find_exec: bool,
    pub serial: bool,
}
impl Facts {
    pub fn has(&self, tool: &str) -> bool {
        self.tools.iter().any(|t| t == tool)
    }
    /// `ls -lnid` lines carry an inode column.
    pub(crate) fn ls_with_inode(&self) -> bool {
        self.ls_inode == Some(true)
    }
    /// The `ls` invocation of the `files.stat` fallback.
    pub(crate) fn ls_command(&self) -> &'static str {
        if self.ls_with_inode() {
            "ls -lnid"
        } else {
            "ls -lnd"
        }
    }
    /// Parse the probe lines emitted by [`probe_script`].
    pub fn parse(lines: &[&str], serial: bool) -> Self {
        let tools = lines
            .iter()
            .filter_map(|s| s.strip_prefix("tool:").map(str::to_string))
            .collect();
        let value = |prefix: &str| lines.iter().find_map(|s| s.strip_prefix(prefix));
        let stat = if value("stat-gnu:").is_some_and(valid_native_stat) {
            Some(StatFlavor::Gnu)
        } else if value("stat-bsd:").is_some_and(valid_native_stat) {
            Some(StatFlavor::Bsd)
        } else {
            None
        };
        let ls_inode = if value("ls-i:").is_some_and(|l| parse_ls(l, true).is_some()) {
            Some(true)
        } else if value("ls:").is_some_and(|l| parse_ls(l, false).is_some()) {
            Some(false)
        } else {
            None
        };
        // Epoch 0 is a valid answer (initramfs, devices without a clock).
        let date_r = value("date-r:")
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()));
        let flag = |name: &str| lines.contains(&format!("flag:{name}").as_str());
        Self {
            tools,
            stat,
            ls_inode,
            date_r,
            head_c: flag("head-c"),
            tail_c: flag("tail-c"),
            find_print0: flag("find-print0"),
            find_exec: flag("find-exec"),
            serial,
        }
    }
}

/// Tools named by the probe. Presence alone is never trusted for tools whose
/// options differ between BusyBox, GNU and BSD; those are tried below.
pub const PROBE_TOOLS: &[&str] = &[
    "cat",
    "head",
    "tail",
    "wc",
    "cp",
    "mv",
    "rm",
    "mkdir",
    "rmdir",
    "stat",
    "chmod",
    "dd",
    "find",
    "grep",
    "ls",
    "date",
    "readlink",
    "sha256sum",
    "md5sum",
];

/// Shell fragment appended to the device probe. Emits `tool:NAME`,
/// `KEY:OUTPUT` and `flag:NAME` lines; [`Facts::parse`] validates each
/// output. Options the commands rely on (`head -c`, `tail -c +N`, `find
/// -maxdepth/-print0/-exec … +`) are tried, not assumed from the tool name.
pub fn probe_script() -> String {
    format!(
        "for c in {}; do command -v \"$c\" >/dev/null 2>&1 && printf 'tool:%s\\n' \"$c\"; done; \
if command -v stat >/dev/null 2>&1; then \
x=$({STAT_GNU} / 2>/dev/null) && printf 'stat-gnu:%s\\n' \"$x\"; \
x=$({STAT_BSD} / 2>/dev/null) && printf 'stat-bsd:%s\\n' \"$x\"; fi; \
x=$(LC_ALL=C command ls -lnid / 2>/dev/null) && printf 'ls-i:%s\\n' \"$x\"; \
x=$(LC_ALL=C command ls -lnd / 2>/dev/null) && printf 'ls:%s\\n' \"$x\"; \
if command -v date >/dev/null 2>&1; then x=$(date -r / +%s 2>/dev/null) && printf 'date-r:%s\\n' \"$x\"; fi; \
x=$(printf abc | head -c 2 2>/dev/null) && [ \"$x\" = ab ] && printf 'flag:head-c\\n'; \
x=$(printf abc | tail -c +2 2>/dev/null) && [ \"$x\" = bc ] && printf 'flag:tail-c\\n'; \
if command -v find >/dev/null 2>&1; then \
x=$(find / -maxdepth 0 -print0 2>/dev/null | wc -c) && [ \"$((x+0))\" = 2 ] && printf 'flag:find-print0\\n'; \
x=$(find / -maxdepth 0 -exec sh -c 'printf \"%s|\" \"$@\"' sh {{}} + 2>/dev/null) && [ \"$x\" = '/|' ] && printf 'flag:find-exec\\n'; fi; ",
        PROBE_TOOLS.join(" ")
    )
}

fn valid_native_stat(line: &str) -> bool {
    let fields: Vec<_> = line
        .split('|')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    fields.len() == 7
        && fields
            .iter()
            .all(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

/// Fields of one `ls -lnd[i]` line. Only the leading columns are read: names
/// are never parsed out of `ls` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LsLine {
    pub inode: Option<String>,
    /// Permission bits plus setuid/setgid/sticky, as an octal number.
    pub mode: u32,
    pub links: String,
    pub uid: String,
    pub gid: String,
    /// `None` for devices (major/minor shown instead of a size).
    pub size: Option<u64>,
}
pub fn parse_ls(line: &str, inode: bool) -> Option<LsLine> {
    let mut fields = line.split_whitespace();
    let ino = if inode {
        let i = fields.next()?;
        i.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| i.to_string())?;
        Some(i.to_string())
    } else {
        None
    };
    let perms = fields.next()?;
    let bytes = perms.as_bytes();
    // BSD appends `@` (xattrs), `+` (ACL) or `.` (SELinux); GNU may append `+`/`.`.
    if bytes.len() < 10 || !b"-dlcbpsD".contains(&bytes[0]) {
        return None;
    }
    let mode = mode_bits(&perms[1..10])?;
    let number = |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then_some(());
    let links = fields.next()?;
    number(links)?;
    let uid = fields.next()?;
    number(uid)?;
    let gid = fields.next()?;
    number(gid)?;
    let size = fields.next()?;
    let size = if matches!(bytes[0], b'c' | b'b') {
        None
    } else {
        Some(size.parse::<u64>().ok()?)
    };
    Some(LsLine {
        inode: ino,
        mode,
        links: links.into(),
        uid: uid.into(),
        gid: gid.into(),
        size,
    })
}
fn mode_bits(rwx: &str) -> Option<u32> {
    let b = rwx.as_bytes();
    let mut mode = 0u32;
    for (i, &c) in b.iter().enumerate() {
        let bit = 1 << (8 - i);
        let (set, special) = match (i % 3, c) {
            (_, b'-') => (false, false),
            (0, b'r') | (1, b'w') | (2, b'x') => (true, false),
            (2, b's') | (2, b't') => (true, true),
            (2, b'S') | (2, b'T') => (false, true),
            _ => return None,
        };
        if set {
            mode |= bit;
        }
        if special {
            mode |= match i {
                2 => 0o4000,
                5 => 0o2000,
                _ => 0o1000,
            };
        }
    }
    Some(mode)
}

/// PC-side byte budgets. Serial links are slow; their budgets are much smaller.
pub fn content_search_budget(serial: bool) -> usize {
    if serial { 64 * 1024 } else { 16 * 1024 * 1024 }
}
pub fn host_hash_budget(serial: bool) -> usize {
    if serial {
        64 * 1024
    } else {
        crate::target::MAX_FILE
    }
}
/// Glob walks recurse with shell functions; keep the depth bounded.
pub const WALK_DEPTH: u32 = 32;

type Candidate = fn(&Facts, &Strategies) -> Option<Resolution>;
pub struct Rule {
    pub key: &'static str,
    /// Tried in order; the first that applies wins.
    pub candidates: &'static [Candidate],
    pub missing: fn(&Facts, &Strategies) -> String,
}
fn missing_tool(f: &Facts, tools: &[&str]) -> Option<String> {
    tools
        .iter()
        .find(|t| !f.has(t))
        .map(|t| format!("缺少必要工具 {t}"))
}
fn needs(f: &Facts, tools: &[&str], method: &str) -> Option<Resolution> {
    missing_tool(f, tools)
        .is_none()
        .then(|| Resolution::native(method, tools.join(" + ")))
}
fn depends(
    on: &str,
    s: &Strategies,
    f: &Facts,
    tools: &[&str],
    method: &str,
) -> Option<Resolution> {
    let base = s.get(on).filter(|r| r.supported())?;
    missing_tool(f, tools).is_none().then(|| Resolution {
        strategy: base.strategy,
        method: method.into(),
        via: format!("{} + {}", tools.join(" + "), base.via),
        precision: base.precision.clone(),
        reason: base.reason.clone(),
    })
}
/// What the text save (`ShellTarget::save`) runs on the device regardless of
/// how permissions are kept: the version read (`files.read`), and `cat`, `wc`,
/// `mv` and `rm` (staging, size check, publish, cleanup, and the content
/// re-test when the device has neither `sha256sum` nor `md5sum`). Discovery
/// must require exactly this, or `files.write` is advertised on a device whose
/// save then refuses.
fn save_base(f: &Facts, s: &Strategies) -> Option<()> {
    save_base_missing(f, s).is_none().then_some(())
}
fn save_base_missing(f: &Facts, s: &Strategies) -> Option<String> {
    if !s["files.read"].supported() {
        return Some(s["files.read"].reason.clone().unwrap_or_default());
    }
    missing_tool(f, &["cat", "wc", "mv", "rm"])
}
const CREATE_TOOLS: &[&str] = &["cat", "mv", "rm"];
fn missing_or(on: &str, s: &Strategies, f: &Facts, tools: &[&str]) -> String {
    missing_tool(f, tools).unwrap_or_else(|| {
        s.get(on)
            .and_then(|r| r.reason.clone())
            .unwrap_or_else(|| format!("{on} 無法使用"))
    })
}
fn kib(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{} MiB", n / 1024 / 1024)
    } else {
        format!("{} KiB", n / 1024)
    }
}

/// Resolution order matters: a rule may depend on earlier keys.
pub const RULES: &[Rule] = &[
    Rule {
        key: "content.hash",
        candidates: &[
            |f, _| needs(f, &["sha256sum"], "sha256sum"),
            |f, _| needs(f, &["md5sum"], "md5sum"),
            |f, _| {
                let budget = host_hash_budget(f.serial);
                Some(
                    Resolution::new(Strategy::HostEmulated, "host", "cat → PC SHA-256")
                        .precision(&[&format!("max-bytes:{budget}")]),
                )
            },
        ],
        missing: |_, _| unreachable!("host hashing is always available"),
    },
    Rule {
        key: "files.stat",
        candidates: &[
            |f, _| {
                f.stat.map(|flavor| {
                    let (method, via) = match flavor {
                        StatFlavor::Gnu => ("stat-gnu", "stat -c"),
                        StatFlavor::Bsd => ("stat-bsd", "stat -f"),
                    };
                    Resolution::native(method, via)
                        .precision(&["mtime-seconds", "signature-native"])
                })
            },
            |f, s| {
                let inode = f.ls_inode?;
                let hash = &s["content.hash"];
                let mut via = vec![f.ls_command()];
                let mut precision = Vec::new();
                precision.push(if f.date_r {
                    "mtime-seconds".to_string()
                } else {
                    "mtime-unknown".into()
                });
                if f.date_r {
                    via.push("date -r");
                }
                if f.has("readlink") {
                    via.push("readlink");
                } else {
                    precision.push("link-target-unknown".into());
                }
                via.push(&hash.via);
                let strategy = if hash.strategy == Strategy::HostEmulated {
                    // Regular files above the budget keep a metadata-only signature.
                    precision.push(format!(
                        "signature-content-up-to:{}",
                        host_hash_budget(f.serial)
                    ));
                    Strategy::HostEmulated
                } else {
                    precision.push("signature-content".into());
                    Strategy::ShellFallback
                };
                if !inode {
                    precision.push("no-inode".into());
                }
                precision.push("device-size-unknown".into());
                Some(Resolution {
                    strategy,
                    method: "ls".into(),
                    via: via.join(" + "),
                    precision,
                    reason: None,
                })
            },
        ],
        missing: |_, _| "缺少 stat，且無法解析 ls -lnd 的輸出".into(),
    },
    Rule {
        key: "files.chmod",
        candidates: &[|f, s| depends("files.stat", s, f, &["chmod"], "chmod")],
        missing: |f, s| missing_or("files.stat", s, f, &["chmod"]),
    },
    Rule {
        key: "files.install",
        candidates: &[|f, s| depends("files.stat", s, f, &["mv"], "mv")],
        missing: |f, s| missing_or("files.stat", s, f, &["mv"]),
    },
    Rule {
        key: "files.search",
        candidates: &[
            |f, _| needs(f, &["find"], "find").filter(|_| f.find_print0),
            |_, _| {
                Some(
                    Resolution::new(Strategy::ShellFallback, "glob", "sh glob walk")
                        .precision(&[&format!("max-depth:{WALK_DEPTH}")]),
                )
            },
        ],
        missing: |_, _| unreachable!("glob walks need only the primitive floor"),
    },
    Rule {
        key: "files.search.content",
        candidates: &[
            |f, _| needs(f, &["find", "grep"], "find-grep").filter(|_| f.find_exec),
            |f, _| {
                f.has("grep").then(|| {
                    Resolution::new(
                        Strategy::ShellFallback,
                        "glob-grep",
                        "sh glob walk + grep -F",
                    )
                    .precision(&[&format!("max-depth:{WALK_DEPTH}")])
                })
            },
            |f, _| {
                let budget = content_search_budget(f.serial);
                let mut r = Resolution::new(
                    Strategy::HostEmulated,
                    "glob-host",
                    "sh glob walk + cat → PC literal search",
                )
                .precision(&[
                    &format!("max-bytes:{budget}"),
                    &format!("max-file-bytes:{}", budget.min(crate::target::MAX_FILE)),
                    &format!("max-depth:{WALK_DEPTH}"),
                ]);
                r.reason = Some(if f.serial {
                    format!(
                        "裝置缺少 grep；內容搜尋改由 PC 進行。Serial 連線較慢，每次最多讀取 {}",
                        kib(budget)
                    )
                } else {
                    format!(
                        "裝置缺少 grep；內容搜尋改由 PC 進行，每次最多讀取 {}",
                        kib(budget)
                    )
                });
                Some(r)
            },
        ],
        missing: |_, _| unreachable!("host search needs only the primitive floor"),
    },
    Rule {
        key: "files.chunk",
        candidates: &[
            |f, _| needs(f, &["dd"], "dd"),
            |f, _| {
                (f.has("tail") && f.has("head") && f.tail_c && f.head_c).then(|| {
                    Resolution::new(Strategy::ShellFallback, "tail-head", "tail -c + head -c")
                })
            },
        ],
        missing: |f, _| {
            if f.has("tail") && f.has("head") {
                "缺少 dd，且 tail 或 head 不支援 -c".into()
            } else {
                "缺少 dd，且缺少 tail 或 head".into()
            }
        },
    },
    Rule {
        key: "files.read",
        candidates: &[
            |f, _| needs(f, &["head"], "head").filter(|_| f.head_c),
            |f, _| {
                needs(f, &["wc", "cat"], "cat").map(|r| Resolution {
                    strategy: Strategy::ShellFallback,
                    ..r
                })
            },
        ],
        missing: |f, _| missing_tool(f, &["wc", "cat"]).unwrap_or_default(),
    },
    Rule {
        key: "files.download",
        candidates: &[
            |f, _| needs(f, &["head"], "head").filter(|_| f.head_c),
            |f, _| {
                needs(f, &["cat"], "cat").map(|r| Resolution {
                    strategy: Strategy::ShellFallback,
                    ..r
                })
            },
        ],
        missing: |f, _| missing_tool(f, &["cat"]).unwrap_or_default(),
    },
    Rule {
        key: "files.write",
        candidates: &[
            |f, s| {
                save_base(f, s)?;
                needs(f, &["cp"], "cp").map(|r| Resolution {
                    via: "cp -p".into(),
                    ..r
                })
            },
            |f, s| {
                save_base(f, s)?;
                let r = depends("files.chmod", s, f, &[], "chmod")?;
                Some(Resolution {
                    strategy: Strategy::ShellFallback,
                    via: format!("chmod (mode only) + {}", s["files.stat"].via),
                    precision: vec!["owner-not-preserved".into(), "times-not-preserved".into()],
                    reason: None,
                    ..r
                })
            },
        ],
        missing: |f, s| {
            save_base_missing(f, s).unwrap_or_else(|| "缺少 cp，且無法以 chmod 保留檔案權限".into())
        },
    },
    // `ShellTarget::create_file`: `cat` stages the content, `ln` publishes
    // it (then `rm` drops the staging name) or, without hard links, `mv`;
    // the result is read back with `files.read`. `ln` is optional, `mv` is
    // not: hard links can fail at run time (FAT).
    Rule {
        key: "files.create",
        candidates: &[|f, s| {
            s["files.read"]
                .supported()
                .then(|| needs(f, CREATE_TOOLS, "cat"))
                .flatten()
        }],
        missing: |f, s| missing_or("files.read", s, f, CREATE_TOOLS),
    },
    Rule {
        key: "files.append",
        candidates: &[|f, _| needs(f, &["cat", "wc"], "cat")],
        missing: |f, _| missing_tool(f, &["cat", "wc"]).unwrap_or_default(),
    },
    Rule {
        key: "files.mkdir",
        candidates: &[|f, _| needs(f, &["mkdir"], "mkdir")],
        missing: |f, _| missing_tool(f, &["mkdir"]).unwrap_or_default(),
    },
    Rule {
        key: "files.rename",
        candidates: &[|f, _| needs(f, &["mv"], "mv")],
        missing: |f, _| missing_tool(f, &["mv"]).unwrap_or_default(),
    },
    Rule {
        key: "files.remove",
        candidates: &[|f, _| needs(f, &["rm", "rmdir"], "rm")],
        missing: |f, _| missing_tool(f, &["rm", "rmdir"]).unwrap_or_default(),
    },
];

pub fn resolve(facts: &Facts) -> Strategies {
    let mut resolved = Strategies::new();
    for rule in RULES {
        let resolution = rule
            .candidates
            .iter()
            .find_map(|candidate| candidate(facts, &resolved))
            .unwrap_or_else(|| Resolution::unsupported((rule.missing)(facts, &resolved)));
        resolved.insert(rule.key.into(), resolution);
    }
    resolved
}

impl ShellTarget {
    /// The resolution chosen at probe time. Probes first if needed.
    pub(crate) fn resolution(&self, key: &str) -> Result<Resolution> {
        if let Some(r) = self
            .info
            .read()
            .map_err(|_| "裝置資訊鎖錯誤")?
            .as_ref()
            .and_then(|info| info.strategies.get(key).cloned())
        {
            return Ok(r);
        }
        let info = self.probe()?;
        info.strategies
            .get(key)
            .cloned()
            .ok_or_else(|| format!("UNSUPPORTED_OPERATION: 未解析的操作 {key}"))
    }
    /// Like [`Self::resolution`], but an unsupported strategy is an error.
    pub(crate) fn plan(&self, key: &str) -> Result<Resolution> {
        let r = self.resolution(key)?;
        if !r.supported() {
            return Err(format!(
                "UNSUPPORTED_OPERATION: {}",
                r.reason.unwrap_or_default()
            ));
        }
        Ok(r)
    }
    pub(crate) fn facts(&self) -> Result<Facts> {
        if let Some(f) = self
            .info
            .read()
            .map_err(|_| "裝置資訊鎖錯誤")?
            .as_ref()
            .map(|i| i.facts.clone())
        {
            return Ok(f);
        }
        Ok(self.probe()?.facts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ls_lines_from_busybox_gnu_and_bsd() {
        // BusyBox 1.37
        let l = parse_ls(
            "   1234 -rwsr-x--T    1 0        0             6 Dec  3 10:00 /a b",
            true,
        )
        .unwrap();
        assert_eq!((l.mode, l.size, l.uid.as_str()), (0o5750, Some(6), "0"));
        // macOS with xattr marker
        let l = parse_ls("121348578 drwxr-xr-x@ 2 501  0  64 Dec  3 18:57 d", true).unwrap();
        assert_eq!(
            (l.mode, l.size, l.inode.as_deref()),
            (0o755, Some(64), Some("121348578"))
        );
        // Devices have no size column.
        let l = parse_ls(
            "336 crw-rw-rw-  1 0    0  0x3000002 Dec  3 18:57 /dev/null",
            true,
        )
        .unwrap();
        assert_eq!(l.size, None);
        let l = parse_ls(
            "crw-rw-rw-    1 0        0           1,   3 Dec  3 10:00 /dev/null",
            false,
        )
        .unwrap();
        assert_eq!(l.size, None);
        assert!(parse_ls("total 0", false).is_none());
        assert!(parse_ls("-rw-r--r-- x 0 0 1 a", false).is_none());
    }
    #[test]
    fn date_r_accepts_epoch_zero() {
        // An initramfs or a device without a clock can report mtime 0 for `/`.
        assert!(Facts::parse(&["date-r:0"], false).date_r);
        assert!(Facts::parse(&["date-r:1700000000"], false).date_r);
        assert!(!Facts::parse(&["date-r:"], false).date_r);
        assert!(!Facts::parse(&["date-r:illegal time format"], false).date_r);
        assert!(!Facts::parse(&[], false).date_r);
    }
    #[test]
    fn every_rule_resolves_and_minimal_floor_keeps_core_operations() {
        let floor = Facts {
            tools: ["cat", "wc", "mv", "rm", "rmdir", "mkdir", "ls", "chmod"]
                .map(String::from)
                .to_vec(),
            ls_inode: Some(true),
            ..Default::default()
        };
        let s = resolve(&floor);
        assert_eq!(s.len(), RULES.len());
        for key in [
            "files.stat",
            "files.chmod",
            "files.search",
            "files.search.content",
            "files.read",
            "files.write",
        ] {
            assert!(s[key].supported(), "{key}: {:?}", s[key]);
        }
        assert_eq!(s["files.stat"].strategy, Strategy::HostEmulated);
        assert_eq!(s["files.search.content"].strategy, Strategy::HostEmulated);
        assert_eq!(s["files.chunk"].strategy, Strategy::Unsupported);
        assert_eq!(
            s["files.chunk"].reason.as_deref(),
            Some("缺少 dd，且缺少 tail 或 head")
        );
    }
}

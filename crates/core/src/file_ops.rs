//! Bounded POSIX file primitives shared by the local, SSH and serial drivers.
use crate::{
    Result,
    capability::{STAT_BSD, STAT_GNU},
    operations::{ReadOperation, ReadTarget},
    target::{ShellTarget, absolute_path, quote, string_input},
    transport::ExecOptions,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
pub const CHUNK: usize = 256 * 1024;
/// A file changed (or became a link) between a precondition and its write.
const FILE_CHANGED: &str = "CONFLICT: 檔案已變更或是符號連結，請重新讀取資訊";
const EXISTS: &str = "CONFLICT: 目的項目已存在";
const DESTINATION_CHANGED: &str = "CONFLICT: 目的項目已變更或不是一般檔案";
const INCOMPLETE: &str = "寫入不完整，未建立檔案";
/// A directory above the written path is no longer what the caller checked
/// (see [`ShellTarget::parents_guard`]).
const PARENT_CHANGED: &str = "CONFLICT: 上層目錄已變更（例如已換成符號連結），未進行變更";
const PARENTS_INVALID: &str = "INVALID_REQUEST: parents 無效";
/// Marks the content digest inside a strong native signature.
pub(crate) const NATIVE_DIGEST: &str = "|sha256:";
/// Shell test that the quoted path `p` is a regular file, not a symbolic link.
pub(crate) fn regular_file(p: &str) -> String {
    format!("[ -f {p} ] && [ ! -L {p} ]")
}
/// Shell test that the content of the quoted path `p` has digest `hex`
/// under `tool` (`sha256sum`, `md5sum`).
pub(crate) fn digest_test(tool: &str, p: &str, hex: &str) -> String {
    format!("d=$({tool} < {p}) && [ \"${{d%% *}}\" = {} ]", quote(hex))
}
/// Command prefix that runs `test` and, when it fails, ends the whole
/// command with `message` on stderr.
pub(crate) fn fail_unless(test: &str, message: &str) -> String {
    format!(
        "{test} || {{ printf '%s' {} >&2; exit 1; }}; ",
        quote(message)
    )
}
/// `stat` format behind a native signature.
fn native_format(method: &str) -> Option<&'static str> {
    match method {
        "stat-bsd" => Some(STAT_BSD),
        "stat-gnu" => Some(STAT_GNU),
        _ => None,
    }
}
/// Whether `files.stat` must be strong to reproduce `signature`: fallback
/// tokens other than metadata-only ones, and native tokens carrying a digest.
fn strong_signature(signature: &Value) -> bool {
    let Some(text) = signature.as_str() else {
        return false;
    };
    if text
        .split_once(':')
        .is_some_and(|(_, rest)| rest.starts_with("ls "))
    {
        !crate::substitute::weak_signature(signature)
    } else {
        text.contains(NATIVE_DIGEST)
    }
}
/// The `mode` text of `files.stat`, the same with every stat strategy: the
/// permission and setuid/setgid/sticky bits in octal, at least three digits
/// (`000`, `007`, `644`, `4755`). Accepts any octal spelling of such a mode
/// (`0`, `0644`), as native `stat` and older history records give it.
pub(crate) fn canonical_mode(text: &str) -> Option<String> {
    if text.is_empty() || text.len() > 6 || !text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return None;
    }
    u32::from_str_radix(text, 8)
        .ok()
        .filter(|mode| *mode <= 0o7777)
        .map(|mode| format!("{mode:03o}"))
}
/// Permission string of `ls -l` (without the type) for mode bits.
fn mode_string(mode: u32) -> String {
    "rwxrwxrwx"
        .chars()
        .enumerate()
        .map(|(i, c)| {
            let set = mode & (1 << (8 - i)) != 0;
            let special = match i {
                2 => mode & 0o4000 != 0,
                5 => mode & 0o2000 != 0,
                8 => mode & 0o1000 != 0,
                _ => false,
            };
            match (special, set) {
                (false, true) => c,
                (false, false) => '-',
                (true, set) => {
                    let s = if i == 8 { 't' } else { 's' };
                    if set { s } else { s.to_ascii_uppercase() }
                }
            }
        })
        .collect()
}
/// `files.stat` input: a path string, or `{path, strong?}`.
fn stat_input(input: &Value) -> Result<(String, bool)> {
    if let Some(path) = input.as_str() {
        return Ok((absolute_path(path)?, false));
    }
    let object = input
        .as_object()
        .ok_or("INVALID_REQUEST: files.stat needs a path or {path, strong}")?;
    if let Some(key) = object.keys().find(|k| *k != "path" && *k != "strong") {
        return Err(format!("INVALID_REQUEST: unknown files.stat field {key}"));
    }
    let strong = match object.get("strong") {
        None | Some(Value::Null) => false,
        Some(value) => value
            .as_bool()
            .ok_or("INVALID_REQUEST: strong must be a boolean")?,
    };
    let path = object.get("path").unwrap_or(&Value::Null);
    Ok((absolute_path(string_input(path)?)?, strong))
}
impl ShellTarget {
    /// `files.stat`. Input is a path, or `{path, strong}`. A plain stat never
    /// reads file content. `strong: true` asks for a signature that changes
    /// with the content: the signature then includes a content digest when
    /// one can be computed (otherwise it stays metadata-only), and regular
    /// files gain `sha256` when the device or the PC computed one.
    pub(crate) fn stat_file(&self, input: &Value) -> Result<Value> {
        let (path, strong) = stat_input(input)?;
        let plan = self.plan("files.stat")?;
        let Some(format) = native_format(&plan.method) else {
            return self.stat_ls(
                &path,
                &self.facts()?,
                &self.resolution("content.hash")?,
                strong,
            );
        };
        let p = quote(&path);
        // Native signatures carry subsecond times where the target has them;
        // strong adds a device digest, so one timestamp tick cannot hide an
        // equal-length rewrite of the same inode.
        let digest = if strong && self.facts()?.has("sha256sum") {
            format!(
                "; if [ \"$t\" = file ] && [ -r {p} ]; then printf 'sha256:'; sha256sum < {p} || printf -- '-\\n'; fi"
            )
        } else {
            String::new()
        };
        let output = self.checked(&format!("if [ ! -e {p} ] && [ ! -L {p} ]; then printf absent; exit; fi; t=special; if [ -L {p} ]; then t=link; elif [ -d {p} ]; then t=directory; elif [ -f {p} ]; then t=file; fi; printf '%s\\n' \"$t\"; {format} {p} || exit; if [ -L {p} ]; then readlink {p}; fi{digest}"), ExecOptions::default())?;
        let text = String::from_utf8(output).map_err(|_| "檔案資訊不是 UTF-8")?;
        if text == "absent" {
            return Ok(json!({"path":path,"exists":false}));
        }
        let mut lines = text.splitn(3, '\n');
        let kind = lines.next().ok_or("缺少檔案類型")?;
        let signature = lines.next().ok_or("缺少檔案資訊")?;
        let tail = lines.next().unwrap_or("");
        let (link, sha256) = match tail.strip_prefix("sha256:") {
            Some(d) if kind == "file" => (
                "",
                d.split_whitespace()
                    .next()
                    .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit())),
            ),
            _ => (tail.trim_end_matches('\n'), None),
        };
        // Keep public timestamps in seconds, but include subsecond mtime/ctime
        // in the opaque signature so equal-length edits within a second differ.
        let metadata = signature.split('|').next().ok_or("缺少檔案資訊")?;
        let values: Vec<_> = metadata.split_whitespace().collect();
        if values.len() != 7 {
            return Err("stat 格式不支援".into());
        }
        let size = values[0].parse::<u64>().map_err(|_| "檔案大小無效")?;
        let mode = canonical_mode(values[4]).ok_or("檔案權限無效")?;
        let sha256 = sha256.map(|d| d.to_ascii_lowercase());
        let signature = match &sha256 {
            Some(digest) => format!("{kind}:{signature}{NATIVE_DIGEST}{digest}"),
            None => format!("{kind}:{signature}"),
        };
        let mut result = json!({"path":path,"exists":true,"type":kind,"size":size,"modified":values[1],"mode":mode,"uid":values[5],"gid":values[6],"signature":signature,"link":link,"strategy":"native","precision":{"modified":"seconds","signature":"native","size":"exact","link":"exact"}});
        if let Some(sha256) = sha256 {
            result["sha256"] = json!(sha256);
        }
        Ok(result)
    }
    /// `files.stat` of `path`, strong or plain as `signature` was taken, so
    /// that the two compare equal while nothing changed.
    fn stat_like(&self, path: &str, signature: &Value) -> Result<Value> {
        self.stat_file(&json!({"path":path,"strong":strong_signature(signature)}))
    }
    /// For a write guarded by `expected` (a `files.stat` signature of a
    /// regular file): compare it now, then return a shell prefix that
    /// re-tests it inside the mutating command and fails with `CONFLICT`.
    /// The device re-runs the probe behind the signature; a digest computed
    /// on the PC cannot be re-tested there, so on such targets the prefix
    /// re-tests the metadata and the content was compared just before.
    pub(crate) fn unchanged_guard(&self, path: &str, expected: &Value) -> Result<String> {
        let current = self.stat_like(path, expected)?;
        if current["type"] != "file" || current["signature"] != *expected {
            return Err(FILE_CHANGED.into());
        }
        self.retest(path, expected)
    }
    /// The shell prefix of [`Self::unchanged_guard`], for a signature that
    /// was already compared.
    pub(crate) fn retest(&self, path: &str, expected: &Value) -> Result<String> {
        if !expected.as_str().is_some_and(|s| s.starts_with("file:")) {
            return Err(FILE_CHANGED.into());
        }
        self.retest_entry(path, expected)
    }
    /// Like [`Self::retest`] for the signature of a regular file, a
    /// directory or a special file (never a symbolic link): the prefix
    /// re-tests the type and the signature inside the mutating command.
    pub(crate) fn retest_entry(&self, path: &str, expected: &Value) -> Result<String> {
        let signature = expected.as_str().ok_or(FILE_CHANGED)?;
        let changed = || FILE_CHANGED.to_string();
        let p = quote(path);
        let (kind, file) = signature.split_once(':').ok_or_else(changed)?;
        // The type test, and the type column of `ls -l` as a case pattern.
        let (mut test, type_column) = match kind {
            "file" => (regular_file(&p), "-"),
            "directory" => (format!("[ -d {p} ] && [ ! -L {p} ]"), "d"),
            "special" => (
                format!("[ -e {p} ] && [ ! -L {p} ] && [ ! -f {p} ] && [ ! -d {p} ]"),
                "[bcps]",
            ),
            _ => return Err(changed()),
        };
        if let Some(format) = native_format(&self.plan("files.stat")?.method) {
            let (line, hex) = match file.split_once(NATIVE_DIGEST) {
                Some((line, hex)) => (line, Some(hex)),
                None => (file, None),
            };
            test += &format!(" && x=$({format} {p}) && [ \"$x\" = {} ]", quote(line));
            if let Some(hex) = hex {
                test += &format!(" && {}", digest_test("sha256sum", &p, hex));
            }
        } else {
            // file:ls {inode} {mode} {links} {uid} {gid} {size} {mtime}|{digest}
            // (see `stat_ls`).
            let rest = file.strip_prefix("ls ").ok_or_else(changed)?;
            let (meta, content) = rest.split_once('|').ok_or_else(changed)?;
            let fields: Vec<&str> = meta.split(' ').collect();
            let [inode, mode, links, uid, gid, size, mtime] = fields[..] else {
                return Err(changed());
            };
            let mode = u32::from_str_radix(mode, 8).map_err(|_| changed())?;
            let facts = self.facts()?;
            let mut columns = if facts.ls_with_inode() {
                vec![inode]
            } else {
                vec![]
            };
            columns.push("");
            columns.extend([links, uid, gid, size]);
            test += &format!(
                " && l=$(LC_ALL=C command {} {p}) && set -f && set -- $l",
                facts.ls_command()
            );
            for (index, value) in columns.iter().enumerate() {
                let n = index + 1;
                if value.is_empty() {
                    // The type and permission column, possibly followed by an
                    // ACL marker.
                    test += &format!(
                        " && case \"${n}\" in {type_column}{}*) :;; *) false;; esac",
                        quote(&mode_string(mode))
                    );
                } else if *value != "?" {
                    test += &format!(" && [ \"${n}\" = {} ]", quote(value));
                }
            }
            if mtime != "?" && facts.date_r {
                test += &format!(" && [ \"$(date -r {p} +%s)\" = {} ]", quote(mtime));
            }
            for tool in ["sha256sum", "md5sum"] {
                if let Some(hex) = content.strip_prefix(&format!("{tool}:")) {
                    test += &format!(" && {}", digest_test(tool, &p, hex));
                }
            }
        }
        Ok(fail_unless(&test, FILE_CHANGED))
    }
    /// Shell prefix for the internal `parents` field of `files.create`,
    /// `files.write`, `files.append`, `files.install`, `files.chmod` and
    /// `files.remove`, set by history restores (it is not in the public
    /// operation schemas): what each directory above `path` (the destination
    /// of an install) must still be, re-tested in the command that writes, so
    /// a directory replaced by a symbolic link after the caller's own check
    /// is refused with `CONFLICT` instead of followed. Each entry is
    /// `{path, type, link?}`, outermost first: `directory` (a directory, not
    /// a symbolic link), `link` (a symbolic link, to `link` when given),
    /// `file` or `special`; every `path` must be a directory above `path`.
    /// The prefix only adds a condition: it replaces none of the write's own
    /// preconditions, and like them it is not atomic with the write. Empty
    /// when the field is absent.
    pub(crate) fn parents_guard(&self, path: &str, parents: &Value) -> Result<String> {
        let entries = match parents {
            Value::Null => return Ok(String::new()),
            Value::Array(entries) => entries,
            _ => return Err(PARENTS_INVALID.into()),
        };
        let mut tests = Vec::new();
        for entry in entries {
            let object = entry.as_object().ok_or(PARENTS_INVALID)?;
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "path" | "type" | "link"))
            {
                return Err(PARENTS_INVALID.into());
            }
            let dir = entry["path"].as_str().ok_or(PARENTS_INVALID)?;
            if dir == "/" || absolute_path(dir)? != dir || !path.starts_with(&format!("{dir}/")) {
                return Err(PARENTS_INVALID.into());
            }
            let d = quote(dir);
            let link = match &entry["link"] {
                Value::Null => None,
                link => Some(link.as_str().ok_or(PARENTS_INVALID)?),
            };
            tests.push(match (entry["type"].as_str(), link) {
                (Some("directory"), None) => format!("[ -d {d} ] && [ ! -L {d} ]"),
                (Some("link"), None) => format!("[ -L {d} ]"),
                (Some("link"), Some(target)) => {
                    if !self.facts()?.has("readlink") {
                        return Err("UNSUPPORTED_OPERATION: 缺少必要工具 readlink".into());
                    }
                    // `x` keeps a target's trailing newlines from being cut.
                    format!(
                        "[ -L {d} ] && [ \"$(readlink {d}; printf x)\" = {} ]",
                        quote(&format!("{target}\nx"))
                    )
                }
                (Some("file"), None) => regular_file(&d),
                (Some("special"), None) => {
                    format!("[ -e {d} ] && [ ! -L {d} ] && [ ! -f {d} ] && [ ! -d {d} ]")
                }
                _ => return Err(PARENTS_INVALID.into()),
            });
        }
        if tests.is_empty() {
            return Ok(String::new());
        }
        Ok(fail_unless(&tests.join(" && "), PARENT_CHANGED))
    }
    pub(crate) fn create_file(&self, input: Value) -> Result<Value> {
        let path = absolute_path(string_input(&input["path"])?)?;
        let parents = self.parents_guard(&path, &input["parents"])?;
        let content = input
            .get("content")
            .map(string_input)
            .transpose()?
            .unwrap_or("");
        if content.len() > crate::target::MAX_FILE || content.contains('\0') {
            return Err("文字內容無效或超過 1 MiB".into());
        }
        // The tools discovery requires (see the `files.create` rule).
        self.plan("files.create")?;
        // Write a private sibling first and publish it only when it holds all
        // of the content, so a failed write (a full filesystem) leaves nothing
        // at the name. The name is never opened: noclobber would still write
        // into an existing FIFO or device. `ln` claims the name only if it is
        // free; where hard links are unavailable (no `ln`, filesystems
        // without them) the absence test and `mv` remain, which is not atomic.
        let p = quote(&path);
        let temp = crate::target::join(
            crate::target::parent(&path),
            &format!(".shell-projection-{}", uuid::Uuid::new_v4().simple()),
        );
        let t = quote(&temp);
        let length = if self.facts()?.has("wc") {
            format!(
                "n=$(wc -c < {t}) || exit 1; [ \"$n\" -eq {} ] || {{ printf '%s' {} >&2; exit 1; }}; ",
                content.len(),
                quote(INCOMPLETE)
            )
        } else {
            String::new()
        };
        let script = format!(
            "{parents}{}umask 077; (set -C; : > {t}) || exit 1; trap {} 0; cat > {t} || exit 1; {length}if ln {t} {p} 2>/dev/null; then rm -f {t}; elif [ -e {p} ] || [ -L {p} ]; then printf '%s' {} >&2; exit 1; else mv -f {t} {p} || exit 1; fi; trap - 0",
            fail_unless(&format!("[ ! -e {p} ] && [ ! -L {p} ]"), EXISTS),
            quote(&format!("rm -f {t}")),
            quote(EXISTS),
        );
        self.checked(
            &script,
            ExecOptions {
                input: content.as_bytes().to_vec(),
                ..Default::default()
            },
        )?;
        self.read_file(&path)
    }
    pub(crate) fn chmod_file(&self, input: Value) -> Result<Value> {
        let path = absolute_path(string_input(&input["path"])?)?;
        let mode = string_input(&input["mode"])?;
        // Three octal digits, or four with setuid/setgid/sticky (as `mode`
        // of files.stat reports them).
        if !(3..=4).contains(&mode.len()) || !mode.bytes().all(|c| (b'0'..=b'7').contains(&c)) {
            return Err("INVALID_REQUEST: 請輸入三位八進位權限（含 setuid/setgid/sticky 時為四位），例如 644、755 或 4755".into());
        }
        let parents = self.parents_guard(&path, &input["parents"])?;
        // chmod accepts metadata-only tokens; compare in the form supplied.
        let current = self.stat_like(&path, &input["signature"])?;
        if current["signature"] != input["signature"]
            || current["type"] == "link"
            || current["exists"] != true
        {
            return Err(FILE_CHANGED.into());
        }
        // Type and signature are re-tested in the command that changes the
        // mode, so an entry replaced (by a link, say) after the comparison
        // above is refused instead of having its mode, or its target's, set.
        let guard = self.retest_entry(&path, &input["signature"])?;
        self.checked(
            &format!("{parents}{guard}chmod {mode} {}", quote(&path)),
            ExecOptions::default(),
        )?;
        self.stat_file(&json!(path))
    }
    pub(crate) fn read_chunk(&self, input: Value) -> Result<Vec<u8>> {
        let path = absolute_path(string_input(&input["path"])?)?;
        let index = input["index"]
            .as_u64()
            .filter(|n| *n <= 262144)
            .ok_or("分段位置無效")?;
        if self.plan("files.chunk")?.method == "tail-head" {
            return self.chunk_tail_head(&path, index);
        }
        let path = quote(&path);
        self.checked(
            &format!(
                "{} || exit 1; dd if={path} bs={CHUNK} skip={index} count=1 2>/dev/null",
                regular_file(&path)
            ),
            ExecOptions {
                max_bytes: CHUNK + 1024,
                ..Default::default()
            },
        )
    }
    pub(crate) fn append_chunk(&self, input: Value) -> Result<Value> {
        let path = absolute_path(string_input(&input["path"])?)?;
        let parents = self.parents_guard(&path, &input["parents"])?;
        let path = quote(&path);
        let offset = input["offset"].as_u64().ok_or("分段位置無效")?;
        let data = string_input(&input["data"])?;
        if data.len() > CHUNK * 2 {
            return Err("分段過大".into());
        }
        let bytes = STANDARD.decode(data).map_err(|_| "分段資料無效")?;
        if bytes.len() > CHUNK {
            return Err("分段過大".into());
        }
        self.checked(&format!("{parents}{} || exit 1; n=$(wc -c < {path}) || exit; [ \"$n\" -eq {offset} ] || exit 1; cat >> {path}", regular_file(&path)), ExecOptions { input: bytes, ..Default::default() })?;
        Ok(Value::Null)
    }
    pub(crate) fn install_file(&self, input: Value) -> Result<Value> {
        let from = absolute_path(string_input(&input["from"])?)?;
        let to = absolute_path(string_input(&input["to"])?)?;
        if from == to || to == "/" {
            return Err("目的路徑無效".into());
        }
        let parents = self.parents_guard(&to, &input["parents"])?;
        let target = self.stat_like(&to, &input["expected"])?;
        let absent = input["expected"].is_null();
        if absent {
            if target["exists"] == true {
                return Err(EXISTS.into());
            }
        } else if target["type"] != "file" || target["signature"] != input["expected"] {
            return Err(DESTINATION_CHANGED.into());
        } else if crate::substitute::weak_signature(&input["expected"]) {
            // Internal (history restores): the caller compared the content
            // on the PC. Compare it again here, right before the move, whose
            // command re-tests the metadata.
            match input.get("expectedSha256").and_then(Value::as_str) {
                Some(sha) => {
                    let bytes = self.read(ReadOperation::Download, json!(to))?.bytes()?;
                    if format!("{:x}", Sha256::digest(&bytes)) != sha {
                        return Err(DESTINATION_CHANGED.into());
                    }
                }
                None => {
                    // Overwriting must not rely on a metadata-only fallback
                    // signature. Say so precisely when a strong one was available.
                    let strong = self.stat_file(&json!({"path":to,"strong":true}))?;
                    if !crate::substitute::weak_signature(&strong["signature"]) {
                        return Err("INVALID_REQUEST: expected is a metadata-only signature; obtain it with files.stat {path, strong: true} before overwriting".into());
                    }
                    return Err(crate::substitute::WEAK_OVERWRITE.into());
                }
            }
        }
        let f = quote(&from);
        let t = quote(&to);
        let command = if absent {
            // Claim the name atomically: `ln` fails when it exists, so of two
            // installs to one absent path only one succeeds. Where hard links
            // are unavailable (directories, filesystems without them, no `ln`)
            // the absence test and `mv` remain.
            format!(
                "{parents}{}if ln {f} {t} 2>/dev/null; then rm -f {f}; elif [ -e {t} ] || [ -L {t} ]; then printf '%s' {} >&2; exit 1; else mv -f {f} {t}; fi",
                fail_unless(
                    &format!("[ ! -e {t} ] && [ ! -L {f} ] && [ ! -L {t} ] && [ ! -d {t} ]"),
                    EXISTS
                ),
                quote(EXISTS)
            )
        } else {
            // `expected` is re-tested in the moving command itself.
            format!(
                "{parents}{}{}mv -f {f} {t}",
                self.retest(&to, &input["expected"])?,
                fail_unless(
                    &format!("[ ! -L {f} ] && [ ! -L {t} ] && [ ! -d {t} ]"),
                    DESTINATION_CHANGED
                )
            )
        };
        self.checked(&command, ExecOptions::default())?;
        Ok(Value::Null)
    }
}
impl ShellTarget {
    pub(crate) fn search_files(&self, input: Value) -> Result<Value> {
        let root = absolute_path(string_input(&input["root"])?)?;
        let query = string_input(&input["query"])?;
        if query.is_empty() || query.len() > 512 || query.contains('\0') {
            return Err("INVALID_REQUEST: 搜尋文字需為 1–512 bytes".into());
        }
        let mode = input
            .get("mode")
            .map(string_input)
            .transpose()?
            .unwrap_or("name");
        let plan = match mode {
            "name" => self.plan("files.search")?,
            "content" => self.plan("files.search.content")?,
            _ => return Err("INVALID_REQUEST: 未知搜尋模式".into()),
        };
        let budget = match input.get("budget") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or("INVALID_REQUEST: budget must be a positive integer")?,
            ),
        };
        let recursive = input
            .get("recursive")
            .map(|value| {
                value
                    .as_bool()
                    .ok_or("INVALID_REQUEST: recursive must be a boolean")
            })
            .transpose()?
            .unwrap_or(true);
        let r = quote(&root);
        let mut extra = json!({"strategy":plan.strategy});
        let command = match plan.method.as_str() {
            "glob" => crate::substitute::walk_command(
                &root,
                recursive,
                &crate::substitute::name_body(query),
            ),
            "glob-grep" => crate::substitute::walk_command(
                &root,
                recursive,
                &crate::substitute::grep_body(query),
            ),
            "glob-host" => {
                let limit = crate::capability::content_search_budget(self.kind == "serial");
                let limit = budget.map_or(limit, |b| (b as usize).min(limit));
                let found = self.host_content_search(&root, query, recursive, limit)?;
                extra["budget"] = json!({"limitBytes":limit,"scannedBytes":found.scanned,"skippedLarge":found.skipped_large,"skippedBudget":found.skipped_budget,"skippedUnreadable":found.skipped_unreadable,"exhausted":found.exhausted,"changed":found.changed});
                let mut stdout = Vec::new();
                for name in &found.matches {
                    stdout.extend_from_slice(name.as_bytes());
                    stdout.push(0);
                }
                // Any file left unsearched makes the result incomplete,
                // including one that could not be read.
                let partial = found.exhausted
                    || found.changed
                    || found.walk_cut
                    || found.skipped_large > 0
                    || found.skipped_budget > 0
                    || found.skipped_unreadable > 0;
                return self.search_result(
                    &root,
                    query,
                    mode,
                    crate::transport::CommandOutput {
                        stdout,
                        stderr: found.stderr.into_bytes(),
                        code: found.code,
                    },
                    partial,
                    extra,
                );
            }
            _ => self.find_command(&r, query, mode, recursive)?,
        };
        let result = self.transport.exec(
            &command,
            ExecOptions {
                timeout: std::time::Duration::from_secs(30),
                max_bytes: 2 * 1024 * 1024,
                ..Default::default()
            },
        )?;
        self.search_result(&root, query, mode, result, false, extra)
    }
    fn find_command(&self, r: &str, query: &str, mode: &str, recursive: bool) -> Result<String> {
        let depth = if recursive { "" } else { "-maxdepth 1" };
        let predicate = if mode == "name" {
            let mut pattern = String::from("*");
            for c in query.chars() {
                if matches!(c, '*' | '?' | '[' | ']' | '\\') {
                    pattern.push('\\');
                }
                pattern.push(c);
            }
            pattern.push('*');
            format!("-name {} -print0", quote(&pattern))
        } else if mode == "content" {
            // NUL-delimited results even for names containing newlines; no symlink traversal.
            format!(
                "-type f -exec sh -c {} sh {} {{}} +",
                quote(
                    "q=$1; shift; for f do if grep -F -q -e \"$q\" \"$f\"; then printf '%s\\000' \"$f\"; fi; done"
                ),
                quote(query)
            )
        } else {
            return Err("INVALID_REQUEST: 未知搜尋模式".into());
        };
        // Relative output avoids shell newline trimming of the root. No global index is used.
        let guard = crate::substitute::root_guard(r);
        Ok(format!("{guard}cd {r} || exit; find . {depth} {predicate}"))
    }
    fn search_result(
        &self,
        root: &str,
        query: &str,
        mode: &str,
        result: crate::transport::CommandOutput,
        partial: bool,
        extra: Value,
    ) -> Result<Value> {
        let root = root.to_owned();
        if result.code != 0
            && String::from_utf8_lossy(&result.stderr).contains(crate::substitute::SEARCH_ROOT)
        {
            return Err(crate::substitute::SEARCH_ROOT.into());
        }
        let text = String::from_utf8(result.stdout).map_err(|_| "結果包含無法顯示的檔名")?;
        if !text.is_empty() && !text.ends_with('\0') {
            return Err("搜尋回傳格式不完整".into());
        }
        let mut entries = Vec::new();
        let mut truncated = partial;
        for relative in text.split_terminator('\0') {
            if relative == "." {
                continue;
            }
            if relative == crate::substitute::WALK_DEPTH_MARKER
                || relative == crate::substitute::WALK_LIMIT_MARKER
            {
                truncated = true;
                continue;
            }
            let relative = relative
                .strip_prefix("./")
                .ok_or("搜尋結果不在指定資料夾")?;
            let path = absolute_path(&format!("{}/{}", root.trim_end_matches('/'), relative))?;
            if root != "/" && !path.starts_with(&format!("{root}/")) {
                return Err("搜尋結果超出指定資料夾".into());
            }
            if entries.len() == 2000 {
                truncated = true;
                break;
            }
            entries.push(json!({"path":path,"name":relative.rsplit('/').next().unwrap_or(relative),"relative":relative,"type":"unknown","hidden":relative.rsplit('/').next().unwrap_or(relative).starts_with('.')}));
        }
        let mut output = json!({"path":root,"root":root,"query":query,"mode":mode,"entries":entries,"truncated":truncated,"warning":if !result.stderr.is_empty() || result.code != 0 {String::from_utf8_lossy(&result.stderr).into_owned()} else {String::new()},"fetchedAt":crate::now(),"search":true});
        for (key, value) in extra.as_object().into_iter().flatten() {
            output[key] = value.clone();
        }
        Ok(output)
    }
}

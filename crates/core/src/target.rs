use crate::{
    Result,
    file_ops::{digest_test, fail_unless, regular_file},
    now,
    operations::*,
    transport::*,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::Duration,
};
pub const MAX_FILE: usize = 1024 * 1024;
const SAVE_CONFLICT: &str = "CONFLICT: 檔案已被其他程序修改。請重新開啟並合併变更後再儲存。";
const NOT_REGULAR: &str = "僅支援一般檔案，不直接編輯符號連結";
const TOO_LARGE: &str = "文字編輯器上限為 1 MiB";
/// A save could not read the file (or its device copy) to compare it.
const SAVE_UNREADABLE: &str = "無法讀取檔案以確認內容未變更；未儲存";
/// A save without a hash tool could not bound its device copy.
const SAVE_UNBOUNDED: &str = "裝置無法限制暫存複本的大小（缺少 head -c、dd 與 ulimit -f）；未儲存";
/// Shell commands that give the staged file `t` (quoted) the mode `mode` of
/// the file it replaces, after its content was written: a read-only mode
/// would prevent the write, and a write clears setuid and setgid. A setuid
/// bit is kept only when the staged file has the original's owner `uid`, a
/// setgid bit only when it has its group `gid` (as `ls -lnd` reports them):
/// a copy made by another login (root, say) must not become a setuid
/// program of that login.
fn mode_command(mode: u32, uid: &str, gid: &str, t: &str) -> String {
    if mode & 0o6000 == 0 {
        return format!("chmod {mode:03o} {t}; ");
    }
    let pick = |setuid: bool, setgid: bool| {
        let mut m = mode & !0o6000;
        if setuid {
            m |= mode & 0o4000;
        }
        if setgid {
            m |= mode & 0o2000;
        }
        format!("{m:03o}")
    };
    format!(
        "set -f; set -- $(LC_ALL=C command ls -lnd {t}); u=0; g=0; [ \"$3\" = {} ] && u=1; [ \"$4\" = {} ] && g=1; case $u$g in 11) chmod {} {t};; 10) chmod {} {t};; 01) chmod {} {t};; *) chmod {} {t};; esac; ",
        quote(uid),
        quote(gid),
        pick(true, true),
        pick(true, false),
        pick(false, true),
        pick(false, false)
    )
}
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
pub fn absolute_path(value: &str) -> Result<String> {
    if !value.starts_with('/') || value.contains('\0') || value.len() > 4096 {
        return Err("INVALID_REQUEST: 需要有效的絕對路徑".into());
    }
    let mut parts = Vec::new();
    for part in value.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    Ok(format!("/{}", parts.join("/")))
}
pub fn string_input(value: &Value) -> Result<&str> {
    value
        .as_str()
        .ok_or_else(|| "INVALID_REQUEST: 需要字串參數".into())
}
fn utf8(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|_| "資料不是有效 UTF-8，無法安全操作".into())
}
fn version(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub(crate) fn parent(value: &str) -> &str {
    value
        .rsplit_once('/')
        .map(|(p, _)| if p.is_empty() { "/" } else { p })
        .unwrap_or("/")
}
pub(crate) fn join(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}
#[derive(Clone, Copy, PartialEq)]
pub enum Platform {
    Mac,
    Linux,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub home: String,
    pub os: String,
    pub kernel: String,
    pub arch: String,
    pub user: String,
    pub hostname: String,
    pub tools: Vec<String>,
    pub processes: bool,
    pub writable: bool,
    pub terminal: bool,
    pub driver: String,
    pub process_memory: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// One resolved strategy per operation; shared by discovery and execution.
    pub strategies: crate::capability::Strategies,
    #[serde(skip)]
    pub(crate) facts: crate::capability::Facts,
}
pub struct ShellTarget {
    pub transport: Arc<dyn Transport>,
    pub(crate) platform: Platform,
    pub(crate) kind: String,
    pub(crate) info: RwLock<Option<DeviceInfo>>,
}
impl ShellTarget {
    pub fn new(transport: Arc<dyn Transport>, platform: Platform, kind: &str) -> Self {
        Self {
            transport,
            platform,
            kind: kind.into(),
            info: RwLock::new(None),
        }
    }
    pub(crate) fn checked(&self, command: &str, options: ExecOptions) -> Result<Vec<u8>> {
        let result = self.transport.exec(command, options)?;
        if result.code != 0 {
            let message = if result.stderr.is_empty() {
                String::from_utf8_lossy(&result.stdout)
            } else {
                String::from_utf8_lossy(&result.stderr)
            };
            return Err(if message.trim().is_empty() {
                format!("命令失敗 ({})", result.code)
            } else {
                message.trim().into()
            });
        }
        Ok(result.stdout)
    }
    pub fn probe(&self) -> Result<DeviceInfo> {
        let raw = self.checked(&format!("printf '%s\\000' \"$HOME\"; uname -s; uname -r; uname -m; id -un; uname -n; {}if [ -r /proc/self/stat ]; then printf 'cap:proc\\n'; fi; :", crate::capability::probe_script()), ExecOptions::default())?;
        let zero = raw.iter().position(|b| *b == 0).ok_or("裝置資訊格式無效")?;
        let home = absolute_path(&utf8(raw[..zero].to_vec())?)?;
        let text = utf8(raw[zero + 1..].to_vec())?;
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() < 5 {
            return Err("裝置資訊不完整".into());
        }
        if self.platform == Platform::Mac && lines[0] != "Darwin" {
            return Err("MacOSDriver 需要 macOS Target".into());
        }
        let facts = crate::capability::Facts::parse(&lines, self.kind == "serial");
        let strategies = crate::capability::resolve(&facts);
        let tools = facts.tools.clone();
        let info = DeviceInfo {
            home,
            os: if self.platform == Platform::Mac {
                "macOS".into()
            } else {
                lines[0].into()
            },
            kernel: lines[1].into(),
            arch: lines[2].into(),
            user: lines[3].into(),
            hostname: lines[4].into(),
            processes: self.platform == Platform::Mac || lines.contains(&"cap:proc"),
            writable: ["cat", "wc", "mv", "rm"]
                .iter()
                .all(|c| tools.iter().any(|s| s == c))
                && strategies["files.write"].supported(),
            terminal: self.kind != "local",
            driver: if self.platform == Platform::Mac {
                "macos".into()
            } else {
                "linux".into()
            },
            process_memory: if self.platform == Platform::Mac {
                "rss".into()
            } else {
                "vm".into()
            },
            kind: self.kind.clone(),
            tools,
            strategies,
            facts,
        };
        *self.info.write().map_err(|_| "裝置資訊鎖錯誤")? = Some(info.clone());
        Ok(info)
    }
    fn list(&self, value: &str) -> Result<Value> {
        let path = absolute_path(value)?;
        let script = format!(
            r#"cd {} || exit; [ -r . ] && [ -x . ] || {{ printf '無權讀取目錄' >&2; exit 1; }}; for f in ./* ./.[!.]* ./..?*; do [ -e "$f" ] || [ -L "$f" ] || continue; t=file; if [ -L "$f" ]; then t=link; elif [ -d "$f" ]; then t=directory; elif [ ! -f "$f" ]; then t=special; fi; printf '%s\000%s\000' "$t" "${{f#./}}"; done"#,
            quote(&path)
        );
        let text = utf8(self.checked(&script, ExecOptions::default())?)?;
        let mut entries = Vec::new();
        if !text.is_empty() {
            if !text.ends_with('\0') {
                return Err("目錄格式無效".into());
            }
            let fields: Vec<&str> = text[..text.len() - 1].split('\0').collect();
            if !fields.len().is_multiple_of(2) {
                return Err("目錄格式無效".into());
            }
            for item in fields.chunks(2) {
                if !["file", "directory", "link", "special"].contains(&item[0])
                    || item[1].is_empty()
                    || item[1].contains('/')
                {
                    return Err("目錄格式無效".into());
                }
                entries.push(json!({"name":item[1], "type":item[0], "path":join(&path,item[1]), "hidden":item[1].starts_with('.')}));
            }
        }
        entries.sort_by(|a, b| {
            (b["type"] == "directory")
                .cmp(&(a["type"] == "directory"))
                .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
        });
        Ok(json!({"path":path,"entries":entries,"fetchedAt":now()}))
    }
    pub(crate) fn read_file(&self, value: &str) -> Result<Value> {
        let path = absolute_path(value)?;
        let p = quote(&path);
        let take = if self.plan("files.read")?.method == "head" {
            format!("head -c {} {p}", MAX_FILE + 1)
        } else {
            format!(
                "n=$(wc -c < {p}) || exit; [ \"$((n+0))\" -le {MAX_FILE} ] || {{ printf '文字編輯器上限為 1 MiB' >&2; exit 1; }}; cat {p}"
            )
        };
        let data = self.checked(
            &format!("{}{take}", fail_unless(&regular_file(&p), NOT_REGULAR)),
            ExecOptions {
                max_bytes: MAX_FILE + 8192,
                ..Default::default()
            },
        )?;
        if data.len() > MAX_FILE {
            return Err("文字編輯器上限為 1 MiB".into());
        }
        if data.contains(&0) {
            return Err("二進位檔案無法編輯，請下載".into());
        }
        let bytes = data.len();
        let v = version(&data);
        let content = utf8(data)?;
        Ok(json!({"path":path,"content":content,"version":v,"bytes":bytes}))
    }
    fn save(&self, input: Value) -> Result<Value> {
        #[derive(Deserialize)]
        struct Save {
            path: String,
            content: String,
            version: String,
        }
        // Internal (history restores): see `parents_guard`.
        let parents = input["parents"].clone();
        let save: Save =
            serde_json::from_value(input).map_err(|_| "INVALID_REQUEST: 儲存參數無效")?;
        let writable = self
            .info
            .read()
            .map_err(|_| "裝置鎖錯誤")?
            .as_ref()
            .is_some_and(|i| i.writable);
        if !writable {
            return Err("此連線不支援文字儲存".into());
        }
        if save.content.len() > MAX_FILE
            || save.content.contains('\0')
            || save.version.len() != 64
            || !save.version.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("INVALID_REQUEST: 文字內容或版本無效".into());
        }
        let path = absolute_path(&save.path)?;
        let p = quote(&path);
        // Every command below that writes (the copy, the save, the removal of
        // the copy) re-tests the directories above the path first, before
        // it creates or removes anything next to it.
        let parents = self.parents_guard(&path, &parents)?;
        let staging = || {
            join(
                parent(&path),
                &format!(".shell-projection-{}", uuid::Uuid::new_v4().simple()),
            )
        };
        // The content the version was read from is re-tested in the moving
        // command below, so an edit made while the new content is uploaded is
        // not overwritten. The device repeats that comparison itself: with
        // `sha256sum` against the version, with `md5sum` against the MD5 of
        // the bytes read, and with neither against a copy it took before the
        // version was read (`cmp -s`, or else the same size and the same
        // text; the files saved here hold no NUL byte). A read that fails is
        // reported as such, not as a change. Metadata is never enough: an
        // in-place edit can keep the size, the inode and the second.
        let facts = self.facts()?;
        let temp = staging();
        let t = quote(&temp);
        // The staged file gets the original's mode after its content is
        // written (see `mode_command`). `cp -p` first also keeps the owner
        // and group where the login may (root); the copy is then made
        // writable for the write. Without chmod, `cp -p` alone remains.
        let cp = self.plan("files.write")?.method == "cp";
        let (before, after) = if facts.has("chmod") {
            let stat = self.stat_file(&json!(path))?;
            let mode = stat["mode"]
                .as_str()
                .and_then(crate::file_ops::canonical_mode)
                .and_then(|m| u32::from_str_radix(&m, 8).ok())
                .ok_or("無法取得檔案權限")?;
            let owner = |key: &str| stat[key].as_str().unwrap_or("?").to_owned();
            (
                if cp {
                    format!("cp -p {p} {t}; chmod u+w {t}; ")
                } else {
                    String::new()
                },
                mode_command(mode, &owner("uid"), &owner("gid"), &t),
            )
        } else {
            (format!("cp -p {p} {t}; "), String::new())
        };
        let snapshot = (!facts.has("sha256sum") && !facts.has("md5sum")).then(staging);
        let read = match &snapshot {
            Some(copy) => {
                let o = quote(copy);
                // The copy holds at most one byte more than the editor
                // opens, so a file that grew after its size was read is
                // refused without filling the device's file system: `head
                // -c`, else `dd` (one more 1 KiB block), else `cat` under
                // `ulimit -f 2049` (at least 1 MiB + 1 byte whether the
                // shell counts 512- or 1024-byte blocks, at most 2 MiB +
                // 1 KiB).
                let (take, unbounded) = if facts.has("head") && facts.head_c {
                    (
                        format!("head -c {} {p} 2>/dev/null > {o}", MAX_FILE + 1),
                        "",
                    )
                } else if facts.has("dd") {
                    (
                        format!(
                            "dd if={p} bs=1024 count={} 2>/dev/null > {o}",
                            MAX_FILE / 1024 + 1
                        ),
                        "",
                    )
                } else {
                    (
                        format!(
                            "(ulimit -f 2049 2>/dev/null || exit 125; exec cat {p} 2>/dev/null) > {o}"
                        ),
                        "[ \"$r\" != 125 ] || ",
                    )
                };
                let taken = self
                    .checked(
                        &format!(
                            "set -e; {parents}{}[ ! -e {o} ]; (umask 077; set -C; : > {o}); trap {} 0; r=0; {take} || r=$?; {}n=$(wc -c < {o}); {}{}trap - 0",
                            fail_unless(&regular_file(&p), NOT_REGULAR),
                            quote(&format!("rm -f {o}")),
                            if unbounded.is_empty() {
                                String::new()
                            } else {
                                format!("{unbounded}{{ printf '%s' {} >&2; exit 1; }}; ", quote(SAVE_UNBOUNDED))
                            },
                            fail_unless(&format!("[ \"$((n+0))\" -le {MAX_FILE} ]"), TOO_LARGE),
                            fail_unless("[ \"$r\" = 0 ]", SAVE_UNREADABLE),
                        ),
                        ExecOptions::default(),
                    )
                    .and_then(|_| self.read_file(copy));
                if taken.is_err() {
                    let _ = self.checked(&format!("{parents}rm -f {o}"), ExecOptions::default());
                }
                taken?
            }
            None => self.read_file(&path)?,
        };
        // From here the snapshot is removed by the save command (on every
        // exit), or here when the save does not start.
        if read["version"] != save.version {
            if let Some(copy) = &snapshot {
                let _ = self.checked(
                    &format!("{parents}rm -f {}", quote(copy)),
                    ExecOptions::default(),
                );
            }
            return Err(SAVE_CONFLICT.into());
        }
        let (same, early, cleanup, done) = match &snapshot {
            Some(copy) => {
                let o = quote(copy);
                // `c`: 0 the same, 1 different, 2 a read failed. `cmp -s`
                // where the device has it; otherwise the sizes, then the
                // text of both (no NUL byte; `x` keeps trailing newlines),
                // each read's status checked.
                (
                    format!(
                        "c=0; if command -v cmp >/dev/null 2>&1; then cmp -s {p} {o} 2>/dev/null || c=$?; else s=$(wc -c 2>/dev/null < {p}) || c=2; z=$(wc -c 2>/dev/null < {o}) || c=2; if [ \"$c\" = 0 ] && [ \"$((s+0))\" -ne \"$((z+0))\" ]; then c=1; fi; if [ \"$c\" = 0 ]; then a=$(cat {p} 2>/dev/null && printf x) || c=2; b=$(cat {o} 2>/dev/null && printf x) || c=2; if [ \"$c\" = 0 ] && [ \"$a\" != \"$b\" ]; then c=1; fi; fi; fi; {}{}",
                        fail_unless("[ \"$c\" != 1 ]", SAVE_CONFLICT),
                        fail_unless("[ \"$c\" = 0 ]", SAVE_UNREADABLE),
                    ),
                    format!("trap {} 0; ", quote(&format!("rm -f {o}"))),
                    format!("rm -f {t} {o}"),
                    format!("rm -f {o} || :; "),
                )
            }
            None if facts.has("sha256sum") => (
                digest_test("sha256sum", &p, &save.version.to_ascii_lowercase()),
                String::new(),
                format!("rm -f {t}"),
                String::new(),
            ),
            None => {
                // `read` holds exactly the bytes whose SHA-256 is the version.
                let content = read["content"].as_str().unwrap_or_default();
                let md5 = format!("{:x}", md5::Md5::digest(content.as_bytes()));
                (
                    digest_test("md5sum", &p, &md5),
                    String::new(),
                    format!("rm -f {t}"),
                    String::new(),
                )
            }
        };
        let guard = if snapshot.is_some() {
            format!("{}{same}", fail_unless(&regular_file(&p), SAVE_CONFLICT))
        } else {
            fail_unless(&format!("{} && {same}", regular_file(&p)), SAVE_CONFLICT)
        };
        // `parents` runs before the trap that removes the copy is set: when
        // it fails, nothing next to the path is touched, not even that copy
        // (which then stays in the directory that was replaced).
        let script = format!(
            "set -e; {parents}{early}{}; [ ! -e {t} ]; (umask 077; set -C; : > {t}); trap {} 0; {before}cat > {t}; n=$(wc -c < {t}); [ \"$n\" -eq {} ]; {after}{guard}mv -f {t} {p}; {done}trap - 0",
            regular_file(&p),
            quote(&cleanup),
            save.content.len()
        );
        self.checked(
            &script,
            ExecOptions {
                input: save.content.as_bytes().to_vec(),
                timeout: Duration::from_secs(30),
                ..Default::default()
            },
        )?;
        let result = self.read_file(&path)?;
        if result["version"] != version(save.content.as_bytes()) {
            return Err("寫入後驗證不一致，請重新讀取".into());
        }
        Ok(result)
    }
    fn processes(&self) -> Result<Value> {
        let script = if self.platform == Platform::Mac {
            "LC_ALL=C /bin/ps -axww -o pid= -o ppid= -o stat= -o rss= -o lstart= -o comm="
        } else {
            "[ -r /proc/self/stat ] || { printf 'Target 未提供 /proc' >&2; exit 1; }; for d in /proc/[0-9]*; do [ -r \"$d/stat\" ] || continue; cat \"$d/stat\" 2>/dev/null && printf '\\000'; done; :"
        };
        let output = utf8(self.checked(script, ExecOptions::default())?)?;
        let rows = if self.platform == Platform::Mac {
            parse_macos_processes(&output)
        } else {
            parse_linux_processes(&output)
        };
        Ok(
            json!({"rows":rows,"fetchedAt":now(),"memory":if self.platform == Platform::Mac { "rss" } else { "vm" }}),
        )
    }
    fn terminate(&self, input: Value) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Proc {
            pid: u32,
            start_time: String,
        }
        let proc: Proc = serde_json::from_value(input).map_err(|_| "程序識別資訊無效")?;
        if proc.pid < 2
            || proc.start_time.is_empty()
            || proc.start_time.len() > 8192
            || proc.start_time.contains('\0')
        {
            return Err("程序識別資訊無效".into());
        }
        if self.kind == "local" && proc.pid == std::process::id() {
            return Err("不能終止桌面主程序".into());
        }
        #[cfg(unix)]
        if self.kind == "local" && proc.pid == unsafe { libc::getppid() } as u32 {
            return Err("不能終止桌面父程序".into());
        }
        let pid = proc.pid;
        let stamp = quote(&proc.start_time);
        let script = if self.platform == Platform::Mac {
            format!(
                "s=$(LC_ALL=C /bin/ps -ww -p {pid} -o lstart= -o comm=) || exit; s=$(printf '%s' \"$s\" | /usr/bin/awk '{{$1=$1; print}}'); [ \"$s\" = {stamp} ] || {{ printf '程序已變更，請刷新清單' >&2; exit 1; }}; /bin/kill -TERM {pid}"
            )
        } else {
            if !proc.start_time.bytes().all(|b| b.is_ascii_digit()) {
                return Err("程序識別資訊無效".into());
            }
            format!(
                "s=$(cat /proc/{pid}/stat) || exit; s=${{s##*) }}; set -- $s; shift 19; [ \"$1\" = {stamp} ] || {{ printf '程序已變更，請刷新清單' >&2; exit 1; }}; kill -TERM {pid}"
            )
        };
        self.checked(&script, ExecOptions::default())?;
        Ok(Value::Null)
    }
}
impl ReadTarget for ShellTarget {
    fn read(&self, operation: ReadOperation, input: Value) -> Result<ReadOutput> {
        let result = match operation {
            ReadOperation::Info => {
                serde_json::to_value(self.probe()?).map_err(|e| e.to_string())?
            }
            ReadOperation::Search => self.search_files(input)?,
            ReadOperation::Stat => self.stat_file(&input)?,
            ReadOperation::Chunk => return Ok(ReadOutput::Bytes(self.read_chunk(input)?)),
            ReadOperation::List => self.list(string_input(&input)?)?,
            ReadOperation::Read => self.read_file(string_input(&input)?)?,
            ReadOperation::Processes => self.processes()?,
            ReadOperation::Download => {
                let path = quote(&absolute_path(string_input(&input)?)?);
                let take = if self.plan("files.download")?.method == "head" {
                    "head -c 16777217"
                } else {
                    "cat"
                };
                let bytes = self.checked(
                    &format!("{} || exit 1; {take} {path}", regular_file(&path)),
                    ExecOptions {
                        max_bytes: 16777216,
                        timeout: Duration::from_secs(60),
                        ..Default::default()
                    },
                )?;
                return Ok(ReadOutput::Bytes(bytes));
            }
        };
        Ok(ReadOutput::Json(result))
    }
}
impl WriteTarget for ShellTarget {
    fn mkdir_private(&self, path: &str) -> Result<()> {
        let path = quote(&absolute_path(path)?);
        self.checked(&format!("umask 077; mkdir {path}"), ExecOptions::default())?;
        Ok(())
    }
    fn write(&self, operation: WriteOperation, input: Value) -> Result<Value> {
        match operation {
            WriteOperation::Create => self.create_file(input),
            WriteOperation::Chmod => self.chmod_file(input),
            WriteOperation::Append => self.append_chunk(input),
            WriteOperation::Install => self.install_file(input),
            WriteOperation::Save => self.save(input),
            WriteOperation::Terminate => self.terminate(input),
            WriteOperation::Mkdir => {
                let path = quote(&absolute_path(string_input(&input)?)?);
                self.checked(&format!("mkdir {path}"), ExecOptions::default())?;
                Ok(Value::Null)
            }
            WriteOperation::Rename => {
                let from = absolute_path(string_input(&input["from"])?)?;
                let to = absolute_path(string_input(&input["to"])?)?;
                if from == "/" || to == "/" || from == to {
                    return Err("無效的重新命名".into());
                }
                let f = quote(&from);
                let t = quote(&to);
                self.checked(&format!("[ ! -e {t} ] && [ ! -L {t} ] || {{ printf '目的路徑已存在' >&2; exit 1; }}; mv {f} {t}"),ExecOptions::default())?;
                Ok(Value::Null)
            }
            WriteOperation::Remove => {
                let path = absolute_path(string_input(&input["path"])?)?;
                let home = self
                    .info
                    .read()
                    .map_err(|_| "裝置鎖錯誤")?
                    .as_ref()
                    .map(|i| i.home.clone());
                if path == "/" || Some(&path) == home.as_ref() {
                    return Err("不能刪除根目錄或家目錄".into());
                }
                let directory = input["directory"].as_bool().unwrap_or(false);
                let command = if directory { "rmdir" } else { "rm" };
                // Internal (history restores): see `parents_guard`.
                let parents = self.parents_guard(&path, &input["parents"])?;
                // Optional `expected`: a files.stat signature the file must
                // still have, re-tested by the removing command itself.
                let guard = match &input["expected"] {
                    Value::Null => String::new(),
                    _ if directory => {
                        return Err("INVALID_REQUEST: expected applies to files only".into());
                    }
                    expected => self.unchanged_guard(&path, expected)?,
                };
                self.checked(
                    &format!("{parents}{guard}{command} {}", quote(&path)),
                    ExecOptions::default(),
                )?;
                Ok(Value::Null)
            }
            WriteOperation::Run => {
                let command = string_input(&input["command"])?;
                if command.trim().is_empty() || command.len() > 16000 || command.contains('\0') {
                    return Err("命令無效".into());
                }
                let cwd = quote(&absolute_path(string_input(&input["cwd"])?)?);
                let result = self.transport.exec(
                    &format!("cd {cwd} && (\n{command}\n)"),
                    ExecOptions {
                        timeout: Duration::from_secs(60),
                        max_bytes: 2 * 1024 * 1024,
                        ..Default::default()
                    },
                )?;
                Ok(
                    json!({"stdout":String::from_utf8_lossy(&result.stdout),"stderr":String::from_utf8_lossy(&result.stderr),"code":result.code,"finishedAt":now()}),
                )
            }
        }
    }
}
pub fn parse_macos_processes(text: &str) -> Vec<Value> {
    text.lines().filter_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 { return None; }
        Some(json!({"pid":fields[0].parse::<u32>().ok()?,"ppid":fields[1].parse::<u32>().ok()?,"state":fields[2],"residentBytes":fields[3].parse::<u64>().ok()?.saturating_mul(1024),"startTime":fields[4..].join(" "),"name":fields[9..].join(" ")}))
    }).collect()
}
pub fn parse_linux_processes(text: &str) -> Vec<Value> {
    text.split('\0').filter_map(|line| {
        let (pid, rest) = line.split_once(" (")?; let (name, rest) = rest.rsplit_once(") ")?;
        let f:Vec<&str> = rest.split_whitespace().collect(); if f.len() < 22 {return None;}
        Some(json!({"pid":pid.trim().parse::<u32>().ok()?,"name":name,"state":f[0],"ppid":f[1].parse::<u32>().ok()?,"startTime":f[19],"virtualBytes":f[20].parse::<u64>().ok()?}))
    }).collect()
}
pub struct Driver {
    pub transport: Arc<dyn Transport>,
    pub read: ReadSource,
    pub write: WriteSource,
}
impl Driver {
    pub fn new(transport: Arc<dyn Transport>, platform: Platform, kind: &str) -> Result<Self> {
        let name = if platform == Platform::Mac {
            "macos"
        } else {
            "linux"
        };
        let target = Arc::new(ShellTarget::new(transport.clone(), platform, kind));
        let implementation = Implementation::posix(name, name);
        let read_targets: HashMap<String, Arc<dyn ReadTarget>> =
            HashMap::from([(name.into(), target.clone() as Arc<dyn ReadTarget>)]);
        let write_targets: HashMap<String, Arc<dyn WriteTarget>> =
            HashMap::from([(name.into(), target as Arc<dyn WriteTarget>)]);
        Ok(Self {
            transport,
            read: ReadSource::new(implementation.read, read_targets)?,
            write: WriteSource::new(implementation.write, write_targets)?,
        })
    }
    pub fn macos() -> Result<Self> {
        Self::new(
            Arc::new(LocalTransport::new(silent_events())),
            Platform::Mac,
            "local",
        )
    }
    pub fn disconnect(&self) {
        self.transport.disconnect();
    }
}
impl Drop for Driver {
    fn drop(&mut self) {
        self.transport.disconnect();
    }
}

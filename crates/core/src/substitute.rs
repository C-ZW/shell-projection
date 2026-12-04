//! Executors for substituted operations (see `capability.rs`). Each one
//! produces the same result shape as its native counterpart.
use crate::{
    Result,
    capability::{Facts, Resolution, WALK_DEPTH, parse_ls},
    file_ops::{NATIVE_DIGEST, fail_unless, regular_file},
    target::{ShellTarget, quote},
    transport::ExecOptions,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(crate) const WEAK_OVERWRITE: &str = "UNSUPPORTED_OPERATION: 無法以內容驗證目的檔案是否已變更（裝置缺少雜湊工具且檔案超過 PC 端雜湊上限）；請改用重新命名或略過";

/// Marker for a fallback signature that could not include a content digest.
const METADATA_ONLY: &str = "|metadata";

/// True when `signature` is a token for a regular file without a content
/// digest whose times have whole-second resolution: a fallback token, or a
/// native one whose sub-second parts are all zero (a seconds-resolution
/// filesystem or `stat`). Same-second, same-size in-place edits are
/// invisible to it.
pub(crate) fn weak_signature(signature: &Value) -> bool {
    signature.as_str().is_some_and(|s| {
        if let Some(rest) = s.strip_prefix("file:ls ") {
            return rest.ends_with(METADATA_ONLY);
        }
        // Native: `file:<stat fields>|<mtime>|<ctime>[|sha256:<digest>]`.
        s.strip_prefix("file:").is_some_and(|rest| {
            !rest.contains(NATIVE_DIGEST)
                && rest.split('|').skip(1).all(|time| {
                    time.split_once('.').is_none_or(|(_, fraction)| {
                        fraction
                            .bytes()
                            .take_while(u8::is_ascii_digit)
                            .all(|b| b == b'0')
                    })
                })
        })
    })
}

/// Validate a framed host read (`data N\n<bytes>\nend STATUS M\n`, with the
/// leading `data ` already removed). The bytes count only when `cat`
/// succeeded and the size before, the bytes read, the size after and the
/// `ls` size all agree.
fn framed_content(data: &[u8], ls_size: Option<u64>) -> Option<&[u8]> {
    let (n, rest) = split_line(data)?;
    let n: usize = std::str::from_utf8(n).ok()?.parse().ok()?;
    let at = rest.windows(5).rposition(|w| w == b"\nend ")?;
    let (content, trailer) = rest.split_at(at);
    let trailer = std::str::from_utf8(&trailer[5..])
        .ok()?
        .strip_suffix('\n')?;
    let (status, after) = trailer.split_once(' ')?;
    let after: i64 = after.parse().ok()?;
    (status == "0"
        && content.len() == n
        && after == n as i64
        && ls_size.is_none_or(|s| s == n as u64))
    .then_some(content)
}

fn split_line(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = data.iter().position(|b| *b == b'\n')?;
    Some((&data[..n], &data[n + 1..]))
}

impl ShellTarget {
    /// `stat` substitute: one path per command; `ls -lnd[i]` supplies mode,
    /// links, owner and size; shell tests supply the type; `date -r` the mtime
    /// when it was proven to work. Only a `strong` stat reads file content
    /// (device digest, or PC-side SHA-256 within the budget); a plain stat of
    /// a regular file has a metadata-only signature, which never permits an
    /// overwrite.
    pub(crate) fn stat_ls(
        &self,
        path: &str,
        facts: &Facts,
        hash: &Resolution,
        strong: bool,
    ) -> Result<Value> {
        let host = strong && hash.method == "host";
        match self.stat_ls_once(path, facts, hash, strong, host) {
            // E.g. the file grew past the output limit while it was read:
            // keep the metadata and drop the digest instead of failing.
            Err(error) if host => self
                .stat_ls_once(path, facts, hash, false, false)
                .map_err(|_| error),
            other => other,
        }
    }
    fn stat_ls_once(
        &self,
        path: &str,
        facts: &Facts,
        hash: &Resolution,
        strong: bool,
        host: bool,
    ) -> Result<Value> {
        let p = quote(path);
        let ls = facts.ls_command();
        // GNU/BusyBox `date -r` follows symlinks, so links keep an unknown mtime.
        let mtime = if facts.date_r {
            format!(
                "if [ \"$t\" != link ]; then date -r {p} +%s 2>/dev/null || printf '?\\n'; else printf '?\\n'; fi"
            )
        } else {
            "printf '?\\n'".into()
        };
        let readable_file = format!("[ \"$t\" = file ] && [ -r {p} ]");
        let digest = match hash.method.as_str() {
            tool @ ("sha256sum" | "md5sum") if strong => {
                format!(
                    "if {readable_file}; then {tool} < {p} || printf -- '-\\n'; else printf -- '-\\n'; fi"
                )
            }
            _ => "printf -- '-\\n'".into(),
        };
        let budget = crate::capability::host_hash_budget(facts.serial);
        // Framed host read: size before, the bytes, cat's exit status and the
        // size after. Any failure or mismatch leaves a metadata-only signature.
        let rest = if host {
            format!(
                "if {readable_file}; then n=$(wc -c < {p}) && n=$((n+0)) && [ \"$n\" -le {budget} ] && {{ printf 'data %s\\n' \"$n\"; cat {p}; s=$?; m=$(wc -c < {p}) || m=-1; printf '\\nend %s %s\\n' \"$s\" \"$((m+0))\"; }}; fi; "
            )
        } else {
            String::new()
        };
        let link = if facts.has("readlink") {
            format!("if [ \"$t\" = link ]; then printf 'link\\n'; readlink {p}; fi; ")
        } else {
            String::new()
        };
        let script = format!(
            "if [ ! -e {p} ] && [ ! -L {p} ]; then printf absent; exit 0; fi; t=special; if [ -L {p} ]; then t=link; elif [ -d {p} ]; then t=directory; elif [ -f {p} ]; then t=file; fi; printf '%s\\n' \"$t\"; LC_ALL=C command {ls} {p} | {{ IFS= read -r l; printf '%s\\n' \"$l\"; }}; {mtime}; {digest}; {rest}{link}:"
        );
        let output = self.checked(
            &script,
            ExecOptions {
                max_bytes: if host { budget + 64 * 1024 } else { 64 * 1024 },
                ..Default::default()
            },
        )?;
        if output == b"absent" {
            return Ok(json!({"path":path,"exists":false}));
        }
        let bad = || "ls 輸出格式不支援".to_string();
        let (kind, rest) = split_line(&output).ok_or_else(bad)?;
        let (line, rest) = split_line(rest).ok_or_else(bad)?;
        let (mtime, rest) = split_line(rest).ok_or_else(bad)?;
        let (digest, rest) = split_line(rest).ok_or_else(bad)?;
        let kind = std::str::from_utf8(kind).map_err(|_| bad())?;
        if !["file", "directory", "link", "special"].contains(&kind) {
            return Err(bad());
        }
        let line = String::from_utf8_lossy(line);
        let ls = parse_ls(&line, facts.ls_with_inode()).ok_or_else(bad)?;
        let mtime = std::str::from_utf8(mtime)
            .ok()
            .filter(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()));
        let device_digest = std::str::from_utf8(digest)
            .ok()
            .and_then(|d| d.split_whitespace().next())
            .filter(|d| d.len() >= 32 && d.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned);
        let mut sha256 = device_digest.clone().filter(|_| hash.method == "sha256sum");
        let mut content_digest = device_digest.map(|d| format!("{}:{d}", hash.method));
        let mut link = None;
        if let Some(data) = rest.strip_prefix(b"data ") {
            if let Some(bytes) = framed_content(data, ls.size) {
                let digest = format!("{:x}", Sha256::digest(bytes));
                content_digest = Some(format!("sha256:{digest}"));
                sha256 = Some(digest);
            }
        } else if let Some(target) = rest.strip_prefix(b"link\n") {
            let target = target.strip_suffix(b"\n").unwrap_or(target);
            content_digest = Some(format!("target:{:x}", Sha256::digest(target)));
            link = Some(String::from_utf8_lossy(target).into_owned());
        }
        // `ls -ln` prints sizes in bytes; devices show major/minor instead (None).
        let size = ls.size;
        let signature = format!(
            "{kind}:ls {} {:o} {} {} {} {} {}|{}",
            ls.inode.as_deref().unwrap_or("?"),
            ls.mode,
            ls.links,
            ls.uid,
            ls.gid,
            size.map_or("?".into(), |s| s.to_string()),
            mtime.unwrap_or("?"),
            content_digest.as_deref().unwrap_or(&METADATA_ONLY[1..])
        );
        let signature_precision = match (kind, &content_digest) {
            ("file" | "link", Some(_)) => "content",
            _ => "metadata",
        };
        let mut result = json!({
            "path": path, "exists": true, "type": kind, "mode": format!("{:03o}", ls.mode),
            "uid": ls.uid, "gid": ls.gid, "signature": signature,
            "strategy": if hash.strategy == crate::capability::Strategy::HostEmulated { "hostEmulated" } else { "shellFallback" },
            "precision": {
                "modified": if mtime.is_some() { "seconds" } else { "unknown" },
                "signature": signature_precision,
                "size": if size.is_some() { "exact" } else { "unknown" },
                "link": if kind != "link" || link.is_some() { "exact" } else { "unknown" },
            },
        });
        if let Some(size) = size {
            result["size"] = json!(size);
        }
        if let Some(mtime) = mtime {
            result["modified"] = json!(mtime);
        }
        if let (Some(sha256), "file") = (sha256, kind) {
            result["sha256"] = json!(sha256);
        }
        if kind != "link" {
            result["link"] = json!("");
        } else if let Some(link) = link {
            result["link"] = json!(link);
        }
        Ok(result)
    }

    /// `dd` substitute for one 256 KiB block.
    pub(crate) fn chunk_tail_head(&self, path: &str, index: u64) -> Result<Vec<u8>> {
        let chunk = crate::file_ops::CHUNK as u64;
        let p = quote(path);
        self.checked(
            &format!(
                "{} || exit 1; tail -c +{} {p} | head -c {chunk}",
                regular_file(&p),
                index * chunk + 1
            ),
            ExecOptions {
                max_bytes: chunk as usize + 1024,
                ..Default::default()
            },
        )
    }
}

/// Marker records in a walk's NUL-delimited output. Real records start with
/// `./`, so they cannot collide. `!depth`: a directory at the depth limit was
/// not entered. `!limit`: the result count or byte limit stopped the walk.
pub(crate) const WALK_DEPTH_MARKER: &str = "!depth";
pub(crate) const WALK_LIMIT_MARKER: &str = "!limit";
/// Bytes of hit records a walk may print (the exec limit is 2 MiB).
const WALK_HIT_BYTES: usize = 1536 * 1024;
/// Printed (to stderr) when a search root is missing, not a directory or a
/// symbolic link; the search fails with it instead of finding nothing.
pub(crate) const SEARCH_ROOT: &str =
    "INVALID_REQUEST: 搜尋位置必須是現有的一般資料夾（不跟隨符號連結）";
/// Shell guard (command prefix) for a search root, see [`SEARCH_ROOT`].
pub(crate) fn root_guard(r: &str) -> String {
    fail_unless(&format!("[ -d {r} ] && [ ! -L {r} ]"), SEARCH_ROOT)
}

/// Recursive listing with shell globs only: no `find`, no symlink traversal,
/// bounded depth, NUL-delimited `./relative` paths. `body` runs once per entry
/// with `$f` set and may call `hit` to emit `$f`. At most 2000 hits (and
/// [`WALK_HIT_BYTES`]) are printed; whenever a limit cuts the walk a marker
/// record is printed so the result can be marked truncated.
///
/// Recursion state is safe without `local`: the depth lives in the
/// function's own positional parameters, the loop list is expanded before
/// the loop starts, and `$f` is not read after the recursive call returns.
pub(crate) fn walk_command(root: &str, recursive: bool, body: &str) -> String {
    let r = quote(root);
    let depth = if recursive { WALK_DEPTH } else { 1 };
    let at_limit = if recursive {
        format!("elif [ \"$d\" = 0 ]; then d=1; printf '%s\\000' '{WALK_DEPTH_MARKER}'; ")
    } else {
        String::new()
    };
    let guard = root_guard(&r);
    format!(
        "{guard}cd {r} || exit; c=0; b=0; d=0; hit() {{ c=$((c+1)); b=$((b+${{#f}}+1)); if [ \"$c\" -gt 2000 ] || [ \"$b\" -gt {WALK_HIT_BYTES} ]; then printf '%s\\000' '{WALK_LIMIT_MARKER}'; exit 0; fi; printf '%s\\000' \"$f\"; }}; \
walk() {{ for f in \"$1\"/* \"$1\"/.[!.]* \"$1\"/..?*; do [ -e \"$f\" ] || [ -L \"$f\" ] || continue; {body}; \
if [ -d \"$f\" ] && [ ! -L \"$f\" ]; then if [ \"$2\" -gt 1 ]; then if [ -r \"$f\" ] && [ -x \"$f\" ]; then walk \"$f\" $(($2-1)); else printf 'permission denied: %s\\n' \"$f\" >&2; fi; {at_limit}fi; fi; done; }}; walk . {depth}"
    )
}

pub(crate) fn name_body(query: &str) -> String {
    // A quoted word inside a case pattern matches literally.
    format!("case \"${{f##*/}}\" in *{}*) hit;; esac", quote(query))
}
pub(crate) fn grep_body(query: &str) -> String {
    format!(
        "if [ -f \"$f\" ] && [ ! -L \"$f\" ] && grep -F -q -e {} \"$f\"; then hit; fi",
        quote(query)
    )
}

pub(crate) struct HostSearch {
    pub matches: Vec<String>,
    pub scanned: u64,
    pub skipped_large: u64,
    pub skipped_unreadable: u64,
    /// Files that did not fit the remaining byte budget.
    pub skipped_budget: u64,
    /// A walk limit (depth, record bytes) left part of the tree unvisited.
    pub walk_cut: bool,
    pub exhausted: bool,
    pub changed: bool,
    pub stderr: String,
    pub code: i32,
}

impl ShellTarget {
    /// Content search without `grep`: regular files are pulled under an
    /// explicit byte budget and searched on the PC. Returns partial results
    /// (with `exhausted`) when the budget runs out; never pulls unbounded trees.
    pub(crate) fn host_content_search(
        &self,
        root: &str,
        query: &str,
        recursive: bool,
        budget: usize,
    ) -> Result<HostSearch> {
        let per_file = budget.min(crate::target::MAX_FILE);
        let body = format!(
            "if [ -f \"$f\" ] && [ ! -L \"$f\" ]; then if [ ! -r \"$f\" ]; then skip U; else s=$(wc -c < \"$f\") || s=-1; s=$((s+0)); \
if [ \"$s\" -lt 0 ]; then skip U; elif [ \"$s\" -gt {per_file} ]; then skip B; \
elif [ $((u+s)) -gt {budget} ]; then skip T; \
else record 32; u=$((u+s)); printf 'F%s\\000%s\\n' \"$f\" \"$s\"; cat \"$f\"; e=$(wc -c < \"$f\"); printf '\\n%s\\n' \"$((e+0))\"; fi; fi; fi"
        );
        // Every record but the pulled content itself (bounded by `budget`)
        // counts toward the walk's byte limit, so a huge tree cannot overflow
        // the output: `record N` adds a record of `$f` plus N bytes of
        // framing; `skip TAG` reports a file that is not pulled.
        let command = format!(
            "u=0; record() {{ b=$((b+${{#f}}+$1)); if [ \"$b\" -gt {WALK_HIT_BYTES} ]; then printf '%s\\000' '{WALK_LIMIT_MARKER}'; exit 0; fi; }}; skip() {{ record 2; printf '%s%s\\000' \"$1\" \"$f\"; }}; {}",
            walk_command(root, recursive, &body)
        );
        let result = self.transport.exec(
            &command,
            ExecOptions {
                timeout: std::time::Duration::from_secs(if self.kind == "serial" {
                    60
                } else {
                    30
                }),
                max_bytes: budget + 2 * 1024 * 1024,
                ..Default::default()
            },
        )?;
        let mut search = HostSearch {
            matches: Vec::new(),
            scanned: 0,
            skipped_large: 0,
            skipped_unreadable: 0,
            skipped_budget: 0,
            walk_cut: false,
            exhausted: false,
            changed: false,
            stderr: String::from_utf8_lossy(&result.stderr).into_owned(),
            code: result.code,
        };
        let needle = query.as_bytes();
        let mut data = result.stdout.as_slice();
        while let Some((&tag, rest)) = data.split_first() {
            let Some(end) = rest.iter().position(|b| *b == 0) else {
                search.changed = true;
                break;
            };
            let name = &rest[..end];
            data = &rest[end + 1..];
            match tag {
                // Does not fit the remaining budget: skipped, later (smaller)
                // files are still searched.
                b'T' => {
                    search.exhausted = true;
                    search.skipped_budget += 1;
                }
                b'!' => search.walk_cut = true,
                // Named in the warning like the walk's unreadable folders.
                b'U' => {
                    search.skipped_unreadable += 1;
                    search.stderr.push_str(&format!(
                        "permission denied: {}\n",
                        String::from_utf8_lossy(name)
                    ));
                }
                b'B' => search.skipped_large += 1,
                b'F' => {
                    let parsed = (|| {
                        let (size, rest) = split_line(data)?;
                        let size: usize = std::str::from_utf8(size).ok()?.parse().ok()?;
                        let content = rest.get(..size)?;
                        let rest = rest[size..].strip_prefix(b"\n")?;
                        let (after, rest) = split_line(rest)?;
                        (std::str::from_utf8(after).ok()? == size.to_string())
                            .then_some((content, rest))
                    })();
                    // A file that changed between the size check and `cat` breaks
                    // the frame; stop rather than attribute bytes to the wrong file.
                    let Some((content, rest)) = parsed else {
                        search.changed = true;
                        break;
                    };
                    data = rest;
                    search.scanned += content.len() as u64;
                    if content.windows(needle.len()).any(|w| w == needle) {
                        let name = String::from_utf8(name.to_vec())
                            .map_err(|_| "結果包含無法顯示的檔名")?;
                        search.matches.push(name);
                        if search.matches.len() > 2000 {
                            break;
                        }
                    }
                }
                _ => {
                    search.changed = true;
                    break;
                }
            }
        }
        Ok(search)
    }
}

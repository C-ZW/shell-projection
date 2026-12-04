//! Transfer orchestration over typed sources. No GUI or transport-specific routing.
use crate::{
    Result,
    file_ops::CHUNK,
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, absolute_path, quote},
    transport::ExecOptions,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransferOptions {
    pub paths: Vec<String>,
    pub directory: String,
    pub conflict: String,
    #[serde(default)]
    pub cut: bool,
}
/// A cut root whose copy an earlier job installed (its `copied` progress
/// event names both) but whose source it did not finish removing.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingRemoval {
    pub path: String,
    pub target: String,
}
/// Transfers compare signatures to detect conflicts and source changes, so
/// they ask for content-strength signatures.
fn stat(driver: &Driver, path: &str) -> Result<Value> {
    driver
        .read
        .invoke(R::Stat, json!({"path":path,"strong":true}))?
        .json()
}
fn chmod(driver: &Driver, path: &str, mode: &str) -> Result<()> {
    // chmod accepts a metadata signature; no content digest is needed.
    let metadata = driver.read.invoke(R::Stat, json!(path))?.json()?;
    driver.write.invoke(
        W::Chmod,
        json!({"path":path,"mode":mode,"signature":metadata["signature"]}),
    )?;
    Ok(())
}
/// The mode a copy gets: the source's whole mode, setuid, setgid and sticky
/// bits included (three octal digits, four with special bits).
fn mode_of(item: &Item) -> Result<String> {
    item.metadata["mode"]
        .as_str()
        .and_then(crate::file_ops::canonical_mode)
        .ok_or_else(|| {
            if item.metadata["type"] == "directory" {
                "資料夾權限無效".into()
            } else {
                "檔案權限無效".into()
            }
        })
}
fn list(driver: &Driver, path: &str) -> Result<Vec<Value>> {
    Ok(driver.read.invoke(R::List, json!(path))?.json()?["entries"]
        .as_array()
        .ok_or("目錄格式無效")?
        .clone())
}
fn path_join(a: &str, b: &str) -> String {
    format!("{}/{}", a.trim_end_matches('/'), b)
}
fn hash(driver: &Driver, path: &str, size: u64, check: &dyn Fn() -> Result<()>) -> Result<String> {
    let mut digest = Sha256::new();
    let mut offset = 0;
    while offset < size {
        check()?;
        let bytes = driver
            .read
            .invoke(R::Chunk, json!({"path":path,"index":offset / CHUNK as u64}))?
            .bytes()?;
        let expected = (size - offset).min(CHUNK as u64) as usize;
        if bytes.len() != expected {
            return Err("CONFLICT: 來源大小已變更".into());
        }
        digest.update(&bytes);
        offset += bytes.len() as u64;
    }
    Ok(format!("{:x}", digest.finalize()))
}
/// Content of a regular file whose stat size is 0. Pseudo files (those under
/// /proc, for example) report 0 whatever they hold, so the size cannot bound
/// the read: `cat` reads to the end, at most 16 MiB. A really empty file
/// costs one empty read.
fn read_unsized(driver: &Driver, path: &str) -> Result<Vec<u8>> {
    driver.read.invoke(R::Download, json!(path))?.bytes()
}
/// SHA-256 of the content of a regular file whose stat size is `size`.
fn content_digest(
    driver: &Driver,
    path: &str,
    size: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<String> {
    if size == 0 {
        check()?;
        Ok(format!("{:x}", Sha256::digest(read_unsized(driver, path)?)))
    } else {
        hash(driver, path, size, check)
    }
}
/// A cut source changed after it was copied (or no longer matches the copy).
const CUT_CHANGED: &str = "CONFLICT: 複製成功，但來源已變更；未完成剪下";
/// The destination is the source itself or lies inside it.
const INTO_SOURCE: &str = "INVALID_REQUEST: 不能貼到原位置或來源的子資料夾";
/// Two items of one batch would land on one destination entry.
const SAME_DESTINATION: &str = "INVALID_REQUEST: 多個來源會貼到同一個目的項目；請改用重新命名";
/// The device could not answer [`inside`].
const PLACE_UNKNOWN: &str = "無法確認目的位置與來源在裝置上是否為同一位置";
/// For each `(inner, outer)` pair: whether, physically on the device,
/// `inner` is the entry `outer` or lies inside it. Entries are compared by
/// device and inode (`test -ef`), walking up from `inner`'s parent folder
/// with `cd -P ..`, so a symbolic link in either path (`/view` -> `/disk`)
/// cannot hide it. Returns the index of the first such pair. One device
/// command; any doubt (no `-ef`, a folder that cannot be entered) is an
/// error, never "not inside".
fn inside(driver: &Driver, pairs: &[(&str, &str)]) -> Result<Option<usize>> {
    if pairs.is_empty() {
        return Ok(None);
    }
    let mut script = String::from(
        "[ / -ef / ] || exit 3; w() { [ \"$1\" -ef \"$3\" ] && return 0; (cd -P \"$2\" 2>/dev/null || exit 3; n=0; while :; do [ . -ef \"$3\" ] && exit 0; [ . -ef / ] && exit 1; n=$((n+1)); [ \"$n\" -le 4096 ] || exit 3; cd -P .. || exit 3; done); }; ",
    );
    for (index, (inner, outer)) in pairs.iter().enumerate() {
        script += &format!(
            "w {} {} {}; r=$?; [ \"$r\" = 3 ] && exit 3; [ \"$r\" = 0 ] && {{ printf {index}; exit 0; }}; ",
            quote(inner),
            quote(crate::target::parent(inner)),
            quote(outer)
        );
    }
    script += "printf none";
    let output = driver.transport.exec(&script, ExecOptions::default())?;
    let text = String::from_utf8_lossy(&output.stdout);
    if output.code != 0 {
        return Err(PLACE_UNKNOWN.into());
    }
    match text.as_ref() {
        "none" => Ok(None),
        index => index
            .parse::<usize>()
            .ok()
            .filter(|i| *i < pairs.len())
            .map(Some)
            .ok_or_else(|| PLACE_UNKNOWN.into()),
    }
}
struct Item {
    path: String,
    relative: String,
    metadata: Value,
    digest: Option<String>,
}
fn verify_source(driver: &Driver, item: &Item, check: &dyn Fn() -> Result<()>) -> Result<()> {
    if stat(driver, &item.path)?["signature"] != item.metadata["signature"] {
        return Err(CUT_CHANGED.into());
    }
    if let Some(expected) = &item.digest {
        let digest = content_digest(
            driver,
            &item.path,
            item.metadata["size"].as_u64().ok_or("檔案大小無效")?,
            check,
        )?;
        if digest != *expected
            || stat(driver, &item.path)?["signature"] != item.metadata["signature"]
        {
            return Err("CONFLICT: 複製成功，但來源內容已變更；保留來源".into());
        }
    }
    Ok(())
}
fn enumerate(driver: &Driver, root: &str, check: &dyn Fn() -> Result<()>) -> Result<Vec<Item>> {
    let mut pending = vec![(root.to_owned(), String::new())];
    let mut items = Vec::new();
    while let Some((path, relative)) = pending.pop() {
        check()?;
        if items.len() >= 10000 {
            return Err("LIMIT_EXCEEDED: 每次傳輸最多 10000 個項目".into());
        }
        let metadata = stat(driver, &path)?;
        if metadata["exists"] != true
            || !matches!(metadata["type"].as_str(), Some("file" | "directory"))
        {
            return Err(format!(
                "UNSUPPORTED_OPERATION: 無法傳輸符號連結或特殊檔案：{path}"
            ));
        }
        if metadata["type"] == "directory" {
            for entry in list(driver, &path)? {
                let name = entry["name"].as_str().ok_or("檔名無效")?;
                pending.push((
                    entry["path"].as_str().ok_or("路徑無效")?.into(),
                    if relative.is_empty() {
                        name.into()
                    } else {
                        path_join(&relative, name)
                    },
                ));
            }
        }
        if metadata["size"].as_u64().unwrap_or(0) > 64 * 1024 * 1024 * 1024 {
            return Err("LIMIT_EXCEEDED: 單檔上限 64 GiB".into());
        }
        items.push(Item {
            path,
            relative,
            metadata,
            digest: None,
        });
    }
    Ok(items)
}
/// Remove the enumerated source tree of a cut, deepest entries first. Every
/// original is verified before anything is deleted. Each file is verified
/// again right before its removal (signature, and content against the copied
/// digest) and removed with its signature as `expected`, so the removing
/// command itself re-tests it: a file replaced after its verification is
/// kept. The re-test and `rm` are still not an atomic compare-and-delete.
/// Directories are removed with `rmdir`, which refuses any directory that is
/// not empty. Their signatures are not re-tested: a directory's signature
/// changes as its children are removed, and an empty directory holds no
/// data. No recursive `rm` is used.
fn remove_source(source: &Driver, items: &[Item], check: &dyn Fn() -> Result<()>) -> Result<()> {
    for item in items {
        check()?;
        verify_source(source, item, check)?;
    }
    for item in items.iter().rev() {
        check()?;
        let file = item.metadata["type"] == "file";
        let mut input = json!({"path":item.path,"directory":!file});
        if file {
            verify_source(source, item, check)?;
            input["expected"] = item.metadata["signature"].clone();
        }
        source.write.invoke(W::Remove, input).map_err(|error| {
            if error.starts_with("CONFLICT") {
                CUT_CHANGED.into()
            } else {
                error
            }
        })?;
    }
    Ok(())
}
/// Finish a cut whose copy of `root` an earlier job installed at `target`:
/// the source is removed only where every entry still matches the copy (same
/// type; files with the same content), so the data stays at `target`. A root
/// that no longer exists was already removed. On one device, a `target` that
/// is physically the root itself (or inside it, or around it) is refused:
/// comparing a source with itself would delete the only copy.
fn finish_removal(
    source: &Driver,
    destination: &Driver,
    root: &str,
    target: &str,
    same_session: bool,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    if stat(source, root)?["exists"] != true {
        return Ok(());
    }
    if same_session && inside(source, &[(target, root), (root, target)])?.is_some() {
        return Err(INTO_SOURCE.into());
    }
    let mut items = enumerate(source, root, check)?;
    for item in &mut items {
        check()?;
        let copy = if item.relative.is_empty() {
            target.to_owned()
        } else {
            path_join(target, &item.relative)
        };
        let installed = stat(destination, &copy)?;
        if installed["exists"] != true || installed["type"] != item.metadata["type"] {
            return Err(CUT_CHANGED.into());
        }
        if item.metadata["type"] != "file" {
            continue;
        }
        let size = item.metadata["size"].as_u64().ok_or("檔案大小無效")?;
        let digest = content_digest(source, &item.path, size, check)?;
        let copy_size = installed["size"].as_u64().ok_or("檔案大小無效")?;
        if content_digest(destination, &copy, copy_size, check)? != digest {
            return Err(CUT_CHANGED.into());
        }
        item.digest = Some(digest);
    }
    remove_source(source, &items, check)
}
pub fn transfer(
    source: &Driver,
    destination: &Driver,
    options: &TransferOptions,
    same_session: bool,
    check: &dyn Fn() -> Result<()>,
    progress: &dyn Fn(Value),
) -> Result<()> {
    transfer_with_pending(
        source,
        destination,
        options,
        &[],
        same_session,
        check,
        progress,
    )
}
/// [`transfer`], first finishing the removal of `pending` cut roots (Retry
/// of a cut whose copies were installed): nothing is copied again for them.
pub fn transfer_with_pending(
    source: &Driver,
    destination: &Driver,
    options: &TransferOptions,
    pending: &[PendingRemoval],
    same_session: bool,
    check: &dyn Fn() -> Result<()>,
    progress: &dyn Fn(Value),
) -> Result<()> {
    if (options.paths.is_empty() && pending.is_empty())
        || options.paths.len() + pending.len() > 256
        || (!pending.is_empty() && !options.cut)
        || !matches!(
            options.conflict.as_str(),
            "skip" | "rename" | "overwrite" | "error"
        )
    {
        return Err("INVALID_REQUEST: 傳輸參數無效".into());
    }
    let directory = absolute_path(&options.directory)?;
    let dir = stat(destination, &directory)?;
    if dir["type"] != "directory" {
        return Err("目的位置必須是一般資料夾（不跟隨符號連結）".into());
    }
    let roots: Vec<_> = options
        .paths
        .iter()
        .map(|p| absolute_path(p))
        .collect::<Result<_>>()?;
    let pending: Vec<(String, String)> = pending
        .iter()
        .map(|p| Ok((absolute_path(&p.path)?, absolute_path(&p.target)?)))
        .collect::<Result<_>>()?;
    let all: Vec<&String> = roots.iter().chain(pending.iter().map(|(p, _)| p)).collect();
    for (i, path) in all.iter().enumerate() {
        if *path == "/"
            || all
                .iter()
                .enumerate()
                .any(|(j, p)| j != i && (path == p || path.starts_with(&format!("{p}/"))))
        {
            return Err("INVALID_REQUEST: 來源不能重複或包含彼此".into());
        }
    }
    for (root, target) in &pending {
        // Comparing a source with itself (or its own subtree) would delete
        // the only copy.
        if same_session
            && (target == root
                || target.starts_with(&format!("{root}/"))
                || root.starts_with(&format!("{target}/")))
        {
            return Err(INTO_SOURCE.into());
        }
    }
    // Resolve every root's destination before anything changes. Each lands in
    // `directory` under its own name; only rename looks for a free name
    // (after the roots before it were installed). Two roots with one name, or
    // a root named like the installed copy of a pending root, would replace
    // or skip one another, so such a batch is refused.
    let names: Vec<(&str, String)> = roots
        .iter()
        .map(|root| {
            let name = root.rsplit('/').next().ok_or("無效的來源")?;
            Ok((name, path_join(&directory, name)))
        })
        .collect::<Result<_>>()?;
    if options.conflict != "rename" {
        let mut taken: Vec<&str> = pending.iter().map(|(_, target)| target.as_str()).collect();
        for (_, target) in &names {
            if taken.contains(&target.as_str()) {
                return Err(SAME_DESTINATION.into());
            }
            taken.push(target);
        }
    }
    if same_session {
        for (root, (_, target)) in roots.iter().zip(&names) {
            if *target == *root || directory == *root || directory.starts_with(&format!("{root}/"))
            {
                return Err(INTO_SOURCE.into());
            }
        }
        // The same, physically: `directory` may reach a source, or a folder
        // inside one, through a symbolic link. The destination entry being
        // the source itself is covered too.
        let pairs: Vec<(&str, &str)> = roots
            .iter()
            .zip(&names)
            .map(|(root, (_, target))| (target.as_str(), root.as_str()))
            .collect();
        if inside(destination, &pairs)?.is_some() {
            return Err(INTO_SOURCE.into());
        }
    }
    // Entries this batch installed (or an earlier job did, for pending roots):
    // never overwritten by a later root, even under another spelling of the
    // name (a case-insensitive file system) or through a symbolic link.
    let mut installed: Vec<String> = pending.iter().map(|(_, target)| target.clone()).collect();
    for (root, target) in pending {
        check()?;
        finish_removal(source, destination, &root, &target, same_session, check)?;
        progress(json!({"completed":root,"target":target}));
    }
    for (root, (name, target)) in roots.iter().zip(names) {
        check()?;
        let root = root.clone();
        let mut target = target;
        let mut existing = stat(destination, &target)?;
        if existing["exists"] == true {
            match options.conflict.as_str() {
                "skip" => {
                    progress(json!({"skipped":root}));
                    continue;
                }
                "rename" => {
                    let mut found = false;
                    for index in 1..=1000 {
                        let candidate = path_join(&directory, &format!("{name} (copy {index})"));
                        let entry = stat(destination, &candidate)?;
                        if entry["exists"] != true {
                            target = candidate;
                            existing = entry;
                            found = true;
                            break;
                        }
                        check()?;
                    }
                    if !found {
                        return Err("無法找到可用名稱".into());
                    }
                }
                "overwrite" if existing["type"] == "file" => {
                    // Fail before copying: install would refuse this token anyway.
                    if crate::substitute::weak_signature(&existing["signature"]) {
                        return Err(crate::substitute::WEAK_OVERWRITE.into());
                    }
                    let pairs: Vec<(&str, &str)> = installed
                        .iter()
                        .map(|copy| (target.as_str(), copy.as_str()))
                        .collect();
                    if inside(destination, &pairs)?.is_some() {
                        return Err(SAME_DESTINATION.into());
                    }
                }
                _ => return Err("CONFLICT: 目的項目已存在；資料夾請選擇重新命名或略過".into()),
            }
        }
        let mut items = enumerate(source, &root, check)?;
        if existing["exists"] == true && items[0].metadata["type"] != "file" {
            return Err("CONFLICT: 不以資料夾覆寫檔案".into());
        }
        let mut total: u64 = items
            .iter()
            .filter(|i| i.metadata["type"] == "file")
            .map(|i| i.metadata["size"].as_u64().unwrap_or(0))
            .sum();
        let stage = path_join(
            &directory,
            &format!(
                ".shell-projection-transfer-{}",
                uuid::Uuid::new_v4().simple()
            ),
        );
        let mut cleanup = Vec::<(String, bool)>::new();
        let mut bytes_done = 0u64;
        let result: Result<()> = (|| {
            for item in &mut items {
                check()?;
                let path = if item.relative.is_empty() {
                    stage.clone()
                } else {
                    path_join(&stage, &item.relative)
                };
                let is_dir = item.metadata["type"] == "directory";
                if is_dir {
                    destination.write.mkdir_private(&path)?;
                } else {
                    destination
                        .write
                        .invoke(W::Create, json!({"path":path,"content":""}))?;
                }
                cleanup.push((path.clone(), is_dir));
                if is_dir {
                    continue;
                }
                let size = item.metadata["size"].as_u64().ok_or("檔案大小無效")?;
                // A stat size of 0 does not prove a file empty (procfs): read
                // such a file to its end and copy what was read.
                let whole = if size == 0 {
                    check()?;
                    let data = read_unsized(source, &item.path)?;
                    total += data.len() as u64;
                    Some(data)
                } else {
                    None
                };
                let length = whole.as_ref().map_or(size, |data| data.len() as u64);
                let mut offset = 0;
                let mut digest = Sha256::new();
                while offset < length {
                    check()?;
                    let data = match &whole {
                        Some(whole) => {
                            let start = offset as usize;
                            whole[start..(start + CHUNK).min(whole.len())].to_vec()
                        }
                        None => {
                            let data = source
                                .read
                                .invoke(
                                    R::Chunk,
                                    json!({"path":item.path,"index":offset / CHUNK as u64}),
                                )?
                                .bytes()?;
                            if data.len() != (size - offset).min(CHUNK as u64) as usize {
                                return Err("CONFLICT: 來源內容已變更".into());
                            }
                            data
                        }
                    };
                    check()?;
                    destination.write.invoke(
                        W::Append,
                        json!({"path":path,"offset":offset,"data":STANDARD.encode(&data)}),
                    )?;
                    digest.update(&data);
                    offset += data.len() as u64;
                    bytes_done += data.len() as u64;
                    progress(
                        json!({"path":item.path,"bytes":bytes_done,"total":total,"phase":"copying"}),
                    );
                }
                let expected = format!("{:x}", digest.finalize());
                progress(
                    json!({"path":item.path,"bytes":bytes_done,"total":total,"phase":"verifying"}),
                );
                // A metadata-only fallback signature cannot see same-second,
                // same-size edits; re-read the source so the copy stays content-verified.
                if stat(source, &item.path)?["signature"] != item.metadata["signature"]
                    || hash(destination, &path, length, check)? != expected
                    || (crate::substitute::weak_signature(&item.metadata["signature"])
                        && content_digest(source, &item.path, size, check)? != expected)
                {
                    return Err("CONFLICT: 傳輸驗證失敗，來源保留".into());
                }
                item.digest = Some(expected);
                chmod(destination, &path, &mode_of(item)?)?;
            }
            // Keep staging directories private and writable while building the tree.
            // Restore children first so restrictive parent modes cannot block traversal.
            // Keep the root at 0700 through installation: some macOS filesystems
            // reject renaming a read-only directory. This also keeps staging private.
            for item in items
                .iter()
                .rev()
                .filter(|item| item.metadata["type"] == "directory" && !item.relative.is_empty())
            {
                check()?;
                let path = path_join(&stage, &item.relative);
                chmod(destination, &path, &mode_of(item)?)?;
            }
            check()?;
            destination.write.invoke(
                W::Install,
                json!({"from":stage,"to":target,"expected":existing["signature"]}),
            )?;
            cleanup.clear();
            installed.push(target.clone());
            if items[0].metadata["type"] == "directory" {
                // Do not cancel between installation and restoring the root mode.
                // If chmod fails, retain both the installed copy and the source.
                chmod(destination, &target, &mode_of(&items[0])?)?;
            }
            progress(json!({"copied":root,"target":target,"phase":"committed"}));
            if options.cut {
                // Checked before copying; checked again before deleting, as
                // the installed copy must not be the source itself.
                if same_session && inside(source, &[(&target, &root)])?.is_some() {
                    return Err(INTO_SOURCE.into());
                }
                remove_source(source, &items, check)?;
            }
            progress(json!({"completed":root,"target":target,"bytes":bytes_done,"total":total}));
            Ok(())
        })();
        // A failed install or cancellation can leave read-only directories behind.
        // Reopen our staged tree from the root down before removing its contents.
        for (path, directory) in &cleanup {
            if *directory {
                let _ = chmod(destination, path, "700");
            }
        }
        let mut remaining = Vec::new();
        for (path, directory) in cleanup.into_iter().rev() {
            if destination
                .write
                .invoke(W::Remove, json!({"path":path,"directory":directory}))
                .is_err()
            {
                remaining.push(path);
            }
        }
        if !remaining.is_empty() {
            return Err(format!(
                "{}；暫存項目未能清除：{}",
                result.err().unwrap_or_else(|| "傳輸清理失敗".into()),
                remaining.join(", ")
            ));
        }
        result?;
    }
    Ok(())
}

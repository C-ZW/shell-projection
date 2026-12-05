//! Transfer orchestration over typed sources. No GUI or transport-specific routing.
use crate::{
    Result,
    file_ops::CHUNK,
    operations::{ReadOperation as R, WriteOperation as W},
    path_identity::{Identity, PathRelation, identities, relation, relations},
    target::{Driver, absolute_path, parent, quote},
    transport::ExecOptions,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use icu_normalizer::DecomposingNormalizer;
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
/// The source's whole mode, setuid, setgid and sticky bits included (three
/// octal digits, four with special bits). See [`apply_mode`] for the mode a
/// copy gets.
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
/// The mode [`apply_mode`] gives the copy `copy` of `item`, and the special
/// bits it drops (see there).
fn intended_mode(item: &Item, copy: &Value) -> Result<(String, u32)> {
    let mode = u32::from_str_radix(&mode_of(item)?, 8).map_err(|_| "檔案權限無效")?;
    let same = |key: &str| copy[key].is_string() && copy[key] == item.metadata[key];
    let mut dropped = 0;
    if !same("uid") {
        dropped |= mode & 0o4000;
    }
    if item.metadata["type"] == "file" && !same("gid") {
        dropped |= mode & 0o2000;
    }
    Ok((format!("{:03o}", mode & !dropped), dropped))
}
fn mode_applied(observed: &Value, intended: &str) -> bool {
    observed["mode"]
        .as_str()
        .and_then(crate::file_ops::canonical_mode)
        .as_deref()
        == Some(intended)
}
/// Give the copy at `path` the mode of the source `item`, and check what the
/// device applied. The copy belongs to the login user, so a setuid bit is
/// kept only when the copy has the source's owner (uid), and a setgid bit on
/// a file only when it has the source's group (gid): otherwise a root
/// session would turn another user's setuid program into a root one. A
/// dropped bit is reported with a `warning` progress event. Directory setgid
/// and sticky bits, and ordinary permissions, are always kept. Returns
/// whether the mode the device reports afterwards differs from the intended
/// one (a file system can accept `chmod` and silently not apply a bit); that
/// is reported with a `warning` too.
fn apply_mode(driver: &Driver, path: &str, item: &Item, progress: &dyn Fn(Value)) -> Result<bool> {
    // chmod accepts a metadata signature; no content digest is needed.
    let copy = driver.read.invoke(R::Stat, json!(path))?.json()?;
    if copy["exists"] != true || copy["type"] != item.metadata["type"] {
        return Err(MODE_NOT_APPLIED.into());
    }
    let (intended, dropped) = intended_mode(item, &copy)?;
    if dropped & 0o4000 != 0 {
        progress(
            json!({"warning":format!("未保留 setuid（複本擁有者與來源不同）：{}", item.path)}),
        );
    }
    if dropped & 0o2000 != 0 {
        progress(json!({"warning":format!("未保留 setgid（複本群組與來源不同）：{}", item.path)}));
    }
    let applied = driver.write.invoke(
        W::Chmod,
        json!({"path":path,"mode":intended,"signature":copy["signature"]}),
    )?;
    if applied["exists"] == true
        && applied["type"] == copy["type"]
        && mode_applied(&applied, &intended)
    {
        return Ok(false);
    }
    progress(json!({"warning":format!(
        "複本權限未完全套用（預期 {intended}，實際 {}）：{}",
        applied["mode"].as_str().unwrap_or("?"),
        item.path
    )}));
    Ok(true)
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
/// Narrow candidate lookups, never evidence that two live paths alias.
pub(crate) fn potential_path_key(path: &str) -> String {
    let nfd = DecomposingNormalizer::new_nfd();
    nfd.normalize(&nfd.normalize(path).to_lowercase().to_uppercase())
        .into_owned()
}
/// `target` (just installed) is proven a separate entry from each of
/// `other`, or `other` is absent: one device command.
fn check_cut_target(driver: &Driver, target: &str, other: &[&str]) -> Result<()> {
    let mut unknown = false;
    for state in relations(driver, target, other)? {
        match state {
            PathRelation::Separate | PathRelation::RightMissing => {}
            PathRelation::Unknown => unknown = true,
            _ => return Err(SAME_DESTINATION.into()),
        }
    }
    if unknown {
        return Err(UNKNOWN_DESTINATION.into());
    }
    Ok(())
}
/// The existing ones of `targets` are proven to be separate entries: one
/// device command for the whole list, compared on the PC.
fn check_existing_cut_targets(driver: &Driver, targets: &[&str]) -> Result<()> {
    if targets.len() < 2 {
        return Ok(());
    }
    let mut seen = std::collections::HashSet::new();
    let mut unknown = false;
    for identity in identities(driver, targets)? {
        match identity {
            Identity::Missing => {}
            Identity::Known(token) if !seen.contains(&token) => {
                seen.insert(token);
            }
            Identity::Known(_) => return Err(SAME_DESTINATION.into()),
            Identity::Unknown => unknown = true,
        }
    }
    if unknown {
        return Err(UNKNOWN_DESTINATION.into());
    }
    Ok(())
}
/// No cut root is the source's home directory or one of its ancestors, also
/// through another spelling or a link: one device command for all roots.
fn protect_cut_home(
    source: &Driver,
    roots: &[&String],
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    const PROTECTED: &str = "INVALID_REQUEST: 不能刪除根目錄或家目錄";
    check()?;
    let info = source.read.invoke(R::Info, Value::Null)?.json()?;
    let home = info["home"]
        .as_str()
        .ok_or("INVALID_REQUEST: 無法判定來源裝置的家目錄")?;
    let home = absolute_path(home)?;
    let mut ancestors = vec![home.as_str()];
    while let Some(path) = ancestors.last().copied().filter(|path| *path != "/") {
        ancestors.push(parent(path));
    }
    for root in roots {
        if **root == home || home.starts_with(&format!("{root}/")) {
            return Err(PROTECTED.into());
        }
    }
    check()?;
    let paths: Vec<&str> = ancestors
        .iter()
        .copied()
        .chain(roots.iter().map(|root| root.as_str()))
        .collect();
    let found = identities(source, &paths)?;
    let (above, found_roots) = found.split_at(ancestors.len());
    for (root, root_identity) in roots.iter().zip(found_roots) {
        let key = potential_path_key(root);
        if ancestors.iter().zip(above).any(|(path, identity)| {
            let state = relation(root_identity, identity);
            state == PathRelation::Same
                || (state == PathRelation::Unknown && potential_path_key(path) == key)
        }) {
            return Err(PROTECTED.into());
        }
    }
    Ok(())
}
/// SHA-256 of the first `size` bytes of `path`, read chunk by chunk; `read`
/// is told the bytes read so far after each chunk.
fn hash(
    driver: &Driver,
    path: &str,
    size: u64,
    check: &dyn Fn() -> Result<()>,
    read: &dyn Fn(u64),
) -> Result<String> {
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
        read(offset);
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
/// SHA-256 of the content of a regular file whose stat size is `size`;
/// `read` as for [`hash`].
fn content_digest(
    driver: &Driver,
    path: &str,
    size: u64,
    check: &dyn Fn() -> Result<()>,
    read: &dyn Fn(u64),
) -> Result<String> {
    if size == 0 {
        check()?;
        let data = read_unsized(driver, path)?;
        read(data.len() as u64);
        Ok(format!("{:x}", Sha256::digest(data)))
    } else {
        hash(driver, path, size, check, read)
    }
}
/// A cut source changed after it was copied (or no longer matches the copy).
const CUT_CHANGED: &str = "CONFLICT: 複製成功，但來源已變更；未完成剪下";
/// The destination is the source itself or lies inside it.
const INTO_SOURCE: &str = "INVALID_REQUEST: 不能貼到原位置或來源的子資料夾";
/// Two items of one batch would land on one destination entry.
const SAME_DESTINATION: &str = "INVALID_REQUEST: 多個來源會貼到同一個目的項目；請改用重新命名";
/// The device could not tell whether the destination entries differ.
const UNKNOWN_DESTINATION: &str =
    "INVALID_REQUEST: 無法確認各目的項目是否為不同項目；請改用重新命名";
/// The device could not answer [`inside`].
const PLACE_UNKNOWN: &str = "無法確認目的位置與來源在裝置上是否為同一位置";
/// A cut between two sessions found its copy to be (possibly) the source
/// itself; see [`remove_across_sessions`].
const NOT_DISTINCT: &str = "CONFLICT: 目的項目可能就是裝置上的來源本身；保留來源";
/// A cut whose copy did not get the intended mode (see [`apply_mode`]).
const MODE_NOT_APPLIED: &str = "CONFLICT: 複製成功，但複本權限未完全套用；保留來源";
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
/// Whether the folder `directory` is, physically on the device, one of the
/// `folders` (`test -ef`: device and inode). Unlike [`inside`] it does not
/// walk up from `directory`, so it also sees a folder of a source mounted
/// elsewhere (`mount --bind /data/tree/sub /view`), from which `cd -P ..`
/// leaves the source tree. A few device commands for many folders; any
/// doubt is an error.
fn same_folder(driver: &Driver, directory: &str, folders: &[&str]) -> Result<bool> {
    let mut rest = folders;
    while !rest.is_empty() {
        let mut script = format!("[ / -ef / ] || exit 3; d={}; ", quote(directory));
        let mut taken = 0;
        while taken < rest.len() && (taken == 0 || script.len() < 16 * 1024) {
            script += &format!(
                "[ \"$d\" -ef {} ] && {{ printf hit; exit 0; }}; ",
                quote(rest[taken])
            );
            taken += 1;
        }
        script += "printf none";
        let output = driver.transport.exec(&script, ExecOptions::default())?;
        match (output.code, output.stdout.as_slice()) {
            (0, b"hit") => return Ok(true),
            (0, b"none") => {}
            _ => return Err(PLACE_UNKNOWN.into()),
        }
        rest = &rest[taken..];
    }
    Ok(false)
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
            &|_| {},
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
/// comparing a source with itself would delete the only copy. Between two
/// sessions the device cannot compare the two paths, which may still name
/// one entry (two profiles of one device): see [`remove_across_sessions`].
fn finish_removal(
    source: &Driver,
    destination: &Driver,
    root: &str,
    target: &str,
    same_session: bool,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let copy = stat(destination, target)?;
    if !matches!(copy["type"].as_str(), Some("file" | "directory")) {
        return Err(format!(
            "CONFLICT: 先前寫入的副本已不存在，或已不是檔案或資料夾：{target}"
        ));
    }
    if stat(source, root)?["exists"] != true {
        return Ok(());
    }
    if !same_session {
        return remove_across_sessions(source, destination, root, target, check);
    }
    if inside(source, &[(target, root), (root, target)])?.is_some() {
        return Err(INTO_SOURCE.into());
    }
    remove_matching(source, destination, root, target, check)
}
/// Remove the tree at `root` where every entry matches its copy under
/// `target` (same type; files with the same content), with
/// [`remove_source`]. The caller has established that `target` is not
/// `root` itself.
fn remove_matching(
    source: &Driver,
    destination: &Driver,
    root: &str,
    target: &str,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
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
        let digest = content_digest(source, &item.path, size, check, &|_| {})?;
        let copy_size = installed["size"].as_u64().ok_or("檔案大小無效")?;
        if content_digest(destination, &copy, copy_size, check, &|_| {})? != digest {
            return Err(CUT_CHANGED.into());
        }
        item.digest = Some(digest);
    }
    remove_source(source, &items, check)
}
/// Remove the source `root` of a cut between two sessions, whose copy is at
/// `target` on the destination session. Two sessions can reach one device
/// (two SSH profiles, or SSH and serial), and the device cannot compare a
/// path of one session with a path of the other, so `target` may name the
/// source itself, through another spelling, a symbolic link or a mount.
/// Comparing the source with "its copy" would then compare it with itself,
/// and removing it would delete the only copy. So the source is first
/// renamed aside, to a new name in its own folder; then:
///
/// - `target` must still exist (a path that reached the source through its
///   name no longer does);
/// - for a folder, an empty folder made inside the renamed source must not
///   appear inside `target` (a mount of the source folder itself);
/// - every entry must match its copy, as in [`remove_matching`] (a copy
///   inside the source, through a mount of one of its folders, cannot match
///   the deepest entry).
///
/// Only then is the renamed source removed, entry by entry. On any failure
/// (cancellation included) the source is renamed back; if that fails, the
/// error names the temporary name. A copy that is another hard link of a
/// source file passes, and keeps the data. Not atomic: while it runs the
/// source is under the temporary name, and a lost connection can leave it
/// there; a mount made inside the copy itself is not detected.
fn remove_across_sessions(
    source: &Driver,
    destination: &Driver,
    root: &str,
    target: &str,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let id = uuid::Uuid::new_v4().simple();
    let aside = crate::target::join(
        crate::target::parent(root),
        &format!(".shell-projection-cut-{id}"),
    );
    source
        .write
        .invoke(W::Rename, json!({"from":root,"to":aside}))?;
    let result = (|| -> Result<()> {
        let copy = stat(destination, target)?;
        if copy["exists"] != true {
            return Err(NOT_DISTINCT.into());
        }
        if copy["type"] == "directory" && stat(source, &aside)?["type"] == "directory" {
            let name = format!(".shell-projection-probe-{id}");
            let marker = crate::target::join(&aside, &name);
            source.write.mkdir_private(&marker)?;
            let seen = stat(destination, &path_join(target, &name));
            source
                .write
                .invoke(W::Remove, json!({"path":marker,"directory":true}))?;
            if seen?["exists"] != false {
                return Err(NOT_DISTINCT.into());
            }
        }
        remove_matching(source, destination, &aside, target, check)
    })();
    match result {
        Ok(()) => Ok(()),
        Err(error) => match source
            .write
            .invoke(W::Rename, json!({"from":aside,"to":root}))
        {
            Ok(_) => Err(error),
            Err(_) => Err(format!("{error}；來源仍在暫用名稱：{aside}")),
        },
    }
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
    if options.cut {
        // Do not remove children from a tree whose home root won't be removed.
        protect_cut_home(source, &all, check)?;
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
    // Rename never touches an existing destination entry (it picks a free
    // name), so then only the destination folder is compared with the
    // sources.
    let rename = options.conflict == "rename";
    if same_session {
        for (root, (_, target)) in roots.iter().zip(&names) {
            if (!rename && *target == *root)
                || directory == *root
                || directory.starts_with(&format!("{root}/"))
            {
                return Err(INTO_SOURCE.into());
            }
        }
        // The same, physically: `directory` may reach a source, or a folder
        // inside one, through a symbolic link. Without rename the
        // destination entry being the source itself is covered too.
        let folder = format!("{}/.", directory.trim_end_matches('/'));
        let pairs: Vec<(&str, &str)> = roots
            .iter()
            .zip(&names)
            .map(|(root, (_, target))| {
                let inner = if rename { &folder } else { target };
                (inner.as_str(), root.as_str())
            })
            .collect();
        if inside(destination, &pairs)?.is_some() {
            return Err(INTO_SOURCE.into());
        }
    }
    // Entries this batch installed (or an earlier job did, for pending roots):
    // never overwritten by a later root, even under another spelling of the
    // name (a case-insensitive file system) or through a symbolic link.
    let mut installed: Vec<String> = pending.iter().map(|(_, target)| target.clone()).collect();
    let protect_overwrite = options.cut && options.conflict == "overwrite";
    if protect_overwrite {
        let targets: Vec<_> = installed
            .iter()
            .map(String::as_str)
            .chain(names.iter().map(|(_, target)| target.as_str()))
            .collect();
        check()?;
        check_existing_cut_targets(destination, &targets)?;
    }
    for (root, target) in pending {
        check()?;
        finish_removal(source, destination, &root, &target, same_session, check)?;
        progress(json!({"completed":root,"target":target}));
    }
    for (index, (root, (name, target))) in roots.iter().zip(&names).enumerate() {
        check()?;
        let root = root.clone();
        let mut target = target.clone();
        let mut existing = stat(destination, &target)?;
        if existing["exists"] == true && !rename && !installed.is_empty() {
            // The entry there may be one this batch installed, under another
            // spelling (a case-insensitive file system) or through a link:
            // the batch stops and says so, rather than skipping the item or
            // refusing it as an ordinary existing entry.
            let pairs: Vec<(&str, &str)> = installed
                .iter()
                .map(|copy| (target.as_str(), copy.as_str()))
                .collect();
            match inside(destination, &pairs) {
                Ok(None) => {}
                result => {
                    if protect_overwrite {
                        // The earlier roots of this batch completed, their
                        // sources removed. Retry omits completed roots, so
                        // their installed copies would no longer be
                        // protected and this overwrite could replace the
                        // only copy: Retry is not offered.
                        progress(json!({"phase":"verifying","target":target,"retryBlocked":true}));
                    }
                    return Err(result.err().unwrap_or_else(|| SAME_DESTINATION.into()));
                }
            }
        }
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
                }
                _ => return Err("CONFLICT: 目的項目已存在；資料夾請選擇重新命名或略過".into()),
            }
        }
        let mut items = enumerate(source, &root, check)?;
        if existing["exists"] == true && items[0].metadata["type"] != "file" {
            return Err("CONFLICT: 不以資料夾覆寫檔案".into());
        }
        if items[0].metadata["type"] == "directory" {
            // Validate source metadata before the directory is published.
            mode_of(&items[0])?;
        }
        if same_session && items[0].metadata["type"] == "directory" {
            // `directory` may be a folder of this tree mounted elsewhere.
            let folders: Vec<&str> = items
                .iter()
                .filter(|item| item.metadata["type"] == "directory")
                .map(|item| item.path.as_str())
                .collect();
            if same_folder(destination, &directory, &folders)? {
                return Err(INTO_SOURCE.into());
            }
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
        // Some copy did not get the mode it was given (see `apply_mode`).
        let mut mode_differs = false;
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
                // A metadata-only fallback signature cannot see same-second,
                // same-size edits; re-read the source so the copy stays content-verified.
                let reread = crate::substitute::weak_signature(&item.metadata["signature"]);
                // `verified` of `verifyTotal`: bytes re-read so far, the copy and then
                // the source. Reported every second chunk and at the end of each
                // read, so verifying (one read per chunk) emits no faster than
                // copying (a read and a write per chunk).
                let verify_total = if reread { 2 * length } else { length };
                progress(
                    json!({"path":item.path,"bytes":bytes_done,"total":total,"phase":"verifying","verified":0,"verifyTotal":verify_total}),
                );
                let report = |before: u64, read: u64| {
                    if read == length || read.is_multiple_of(2 * CHUNK as u64) {
                        progress(json!({"verified":before + read}));
                    }
                };
                if stat(source, &item.path)?["signature"] != item.metadata["signature"]
                    || hash(destination, &path, length, check, &|read| report(0, read))? != expected
                    || (reread
                        && content_digest(source, &item.path, size, check, &|read| {
                            report(length, read)
                        })? != expected)
                {
                    return Err("CONFLICT: 傳輸驗證失敗，來源保留".into());
                }
                item.digest = Some(expected);
                mode_differs |= apply_mode(destination, &path, item, progress)?;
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
                mode_differs |= apply_mode(destination, &path, item, progress)?;
            }
            check()?;
            progress(json!({"phase":"installing","target":target}));
            if let Err(error) = destination.write.invoke(
                W::Install,
                json!({"from":stage,"to":target,"expected":existing["signature"]}),
            ) {
                if error.starts_with("CONFLICT:") {
                    // The install guard refused before moving the staging item.
                    return Err(error);
                }
                progress(json!({"phase":"install-unknown","target":target}));
                if stat(destination, &stage).is_ok_and(|state| state["exists"] == false) {
                    cleanup.clear();
                }
                return Err(format!(
                    "無法確認副本是否已寫入；來源未刪除，請先檢查兩個路徑再重試。目的：{target}；來源：{root}；原因：{error}"
                ));
            }
            cleanup.clear();
            installed.push(target.clone());
            if items[0].metadata["type"] == "directory" {
                // Do not cancel between installation and restoring the root mode.
                // If chmod fails, retain both the installed copy and the source.
                progress(json!({"phase":"finalizing","target":target}));
                mode_differs |= apply_mode(destination, &target, &items[0], progress)
                    .map_err(|error| format!("副本已寫入，但無法確認最終權限；來源未刪除。目的：{target}；來源：{root}；原因：{error}"))?;
            }
            if protect_overwrite && index + 1 < names.len() {
                let later: Vec<_> = names[index + 1..]
                    .iter()
                    .map(|(_, path)| path.as_str())
                    .collect();
                // An absent future name may now resolve to this installed
                // entry. Check before consuming the original: Retry omits
                // completed roots, losing their target names.
                if let Err(error) = check_cut_target(destination, &target, &later) {
                    return Err(if error == SAME_DESTINATION {
                        error
                    } else {
                        format!(
                            "無法確認此目的項目與其他目的項目是不同項目；來源未刪除，請先檢查兩個路徑再重試。目的：{target}；來源：{root}；原因：{error}"
                        )
                    });
                }
            }
            progress(json!({"copied":root,"target":target,"phase":"committed"}));
            if options.cut {
                // The copy is installed: Retry finishes the removal without
                // comparing modes (the user accepts the warning).
                if mode_differs {
                    return Err(MODE_NOT_APPLIED.into());
                }
                if same_session {
                    // Checked before copying; checked again before deleting,
                    // as the installed copy must not be the source itself.
                    if inside(source, &[(&target, &root)])?.is_some() {
                        return Err(INTO_SOURCE.into());
                    }
                    remove_source(source, &items, check)?;
                } else {
                    remove_across_sessions(source, destination, &root, &target, check)?;
                }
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

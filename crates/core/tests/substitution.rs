//! One operation contract, several tool profiles.
//!
//! Each "device" is the local shell with PATH pointing at a private directory
//! of symlinks to only the tools of a profile, so missing tools are really
//! missing. The same contract runs against every profile and asserts which
//! strategy discovery reports for each operation.
#![cfg(unix)]
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use shell_projection_core::{
    file_jobs::{PendingRemoval, TransferOptions, transfer, transfer_with_pending},
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, Platform, quote},
    transport::{CommandOutput, ExecOptions, LocalTransport, Transport, silent_events},
};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Profile {
    /// Every system tool.
    Full,
    /// Stock OpenWrt 25.12 BusyBox: no stat, base64, od, cksum, stty, diff, hostname.
    OpenWrt,
    /// OpenWrt minus find, grep, sha256sum, md5sum and date.
    Minimal,
    /// Only the primitive floor (plus chmod/rmdir/uname/id): no dd, head, tail, cp.
    Floor,
    /// The floor without chmod: no cp and no chmod.
    NoChmod,
}
const OPENWRT_MISSING: &[&str] = &["stat", "base64", "od", "cksum", "stty", "diff", "hostname"];
const MINIMAL_MISSING: &[&str] = &["find", "grep", "sha256sum", "md5sum", "date"];
const FLOOR: &[&str] = &[
    "cat", "ls", "wc", "mv", "rm", "mkdir", "rmdir", "chmod", "uname", "id", "readlink",
];
impl Profile {
    fn keeps(self, tool: &str) -> bool {
        match self {
            Profile::Full => true,
            Profile::OpenWrt => !OPENWRT_MISSING.contains(&tool),
            Profile::Minimal => {
                !OPENWRT_MISSING.contains(&tool) && !MINIMAL_MISSING.contains(&tool)
            }
            Profile::Floor => FLOOR.contains(&tool),
            Profile::NoChmod => FLOOR.contains(&tool) && tool != "chmod",
        }
    }
}

/// Runs on the PC just before a device command, to model another process
/// changing the device between two commands.
type Hook = Box<dyn FnMut(&str) + Send>;
/// Rewrites a device command before it runs, to model a device whose
/// namespace the local machine cannot reproduce without root (a bind mount).
type Rewrite = Box<dyn Fn(&str) -> String + Send>;
/// Local transport whose shell sees only the profile's PATH.
struct ProfileTransport {
    local: LocalTransport,
    path: String,
    home: String,
    log: Arc<Mutex<Vec<String>>>,
    hook: Arc<Mutex<Option<Hook>>>,
    rewrite: Arc<Mutex<Option<Rewrite>>>,
}
impl Transport for ProfileTransport {
    fn exec(
        &self,
        command: &str,
        options: ExecOptions,
    ) -> shell_projection_core::Result<CommandOutput> {
        self.log.lock().unwrap().push(command.to_owned());
        if let Some(hook) = self.hook.lock().unwrap().as_mut() {
            hook(command);
        }
        let rewritten = self.rewrite.lock().unwrap().as_ref().map(|r| r(command));
        let command = rewritten.as_deref().unwrap_or(command);
        self.local.exec(
            &format!(
                "PATH={} HOME={}; export PATH HOME\n{command}",
                quote(&self.path),
                quote(&self.home)
            ),
            options,
        )
    }
    fn connected(&self) -> bool {
        self.local.connected()
    }
    fn disconnect(&self) {
        self.local.disconnect();
    }
}

struct Device {
    driver: Driver,
    info: Value,
    caps: Value,
    dir: PathBuf,
    log: Arc<Mutex<Vec<String>>>,
    hook: Arc<Mutex<Option<Hook>>>,
    rewrite: Arc<Mutex<Option<Rewrite>>>,
    _tmp: tempfile::TempDir,
}
fn device(profile: Profile, kind: &str) -> Device {
    device_with(profile, kind, &[])
}
/// Like [`device`], with some tools replaced by shell scripts (an empty
/// script removes the tool).
fn device_with(profile: Profile, kind: &str, scripts: &[(&str, &str)]) -> Device {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let bin = dir.join(".bin");
    fs::create_dir(&bin).unwrap();
    for source in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        for entry in fs::read_dir(source).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if profile.keeps(&name) && !bin.join(&name).exists() {
                let _ = std::os::unix::fs::symlink(entry.path(), bin.join(&name));
            }
        }
    }
    for (name, script) in scripts {
        let _ = fs::remove_file(bin.join(name));
        if script.is_empty() {
            continue;
        }
        fs::write(bin.join(name), script).unwrap();
        fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let work = dir.join("work");
    fs::create_dir(&work).unwrap();
    let home = dir.join("homes/fixture");
    fs::create_dir_all(&home).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let hook = Arc::new(Mutex::new(None));
    let rewrite = Arc::new(Mutex::new(None));
    let platform = if cfg!(target_os = "macos") {
        Platform::Mac
    } else {
        Platform::Linux
    };
    let driver = Driver::new(
        Arc::new(ProfileTransport {
            local: LocalTransport::new(silent_events()),
            path: bin.to_string_lossy().into_owned(),
            home: s(&home),
            log: log.clone(),
            hook: hook.clone(),
            rewrite: rewrite.clone(),
        }),
        platform,
        kind,
    )
    .unwrap();
    let info = driver
        .read
        .invoke(R::Info, Value::Null)
        .unwrap()
        .json()
        .unwrap();
    let caps = driver.capabilities(&info);
    Device {
        driver,
        info,
        caps,
        dir: work,
        log,
        hook,
        rewrite,
        _tmp: tmp,
    }
}
fn s(p: &Path) -> String {
    p.to_str().unwrap().to_owned()
}
impl Device {
    fn set_hook(&self, hook: impl FnMut(&str) + Send + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }
    fn set_rewrite(&self, rewrite: impl Fn(&str) -> String + Send + 'static) {
        *self.rewrite.lock().unwrap() = Some(Box::new(rewrite));
    }
    fn strategy(&self, op: &str) -> String {
        self.caps["operations"][op]["strategy"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn stat(&self, p: &Path) -> Value {
        self.driver
            .read
            .invoke(R::Stat, json!(s(p)))
            .unwrap()
            .json()
            .unwrap()
    }
    /// `files.stat` asking for a content-strength signature.
    fn stat_strong(&self, p: &Path) -> Value {
        self.driver
            .read
            .invoke(R::Stat, json!({"path":s(p),"strong":true}))
            .unwrap()
            .json()
            .unwrap()
    }
    fn search(&self, root: &Path, query: &str, mode: &str, extra: Value) -> Value {
        let mut input = json!({"root":s(root),"query":query,"mode":mode});
        for (k, v) in extra.as_object().unwrap() {
            input[k] = v.clone();
        }
        self.driver
            .read
            .invoke(R::Search, input)
            .unwrap()
            .json()
            .unwrap()
    }
}
fn names(result: &Value) -> Vec<String> {
    let mut v: Vec<String> = result["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["relative"].as_str().unwrap().to_owned())
        .collect();
    v.sort();
    v
}

const WEIRD: &[&str] = &[
    "a b.txt",
    "new\nline.txt",
    "-leading.txt",
    "中文 ünï.txt",
    "quote's.txt",
];

/// Expected strategy per operation and profile.
fn expected(profile: Profile) -> Vec<(&'static str, &'static str)> {
    use Profile::*;
    let (stat, search, content, chunk, read, write) = match profile {
        Full => ("native", "native", "native", "native", "native", "native"),
        OpenWrt => (
            "shellFallback",
            "native",
            "native",
            "native",
            "native",
            "native",
        ),
        Minimal => (
            "hostEmulated",
            "shellFallback",
            "hostEmulated",
            "native",
            "native",
            "native",
        ),
        Floor => (
            "hostEmulated",
            "shellFallback",
            "hostEmulated",
            "unsupported",
            "shellFallback",
            "shellFallback",
        ),
        NoChmod => (
            "hostEmulated",
            "shellFallback",
            "hostEmulated",
            "unsupported",
            "shellFallback",
            "unsupported",
        ),
    };
    let chmod = if profile == NoChmod {
        "unsupported"
    } else {
        stat
    };
    vec![
        ("files.stat", stat),
        ("files.chmod", chmod),
        ("files.install", stat),
        ("files.search", search),
        ("files.chunk", chunk),
        ("files.read", read),
        ("files.download", read),
        ("files.write", write),
        ("files.create", "native"),
        ("files.append", "native"),
        ("files.mkdir", "native"),
        ("files.rename", "native"),
        ("files.remove", "native"),
        ("files.list", "native"),
        ("system.info", "native"),
        ("search.content", content),
    ]
}

fn contract(profile: Profile) {
    let d = device(profile, "local");
    let w = d.dir.clone();
    eprintln!(
        "{profile:?}: {}",
        serde_json::to_string_pretty(&d.caps["strategies"]).unwrap()
    );

    // Discovery: one strategy per operation, also visible in system.info.
    for (op, strategy) in expected(profile) {
        let reported = if op == "search.content" {
            d.caps["operations"]["files.search"]["modes"]["content"]["strategy"]
                .as_str()
                .unwrap()
                .to_owned()
        } else {
            d.strategy(op)
        };
        assert_eq!(reported, strategy, "{profile:?} {op}");
        if strategy != "unsupported" && op != "search.content" {
            assert_eq!(
                d.caps["operations"][op]["supported"], true,
                "{profile:?} {op}"
            );
        }
    }
    assert_eq!(
        d.info["strategies"]["files.stat"]["strategy"],
        d.strategy("files.stat")
    );
    assert_eq!(d.caps["limits"]["searchContent"], true);
    let host_content = expected(profile).contains(&("search.content", "hostEmulated"));
    assert_eq!(
        d.caps["limits"]["searchContentBytes"].is_u64(),
        host_content
    );
    if profile == Profile::Floor {
        assert_eq!(
            d.caps["operations"]["files.chunk"]["reason"],
            "缺少 dd，且缺少 tail 或 head"
        );
    }

    // Create / read / write with conflict detection, names with spaces,
    // newlines, leading dashes, unicode and quotes.
    for name in WEIRD {
        let path = w.join(name);
        let created = d
            .driver
            .write
            .invoke(
                W::Create,
                json!({"path":s(&path),"content":format!("needle in {name}\n")}),
            )
            .unwrap();
        assert!(
            d.driver
                .write
                .invoke(W::Create, json!({"path":s(&path),"content":"clobber"}))
                .is_err()
        );
        let read = d
            .driver
            .read
            .invoke(R::Read, json!(s(&path)))
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(read["version"], created["version"]);
        fs::write(&path, format!("changed {name}\n")).unwrap();
        let stale = d.driver.write.invoke(
            W::Save,
            json!({"path":s(&path),"content":"lost","version":read["version"]}),
        );
        assert!(
            stale.unwrap_err().starts_with("CONFLICT:"),
            "{profile:?} {name}"
        );
        let fresh = d
            .driver
            .read
            .invoke(R::Read, json!(s(&path)))
            .unwrap()
            .json()
            .unwrap();
        d.driver
            .write
            .invoke(
                W::Save,
                json!({"path":s(&path),"content":format!("needle saved {name}\n"),"version":fresh["version"]}),
            )
            .unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("needle saved {name}\n")
        );
    }

    // Stat fields.
    let file = w.join(WEIRD[1]);
    let st = d.stat(&file);
    let meta = fs::symlink_metadata(&file).unwrap();
    assert_eq!(st["exists"], true);
    assert_eq!(st["type"], "file");
    assert_eq!(st["size"], meta.len());
    assert_eq!(st["uid"], meta.uid().to_string());
    assert_eq!(st["gid"], meta.gid().to_string());
    assert_eq!(st["mode"], format!("{:o}", meta.mode() & 0o7777));
    assert_eq!(st["link"], "");
    assert_eq!(st["strategy"], d.strategy("files.stat"));
    match st["precision"]["modified"].as_str().unwrap() {
        "seconds" => assert_eq!(st["modified"], meta.mtime().to_string()),
        "unknown" => assert!(st.get("modified").is_none(), "unknown stays unknown"),
        other => panic!("{other}"),
    }
    // A plain stat never reads content on fallback targets; strong does.
    if d.strategy("files.stat") != "native" {
        assert_eq!(st["precision"]["signature"], "metadata", "{profile:?}");
    }
    assert_ne!(
        d.stat_strong(&file)["precision"]["signature"],
        "metadata",
        "small files get strict signatures"
    );
    let dir = d.stat(&w);
    assert_eq!(dir["type"], "directory");
    assert_eq!(
        dir["mode"],
        format!("{:o}", fs::metadata(&w).unwrap().mode() & 0o7777)
    );
    assert_eq!(
        d.stat(&w.join("absent")),
        json!({"path":s(&w.join("absent")),"exists":false})
    );
    let dev = d.stat(Path::new("/dev/null"));
    assert_eq!(dev["type"], "special");
    if d.strategy("files.stat") != "native" {
        assert!(dev.get("size").is_none(), "device size is not invented");
        assert_eq!(dev["precision"]["size"], "unknown");
    }
    // Symlinks are inspected, never followed.
    let link = w.join("link to\nfile");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let ls = d.stat(&link);
    assert_eq!(ls["type"], "link");
    assert_eq!(ls["link"], s(&file));

    // Equal-length, same-second, same-inode edit: the fallback signature is
    // content-based, so it still changes (native relies on sub-second ctime).
    let same = w.join("same second");
    fs::write(&same, "aaaa").unwrap();
    let second = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&same)
        .unwrap()
        .set_modified(second)
        .unwrap();
    let before = d.stat_strong(&same);
    fs::write(&same, "bbbb").unwrap();
    fs::File::options()
        .write(true)
        .open(&same)
        .unwrap()
        .set_modified(second)
        .unwrap();
    let after = d.stat_strong(&same);
    assert_ne!(before["signature"], after["signature"], "{profile:?}");

    // chmod + verify; a stale signature is refused.
    let target = w.join(WEIRD[3]);
    let st = d.stat(&target);
    let changed = d
        .driver
        .write
        .invoke(
            W::Chmod,
            json!({"path":s(&target),"mode":"640","signature":st["signature"]}),
        )
        .unwrap();
    assert_eq!(changed["mode"], "640");
    assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o640);
    // An invalid mode is refused with a message naming both accepted forms.
    for mode in ["64", "12345", "648"] {
        let refused = d
            .driver
            .write
            .invoke(
                W::Chmod,
                json!({"path":s(&target),"mode":mode,"signature":changed["signature"]}),
            )
            .unwrap_err();
        assert_eq!(
            refused,
            "INVALID_REQUEST: 請輸入三位八進位權限（含 setuid/setgid/sticky 時為四位），例如 644、755 或 4755",
            "{profile:?} {mode}"
        );
    }
    assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o640);
    assert!(
        d.driver
            .write
            .invoke(
                W::Chmod,
                json!({"path":s(&target),"mode":"600","signature":st["signature"]})
            )
            .unwrap_err()
            .starts_with("CONFLICT:")
    );
    assert!(
        d.driver
            .write
            .invoke(
                W::Chmod,
                json!({"path":s(&link),"mode":"600","signature":ls["signature"]})
            )
            .unwrap_err()
            .starts_with("CONFLICT:")
    );
    // Saving keeps the permission bits (cp -p natively, chmod as substitute).
    let fresh = d
        .driver
        .read
        .invoke(R::Read, json!(s(&target)))
        .unwrap()
        .json()
        .unwrap();
    d.driver
        .write
        .invoke(
            W::Save,
            json!({"path":s(&target),"content":"needle kept mode\n","version":fresh["version"]}),
        )
        .unwrap();
    assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o640);

    // Rename, mkdir, list, remove.
    let renamed = w.join("-renamed\nfile");
    d.driver
        .write
        .invoke(
            W::Rename,
            json!({"from":s(&w.join(WEIRD[0])),"to":s(&renamed)}),
        )
        .unwrap();
    assert!(renamed.exists());
    let sub = w.join("sub dir");
    d.driver.write.invoke(W::Mkdir, json!(s(&sub))).unwrap();
    fs::write(sub.join("deep needle name"), "plain\n").unwrap();
    fs::create_dir(sub.join("deeper")).unwrap();
    fs::write(sub.join("deeper/x"), "needle deep\n").unwrap();
    let listing = d
        .driver
        .read
        .invoke(R::List, json!(s(&w)))
        .unwrap()
        .json()
        .unwrap();
    let listed: Vec<_> = listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_owned())
        .collect();
    for name in [
        "-renamed\nfile",
        WEIRD[1],
        WEIRD[2],
        WEIRD[3],
        "sub dir",
        "link to\nfile",
    ] {
        assert!(listed.contains(&name.to_string()), "{name:?} in {listed:?}");
    }
    let empty = w.join("empty");
    fs::create_dir(&empty).unwrap();
    d.driver
        .write
        .invoke(W::Remove, json!({"path":s(&empty),"directory":true}))
        .unwrap();
    d.driver
        .write
        .invoke(W::Remove, json!({"path":s(&renamed),"directory":false}))
        .unwrap();
    assert!(!empty.exists() && !renamed.exists());

    // Name search: recursive, NUL-safe, no symlink traversal.
    let outside = d.dir.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("needle outside"), "needle\n").unwrap();
    std::os::unix::fs::symlink(&outside, w.join("dirlink")).unwrap();
    std::os::unix::fs::symlink(outside.join("needle outside"), w.join("filelink")).unwrap();
    let found = d.search(&w, "line", "name", json!({}));
    assert_eq!(found["strategy"], d.strategy("files.search"));
    assert_eq!(names(&found), vec![WEIRD[1].to_string()]);
    assert_eq!(
        names(&d.search(&w, "needle", "name", json!({}))),
        vec!["sub dir/deep needle name"]
    );
    assert!(names(&d.search(&w, "needle", "name", json!({"recursive":false}))).is_empty());
    assert_eq!(
        names(&d.search(&w, "*", "name", json!({}))),
        Vec::<String>::new()
    );
    assert_eq!(
        names(&d.search(&w, "'s", "name", json!({}))),
        vec!["quote's.txt"]
    );

    // Content search: regular files only, symlinks never read.
    let found = d.search(&w, "needle", "content", json!({}));
    let mut want: Vec<String> = [WEIRD[1], WEIRD[2], WEIRD[3], WEIRD[4], "sub dir/deeper/x"]
        .map(String::from)
        .to_vec();
    want.sort();
    assert_eq!(names(&found), want, "{profile:?}");
    assert_eq!(found["truncated"], false);
    assert_eq!(
        names(&d.search(&w, "needle", "content", json!({"recursive":false}))).len(),
        4
    );
    if host_content {
        assert_eq!(found["budget"]["exhausted"], false);
        // Budget truncation returns partial results with a clear marker.
        let partial = d.search(&w, "needle", "content", json!({"budget":40}));
        assert_eq!(partial["truncated"], true);
        assert_eq!(partial["budget"]["exhausted"], true);
        assert!(partial["budget"]["scannedBytes"].as_u64().unwrap() <= 40);
        assert!(names(&partial).len() < want.len());
    }

    // Transfers (chunk + create + append + chmod + install) and overwrite.
    if d.strategy("files.chunk") == "unsupported" {
        return;
    }
    let dest = d.dir.parent().unwrap().join("dest");
    fs::create_dir(&dest).unwrap();
    let tree = w.join("tree");
    fs::create_dir(&tree).unwrap();
    let bytes: Vec<u8> = (0..256 * 1024 * 2 + 77)
        .map(|n| (n * 7 % 251) as u8)
        .collect();
    fs::write(tree.join("bin\nary"), &bytes).unwrap();
    fs::write(tree.join("-x"), "dash").unwrap();
    fs::set_permissions(tree.join("-x"), fs::Permissions::from_mode(0o751)).unwrap();
    let options = TransferOptions {
        paths: vec![s(&tree)],
        directory: s(&dest),
        conflict: "error".into(),
        cut: false,
    };
    transfer(&d.driver, &d.driver, &options, true, &|| Ok(()), &|_| {}).unwrap();
    assert_eq!(fs::read(dest.join("tree/bin\nary")).unwrap(), bytes);
    assert_eq!(
        fs::metadata(dest.join("tree/-x")).unwrap().mode() & 0o777,
        0o751
    );
    // Overwrite an existing file through install with its signature.
    let options = TransferOptions {
        paths: vec![s(&tree.join("-x"))],
        directory: s(&dest.join("tree")),
        conflict: "overwrite".into(),
        cut: false,
    };
    fs::write(tree.join("-x"), "dash v2").unwrap();
    transfer(&d.driver, &d.driver, &options, true, &|| Ok(()), &|_| {}).unwrap();
    assert_eq!(fs::read_to_string(dest.join("tree/-x")).unwrap(), "dash v2");
    // Cut moves the source after content verification.
    let options = TransferOptions {
        paths: vec![s(&tree)],
        directory: s(&dest),
        conflict: "rename".into(),
        cut: true,
    };
    transfer(&d.driver, &d.driver, &options, true, &|| Ok(()), &|_| {}).unwrap();
    assert!(!tree.exists());
    assert_eq!(
        fs::read(dest.join("tree (copy 1)/bin\nary")).unwrap(),
        bytes
    );
}

#[test]
fn contract_full_profile() {
    contract(Profile::Full);
}
#[test]
fn contract_openwrt_profile() {
    contract(Profile::OpenWrt);
}
#[test]
fn contract_minimal_profile() {
    contract(Profile::Minimal);
}
#[test]
fn contract_floor_profile() {
    contract(Profile::Floor);
}

/// Serial links get much smaller PC-side budgets, stated in the capability.
/// Above the hashing budget a fallback signature is metadata-only, and
/// overwriting through it is refused instead of silently weakened.
#[test]
fn serial_minimal_budgets_and_weak_signatures_stay_strict() {
    let d = device(Profile::Minimal, "serial");
    let content = &d.caps["operations"]["files.search"]["modes"]["content"];
    assert_eq!(content["strategy"], "hostEmulated");
    assert!(
        content["reason"]
            .as_str()
            .unwrap()
            .contains("Serial 連線較慢"),
        "{content}"
    );
    assert_eq!(d.caps["limits"]["searchContentBytes"], 64 * 1024);
    let w = d.dir.clone();
    for i in 0..4 {
        fs::write(w.join(format!("f{i}")), vec![b'n'; 30 * 1024]).unwrap();
    }
    let result = d.search(&w, "needle", "content", json!({}));
    assert_eq!(result["truncated"], true);
    assert_eq!(result["budget"]["limitBytes"], 64 * 1024);
    assert_eq!(result["budget"]["exhausted"], true);

    let big = w.join("big");
    fs::write(&big, vec![b'x'; 100 * 1024]).unwrap();
    let st = d.stat(&big);
    assert_eq!(st["precision"]["signature"], "metadata");
    assert_eq!(st["strategy"], "hostEmulated");
    // A staged replacement may not be installed over a weakly identified file.
    let staged = w.join("staged");
    d.driver
        .write
        .invoke(W::Create, json!({"path":s(&staged),"content":""}))
        .unwrap();
    d.driver
        .write
        .invoke(
            W::Append,
            json!({"path":s(&staged),"offset":0,"data":STANDARD.encode("new")}),
        )
        .unwrap();
    let refused = d
        .driver
        .write
        .invoke(
            W::Install,
            json!({"from":s(&staged),"to":s(&big),"expected":st["signature"]}),
        )
        .unwrap_err();
    assert!(refused.starts_with("UNSUPPORTED_OPERATION:"), "{refused}");
    assert_eq!(fs::read(&big).unwrap().len(), 100 * 1024);
    // A transfer with conflict "overwrite" refuses before copying anything.
    let src = w.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("big"), "replacement").unwrap();
    let refused = transfer(
        &d.driver,
        &d.driver,
        &TransferOptions {
            paths: vec![s(&src.join("big"))],
            directory: s(&w),
            conflict: "overwrite".into(),
            cut: false,
        },
        true,
        &|| Ok(()),
        &|_| panic!("no progress before refusal"),
    )
    .unwrap_err();
    assert!(refused.starts_with("UNSUPPORTED_OPERATION:"), "{refused}");
    assert_eq!(fs::read(&big).unwrap().len(), 100 * 1024);
    // Small files still get content signatures and can be replaced.
    let small = w.join("small");
    fs::write(&small, "old").unwrap();
    let st = d.stat_strong(&small);
    assert_eq!(st["precision"]["signature"], "content");
    d.driver
        .write
        .invoke(
            W::Install,
            json!({"from":s(&staged),"to":s(&small),"expected":st["signature"]}),
        )
        .unwrap();
    assert_eq!(fs::read_to_string(&small).unwrap(), "new");
}

/// Without cp and chmod, files.write is unavailable, but create and append
/// only need cat and wc and must stay visible and usable.
#[test]
fn create_and_append_stay_available_without_cp_and_chmod() {
    let d = device(Profile::NoChmod, "local");
    eprintln!(
        "{}",
        serde_json::to_string_pretty(&d.caps["strategies"]).unwrap()
    );
    for (op, strategy) in expected(Profile::NoChmod) {
        let reported = if op == "search.content" {
            d.caps["operations"]["files.search"]["modes"]["content"]["strategy"]
                .as_str()
                .unwrap()
                .to_owned()
        } else {
            d.strategy(op)
        };
        assert_eq!(reported, strategy, "{op}");
        if op == "search.content" {
            continue;
        }
        assert_eq!(
            d.caps["operations"][op]["supported"],
            strategy != "unsupported",
            "{op}: {}",
            d.caps["operations"][op]
        );
    }
    let path = d.dir.join("made");
    d.driver
        .write
        .invoke(W::Create, json!({"path":s(&path),"content":"one"}))
        .unwrap();
    d.driver
        .write
        .invoke(
            W::Append,
            json!({"path":s(&path),"offset":3,"data":STANDARD.encode(" two")}),
        )
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "one two");
}

/// A plain stat on a stat-less target reports metadata only and never reads
/// the file; a strong stat adds the content digest.
#[test]
fn plain_stat_does_not_hash_content() {
    for profile in [Profile::OpenWrt, Profile::Minimal] {
        let d = device(profile, "local");
        let file = d.dir.join("data");
        fs::write(&file, vec![b'z'; 4096]).unwrap();
        d.log.lock().unwrap().clear();
        let plain = d.stat(&file);
        let commands = d.log.lock().unwrap().join("\n");
        assert!(
            !commands.contains("sha256sum")
                && !commands.contains("md5sum")
                && !commands.contains("cat "),
            "{profile:?}: {commands}"
        );
        assert_eq!(plain["precision"]["signature"], "metadata", "{profile:?}");
        let strong = d.stat_strong(&file);
        assert_eq!(strong["precision"]["signature"], "content", "{profile:?}");
        assert_eq!(strong["size"], plain["size"]);
        // A metadata-only token still allows chmod, but never an overwrite.
        let staged = d.dir.join("staged");
        d.driver
            .write
            .invoke(W::Create, json!({"path":s(&staged),"content":"new"}))
            .unwrap();
        let refused = d
            .driver
            .write
            .invoke(
                W::Install,
                json!({"from":s(&staged),"to":s(&file),"expected":plain["signature"]}),
            )
            .unwrap_err();
        assert!(
            refused.starts_with("INVALID_REQUEST:") && refused.contains("strong"),
            "{refused}"
        );
        assert_eq!(fs::read(&file).unwrap(), vec![b'z'; 4096]);
        d.driver
            .write
            .invoke(
                W::Install,
                json!({"from":s(&staged),"to":s(&file),"expected":strong["signature"]}),
            )
            .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        let st = d.stat(&file);
        d.driver
            .write
            .invoke(
                W::Chmod,
                json!({"path":s(&file),"mode":"640","signature":st["signature"]}),
            )
            .unwrap();
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o640);
    }
}

/// Host-side hashing must not sign a short, failed or overlong read as the
/// full content; it downgrades to a metadata-only signature instead.
#[test]
fn host_hash_downgrades_on_failed_or_inconsistent_reads() {
    let cat = "#!/bin/sh\ncase \"$1\" in\n*partial*) /bin/cat \"$1\" | /usr/bin/head -c 10; exit 1;;\n*longer*) /bin/cat \"$1\"; printf xx;;\n*grows*) /bin/cat \"$1\"; /usr/bin/head -c 3000000 /dev/zero;;\n*) exec /bin/cat \"$@\";;\nesac\n";
    let d = device_with(Profile::Minimal, "local", &[("cat", cat)]);
    assert_eq!(d.strategy("files.stat"), "hostEmulated");
    let ok = d.dir.join("ok");
    fs::write(&ok, vec![b'o'; 100]).unwrap();
    assert_eq!(d.stat_strong(&ok)["precision"]["signature"], "content");
    for name in ["partial", "longer", "grows"] {
        let path = d.dir.join(name);
        fs::write(&path, vec![b'p'; 100]).unwrap();
        let st = d
            .driver
            .read
            .invoke(R::Stat, json!({"path":s(&path),"strong":true}))
            .and_then(|o| o.json())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(st["precision"]["signature"], "metadata", "{name}: {st}");
        assert_eq!(st["size"], 100, "{name}");
        assert!(
            st["signature"].as_str().unwrap().ends_with("|metadata"),
            "{name}"
        );
    }
}

/// Glob walks report truncation when the depth limit cut the walk, and stay
/// correct for names with spaces, newlines and glob characters at any depth.
#[test]
fn glob_walk_reports_depth_truncation_and_handles_odd_names() {
    let d = device(Profile::Minimal, "local");
    assert_eq!(d.strategy("files.search"), "shellFallback");
    let names = [
        "a b",
        "*",
        "[x]",
        "new\nline",
        "-d",
        "q'uote",
        "?",
        ".hidden",
    ];
    let mut dir = d.dir.join("deep");
    let mut relative = vec!["deep".to_string()];
    let mut shallow = None;
    for level in 0..40 {
        let name = names[level % names.len()];
        dir = dir.join(name);
        relative.push(name.into());
        fs::create_dir_all(&dir).unwrap();
        // A sibling glob-looking file that must not be confused with the directory.
        fs::write(dir.join("*.txt"), "plain\n").unwrap();
        if level == 6 {
            fs::write(dir.join("needle shallow"), "needle\n").unwrap();
            shallow = Some(format!("{}/needle shallow", relative.join("/")));
        }
    }
    fs::write(dir.join("needle deep"), "needle\n").unwrap();
    let found = d.search(&d.dir, "needle", "name", json!({}));
    assert_eq!(names_of(&found), vec![shallow.clone().unwrap()]);
    assert_eq!(found["truncated"], true, "depth limit must be reported");
    let found = d.search(&d.dir, "needle", "content", json!({}));
    assert!(names_of(&found).contains(&shallow.unwrap()), "{found}");
    assert_eq!(found["truncated"], true, "depth limit must be reported");
    // A tree within the limit is complete.
    let flat = d.search(
        &d.dir.join("deep").join("a b"),
        "needle",
        "name",
        json!({"recursive":false}),
    );
    assert_eq!(flat["truncated"], false);
}
fn names_of(result: &Value) -> Vec<String> {
    names(result)
}

/// Host content search skips files that do not fit (per file or in the
/// remaining budget), keeps searching, and marks the result incomplete.
#[test]
fn host_content_search_skips_oversized_files_and_continues() {
    let d = device(Profile::Minimal, "local");
    let w = d.dir.clone();
    fs::write(w.join("a"), vec![b'x'; 30]).unwrap();
    fs::write(w.join("b"), format!("needle{}", "y".repeat(24))).unwrap();
    fs::write(w.join("c"), "needle!\n").unwrap();
    let found = d.search(&w, "needle", "content", json!({"budget":40}));
    assert_eq!(names(&found), vec!["c"], "{found}");
    assert_eq!(found["truncated"], true);
    assert_eq!(found["budget"]["skippedBudget"], 1, "{found}");
    assert!(found["budget"]["scannedBytes"].as_u64().unwrap() <= 40);

    let big = w.join("big");
    fs::create_dir(&big).unwrap();
    let mut huge = b"needle".to_vec();
    huge.resize(1024 * 1024 + 10, b'h');
    fs::write(big.join("a-huge"), huge).unwrap();
    fs::write(big.join("z-small"), "needle\n").unwrap();
    let found = d.search(&big, "needle", "content", json!({}));
    assert_eq!(names(&found), vec!["z-small"], "{found}");
    assert_eq!(found["budget"]["skippedLarge"], 1);
    assert_eq!(
        found["truncated"], true,
        "skipped files make the result incomplete"
    );
}

/// files.download refuses symbolic links like files.read and files.chunk (A7).
#[test]
fn download_refuses_symbolic_links() {
    for profile in [Profile::Full, Profile::Floor] {
        let d = device(profile, "local");
        let secret = d.dir.join("secret");
        fs::write(&secret, "secret\n").unwrap();
        let link = d.dir.join("link");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        assert_eq!(
            d.driver
                .read
                .invoke(R::Download, json!(s(&secret)))
                .unwrap()
                .bytes()
                .unwrap(),
            b"secret\n"
        );
        assert!(
            d.driver.read.invoke(R::Download, json!(s(&link))).is_err(),
            "{profile:?}"
        );
    }
}

/// A search root that is missing, a regular file or a symbolic link is an
/// error, not an empty result (A3).
#[test]
fn search_root_must_be_an_existing_directory() {
    for profile in [Profile::Full, Profile::Minimal] {
        let d = device(profile, "local");
        let file = d.dir.join("file");
        fs::write(&file, "needle\n").unwrap();
        let link = d.dir.join("link");
        std::os::unix::fs::symlink(&d.dir, &link).unwrap();
        for root in [d.dir.join("missing"), file, link] {
            for mode in ["name", "content"] {
                let result = d.driver.read.invoke(
                    R::Search,
                    json!({"root":s(&root),"query":"needle","mode":mode}),
                );
                match result {
                    Err(error) => assert!(
                        error.starts_with("INVALID_REQUEST:"),
                        "{profile:?} {mode} {root:?}: {error}"
                    ),
                    Ok(output) => panic!("{profile:?} {mode} {root:?}: {}", output.json().unwrap()),
                }
            }
        }
        // An existing directory still searches normally.
        assert_eq!(
            names(&d.search(&d.dir, "needle", "content", json!({}))),
            vec!["file"]
        );
    }
}

/// With native stat, a strong signature includes the content digest: two
/// same-length writes within one timestamp tick on the same inode differ (C7).
#[test]
fn strong_native_signature_depends_on_the_content_digest() {
    // A stat whose fields never change, like a seconds-resolution target.
    let stat = "#!/bin/sh\nprintf '%s\\n' '4 1700000000 1700000000 42 644 501 20|2023-11-14 22:13:20|2023-11-14 22:13:20'\n";
    let d = device_with(Profile::Full, "local", &[("stat", stat)]);
    assert_eq!(d.strategy("files.stat"), "native");
    let path = d.dir.join("conf");
    fs::write(&path, "aaaa").unwrap();
    let old = d.stat_strong(&path);
    assert!(old["sha256"].is_string(), "{old}");
    fs::write(&path, "bbbb").unwrap();
    let new = d.stat_strong(&path);
    assert_ne!(old["sha256"], new["sha256"]);
    assert_ne!(old["signature"], new["signature"], "{old} {new}");
    let staged = d.dir.join("staged");
    d.driver
        .write
        .invoke(W::Create, json!({"path":s(&staged),"content":"cccc"}))
        .unwrap();
    let refused = d
        .driver
        .write
        .invoke(
            W::Install,
            json!({"from":s(&staged),"to":s(&path),"expected":old["signature"]}),
        )
        .unwrap_err();
    assert!(refused.starts_with("CONFLICT"), "{refused}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "bbbb");
    // The current strong token installs; plain and strong tokens still chmod.
    d.driver
        .write
        .invoke(
            W::Install,
            json!({"from":s(&staged),"to":s(&path),"expected":new["signature"]}),
        )
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "cccc");
    for token in [d.stat(&path), d.stat_strong(&path)] {
        d.driver
            .write
            .invoke(
                W::Chmod,
                json!({"path":s(&path),"mode":"640","signature":token["signature"]}),
            )
            .unwrap_or_else(|e| panic!("{token}: {e}"));
    }
}

/// `head`, `tail` and `find` exist but reject the flags the commands use:
/// discovery must fall back to the substitutes instead of failing at run
/// time, e.g. a create whose verifying read fails after writing (C11, A4).
#[test]
fn tools_that_reject_the_flags_used_fall_back() {
    let head = "#!/bin/sh\nfor a do case \"$a\" in -c*) echo 'head: invalid option -- c' >&2; exit 1;; esac; done\nexec /usr/bin/head \"$@\"\n";
    let tail = "#!/bin/sh\nfor a do case \"$a\" in -c*) echo 'tail: invalid option -- c' >&2; exit 1;; esac; done\nexec /usr/bin/tail \"$@\"\n";
    let find = "#!/bin/sh\nfor a do case \"$a\" in -print0|-maxdepth|+) echo \"find: unrecognized: $a\" >&2; exit 1;; esac; done\nexec /usr/bin/find \"$@\"\n";
    let d = device_with(
        Profile::OpenWrt,
        "local",
        &[("head", head), ("find", find), ("dd", "")],
    );
    eprintln!(
        "{}",
        serde_json::to_string_pretty(&d.caps["strategies"]).unwrap()
    );
    assert_eq!(d.strategy("files.read"), "shellFallback");
    assert_eq!(d.strategy("files.download"), "shellFallback");
    assert_eq!(d.strategy("files.search"), "shellFallback");
    assert_eq!(
        d.caps["operations"]["files.search"]["modes"]["content"]["strategy"],
        "shellFallback"
    );
    assert_eq!(d.strategy("files.chunk"), "unsupported");
    let path = d.dir.join("made");
    let created = d
        .driver
        .write
        .invoke(W::Create, json!({"path":s(&path),"content":"needle\n"}))
        .unwrap();
    assert_eq!(created["content"], "needle\n");
    assert_eq!(
        d.driver
            .read
            .invoke(R::Download, json!(s(&path)))
            .unwrap()
            .bytes()
            .unwrap(),
        b"needle\n"
    );
    fs::create_dir(d.dir.join("sub")).unwrap();
    fs::write(d.dir.join("sub/needle deep"), "needle\n").unwrap();
    assert_eq!(
        names(&d.search(&d.dir, "needle", "name", json!({}))),
        vec!["sub/needle deep"]
    );
    assert!(names(&d.search(&d.dir, "needle", "name", json!({"recursive":false}))).is_empty());
    assert_eq!(
        names(&d.search(&d.dir, "needle", "content", json!({"recursive":false}))),
        vec!["made"]
    );

    // Without dd, chunked reads need both tail -c and head -c.
    let d = device_with(Profile::OpenWrt, "local", &[("tail", tail), ("dd", "")]);
    assert_eq!(d.strategy("files.chunk"), "unsupported");
    assert_eq!(d.strategy("files.read"), "native");
    let d = device_with(Profile::OpenWrt, "local", &[("dd", "")]);
    assert_eq!(d.strategy("files.chunk"), "shellFallback");
    let path = d.dir.join("chunked");
    fs::write(&path, "0123456789").unwrap();
    assert_eq!(
        d.driver
            .read
            .invoke(R::Chunk, json!({"path":s(&path),"index":0}))
            .unwrap()
            .bytes()
            .unwrap(),
        b"0123456789"
    );
}

const HASHLESS: &[(&str, &str)] = &[("sha256sum", ""), ("md5sum", "")];
/// Every stat strategy (native with and without a hash tool, `ls` with a
/// device sha256sum or md5sum digest, `ls` hashed on the PC, `ls` without
/// `date`) produces tokens that the operations comparing them accept while
/// the file is unchanged and refuse after a change: remove with `expected`,
/// install and chmod (R1).
#[test]
fn every_stat_strategy_round_trips_its_signatures() {
    for (name, profile, scripts) in [
        ("native", Profile::Full, &[][..]),
        ("native without hash tools", Profile::Full, HASHLESS),
        ("openwrt", Profile::OpenWrt, &[][..]),
        (
            "openwrt with md5sum only",
            Profile::OpenWrt,
            &[("sha256sum", "")],
        ),
        ("openwrt without hash tools", Profile::OpenWrt, HASHLESS),
        ("minimal", Profile::Minimal, &[][..]),
    ] {
        let d = device_with(profile, "local", scripts);
        let file = d.dir.join("f");
        let staged = d.dir.join("staged");
        let remove = |token: &Value| {
            d.driver.write.invoke(
                W::Remove,
                json!({"path":s(&file),"directory":false,"expected":token}),
            )
        };
        for strong in [false, true] {
            let stat = |p: &Path| if strong { d.stat_strong(p) } else { d.stat(p) };
            fs::write(&file, "one\n").unwrap();
            let token = stat(&file)["signature"].clone();
            fs::write(&file, "two!\n").unwrap();
            let refused = remove(&token).unwrap_err();
            assert!(
                refused.starts_with("CONFLICT"),
                "{name} {strong}: {refused}"
            );
            assert!(file.exists());
            let token = stat(&file)["signature"].clone();
            remove(&token).unwrap_or_else(|e| panic!("{name} {strong}: {token}: {e}"));
            assert!(!file.exists(), "{name} {strong}");

            fs::write(&file, "one\n").unwrap();
            let token = stat(&file)["signature"].clone();
            d.driver
                .write
                .invoke(
                    W::Chmod,
                    json!({"path":s(&file),"mode":"640","signature":token}),
                )
                .unwrap_or_else(|e| panic!("{name} {strong}: {token}: {e}"));
            assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o640);
        }
        fs::write(&staged, "new\n").unwrap();
        let token = d.stat_strong(&file)["signature"].clone();
        fs::write(&file, "two!\n").unwrap();
        let refused = d
            .driver
            .write
            .invoke(
                W::Install,
                json!({"from":s(&staged),"to":s(&file),"expected":token}),
            )
            .unwrap_err();
        assert!(refused.starts_with("CONFLICT"), "{name}: {refused}");
        let token = d.stat_strong(&file)["signature"].clone();
        d.driver
            .write
            .invoke(
                W::Install,
                json!({"from":s(&staged),"to":s(&file),"expected":token}),
            )
            .unwrap_or_else(|e| panic!("{name}: {token}: {e}"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "new\n", "{name}");
    }
}

/// A native stat with whole-second times and no hash tool cannot see a
/// same-size rewrite of the same inode within one second: such a token is
/// weak, and overwriting through it is refused like a metadata-only token.
/// With sub-second times the same tool set keeps native tokens usable (R6).
#[test]
fn whole_second_native_signature_without_a_digest_is_weak() {
    // A stat whose fields never change, like a seconds-resolution target.
    let stat = "#!/bin/sh\nprintf '%s\\n' '4 1700000000 1700000000 42 644 501 20|2023-11-14 22:13:20.000000000 +0000|2023-11-14 22:13:20.000000000 +0000'\n";
    let d = device_with(
        Profile::Full,
        "local",
        &[("stat", stat), ("sha256sum", ""), ("md5sum", "")],
    );
    assert_eq!(d.strategy("files.stat"), "native");
    let path = d.dir.join("conf");
    fs::write(&path, "aaaa").unwrap();
    let old = d.stat_strong(&path);
    assert!(old["sha256"].is_null(), "{old}");
    fs::write(&path, "bbbb").unwrap();
    assert_eq!(d.stat_strong(&path)["signature"], old["signature"]);
    let staged = d.dir.join("staged");
    d.driver
        .write
        .invoke(W::Create, json!({"path":s(&staged),"content":"cccc"}))
        .unwrap();
    let refused = d
        .driver
        .write
        .invoke(
            W::Install,
            json!({"from":s(&staged),"to":s(&path),"expected":old["signature"]}),
        )
        .unwrap_err();
    assert!(refused.starts_with("UNSUPPORTED_OPERATION"), "{refused}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "bbbb");
    // A metadata-only change still accepts it.
    d.driver
        .write
        .invoke(
            W::Chmod,
            json!({"path":s(&path),"mode":"640","signature":old["signature"]}),
        )
        .unwrap();

    let d = device_with(Profile::Full, "local", HASHLESS);
    let path = d.dir.join("conf");
    fs::write(&path, "aaaa").unwrap();
    let st = d.stat_strong(&path);
    assert!(st["sha256"].is_null(), "{st}");
    let staged = d.dir.join("staged");
    fs::write(&staged, "cccc").unwrap();
    d.driver
        .write
        .invoke(
            W::Install,
            json!({"from":s(&staged),"to":s(&path),"expected":st["signature"]}),
        )
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "cccc");
}

/// Host content search counts each pulled file's record toward its output
/// budget, so a tree of very many empty files returns a truncated result
/// instead of overflowing the command output (A8).
#[test]
fn host_content_search_bounds_per_file_record_overhead() {
    let d = device(Profile::Minimal, "local");
    // Long relative paths make each empty file's record large.
    let top = d.dir.join("t");
    let mut deep = top.clone();
    for c in ["a", "b", "c"] {
        deep = deep.join(c.repeat(250));
    }
    fs::create_dir_all(&deep).unwrap();
    for n in 0..3000 {
        fs::write(deep.join(format!("{n:0>100}")), b"").unwrap();
    }
    let started = std::time::Instant::now();
    let found = d
        .driver
        .read
        .invoke(
            R::Search,
            json!({"root":s(&top),"query":"needle","mode":"content","budget":1}),
        )
        .and_then(|o| o.json());
    eprintln!("searched in {:?}", started.elapsed());
    let found = found.unwrap();
    assert_eq!(found["truncated"], true, "{}", found["budget"]);
    assert!(names(&found).is_empty());
}

/// The stat strategies a file operation is tested on: native `stat` with and
/// without a hash tool, and the `ls` fallback of OpenWrt with a device digest
/// and hashed on the PC.
type Strategy = (
    &'static str,
    Profile,
    &'static [(&'static str, &'static str)],
);
/// Two items of one batch would land on one destination entry.
const SAME_DESTINATION: &str = "INVALID_REQUEST: 多個來源會貼到同一個目的項目；請改用重新命名";
/// The device could not tell whether the destination entries differ.
const UNKNOWN_DESTINATION: &str =
    "INVALID_REQUEST: 無法確認各目的項目是否為不同項目；請改用重新命名";
const STRATEGIES: &[Strategy] = &[
    ("native", Profile::Full, &[]),
    ("native without hash tools", Profile::Full, HASHLESS),
    ("openwrt", Profile::OpenWrt, &[]),
    ("openwrt without hash tools", Profile::OpenWrt, HASHLESS),
];

fn staging_left(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".shell-projection"))
        .collect()
}

/// Cut re-tests each verified source file in the command that removes it: a
/// file replaced after its verification is kept, not deleted.
#[test]
fn cut_keeps_a_source_replaced_after_its_verification() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let src = d.dir.join("src");
        let dest = d.dir.join("dest");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dest).unwrap();
        let file = src.join("a");
        fs::write(&file, "original a").unwrap();
        let rm = format!("rm {}", quote(&s(&file)));
        let replaced = file.clone();
        let mut fired = false;
        d.set_hook(move |command| {
            if !fired && command.contains(&rm) {
                fired = true;
                // Another process replaces the file between its verification
                // and its removal.
                let new = replaced.with_file_name("replacement");
                fs::write(&new, "replacement content").unwrap();
                fs::rename(&new, &replaced).unwrap();
            }
        });
        let result = transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&src)],
                directory: s(&dest),
                conflict: "error".into(),
                cut: true,
            },
            true,
            &|| Ok(()),
            &|_| {},
        );
        assert_eq!(
            fs::read_to_string(&file).ok().as_deref(),
            Some("replacement content"),
            "{name}: the replacement was deleted"
        );
        let error = result.expect_err(name);
        assert!(error.starts_with("CONFLICT"), "{name}: {error}");
        assert_eq!(
            fs::read_to_string(dest.join("src/a")).unwrap(),
            "original a",
            "{name}"
        );
        // An unchanged tree is moved, its files removed through their
        // signatures.
        let tree = d.dir.join("tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("b"), "bee").unwrap();
        fs::write(tree.join("empty"), "").unwrap();
        transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&tree)],
                directory: s(&dest),
                conflict: "error".into(),
                cut: true,
            },
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!tree.exists(), "{name}");
        assert_eq!(fs::read_to_string(dest.join("tree/b")).unwrap(), "bee");
    }
}

/// Finishing a cut (Retry after the copy was installed) removes a source only
/// where it still matches its installed copy, and copies nothing.
#[test]
fn finishing_a_cut_removes_only_sources_that_match_their_copy() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let dest = d.dir.join("dest");
        fs::create_dir(&dest).unwrap();
        let options = |paths: Vec<String>, cut: bool| TransferOptions {
            paths,
            directory: s(&dest),
            conflict: "rename".into(),
            cut,
        };
        let finish = |path: &Path, target: PathBuf| {
            transfer_with_pending(
                &d.driver,
                &d.driver,
                &options(vec![], true),
                &[PendingRemoval {
                    path: s(path),
                    target: s(&target),
                }],
                true,
                &|| Ok(()),
                &|_| {},
            )
        };
        let copy = |root: &Path| {
            transfer(
                &d.driver,
                &d.driver,
                &options(vec![s(root)], false),
                true,
                &|| Ok(()),
                &|_| {},
            )
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        };
        let same = d.dir.join("same");
        fs::create_dir_all(same.join("sub")).unwrap();
        fs::write(same.join("a"), "a").unwrap();
        fs::write(same.join("sub/b"), "b").unwrap();
        let changed = d.dir.join("changed");
        fs::create_dir(&changed).unwrap();
        fs::write(changed.join("c"), "c").unwrap();
        copy(&same);
        copy(&changed);
        fs::write(changed.join("c"), "c, edited after the copy").unwrap();

        // A pending root may not be compared with itself.
        let refused = finish(&same, same.clone()).unwrap_err();
        assert!(refused.starts_with("INVALID_REQUEST"), "{name}: {refused}");
        assert!(same.join("sub/b").exists(), "{name}");

        let refused = finish(&changed, dest.join("changed")).unwrap_err();
        assert!(refused.starts_with("CONFLICT"), "{name}: {refused}");
        assert_eq!(
            fs::read_to_string(changed.join("c")).unwrap(),
            "c, edited after the copy"
        );

        finish(&same, dest.join("same")).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!same.exists(), "{name}");
        // Already removed: nothing left to do.
        finish(&same, dest.join("same")).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut names: Vec<_> = fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["changed", "same"], "{name}");
        assert_eq!(fs::read_to_string(dest.join("same/sub/b")).unwrap(), "b");
    }
}

#[test]
fn finishing_a_cut_distinguishes_case_variant_source_and_copy() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let first_parent = d.dir.join("original");
        let alias_parent = d.dir.join("Original");
        fs::create_dir_all(&first_parent).unwrap();
        fs::create_dir_all(&alias_parent).unwrap();
        let first = first_parent.join("log");
        let alias = alias_parent.join("log");
        // These names identify one copy on a case-insensitive destination. On
        // a case-sensitive test host they are two files with matching content.
        fs::write(&first, "keep this content").unwrap();
        fs::write(&alias, "keep this content").unwrap();
        let same = fs::metadata(&first).unwrap().ino() == fs::metadata(&alias).unwrap().ino();
        let result = transfer_with_pending(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![],
                directory: s(&alias_parent),
                conflict: "rename".into(),
                cut: true,
            },
            &[PendingRemoval {
                path: s(&first),
                target: s(&alias),
            }],
            true,
            &|| Ok(()),
            &|_| {},
        );
        if same {
            let error = result.unwrap_err();
            assert!(error.starts_with("INVALID_REQUEST:"), "{name}: {error}");
            assert_eq!(fs::read_to_string(&first).unwrap(), "keep this content");
        } else {
            result.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!first.exists(), "{name}");
        }
        assert_eq!(fs::read_to_string(&alias).unwrap(), "keep this content");
    }
}

#[test]
fn cut_retry_distinguishes_equal_inode_less_stat_tokens() {
    let ls = "#!/bin/sh\ncase \"$1\" in -lnid) exit 1;; esac\nexec /bin/ls \"$@\"\n";
    let d = device_with(Profile::Minimal, "local", &[("ls", ls)]);
    let dest = d.dir.join("dest");
    fs::create_dir(&dest).unwrap();
    let source = d.dir.join("log");
    let copy = dest.join("log");
    for file in [&source, &copy] {
        fs::write(file, "same bytes").unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let signature = d.stat_strong(&source)["signature"].clone();
    assert!(signature.as_str().unwrap().starts_with("file:ls ? "));
    assert_eq!(signature, d.stat_strong(&copy)["signature"]);
    assert_ne!(
        fs::metadata(&source).unwrap().ino(),
        fs::metadata(&copy).unwrap().ino()
    );
    transfer_with_pending(
        &d.driver,
        &d.driver,
        &TransferOptions {
            paths: vec![],
            directory: s(&dest),
            conflict: "rename".into(),
            cut: true,
        },
        &[PendingRemoval {
            path: s(&source),
            target: s(&copy),
        }],
        true,
        &|| Ok(()),
        &|_| {},
    )
    .unwrap();
    assert!(!source.exists());
    assert_eq!(fs::read_to_string(&copy).unwrap(), "same bytes");
}

#[test]
fn finishing_a_cut_requires_the_installed_copy_even_if_source_is_absent() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let dest = d.dir.join("dest");
        fs::create_dir(&dest).unwrap();
        let source = d.dir.join("already removed");
        let target = dest.join("already removed");
        let finish = || {
            transfer_with_pending(
                &d.driver,
                &d.driver,
                &TransferOptions {
                    paths: vec![],
                    directory: s(&dest),
                    conflict: "error".into(),
                    cut: true,
                },
                &[PendingRemoval {
                    path: s(&source),
                    target: s(&target),
                }],
                true,
                &|| Ok(()),
                &|_| {},
            )
        };
        let error = finish().unwrap_err();
        assert_eq!(
            error,
            format!(
                "CONFLICT: 先前寫入的副本已不存在，或已不是檔案或資料夾：{}",
                s(&target)
            ),
            "{name}"
        );
        fs::write(&target, "copy remains").unwrap();
        finish().unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "copy remains");
    }
}

#[test]
fn cut_refuses_a_tree_containing_the_protected_home_before_any_write() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let home = Path::new(d.info["home"].as_str().unwrap());
        let settings = home.join("settings");
        fs::write(&settings, "keep home intact").unwrap();
        let dest = d.dir.join("dest");
        fs::create_dir(&dest).unwrap();
        let alias_parent = d.dir.join("differently named parent");
        std::os::unix::fs::symlink(home.parent().unwrap(), &alias_parent).unwrap();
        let alias = alias_parent.join(home.file_name().unwrap());
        let other = d.dir.join("other");
        fs::write(&other, "an ordinary root").unwrap();
        for root in [home, home.parent().unwrap(), alias.as_path()] {
            // Also as one root among others: all roots are checked at once.
            for paths in [vec![s(root)], vec![s(&other), s(root)]] {
                let error = transfer(
                    &d.driver,
                    &d.driver,
                    &TransferOptions {
                        paths,
                        directory: s(&dest),
                        conflict: "error".into(),
                        cut: true,
                    },
                    true,
                    &|| Ok(()),
                    &|_| {},
                )
                .unwrap_err();
                assert_eq!(
                    error, "INVALID_REQUEST: 不能刪除根目錄或家目錄",
                    "{name}: {root:?}"
                );
                assert_eq!(fs::read_to_string(&settings).unwrap(), "keep home intact");
                assert_eq!(fs::read_to_string(&other).unwrap(), "an ordinary root");
                assert_eq!(fs::read_dir(&dest).unwrap().count(), 0, "{name}");
            }
        }
    }
}

#[test]
fn cut_keeps_installed_directory_and_source_if_final_mode_is_not_verified() {
    for (&(name, profile, scripts), rejected) in STRATEGIES
        .iter()
        .flat_map(|strategy| [true, false].map(|rejected| (strategy, rejected)))
    {
        // Exercise the driver's actual post-chmod stat, including on the
        // stat-less targets. Only the installed root's chmod is intercepted.
        let chmod = if rejected {
            "#!/bin/sh\ncase \"$2\" in */dest/source) echo 'fixture rejected chmod' >&2; exit 1;; esac\nexec /bin/chmod \"$@\"\n"
        } else {
            "#!/bin/sh\ncase \"$2\" in */dest/source) exit 0;; esac\nexec /bin/chmod \"$@\"\n"
        };
        let tools: Vec<_> = scripts.iter().copied().chain([("chmod", chmod)]).collect();
        let d = device_with(profile, "local", &tools);
        let source = d.dir.join("source");
        let dest = d.dir.join("dest");
        let target = dest.join("source");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(source.join("file"), "keep both copies").unwrap();
        let progress = Mutex::new(Vec::new());
        let error = transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&source)],
                directory: s(&dest),
                conflict: "rename".into(),
                cut: true,
            },
            true,
            &|| Ok(()),
            &|patch| progress.lock().unwrap().push(patch),
        )
        .expect_err(name);
        let progress = progress.into_inner().unwrap();
        let copied: Vec<_> = progress.iter().filter_map(|p| p.get("copied")).collect();
        if rejected {
            assert!(
                error.starts_with("副本已寫入，但無法確認最終權限；來源未刪除。"),
                "{name}: {error}"
            );
            assert!(
                error.contains(&format!(
                    "目的：{}；來源：{}；原因：",
                    s(&target),
                    s(&source)
                )),
                "{name}: {error}"
            );
            assert_eq!(progress.last().unwrap()["phase"], "finalizing");
            // Not reported as installed: Retry copies it again.
            assert!(copied.is_empty(), "{name}: {progress:?}");
        } else {
            assert_eq!(
                error, "CONFLICT: 複製成功，但複本權限未完全套用；保留來源",
                "{name}"
            );
            assert!(
                progress.iter().any(|patch| patch["warning"]
                    .as_str()
                    .is_some_and(|warning| warning.contains("755") && warning.contains("700"))),
                "{name}: {progress:?}"
            );
            // Reported as installed: Retry only finishes the removal.
            assert_eq!(copied, [&json!(s(&source))], "{name}");
        }
        assert!(
            progress
                .iter()
                .all(|p| p.get("completed").is_none() && p.get("retryBlocked").is_none()),
            "{name}: {progress:?}"
        );
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for copy in [&source, &target] {
            assert_eq!(
                fs::read_to_string(copy.join("file")).unwrap(),
                "keep both copies"
            );
        }
        assert!(staging_left(&dest).is_empty());
        // Retry, as the renderer builds it, keeps the data in every copy.
        let pending: Vec<_> = copied
            .iter()
            .map(|path| PendingRemoval {
                path: path.as_str().unwrap().into(),
                target: s(&target),
            })
            .collect();
        transfer_with_pending(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: if pending.is_empty() {
                    vec![s(&source)]
                } else {
                    Vec::new()
                },
                directory: s(&dest),
                conflict: "rename".into(),
                cut: true,
            },
            &pending,
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: Retry failed: {e}"));
        assert!(!source.exists(), "{name}");
        let copies: &[&str] = if rejected {
            &["source", "source (copy 1)"]
        } else {
            &["source"]
        };
        assert_eq!(entries(&dest), copies, "{name}");
        for copy in copies {
            assert_eq!(
                fs::read_to_string(dest.join(copy).join("file")).unwrap(),
                "keep both copies"
            );
        }
    }
}

/// A cut whose install failed keeps its source; whether or not the install
/// happened, Retry keeps every copy.
#[test]
fn cut_keeps_the_source_after_an_uncertain_install_and_retry_keeps_every_copy() {
    for (&(name, profile, scripts), commit_before_error) in STRATEGIES
        .iter()
        .flat_map(|strategy| [true, false].map(|commit| (strategy, commit)))
    {
        let d = device_with(profile, "local", scripts);
        let source = d.dir.join("file");
        let dest = d.dir.join("dest");
        let target = dest.join("file");
        fs::create_dir(&dest).unwrap();
        fs::write(&source, "original content").unwrap();
        d.driver
            .write
            .set_interceptor(Some(Arc::new(move |op, input, proceed| {
                if op == W::Install {
                    return if commit_before_error {
                        proceed(input)?;
                        Err("fixture did not receive the acknowledgement".into())
                    } else {
                        Err("CONFLICT: fixture refused install before writing".into())
                    };
                }
                proceed(input)
            })));
        let options = TransferOptions {
            paths: vec![s(&source)],
            directory: s(&dest),
            conflict: "rename".into(),
            cut: true,
        };
        let progress = Mutex::new(Vec::new());
        let error = transfer(&d.driver, &d.driver, &options, true, &|| Ok(()), &|patch| {
            progress.lock().unwrap().push(patch)
        })
        .expect_err(name);
        let progress = progress.into_inner().unwrap();
        let last = progress.last().unwrap();
        if commit_before_error {
            assert_eq!(last["phase"], "install-unknown");
            assert_eq!(last["target"], s(&target));
            assert_eq!(
                error,
                format!(
                    "無法確認副本是否已寫入；來源未刪除，請先檢查兩個路徑再重試。目的：{}；來源：{}；原因：fixture did not receive the acknowledgement",
                    s(&target),
                    s(&source)
                ),
                "{name}"
            );
            assert_eq!(fs::read_to_string(&target).unwrap(), "original content");
        } else {
            assert!(error.starts_with("CONFLICT:"), "{error}");
            assert!(!target.exists());
        }
        assert!(
            progress.iter().all(|p| p.get("copied").is_none()
                && p.get("completed").is_none()
                && p.get("retryBlocked").is_none()),
            "{name}: {progress:?}"
        );
        assert_eq!(fs::read_to_string(&source).unwrap(), "original content");
        assert!(staging_left(&dest).is_empty());
        // Retry sends the root again (it was not reported as installed).
        d.driver.write.set_interceptor(None);
        transfer(&d.driver, &d.driver, &options, true, &|| Ok(()), &|_| {})
            .unwrap_or_else(|error| panic!("{name}: retry failed: {error}"));
        assert!(!source.exists());
        assert_eq!(fs::read_to_string(&target).unwrap(), "original content");
        if commit_before_error {
            // The copy the uncertain install made stays; Retry made another.
            assert_eq!(entries(&dest), ["file", "file (copy 1)"], "{name}");
            assert_eq!(
                fs::read_to_string(dest.join("file (copy 1)")).unwrap(),
                "original content"
            );
        } else {
            assert_eq!(entries(&dest), ["file"], "{name}");
        }
    }
}

#[test]
fn overwrite_cut_keeps_sources_only_if_destination_names_actually_alias() {
    for ((name, profile, scripts), (left, right)) in STRATEGIES.iter().flat_map(|strategy| {
        [("Log", "log"), ("\u{c9}.log", "e\u{301}.LOG")].map(|names| (strategy, names))
    }) {
        let d = device_with(*profile, "local", scripts);
        for parent in ["a", "b", "dest", "probe"] {
            fs::create_dir(d.dir.join(parent)).unwrap();
        }
        let dest = d.dir.join("dest");
        let first = d.dir.join("a").join(left);
        let second = d.dir.join("b").join(right);
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        fs::write(d.dir.join("probe").join(left), "probe inside test fixture").unwrap();
        let aliases = d.dir.join("probe").join(right).exists();
        let options = TransferOptions {
            paths: vec![s(&first), s(&second)],
            directory: s(&dest),
            conflict: "overwrite".into(),
            cut: true,
        };
        let patches = Mutex::new(Vec::new());
        let result = transfer(&d.driver, &d.driver, &options, true, &|| Ok(()), &|patch| {
            patches.lock().unwrap().push(patch)
        });
        if aliases {
            let error = result.unwrap_err();
            assert_eq!(error, SAME_DESTINATION, "{name}");
            assert_eq!(fs::read_to_string(&first).unwrap(), "first");
            assert_eq!(fs::read_to_string(&second).unwrap(), "second");
            // Neither root completed or was reported as installed, so Retry
            // sends both again: refused again, both sources kept.
            assert!(
                patches
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|p| p.get("copied").is_none() && p.get("completed").is_none())
            );
            let retried = transfer(&d.driver, &d.driver, &options, true, &|| Ok(()), &|_| {});
            assert_eq!(retried.expect_err(name), SAME_DESTINATION);
            assert_eq!(fs::read_to_string(&first).unwrap(), "first");
            assert_eq!(fs::read_to_string(&second).unwrap(), "second");
        } else {
            result.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!first.exists() && !second.exists(), "{name}");
            assert_eq!(fs::read_to_string(dest.join(right)).unwrap(), "second");
        }
        assert_eq!(fs::read_to_string(dest.join(left)).unwrap(), "first");
    }
}

#[test]
fn overwrite_cut_checks_newly_visible_target_alias_before_removing_a_source() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let first = d.dir.join("first");
        let second = d.dir.join("second");
        let dest = d.dir.join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(&first, "first original").unwrap();
        fs::write(&second, "second original").unwrap();
        let installed = dest.join("first");
        let future = dest.join("second");
        // Model a second spelling becoming live only when the first name is
        // installed, using a temp hard link so this also runs on Linux.
        d.driver
            .write
            .set_interceptor(Some(Arc::new(move |op, input, proceed| {
                let result = proceed(input)?;
                if op == W::Install {
                    fs::hard_link(&installed, &future).unwrap();
                }
                Ok(result)
            })));
        let options = TransferOptions {
            paths: vec![s(&first), s(&second)],
            directory: s(&dest),
            conflict: "overwrite".into(),
            cut: true,
        };
        let patches = Mutex::new(Vec::new());
        let error = transfer(&d.driver, &d.driver, &options, true, &|| Ok(()), &|patch| {
            patches.lock().unwrap().push(patch)
        })
        .unwrap_err();
        assert_eq!(error, SAME_DESTINATION, "{name}");
        let patches = patches.into_inner().unwrap();
        assert!(
            patches
                .iter()
                .all(|p| p.get("copied").is_none() && p.get("completed").is_none()),
            "{name}: {patches:?}"
        );
        assert_eq!(fs::read_to_string(&first).unwrap(), "first original");
        assert_eq!(fs::read_to_string(&second).unwrap(), "second original");
        assert_eq!(
            fs::read_to_string(dest.join("first")).unwrap(),
            "first original"
        );
        // Retry sends both roots again and is refused before any write.
        d.driver.write.set_interceptor(None);
        let retried = transfer(&d.driver, &d.driver, &options, true, &|| Ok(()), &|_| {});
        assert_eq!(retried.expect_err(name), SAME_DESTINATION);
        assert_eq!(fs::read_to_string(&first).unwrap(), "first original");
        assert_eq!(fs::read_to_string(&second).unwrap(), "second original");
        assert_eq!(
            fs::read_to_string(dest.join("second")).unwrap(),
            "first original"
        );
    }
}

/// When the device cannot tell whether two destination entries are one, the
/// batch is still refused, but the message does not claim they are the same.
#[test]
fn overwrite_cut_refuses_with_an_unconfirmed_message_when_identity_is_unknown() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let first = d.dir.join("first");
        let second = d.dir.join("second");
        let dest = d.dir.join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        fs::write(dest.join("first"), "old first").unwrap();
        fs::write(dest.join("second"), "old second").unwrap();
        // The identity probe can name no entry: every present path is unknown.
        d.set_rewrite(|command| {
            if command.contains("shell-projection path identities:") {
                command
                    .replace("elif [ / -ef / ] 2>/dev/null; then", "elif false; then")
                    .replace(
                        "file_key() {",
                        "file_key() { return 1; }\nunused_file_key() {",
                    )
            } else {
                command.to_owned()
            }
        });
        let error = transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&first), s(&second)],
                directory: s(&dest),
                conflict: "overwrite".into(),
                cut: true,
            },
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_err();
        assert_ne!(error, SAME_DESTINATION, "{name}");
        assert_eq!(error, UNKNOWN_DESTINATION, "{name}");
        assert_eq!(fs::read_to_string(&first).unwrap(), "first");
        assert_eq!(fs::read_to_string(&second).unwrap(), "second");
        assert_eq!(fs::read_to_string(dest.join("first")).unwrap(), "old first");
        assert_eq!(
            fs::read_to_string(dest.join("second")).unwrap(),
            "old second"
        );
    }
}

#[test]
fn overwrite_cut_does_not_replace_a_pending_removals_copy() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        for parent in ["a", "b", "dest"] {
            fs::create_dir(d.dir.join(parent)).unwrap();
        }
        let first = d.dir.join("a/log");
        let second = d.dir.join("b/later");
        let dest = d.dir.join("dest");
        let copy = dest.join("log");
        fs::write(&first, "first").unwrap();
        fs::write(&copy, "first").unwrap();
        fs::hard_link(&copy, dest.join("later")).unwrap();
        fs::write(&second, "second").unwrap();
        let error = transfer_with_pending(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&second)],
                directory: s(&dest),
                conflict: "overwrite".into(),
                cut: true,
            },
            &[PendingRemoval {
                path: s(&first),
                target: s(&copy),
            }],
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_err();
        assert_eq!(error, SAME_DESTINATION, "{name}");
        assert_eq!(fs::read_to_string(&first).unwrap(), "first");
        assert_eq!(fs::read_to_string(&copy).unwrap(), "first");
        assert_eq!(fs::read_to_string(&second).unwrap(), "second");
    }
}

/// A file whose stat size is 0 although it has content (procfs files such as
/// /proc/version) is copied with its content, not verified as an empty file.
#[test]
fn transfer_copies_files_whose_stat_size_is_zero() {
    // Report size 0 for the pseudo file, as procfs does; reads still return
    // its content.
    let stat = "#!/bin/sh\ncase \"$*\" in *procfs-pseudo*) /usr/bin/stat \"$@\" | /usr/bin/sed '1s/^[0-9][0-9]*/0/';; *) exec /usr/bin/stat \"$@\";; esac\n";
    let ls = "#!/bin/sh\ncase \"$*\" in *procfs-pseudo*) /bin/ls \"$@\" | /usr/bin/awk '{ if ($1 ~ /^[0-9]+$/) $6 = 0; else $5 = 0; print }';; *) exec /bin/ls \"$@\";; esac\n";
    for (name, profile, scripts) in STRATEGIES {
        let wrapper = if *profile == Profile::Full {
            ("stat", stat)
        } else {
            ("ls", ls)
        };
        let scripts: Vec<_> = scripts.iter().copied().chain([wrapper]).collect();
        let d = device_with(*profile, "local", &scripts);
        let src = d.dir.join("proc");
        let dest = d.dir.join("dest");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dest).unwrap();
        let content = "Linux version 6.6.0 (builder@host) #1 SMP\n";
        let pseudo = src.join("procfs-pseudo-version");
        fs::write(&pseudo, content).unwrap();
        fs::write(src.join("empty"), "").unwrap();
        assert_eq!(d.stat(&pseudo)["size"], 0, "{name}");
        transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&src)],
                directory: s(&dest),
                conflict: "error".into(),
                cut: false,
            },
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            fs::read_to_string(dest.join("proc/procfs-pseudo-version")).unwrap(),
            content,
            "{name}"
        );
        assert_eq!(fs::read(dest.join("proc/empty")).unwrap(), b"", "{name}");
        // A cut verifies the source by its content read to the end, too.
        let moved = d.dir.join("moved");
        fs::create_dir(&moved).unwrap();
        transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&src)],
                directory: s(&moved),
                conflict: "error".into(),
                cut: true,
            },
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!src.exists(), "{name}");
        assert_eq!(
            fs::read_to_string(moved.join("proc/procfs-pseudo-version")).unwrap(),
            content,
            "{name}"
        );
    }
}

/// While a copy is verified, progress counts the bytes re-read (`verified` of
/// `verifyTotal`): the copy, and the source again when its signature is
/// metadata-only (above the PC hashing budget without a hash tool). Verifying
/// reports no more often than copying.
#[test]
fn transfer_reports_progress_while_verifying() {
    const CHUNK: usize = 256 * 1024;
    let size = 5 * CHUNK + 100;
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let src = d.dir.join("big.bin");
        let dest = d.dir.join("dest");
        fs::create_dir(&dest).unwrap();
        let content: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &content).unwrap();
        let patches = Mutex::new(Vec::<Value>::new());
        transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&src)],
                directory: s(&dest),
                conflict: "error".into(),
                cut: false,
            },
            true,
            &|| Ok(()),
            &|patch| patches.lock().unwrap().push(patch),
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(fs::read(dest.join("big.bin")).unwrap() == content, "{name}");
        let patches = patches.into_inner().unwrap();
        let copying = patches.iter().filter(|p| p["phase"] == "copying").count();
        assert_eq!(copying, 6, "{name}");
        let start = patches
            .iter()
            .position(|p| p["phase"] == "verifying")
            .unwrap_or_else(|| panic!("{name}: no verifying phase"));
        let reread = *name == "openwrt without hash tools";
        let total = if reread { 2 * size } else { size } as u64;
        assert_eq!(patches[start]["verified"], 0, "{name}");
        assert_eq!(patches[start]["verifyTotal"], total, "{name}");
        assert_eq!(patches[start]["bytes"], size as u64, "{name}");
        let verified: Vec<u64> = patches[start + 1..]
            .iter()
            .take_while(|p| p.as_object().unwrap().keys().eq(["verified"]))
            .map(|p| p["verified"].as_u64().unwrap())
            .collect();
        // Every second chunk and the end of each read: 2 and 4 chunks, the size.
        let pass =
            |before: u64| [2 * CHUNK as u64, 4 * CHUNK as u64, size as u64].map(|n| before + n);
        let mut expected = pass(0).to_vec();
        if reread {
            expected.extend(pass(size as u64));
        }
        assert_eq!(verified, expected, "{name}");
        assert!(verified.len() <= copying, "{name}");
        assert!(
            patches[start + 1 + verified.len()..]
                .iter()
                .all(|p| p.get("verified").is_none()),
            "{name}"
        );
    }
}

/// chmod re-tests the type and signature of the entry in the command that
/// changes the mode: an entry replaced by a symbolic link after the check is
/// refused instead of changing the mode of the link's target.
#[test]
fn chmod_refuses_an_entry_replaced_after_its_check() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let victim = d.dir.join("victim");
        fs::write(&victim, "another file").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).unwrap();
        let other = d.dir.join("other dir");
        fs::create_dir(&other).unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o700)).unwrap();
        let file = d.dir.join("f");
        fs::write(&file, "mine").unwrap();
        let dir = d.dir.join("sub");
        fs::create_dir(&dir).unwrap();
        // Unchanged entries accept their own signatures.
        for path in [&dir, &file] {
            let st = d.stat(path);
            d.driver
                .write
                .invoke(
                    W::Chmod,
                    json!({"path":s(path),"mode":"750","signature":st["signature"]}),
                )
                .unwrap_or_else(|e| panic!("{name} {path:?}: {e}"));
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o750, "{name}");
        }
        for (path, target) in [(&file, &victim), (&dir, &other)] {
            let st = d.stat(path);
            let chmod = format!("chmod 755 {}", quote(&s(path)));
            let (replaced, link) = (path.clone(), target.clone());
            let mut fired = false;
            d.set_hook(move |command| {
                if !fired && command.contains(&chmod) {
                    fired = true;
                    if replaced.is_dir() {
                        fs::remove_dir(&replaced).unwrap();
                    } else {
                        fs::remove_file(&replaced).unwrap();
                    }
                    std::os::unix::fs::symlink(&link, &replaced).unwrap();
                }
            });
            let result = d.driver.write.invoke(
                W::Chmod,
                json!({"path":s(path),"mode":"755","signature":st["signature"]}),
            );
            assert_ne!(
                fs::metadata(target).unwrap().mode() & 0o777,
                0o755,
                "{name}: chmod followed the link to {target:?}"
            );
            let refused = result.unwrap_err();
            assert!(refused.starts_with("CONFLICT"), "{name}: {refused}");
        }
    }
}

/// files.create never opens an existing entry: with noclobber the shell
/// still writes into an existing FIFO or device.
#[test]
fn create_never_writes_into_an_existing_fifo() {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let floor: &[Strategy] = &[("floor (no ln)", Profile::Floor, &[])];
    for (name, profile, scripts) in STRATEGIES.iter().chain(floor) {
        let d = device_with(*profile, "local", scripts);
        let fifo = d.dir.join("fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        // A reader that does not block, so a writer would not block either.
        let mut reader = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        let result = d
            .driver
            .write
            .invoke(W::Create, json!({"path":s(&fifo),"content":"secret\n"}));
        let mut received = Vec::new();
        match reader.read_to_end(&mut received) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => panic!("{name}: {e}"),
        }
        assert!(
            received.is_empty(),
            "{name}: the FIFO received {received:?}"
        );
        let refused = result.unwrap_err();
        assert!(refused.starts_with("CONFLICT"), "{name}: {refused}");
        assert!(staging_left(&d.dir).is_empty(), "{name}");
    }
}

/// files.create publishes the content only when all of it was written: a
/// write that fails part way (a full filesystem) leaves nothing at the name.
#[test]
fn failed_create_leaves_nothing_at_the_name() {
    let floor: &[Strategy] = &[("floor (no ln)", Profile::Floor, &[])];
    for (name, profile, scripts) in STRATEGIES.iter().chain(floor) {
        let d = device_with(*profile, "local", scripts);
        let bin = d.dir.parent().unwrap().join(".bin");
        let armed = d.dir.parent().unwrap().join("cat-fails");
        // While armed, `cat` reading standard input writes 3 bytes and fails.
        let _ = fs::remove_file(bin.join("cat"));
        fs::write(
            bin.join("cat"),
            format!(
                "#!/bin/sh\nif [ $# -eq 0 ] && [ -e {} ]; then /usr/bin/head -c 3; exit 1; fi\nexec /bin/cat \"$@\"\n",
                quote(&s(&armed))
            ),
        )
        .unwrap();
        fs::set_permissions(bin.join("cat"), fs::Permissions::from_mode(0o755)).unwrap();
        let path = d.dir.join("new file");
        fs::write(&armed, "").unwrap();
        let failed = d.driver.write.invoke(
            W::Create,
            json!({"path":s(&path),"content":"complete content\n"}),
        );
        fs::remove_file(&armed).unwrap();
        assert!(
            !path.exists() && !path.is_symlink(),
            "{name}: a partial file was left at the name: {:?}",
            fs::read(&path)
        );
        assert!(failed.is_err(), "{name}");
        assert!(staging_left(&d.dir).is_empty(), "{name}");
        let created = d
            .driver
            .write
            .invoke(
                W::Create,
                json!({"path":s(&path),"content":"complete content\n"}),
            )
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(created["content"], "complete content\n", "{name}");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600, "{name}");
        assert!(staging_left(&d.dir).is_empty(), "{name}");
    }
}

/// A file the content search cannot read may hide the only match: the result
/// says so. The host-side search also marks it incomplete.
#[test]
fn content_search_reports_unreadable_files() {
    for profile in [
        Profile::Full,
        Profile::OpenWrt,
        Profile::Minimal,
        Profile::Floor,
    ] {
        let d = device(profile, "local");
        let w = d.dir.clone();
        fs::write(w.join("visible"), "nothing here\n").unwrap();
        fs::write(w.join("locked"), "needle\n").unwrap();
        fs::set_permissions(w.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let found = d.search(&w, "needle", "content", json!({}));
        fs::set_permissions(w.join("locked"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(names(&found).is_empty(), "{profile:?}: {found}");
        if found.get("budget").is_some() {
            assert_eq!(found["budget"]["skippedUnreadable"], 1, "{profile:?}");
            assert_eq!(found["truncated"], true, "{profile:?}: {found}");
        }
        assert!(
            found["warning"].as_str().unwrap().contains("locked"),
            "{profile:?}: {found}"
        );
    }
}

/// Two sources with the same name cannot share one destination entry: such a
/// batch is refused before anything is copied, so the second never
/// overwrites the first (and a cut never removes both sources). Each item
/// gets its own name with rename.
#[test]
fn transfer_refuses_two_sources_with_one_destination_name() {
    use shell_projection_core::file_jobs::{PendingRemoval, transfer_with_pending};
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let a = d.dir.join("a");
        let b = d.dir.join("b");
        let dest = d.dir.join("dest");
        for directory in [&a, &b, &dest] {
            fs::create_dir(directory).unwrap();
        }
        fs::write(a.join("config"), "from a").unwrap();
        fs::write(b.join("config"), "from b").unwrap();
        let options = |paths: Vec<String>, conflict: &str, cut: bool| TransferOptions {
            paths,
            directory: s(&dest),
            conflict: conflict.into(),
            cut,
        };
        let both = vec![s(&a.join("config")), s(&b.join("config"))];
        for conflict in ["overwrite", "error", "skip"] {
            for cut in [false, true] {
                let refused = transfer(
                    &d.driver,
                    &d.driver,
                    &options(both.clone(), conflict, cut),
                    true,
                    &|| Ok(()),
                    &|_| {},
                )
                .expect_err(name);
                assert!(
                    refused.starts_with("INVALID_REQUEST"),
                    "{name} {conflict} {cut}: {refused}"
                );
                assert_eq!(fs::read_to_string(a.join("config")).unwrap(), "from a");
                assert_eq!(fs::read_to_string(b.join("config")).unwrap(), "from b");
                assert!(
                    fs::read_dir(&dest).unwrap().next().is_none(),
                    "{name} {conflict} {cut}: something was copied"
                );
            }
        }
        // Retry of a cut whose copy of a/config was installed: another root
        // may not overwrite that copy.
        fs::write(dest.join("config"), "from a").unwrap();
        let refused = transfer_with_pending(
            &d.driver,
            &d.driver,
            &options(vec![s(&b.join("config"))], "overwrite", true),
            &[PendingRemoval {
                path: s(&a.join("config")),
                target: s(&dest.join("config")),
            }],
            true,
            &|| Ok(()),
            &|_| {},
        )
        .expect_err(name);
        assert!(refused.starts_with("INVALID_REQUEST"), "{name}: {refused}");
        assert_eq!(fs::read_to_string(a.join("config")).unwrap(), "from a");
        assert_eq!(fs::read_to_string(b.join("config")).unwrap(), "from b");
        assert_eq!(fs::read_to_string(dest.join("config")).unwrap(), "from a");
        // An alternate parent names the same pending copy. Detect the
        // collision before removing either original.
        let view = d.dir.join("view");
        std::os::unix::fs::symlink(&d.dir, &view).unwrap();
        let refused = transfer_with_pending(
            &d.driver,
            &d.driver,
            &options(vec![s(&b.join("config"))], "overwrite", true),
            &[PendingRemoval {
                path: s(&a.join("config")),
                target: s(&view.join("dest/config")),
            }],
            true,
            &|| Ok(()),
            &|_| {},
        )
        .expect_err(name);
        assert!(refused.starts_with("INVALID_REQUEST"), "{name}: {refused}");
        assert_eq!(fs::read_to_string(dest.join("config")).unwrap(), "from a");
        assert_eq!(fs::read_to_string(b.join("config")).unwrap(), "from b");
        assert_eq!(fs::read_to_string(a.join("config")).unwrap(), "from a");
        fs::remove_file(dest.join("config")).unwrap();
        // With rename each source gets its own name.
        transfer(
            &d.driver,
            &d.driver,
            &options(both.clone(), "rename", true),
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!a.join("config").exists() && !b.join("config").exists());
        assert_eq!(fs::read_to_string(dest.join("config")).unwrap(), "from a");
        assert_eq!(
            fs::read_to_string(dest.join("config (copy 1)")).unwrap(),
            "from b"
        );
    }
}

/// The destination folder can be the source's own folder (or a folder inside
/// the source) reached through a symbolic link. Pasting there is refused like
/// pasting into the original folder: installing would replace the source with
/// its copy, and finishing the cut would then delete the only copy.
#[test]
fn paste_into_the_source_folder_through_a_symbolic_link_is_refused() {
    use shell_projection_core::file_jobs::{PendingRemoval, transfer_with_pending};
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let disk = d.dir.join("disk");
        let work = disk.join("work");
        fs::create_dir_all(&work).unwrap();
        let view = d.dir.join("view");
        std::os::unix::fs::symlink(&disk, &view).unwrap();
        let file = work.join("a");
        fs::write(&file, "only copy").unwrap();
        let options =
            |paths: Vec<String>, directory: PathBuf, conflict: &str, cut: bool| TransferOptions {
                paths,
                directory: s(&directory),
                conflict: conflict.into(),
                cut,
            };
        for cut in [false, true] {
            let refused = transfer(
                &d.driver,
                &d.driver,
                &options(vec![s(&file)], view.join("work"), "overwrite", cut),
                true,
                &|| Ok(()),
                &|_| {},
            )
            .expect_err(name);
            assert!(
                refused.starts_with("INVALID_REQUEST"),
                "{name} {cut}: {refused}"
            );
            assert_eq!(fs::read_to_string(&file).unwrap(), "only copy", "{name}");
        }
        // Retry of such a cut: the source and the "copy" are one entry.
        let refused = transfer_with_pending(
            &d.driver,
            &d.driver,
            &options(vec![], view.join("work"), "overwrite", true),
            &[PendingRemoval {
                path: s(&file),
                target: s(&view.join("work/a")),
            }],
            true,
            &|| Ok(()),
            &|_| {},
        )
        .expect_err(name);
        assert!(refused.starts_with("INVALID_REQUEST"), "{name}: {refused}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "only copy", "{name}");
        // A folder pasted into its own subfolder through the link.
        let tree = disk.join("tree");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::write(tree.join("sub/f"), "f").unwrap();
        for cut in [false, true] {
            let refused = transfer(
                &d.driver,
                &d.driver,
                &options(vec![s(&tree)], view.join("tree/sub"), "rename", cut),
                true,
                &|| Ok(()),
                &|_| {},
            )
            .expect_err(name);
            assert!(
                refused.starts_with("INVALID_REQUEST"),
                "{name} {cut}: {refused}"
            );
            let names: Vec<_> = fs::read_dir(tree.join("sub"))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            assert_eq!(names, ["f"], "{name} {cut}");
        }
        // Another folder reached through the same link is a valid destination.
        fs::create_dir(disk.join("other")).unwrap();
        transfer(
            &d.driver,
            &d.driver,
            &options(vec![s(&file)], view.join("other"), "error", true),
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!file.exists(), "{name}");
        assert_eq!(
            fs::read_to_string(disk.join("other/a")).unwrap(),
            "only copy"
        );
    }
}

/// Transfers keep the whole mode, setuid, setgid and sticky bits included,
/// for files and folders.
#[test]
fn transfers_keep_setuid_setgid_and_sticky_bits() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let tree = d.dir.join("shared");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::write(tree.join("tool"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(tree.join("tool"), fs::Permissions::from_mode(0o4755)).unwrap();
        fs::set_permissions(tree.join("sub"), fs::Permissions::from_mode(0o1750)).unwrap();
        fs::set_permissions(&tree, fs::Permissions::from_mode(0o1777)).unwrap();
        let dest = d.dir.join("dest");
        fs::create_dir(&dest).unwrap();
        transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&tree)],
                directory: s(&dest),
                conflict: "error".into(),
                cut: true,
            },
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!tree.exists(), "{name}");
        let mode = |p: PathBuf| fs::metadata(p).unwrap().mode() & 0o7777;
        assert_eq!(mode(dest.join("shared")), 0o1777, "{name}");
        assert_eq!(mode(dest.join("shared/sub")), 0o1750, "{name}");
        assert_eq!(mode(dest.join("shared/tool")), 0o4755, "{name}");
    }
}

/// A save re-tests, in the command that publishes the new content, that the
/// file still holds the content its version was read from. An in-place edit
/// made while the new content is uploaded (same size, same inode, same
/// second) is not overwritten, whichever hash tools the device has.
#[test]
fn save_refuses_an_edit_made_while_its_content_is_uploaded() {
    // A stat whose fields never change, like a seconds-resolution target.
    const FROZEN: &str = "#!/bin/sh\nprintf '%s\\n' '4 1700000000 1700000000 42 644 501 20|2023-11-14 22:13:20.000000000 +0000|2023-11-14 22:13:20.000000000 +0000'\n";
    let cases: [Strategy; 7] = [
        ("native", Profile::Full, &[]),
        ("native without hash tools", Profile::Full, HASHLESS),
        (
            "native whole-second without hash tools",
            Profile::Full,
            &[("stat", FROZEN), ("sha256sum", ""), ("md5sum", "")],
        ),
        ("openwrt", Profile::OpenWrt, &[]),
        (
            "openwrt with md5sum only",
            Profile::OpenWrt,
            &[("sha256sum", "")],
        ),
        ("openwrt without hash tools", Profile::OpenWrt, HASHLESS),
        ("minimal", Profile::Minimal, &[]),
    ];
    let second = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let touch = move |p: &Path| {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(second)
            .unwrap();
    };
    for (name, profile, scripts) in cases {
        let d = device_with(profile, "local", scripts);
        let path = d.dir.join("config");
        fs::write(&path, "port=1\n").unwrap();
        touch(&path);
        let version = |d: &Device| {
            d.driver
                .read
                .invoke(R::Read, json!(s(&path)))
                .unwrap()
                .json()
                .unwrap()["version"]
                .clone()
        };
        let read = version(&d);
        let edited = path.clone();
        let mut fired = false;
        d.set_hook(move |command| {
            if !fired && command.contains("cat > ") && command.contains("mv -f") {
                fired = true;
                // Another writer edits the file in place while the new
                // content is uploaded: same size, inode and mtime second.
                fs::write(&edited, "port=2\n").unwrap();
                touch(&edited);
            }
        });
        let result = d.driver.write.invoke(
            W::Save,
            json!({"path":s(&path),"content":"port=3333\n","version":read}),
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "port=2\n",
            "{name}: the edit was overwritten"
        );
        let error = result.expect_err(name);
        assert!(error.starts_with("CONFLICT"), "{name}: {error}");
        assert!(staging_left(&d.dir).is_empty(), "{name}");
        // Without an edit the save goes through.
        d.set_hook(|_| {});
        let read = version(&d);
        d.driver
            .write
            .invoke(
                W::Save,
                json!({"path":s(&path),"content":"port=4444\n","version":read}),
            )
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "port=4444\n", "{name}");
        assert!(staging_left(&d.dir).is_empty(), "{name}");
    }
}

/// `files.stat` with an object input needs `path`; without it the request
/// is invalid (it must not panic).
#[test]
fn stat_without_a_path_is_an_invalid_request() {
    for profile in [Profile::Full, Profile::OpenWrt] {
        let d = device(profile, "local");
        for input in [json!({}), json!({"strong":true}), json!({"path":null})] {
            let Err(error) = d.driver.read.invoke(R::Stat, input.clone()) else {
                panic!("{profile:?} {input}: accepted");
            };
            assert!(
                error.starts_with("INVALID_REQUEST"),
                "{profile:?} {input}: {error}"
            );
        }
    }
}

/// Progress events of a transfer, collected for assertions.
#[derive(Default)]
struct Events(Mutex<Vec<Value>>);
impl Events {
    fn push(&self, event: Value) {
        self.0.lock().unwrap().push(event);
    }
    fn all(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }
    /// Roots whose copy was installed but whose cut did not complete: what
    /// the renderer's Retry sends back as `finish`.
    fn pending(&self) -> Vec<shell_projection_core::file_jobs::PendingRemoval> {
        let all = self.all();
        all.iter()
            .filter(|e| e["copied"].is_string())
            .filter(|e| !all.iter().any(|c| c["completed"] == e["copied"]))
            .map(|e| shell_projection_core::file_jobs::PendingRemoval {
                path: e["copied"].as_str().unwrap().into(),
                target: e["target"].as_str().unwrap().into(),
            })
            .collect()
    }
    fn warnings(&self) -> Vec<String> {
        self.all()
            .iter()
            .filter_map(|e| e["warning"].as_str().map(str::to_owned))
            .collect()
    }
}
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A cut between two sessions that reach one device (two SSH profiles, or
/// SSH and serial) cannot compare the two paths on the device. Before the
/// source is removed it must be proven to be a different entry from its
/// copy: otherwise comparing the source with "its copy" compares it with
/// itself, and removing it deletes the only copy.
#[test]
fn cross_session_cut_never_deletes_a_source_that_is_its_own_copy() {
    use shell_projection_core::file_jobs::{PendingRemoval, transfer_with_pending};
    for (name, profile, scripts) in STRATEGIES {
        // The source session and, on the same machine, a destination session
        // with another tool set.
        let a = device_with(*profile, "local", scripts);
        let b = device(
            if *profile == Profile::Full {
                Profile::OpenWrt
            } else {
                Profile::Full
            },
            "local",
        );
        let work = a.dir.join("x");
        fs::create_dir(&work).unwrap();
        let file = work.join("a");
        fs::write(&file, "only copy").unwrap();
        let view = a.dir.join("view");
        std::os::unix::fs::symlink(&a.dir, &view).unwrap();
        let options = |paths: Vec<String>, directory: &Path, conflict: &str| TransferOptions {
            paths,
            directory: s(directory),
            conflict: conflict.into(),
            cut: true,
        };
        let finish = |root: &Path, target: &Path| {
            transfer_with_pending(
                &a.driver,
                &b.driver,
                &options(vec![], &work, "rename"),
                &[PendingRemoval {
                    path: s(root),
                    target: s(target),
                }],
                false,
                &|| Ok(()),
                &|_| {},
            )
        };

        // Cut `x/a` into `x` through the other session, overwriting: the
        // "existing destination" is the source itself.
        let events = Events::default();
        let first = transfer(
            &a.driver,
            &b.driver,
            &options(vec![s(&file)], &work, "overwrite"),
            false,
            &|| Ok(()),
            &|e| events.push(e),
        );
        assert_eq!(
            fs::read_to_string(&file).ok().as_deref(),
            Some("only copy"),
            "{name}: the first pass deleted the only copy: {first:?}"
        );
        assert!(first.is_err(), "{name}");
        // Its Retry finishes the removal of every root that was copied.
        let pending = events.pending();
        if !pending.is_empty() {
            let retried = transfer_with_pending(
                &a.driver,
                &b.driver,
                &options(vec![], &work, "overwrite"),
                &pending,
                false,
                &|| Ok(()),
                &|_| {},
            );
            assert_eq!(
                fs::read_to_string(&file).ok().as_deref(),
                Some("only copy"),
                "{name}: Retry deleted the only copy: {retried:?}"
            );
            let error = retried.expect_err(name);
            assert!(error.starts_with("CONFLICT"), "{name}: {error}");
        }
        // A pending root whose target is the source itself, by its own name
        // or through a symbolic link.
        for target in [file.clone(), view.join("x/a")] {
            let refused = finish(&file, &target);
            assert_eq!(
                fs::read_to_string(&file).ok().as_deref(),
                Some("only copy"),
                "{name} {target:?}: the only copy was deleted: {refused:?}"
            );
            let error = refused.expect_err(name);
            assert!(error.starts_with("CONFLICT"), "{name}: {error}");
            assert_eq!(entries(&work), ["a"], "{name}: something was left");
        }
        // The same for a folder.
        let tree = work.join("tree");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::write(tree.join("f"), "f").unwrap();
        fs::write(tree.join("sub/g"), "g").unwrap();
        let refused = finish(&tree, &view.join("x/tree")).expect_err(name);
        assert!(refused.starts_with("CONFLICT"), "{name}: {refused}");
        assert_eq!(fs::read_to_string(tree.join("sub/g")).unwrap(), "g");
        assert_eq!(fs::read_to_string(tree.join("f")).unwrap(), "f");
        assert_eq!(entries(&tree), ["f", "sub"], "{name}");
        assert_eq!(entries(&work), ["a", "tree"], "{name}");

        // A target that is another name of the same file (a hard link) keeps
        // the data when the source name is removed.
        let other = a.dir.join("other");
        fs::create_dir(&other).unwrap();
        fs::hard_link(&file, other.join("a")).unwrap();
        finish(&file, &other.join("a")).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!file.exists(), "{name}");
        assert_eq!(fs::read_to_string(other.join("a")).unwrap(), "only copy");

        // Distinct entries: a cut between the sessions moves the tree.
        let dest = a.dir.join("dest");
        fs::create_dir(&dest).unwrap();
        transfer(
            &a.driver,
            &b.driver,
            &options(vec![s(&tree)], &dest, "error"),
            false,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!tree.exists(), "{name}");
        assert_eq!(fs::read_to_string(dest.join("tree/sub/g")).unwrap(), "g");
        assert_eq!(entries(&dest.join("tree")), ["f", "sub"], "{name}");
        assert!(entries(&work).is_empty(), "{name}: {:?}", entries(&work));
        // Retry of a cut whose copy is a distinct entry removes the source.
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("f"), "f").unwrap();
        let copy = a.dir.join("copy");
        fs::create_dir_all(copy.join("tree")).unwrap();
        fs::write(copy.join("tree/f"), "f").unwrap();
        finish(&tree, &copy.join("tree")).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!tree.exists(), "{name}");
        assert_eq!(fs::read_to_string(copy.join("tree/f")).unwrap(), "f");
        assert!(entries(&work).is_empty(), "{name}: {:?}", entries(&work));
    }
}

/// `stat` and `ls` wrappers that report a foreign owner (uid 4242) for paths
/// under a folder named `foreign-uid`, and a foreign group (gid 4243) under
/// `foreign-gid`, as for files of another user read by a root session.
const FOREIGN_STAT: &str = "#!/bin/sh\ncase \"$*\" in *foreign-uid*) /usr/bin/stat \"$@\" | /usr/bin/sed '1s/^\\([0-9]* [0-9]* [0-9]* [0-9]* [0-7]*\\) [0-9]* \\([0-9]*\\)|/\\1 4242 \\2|/';; *foreign-gid*) /usr/bin/stat \"$@\" | /usr/bin/sed '1s/^\\([0-9]* [0-9]* [0-9]* [0-9]* [0-7]* [0-9]*\\) [0-9]*|/\\1 4243|/';; *) exec /usr/bin/stat \"$@\";; esac\n";
const FOREIGN_LS: &str = "#!/bin/sh\ncase \"$*\" in *foreign-uid*) /bin/ls \"$@\" | /usr/bin/awk '{ if ($1 ~ /^[0-9]+$/) $4 = 4242; else $3 = 4242; print }';; *foreign-gid*) /bin/ls \"$@\" | /usr/bin/awk '{ if ($1 ~ /^[0-9]+$/) $5 = 4243; else $4 = 4243; print }';; *) exec /bin/ls \"$@\";; esac\n";

/// A copy belongs to the login user. A setuid bit is kept only when the copy
/// has the source's owner, a setgid bit on a file only when it has the
/// source's group; otherwise the bit is dropped and the job warns. Directory
/// setgid and sticky bits are kept.
#[test]
fn transfers_keep_setuid_and_setgid_only_for_the_same_owner() {
    for (name, profile, scripts) in STRATEGIES {
        let wrapper = if *profile == Profile::Full {
            ("stat", FOREIGN_STAT)
        } else {
            ("ls", FOREIGN_LS)
        };
        let scripts: Vec<_> = scripts.iter().copied().chain([wrapper]).collect();
        let d = device_with(*profile, "local", &scripts);
        let uid = d.dir.join("foreign-uid");
        let gid = d.dir.join("foreign-gid");
        fs::create_dir(&uid).unwrap();
        fs::create_dir_all(gid.join("tree/shared")).unwrap();
        let set = |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        fs::write(uid.join("tool"), "#!/bin/sh\n").unwrap();
        set(&uid.join("tool"), 0o4755);
        fs::write(uid.join("group-tool"), "#!/bin/sh\n").unwrap();
        set(&uid.join("group-tool"), 0o2755);
        fs::write(gid.join("tree/both"), "#!/bin/sh\n").unwrap();
        set(&gid.join("tree/both"), 0o6755);
        set(&gid.join("tree/shared"), 0o3770);
        set(&gid.join("tree"), 0o2775);
        assert_eq!(d.stat(&uid.join("tool"))["uid"], "4242", "{name}");
        assert_eq!(d.stat(&gid.join("tree"))["gid"], "4243", "{name}");
        let dest = d.dir.join("dest");
        fs::create_dir(&dest).unwrap();
        let events = Events::default();
        transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![
                    s(&uid.join("tool")),
                    s(&uid.join("group-tool")),
                    s(&gid.join("tree")),
                ],
                directory: s(&dest),
                conflict: "error".into(),
                cut: true,
            },
            true,
            &|| Ok(()),
            &|e| events.push(e),
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        let mode = |p: PathBuf| fs::metadata(p).unwrap().mode() & 0o7777;
        assert_eq!(mode(dest.join("tool")), 0o755, "{name}");
        assert_eq!(mode(dest.join("group-tool")), 0o2755, "{name}");
        assert_eq!(mode(dest.join("tree/both")), 0o4755, "{name}");
        assert_eq!(mode(dest.join("tree/shared")), 0o3770, "{name}");
        assert_eq!(mode(dest.join("tree")), 0o2775, "{name}");
        // Dropping a bit is reported, and is not a reason to keep the source.
        assert!(!uid.join("tool").exists() && !gid.join("tree").exists());
        let warnings = events.warnings();
        assert_eq!(warnings.len(), 2, "{name}: {warnings:?}");
        assert!(
            warnings[0].contains("setuid") && warnings[0].ends_with(&s(&uid.join("tool"))),
            "{name}: {warnings:?}"
        );
        assert!(
            warnings[1].contains("setgid") && warnings[1].ends_with(&s(&gid.join("tree/both"))),
            "{name}: {warnings:?}"
        );
    }
}

/// A device (a file system) can accept `chmod` and silently not apply a bit.
/// A cut compares the mode the copy got with the intended one and keeps the
/// source when they differ.
#[test]
fn cut_keeps_the_source_when_the_copy_did_not_get_its_mode() {
    // A chmod that drops setuid, setgid and sticky without failing.
    let chmod = "#!/bin/sh\nm=$1; shift\ncase $m in [0-7][0-7][0-7][0-7]) m=${m#?};; esac\nexec /bin/chmod \"$m\" \"$@\"\n";
    for (name, profile, scripts) in STRATEGIES {
        let scripts: Vec<_> = scripts.iter().copied().chain([("chmod", chmod)]).collect();
        let d = device_with(*profile, "local", &scripts);
        let src = d.dir.join("src");
        let dest = d.dir.join("dest");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dest).unwrap();
        let tool = src.join("tool");
        fs::write(&tool, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o4755)).unwrap();
        let events = Events::default();
        let options = |cut: bool| TransferOptions {
            paths: vec![s(&tool)],
            directory: s(&dest),
            conflict: "rename".into(),
            cut,
        };
        let result = transfer(
            &d.driver,
            &d.driver,
            &options(true),
            true,
            &|| Ok(()),
            &|e| events.push(e),
        );
        assert!(tool.exists(), "{name}: the source was removed: {result:?}");
        assert_eq!(fs::metadata(&tool).unwrap().mode() & 0o7777, 0o4755);
        let error = result.expect_err(name);
        assert!(error.starts_with("CONFLICT"), "{name}: {error}");
        let warnings = events.warnings();
        assert!(
            warnings.len() == 1 && warnings[0].contains("4755") && warnings[0].contains("755"),
            "{name}: {warnings:?}"
        );
        // The copy is reported as installed and Retry is offered: Retry is
        // the user accepting the warning, so it only finishes the removal.
        let all = events.all();
        let copied: Vec<_> = all.iter().filter_map(|e| e.get("copied")).collect();
        assert_eq!(copied, [&json!(s(&tool))], "{name}");
        assert!(
            all.iter().all(|e| e.get("retryBlocked").is_none()),
            "{name}: {all:?}"
        );
        // The copy stays, as for every failed cut; a copy only warns.
        assert_eq!(entries(&dest), ["tool"], "{name}");
        let events = Events::default();
        transfer(
            &d.driver,
            &d.driver,
            &options(false),
            true,
            &|| Ok(()),
            &|e| events.push(e),
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(events.warnings().len(), 1, "{name}");
        assert_eq!(entries(&dest), ["tool", "tool (copy 1)"], "{name}");
        // Retry finishes the removal without comparing modes again.
        transfer_with_pending(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: Vec::new(),
                ..options(true)
            },
            &[PendingRemoval {
                path: s(&tool),
                target: s(&dest.join("tool")),
            }],
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: Retry did not finish the cut: {e}"));
        assert!(!tool.exists(), "{name}: Retry kept the source");
        assert_eq!(entries(&dest), ["tool", "tool (copy 1)"], "{name}");
        assert_eq!(
            fs::read_to_string(dest.join("tool")).unwrap(),
            "#!/bin/sh\n"
        );
    }
}

/// An overwrite cut proves its destination names are distinct entries with
/// one device command per check (the identity script reads the whole list),
/// not one per pair of names: on a serial device every command costs a
/// round trip and an upload of the script.
#[test]
fn overwrite_cut_compares_destination_identities_in_one_command_per_check() {
    const ITEMS: usize = 50;
    for (name, profile, scripts) in STRATEGIES {
        for existing in [false, true] {
            let d = device_with(*profile, "local", scripts);
            let src = d.dir.join("src");
            let dest = d.dir.join("dest");
            fs::create_dir(&src).unwrap();
            fs::create_dir(&dest).unwrap();
            let item = |i: usize| format!("item{i:02}");
            let paths: Vec<_> = (0..ITEMS)
                .map(|i| {
                    fs::write(src.join(item(i)), format!("new {i}")).unwrap();
                    if existing {
                        fs::write(dest.join(item(i)), format!("old {i}")).unwrap();
                    }
                    s(&src.join(item(i)))
                })
                .collect();
            d.log.lock().unwrap().clear();
            transfer(
                &d.driver,
                &d.driver,
                &TransferOptions {
                    paths,
                    directory: s(&dest),
                    conflict: "overwrite".into(),
                    cut: true,
                },
                true,
                &|| Ok(()),
                &|_| {},
            )
            .unwrap_or_else(|e| panic!("{name} existing={existing}: {e}"));
            let probes = d
                .log
                .lock()
                .unwrap()
                .iter()
                .filter(|command| command.contains("path_state() ("))
                .count();
            // The home check, the existing names, and one per installed item
            // against the names after it.
            assert!(
                probes <= ITEMS + 1,
                "{name} existing={existing}: {probes} identity commands for {ITEMS} items"
            );
            for i in 0..ITEMS {
                assert_eq!(
                    fs::read_to_string(dest.join(item(i))).unwrap(),
                    format!("new {i}"),
                    "{name}"
                );
            }
            assert_eq!(fs::read_dir(&src).unwrap().count(), 0, "{name}");
        }
    }
}

/// The save strategies without a device hash tool, with the most a device
/// copy may hold: `head -c` (1 MiB + 1 byte), `dd` (1 MiB + one 1 KiB block)
/// and the floor without head, dd or cmp (`ulimit -f 2049`, in 512- or
/// 1024-byte blocks depending on the shell).
/// A save strategy and the most bytes its device copy may hold.
type BoundedSave = (
    &'static str,
    Profile,
    &'static [(&'static str, &'static str)],
    u64,
);
const HASHLESS_SAVES: &[BoundedSave] = &[
    (
        "native without hash tools",
        Profile::Full,
        HASHLESS,
        1024 * 1024 + 1,
    ),
    (
        "native without hash tools or head",
        Profile::Full,
        &[("sha256sum", ""), ("md5sum", ""), ("head", "")],
        1024 * 1024 + 1024,
    ),
    (
        "openwrt without hash tools",
        Profile::OpenWrt,
        HASHLESS,
        1024 * 1024 + 1,
    ),
    ("floor", Profile::Floor, &[], 2049 * 1024),
];

/// Without sha256sum and md5sum a save first copies the file on the device.
/// That copy is bounded by what it copies, not by an earlier size check: a
/// file that grew after its size was read never fills the device's file
/// system.
#[test]
fn save_without_hash_tools_bounds_its_device_copy() {
    for (name, profile, scripts, bound) in HASHLESS_SAVES {
        let tmp = tempfile::tempdir().unwrap();
        let removed = tmp.path().join("removed");
        // `wc` that reports a big input as 10 bytes (the file grew after
        // `wc` read it), and `rm` that records the size of each staging file
        // it removes.
        let wc = "#!/bin/sh\nn=$(/usr/bin/wc \"$@\") || exit; set -- $n; if [ \"$1\" -gt 3000000 ]; then echo 10; else echo \"$1\"; fi\n";
        let rm = format!(
            "#!/bin/sh\nfor a do case $a in */.shell-projection-*) [ -f \"$a\" ] && /usr/bin/wc -c < \"$a\" >> {};; esac; done\nexec /bin/rm \"$@\"\n",
            quote(&s(&removed))
        );
        let scripts: Vec<_> = scripts
            .iter()
            .copied()
            .chain([("wc", wc), ("rm", rm.as_str())])
            .collect();
        let d = device_with(*profile, "local", &scripts);
        let path = d.dir.join("log");
        fs::write(&path, "port=1\n").unwrap();
        let version = d
            .driver
            .read
            .invoke(R::Read, json!(s(&path)))
            .unwrap_or_else(|e| panic!("{name}: {e}"))
            .json()
            .unwrap()["version"]
            .clone();
        let grown = vec![b'x'; 4 * 1024 * 1024];
        fs::write(&path, &grown).unwrap();
        let result = d.driver.write.invoke(
            W::Save,
            json!({"path":s(&path),"content":"port=2\n","version":version}),
        );
        let sizes: Vec<u64> = fs::read_to_string(&removed)
            .unwrap_or_default()
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect();
        assert!(
            !sizes.is_empty() && sizes.iter().all(|n| n <= bound),
            "{name}: the device copy held {sizes:?} bytes: {result:?}"
        );
        let error = result.expect_err(name);
        assert!(error.contains("1 MiB"), "{name}: {error}");
        assert!(fs::read(&path).unwrap() == grown, "{name}");
        assert!(staging_left(&d.dir).is_empty(), "{name}");
    }
}

/// When the device copy cannot be read back, the save is refused as a read
/// error, not reported as an edit by another process.
#[test]
fn save_reports_an_unreadable_device_copy_as_a_read_error() {
    let mut cases: Vec<Strategy> = HASHLESS_SAVES
        .iter()
        .map(|(name, profile, scripts, _)| (*name, *profile, *scripts))
        .collect();
    cases.push((
        "native without hash tools or cmp",
        Profile::Full,
        &[("sha256sum", ""), ("md5sum", ""), ("cmp", "")],
    ));
    for (name, profile, scripts) in cases {
        let d = device_with(profile, "local", scripts);
        let path = d.dir.join("config");
        fs::write(&path, "port=1\n").unwrap();
        let version = d
            .driver
            .read
            .invoke(R::Read, json!(s(&path)))
            .unwrap()
            .json()
            .unwrap()["version"]
            .clone();
        let dir = d.dir.clone();
        let mut fired = false;
        d.set_hook(move |command| {
            if !fired && command.contains("cat > ") && command.contains("mv -f") {
                fired = true;
                for name in staging_left(&dir) {
                    fs::remove_file(dir.join(name)).unwrap();
                }
            }
        });
        let error = d
            .driver
            .write
            .invoke(
                W::Save,
                json!({"path":s(&path),"content":"port=2\n","version":version}),
            )
            .expect_err(name);
        assert!(
            error.contains("無法讀取檔案以確認內容未變更"),
            "{name}: {error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "port=1\n", "{name}");
        assert!(staging_left(&d.dir).is_empty(), "{name}");
    }
}

/// A save keeps the file's mode, also when the mode does not let the owner
/// write (0444) and when writing would clear setuid or setgid.
#[test]
fn save_keeps_read_only_and_special_modes() {
    let cases: [Strategy; 6] = [
        ("native", Profile::Full, &[]),
        ("native without cp", Profile::Full, &[("cp", "")]),
        ("native without hash tools", Profile::Full, HASHLESS),
        ("openwrt", Profile::OpenWrt, &[]),
        ("openwrt without hash tools", Profile::OpenWrt, HASHLESS),
        ("floor", Profile::Floor, &[]),
    ];
    for (name, profile, scripts) in cases {
        let d = device_with(profile, "local", scripts);
        for mode in [0o444, 0o400, 0o4755, 0o2755, 0o640] {
            let path = d.dir.join(format!("f{mode:o}"));
            fs::write(&path, "old\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let version = d
                .driver
                .read
                .invoke(R::Read, json!(s(&path)))
                .unwrap()
                .json()
                .unwrap()["version"]
                .clone();
            d.driver
                .write
                .invoke(
                    W::Save,
                    json!({"path":s(&path),"content":"new content\n","version":version}),
                )
                .unwrap_or_else(|e| panic!("{name} {mode:o}: {e}"));
            assert_eq!(fs::read_to_string(&path).unwrap(), "new content\n");
            assert_eq!(
                fs::metadata(&path).unwrap().mode() & 0o7777,
                mode,
                "{name} {mode:o}"
            );
            assert!(staging_left(&d.dir).is_empty(), "{name} {mode:o}");
        }
    }
}

/// A save made by another login than the file's owner (root, say, without
/// `cp`) gives the new file that login's ownership: a setuid or setgid bit
/// is then not carried over, as in transfers.
#[test]
fn save_drops_setuid_and_setgid_the_new_owner_does_not_hold() {
    let cases: [Strategy; 3] = [
        ("native", Profile::Full, &[]),
        ("native without cp", Profile::Full, &[("cp", "")]),
        ("native without hash tools", Profile::Full, HASHLESS),
    ];
    for (name, profile, scripts) in cases {
        let scripts: Vec<_> = scripts
            .iter()
            .copied()
            .chain([("stat", FOREIGN_STAT)])
            .collect();
        let d = device_with(profile, "local", &scripts);
        for (folder, mode, kept) in [
            ("foreign-uid", 0o6755, 0o2755),
            ("foreign-gid", 0o6755, 0o4755),
            ("foreign-uid", 0o1644, 0o1644),
        ] {
            let dir = d.dir.join(folder);
            let _ = fs::create_dir(&dir);
            let path = dir.join(format!("f{mode:o}"));
            fs::write(&path, "old\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let version = d
                .driver
                .read
                .invoke(R::Read, json!(s(&path)))
                .unwrap()
                .json()
                .unwrap()["version"]
                .clone();
            d.driver
                .write
                .invoke(
                    W::Save,
                    json!({"path":s(&path),"content":"new\n","version":version}),
                )
                .unwrap_or_else(|e| panic!("{name} {folder} {mode:o}: {e}"));
            assert_eq!(
                fs::metadata(&path).unwrap().mode() & 0o7777,
                kept,
                "{name} {folder} {mode:o}"
            );
        }
    }
}

/// On a case-insensitive destination two items of one batch whose names
/// differ only in case collide after the first is installed. The batch stops
/// there, whatever the conflict policy. A cut with overwrite retains
/// both originals; other combinations report the first item completed.
#[test]
fn batch_items_colliding_on_a_case_insensitive_destination_are_refused() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        fs::write(d.dir.join("Probe"), "").unwrap();
        if !d.dir.join("probe").exists() {
            eprintln!("{name}: the test file system is case-sensitive; skipped");
            return;
        }
        let one = d.dir.join("one");
        let two = d.dir.join("two");
        let dest = d.dir.join("dest");
        for conflict in ["skip", "error", "overwrite"] {
            for cut in [false, true] {
                for dir in [&one, &two, &dest] {
                    let _ = fs::remove_dir_all(dir);
                    fs::create_dir(dir).unwrap();
                }
                fs::write(one.join("Config"), "one").unwrap();
                fs::write(two.join("config"), "two").unwrap();
                let events = Events::default();
                let result = transfer(
                    &d.driver,
                    &d.driver,
                    &TransferOptions {
                        paths: vec![s(&one.join("Config")), s(&two.join("config"))],
                        directory: s(&dest),
                        conflict: conflict.into(),
                        cut,
                    },
                    true,
                    &|| Ok(()),
                    &|e| events.push(e),
                );
                let all = events.all();
                let completed: Vec<_> =
                    all.iter().filter_map(|e| e["completed"].as_str()).collect();
                let skipped: Vec<_> = all.iter().filter_map(|e| e["skipped"].as_str()).collect();
                let retained_before_retry = cut && conflict == "overwrite";
                if retained_before_retry {
                    assert!(completed.is_empty(), "{name} {conflict} {cut}");
                    assert!(events.pending().is_empty(), "{name} {conflict} {cut}");
                    // Retry sends both roots again: refused before any write.
                    let retried = transfer(
                        &d.driver,
                        &d.driver,
                        &TransferOptions {
                            paths: vec![s(&one.join("Config")), s(&two.join("config"))],
                            directory: s(&dest),
                            conflict: conflict.into(),
                            cut,
                        },
                        true,
                        &|| Ok(()),
                        &|_| {},
                    );
                    assert_eq!(retried.expect_err(name), SAME_DESTINATION, "{name}");
                } else {
                    assert_eq!(
                        completed,
                        [s(&one.join("Config"))],
                        "{name} {conflict} {cut}"
                    );
                }
                assert!(skipped.is_empty(), "{name} {conflict} {cut}: {skipped:?}");
                let error = result.expect_err(name);
                assert!(
                    error.starts_with("INVALID_REQUEST") && error.contains("同一個目的項目"),
                    "{name} {conflict} {cut}: {error}"
                );
                assert_eq!(entries(&dest), ["Config"], "{name} {conflict} {cut}");
                assert_eq!(fs::read_to_string(dest.join("Config")).unwrap(), "one");
                assert_eq!(fs::read_to_string(two.join("config")).unwrap(), "two");
                assert_eq!(
                    one.join("Config").exists(),
                    !cut || retained_before_retry,
                    "{name} {conflict}"
                );
            }
        }
    }
}

/// Rename never touches the existing destination entry, so an entry there
/// that is a symbolic link to the source does not refuse the paste.
#[test]
fn rename_paste_next_to_a_link_to_the_source_is_allowed() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let src = d.dir.join("src");
        let dst = d.dir.join("dst");
        fs::create_dir_all(src.join("tree")).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("foo.txt"), "data").unwrap();
        fs::write(src.join("tree/f"), "f").unwrap();
        std::os::unix::fs::symlink(src.join("foo.txt"), dst.join("foo.txt")).unwrap();
        std::os::unix::fs::symlink(src.join("tree"), dst.join("tree")).unwrap();
        transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&src.join("foo.txt")), s(&src.join("tree"))],
                directory: s(&dst),
                conflict: "rename".into(),
                cut: false,
            },
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            fs::read_to_string(dst.join("foo.txt (copy 1)")).unwrap(),
            "data"
        );
        assert_eq!(
            fs::read_to_string(dst.join("tree (copy 1)/f")).unwrap(),
            "f"
        );
        assert!(dst.join("foo.txt").is_symlink() && dst.join("tree").is_symlink());
        assert_eq!(fs::read_to_string(src.join("foo.txt")).unwrap(), "data");
    }
}

/// A folder of the source can be mounted elsewhere (`mount --bind
/// /data/tree/sub /view`); from `/view`, `cd -P ..` leaves the source tree,
/// so the ancestry walk cannot see that `/view` is inside `/data/tree`.
/// Pasting the tree there would copy it into itself. The destination folder
/// is also compared (`test -ef`) with every folder of the enumerated source.
///
/// A bind mount needs root, so the rig models one by rewriting the device
/// commands: the path `view` names the folder `tree/sub/deeper` (as the
/// mount makes it), and `cd -P ..` goes to `/`, leaving the source tree as
/// it does from a mount point.
#[test]
fn paste_into_a_bind_mounted_folder_of_the_source_is_refused() {
    for (name, profile, scripts) in STRATEGIES {
        let d = device_with(*profile, "local", scripts);
        let tree = d.dir.join("tree");
        fs::create_dir_all(tree.join("sub/deeper")).unwrap();
        fs::write(tree.join("sub/f"), "f").unwrap();
        let view = d.dir.join("view");
        let (alias, mounted) = (s(&view), s(&tree.join("sub/deeper")));
        d.set_rewrite(move |command| {
            command
                .replace(&alias, &mounted)
                .replace("cd -P ..", "cd -P /")
        });
        for cut in [false, true] {
            let refused = transfer(
                &d.driver,
                &d.driver,
                &TransferOptions {
                    paths: vec![s(&tree)],
                    directory: s(&view),
                    conflict: "rename".into(),
                    cut,
                },
                true,
                &|| Ok(()),
                &|_| {},
            )
            .expect_err(name);
            assert!(
                refused.starts_with("INVALID_REQUEST"),
                "{name} {cut}: {refused}"
            );
            assert!(entries(&tree.join("sub/deeper")).is_empty(), "{name} {cut}");
            assert_eq!(entries(&tree.join("sub")), ["deeper", "f"], "{name} {cut}");
        }
        // Another tree pasted there is fine.
        let other = d.dir.join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("g"), "g").unwrap();
        transfer(
            &d.driver,
            &d.driver,
            &TransferOptions {
                paths: vec![s(&other)],
                directory: s(&view),
                conflict: "rename".into(),
                cut: true,
            },
            true,
            &|| Ok(()),
            &|_| {},
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            fs::read_to_string(tree.join("sub/deeper/other/g")).unwrap(),
            "g"
        );
        assert!(!other.exists(), "{name}");
    }
}

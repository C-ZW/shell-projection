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
    file_jobs::{TransferOptions, transfer},
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, Platform, quote},
    transport::{CommandOutput, ExecOptions, LocalTransport, Transport, silent_events},
};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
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
        }
    }
}

/// Local transport whose shell sees only the profile's PATH.
struct ProfileTransport {
    local: LocalTransport,
    path: String,
}
impl Transport for ProfileTransport {
    fn exec(
        &self,
        command: &str,
        options: ExecOptions,
    ) -> shell_projection_core::Result<CommandOutput> {
        self.local.exec(
            &format!("PATH={}; export PATH\n{command}", quote(&self.path)),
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
    _tmp: tempfile::TempDir,
}
fn device(profile: Profile, kind: &str) -> Device {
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
    let work = dir.join("work");
    fs::create_dir(&work).unwrap();
    let platform = if cfg!(target_os = "macos") {
        Platform::Mac
    } else {
        Platform::Linux
    };
    let driver = Driver::new(
        Arc::new(ProfileTransport {
            local: LocalTransport::new(silent_events()),
            path: bin.to_string_lossy().into_owned(),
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
        _tmp: tmp,
    }
}
fn s(p: &Path) -> String {
    p.to_str().unwrap().to_owned()
}
impl Device {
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
    };
    vec![
        ("files.stat", stat),
        ("files.chmod", stat),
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
    assert_ne!(
        st["precision"]["signature"], "metadata",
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
    let before = d.stat(&same);
    fs::write(&same, "bbbb").unwrap();
    fs::File::options()
        .write(true)
        .open(&same)
        .unwrap()
        .set_modified(second)
        .unwrap();
    let after = d.stat(&same);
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
    let st = d.stat(&small);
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

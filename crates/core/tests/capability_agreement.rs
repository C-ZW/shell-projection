//! Discovery and execution must agree for the text-write operations.
//!
//! Each "device" is the local shell with PATH pointing at a private directory
//! of symlinks to every system tool except the ones named, so a missing tool
//! is really missing (the same way `substitution.rs` builds its profiles).
//! For every such device, an operation advertised as supported must work, and
//! an operation that cannot work must not be advertised.
#![cfg(unix)]
use serde_json::{Value, json};
use shell_projection_core::{
    operations::{ReadOperation as R, WriteOperation as W},
    target::{Driver, Platform, quote},
    transport::{CommandOutput, ExecOptions, LocalTransport, Transport, silent_events},
};
use std::{fs, path::PathBuf, sync::Arc};

struct Without {
    local: LocalTransport,
    path: String,
}
impl Transport for Without {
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
fn device_without(missing: &[&str]) -> Device {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let bin = dir.join(".bin");
    fs::create_dir(&bin).unwrap();
    for source in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        for entry in fs::read_dir(source).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !missing.contains(&name.as_str()) && !bin.join(&name).exists() {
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
        Arc::new(Without {
            local: LocalTransport::new(silent_events()),
            path: bin.to_string_lossy().into_owned(),
        }),
        platform,
        "local",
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
impl Device {
    fn supported(&self, op: &str) -> bool {
        self.caps["operations"][op]["supported"] == true
    }
    /// Read a file through the device and return its editor version.
    fn version(&self, path: &str) -> String {
        self.driver
            .read
            .invoke(R::Read, json!(path))
            .unwrap()
            .json()
            .unwrap()["version"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

/// Tools the text save runs on the device.
const SAVE_TOOLS: &[&str] = &["cat", "wc", "mv", "rm", "cp"];

#[test]
fn save_is_advertised_exactly_when_it_can_run() {
    // Every single missing tool of the save script, then the control.
    let mut cases: Vec<Vec<&str>> = SAVE_TOOLS.iter().map(|t| vec![*t]).collect();
    cases.push(vec![]);
    // cp missing as well as each other tool: the chmod substitute path.
    for tool in ["wc", "mv", "rm", "cat"] {
        cases.push(vec!["cp", tool]);
    }
    for missing in cases {
        let d = device_without(&missing);
        let path = d.dir.join("f.txt");
        fs::write(&path, "old").unwrap();
        let p = path.to_str().unwrap();
        // `files.read` may be unsupported too (no wc and no head -c); then
        // the version cannot be obtained and the save cannot start.
        let version = if d.supported("files.read") {
            Some(d.version(p))
        } else {
            None
        };
        let outcome = version.map(|version| {
            d.driver
                .write
                .invoke(W::Save, json!({"path":p,"content":"new","version":version}))
        });
        let works = matches!(outcome, Some(Ok(_)));
        if works {
            assert_eq!(fs::read_to_string(&path).unwrap(), "new", "{missing:?}");
        }
        let advertised = d.supported("files.write");
        assert_eq!(
            advertised,
            works,
            "missing {missing:?}: files.write supported={advertised} but save {:?}; reason {:?}",
            outcome.as_ref().map(|r| r.as_ref().err()),
            d.caps["operations"]["files.write"]["reason"]
        );
        // The coarse flag the save checks and the resolved strategy agree.
        assert_eq!(
            d.info["writable"] == true,
            advertised,
            "missing {missing:?}: info.writable disagrees with files.write"
        );
    }
}

/// The create script stages the content in a private sibling and publishes
/// it with `ln` (then `rm` of the staging name) or, without hard links,
/// `mv`. Working means the file holds the content and no staging file is
/// left behind.
#[test]
fn create_is_advertised_exactly_when_it_can_run() {
    let mut cases: Vec<Vec<&str>> = ["cat", "wc", "mv", "rm", "cp", "ln"]
        .iter()
        .map(|t| vec![*t])
        .collect();
    cases.push(vec!["ln", "mv"]);
    cases.push(vec![]);
    for missing in cases {
        let d = device_without(&missing);
        let path = d.dir.join("made.txt");
        let outcome = d.driver.write.invoke(
            W::Create,
            json!({"path":path.to_str().unwrap(),"content":"one"}),
        );
        let left: Vec<_> = fs::read_dir(&d.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(".shell-projection"))
            .collect();
        let works = outcome.is_ok()
            && fs::read_to_string(&path).ok().as_deref() == Some("one")
            && left.is_empty();
        let advertised = d.supported("files.create");
        assert_eq!(
            advertised,
            works,
            "missing {missing:?}: files.create supported={advertised} but create {:?} (left {left:?}); reason {:?}",
            outcome.as_ref().err(),
            d.caps["operations"]["files.create"]["reason"]
        );
    }
}

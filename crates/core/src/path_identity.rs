//! Internal, read-only comparison of paths on a live POSIX target.
use crate::{
    Result,
    target::{Driver, absolute_path, quote},
    transport::ExecOptions,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathRelation {
    Same,
    Separate,
    LeftMissing,
    RightMissing,
    BothMissing,
    Unknown,
}

const PROBE: &str = r#"
# A negative -e might be an inaccessible path, not a missing one. Prove
# absence by finding a missing component in a searchable directory.
path_state() (
    p=$1
    while :; do
        if [ -e "$p" ]; then
            [ "$p" = "$1" ] && return 0
            return 2
        fi
        if [ -L "$p" ] || [ "$p" = / ]; then return 2; fi
        p=${p%/*}
        if [ -z "$p" ]; then p=/; fi
        if [ -d "$p" ] && [ -x "$p" ]; then return 1; fi
    done
)
valid_key() {
    case "$1" in
        ''|*[!0-9:]*|:*|*:|*:*:*) return 1;;
        *:*) return 0;;
    esac
    return 1
}
identity=
if [ / -ef / ] 2>/dev/null; then
    identity=ef
elif key=$(command stat -Lc '%d:%i' / 2>/dev/null) && valid_key "$key"; then
    identity=gnu
elif key=$(command stat -Lf '%d:%i' / 2>/dev/null) && valid_key "$key"; then
    identity=bsd
fi
file_key() {
    case "$identity" in
        gnu) command stat -Lc '%d:%i' "$1" 2>/dev/null;;
        bsd) command stat -Lf '%d:%i' "$1" 2>/dev/null;;
        *) return 1;;
    esac
}
compare_paths() {
    path_state "$1"; a=$?
    path_state "$2"; b=$?
    case "$a:$b" in
        1:0) printf 'left-missing\n';;
        0:1) printf 'right-missing\n';;
        1:1) printf 'both-missing\n';;
        0:0)
            if [ "$identity" = ef ]; then
                if [ "$1" -ef "$2" ] 2>/dev/null; then
                    printf 'same\n'
                elif [ "$?" -eq 1 ] && [ -e "$1" ] && [ -e "$2" ]; then
                    printf 'separate\n'
                else
                    printf 'unknown\n'
                fi
            elif a=$(file_key "$1") && b=$(file_key "$2") && valid_key "$a" && valid_key "$b"; then
                if [ "$a" = "$b" ]; then printf 'same\n'; else printf 'separate\n'; fi
            else
                printf 'unknown\n'
            fi;;
        *) printf 'unknown\n';;
    esac
}
"#;

/// Compare a single path against multiple candidates in bounded read-only
/// shell calls. Equal timestamp/content signatures are not file identities.
pub(crate) fn relations(driver: &Driver, left: &str, right: &[&str]) -> Result<Vec<PathRelation>> {
    let left = quote(&absolute_path(left)?);
    let mut result = Vec::with_capacity(right.len());
    let prefix = format!("{PROBE}anchor={left}\n");
    let mut script = prefix.clone();
    let mut count = 0;
    let mut run = |script: &str, count| -> Result<()> {
        let output = driver.transport.exec(
            script,
            ExecOptions {
                max_bytes: 4096,
                ..Default::default()
            },
        )?;
        if output.code != 0 {
            return Err("Could not compare path identities on the device".into());
        }
        let text =
            std::str::from_utf8(&output.stdout).map_err(|_| "Invalid path identity response")?;
        if text.lines().count() != count {
            return Err("Incomplete path identity response".into());
        }
        for line in text.lines() {
            result.push(match line {
                "same" => PathRelation::Same,
                "separate" => PathRelation::Separate,
                "left-missing" => PathRelation::LeftMissing,
                "right-missing" => PathRelation::RightMissing,
                "both-missing" => PathRelation::BothMissing,
                "unknown" => PathRelation::Unknown,
                _ => return Err("Invalid path identity response".into()),
            });
        }
        Ok(())
    };
    for path in right {
        let right = quote(&absolute_path(path)?);
        let line = format!("compare_paths \"$anchor\" {right}\n");
        if count != 0 && (count == 16 || script.len() + line.len() > 16 * 1024) {
            run(&script, count)?;
            script.clone_from(&prefix);
            count = 0;
        }
        script.push_str(&line);
        count += 1;
    }
    if count != 0 {
        run(&script, count)?;
    }
    Ok(result)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        target::Platform,
        transport::{CommandOutput, LocalTransport, Transport, silent_events},
    };
    use std::{fs, os::unix::fs::symlink, sync::Arc};

    #[test]
    fn relation_uses_literal_names_and_does_not_guess_when_lookup_fails() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a'quoted\nname");
        let second = dir.path().join("separate");
        let link = dir.path().join("alias");
        let missing = dir.path().join("missing");
        let dangling = dir.path().join("dangling");
        fs::write(&first, b"same bytes").unwrap();
        fs::write(&second, b"same bytes").unwrap();
        fs::hard_link(&first, &link).unwrap();
        symlink(&missing, &dangling).unwrap();
        let driver = Driver::new(
            Arc::new(LocalTransport::new(silent_events())),
            Platform::Linux,
            "local",
        )
        .unwrap();
        let candidates = [link, second.clone(), missing, dangling.join("child")];
        let candidates = candidates.each_ref().map(|path| path.to_str().unwrap());
        assert_eq!(
            relations(&driver, first.to_str().unwrap(), &candidates).unwrap(),
            [
                PathRelation::Same,
                PathRelation::Separate,
                PathRelation::RightMissing,
                PathRelation::Unknown
            ]
        );

        struct NoIdentity(LocalTransport);
        impl Transport for NoIdentity {
            fn exec(&self, script: &str, options: ExecOptions) -> Result<CommandOutput> {
                // Model a target whose shell lacks -ef and that has no stat.
                let script = script.replace("[ / -ef / ] 2>/dev/null", "false");
                self.0.exec(
                    &format!("PATH=/nonexistent; export PATH\n{script}"),
                    options,
                )
            }
            fn connected(&self) -> bool {
                self.0.connected()
            }
            fn disconnect(&self) {
                self.0.disconnect();
            }
        }
        let driver = Driver::new(
            Arc::new(NoIdentity(LocalTransport::new(silent_events()))),
            Platform::Linux,
            "local",
        )
        .unwrap();
        assert_eq!(
            relations(
                &driver,
                first.to_str().unwrap(),
                &[second.to_str().unwrap()]
            )
            .unwrap(),
            [PathRelation::Unknown]
        );
    }
}

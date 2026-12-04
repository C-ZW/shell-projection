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

/// What one device command found at a path. `Known` tokens of one
/// [`identities`] call are equal exactly when the paths name one entry
/// (device and inode); tokens of different calls are not comparable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Identity {
    Missing,
    Unknown,
    Known(String),
}

/// How two paths of one [`identities`] call relate.
pub(crate) fn relation(left: &Identity, right: &Identity) -> PathRelation {
    match (left, right) {
        (Identity::Missing, Identity::Missing) => PathRelation::BothMissing,
        (Identity::Missing, Identity::Known(_)) => PathRelation::LeftMissing,
        (Identity::Known(_), Identity::Missing) => PathRelation::RightMissing,
        (Identity::Known(a), Identity::Known(b)) if a == b => PathRelation::Same,
        (Identity::Known(_), Identity::Known(_)) => PathRelation::Separate,
        _ => PathRelation::Unknown,
    }
}

/// Marks the identity script in a command (tests count and answer it).
pub(crate) const PROBE_MARKER: &str = "# shell-projection path identities:";

/// Reads the paths `p0`..`p$((n-1))` and prints one line per path:
/// `missing`, `unknown` or `id TOKEN`.
///
/// - With `stat` (GNU `-c`, BSD `-f`; BusyBox has `-c`) the token is the
///   device and inode, compared on the PC.
/// - Without it (stock OpenWrt BusyBox) nothing else names the device: `ls`
///   prints an inode but no device, and inode numbers repeat across file
///   systems. The shell's `test -ef` (device and inode) then sorts the paths
///   into classes in this one script; the token is the index of the first
///   path of the class. Any `-ef` doubt makes the path `unknown`.
/// - With neither, every present path is `unknown`.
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
if key=$(command stat -Lc '%d:%i' / 2>/dev/null) && valid_key "$key"; then
    identity=gnu
elif key=$(command stat -Lf '%d:%i' / 2>/dev/null) && valid_key "$key"; then
    identity=bsd
elif [ / -ef / ] 2>/dev/null; then
    identity=ef
fi
file_key() {
    case "$identity" in
        gnu) command stat -Lc '%d:%i' "$1" 2>/dev/null;;
        bsd) command stat -Lf '%d:%i' "$1" 2>/dev/null;;
        *) return 1;;
    esac
}
# Print the index of the earlier class whose first path is $1, nothing for a
# new class; fail if -ef cannot tell.
class_of() {
    for h in $heads; do
        eval "b=\$p$h"
        if [ "$1" -ef "$b" ] 2>/dev/null; then
            printf '%s\n' "$h"
            return 0
        elif [ "$?" -ne 1 ] || [ ! -e "$1" ] || [ ! -e "$b" ]; then
            return 1
        fi
    done
    return 0
}
heads=
i=0
while [ "$i" -lt "$n" ]; do
    eval "a=\$p$i"
    path_state "$a"
    case $? in
        1) printf 'missing\n';;
        0)
            if [ "$identity" = ef ]; then
                if h=$(class_of "$a"); then
                    if [ -z "$h" ]; then
                        h=$i
                        heads="$heads $i"
                    fi
                    printf 'id ef:%s\n' "$h"
                else
                    printf 'unknown\n'
                fi
            elif k=$(file_key "$a") && valid_key "$k"; then
                printf 'id %s\n' "$k"
            else
                printf 'unknown\n'
            fi;;
        *) printf 'unknown\n';;
    esac
    i=$((i + 1))
done
"#;

/// What is at each of `paths`, in one read-only device command however many
/// paths there are. Equal timestamp/content signatures are not identities.
pub(crate) fn identities(driver: &Driver, paths: &[&str]) -> Result<Vec<Identity>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut script = format!("{PROBE_MARKER} {}\nn={}\n", paths.len(), paths.len());
    for (index, path) in paths.iter().enumerate() {
        script += &format!("p{index}={}\n", quote(&absolute_path(path)?));
    }
    script += PROBE;
    let output = driver.transport.exec(
        &script,
        ExecOptions {
            max_bytes: 1024 + 64 * paths.len(),
            ..Default::default()
        },
    )?;
    if output.code != 0 {
        return Err("無法在裝置上比對路徑是否為同一項目".into());
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| "裝置回傳的路徑比對結果無效")?;
    if text.lines().count() != paths.len() {
        return Err("裝置回傳的路徑比對結果不完整".into());
    }
    text.lines()
        .map(|line| match line {
            "missing" => Ok(Identity::Missing),
            "unknown" => Ok(Identity::Unknown),
            _ => match line.strip_prefix("id ") {
                Some(token) if !token.is_empty() => Ok(Identity::Known(token.to_owned())),
                _ => Err("裝置回傳的路徑比對結果無效".into()),
            },
        })
        .collect()
}

/// How `left` relates to each of `right`, in one read-only device command.
pub(crate) fn relations(driver: &Driver, left: &str, right: &[&str]) -> Result<Vec<PathRelation>> {
    if right.is_empty() {
        return Ok(Vec::new());
    }
    let paths: Vec<&str> = std::iter::once(left).chain(right.iter().copied()).collect();
    let found = identities(driver, &paths)?;
    Ok(found[1..]
        .iter()
        .map(|identity| relation(&found[0], identity))
        .collect())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        target::Platform,
        transport::{CommandOutput, LocalTransport, Transport, silent_events},
    };
    use std::{
        fs,
        os::unix::fs::symlink,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    /// The local shell, optionally without `stat` (an empty PATH) and
    /// without `test -ef`; counts identity commands.
    struct Shell {
        local: LocalTransport,
        no_stat: bool,
        no_ef: bool,
        probes: AtomicUsize,
    }
    impl Transport for Shell {
        fn exec(&self, script: &str, options: ExecOptions) -> Result<CommandOutput> {
            if script.contains(PROBE_MARKER) {
                self.probes.fetch_add(1, Ordering::Relaxed);
            }
            let mut script = script.to_owned();
            if self.no_ef {
                script = script.replace("[ / -ef / ] 2>/dev/null", "false");
            }
            if self.no_stat {
                script = format!("PATH=/nonexistent; export PATH\n{script}");
            }
            self.local.exec(&script, options)
        }
        fn connected(&self) -> bool {
            self.local.connected()
        }
        fn disconnect(&self) {
            self.local.disconnect();
        }
    }
    fn driver(no_stat: bool, no_ef: bool) -> (Driver, Arc<Shell>) {
        let shell = Arc::new(Shell {
            local: LocalTransport::new(silent_events()),
            no_stat,
            no_ef,
            probes: AtomicUsize::new(0),
        });
        let driver = Driver::new(shell.clone(), Platform::Linux, "local").unwrap();
        (driver, shell)
    }

    /// Both ways of identifying an entry (device and inode from `stat`, or
    /// `test -ef` classes without it) agree, use literal names and do not
    /// guess when a lookup fails; one command answers every path.
    #[test]
    fn identities_use_literal_names_and_do_not_guess_when_lookup_fails() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a'quoted\nname");
        let second = dir.path().join("separate");
        let link = dir.path().join("alias");
        let symbolic = dir.path().join("symbolic");
        let missing = dir.path().join("missing");
        let dangling = dir.path().join("dangling");
        fs::write(&first, b"same bytes").unwrap();
        fs::write(&second, b"same bytes").unwrap();
        fs::hard_link(&first, &link).unwrap();
        symlink(&second, &symbolic).unwrap();
        symlink(&missing, &dangling).unwrap();
        let candidates = [
            link,
            second.clone(),
            missing.clone(),
            dangling.join("child"),
            symbolic,
            first.clone(),
        ];
        let candidates = candidates.each_ref().map(|path| path.to_str().unwrap());
        for (no_stat, no_ef) in [(false, false), (false, true), (true, false)] {
            let (driver, shell) = driver(no_stat, no_ef);
            assert_eq!(
                relations(&driver, first.to_str().unwrap(), &candidates).unwrap(),
                [
                    PathRelation::Same,
                    PathRelation::Separate,
                    PathRelation::RightMissing,
                    PathRelation::Unknown,
                    PathRelation::Separate,
                    PathRelation::Same,
                ],
                "no stat: {no_stat}, no -ef: {no_ef}"
            );
            let found = identities(&driver, &candidates[1..]).unwrap();
            assert_eq!(found[0], found[3], "a symbolic link names its target");
            assert_eq!(
                relation(&Identity::Missing, &found[0]),
                PathRelation::LeftMissing
            );
            assert_eq!(found[1], Identity::Missing);
            assert_eq!(shell.probes.load(Ordering::Relaxed), 2);
        }
        // Neither stat nor -ef: present paths are unknown, absence is still
        // proved.
        let (driver, _) = driver(true, true);
        assert_eq!(
            relations(
                &driver,
                first.to_str().unwrap(),
                &[second.to_str().unwrap(), missing.to_str().unwrap()]
            )
            .unwrap(),
            [PathRelation::Unknown, PathRelation::Unknown]
        );
        assert_eq!(
            identities(&driver, &[missing.to_str().unwrap()]).unwrap(),
            [Identity::Missing]
        );
    }

    /// Many paths in several classes, in one command, with either strategy.
    #[test]
    fn identities_sort_many_paths_into_classes_in_one_command() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for class in 0..20 {
            let head = dir.path().join(format!("file {class}"));
            fs::write(&head, format!("{class}")).unwrap();
            paths.push(head.clone());
            for link in 0..class % 3 {
                let other = dir.path().join(format!("link {class} {link}"));
                fs::hard_link(&head, &other).unwrap();
                paths.push(other);
            }
            paths.push(dir.path().join(format!("absent {class}")));
        }
        let paths: Vec<_> = paths.iter().map(|path| path.to_str().unwrap()).collect();
        let class = |path: &str| {
            let name = path.rsplit('/').next().unwrap();
            let mut words = name.split(' ');
            match words.next().unwrap() {
                "absent" => None,
                _ => Some(words.next().unwrap().to_owned()),
            }
        };
        for no_stat in [false, true] {
            let (driver, shell) = driver(no_stat, false);
            let found = identities(&driver, &paths).unwrap();
            assert_eq!(shell.probes.load(Ordering::Relaxed), 1);
            for (i, a) in paths.iter().enumerate() {
                assert_eq!(found[i] == Identity::Missing, class(a).is_none(), "{a}");
                for (j, b) in paths.iter().enumerate() {
                    if class(a).is_some() && class(b).is_some() {
                        assert_eq!(found[i] == found[j], class(a) == class(b), "{a} {b}");
                    }
                }
            }
        }
    }
}

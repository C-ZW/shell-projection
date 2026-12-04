//! One front end per data directory. The desktop and the web server share the
//! data directory (profiles, trusted host keys, apps, settings), so each holds
//! an exclusive advisory lock on `<data dir>/front-end.lock` for its whole
//! life; the second one to start is refused and told which one is running.
//! The lock is released when the holder drops it or its process ends.
use crate::locale::Language;
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

pub const LOCK_FILE: &str = "front-end.lock";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrontEnd {
    Desktop,
    Web,
}
impl FrontEnd {
    fn id(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Web => "web",
        }
    }
    fn from_id(id: &str) -> Option<Self> {
        match id {
            "desktop" => Some(Self::Desktop),
            "web" => Some(Self::Web),
            _ => None,
        }
    }
    fn name(self, language: Language) -> &'static str {
        match self {
            Self::Desktop => language.choose("桌面版", "the desktop app"),
            Self::Web => language.choose("網頁伺服器", "the web server"),
        }
    }
}

/// The front end that holds the lock, as it recorded itself in the lock file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub front_end: FrontEnd,
    pub pid: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LockError {
    /// Another front end holds the lock (`holder` is `None` if it has not
    /// recorded itself yet or the record is unreadable).
    Held {
        directory: PathBuf,
        holder: Option<Holder>,
    },
    /// The data directory or the lock file could not be used.
    Io { directory: PathBuf, error: String },
}
impl LockError {
    /// What to tell the user, in `language`.
    pub fn message(&self, language: Language) -> String {
        match self {
            Self::Held {
                directory,
                holder: Some(holder),
            } => language.choose(
                format!(
                    "另一個 Shell Projection 前端（{}，PID {}）正在使用這個設定資料夾：{}\n請先結束它再開啟。",
                    holder.front_end.name(language),
                    holder.pid,
                    directory.display()
                ),
                format!(
                    "Another Shell Projection front end ({}, PID {}) is using this profile: {}\nQuit it first.",
                    holder.front_end.name(language),
                    holder.pid,
                    directory.display()
                ),
            ),
            Self::Held {
                directory,
                holder: None,
            } => language.choose(
                format!(
                    "另一個 Shell Projection 前端正在使用這個設定資料夾：{}\n請先結束它再開啟。",
                    directory.display()
                ),
                format!(
                    "Another Shell Projection front end is using this profile: {}\nQuit it first.",
                    directory.display()
                ),
            ),
            Self::Io { directory, error } => language.choose(
                format!("無法鎖定設定資料夾 {}：{error}", directory.display()),
                format!(
                    "Could not lock the profile folder {}: {error}",
                    directory.display()
                ),
            ),
        }
    }
}

/// Held for the life of the front end; dropping it releases the lock.
#[derive(Debug)]
pub struct FrontEndLock {
    _file: File,
}
impl FrontEndLock {
    /// Take the lock in `directory` (created if missing) without waiting.
    pub fn acquire(directory: &Path, front_end: FrontEnd) -> Result<Self, LockError> {
        let io = |error: std::io::Error| LockError::Io {
            directory: directory.to_path_buf(),
            error: error.to_string(),
        };
        std::fs::create_dir_all(directory).map_err(io)?;
        let mut options = OpenOptions::new();
        // Never truncate before holding the lock: the record names the holder.
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(directory.join(LOCK_FILE)).map_err(io)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let mut record = String::new();
                let _ = (&file).take(4096).read_to_string(&mut record);
                return Err(LockError::Held {
                    directory: directory.to_path_buf(),
                    holder: parse_holder(&record),
                });
            }
            Err(TryLockError::Error(error)) => return Err(io(error)),
        }
        let record = json!({"frontEnd":front_end.id(),"pid":std::process::id()}).to_string();
        file.set_len(0).map_err(io)?;
        file.seek(SeekFrom::Start(0)).map_err(io)?;
        file.write_all(record.as_bytes()).map_err(io)?;
        Ok(Self { _file: file })
    }
}

fn parse_holder(record: &str) -> Option<Holder> {
    let value: Value = serde_json::from_str(record).ok()?;
    Some(Holder {
        front_end: FrontEnd::from_id(value["frontEnd"].as_str()?)?,
        pid: u32::try_from(value["pid"].as_u64()?).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Directory(PathBuf);
    impl Directory {
        fn new(name: &str) -> Self {
            Self(std::env::temp_dir().join(format!(
                "sp-front-end-lock-{name}-{}-{}",
                std::process::id(),
                shell_projection_core::now()
            )))
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_second_front_end_is_refused_and_told_who_holds_the_profile() {
        let directory = Directory::new("held");
        // The data directory may not exist yet on a first start.
        let first = FrontEndLock::acquire(&directory.0, FrontEnd::Desktop).unwrap();
        let holder = Some(Holder {
            front_end: FrontEnd::Desktop,
            pid: std::process::id(),
        });
        for front_end in [FrontEnd::Web, FrontEnd::Desktop] {
            assert_eq!(
                FrontEndLock::acquire(&directory.0, front_end).unwrap_err(),
                LockError::Held {
                    directory: directory.0.clone(),
                    holder: holder.clone(),
                }
            );
        }
        drop(first);
    }

    #[test]
    fn the_lock_is_released_on_drop() {
        let directory = Directory::new("drop");
        let first = FrontEndLock::acquire(&directory.0, FrontEnd::Desktop).unwrap();
        drop(first);
        let second = FrontEndLock::acquire(&directory.0, FrontEnd::Web).unwrap();
        assert_eq!(
            FrontEndLock::acquire(&directory.0, FrontEnd::Desktop).unwrap_err(),
            LockError::Held {
                directory: directory.0.clone(),
                holder: Some(Holder {
                    front_end: FrontEnd::Web,
                    pid: std::process::id(),
                }),
            }
        );
        drop(second);
        FrontEndLock::acquire(&directory.0, FrontEnd::Desktop).unwrap();
    }

    #[test]
    fn other_directories_are_independent() {
        let one = Directory::new("one");
        let two = Directory::new("two");
        let _first = FrontEndLock::acquire(&one.0, FrontEnd::Desktop).unwrap();
        let _second = FrontEndLock::acquire(&two.0, FrontEnd::Desktop).unwrap();
    }

    #[test]
    fn messages_name_the_holder_in_both_languages() {
        let directory = PathBuf::from("/profile");
        let held = LockError::Held {
            directory: directory.clone(),
            holder: Some(Holder {
                front_end: FrontEnd::Web,
                pid: 42,
            }),
        };
        assert_eq!(
            held.message(Language::TraditionalChinese),
            "另一個 Shell Projection 前端（網頁伺服器，PID 42）正在使用這個設定資料夾：/profile\n請先結束它再開啟。"
        );
        assert_eq!(
            held.message(Language::English),
            "Another Shell Projection front end (the web server, PID 42) is using this profile: /profile\nQuit it first."
        );
        let unknown = LockError::Held {
            directory,
            holder: None,
        };
        assert!(
            unknown
                .message(Language::English)
                .starts_with("Another Shell Projection front end is using this profile")
        );
        assert_eq!(parse_holder(""), None);
        assert_eq!(parse_holder(r#"{"frontEnd":"other","pid":1}"#), None);
        assert_eq!(
            parse_holder(r#"{"frontEnd":"desktop","pid":7}"#),
            Some(Holder {
                front_end: FrontEnd::Desktop,
                pid: 7
            })
        );
    }
}

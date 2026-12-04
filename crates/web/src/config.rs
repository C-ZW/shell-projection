//! Command line and the data directory.
//!
//! The data directory is the desktop's: Tauri's `app_data_dir()` for the app
//! identifier in `src-tauri/tauri.conf.json`, which is
//! `$HOME/Library/Application Support/<identifier>` on macOS and
//! `$XDG_DATA_HOME/<identifier>` (default `$HOME/.local/share/<identifier>`)
//! elsewhere; `crates/core` (`html_apps::default_directory`) resolves the same
//! default. In debug builds `SHELL_PROJECTION_SMOKE=<root>` makes it
//! `<root>/profile`, as on the desktop. `SHELL_PROJECTION_APP_DIR` is passed to
//! the service unchanged (history and HTML-app store), as the desktop does.
use std::{ffi::OsString, path::PathBuf};

pub const DEFAULT_PORT: u16 = 47321;
/// `identifier` in `src-tauri/tauri.conf.json`.
pub const APP_IDENTIFIER: &str = "dev.shell-projection.desktop";

pub const USAGE: &str = "\
Usage: shell-projection-web [--port PORT] [--url-file PATH]

Serves the Shell Projection UI to a browser on this PC, at http://127.0.0.1:PORT/.
Open the address it prints (it carries the access token; anyone holding it can
run commands on this PC and on the connected devices).

  --port PORT       Port on 127.0.0.1 (default 47321; 0 picks a free port)
  --url-file PATH   Also write the address to PATH (a new file, mode 0600)
  -h, --help        Show this help

Stop it with Ctrl-C (SIGINT), SIGTERM or SIGHUP.
";

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub port: u16,
    pub url_file: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Run(Options),
    Help,
}

pub fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut options = Options {
        port: DEFAULT_PORT,
        url_file: None,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let text = arg.to_str().unwrap_or("");
        let (name, inline) = match text.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(OsString::from(value))),
            _ => (text, None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| args.next())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match name {
            "-h" | "--help" => return Ok(Command::Help),
            "--port" => {
                let raw = value(name)?;
                options.port = raw
                    .to_str()
                    .and_then(|port| port.parse().ok())
                    .ok_or_else(|| format!("invalid port: {}", raw.to_string_lossy()))?;
            }
            "--url-file" => {
                let raw = value(name)?;
                if raw.is_empty() {
                    return Err("--url-file needs a path".into());
                }
                options.url_file = Some(PathBuf::from(raw));
            }
            _ => return Err(format!("unknown argument: {}", arg.to_string_lossy())),
        }
    }
    Ok(Command::Run(options))
}

fn non_empty(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The desktop's application data directory (see the module docs).
pub fn desktop_data_dir() -> Result<PathBuf, String> {
    #[cfg(not(target_os = "macos"))]
    if let Some(data) = non_empty("XDG_DATA_HOME").filter(|path| path.is_absolute()) {
        return Ok(data.join(APP_IDENTIFIER));
    }
    let home = non_empty("HOME").ok_or("HOME is not set; cannot find the profile folder")?;
    #[cfg(target_os = "macos")]
    let data = home.join("Library/Application Support");
    #[cfg(not(target_os = "macos"))]
    let data = home.join(".local/share");
    Ok(data.join(APP_IDENTIFIER))
}

/// Where the service keeps its state.
pub struct Paths {
    pub data_dir: PathBuf,
    pub app_dir_override: Option<OsString>,
    #[cfg(debug_assertions)]
    pub test_root: Option<PathBuf>,
}

pub fn paths() -> Result<Paths, String> {
    #[cfg(debug_assertions)]
    let test_root = std::env::var_os("SHELL_PROJECTION_SMOKE").map(PathBuf::from);
    #[cfg(debug_assertions)]
    let data_dir = match &test_root {
        Some(root) => root.join("profile"),
        None => desktop_data_dir()?,
    };
    #[cfg(not(debug_assertions))]
    let data_dir = desktop_data_dir()?;
    Ok(Paths {
        data_dir,
        app_dir_override: std::env::var_os("SHELL_PROJECTION_APP_DIR"),
        #[cfg(debug_assertions)]
        test_root,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn arguments() {
        assert_eq!(
            parse_args(args(&[])).unwrap(),
            Command::Run(Options {
                port: DEFAULT_PORT,
                url_file: None
            })
        );
        assert_eq!(
            parse_args(args(&["--port", "0", "--url-file", "/tmp/u"])).unwrap(),
            Command::Run(Options {
                port: 0,
                url_file: Some("/tmp/u".into())
            })
        );
        assert_eq!(
            parse_args(args(&["--port=8080", "--url-file=/tmp/x=y"])).unwrap(),
            Command::Run(Options {
                port: 8080,
                url_file: Some("/tmp/x=y".into())
            })
        );
        assert_eq!(parse_args(args(&["-h"])).unwrap(), Command::Help);
        for bad in [
            &["--port"][..],
            &["--port", "70000"],
            &["--port", "x"],
            &["--url-file", ""],
            &["--bind", "0.0.0.0"],
            &["extra"],
        ] {
            assert!(parse_args(args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_identifier_is_the_desktop_apps() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../../src-tauri/tauri.conf.json")).unwrap();
        assert_eq!(config["identifier"], APP_IDENTIFIER);
    }

    #[test]
    fn the_data_directory_is_the_one_core_and_the_desktop_use() {
        // core's default answers the override first, and (outside macOS) does
        // not read XDG_DATA_HOME: compare only where both apply.
        if std::env::var_os("SHELL_PROJECTION_APP_DIR").is_some()
            || (cfg!(not(target_os = "macos")) && std::env::var_os("XDG_DATA_HOME").is_some())
        {
            return;
        }
        assert_eq!(
            desktop_data_dir().unwrap(),
            shell_projection_core::html_apps::default_directory().unwrap()
        );
    }
}

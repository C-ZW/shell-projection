# Shell Projection

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

A desktop interface for headless devices, powered by their command line.

Shell Projection renders a desktop on your computer and uses local shell commands, SSH, or serial connections to read device state and perform operations. The target does not need a graphical environment, a remote desktop server, or a Shell Projection daemon.

Built with **Rust and Tauri**, it provides a desktop, file manager, text editor, program launcher, process manager, and terminal. Reads and writes use separate sources; an implementation selects the target and handler for each operation.

## Project status

Shell Projection is under active development. The desktop application is currently developed and tested on macOS. Local macOS operations and SSH operations against an Alpine Linux/OpenSSH container have automated coverage. Physical embedded Linux devices and serial hardware have not yet been validated. Windows and Linux desktop builds are not currently verified.

The current scope is a single-user application with declarative custom apps and integrated web apps. A local stdio MCP server exposes the same device API for a single agent client. An agent runtime and multi-user accounts are outside the current scope. The application supports **English and Traditional Chinese**. Change **Settings → Interface language**; the choice is remembered on this Mac. See [interface languages](docs/localization.md) for switching behavior and translated content.

## Features

- **Languages:** English and Traditional Chinese for built-in controls, native menus, dialogs, and common errors; device content and user-defined apps keep their original language.
- **Desktop workspace:** device-backed desktop icons, a compact switcher for open windows, movable and resizable tool windows, minimize/maximize controls, and keyboard navigation.
- **File management:** browse, sort, filter, multi-select, create files/folders, copy/cut/paste, rename, inspect metadata, change permissions, and transfer files between the PC and devices.
- **Text editing:** multiple document tabs, search/replace, undo/redo, save-as, content-version checks, and verification after saving.
- **Program and process tools:** execute commands in a selected directory, inspect output and exit status, list processes, and send SIGTERM.
- **Device apps:** saved SSH/serial devices appear on the desktop; local Mac tools are available under Advanced settings. Multiple local, SSH, and serial sessions can coexist; each tool window is bound to one device. SSH supports password, private-key, and agent authentication.
- **Serial console log:** boot messages and the last kernel error from serial sessions are kept on the PC (5 MiB, one rotated file, 0600) and can be viewed from the serial terminal window; see [console log](docs/console-log.md).
- **Web apps:** turn a URL into a desktop entry that opens in a native WebView window.
- **Custom apps:** define forms, tables, lists, buttons, and command-backed views in JSON, with separate targets for read and write operations.
- **Session-folder search:** target-side `find` and `grep`, scoped to one session and the selected folder.
- **File history and snapshots:** the PC keeps previous and new content of files changed through the desktop (editor saves, create, delete, rename) and MCP sessions, explicit snapshots of directory trees such as `/etc/config`, diffs, and undoable restores. The desktop has a **History** window for a file (also for deleted files) and a **Snapshots** window; recording can be turned off. See [file history](docs/history.md).
- **Shared API and MCP:** explicit operation capabilities, versioned session requests, structured unsupported-operation errors, and a standalone local stdio MCP adapter.

## Demo videos

Ten freshly recorded walkthroughs from the current macOS app using disposable SSH devices. Built-in controls use English; the language demo shows switching between English and Traditional Chinese. [Recording notes and reproduction](docs/demos/README.md).

[![Device dashboard](docs/demos/07-html-dashboard.png)](docs/demos/07-html-dashboard.mp4)

| Feature | Recording |
| --- | --- |
| Compact Dock | [Open, minimize, restore, and close windows](docs/demos/01-workspace.mp4) |
| Files and editor | [Edit, verify a save, and switch document tabs](docs/demos/02-files-editor.mp4) |
| Search and transfer | [Find a file and copy it to another device](docs/demos/03-search-transfer.mp4) |
| Commands | [Device output and exit status](docs/demos/04-device-tools.mp4) |
| Terminal and processes | [Interactive SSH and process inspection](docs/demos/05-terminal-processes.mp4) |
| Custom apps | [Read and append device notes](docs/demos/06-custom-app.mp4) |
| HTML apps | [Refresh a dashboard backed by two devices](docs/demos/07-html-dashboard.mp4) |
| Web apps | [Open a website in its own native window](docs/demos/08-web-app.mp4) |
| External editor | [Edit with TextEdit, explicitly write back, then verify](docs/demos/09-external-editor.mp4) |
| Languages | [Switch between English and Traditional Chinese](docs/demos/10-language.mp4) |

For MCP, see the [actual protocol walkthrough](docs/demos/mcp-transcript.txt) and [rerunnable demo script](scripts/demo-mcp.cjs).

## Getting started

Start from this project's GitHub repository. Choose one of these paths:

| Get the project | What you need | Next step |
| --- | --- | --- |
| **Releases → desktop ZIP** (when published) | Apple Silicon Mac; no Rust, Node.js, or Docker | Extract and move `Shell Projection.app` into Applications |
| **Code → Download ZIP** | macOS build prerequisites below | Extract the source, open Terminal in that folder, then run the commands below |
| **git clone** | Git and the macOS build prerequisites below | Clone the repository, then run the commands below |

GitHub's **Download ZIP** and **Source code** archives contain source files, not an installable application. If there is no published release yet, use the source ZIP or clone path. See [Install and upgrade](docs/install.md) for the complete guide, standalone MCP setup, and SSH fingerprints.

### Source prerequisites

For the desktop on macOS:

- Xcode Command Line Tools (`xcode-select --install`), which also provide Git.
- Rust installed through rustup; [`rust-toolchain.toml`](rust-toolchain.toml) selects Rust 1.95.
- Node.js 22 or later and npm.

Docker is only needed for Docker integration tests. Ordinary desktop usage needs no `.env`, database, AI API key, or target-side Shell Projection service. MCP use requires a separate MCP-capable client configuration.

### Clone or download, then run

Clone the repository:

```sh
git clone https://github.com/C-ZW/shell-projection.git shell-projection
cd shell-projection
npm ci
npm start
```

For **Download ZIP**, extract the archive and open Terminal in the extracted folder containing `package.json`; run only `npm ci` and `npm start` there. Keep that terminal open while using this development launch. To create a standalone `.app`, use the build command below.

Open **Settings → Advanced → Open local Mac tools** to try the application without enabling SSH. Operations run on your Mac with your current user's permissions. Choose a test directory for initial exploration.

For a remote Linux device, select SSH and provide the host, port, username, and authentication method. Verify the host fingerprint before accepting the first connection. A changed fingerprint is rejected on subsequent connections.

A new serial connection opens the terminal with login instructions. Sign in to the device's shell, then select **Logged In — Enable Serial GUI** to probe the device and open its file manager. Serial GUI operations require an authenticated POSIX shell with `printf`, `cat` or `dd`, `rm`, `mv`, `mkdir`, a writable staging directory, and one of `base64`, `od` or `hexdump`; `cksum`, `sha256sum` or `md5sum` is used for verification when present.

### Build the application

```sh
npm run package -- -- --locked
```

The macOS bundle is written to:

```text
target/release/bundle/macos/Shell Projection.app
```

Run `npm run package:release` to produce separate desktop and MCP archives, a build manifest, and SHA-256 checksums under `dist/releases/`. The GitHub Release workflow runs CI first and creates a draft release for a matching version tag. Developer ID signing, notarization, and automatic updates are not included.

## Using the desktop

Saved SSH and serial devices appear as app entries on the desktop. Local Mac tools live under **Settings → Advanced** and do not appear as device shortcuts, including when a transfer opens a local session in the background. The normal connection dialog starts without a selected device or connection type and offers SSH/serial only. Open an entry to connect or focus its file manager. Password-based SSH connections prompt for credentials when offline; opening an already connected device reuses its session. Connections are established on demand after restarting the application.

Each device has its own file-manager, editor, command, process, and terminal windows on the shared desktop. Window titles identify the device; SSH titles include the port. Use **Device Menu** inside a device window to open another tool for that same device. The bottom switcher shows only open windows, including minimized windows, with device labels; it is hidden when no windows are open. Open settings and app managers from the top-left system menu. Changing focus never redirects a request already issued by another window.

| Action | Behavior |
| --- | --- |
| Open a device again | Restore its existing file-manager window and reuse the connection |
| Minimize a tool | Keep the tool state and connection |
| Close a tool | Close the window while keeping the connection; an unsaved editor prompts first |
| Disconnect from a device window | Disconnect only that device; retain editor text and mark snapshots offline |
| Reconnect | Keep windows bound to the same profile and reject requests from the previous session |
| Quit the main desktop | Close every device connection after the exit confirmation and settings flush |

File history and snapshots: every device write made in the desktop is recorded on the PC. In the editor or the file manager, choose **History** to see a file's versions (time, operation, size, before/after), compare one with the device content, and restore it after a confirmation. In the file manager's **History** window, the *Deleted files* filter lists files that were removed so they can be brought back. **Device Menu → Snapshots** creates a snapshot of a folder, compares it with the device (added, removed and changed files), and restores the files you tick. History is readable while the device is offline; comparing and restoring need a connection. Turn **Record file history** off in either window to stop recording (restores need recording on so they stay undoable). See [file history](docs/history.md).

Choose **Settings → Interface language** for English or 繁體中文. Switching closes tool windows and reloads the desktop while device connections and background file jobs continue. Save open edits first; switching is blocked while edits are unsaved or an interactive operation is pending. Language is remembered in the desktop WebView’s local storage. User-authored app content, file contents, device names, and command output are not translated. See [language behavior](docs/localization.md).

Tool windows can be dragged, resized, minimized, maximized, and closed. Double-click a title bar to toggle maximization. Each device currently supports one window per tool, with multiple document tabs in its editor. Web apps and custom apps share the same desktop.

| Shortcut | Action |
| --- | --- |
| F11 | Show the desktop or restore tool windows |
| Cmd/Ctrl + backtick | Switch tool windows |
| Cmd/Ctrl + W | Close the active tool window |
| Cmd/Ctrl + M | Minimize the active tool window |
| Cmd/Ctrl + S in a device editor | Save that device's current file |
| Enter on a file entry | Open the entry |

Native web-app windows use the operating system's window controls and are not managed by F11 or tool-window switching. The existing single-session IPC interface remains available for compatibility; device apps use explicit profile IDs and session generations instead.

## Files, search, and transfers

Select a file with a click, extend the selection with Cmd/Ctrl-click or Shift-click, and use Cmd/Ctrl+A to select all visible entries. Cmd/Ctrl+C, X, and V copy, cut, and paste files between Shell Projection device windows. File clipboard entries retain their original device and session generation; they are not retargeted after reconnection. The file clipboard is internal to Shell Projection, separate from the operating system's text clipboard.

Use the toolbar or context menu to create files/folders, rename, delete, inspect metadata, and edit octal permissions. The file list supports hidden entries, filtering, and sorting by name, type, size, or modification time. Metadata sorting reads additional information from the target. Batch deletion reports partial progress; directories must be empty.

Use Upload or Upload Folder to select PC content, Download to choose a PC destination folder, or copy/paste between connected devices. Paste, upload, and folder search use the last successfully opened directory, even if the address field contains an unsubmitted edit. The transfer dialog displays the destination device and path. Transfers run in the file-jobs window with progress, cancellation, and retry controls. Closing that window does not cancel its jobs. Same-name policies are rename, skip, or overwrite ordinary files; existing directories are not merged or overwritten. Data is transferred in chunks, staged, and verified before committing. Cut removes source entries only after verification. Completed destinations remain after partial failures; source deletion is not a transaction.

Search starts from the file manager's current folder in its own session and displays a folder-like result list. Choose filename or literal content search, with optional subfolders. The target executes `find`/`grep`; no global index, cross-device search, or extra target service is used. Searching and browsing never follow symlink directories. The current search timeout is 30 seconds; cancellation discards a pending command's result when it returns. See [API limits and semantics](docs/api.md).

Each device editor has independent document tabs. Search/replace and undo/redo operate on the current document; unsaved buffers remain when switching tabs. Save As creates another file or asks before overwriting an existing text file. The editor becomes read-only during pending editor operations, including Reload and Save As, and restores editing after completion, cancellation, or failure. Open With offers the built-in text editor, the Mac’s default text editor, download, program launcher, or terminal; an extension association can be saved as the default. The program launcher prepares a command for review. Terminal opening prepares a quoted executable path and waits for Enter; it does not translate arbitrary GUI programs into a local GUI.

Use **Open With → Default Local Editor (Copy Remote Files First)** to edit with a native Mac app (`open -t`; no additional configuration). Local files open directly. Remote text files are copied into a private folder on the Mac. Save in the external editor, then select **Write back to device** in **External editing copies**. Writes check the original content version and verify the result. Conflicts retain the local copy for manual merging; there is no automatic synchronization. Copies remain available after restarting, but an old session cannot write back: open a new copy from the reconnected device and merge your changes. Removing a record keeps its local file. The external-editor flow accepts UTF-8 text up to 1 MiB and is currently macOS-only. The built-in editor remains available without external apps.

Window positions/sizes and file associations are saved on the PC. Unsupported operations display a feature-unavailable prompt using the session's capability declaration, with a backend check as well.

## API and MCP

New integrations use [Device API v1](docs/api.md): explicit session ID/generation, separate read and write sources, declared capabilities, and stable error codes. A custom implementation registers only the operations it implements. The default POSIX drivers translate that interface to local/SSH/serial shell operations.

The [shared operation catalog](docs/operation-interface.md) supplies JSON input/output schemas, examples, source classification, availability and retry guidance. MCP clients can discover session operations with `operations_list` and inspect custom App definitions with `app_describe`.

A separate single-user stdio MCP executable shares the same Rust contracts and transfer engine:

```sh
npm run build:mcp
npm run test:mcp
```

It creates its own sessions and requires an explicitly verified SSH fingerprint. It does not reuse desktop login state or configure an agent automatically. See [MCP setup, tools, and examples](docs/mcp.md).

## Web apps

1. Open the web-app library from the top-left system menu and select the add action.
2. Enter a URL and an optional name. The hostname is used when the name is empty; URLs without a scheme default to HTTPS.
3. Launch the entry from the desktop or web-app library to open it in a native WebView window. Launching it again restores the existing window.

The library supports search, editing, removal, navigation to the app's home URL, and closing windows. Close an app's window before editing or removing its entry. The native web menu provides back, forward, reload, and home actions. Links that request a new tab navigate within the existing app window.

Web apps do not require a target connection. They use the computer's network and system WebView; SSH tunneling is not automatic. Entries survive restarts, but websites are not automatically reopened. This feature integrates websites inside Shell Projection; it does not export a separate `.app` bundle for each website.

Website login data is managed by the system WebView and is separate from Safari's data. Web apps use the same default WebView data store, so same-origin sites can share login state. Session lifetime depends on the website. Removing an entry does not clear website data.

Sites that require additional login popups, custom URL schemes, browser extensions, or a supported standalone browser may not complete every flow. A download manager is not currently provided.

## Custom apps

Agents can also create personal **HTML Apps** through MCP, using ordinary HTML/CSS/JavaScript for arbitrary layouts and an explicit device bridge for local and remote information. Installed Apps appear on the desktop and in the app library; sources and bindings survive restart. See [HTML App authoring and runtime API](docs/html-apps.md).

Open the custom-app library and create an app from the log viewer, test notes, or blank template. Edit its name, icon, and JSON definition, apply the preview, select targets and parameters, and try its operations before saving. Saved apps appear on the desktop; open apps appear in the bottom window switcher.

Custom apps support text, forms, lists, tables, buttons, and output views. Each read or write operation selects its own target alias. The library supports editing, duplication, removal, import, and export. Advanced editing currently uses JSON; a drag-and-drop layout editor is not available.

Each installed app remembers ordinary form values, target bindings, and automatic-refresh settings. Multiple connected targets can be used by different operations in the same app. Offline targets remain selected and are never silently replaced by another connection. After restarting, the app reads fresh data when its target is available. Sensitive fields, passwords, and execution results are not persisted. Use the reset-preferences action to clear an app's remembered settings.

Custom commands are user-authored code. Classifying a command as a read does not make the shell a read-only sandbox. Only run definitions whose commands you understand and trust.

See the [custom-app reference](docs/custom-apps.md) and [example definitions](examples/custom-apps) for the schema and execution rules. The detailed reference is currently in Traditional Chinese.

## Architecture

```text
Desktop UI / Tauri IPC
  ├─ ReadSource  ── implementation.read[operation]  ── target
  └─ WriteSource ── implementation.write[operation] ── target
                                                        │
                                              Shell or other adapter
                                                        │
                                              Local / SSH / Serial
```

| Layer | Responsibility | Source |
| --- | --- | --- |
| Operation | Typed intent, such as `files.read` or `files.write` | [`operations.rs`](crates/core/src/operations.rs) |
| Source | Separate read and write interfaces and target registries | [`operations.rs`](crates/core/src/operations.rs) |
| Implementation | Per-operation `{ target, execute }` bindings | [`operations.rs`](crates/core/src/operations.rs) |
| Driver / target | Translate operations into platform-specific commands | [`target.rs`](crates/core/src/target.rs) |
| Transport | Execute commands and return bytes, stderr, and exit status | [`transport/`](crates/core/src/transport) |

Linux and macOS currently share `ShellTarget`, with platform differences selected through `Platform`. File operations use POSIX commands, macOS process inspection uses `ps`, and Linux process inspection uses `/proc`. Connection implementations live in [`local.rs`](crates/core/src/transport/local.rs), [`ssh.rs`](crates/core/src/transport/ssh.rs), and [`serial.rs`](crates/core/src/transport/serial.rs).

Read and write sources may use different targets. Individual operations may override the default routing. Additional target types can implement the read and write traits without inheriting the shell adapter. The core crate does not depend on Tauri or the desktop UI.

```rust
use serde_json::Value;
use shell_projection_core::{operations::ReadOperation, target::Driver};

fn list_home() -> shell_projection_core::Result<()> {
    let driver = Driver::macos()?;
    let info = driver.read.invoke(ReadOperation::Info, Value::Null)?.json()?;
    let files = driver
        .read
        .invoke(ReadOperation::List, info["home"].clone())?
        .json()?;
    println!("{files}");
    // Mutations use driver.write.invoke(WriteOperation::..., input).
    driver.disconnect();
    Ok(())
}
```

See the [driver reference](docs/drivers.md) for routing examples and operation contracts, and the [architecture notes](docs/architecture.md) for design details. These documents are currently in Traditional Chinese.

## Target support

| Capability | Local macOS | SSH Linux | Serial shell |
| --- | --- | --- | --- |
| Directory browsing and desktop mapping | Supported | Supported | Supported |
| UTF-8 text reading, up to 1 MiB | Supported | Supported | Baud-rate dependent |
| Text saving with content verification | Supported | Supported | Supported; baud-rate dependent |
| Create folders, rename, remove | Supported | Supported | Supported |
| Chunked file/folder transfers | Supported | Supported | Supported; baud-rate dependent |
| Folder-scoped filename/content search | `find` / `grep` | `find` / `grep`; without them a shell glob walk and PC-side content search (16 MiB budget) | Same substitutes; PC-side content search limited to 64 KiB |
| File metadata / permissions | Supported | `stat` / `chmod`; without `stat`, `ls -lnd` + content-hash signatures | Same; verified on OpenWrt 25.12 (no `stat`) |
| Command execution | Supported | Supported | Supported (staged; no line-length limit) |
| Process listing and SIGTERM | macOS `ps` | Linux `/proc` | Linux `/proc` |
| Interactive terminal | Use the program launcher | Separate SSH PTY | Console mode; mutually exclusive with GUI mode (**Back to Console** switches back) |

When a target lacks a tool, the PC compensates instead of reporting the operation unsupported. Each operation is resolved once per connection to `native`, `shellFallback`, `hostEmulated` or `unsupported`, and the capability report shows which one is used, with its precision (for example, mtime to the second). The minimum target is a POSIX `sh` with `printf`, `test`, `cd` and globs, plus `cat`, `ls`, `wc`, `mv`, `rm` and `mkdir`; see [drivers](docs/drivers.md#能力替代capability-substitution).

This table describes implemented paths, not certification for every device. Available shell utilities, permissions, filesystem behavior, and serial performance vary by target.

## Configuration and migration

Settings are stored on the computer in Tauri's application-data directory. On macOS:

```text
~/Library/Application Support/dev.shell-projection.desktop/
```

| File | Contents |
| --- | --- |
| `connections.json` | Connection profiles and trusted host fingerprints |
| `web-apps.json` | Web-app names and URLs |
| `custom-apps.json` | Custom-app definitions |
| `app-state.json` | Per-app target bindings, ordinary form values, and refresh preferences |
| `desktop-settings.json` | Window geometry and file-extension associations |

To migrate custom apps together with their preferences, close the application and copy `custom-apps.json`, `app-state.json`, and `connections.json` together. Copy `web-apps.json` to move website entries and `desktop-settings.json` to move window geometry and file associations as well. These files may contain private paths and form values; keep backups private.

Exporting an individual custom app includes its definition only. Importing it creates a new app identity and does not transfer private runtime preferences. A local target always refers to the computer running Shell Projection. Connection profiles may also contain machine-specific paths, such as a private-key path, that need updating after migration.

SSH passwords, private-key contents, and passphrases are not stored. WebView cookies and login data are managed separately and are not included in these JSON files. Older Electron settings are not imported automatically. There is no one-click backup or migration workflow yet.

## Development and testing

Run commands from the repository root after `npm ci`:

| Command | Purpose |
| --- | --- |
| `npm start` | Start the Tauri development application |
| `npm run check` | Check JavaScript syntax, Rust formatting, and strict Clippy diagnostics |
| `npm test` | Build frontend assets and run frontend regressions and Rust workspace tests |
| `npm run test:ui` | Run native Tauri/WebView integration tests on macOS |
| `npm run test:terminal` | Verify ordered terminal input, failure handling, and session isolation |
| `npm run test:i18n` | Verify translation coverage, data preservation, and language-switch guards |
| `npm run test:i18n:ui` | Switch languages and verify persistence in the native macOS app |
| `npm run test:ssh` | Test the Rust SSH transport and Linux driver against Docker OpenSSH |
| `npm run test:devices` | Test multiple device windows in the native macOS app against two Docker SSH targets |
| `npm run package` | Build the release application bundle |
| `npm run build:mcp` | Build the standalone release MCP executable |
| `npm run test:mcp` | Exercise the stdio MCP protocol and device API on macOS |
| `npm run test:mcp:ssh` | Run a GUI-free MCP task and reconnect test against disposable Docker SSH |
| `npm run test:mcp:agent` | Let a real Codex agent complete and verify an isolated MCP device task (manual; consumes model quota) |
| `npm run package:release` | Build separate macOS arm64 archives and checksums |

Rust tests cover source routing, real macOS file and process operations, content conflicts, SSH loopback transport, the serial protocol against a real shell on a pseudo-terminal (with injected corruption, drops and noise), configuration persistence, and custom-app validation and execution.

Native UI tests exercise actual Rust IPC, tool windows, editing, command execution, web-app lifecycle and permission isolation, and custom-app workflows. They also exit and restart the application to verify preference restoration, offline bindings, sensitive-value exclusion, and saving before exit. The report is written to `artifacts/tauri-smoke.json`. Tests use isolated temporary data; process-termination tests target their own `sleep` process.

### GitHub CI

[CI](.github/workflows/ci.yml) uses GitHub-hosted macOS and Ubuntu runners. It requires no developer Mac, self-hosted runner, private SSH device, or secrets. macOS covers the desktop/local integration; Ubuntu covers the headless packages and disposable Docker SSH/MCP tasks. See [CI and releases](docs/releasing.md) and the [physical-target and agent acceptance plan](docs/testing.md).

### Docker SSH integration

Start Docker Desktop, then run:

```sh
npm run test:ssh
```

The test builds [`tests/ssh/Dockerfile`](tests/ssh/Dockerfile), starts an Alpine Linux/BusyBox container with a real OpenSSH server, and publishes a random SSH port only on `127.0.0.1`. It exercises the project's Rust transport and driver, including:

- Password authentication, incorrect-password rejection, fingerprint rejection, and reconnection.
- Device discovery, unusual filenames, read/save/download, conflict detection, rename, and removal.
- Working directories, stdout, stderr, exit status, binary data, and `/proc` process listing.
- Interactive PTY execution, resize requests, timeouts, output limits, and disconnect behavior.

The fixture uses the test-only account `fixture` with password `test-only`, mounts no host directories, and removes the container after the test completes or fails. The built image is retained for reuse. Personal desktop settings are not modified. Docker tests are opt-in and are not started by `npm test`.

`test:ssh` covers the transport and driver layers. For the full multi-device GUI workflow, run:

```sh
npm run test:devices
```

This starts two independent OpenSSH containers and the native Tauri application with an isolated profile. It verifies concurrent sessions, independent editors, saving to a device while another is focused, PTY output isolation, custom-app routing, window close/minimize behavior, failed connections, and stale requests after reconnection. The runner also tests file paste, scoped search, editor tabs, save-as, permissions, unsupported-feature prompts, window preferences, and MCP SSH sessions. It reads both containers directly to verify that only the intended file changed. The report is saved to `artifacts/device-smoke.json`; containers and temporary settings are removed afterward.

## Safety and limitations

- Fatal SSH transport errors mark the session disconnected. Reconnect creates a new session generation without requiring a manual disconnect first; ordinary command failures and command timeouts do not invalidate a healthy connection.
- The UI displays queried device state. Disconnected snapshots are marked stale, and write commands are not automatically replayed after reconnection.
- Text saving checks a SHA-256 content version, prepares a temporary file in the same directory, uses `cp -p` to retain ordinary attributes, replaces the file, and reads it back for verification. Direct editing of symlinks, binary files, and invalid UTF-8 is rejected.
- Version checking and replacement are not an atomic transaction or a cross-process lock. Replacing an inode affects hard links. Complete ACL and extended-attribute preservation is not guaranteed; the editor is intended for ordinary text files.
- Rename checks and PID identity checks can race with other processes. Process termination sends SIGTERM; it does not guarantee that the process has exited.
- Removal does not use a trash folder. Only empty directories can be removed.
- Local operations follow macOS permissions and privacy controls. The application does not automatically elevate privileges.
- Serial commands execute sequentially. Commands and stdin are staged in short, checksummed chunks and verified before they run, and a staged command runs at most once. Damaged frames are retried at once; if retries run out but the shell still answers a resync, only that operation fails and the error says whether the command ran. The connection closes only on link failure, or when the shell stops answering without a reboot/login sign. A command timeout sends Ctrl-C and keeps the session.
- Serial ports are opened exclusively (lock file plus `flock` on the device): a second Shell Projection process, such as the MCP server while the desktop holds the port, is refused at once. Programs that do not use `flock` (for example `screen`) are not blocked.
- stdout and stderr of serial commands are returned separately; `max_bytes` bounds both together. Their relative ordering is not preserved. Background children that keep stdout open do not delay the result.
- If the device reboots or its shell is logged out or replaced while in Serial GUI mode, the session returns to the console with a notice; log in again and re-enable Serial GUI. Once bootloader or kernel output appears, the transport sends nothing more (input during boot can stop autoboot), and enabling Serial GUI while boot messages are still arriving is refused without sending input; a silent stretch of a boot cannot be told apart from an idle shell. **Back to Console** in the serial device window leaves GUI mode without reconnecting (it restores the terminal settings and removes the staging directory).
- A full or read-only staging area is reported with the directory and free space; the staged files are removed and the session stays usable.
- Line noise that a tty interprets as a control character (Ctrl-C, or Ctrl-D/Ctrl-Z when `stty` is unavailable, as on stock OpenWrt) can still interrupt a command or log the shell out. This is not prevented; a logout is detected afterwards and returns the session to the console.
- Only the trusted local desktop can invoke native device operations. External web-app windows have no Tauri capabilities and do not receive connection or terminal events. External navigation is limited to HTTP/HTTPS URLs without embedded credentials.

## Repository layout

```text
crates/core/           Rust API, sources, targets, transports, transfers, and stores
crates/mcp/            Standalone stdio MCP adapter
src-tauri/             Native application, device sessions, IPC, and dialogs
src/renderer/          Desktop UI, window management, window switcher, and app views
scripts/               Frontend build and integration-test runners
tests/ssh/             Docker OpenSSH fixture
examples/custom-apps/  Importable custom-app definitions
docs/                  Architecture, driver, and custom-app references
```

`Cargo.lock` and `package-lock.json` are retained for reproducible dependency resolution. Build output, generated schemas, and test artifacts are excluded by `.gitignore`.

## Contributing

See [Contributing](CONTRIBUTING.md) for setup and pull requests, and [Security](SECURITY.md) for vulnerability reporting. Use [GitHub Issues](https://github.com/C-ZW/shell-projection/issues) for bugs and feature requests.

For bug reports, include the host OS, connection type, target OS and shell, steps to reproduce, and expected versus actual behavior. Remove credentials and private device data from logs before sharing them.

Keep changes focused and preserve the separation between operations, sources, targets, and transports. Add relevant coverage when changing behavior, run `npm run check` and `npm test`, and run the native UI or Docker SSH tests when those paths are affected. Describe the change and validation results in the pull request.

## License

Licensed under the [MIT License](LICENSE). Copyright © 2026 C-ZW and Shell Projection contributors. Third-party dependencies retain their own licenses.

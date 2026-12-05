# Shell Projection

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Some embedded Linux devices cannot do certain things themselves. Shell Projection lets a PC do them instead: a file manager, a text editor, search, PC-side file history and snapshots with diff and restore, and a serial console log. It reaches the device over SSH, a local shell, or a bare serial console, through a desktop app, a local web server for an ordinary browser, and an MCP server.

Nothing is installed on the device. When the device lacks a tool such as `stat`, `base64`, `find`, `grep` or a checksum tool, the PC substitutes for it; see [Target support](#target-support).

This is a personal side project. It is built with Rust and Tauri. It is developed and tested on macOS.

## Validation status

- **Serial has never been tested on physical hardware: no real UART, no USB-serial adapter, no real board.**
- Serial is validated against stock OpenWrt 25.12.6 (armsr/armv8, BusyBox) running in QEMU, with the console on a host pseudo-terminal. A local scorecard, `npm run test:serial-qemu`, has 29 cases, all passing on the current branch, including a reconnect after a reboot. It is a local pre-merge gate and does not run in CI.
- The serial protocol also has a pseudo-terminal test suite against a local shell, with injected corruption, drops and noise (`crates/core/tests/serial_link.rs`, macOS only).
- SSH is tested against a disposable Alpine/OpenSSH Docker container, in CI.
- The desktop UI is tested by scripted smoke runs of the native app on macOS.
- The web front end is tested by the same scenarios in headless Google Chrome on macOS (`npm run test:web`, in CI on macOS), plus Rust protocol tests and a transport test on a stub DOM. Safari, Firefox, headed browsers and any non-macOS desktop are untested; there is no remote access. See [web front end](docs/web.md).
- Windows and Linux desktop builds are not built or tested. The MCP server, the core, and the service and web server crates build and run their tests on Linux in CI.
- Other boards, BusyBox builds and distributions are untested.

Details and commands: [testing](docs/testing.md).

## Features

- **Files:** browse, sort, filter, create, copy/cut/paste, rename, delete, metadata and permissions, and transfers between the PC and devices, or between devices.
- **Editor:** document tabs, search/replace, undo/redo, save-as. Saves check a SHA-256 content version and are read back.
- **Search:** target-side `find` and `grep` in the selected folder of one session, or a PC-side substitute when the device has no such tool.
- **Commands and processes:** run a command in a directory, see stdout, stderr and exit status; list processes and send SIGTERM; interactive terminal over SSH.
- **File history and snapshots:** the PC records the previous and new content of files changed through the desktop or MCP (up to 1 MiB per file), keeps explicit snapshots of directory trees, and offers diffs and undoable restores. See [file history](docs/history.md).
- **Serial console log:** console output of serial sessions is saved on the PC (5 MiB, one rotated file, mode 0600). It is captured only while the session is in console mode, not while Serial GUI mode is active. See [console log](docs/console-log.md).
- **Devices:** saved local, SSH and serial devices appear on the desktop. Several sessions can be open at once; each tool window is bound to one device. SSH supports password, private-key and agent authentication, and requires a verified host fingerprint.
- **Web front end:** the same UI in a browser tab on the same PC, from a loopback-only server protected by an access token; one controlling tab, an in-page PC path chooser instead of native dialogs. Read the [security model](docs/web.md#security-model) first. Run it from source with `npm run web`. See [web front end](docs/web.md).
- **MCP server:** a standalone local stdio server with the same operations for one agent client. See [MCP](docs/mcp.md).
- **Apps:** web apps in a native WebView window, declarative custom apps ([custom apps](docs/custom-apps.md)), and HTML apps written by an agent through MCP ([HTML apps](docs/html-apps.md)).
- **Languages:** English and Traditional Chinese for built-in controls. See [interface languages](docs/localization.md).

## Demo videos

Ten recordings of the macOS app using disposable SSH devices. None shows a serial connection. [Recording notes and reproduction](docs/demos/README.md).

[![Device dashboard](docs/demos/07-html-dashboard.png)](docs/demos/07-html-dashboard.mp4)

| Feature | Recording |
| --- | --- |
| Window switcher | [Open, minimize, restore, and close windows](docs/demos/01-workspace.mp4) |
| Files and editor | [Edit, verify a save, and switch document tabs](docs/demos/02-files-editor.mp4) |
| Search and transfer | [Find a file and copy it to another device](docs/demos/03-search-transfer.mp4) |
| Commands | [Device output and exit status](docs/demos/04-device-tools.mp4) |
| Terminal and processes | [Interactive SSH and process inspection](docs/demos/05-terminal-processes.mp4) |
| Custom apps | [Read and append device notes](docs/demos/06-custom-app.mp4) |
| HTML apps | [Refresh a dashboard backed by two devices](docs/demos/07-html-dashboard.mp4) |
| Web apps | [Open a website in its own native window](docs/demos/08-web-app.mp4) |
| External editor | [Edit with TextEdit, explicitly write back, then verify](docs/demos/09-external-editor.mp4) |
| Languages | [Switch between English and Traditional Chinese](docs/demos/10-language.mp4) |

For MCP, see the [protocol transcript](docs/demos/mcp-transcript.txt) and the [rerunnable script](scripts/demo-mcp.cjs).

## Getting started

The desktop app needs macOS. Prebuilt packages (Apple Silicon desktop ZIP and MCP archive) are produced by `npm run package:release` and attached to a release when one is published; they are not signed or notarized. GitHub's source archives contain source only. See [Install and upgrade](docs/install.md) for the complete guide, standalone MCP setup and SSH fingerprints.

### From source

Prerequisites:

- Xcode Command Line Tools (`xcode-select --install`), which also provide Git.
- Rust through rustup; [`rust-toolchain.toml`](rust-toolchain.toml) selects Rust 1.95.
- Node.js 22 or later and npm.

```sh
git clone https://github.com/C-ZW/shell-projection.git shell-projection
cd shell-projection
npm ci
npm start
```

For a source ZIP, extract it and run `npm ci` and `npm start` in the folder that contains `package.json`. To build a standalone app:

```sh
npm run package -- -- --locked
```

The bundle is written to `target/release/bundle/macos/Shell Projection.app`. `npm run package:release` produces separate desktop and MCP archives, a manifest and SHA-256 checksums under `dist/releases/`. The GitHub Release workflow runs CI first and creates a draft release for a matching version tag.

To use a browser tab instead of the desktop window, run `npm run web` and open the address it prints. That address carries an access token equivalent to a shell on your PC; read the [security model](docs/web.md#security-model) first. The desktop app and the web server cannot use the same profile at the same time.

Docker is needed only for the Docker integration tests. QEMU and python3 are needed only for the serial scorecard. Ordinary use needs no `.env`, database or API key.

### First connection

- **Local:** Settings, Advanced, Open local Mac tools. Operations run on your Mac with your user's permissions; choose a test directory.
- **SSH:** give host, port, user and an authentication method. Verify the host fingerprint before accepting it. A changed fingerprint is rejected afterwards.
- **Serial:** the terminal opens with login instructions. Log in to the device shell, then select **Logged In — Enable Serial GUI**. The app probes the device and opens its file manager. The shell needs `sh`, `printf`, `cat` or `dd`, `rm`, `mv`, `mkdir`, a writable staging directory, and one of `base64`, `od` or `hexdump`. A checksum tool (`cksum`, `sha256sum` or `md5sum`) is used for verification when present. **Back to Console** leaves GUI mode. The terminal and GUI mode are mutually exclusive.

More on windows, files, transfers, web apps and settings files: [desktop guide](docs/desktop.md).

## Target support

| Capability | Local macOS | SSH Linux | Serial shell |
| --- | --- | --- | --- |
| Directory browsing | Supported | Supported | Supported |
| UTF-8 text read, up to 1 MiB | Supported | Supported | Supported; slow at low baud rates |
| Text save with content verification | Supported | Supported | Supported; slow at low baud rates |
| Create folders, rename, remove | Supported | Supported | Supported |
| Chunked file and folder transfer | Supported | Supported | Supported; slow at low baud rates |
| Folder-scoped name and content search | `find` / `grep` | `find` / `grep`; without them a shell glob walk and PC-side content search (16 MiB budget) | Same substitutes; PC-side content search limited to 64 KiB |
| Metadata and permissions | Supported | `stat` / `chmod`; without `stat`, `ls -lnd` plus content-hash signatures | Same; exercised on OpenWrt 25.12.6, which has no `stat` |
| Command execution | Supported | Supported | Supported (staged; no line-length limit) |
| Process list and SIGTERM | macOS `ps` | Linux `/proc` | Linux `/proc` |
| Interactive terminal | Use the program launcher | Separate SSH PTY | Console mode only |

Each operation is resolved once per connection to `native`, `shellFallback`, `hostEmulated` or `unsupported`. The capability report shows which one is used and its precision, for example mtime to the second. The minimum target is a POSIX `sh` with `printf`, `test`, `cd` and globs, plus `cat`, `ls`, `wc`, `mv`, `rm` and `mkdir`. File transfers also need `dd` (or `tail -c` plus `head -c`) and `chmod`. See [drivers](docs/drivers.md#能力替代capability-substitution) (Traditional Chinese).

The table describes implemented paths, not certification for any device. Available utilities, permissions, filesystems and serial speed vary.

## Known limitations

- **Reboot while a request is in flight.** Serial: when the device reboots or logs out, the session returns to the console. A request that was running when the shell died can leave the console unable to receive input; with the OpenWrt QEMU guest only restarting QEMU fixed it. After a reboot, wait about 10 seconds or more before sending requests, then reconnect until GUI mode works again. Reboot behaviour on a physical UART is unverified: it may not have this QEMU problem, but input sent during boot can still interrupt autoboot. Once bootloader or kernel output appears, the transport sends nothing; the check that input is being consumed measures the host's transmit queue, and a frame already in flight can still reach the device after boot output starts. SSH: fatal transport errors mark the session disconnected; a write whose result is unknown is never replayed after reconnecting. See [drivers](docs/drivers.md) (Serial details).
- **Preconditions are not atomic.** On a POSIX shell target, preconditions are checked as late as the device shell allows and are never atomic: there is no transaction and no cross-process lock. `files.install` with `expected` re-tests the signature in the same device command as the `mv`. Guarded `files.remove` (including a restore that deletes a file, and each file a cut removes) re-tests in the same command as the `rm`, `files.chmod` re-tests the type and signature in the same command as the `chmod`, and `files.rename` tests the destination in the same command as the `mv`, but each still has a race between that final check and the change. A snapshot restore likewise re-tests the directories above each path (still directories, or the links the snapshot recorded) at the start of every command that writes the path or its staging copy, with the same race. A cut removes source directories with `rmdir`, which only removes empty ones, without re-testing their identity. `files.create` publishes a complete staged file with `ln`; without hard links (no `ln`, FAT) it re-tests the absence in the same command as the `mv`, so a path created by another writer between the two is replaced. Editor saves re-test the content in the same command as the `mv` (with `sha256sum`, `md5sum`, or, without either, against a bounded copy taken on the device before the version was read), not atomically. Replacing a file's inode affects hard links; ACLs and extended attributes are not fully preserved. PID checks can race; SIGTERM does not guarantee the process exits.
- **Metadata-only signatures.** On devices without a hash tool, the signature of a file larger than the PC hashing budget (64 KiB over serial) is metadata only. Installing over such a file is refused, and a same-size rewrite within the same second as the previous change may not be detected. See [drivers](docs/drivers.md).
- **History limits.** 1 MiB per file and 64 MiB per device (unique content), 10,000 versions per device. Larger files are recorded as skipped. Old versions are pruned first; snapshots are not pruned but count toward the 64 MiB, so pinned snapshot content can exceed it. Diffs compare content only, so a permission-only change shows as unchanged. See [file history](docs/history.md).
- **Serial console log** is not captured while Serial GUI mode is active.
- **Serial line noise.** Noise that a tty reads as Ctrl-C, or Ctrl-Z when `stty` is missing (as on stock OpenWrt), can interrupt or stop a command. During GUI mode the session shell ignores end-of-file (`set -o ignoreeof`, tested with bash; BusyBox ash not tested), so Ctrl-D logs it out only on a shell without that option. This is detected afterwards, not prevented. Noise can also turn a line the app types into another command, which then runs (only verified scripts are safe from this). If that command is a program reading the console that ignores Ctrl-C, such as `ed` made out of `dd`, the app types end-of-file (only where the shell ignores it) and gives up if that does not end the program either: a full-screen program, or any such program on a shell without `ignoreeof`, makes the app close the connection; end it from the console after reconnecting (and run `stty sane` if typing does not echo). See [drivers](docs/drivers.md) (Serial details).
- **Serial replies damaged into another kind.** A reply frame names its kind in one byte that no checksum covers. A "not recorded" reply is checked against the run status before the command is reported as not run; a "started" reply damaged into "verification failed" or "not staged" (several bit errors in that one byte) makes the host stage the script again, which can rewrite an uploaded script while the device is still reading it. The run id still prevents a second run.
- **Serial port sharing.** The port is opened exclusively (lock file plus `flock`). A second Shell Projection process, such as the MCP server while the desktop holds the port, is refused. Programs that do not use `flock`, such as `screen`, are not blocked.
- **Serial output.** stdout and stderr of a command are returned separately; their relative order is not kept.
- **Serial background processes.** A background process started by a serial command that keeps the command's stdout or stderr (`daemon &`, say) goes on writing to the capture file on the device after the call returned. The file is deleted once its output was copied, but while the process holds it open it still takes space on the device's staging filesystem (often a RAM-backed tmpfs). The output limit applies only to what the PC copies back, not to these writes. Redirect the output of long-running background processes (`>/dev/null 2>&1`). See [drivers](docs/drivers.md) (Serial details).
- **Serial boot detection.** Enabling Serial GUI types nothing while the console shows a boot that has not finished: boot output in the last 100 ms, or a bootloader or kernel start message seen earlier with no login prompt or recognisable shell prompt after it (a bootloader countdown followed by silence, say). It goes only by output the app has seen: a silent bootloader or boot phase that started before the app connected, or whose messages scrolled out of the last 8 to 16 KiB, cannot be told from an idle shell. A shell prompt it does not recognise (one with spaces, such as `[root@host ~]# `, or ending in `> `) shown after a reboot without a login prompt blocks GUI mode until a recognisable prompt appears or the app reconnects. See [drivers](docs/drivers.md) (Serial details).
- **Serial run evidence.** Each serial command runs at most once, decided by marker files in the device's staging directory. If something on the device deletes those files after the run request may have arrived, the result is reported as unknown, the command is not sent again and GUI mode is left.
- **Web front end.** Loopback only; the printed address carries a token that is equivalent to a shell on this PC and on the connected devices. No TLS, no multi-user support, no remote access. One controlling tab. On a Linux server, upload and download do not work (the PC side of a transfer is the local device, which needs macOS); the page disables Upload with a hint and leaves Download out of the context menu. Terminal output is dropped (with a marker) when the browser cannot keep up, a tab that stops reading altogether (more than 64 MiB queued) is disconnected and reconnects, and a browser that discards a background tab loses its unsaved text. Validated only in headless Chrome on macOS. It and the desktop app cannot use one profile at the same time. See [web front end](docs/web.md#limits-and-known-limitations).
- **Transfers.** Two selected items with the same name are refused unless Rename is chosen. Pasting into a source's own folder (except with Rename, which makes a renamed copy), or a folder inside it, is refused on the same device even through a symbolic link: the device compares folders with `test -ef` and `cd -P`, and a shell without them makes same-device transfers fail instead. Copies keep the mode, but a copy belongs to the login user: setuid (setgid on a file) is kept only when the copy's owner (group) is the source's, otherwise it is dropped and listed in the job's `warnings` (shown in the file-jobs window); owner, times and ACLs are not kept. A cut keeps its source when the device did not apply the intended mode. A cut between two sessions (which may reach one device) renames the source aside while it checks that the copy is a different entry, so the source is briefly not at its path, and an interrupted connection can leave it under `.shell-projection-cut-<id>`. Folder transfers compare the destination with every source folder (`test -ef`), so a bind-mounted source folder is refused; this is tested with a simulated mount only. See [drivers](docs/drivers.md).
- **Removal** does not use a trash folder; only empty directories can be removed.
- **SSH host-key pins.** The desktop app and the web server pin each SSH host key under `[host]:port`, compared with surrounding spaces and letter case ignored, in `connections.json` in the app data directory (on macOS `~/Library/Application Support/dev.shell-projection.desktop/`, see [desktop](docs/desktop.md#configuration-and-migration)). There is no command to forget a pin. After a legitimate key change, and also when older releases saved pins under two spellings of one host (`[Router.lan]:22` and `[router.lan]:22`) with different keys, every connection to that host is refused as a changed host key. To recover, verify the current key with the device administrator, quit the desktop app and the web server, and delete that host's entries from `hosts` in `connections.json`; the next connection asks to trust the key again.
- **Packaging.** macOS Apple Silicon only. Packages are not Developer ID signed or notarized and there are no automatic updates.
- **Languages.** Core error and capability messages are Traditional Chinese. The desktop maps common ones to English; MCP clients get the original text. See [API](docs/api.md#language-of-messages).

## Development and testing

Run from the repository root after `npm ci`.

| Command | Purpose |
| --- | --- |
| `npm start` | Start the Tauri development application |
| `npm run check` | JavaScript syntax, Rust formatting, strict Clippy |
| `npm test` | Frontend build, frontend regressions, Rust workspace tests (includes the serial pseudo-terminal tests on macOS) |
| `npm run web` | Build the UI and run the loopback web server; open the address it prints ([web front end](docs/web.md)) |
| `npm run test:ui` | Native Tauri/WebView integration tests on macOS |
| `npm run test:terminal` | Terminal input ordering and session isolation |
| `npm run test:i18n` | Translation coverage and language-switch guards |
| `npm run test:i18n:ui` | Language switching in the native macOS app |
| `npm run test:ssh` | Rust SSH transport and Linux driver against Docker OpenSSH |
| `npm run test:devices` | Multiple device windows in the native app against two Docker SSH targets |
| `npm run test:web` | The UI scenarios against the web server in headless Chrome on macOS (system Chrome, or `SP_CHROME`) |
| `npm run test:web:i18n` | Language switching through the web server in headless Chrome (local only) |
| `npm run test:web:devices` | Multiple device windows through the web server against two Docker SSH targets (local only) |
| `npm run test:mcp` | stdio MCP protocol and device API on macOS |
| `npm run test:mcp:ssh` | GUI-free MCP task and reconnect against Docker SSH |
| `npm run test:serial-qemu` | Serial scorecard against OpenWrt in QEMU (local only; needs `qemu-system-aarch64` and python3) |
| `npm run test:serial-desktop` | The native desktop driving serial OpenWrt in QEMU (local only; needs `qemu-system-aarch64`, python3 and the OpenWrt image, cached or `SP_OPENWRT_IMAGE`) |
| `npm run test:mcp:agent` | A real Codex agent completes an MCP device task (manual; uses model quota) |
| `npm run test:html:agent` | Agent-authored HTML apps in the native desktop (manual) |
| `npm run build:mcp` | Build the standalone release MCP executable |
| `npm run package` | Build the release application bundle |
| `npm run package:release` | Build separate macOS arm64 archives and checksums |

[CI](.github/workflows/ci.yml) runs on GitHub-hosted runners with no secrets. The macOS job runs `check`, `npm test`, `test:ui`, `test:web` and `test:mcp`. The Linux job lints, tests and builds the core, MCP, service and web crates, and runs `test:ssh` and `test:mcp:ssh`. `test:devices`, `test:i18n:ui`, `test:web:devices`, `test:web:i18n`, `test:serial-qemu`, `test:serial-desktop` and the agent runs are not in CI. Both QEMU runners skip with success when QEMU is missing unless `SP_REQUIRE_QEMU=1`. See [CI and releases](docs/releasing.md) and [testing](docs/testing.md).

## Architecture

```text
Desktop UI (Tauri IPC), browser UI (WebSocket) or MCP server
  ├─ ReadSource  ── implementation.read[operation]  ── target
  └─ WriteSource ── implementation.write[operation] ── target
                                                        │
                                              Shell target (POSIX)
                                                        │
                                              Local / SSH / Serial
```

| Layer | Responsibility | Source |
| --- | --- | --- |
| Operation and source | Typed intents and separate read and write interfaces | [`operations.rs`](crates/core/src/operations.rs) |
| Capability | Per-connection strategy for each operation | [`capability.rs`](crates/core/src/capability.rs), [`substitute.rs`](crates/core/src/substitute.rs) |
| Target | Translate operations into shell commands | [`target.rs`](crates/core/src/target.rs) |
| Transport | Run commands; return bytes, stderr and exit status | [`transport/`](crates/core/src/transport): `local.rs`, `ssh.rs`, `serial/` |

The core crate does not depend on Tauri or any UI. The desktop and the web server share one front-end-neutral backend, `crates/service`; the renderer reaches either through a transport seam in `bridge.js` ([architecture notes](docs/architecture.md)). See the [driver reference](docs/drivers.md) and [architecture notes](docs/architecture.md), both in Traditional Chinese, and the English [API](docs/api.md) and [operation interface](docs/operation-interface.md).

## Repository layout

```text
crates/core/           Rust API, sources, targets, transports, transfers, history, stores
crates/mcp/            Standalone stdio MCP server
crates/service/        Backend shared by the desktop and web front ends: device sessions, jobs, history, stores, front-end lock
crates/web/            Loopback web server (`shell-projection-web`): HTTP, WebSocket, access token
src-tauri/             Native application, IPC, dialogs, menus, windows
src/renderer/          UI shared by both front ends (transport-web.js is web only)
scripts/               Frontend build, test runners, demo scripts
tests/ssh/             Docker OpenSSH fixture
examples/custom-apps/  Importable custom-app definitions
docs/                  Reference documents
```

## Documentation

| Document | Language | Content |
| --- | --- | --- |
| [Install and upgrade](docs/install.md) | English | Packages, MCP setup, fingerprints |
| [Desktop guide](docs/desktop.md) | English | Windows, files, transfers, web apps, settings files |
| [Web front end](docs/web.md) | English | Browser access: start-up, security model, differences from the desktop |
| [MCP](docs/mcp.md) | English | Tools and examples |
| [API](docs/api.md) | English | Device API v1 |
| [Operation interface](docs/operation-interface.md) | English | Descriptors and discovery |
| [File history](docs/history.md) | English | History, snapshots, diff, restore |
| [Console log](docs/console-log.md) | English | Serial console log |
| [Testing](docs/testing.md) | English | Validation status and acceptance plans |
| [CI and releases](docs/releasing.md), [release notes](docs/release-notes.md) | English | |
| [HTML apps](docs/html-apps.md), [interface languages](docs/localization.md) | English | |
| [Drivers](docs/drivers.md), [architecture](docs/architecture.md), [custom apps](docs/custom-apps.md) | Traditional Chinese | Driver, design and custom-app references |

## Contributing

See [Contributing](CONTRIBUTING.md) and [Security](SECURITY.md) (the web server's security model is in [web front end](docs/web.md#security-model)). Use [GitHub Issues](https://github.com/C-ZW/shell-projection/issues) for bugs. Include host OS, connection type, target OS and shell, steps, and expected versus actual behavior, and remove credentials and private data from logs.

## License

Licensed under the [MIT License](LICENSE). Copyright © 2026 C-ZW and Shell Projection contributors. Third-party dependencies retain their own licenses.

# Recorded demos

These recordings use the actual macOS application and two disposable SSH containers, not simulated responses. All device files, hostnames, credentials, and the web page are test fixtures. Every recording uses SSH devices. None shows a serial connection, neither real hardware nor the OpenWrt guest in QEMU, and none shows the serial console log or file history windows. Serial behavior is described in [drivers](../drivers.md) and its validation in [testing](../testing.md#validation-status). The recordings show what the SSH path looks like in the desktop; the file manager, editor, search and transfer windows are the same for a serial device, but only after login and **Enable Serial GUI**, and they are slower. On a serial device the terminal and the GUI are mutually exclusive.

## Watch

| Demo | Video | Preview |
| --- | --- | --- |
| Window switcher | [MP4](01-workspace.mp4) | [PNG](01-workspace.png) |
| Files and built-in editor | [MP4](02-files-editor.mp4) | [PNG](02-files-editor.png) |
| Search and cross-device copy | [MP4](03-search-transfer.mp4) | [PNG](03-search-transfer.png) |
| Command execution | [MP4](04-device-tools.mp4) | [PNG](04-device-tools.png) |
| Terminal and process manager | [MP4](05-terminal-processes.mp4) | [PNG](05-terminal-processes.png) |
| Custom app read/write | [MP4](06-custom-app.mp4) | [PNG](06-custom-app.png) |
| HTML dashboard | [MP4](07-html-dashboard.mp4) | [PNG](07-html-dashboard.png) |
| Native web app | [MP4](08-web-app.mp4) | [PNG](08-web-app.png) |
| External text editor | [MP4](09-external-editor.mp4) | [PNG](09-external-editor.png) |
| English / Traditional Chinese | [MP4](10-language.mp4) | [PNG](10-language.png) |

Recordings are muted, trimmed, and modestly sped up. Web-app and external-editor videos join separate window captures; they are edited walkthroughs rather than continuous desktop recordings. The command video shows opening the tool, entering a command, running it, and reading its output and exit status. The custom-app video uses a preinstalled definition. The web page is a static localhost fixture, while the HTML dashboard actually reads both SSH devices and refreshes changed metrics. The external-editor video shows real TextEdit changes, explicit writeback and device readback; it includes choosing the external editor, saving the local copy, confirming write-back, and reopening the remote file.

Re-recorded on 2026-09-11 using the current interface. Built-in controls use English, and the language video shows English → Traditional Chinese → English. The Dock shows friendly device names. User-authored App labels and content retain their original language: the notes example has Chinese labels, while the dashboard is English. TextEdit and other operating-system controls follow the Mac’s language.

The [MCP transcript](mcp-transcript.txt) is actual stdout from the script below, not a screen recording. Terminal-app recording was unavailable through the computer-control tool. The script can be rerun without the desktop app.

## Reproduce the recording environment

Install the normal source prerequisites, Docker, Python 3, and FFmpeg. Isolated debug UI recordings/tests require macOS 14 or later. Build the application and start isolated fixtures:

```sh
npm ci
npm run build:frontend
cargo build --locked -p shell-projection
node scripts/demo-fixtures.cjs
```

The fixture runner prints a temporary directory and stays running. In another terminal, use the printed directory:

```sh
SHELL_PROJECTION_SMOKE=DEMO_ROOT SHELL_PROJECTION_APP_DIR=DEMO_ROOT/profile target/debug/shell-projection
```

The debug-only `demo-mode` marker disables automatic smoke-test actions. This launch uses the fixture profile rather than personal connections. Connect the saved SSH devices with the fixture password `test-only`. Stop the fixture runner with Ctrl+C when finished; it removes its containers and stops its web server.

To demonstrate the standalone MCP workflow against the same fixtures:

```sh
node scripts/demo-mcp.cjs DEMO_ROOT
```

For window-scoped recording on macOS, `python3 scripts/demo/windows.py projection` lists matching application window IDs. Choose the window owned by the isolated demo process. Record only the intended window, without audio:

```sh
screencapture -x -v -V60 -lWINDOW_ID recording.mov
ffmpeg -i recording.mov -an -vf 'scale=1440:-2,fps=24' -c:v libx264 -crf 23 -pix_fmt yuv420p -movflags +faststart demo.mp4
```

# Web front end

`shell-projection-web` serves the same UI as the desktop app to an ordinary browser on the same PC. It is a third front end over the shared backend crate `crates/service`, next to the desktop app (Tauri) and the MCP server. The backend, the devices, the profile data and the operations are the same; only the window around them is a browser tab.

Read the [security model](#security-model) before using it: the address the server prints is a credential equal to a shell on your PC.

## When to use it

Use the desktop app when you can: it has native file dialogs, a native menu, native web-app windows and the external-editor flow. Use the web front end when a browser tab fits better, for example to keep the UI next to other tabs or to use the browser's own zoom and find tools. The server must run on the PC that holds the files and the device connections; the browser must be on that same PC (see [Remote access](#remote-access-is-not-supported)).

It is run from source. Release archives do not contain it. It is validated only in headless Chrome on macOS; see [Limits and known limitations](#limits-and-known-limitations).

## Starting it

Prerequisites are those of [building from source](../README.md#from-source): Rust, Node.js 22 or later, and `npm ci`. On Ubuntu, also install `build-essential`, `pkg-config`, `perl` and `libudev-dev` (see [build only the MCP server](install.md#build-only-the-mcp-server)).

```sh
npm run web
```

This builds the UI into `dist-web` (`npm run build:frontend`), then runs `cargo run --locked -p shell-projection-web --`, a debug build. The UI is embedded in the binary at compile time, so rebuild after changing anything under `src/renderer`. Arguments after `npm run web --` go to the server:

| Option | Meaning |
| --- | --- |
| `--port PORT` | Port on `127.0.0.1`. Default 47321; 0 picks a free port. The server does not choose another port when the one asked for is busy; it exits. |
| `--url-file PATH` | Also write the address to `PATH`: a new file (an existing file or a link is never overwritten), readable by this user only (mode 0600). |
| `-h`, `--help` | Show the usage text. |

There is no option to listen on another address.

On start the server prints one line to standard output:

```text
Shell Projection web server: http://127.0.0.1:47321/#token=<43 characters>
```

Open that exact address in a browser on this PC. The server never opens a browser itself. The token is new on every start. The address is printed once and logged nowhere else; it stays in your terminal's scrollback (and in the `--url-file` file, if you asked for one).

Stop the server with Ctrl-C (SIGINT), SIGTERM or SIGHUP. If a page is connected, the server first asks it to save its settings and waits at most 2 seconds, tells it that the server stopped, closes every device session, and exits with status 0. A second signal during the wait skips the wait. There is no confirmation question: unsaved editor text is not saved by the server and stays in the browser tab.

If the desktop app, or another web server, is using the same profile, the server prints a message naming it and exits; see [Data directory and the front-end lock](#data-directory-and-the-front-end-lock).

## Security model

Stated plainly:

- **Loopback only.** The server binds `127.0.0.1` and nothing else; there is no option to change that. It does not bind `::1` and does not answer to `localhost`.
- **The Host header must be exactly `127.0.0.1:PORT`.** Any other value, a missing one, or a repeated one is refused (421), and so is a request whose target is in absolute form. The port is written the way a browser writes it (omitted for port 80). A name that resolves to 127.0.0.1 (DNS rebinding) is therefore refused.
- **The token travels in the URL fragment, then lives in `sessionStorage`.** The browser never sends a fragment over HTTP. The page reads it, stores it in `sessionStorage` (per tab), and removes it from the address bar. The first WebSocket message carries the token; it is compared in constant time. A wrong token is answered after a delay that grows with repeated failures, within that connection only, and the socket is closed. Until the token is accepted a socket may exist for 5 seconds, and at most four sockets that are not the controlling page are open at once.
- **No cookies.** The server never sets one, and nothing the server sends depends on one. HTTP requests carry no credential; only the WebSocket does.
- **Origin checks.** The WebSocket upgrade needs exactly one `Origin` header equal to `http://127.0.0.1:PORT`; a missing Origin, `null`, another port or any other spelling is refused (403). The server sends no CORS headers.
- **Content-Security-Policy and related headers.** UI documents get `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-src 'self'; connect-src 'self' ws://127.0.0.1:PORT; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`, plus `X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store` and `Cross-Origin-Resource-Policy: same-origin`. An installed HTML app's document is served under its own policy (`default-src 'none'`, no network, `sandbox allow-scripts`) at an address that works once, within 60 seconds, and only for a request from the same origin.

**What the token is worth.** Anyone who holds the token and can reach the port is the controlling page: they can run commands on this PC (if local tools are enabled) and on every device you can connect to, read and write files, and use the saved connection profiles. Treat the printed address like a password to your shell. Do not paste it into chats, tickets or screenshots, and do not leave it in shared terminal logs.

**Installed apps are trusted code.** HTML apps installed through MCP and custom apps are executable content: they act on the devices they are bound to with the authority of the sessions on this front end, as on the desktop. Install and run only apps you trust. See [HTML apps](html-apps.md) and [custom apps](custom-apps.md).

**The token passes through the address bar once.** You open the printed address, so it is typed or pasted into the address bar and may enter browser history, session restore data, or a bookmark if you save the page while the fragment is still there. The page removes the fragment immediately after loading, but a copy may already exist. Opening the page by pasting the address from a password manager or a file you protect is better than from a chat window.

**Not covered:**

- Malware or another process running as the same user. It can read the terminal output, the `--url-file` file, the browser's storage, and can open the port itself.
- Browser extensions. An extension with access to the page or to `sessionStorage` has the token and the session.
- Encryption in transit. There is no TLS; the traffic stays on the loopback interface.
- Multiple users. There are no accounts or roles. One token gives full control, and the server runs as the user who started it. Do not run it on a machine shared with people you do not trust with that user's account.

A browser tab is the only intended client. Other local programs that present the token are accepted too.

## Remote access is not supported

The design assumes the server and the browser are on the same PC: the file chooser lists the server's disks, uploads read from the server's disks, and downloads write to them. Exposing the port to a network (a reverse proxy, a changed bind address) would also defeat the Host and Origin checks and is not supported.

If you insist on reaching a server on another machine, forward the port over SSH and use the same port number on both sides, because the Host and Origin checks need `127.0.0.1:PORT` as the browser sees it:

```sh
ssh -L 47321:127.0.0.1:47321 user@server
```

Then open the printed address in your local browser. Two things follow: the token now crosses the SSH connection, so the machine and account you log in to are inside your trust boundary, and everything labelled "this PC" in the UI (the path chooser, local files, local tools, the history store, the profile data) is the server machine, not the one in front of you. Using it this way is on your own responsibility; it is not tested.

## One controlling tab

Only one browser tab controls Shell Projection at a time.

- The first tab to connect becomes the controller. A second tab with the token connects, but is refused the control. After a short wait (about 2 seconds, which absorbs the old connection of a tab that is being reloaded) it shows a blocking dialog, "This desktop is open in another tab", with a Retry button. Close the other tab or reload this one, then press Retry. A tab opened without the token (not from the printed address) shows "This tab could not be authorized" instead.
- Requests from a tab that is not the controller are refused (`PAGE_INACTIVE`). Server events go to the controller only.
- **Reload.** Reloading the controlling tab keeps the device connections: they belong to the server. The new page re-reads the devices and settings. If the tab has unsaved editor text, or an operation is running, the browser asks before leaving the page.
- **Closing the last tab** changes nothing on the server. The server keeps running and the device connections stay open, background file jobs continue, and the printed address still works until the server stops. While no page is connected, a question that needs one (for example, trusting an unknown SSH host key) is answered "no". Events during that time are not queued; the page re-reads devices and jobs when it connects again.

## When the server stops or the connection drops

- **The server stops** (signal, or the process ends cleanly): the page shows a banner, "The server has stopped. Unsaved text is still in this tab; copy it before closing.", and does not try to reconnect. Further actions fail with "not sent". Unsaved editor text stays in the tab. After restarting the server, open the new printed address in a new tab: the token changed.
- **The connection drops** without the server saying it stopped (the process was killed, the machine slept, the network stack hiccuped): the page keeps every window and editor text visible, shows "Connection to the server lost. Reconnecting…", and retries with a delay that grows from 0.5 s to 5 s. When it reconnects and takes control again it re-sends which editors are unsaved, re-reads the devices and jobs, and shows "Reconnected to the server."
- **Operations in flight** when the socket closes fail with "The connection to the server was lost. The operation result is unknown; check the state before retrying." (or "The server stopped...", when the server said so). The server may have completed them. Nothing is replayed automatically, in line with the rest of Shell Projection. Operations requested while the page is not connected fail with "not sent".
- A token the server does not accept (the server was restarted, so the token changed) turns the banner into the "This tab could not be authorized" dialog. Open the address printed by the new server in this same tab (on the same port, only the `#token=…` part changes): the tab takes the new token and reconnects, and its unsaved text is kept. In a new tab the old tab stays behind this dialog with its unsaved text.

## Differences from the desktop app

| Area | Desktop app | Web front end |
| --- | --- | --- |
| Choosing the SSH private key, upload files, download folder, custom-app import and export | Native macOS dialogs | An in-page chooser that lists the folders of the server's PC (it starts in the home directory and can show hidden entries). Import reads the chosen file on the server (up to 256 KiB); export writes the chosen folder and name on the server. |
| Uploads and downloads | Native pickers, then transfer jobs | The chooser, then the same transfer jobs, with progress and cancellation in the file-jobs window. There is no browser upload or download: files move between the PC's disk and the device, never through the browser's download folder. **Only when the server runs on macOS:** the PC's side of a transfer is the local device, which exists only there. On a Linux server the upload buttons are disabled with a hint and the download entry is left out of the file context menu. |
| Web apps | A native WebView window per app, with Home and Close | Open as a new browser tab (`noopener`), so the window is not tracked by Shell Projection. They never show as running, and there is no Close window or Go to home page. |
| Menu | Native menu | No native menu; the in-page system menu is the only one. |
| Cmd/Ctrl+W, F11 | Close the active tool window, show the desktop | Not bound: the browser keeps them (close tab, full screen). Other shortcuts are unchanged. |
| Escape | Handled by the native dialogs | Dismisses the chooser and server prompts. It does not dismiss the blocking dialogs (another tab controls Shell Projection, tab not authorized, server version mismatch): they stay until the condition is resolved. |
| Question dialogs, SSH host-key confirmation | Native dialogs | In-page dialogs; unanswered after 5 minutes counts as "no". |
| Quitting | Confirmation, then settings are flushed | The server has no confirmation: signal, flush for at most 2 seconds, exit. Closing the tab does not quit. |
| External editor, reveal in Finder, local Mac tools | Available on macOS | Available when the server runs on macOS. On other platforms the server reports it, and the page hides Advanced settings (local tools), Open With external editor and reveal controls. |

The shared backend means these are the same: devices, profiles, trusted host keys, history, snapshots, custom apps, HTML apps, console logs and settings.

## Data directory and the front-end lock

The web server uses the desktop app's data directory, so profiles, trusted host keys, history, apps and settings carry over:

- macOS: `~/Library/Application Support/dev.shell-projection.desktop/`
- Other systems: `$XDG_DATA_HOME/dev.shell-projection.desktop/`, or `~/.local/share/dev.shell-projection.desktop/` when `XDG_DATA_HOME` is not an absolute path or is not set. `HOME` must itself be an absolute path (unset, empty or relative is an error): a relative one would give each launch directory its own data directory and lock file.

The desktop app, the web server and the MCP server resolve this directory the same way (the MCP server's history and HTML-app catalog live in it), so they agree on every platform.

`SHELL_PROJECTION_APP_DIR` overrides the location of the history and HTML-app store only (not profiles, preferences or the lock), for all three, as it does for the desktop. The files are listed in the [desktop guide](desktop.md#configuration-and-migration).

The desktop app and the web server each take an exclusive lock on `front-end.lock` in the data directory for as long as they run. They cannot run at the same time on one profile; the one that starts second prints (or shows) a message naming the other and its process ID, and exits without reading or writing the profile. Two web servers on the same profile are refused the same way, even on different ports. The lock is released when the process ends, including a crash. The MCP server does not take the lock: it can run next to either front end and shares only the history and the HTML-app catalog with it (each has its own cross-process lock: the catalog's `html-apps.lock`, and a per-device lock in the history). The lock does not look at `SHELL_PROJECTION_APP_DIR`.

## Limits and known limitations

- **Terminal output under backpressure is dropped.** If the browser cannot keep up (more than 4 MiB queued for the socket), terminal output frames are dropped and one `[output dropped]` marker is shown when the queue drains. The control connection is not closed for that. Other messages are not dropped: progress updates of a file job are replaced by the newer one for the same job (each update carries the whole status, so nothing is lost), and everything else is queued in order.
- **Connections are capped.** At most 128 HTTP connections are served at once; this is checked when a socket is accepted, before any request is read, and one more is closed at once. A connection that ends frees its slot, and the header timeout (5 s) ends one that never sends a request. A WebSocket leaves this budget when it is upgraded and is limited separately (the controller plus four waiting pages).
- **A tab that stops reading is disconnected.** If more than 64 MiB of messages other than terminal output are queued for one socket (a background tab that the browser froze during a long transfer, for example), the server ends that connection without a close frame and discards the queue instead of growing without bound. The server treats it as any lost connection: the controller's lease is freed, a question that was open is answered "no", and requests in flight end with the "result is unknown" error (the operation itself may have completed; file jobs keep running). When the tab runs again it reconnects, takes control again and re-reads devices and jobs, as described under "The connection drops".
- **Unsaved text and background tabs.** Browsers may discard or freeze background tabs. A discarded tab loses its unsaved editor text. Keep unsaved work in a visible tab, and save before leaving.
- **A server restart needs a new address**, as the token changes on each start.
- **Platform.** The local device and its external-editor and reveal features need macOS. Upload and download (files, folders) use the local device too, so they do not work on a Linux server: the page disables the upload buttons with a hint and leaves Download out of the context menu, as well as hiding the local tools, external editor and reveal controls. Transfers between two connected devices are not affected. The server builds and its tests run on Linux in CI, but the UI has not been driven on Linux, and serial and other drivers have not been exercised through the web front end on Linux.
- **Serial.** As everywhere in Shell Projection, serial is validated only against OpenWrt in QEMU, never on physical hardware, and the web front end has no serial test of its own.
- **Only the server's PC.** There is no remote access, no upload from a browser's own disk, and no download into the browser (see above).

### What was tested

- `npm test` includes `scripts/test-web-transport.cjs` (the browser transport under the real bridge, on a stub DOM with a fake socket) and the Rust tests of `crates/web` (its protocol tests and unit tests) and `crates/service`. `npm test` runs on macOS in CI and the Rust tests of the two crates on Linux in CI.
- `npm run test:web` runs the desktop's GUI scenarios against the debug web server in headless Google Chrome on macOS (see [testing](testing.md#web-front-end-in-headless-chrome)), then a web-only scenario: the capability flags, xterm under the CSP, the unload guard, browser-owned keys, the path chooser, upload and download through it, reload, socket loss and recovery, a second tab and the overlay, and a server stop with a flush. `npm run test:web:devices` and `npm run test:web:i18n` run the device and language scenarios the same way (the first needs Docker). The two Docker/i18n runs are local gates; `test:web` runs in CI on macOS.
- **Not tested:** Safari and Firefox; any browser other than headless Google Chrome on macOS; a headed browser; Linux or Windows desktops with a browser; the SSH port-forwarding setup; any remote use; physical serial hardware. Chrome's treatment of background tabs (above) is not tested.

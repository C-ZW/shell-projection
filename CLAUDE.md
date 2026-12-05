# Shell Projection: notes for agents

A PC supplies operations an embedded Linux device cannot do itself (file manager, editor, search, PC-side file history and snapshots, serial console log) over SSH, a local shell, or a bare serial console, through a desktop app, a loopback web server for a browser on the same PC, or an MCP server. Nothing is installed on the device. Feature work is finished (the last feature, the browser front end, was added on 2026-12-04; feature work is finished again); changes now are bug fixes and behaviour-preserving cleanup.

## Layout

- `crates/core`: operations, capability probing and substitution (`capability.rs`, `substitute.rs`), file operations (`file_ops.rs`, `target.rs`), history (`history/`), transports (`transport/`, serial protocol in `transport/serial/proto.rs`).
- `crates/mcp`: stdio MCP server over the same operations.
- `crates/service`: the front-end-neutral backend the desktop and the web server share (no Tauri): `Service` state and the shared command router (`lib.rs`), `connect` and `dispatch_session` (`session.rs`; `scripts/operation-names.cjs` parses its match arms), devices, file jobs, history, console log, preferences, custom/HTML/web-app stores, external editor, the front-end lock (`lock.rs`) and the smoke scenario builder (`smoke.rs`). It reaches its front end only through the `Host` trait (emit an event, ask a yes/no question).
- `crates/web`: the loopback web server `shell-projection-web` (`npm run web`): `rpc.rs` is its router, `auth.rs` the access-control primitives, `page.rs` the controller lease and prompts, `smoke.rs` the debug-only `/__smoke/*` test routes. It embeds `dist-web` at compile time (`build.rs`); without it the UI answers 503. User docs: `docs/web.md`.
- `src-tauri`: desktop app (Rust side): `TauriHost`, the router for native commands (pickers in `dialogs.rs`, menu in `menu.rs`, web-app windows in `webapp_windows.rs`, exit confirmation), the `htmlapp:` scheme and smoke hooks; every other command goes to `Service::dispatch`. `smoke_*.js` are GUI test scenarios injected into a debug build of either front end (`smoke_web.js` is web only).
- `src/renderer`: vanilla JS, shared by both front ends. `bridge.js` is the only place the renderer sends commands; it uses `window.projectionTransport` when `transport-web.js` defines it (loaded only by the web server's `index.html`, never in the desktop bundle) and Tauri IPC otherwise. Plain scripts in the order given in `index.html`. `DeviceApp` is defined in `device-apps.js` and extended through `DeviceApp.prototype.x = …` in `device-files.js` and `device-history.js`; a later assignment replaces an earlier one, so find every definition of a method before editing it.
- Core error messages are Traditional Chinese strings; `src/renderer/error-i18n.js` maps them to English by pattern. Changing a message means changing its pattern and `scripts/test-error-i18n.cjs`.

## Gates

Run what your change can affect; run all of them before merging to `main`.

| Command | Covers | Needs |
|---|---|---|
| `cargo clippy --locked --workspace --all-targets -- -D warnings` and `cargo fmt --check` | lint, format | an existing `dist-web` directory (run `npm run build:frontend`, or create it empty) |
| `cargo test --locked --workspace` | all Rust tests; `serial_link` takes about 2 minutes | macOS for `serial_link` |
| `npm test` | frontend build, i18n, terminal input, operation-name and front-end-command guards, editor race checks, web transport, Rust tests | `npm ci` |
| `node scripts/test-mcp.cjs` | MCP server | |
| `npm run test:ui`, `npm run test:i18n:ui`, `npm run test:devices` | desktop GUI in the real WebView; `test:devices` also runs Docker SSH | macOS, Docker; one GUI run at a time |
| `npm run test:web`, `npm run test:web:i18n`, `npm run test:web:devices` | the same GUI scenarios through the web server in headless Chrome; `test:web:devices` also runs Docker SSH. Headless: they may run in parallel with each other and with the WebView suites | macOS, Google Chrome or `SP_CHROME`, a debug build; Docker for `test:web:devices` |
| `npm run test:serial-qemu` | 29-case scorecard on OpenWrt in QEMU over the serial console | QEMU, python3; image via `SP_OPENWRT_IMAGE` or the cache |
| `npm run test:serial-desktop` | desktop app over the QEMU serial console, end to end | same |

CI (`.github/workflows/ci.yml`) runs `npm run check`, `npm test`, `npm run test:ui`, `npm run test:web` and `npm run test:mcp` on macOS, and lints and tests the core, mcp, service and web crates (with `dist-web` built first), `npm run test:ssh` and `npm run test:mcp:ssh` on Linux. `test:i18n:ui`, `test:devices`, `test:web:i18n`, `test:web:devices` and the two QEMU rows are local gates. Check exit codes; do not pipe a test through `tail` and read only the last line.

## Rules that were learned the hard way

- Reproduce first. A reported defect gets a test that fails on current code before any fix. If it does not reproduce, do not change the code.
- Test on the weak device, not on macOS tools. The reference device is BusyBox without `stat`, `base64`, `od`, `cksum`, `stty`. Tests in `crates/core/tests/history.rs` and `substitution.rs` run on PATH-restricted tool profiles; a new test for file operations, signatures or restore must run on the OpenWrt-like and the hashless profiles as well as natively. A round of fixes that was tested only natively broke restore on the reference device.
- Never weaken an assertion, lower a fault-injection rate, or add a retry around a product call to make a test pass. A flaky test has a cause; find it (a failing serial test prints and keeps its raw byte log; `SP_FAULT_SEED` reruns a fault run with the same fault plan, exact until a timing-dependent event listed in `docs/testing.md`).
- Signatures have a different text format per stat strategy (native `stat`, `ls -lnid` fallback, with or without a digest). Code that parses or compares one must be tested against all of them.
- Modes are octal text with at least three digits, four when special bits are set, on every strategy.
- Backend code that does not depend on a front end goes in `crates/service`, not in `src-tauri` or `crates/web`. A new command the renderer can send must be routed by both front ends: handled by `Service::dispatch`, or present in `src-tauri/src/main.rs` and in `crates/web/src/rpc.rs` (implemented or explicitly refused), and listed in `bridge.js`. `scripts/check-frontend-commands.cjs` (in `npm test`) fails otherwise. Event topics are `Event::topic` and the allow-list in `bridge.js`.

## Invariants

- A restore never writes unless the undo copy of the current content has been stored on the PC first.
- Preconditions are re-tested in the same device command as the mutation (`mv`, `rm`); they are not atomic, and the docs say so.
- A snapshot restore never writes through a parent directory that is no longer a directory.
- Serial staging cleanup removes only directories this tool provably created (exact generated name, owner marker, only staging files, dead owner). Never delete by prefix or age.
- A serial command runs at most once (run id recorded and read back before it starts); its output is never returned truncated.
- Nothing is typed into a serial console while the device is booting, and the port is held exclusively.
- The web server listens on `127.0.0.1` only and accepts only `Host: 127.0.0.1:PORT` (never `localhost` or another name), sets no cookie and no CORS header, prints the token once and never logs it or any request payload. A prompt belongs to the socket it was sent on; only the controlling tab may send requests.
- Only one front end uses a data directory at a time: the desktop app and the web server take `front-end.lock` there. The MCP server does not take it; it shares only the history and the HTML-app catalog (which have their own cross-process locks) and resolves the same data directory (`core::html_apps::data_directory`), so a change to how it is resolved is made there, once.
- The renderer never replaces unsaved editor text without asking, and a re-read lands only in the tab of its own path.

## Working here

- The work branch is `serial-v2` (kept equal to `main`); a fresh clone has no local `serial-v2`, and an agent worktree cut from an older `main` should fast-forward to `origin/main` first.
- One writer per file at a time. Do not reformat files you are not changing.
- Docs must stay true: serial is validated on OpenWrt in QEMU only, never on physical hardware. Known limitations are listed in `README.md`, `docs/drivers.md` and `docs/history.md`; update them when behaviour changes.

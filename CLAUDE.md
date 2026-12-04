# Shell Projection: notes for agents

A PC supplies operations an embedded Linux device cannot do itself (file manager, editor, search, PC-side file history and snapshots, serial console log) over SSH, a local shell, or a bare serial console. Nothing is installed on the device. Feature work is finished; changes now are bug fixes and behaviour-preserving cleanup.

## Layout

- `crates/core`: operations, capability probing and substitution (`capability.rs`, `substitute.rs`), file operations (`file_ops.rs`, `target.rs`), history (`history/`), transports (`transport/`, serial protocol in `transport/serial/proto.rs`).
- `crates/mcp`: stdio MCP server over the same operations.
- `crates/service`: the front-end-neutral desktop backend (no Tauri): `Service` state and the shared command router (`lib.rs`), `connect` and `dispatch_session` (`session.rs`; `scripts/operation-names.cjs` parses its match arms), devices, file jobs, history, console log, preferences, custom/HTML/web-app stores, external editor, the front-end lock (`lock.rs`) and the smoke scenario builder (`smoke.rs`). It reaches its front end only through the `Host` trait (emit an event, ask a yes/no question).
- `src-tauri`: desktop app (Rust side): `TauriHost`, the router for native commands (pickers in `dialogs.rs`, menu in `menu.rs`, web-app windows in `webapp_windows.rs`, exit confirmation), the `htmlapp:` scheme and smoke hooks; every other command goes to `Service::dispatch`. `smoke_*.js` are GUI test scenarios injected into a debug build.
- `src/renderer`: vanilla JS, loaded as plain scripts in the order given in `index.html`. `DeviceApp` is defined in `device-apps.js` and extended through `DeviceApp.prototype.x = …` in `device-files.js` and `device-history.js`; a later assignment replaces an earlier one, so find every definition of a method before editing it.
- Core error messages are Traditional Chinese strings; `src/renderer/error-i18n.js` maps them to English by pattern. Changing a message means changing its pattern and `scripts/test-error-i18n.cjs`.

## Gates

Run what your change can affect; run all of them before merging to `main`.

| Command | Covers | Needs |
|---|---|---|
| `cargo clippy --locked --workspace --all-targets -- -D warnings` and `cargo fmt --check` | lint, format | an existing `dist-web` directory (run `npm run build:frontend`, or create it empty) |
| `cargo test --locked --workspace` | all Rust tests; `serial_link` takes about 2 minutes | macOS for `serial_link` |
| `npm test` | frontend build, i18n, terminal input, editor race checks, Rust tests | `npm ci` |
| `node scripts/test-mcp.cjs` | MCP server | |
| `npm run test:ui`, `npm run test:i18n:ui`, `npm run test:devices` | desktop GUI in the real WebView; `test:devices` also runs Docker SSH | macOS, Docker; one GUI run at a time |
| `npm run test:serial-qemu` | 29-case scorecard on OpenWrt in QEMU over the serial console | QEMU, python3; image via `SP_OPENWRT_IMAGE` or the cache |
| `npm run test:serial-desktop` | desktop app over the QEMU serial console, end to end | same |

CI (`.github/workflows/ci.yml`) runs `npm run check`, `npm test`, `npm run test:ui` and `npm run test:mcp` on macOS, and `npm run test:ssh` and `npm run test:mcp:ssh` on Linux. `test:i18n:ui`, `test:devices` and the two QEMU rows are local gates. Check exit codes; do not pipe a test through `tail` and read only the last line.

## Rules that were learned the hard way

- Reproduce first. A reported defect gets a test that fails on current code before any fix. If it does not reproduce, do not change the code.
- Test on the weak device, not on macOS tools. The reference device is BusyBox without `stat`, `base64`, `od`, `cksum`, `stty`. Tests in `crates/core/tests/history.rs` and `substitution.rs` run on PATH-restricted tool profiles; a new test for file operations, signatures or restore must run on the OpenWrt-like and the hashless profiles as well as natively. A round of fixes that was tested only natively broke restore on the reference device.
- Never weaken an assertion, lower a fault-injection rate, or add a retry around a product call to make a test pass. A flaky test has a cause; find it (a failing serial test prints and keeps its raw byte log; `SP_FAULT_SEED` reruns a fault run with the same fault plan, exact until a timing-dependent event listed in `docs/testing.md`).
- Signatures have a different text format per stat strategy (native `stat`, `ls -lnid` fallback, with or without a digest). Code that parses or compares one must be tested against all of them.
- Modes are octal text with at least three digits, four when special bits are set, on every strategy.

## Invariants

- A restore never writes unless the undo copy of the current content has been stored on the PC first.
- Preconditions are re-tested in the same device command as the mutation (`mv`, `rm`); they are not atomic, and the docs say so.
- A snapshot restore never writes through a parent directory that is no longer a directory.
- Serial staging cleanup removes only directories this tool provably created (exact generated name, owner marker, only staging files, dead owner). Never delete by prefix or age.
- A serial command runs at most once (run id recorded and read back before it starts); its output is never returned truncated.
- Nothing is typed into a serial console while the device is booting, and the port is held exclusively.
- The renderer never replaces unsaved editor text without asking, and a re-read lands only in the tab of its own path.

## Working here

- The work branch is `serial-v2`; agent worktrees may be cut from `main`, so run `git merge --ff-only serial-v2` first.
- One writer per file at a time. Do not reformat files you are not changing.
- Docs must stay true: serial is validated on OpenWrt in QEMU only, never on physical hardware. Known limitations are listed in `README.md`, `docs/drivers.md` and `docs/history.md`; update them when behaviour changes.

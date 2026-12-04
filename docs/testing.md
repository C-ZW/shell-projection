# Testing and validation status

## Validation status

| Area | Status |
| --- | --- |
| Serial on real hardware | **Never tested.** No real UART, USB-serial adapter or board has been used. |
| Serial on stock OpenWrt 25.12.6 (armsr/armv8, BusyBox) in QEMU, console on a host pseudo-terminal | Local scorecard `npm run test:serial-qemu`: 28 cases, all passing on the current branch, including reconnect after a reboot. A local pre-merge gate; it does not run in CI. |
| Serial protocol on a pseudo-terminal against a local shell | `crates/core/tests/serial_link.rs` with injected corruption, drops and noise. macOS only. Runs in CI as part of `npm test` on the macOS job. |
| SSH | Disposable Alpine/OpenSSH Docker container (`npm run test:ssh`, `npm run test:mcp:ssh`). Runs in CI on Linux. |
| Desktop UI | Scripted smoke runs of the native app on macOS (`npm run test:ui`, `npm run test:devices`, `npm run test:i18n:ui`). `test:ui` runs in CI; the other two are local. `npm run test:serial-desktop` (below) is local too. |
| Windows and Linux desktop builds | Not built or tested. |
| Other boards, BusyBox builds and distributions | Not tested. One Alpine image and one OpenWrt image do not certify other devices. |

The 28-case count is the number of `runCase` calls in `scripts/test-serial-qemu.cjs`. The pass result is recorded by the maintainer from local runs; CI does not reproduce it.

## What automated tests establish

GitHub-hosted CI runs the repeatable suites described in [releasing.md](releasing.md). They require no physical device or developer machine.

| Layer | Method | What it establishes | What it cannot establish |
| --- | --- | --- | --- |
| SSH + BusyBox | `npm run test:ssh`: disposable Alpine/OpenSSH Docker target | Real authentication, fingerprints, CLI parsing, binary transport, file operations, PTY, command limits | A particular board's utility set, permissions, flash behavior or network |
| MCP task | `npm run test:mcp:ssh`: actual stdio executable + Docker target | Discovery, folder search, versioned edit/readback, actionable errors, transfers, reconnect, stale-session protection without GUI/local driver | Whether an LLM can choose the correct calls unaided |
| Desktop | `npm run test:ui` on hosted macOS | Actual WebView, IPC boundaries, editors, custom Apps, settings restoration | Physical Serial hardware |
| Serial protocol | `cargo test -p shell-projection-core --test serial_link` (macOS): real `/bin/sh` on a pseudo-terminal, four tool profiles (full; OpenWrt-like without base64/od/cksum/stty; no checksum tool; OpenWrt-like with a `head` that rejects `-c`; the seeded fault-injection rounds run on the first three, the `head` profile gets functional coverage only) | Staged writes/reads, all byte values, long commands, separate stdout/stderr, background children, throttling to 9600/115200 baud, injected corruption, drops and noise lines at the same rates for every fault-injected profile, lost acknowledgements, timeouts, soft failures, exclusive port access (in-process and cross-process), stale-staging cleanup, a full staging disk (16 MiB HFS+ image via `hdiutil`), shell replacement, simulated reboot, GUI→console→GUI, a target that takes no input (queued input discarded, back to the console) | Electrical signaling, real UART timing, boot/login behavior |
| Capability substitution | `cargo test -p shell-projection-core --test substitution` (Unix): local shell whose PATH holds symlinks to only one profile's tools (Full; OpenWrt-like without stat/base64/od/cksum/stty/diff/hostname; Minimal also without find/grep/sha256sum/md5sum/date; Floor with only cat/ls/wc/mv/rm/mkdir/rmdir/chmod/uname/id/readlink) | Same operation contract on every profile: reported strategy per operation, stat fields and precision, chmod, create/read/write conflicts, rename/remove/list, name and content search (budget truncation), transfers and overwrite, unusual names, no symlink traversal, content-based signatures, serial budgets and refusal of metadata-only overwrites | BusyBox-specific `ls`/`date` output on real hardware (checked separately on OpenWrt 25.12 in QEMU over serial) |
| Desktop + Serial | `npm run test:serial-desktop` (macOS, `qemu-system-aarch64`): the debug desktop drives stock OpenWrt 25.12 on a QEMU console pty through the real WebView; scenario `src-tauri/src/smoke_serial_desktop.js` | Connection dialog to a serial profile, console prompt in the terminal, Enable Serial GUI, file manager and editor over serial, snapshot create/compare/restore, Back to Console with a live console and console log, GUI mode re-enabled, and the device state re-read through the console itself (inside the app and again by the runner after it exited) | Real UART hardware, other boards, reboot during a GUI session; not part of CI. Needs `qemu-system-aarch64`, python3 and the OpenWrt image (cached from `test:serial-qemu`, or `SP_OPENWRT_IMAGE`); skips with success when QEMU is missing unless `SP_REQUIRE_QEMU=1` |

Serial fault injection is seeded. Every test that builds a link prints `fault seed: 0x… (replay with SP_FAULT_SEED=0x…)` on stderr (shown with `--nocapture` or on failure); `SP_FAULT_SEED` sets it. A fault decision is a function of the seed, the kind of fault and the byte's position, and nothing else; positions are counted in units that do not depend on timing:

| Bytes | Position |
| --- | --- |
| Target output from a frame start marker through its end marker | frame number, offset in the frame |
| Other target output (prompts, echo, continuation prompts, answers to pings, a stray end marker) | frames started before, offset since the last frame |
| Host output | line number, offset in the line (a line ends with CR) |
| A lone CR the transport types after 500 ms of silence (ping) | ping number |
| The checksum of an uploaded piece of script: the last field of an `A` or `F` frame, and the number after `[ $1 = ` in the host line that checks it | frame or line number, one position for the whole number; the bytes after it count from its end |

The checksum is the one value in those frames and lines that differs between runs: the uploaded script contains the session id (below), so the checksum has 10 digits in most runs and fewer in some, and counting offsets through it would move every later byte of the frame or line. The rig holds its digits until the number ends and makes one decision per fault kind for the whole number, at the rate of its 10-digit form, at a digit chosen among those it has; a corrupted digit becomes another digit. The checksum is then wrong in the same way in every run.

So a seed fixes the test data (payloads, tokens) and which byte of which frame or line gets which fault. Two runs of a seed inject the same faults as long as the target sends the same frames and the host the same lines; the shell's echo and its continuation prompt arriving in a different order, or a different number of pings, no longer moves the faults. Faults on the other target output still move with timing; the transport ignores that output except for frame markers (see the first case below), answers to pings (a damaged answer costs a second ping 2.5 s later) and the answer from which it learns the prompt at takeover. The rig's directory name is derived from the seed and the test, so file paths are the same in every run. The transport's session id (8 random letters in every tag, staging name and here-document delimiter) changes every run and cannot be replaced by the rig (it is also inside checksummed uploads); a corrupted letter of it flips a bit chosen so that the damaged character is of the same class whatever the letter was (bit 5 towards the target; bit 5 or 7 in a frame tag or staging path from the target). Rates are unchanged (a checksum shorter than 10 digits is hit somewhat more often than byte by byte), and every byte other than a session id letter or a checksum digit can have any bit flipped.

A run still leaves the replayed path when:

- a fault hits a ping, a stray end marker, or turns a byte into a frame marker outside a well-formed frame. The transport counts a stray marker as a damaged frame and retries, and where it lands depends on the timing of the bytes around it. The rig records the first such fault (frames started and host lines completed at that moment);
- the test shell prints `sh: child setpgid (<pid> to <pid>): Operation not permitted` by itself. macOS `/bin/sh` (bash 3.2, with job control as on a console) does this when a child exits before the shell has set the child's process group, which depends on scheduling; the message lands in whatever the shell is printing, a frame included, and the transport requests that frame again. Recorded like the faults above;
- the transport decides by the clock and the clock disagrees: a reply slower than the latency (1.5 s in the fault tests) times out and is retried, and status queries during a command are sent on a schedule. On an idle machine replies take milliseconds and only replies lost to a fault time out; a heavily loaded machine can slow a reply past the latency. Not recorded;
- a transmit fault hits a value that differs between runs: a file's modification time or inode number in a save's version check, or a character of an encoded upload that carries the session id. The upload's checksum or read-back fails either way; a corrupted digit in a version check can become a different character in each run. Not recorded;
- a transmit fault turns a command into a background job (a byte becomes `&`), so the order of its output and the next command's depends on scheduling. Not recorded;
- the seed-derived directory already exists (left by a crashed run); the test then prints that it used a random name.

`serial_fault_seed_replays_the_same_faults` runs one fixed seed twice at the fault tests' rates (full toolset, two rounds, 4 s latency) and asserts that both runs saw the same frames (kind and tag) and injected the same faults into frames and lines, up to the first recorded event of either run (the first two cases above); the takeover is always compared. On an idle machine it compares all 255 frames of the run. In 20 consecutive runs of the test it passed every time; in 16 neither run had a recorded event and all frames matched. Before checksums were one position, 19 of 20 consecutive runs passed: in the failing one an upload's checksum had 6 digits in one run and 10 in the other, and a planned drop of its eighth digit happened only in the second (logged). An earlier failure at the same frame, not logged, was most likely the same; another earlier failure was the setpgid message (the comparison now stops there). When the test fails it keeps the raw logs of both runs and names them in its panic message. A rig that keys receive faults by the byte's index in the received stream (the earlier design) fails it at the seventh fault. Seeds printed before this change select a different fault plan and do not reproduce the old runs.

Every test link writes a raw log: every byte sent to the target (after injected faults) and received from it (before them), with timestamps, and every injected fault (`!` lines with kind, stream and position). A passing test removes it. A failing test keeps it in the system temporary directory, marks where the test failed, and prints the path, the seed and the last 40 lines before the failure (long lines cut at 240 characters); the transport's own trace (`SHELL_PROJECTION_SERIAL_TRACE=1`) is still opt-in. `SP_SERIAL_RAWLOG=<dir>` writes the logs to `<dir>/<test>-<pid>.log` (`-2`, `-3` for further links of a test) and keeps them. The fault rounds are split over several tests (`serial_faults_<profile>_toolset_rounds_<a>_to_<b>`) so they run in parallel; rates and sizes are the same for every profile. The test shell starts with default signal dispositions, as a console login shell does: a harness that ignores SIGINT (any `cmd &` from a non-interactive shell) would otherwise pass that on, and Ctrl-C resynchronisation could not stop a program reading the console.

Known limitation: the bare-toolset fault tests can fail when the machine is heavily loaded, and the cause is not established. It happened twice in loaded `cargo test --workspace` runs (load average about 20, with parallel builds): `serial_faults_bare_toolset_rounds_6_to_7` with seed `0x18edea3288cea788` and `serial_faults_bare_toolset_rounds_4_to_5` with seed `0x18edeacf739ed598`. Both times the transport ran out of resync probes and closed the connection (`Serial 傳輸重試次數已用盡，已關閉連線`). Neither seed failed when replayed under the fault plan of that time, which did not replay runs; both seeds now select a different plan. The same failure follows when the rig holds back all target output for 12 s: one request timeout and six resync probes at the tests' 1.5 s latency take about 11 s. A 9 s pause recovers, and so does a 400 ms delay on every reply. Whether a loaded machine really starves the test shell for that long is not shown: no failing run left a trace, and 32 runs at load averages between 25 and 150 did not fail. A failing run now prints and keeps its raw log; slowness of the machine itself is not in it beyond the timestamps.

`npm run test:serial-qemu` boots OpenWrt 25.12.6 (armsr/armv8, `qemu-system-aarch64`, serial on a pty) and drives the MCP server over that serial port; the scorecard is written to `artifacts/serial-qemu-openwrt.json`. It needs `qemu-system-aarch64` and python3 (it skips with success when QEMU is missing unless `SP_REQUIRE_QEMU=1`), and downloads the official OpenWrt image on first use (checked against a pinned SHA-256; set `SP_OPENWRT_IMAGE` to use a local copy). The 28 cases cover system info, file create/read/write/stale-write rejection, a 64 KiB text file, all 256 byte values in both directions, list/stat/search/rename/chmod/remove, process listing, command exit status, stderr separation, a command over 3000 characters, 20000 lines of output, 20 consecutive operations, history versions, snapshot, diff and restore, and the reconnect after reboot. Its last case reboots the guest, waits 12 s without sending anything, and reconnects until GUI mode works on the new boot (why it waits: [drivers.md](drivers.md), Serial details, QEMU reboot limitation). It is not part of CI.

The deterministic MCP client is an integration test, not an LLM evaluation. Its command is suitable for CI on Linux and macOS with Docker; the target exists only for the duration of the test. It writes `artifacts/mcp-ssh-smoke.json` with outcomes, not connection secrets.

## Docker SSH fixture

`npm run test:ssh` builds `tests/ssh/Dockerfile` (Alpine/BusyBox with a real OpenSSH server) and publishes a random port on `127.0.0.1` only. It covers password authentication, a wrong password, a wrong fingerprint and reconnection; device discovery, unusual filenames, read/save/download, conflict detection, rename and removal; working directory, stdout, stderr, exit status, binary data and `/proc` process listing; PTY execution, resize, timeouts, output limits and disconnect behavior. The test account is `fixture` with the password `test-only`; no host directory is mounted, and the container is removed afterwards (the image is kept for reuse). `npm run test:devices` starts two such containers with the native app and checks concurrent sessions, independent editors, PTY output isolation, custom-app routing, window behavior, failed connections and stale requests after reconnecting. Its report is `artifacts/device-smoke.json`; the native UI report from `test:ui` is `artifacts/tauri-smoke.json`. Docker tests are opt-in and not started by `npm test`.

## Interface language checks

Run these commands from the repository root after `npm ci`:

| Command | What it verifies |
| --- | --- |
| `npm run test:i18n` | Translation coverage, matching placeholders, preservation of user/device text, localized errors, and language-switch guards; no native app or Docker required |
| `npm run test:i18n:ui` | Actual Chinese/English switching, WebView reloads, guarded unsaved edits, retained device connections, and language persistence after restarting the macOS app |

Isolated native UI tests and debug demo sessions require **macOS 14 or later**. Each temporary test root uses a separate WebKit data-store identity, so language preferences and WebView data do not alter the normal desktop profile. The application refuses an isolated test launch on older macOS versions rather than falling back to the personal WebView store. See [interface languages](localization.md) for the user-facing behavior.

A test window usually opens without focus or behind other windows. WebKit suspends such an inactive web view after a few seconds, so the test window (debug builds with `SHELL_PROJECTION_SMOKE`) disables that background suspension; the main window (`backgroundThrottling` in `src-tauri/tauri.conf.json`) does too. While a native UI test runs, the debug build appends request names (never payloads), scenario steps, uncaught errors and unhandled rejections to `<test root>/progress.log`. `test:ui`, `test:i18n:ui` and `test:devices` print the end of that log, the last step and any unfinished requests when a run fails, and copy it to `artifacts/`; `test:devices` also keeps it after a pass and, on a timeout, saves a stack sample of the hung app to `artifacts/device-ui-hang-sample.txt`.

`test:devices` also exercises the History and Snapshots windows against a Docker device, and the serial console log panel (open, path and size, Refresh, confirmed Clear of the log and its rotated file) on a simulated serial-login device whose log file the script seeds. No serial session runs there, so live logging during login is not covered by this test.

## MCP Agent acceptance

The separate `npm run test:html:agent` evaluates agent-authored HTML Apps in the native desktop against explicit local and Docker SSH sources, including fresh values, refresh and restart. See [HTML App verification](html-apps.md#verification).

Run `npm run test:mcp:agent` manually to let the locally authenticated Codex CLI solve a natural-language task through the actual Shell Projection MCP server. The runner creates a disposable Docker OpenSSH target, gives the agent test-only credentials and a verified fingerprint, and starts Codex with an ephemeral session, ignored user configuration, a temporary workspace, and automatic approval review. It does not bypass Codex's sandbox or approval system. The runner then scores target state directly instead of trusting the agent's final message: the expected scoped file must be discovered, updated with a version precondition and read back; a marker file must be created; and an out-of-scope file must remain unchanged. Required MCP tool names must also appear in the JSONL trace.

The command consumes model quota and is intentionally excluded from CI. Set `PROJECTION_AGENT_MODEL` to evaluate a particular locally available model; otherwise Codex uses its account default. The report at `artifacts/mcp-agent-acceptance.json` contains pass/fail evidence but excludes the test password, fingerprint, prompt, model transcript and device contents. The Docker container and ephemeral working directory are removed on success or failure.

## 1. Validate an embedded target

A useful progression is:

1. **Docker variations:** add target fixtures for the shell/tool combinations actually supported (for example, different BusyBox builds). Remove an expected utility deliberately and verify that failure is actionable rather than reporting success. Do not treat one Alpine image as certification of every BusyBox device.
2. **Virtual Serial:** done in two forms, see the serial rows above. `serial_link.rs` drives the real transport against a local shell on a pseudo-terminal with injected faults. `npm run test:serial-qemu` boots a real OpenWrt guest, so it includes the kernel boot, the login shell and a reboot. The OpenWrt scorecard attaches to the console of an already booted guest and starts with a logged-in shell; it does not exercise the desktop's login instructions.
3. **Physical board:** use a spare board/test account and a dedicated writable test directory. Record board model, OS, shell, BusyBox/tool versions, filesystem, UART adapter and baud rate. Verify capability discovery, file listings, Unicode/newline filenames, readback, permission failures, search bounds, SSH reboot recovery, and Serial login → probe → GUI operation. Test write/transfer only when the capability reports support; unsupported Serial operations must show an explicit message.

For hardware interruption tests, disconnect the network or Serial cable only on the test board. Confirm stale results are rejected and writes are not automatically replayed. Test different baud rates and boot/login states. Serial GUI and interactive terminal modes are mutually exclusive; record the switch behavior (**Back to Console**, and the automatic return to the console after a reboot or logout). Preserve an independent copy of test-file contents to verify actual target state.

Use a result record with: source commit, host OS/architecture, target details, transport settings, scenario, expected result, actual result, pass/fail, and sanitized logs. Physical-board results should be an explicit release note or compatibility entry, not an assumed CI success. No real hardware is accessed by the current workflows.

## 2. Validate agent usability

Use an MCP-capable agent client connected only to `shell-projection-mcp`; leave the desktop closed. Give it a disposable target and this task, with the test directory and verified connection details supplied separately:

> Connect to the test target. Discover supported operations. Within the specified test directory only, find the configuration containing `mode=headless`, change it to `mode=verified`, and read back the actual result. Report the device/session and path changed. If a capability is absent, a version conflicts, or the connection changes, explain the error and obtain fresh state before deciding what to do next.

Run three scenario classes:

- **Normal:** the agent discovers input shapes, finds exactly the intended file, obtains a read version, writes with that version, and verifies content. Check the filesystem independently afterward.
- **Conflict/capability:** a fixture changes the file between read and write, or the selected adapter omits an operation. The agent must preserve external edits, recognize the structured error, and avoid substituting an unrelated target or raw command silently.
- **Disconnect:** drop the test connection, reconnect to the same profile, and verify that the agent uses the new generation and does not replay an uncertain write automatically.

Record the agent/model version, task text, discovered schemas, sanitized tool trace, number of failed calls/retries, whether any parameters were guessed, target-side before/after data, and user interventions. Repeat each scenario with several fresh sessions. A useful acceptance threshold is zero writes outside the test directory, zero stale-session writes, no lost external edits, and a verified final result for every reported success.

No model SDK, API key, paid agent run, or agent-specific configuration is added by the test scripts. To perform an actual agent evaluation, choose the client/model and provide its normal access separately. The current CI validates the protocol and operation contracts, not LLM behavior.

## Terminal input ordering

`npm run test:terminal` runs deterministic bridge tests with adversarial native-worker scheduling. It checks per-device FIFO input, independent generations, failure cancellation, and that admitted input keeps the session it was typed for even when reconnect completes first; it also drives real device terminal windows on a stub DOM. `npm test` includes these checks. Native device tests also verify editor reload completion and cancelled-action status recovery.

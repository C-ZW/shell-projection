# Serial console log

Boot messages and kernel errors printed on the serial console are lost when the device resets. The attached PC keeps what the app saw while it was capturing the console. Capture is off while Serial GUI mode is active (see [Known limitation](#known-limitation)), so the log is not a complete record of the console.

- Every serial session appends its console output to `<app data>/serial-logs/<profile-id>.log` (macOS: `~/Library/Application Support/<app identifier>/serial-logs/`). One file per device; the directory is mode `0700`, files `0600`.
- Each connection starts with a header line (`===== session start <UTC ISO-8601> | <label> | <port> | <baud> baud =====`), so separate boots are distinguishable.
- Each output line starts with a `[UTC timestamp]` prefix. Prefixes are inserted only at a line boundary, never inside a line, so partial lines and escape sequences split across reads are not corrupted. ANSI escape sequences and carriage returns are kept as received, but bytes that are not valid UTF-8 are replaced with U+FFFD before logging.
- Size cap 5 MiB per file; when exceeded the file is renamed to `<profile-id>.log.1` (one rotated file kept, replacing any older one). A chunk larger than the remaining space is split across rotations, so no log file exceeds the cap.
- Writes happen on a dedicated thread behind a bounded queue (1024 chunks). Terminal delivery never waits on disk. Under overload chunks are dropped and a `[console log: N chunk(s) dropped under load]` line is written; a write error produces one notice and is then ignored.
- In the serial terminal window, **Console log** opens a read-only view of the last 256 KiB with **Refresh**, **Clear** (asks for confirmation; deletes the log and rotated file), **Reveal in Finder**, and a **Keep console log** switch (default on; stored as `serialConsoleLog` in `desktop-settings.json`).
- Only serial sessions are logged. SSH and local terminals are not.

## Known limitation

The stream stops while Serial GUI mode owns the port, so the log covers console phases only; it resumes after **Back to Console** or an automatic return to the console (device reboot or logout). Output sent before the connection is registered in the app (the first moments after opening the port) may be missed.

## Privacy

The log can contain anything the device prints, including secrets echoed during login or in kernel messages. It is stored only on this PC, with owner-only permissions, and is never sent anywhere. Use **Clear** or turn off **Keep console log** if that is unsuitable.

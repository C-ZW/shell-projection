# Device API v1

The desktop and stdio MCP adapters share the Rust contracts in `crates/core/src/api.rs` and the typed sources in `operations.rs`. Implementations map each operation independently to a named target and handler. A transport does not select the target.

## Language of messages

Structure, field names and error codes are English and stable. Human-readable text produced by the core is Traditional Chinese: capability `reason` strings and error `message` strings. The `recovery` text is English. The JSON examples below show a placeholder in angle brackets where the core would emit Chinese text.

The desktop maps common core error messages to English at the UI boundary (`src/renderer/error-i18n.js`), by exact match or anchored patterns. A message without a mapping is shown in its original Chinese. MCP clients receive the original text. Branch on `code`, not on message text.

## Request envelope

```json
{
  "apiVersion": 1,
  "session": { "id": "profile-<stable endpoint hash>", "generation": 12 },
  "operation": "files.list",
  "input": "/home/device/project"
}
```

Unknown envelope fields and API versions are rejected. `session.id` identifies the endpoint; `generation` identifies one live connection, and on a serial connection one shell of it: taking a shell over (`serial.probe`), losing it (reboot, logout) and returning to the console (`serial.probe` with `false`) each issue a new generation, so a reference issued under one login never acts under another (`STALE_SESSION`). Each window, clipboard entry, search, and transfer retains both. Reconnecting never retargets an old request. Generations are positive integers that start from the process start time in milliseconds since the Unix epoch and only grow within a process (below 2^53, so JavaScript holds them exactly), which keeps a reference kept from before a restart of the desktop, the web server or the MCP server from being accepted again. `device-terminal` events carry the generation whose shell or console printed them; output printed while a connection is being set up is delivered once it is registered, and output of a new generation can arrive before the `devices-changed` that announces it, so the desktop keeps it until it adopts that generation. A request without `apiVersion` is rejected; there is no unversioned shape.

A session descriptor includes `profile`, `info`, `generation`, and `capabilities`. Capability discovery is based on the implementation's bindings, the strategy resolved for each operation when the target was probed, and connection restrictions. Before the probe (`info` is `null`, as on a serial session waiting for login) only `terminal.*` and `serial.probe` are supported; every other operation is reported unsupported and refused with `UNSUPPORTED_OPERATION`:

```json
{
  "apiVersion": 1,
  "operations": {
    "files.list": { "supported": true, "reason": null, "strategy": "native" },
    "files.stat": {
      "supported": true, "reason": null, "strategy": "shellFallback",
      "via": "ls -lnid + date -r + readlink + sha256sum",
      "precision": ["mtime-seconds", "signature-content", "device-size-unknown"]
    },
    "files.search": {
      "supported": true, "reason": null, "strategy": "native", "via": "find",
      "modes": {
        "name": { "supported": true, "reason": null, "strategy": "native", "via": "find" },
        "content": {
          "supported": true, "strategy": "hostEmulated", "via": "sh glob walk + cat → PC literal search",
          "precision": ["max-bytes:65536", "max-file-bytes:65536", "max-depth:32"],
          "reason": "<Traditional Chinese: the device has no grep, so content search runs on the PC; serial reads at most 64 KiB per search>"
        }
      }
    },
    "files.chunk": { "supported": false, "reason": "<Traditional Chinese: dd is missing, and so is tail or head>", "strategy": "unsupported" },
    "files.write": { "supported": false, "reason": "<Traditional Chinese text>", "strategy": "unsupported" }
  },
  "limits": {
    "textBytes": 1048576,
    "chunkBytes": 262144,
    "searchResults": 2000,
    "searchContent": true,
    "searchContentBytes": 65536,
    "searchScope": "session-folder",
    "followSymlinks": false
  },
  "strategies": { "files.stat": { "strategy": "shellFallback", "method": "ls", "via": "…", "precision": ["…"] } }
}
```

`strategy` is one of:

| Strategy | Meaning |
| --- | --- |
| `native` | The target's own tool does the work (or a non-shell implementation provides the binding). |
| `shellFallback` | A substitute built from primitive shell commands the target does have (for example `ls -lnid` instead of `stat`). |
| `hostEmulated` | The PC does the work from data pulled through primitives (for example hashing or literal search on the PC). Budgets are listed in `precision`. |
| `unsupported` | Not available; `reason` names what is missing. |

`via` lists the commands used; `precision` lists machine-readable markers such as `mtime-seconds`, `mtime-unknown`, `signature-native`, `signature-content`, `signature-content-up-to:<bytes>`, `link-target-unknown`, `device-size-unknown`, `no-inode`, `owner-not-preserved`, `max-bytes:<n>`, `max-depth:<n>`. A supported capability may still carry a `reason` explaining a reduced mode (for example the smaller serial budget). `strategies` is the full resolution (also returned in `system.info`), including the internal `content.hash` and `files.search.content` entries. The resolution is chosen once at probe time and is the same object the backend uses to execute; discovery and execution cannot disagree. The probe also tests the options used, not only that a tool exists: `head -c`, `tail -c`, `find -print0` and `find -exec … +`. A tool that rejects an option counts as missing for the strategies that need it, so a fallback is chosen, or `unsupported` with a `reason` (for example, no `dd` and a `tail` or `head` that rejects `-c`). `limits.searchContentBytes` is present only when content search is PC-side.

An absent operation is unsupported. Custom implementations should register only their implemented bindings; their capabilities report `strategy: "native"`. Missing read/write bindings return `UNSUPPORTED_OPERATION`; the desktop shows a feature-unavailable dialog. The backend checks capabilities as well, so hiding or disabling a control is not the enforcement mechanism. Substitution never switches to another target or session; it only changes how the same target is driven. See [drivers](drivers.md#能力替代capability-substitution) for the primitive floor and each substitution.

## Operation discovery

`device-operations` accepts `{session: {id, generation}, includeUnsupported?: boolean}`. It returns `{apiVersion, session, operations, limits}`. Each entry has a shared `descriptor` and a session/adapter-specific `capability`. The MCP equivalent is `operations_list`; its additional optional `operation` filter selects an exact operation ID. Default results contain supported operations only.

Descriptors include source kind, description, JSON input/output schemas, result kind, examples and retry guidance. The same descriptor type also describes custom App operations. See [the operation interface](operation-interface.md) for current execution boundaries and extension design.

## Public operations

| Source | Operation | Input | Result |
| --- | --- | --- | --- |
| Read | `files.list` | Absolute folder path | `{path, entries, fetchedAt}` |
| Read | `files.stat` | Absolute path, or `{path, strong}` | `{path, exists, type, size, modified, mode, uid, gid, signature, link, strategy, precision, sha256?}`; missing paths have `exists: false`; fields a fallback cannot determine are omitted and marked `unknown` in `precision`. A plain stat never reads content: on stat-less targets a regular file then has a metadata-only signature (`precision.signature: "metadata"`). `strong: true` adds a content digest to the signature and `sha256` when computable; `files.install` over an existing file needs a strong signature |
| Read | `files.read` | Absolute file path | `{path, content, version, bytes}` |
| Read | `files.search` | `{root, query, mode, recursive, budget?}` | Folder-shaped result with `entries`, `root`, `query`, `mode`, `search`, `truncated`, `warning`, `fetchedAt`, `strategy`; PC-side content search adds `budget` |
| Write | `files.create` | `{path, content}` | New text file (mode `600`); fails with `CONFLICT` if the path exists, whatever its type. The content is written to a private sibling first and published only when complete, so a failed write leaves nothing at the path; the path itself is never opened. Publishing claims the name with `ln`; where hard links are unavailable, the absence is re-tested in the same command as the `mv` |
| Write | `files.write` | `{path, content, version}` | Verified file with its new version; `CONFLICT` when the content no longer has `version`, re-tested by content in the same device command as the final move (with the device's `sha256sum`; else its `md5sum`; with neither, against a copy the device took before the content was read, with `cmp -s` or else size and text; never by metadata). That copy holds at most 1 MiB + 1 byte with `head -c`, 1 MiB + 1 KiB with `dd`, and at most 2 MiB + 1 KiB under `ulimit -f` without either; a larger file is refused. A read that fails is reported as such, not as `CONFLICT`. The new file gets the old file's mode after its content is written (a read-only file can be saved); setuid/setgid are kept only when the new file has the old one's owner/group |
| Write | `files.mkdir` | Absolute path | `null` |
| Write | `files.rename` | `{from, to}` | `null`; destination must not exist |
| Write | `files.remove` | `{path, directory, expected?}` | `null`; directories must be empty. `expected` (files only) is a `files.stat` signature the file must still have; the removing command re-tests it (`CONFLICT` otherwise) |
| Write | `files.chmod` | `{path, mode, signature}` | Updated file information; mode is three octal digits, or four with setuid/setgid/sticky |
| Read | `processes.list` | `null` | `{rows, fetchedAt, memory}` |
| Write | `processes.terminate` | `{pid, startTime}` | `null` after SIGTERM |
| Write | `programs.run` | `{cwd, command}` | `{stdout, stderr, code, finishedAt}` |
| Session | `terminal.open` | `null` | `true` |
| Session | `terminal.write` | Text | `null` |
| Session | `terminal.resize` | `{cols, rows}` | `null` |
| Session | `serial.probe` | `null`, or `false` to return to the console | `{session, state, info}`: the session reference the transition registered, its state (`connected`, or `serial-login` after `false`) and the device information (`null` after `false`). Taking a shell over or releasing one registers a new generation, also announced with `devices-changed`; a probe while GUI mode still holds the session's shell keeps the generation. Adopt the reference from this answer, not from a later device list, which may already show another client's next transition |

An object `input` may only use the fields of the operation's published input schema; any other field is refused with `INVALID_REQUEST` before the device is touched. Some device writes also take inputs that only PC-side history restores give (`parents`, the ancestors a snapshot restore re-tests in the writing command, and `expectedSha256` on `files.install`, which lets a restore overwrite through a metadata-only signature after comparing the content on the PC); restores call the driver directly, so these inputs cannot be sent through `device-request` or MCP `device_read`/`device_write`.

PC-side file history and snapshots use a separate envelope addressed by device id (`history.devices`, `history.files`, `history.versions`, `history.get`, `history.snapshots`, `history.snapshot.get`, `history.diff`, `history.snapshot.create`, `history.restore`, `history.snapshot.delete`). When history is attached to a session, `files.write`/`files.create` results may include `historyWarning`, and `files.rename`/`files.remove`/`files.install` return `{historyWarning}` instead of `null` when a previous state could not be stored. See [file history](history.md).

The transfer engine also uses typed `files.chunk`, `files.append`, and `files.install` primitives. The desktop does not expose those primitives as arbitrary device commands. Binary transfer uses the job API below rather than loading a whole file into a WebView.

File content versions are SHA-256 hashes computed on the PC from the bytes read; they never depend on target tools or on metadata. Metadata signatures are opaque equality tokens. With native `stat` they combine size, inode, mode, owner and sub-second mtime/ctime; a strong native signature also includes the content digest, so it changes when the content does. A native token without a digest whose times have whole-second resolution (all sub-second parts zero, as on a seconds-resolution filesystem or with an older BusyBox `stat`) is treated as metadata-only, like the substitute tokens described below. `files.install` and `files.chmod` compare a token in the form it was given (plain or strong); `files.install` re-tests `expected` in the same device command as the move, `files.chmod` re-tests the type and signature in the same command as `chmod` (an entry replaced by a symbolic link after the comparison is refused, not followed), and `files.install` claims an absent destination with `ln` where hard links work, so two installs to one absent path cannot both succeed. A `stat` substitute has only one-second mtime (or none), so for regular files it adds a content digest (target `sha256sum`/`md5sum`, or SHA-256 on the PC up to `signature-content-up-to` bytes) and for symbolic links a digest of the link target; `precision.signature` is `content`. Above the PC budget the token is metadata-only (`precision.signature: "metadata"`): `files.install` refuses to overwrite through such a token (`UNSUPPORTED_OPERATION`; choose rename or skip), and transfers re-read the source to verify content instead of trusting it. `files.chmod` accepts it (metadata-only change; inode, size, mode, owner, link count and type are still compared). `modified` is Unix time in seconds; `mode` is octal text with at least three digits and a fourth for setuid/setgid/sticky (`000`, `007`, `644`, `4755`), the same with every stat strategy; UID/GID are numeric identifiers. Neither metadata checks nor shell replacement provide an atomic cross-process transaction.

## Session-folder search

`root` is an explicit absolute folder in exactly one session. A `root` that does not exist, is not a directory, or is a symbolic link fails with `INVALID_REQUEST`; it is not an empty result. The GUI captures the current folder when starting a search and renders results as that folder's search view. Navigating elsewhere cancels/discards its old search. There is no cross-session search or global index.

`mode` is `name` (literal substring of a basename) or `content` (literal text, as `grep -F`). `recursive` defaults to true. POSIX drivers use target-side `find` and NUL-delimited paths, and do not follow symbolic-link directories. Without `find`, a shell glob walk (no symlink traversal, at most 32 levels, same 2,000-result cap) replaces it. Without `grep`, content search is `hostEmulated`: regular files are pulled with `cat` and searched on the PC under an explicit byte budget (16 MiB per search over Local/SSH, 64 KiB over serial; at most 1 MiB per file; the optional `budget` input can only lower it). When the budget runs out, the result has `truncated: true` and `budget.exhausted: true`; `budget` also reports `limitBytes`, `scannedBytes`, `skippedLarge`, `skippedUnreadable` and `changed` (a file changed while it was read; the search stopped there). Any skipped file makes the result `truncated`; an unreadable file is also named in `warning` (`permission denied: ./name`). The path records of pulled and skipped files count toward the response limit; when it is reached the result is `truncated` rather than an error. PC-side search matches the query anywhere in the file, including across line breaks. No target installation is performed. A different driver may implement the same operation without using shell commands.

The current shell implementation has a 30-second timeout, a 2 MiB response limit, and a 2,000-result display limit. Permission failures may produce partial results and a warning. A cancelled search discards the result when the bounded remote command returns; cancellation does not disconnect other sessions. BusyBox builds differ in their included commands and options; unsupported configurations must be reported rather than silently treated as an empty result.

## Background jobs

`device-job-start` accepts one of:

```json
{
  "apiVersion": 1,
  "kind": "search",
  "source": { "id": "profile-source", "generation": 12 },
  "input": { "root": "/home/device/project", "query": "config", "mode": "name", "recursive": true }
}
```

```json
{
  "apiVersion": 1,
  "kind": "transfer",
  "source": { "id": "profile-source", "generation": 12 },
  "destination": { "id": "profile-destination", "generation": 7 },
  "input": {
    "paths": ["/home/device/project"],
    "directory": "/home/other/incoming",
    "conflict": "rename",
    "cut": false
  }
}
```

The response is `{id}`. `device-job-list` returns snapshots. `device-job` events carry updates only to the trusted main desktop. `device-job-cancel` takes `{id}`. Jobs have `running`, `completed`, `failed`, or `cancelled` state; transfer snapshots include `bytes`, `total`, `completedPaths`, `skippedPaths`, `copiedPaths` (`{path, target}` of each top-level item whose copy was installed), `warnings` (Traditional Chinese text: a setuid/setgid bit not kept, a mode the device did not apply), and an error/code on failure. Totals refer to the current top-level item. While a copied file is verified (`phase: "verifying"`), `verified` and `verifyTotal` count the bytes re-read for it so far and in all: the copy, and the source again when its signature is metadata-only; they are reported every second chunk and at the end of each read. At most four jobs run concurrently and the latest 64 are retained in memory.

Transfers use 256 KiB chunks, verify destination SHA-256, and stage each top-level item beside its destination before committing it. Source and destination generations are checked throughout. Files and directories are supported; symbolic links and special files are rejected, and the device-side read re-checks this (`files.download` refuses a symbolic link even if the path became one after it was listed). A regular file whose stat size is 0 is not trusted to be empty (files under `/proc` report 0 whatever they hold): it is read to its end with `cat`, at most 16 MiB (a read that never ends fails at the 60-second limit), and the bytes read are copied and verified. Current limits are 256 selected roots, 10,000 entries per root, and 64 GiB per file. Local uploads/downloads use a local Mac session and the same engine.

Conflict policies are `error`, `skip`, `rename` (generate a new name), and `overwrite` (ordinary files only). Existing directories are not merged or overwritten. Rename never touches an existing entry, so with rename only the destination folder is compared with the sources (an existing entry that is a link to a source does not refuse the paste; pasting into a source's own folder makes a renamed copy). When an existing destination entry is one this batch installed (another spelling on a case-insensitive file system, or through a link), the batch stops with `INVALID_REQUEST` under every policy except rename: the later item is refused, not skipped. An overwrite cut also checks existing and newly installed destinations against the remaining items and pending copies. If two names refer to the same entry or cannot be verified as separate, it keeps the affected originals. Separate entries with similar names on case-sensitive filesystems are allowed.

Copies get the source's mode, except that the copy belongs to the login user: setuid is kept only when the copy has the source's owner (numeric uid), setgid on a file only when it has the source's group (gid); otherwise the bit is dropped and named in `warnings`. Directory setgid and sticky bits are kept. The mode the device reports after `chmod` is compared with the intended one; a difference is a warning for a copy, and a cut keeps its source (`CONFLICT`; Retry then finishes the removal without comparing modes). Cut verifies originals again before deleting only the enumerated files and then empty directories. The source home directory and its ancestors are not accepted as cut roots. Partial jobs keep completed destinations; cancellation and failures are not rolled back as a transaction. A failed cut may leave both copies, or partially removed originals if deletion has already started. Do not blindly replay failed writes; refresh state and resolve conflicts before retrying. An install the device did not confirm (`phase: "install-unknown"`) keeps the source, and the error names both paths. One case sets `retryBlocked: true` (Retry is not offered): an overwrite cut that stops because a later item's destination is an entry this batch already installed. The earlier items completed and Retry omits completed roots, so their installed copies would no longer be protected from that overwrite. Retries retain the original session references and omit completed roots. A retry is a new `device-job-start` with the optional `retryOf: <job id>`; the service accepts it once per failed or cancelled job (`CONFLICT` otherwise) and sets `retriedBy: <new job id>` on the original job's status, which the desktop and web Retry button honour. A cut root that is in `copiedPaths` but not in `completedPaths` is not copied again: Retry sends it in the optional transfer input `finish: [{path, target}]` (only with `cut: true`), and the job removes the source only where every entry still matches the installed copy at `target` (same type; files with the same content), then reports the root as completed. If the source no longer exists, the destination must still exist as a file or directory; otherwise the job reports a conflict, not completion. A source that no longer matches stops with `CONFLICT` and is kept. A `target` equal to, inside or above its source on the same session is refused.

Two sessions (two profiles) can reach one device, where the source and its "copy" can be one entry; the device cannot compare paths of two sessions. So a cut between two sessions, and its Retry, first renames the source to `.shell-projection-cut-<id>` in its own folder, then requires the copy to still exist, for a folder that an empty folder made inside the renamed source does not appear inside the copy, and that every entry matches its copy; only then is the renamed source removed. Otherwise the source is renamed back and the cut stops with `CONFLICT`. While this runs the source is not at its path; if renaming back fails (a lost connection), the error names the temporary name. This needs `files.rename` and `files.mkdir` on the source. A mount made inside the installed copy that exposes part of the source is not detected.

Cut checks each file's digest and metadata immediately before removal, including subsecond timestamps where the target filesystem provides them, and removes it with that signature as `expected`, so the removing command re-tests it right before `rm`: a file replaced after its verification is kept. Directories are removed with `rmdir`, which refuses a directory that is not empty; their signatures are not re-tested, because they change as children are removed and an empty directory holds no data. These POSIX checks and deletion are still not an atomic snapshot against external writers. Stop other writers when moving live data; on a conflict, inspect both the preserved source and committed destination before retrying.

## Error contract

Desktop IPC rejects with a JSON object:

```json
{ "code": "UNSUPPORTED_OPERATION", "message": "<Traditional Chinese: this device does not support files.search, plus the capability reason>", "recovery": "Discover operations for this session and adapter. Choose a supported operation or report the missing capability." }
```

Stable codes currently include `UNSUPPORTED_OPERATION`, `STALE_SESSION`, `INVALID_REQUEST`, `CANCELLED`, `CONFLICT`, `LIMIT_EXCEEDED`, and the fallback `OPERATION_FAILED`. Clients must branch on `code`, not localized messages. Some legacy driver errors still use the fallback code. A missing capability is always reported explicitly by the v1 adapter.

## Transports of the desktop UI

The Device API v1 requests above reach the backend (`crates/service`) the same way through either UI front end. The renderer sends every command through `src/renderer/bridge.js`, which uses one of two transports:

| Transport | Used by | How a request travels |
| --- | --- | --- |
| Tauri IPC | The desktop app | The `request` command of the native app, `{command, payload}`; the answer is the result or an error object. Events (`device-job`, `devices-changed`, `device-terminal`, `notice`, `webapps-changed`, `custom-changed`, `flush-settings`) are Tauri events. |
| WebSocket | The browser front end (`npm run web`) | One authenticated WebSocket to `ws://127.0.0.1:PORT/ws`. Each request is `{"type":"request","id","command","payload"}` and is answered by a `response` message with the same `id`; events and server questions arrive as `event` and `prompt` messages. Only the controlling tab may send requests. |

The command names, payloads, results, event topics and error objects (`code`, `message`, `recovery`) are the same on both; the Device API envelope is the payload of `device-request`. Native pickers and web-app windows are the exception: the desktop answers them with native dialogs and windows, the browser with an in-page path chooser on the server's PC and with browser tabs. MCP does not use either transport. The WebSocket protocol is internal to the web front end, is versioned only by its `hello` message, and is not a public API: only the page the server itself serves is meant to speak it. Its access control and limits are described in [web front end](web.md).

## MCP adapter

See [MCP](mcp.md). MCP uses the same versioned envelope for `device_read` and `device_write`, separates those sources, and includes the same capability descriptors and error codes. The MCP process owns its own sessions and does not reuse desktop credentials.

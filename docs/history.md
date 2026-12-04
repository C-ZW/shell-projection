# File history and snapshots

Embedded devices rarely have git or spare flash, and one bad edit to a configuration file can make a device unreachable. Shell Projection therefore keeps file history on the PC: the PC acts as the device's memory.

History is implemented in `crates/core/src/history/` and is attached to every session of the stdio MCP server and of the desktop (local, SSH and serial). Both processes share one store; see [Desktop](#desktop).

## What is recorded

When history is attached to a session, writes made through that session's write source are wrapped by an interceptor (`WriteSource::set_interceptor`, see `operations.rs`). The interceptor stores the previous state before the device write and the new state after a successful, verified write:

| Operation | Before | After |
| --- | --- | --- |
| `files.write` (editor save) | previous content | verified content returned by the write |
| `files.create` | absent | created content |
| `files.remove` of a regular file | content and mode | absent |
| `files.rename` of a regular file | source: content; destination: absent | source: absent; destination: content |
| `files.install` (transfer commit) | destination content, or absent | not captured (`skipped`), except for restores |

`files.create` and `files.rename` never overwrite on this project's drivers. Directories, symbolic links, `files.chmod` (except a restore that changes only the mode, see [Restore](#restore)) and `programs.run` are not recorded. Internal staging files are ignored: `.shell-projection-<id>`, `.shell-projection-transfer-<id>` and `.shell-projection-restore-<id>`, where `<id>` is 32 lowercase hexadecimal digits, and every path below a directory with such a name (a folder transfer builds its tree inside one). Other names that start with `.shell-projection-` are recorded like any file.

Each recorded state is a version with a small JSON manifest: device id, absolute path, phase (`before`/`after`), state (`present`, `absent`, or `skipped` with a reason), size, mode when known, sha256, timestamp, operation, a `change` id shared by the before and after of one write, an outcome, and optionally a `cause` (for example `history.restore:<id>`).

The before manifest is written with outcome `pending` before the device is touched. It becomes `completed` when the write succeeds, or `failed` with the error when it fails; no after state is recorded for a failed write. For `files.create`, the destination of `files.rename`, and `files.install` without `expected`, the `absent` before state is inferred, not observed; when such a write fails (usually because the path exists), the before is recorded as `skipped` ("not captured: the write failed, so the path may have existed"), so it can never be restored as a deletion. A `pending` manifest left behind means the process stopped during the write and the result is unknown.

If the previous content cannot be captured (for example it is unreadable), the write still proceeds. A `skipped` state is recorded, and the write result carries `historyWarning`. Object results gain a `historyWarning` field; `null` results become `{"historyWarning": "..."}`. A path that does not exist is recorded as `absent`, not as a failure. Writes made by `history.restore` are the exception: they are refused instead (see [Restore](#restore)).

### Avoiding extra reads

The interceptor does not read content it already has. For `files.write`, the `version` token is the sha256 of the current content. The before content is taken from a bounded in-memory cache of recent `files.read` results (4 MiB per session), then from the blob store; only if both miss is the file read again. The after content is the verified content that the write already returns. In the common read-then-save flow, history adds no device commands. Remove and rename issue one `stat` and one read of the file.

## Device identity

History is keyed by the stable connection id, the same `profile-<sha256>` id used as the session id (`store::profile_id`):

- local: `["local"]`
- SSH: lowercased host, port, username
- serial: device path and baud rate

Labels, authentication methods and secrets are not part of the id, so history survives reconnects and process restarts. The same host reached through a different port or user, or a serial port opened at a different baud rate, has separate history.

## Store layout

```text
<app data>/history/
  config.json                         optional size policy
  <device id>/
    device.json                       non-secret endpoint description
    blobs/<sha256[0..2]>/<sha256>     content-addressed file bytes
    versions/<version id>.json        one manifest per recorded state
    snapshots/<snapshot id>.json      named snapshot manifests
    .lock                             per-device lock shared by processes
```

`<app data>` is `SHELL_PROJECTION_APP_DIR` if set, otherwise `~/Library/Application Support/dev.shell-projection.desktop` on macOS (`~/.local/share/dev.shell-projection.desktop` elsewhere). Files are created with mode 0600 and directories with 0700.

## Size policy

`config.json` accepts these optional fields:

| Field | Default | Meaning |
| --- | --- | --- |
| `maxFileBytes` | 1 MiB | Larger files are recorded as `skipped` with the size; this is not an error |
| `maxDeviceBytes` | 64 MiB | Total unique blob bytes per device |
| `maxVersions` | 10000 | Version manifests per device |
| `snapshotMaxFiles` | 2000 | Default and upper limit for files per snapshot |
| `snapshotMaxBytes` | 16 MiB | Default and upper limit for bytes per snapshot |

Readers (`history.versions`, `history.get`, blob reads) take the per-device lock in shared mode, so they never see a prune half-way; `history.get` reads the manifest and its content under one lock. Content that is gone (pruned after it was listed) is a `CONFLICT` asking to list the versions again. When either per-device limit is exceeded, unreferenced blobs are removed first, then the oldest versions, until both limits hold. The versions of the write being recorded, and `pending` versions younger than one hour, are never pruned. Snapshots are never pruned automatically; their blobs count toward `maxDeviceBytes`, so large snapshots reduce how much version history is retained, and pinned snapshot blobs alone can exceed `maxDeviceBytes`.

## Snapshots

`history.snapshot.create` captures regular files under explicit paths or directory trees (for example `/etc/config`) into a named manifest that points at blobs in the same store. Symbolic links are not followed. Links, special files, files larger than `maxFileBytes`, and unreadable entries are listed in `skipped` with a reason. When `maxFiles` or `maxBytes` is reached, further files are skipped and the snapshot is marked `truncated`. `maxBytes` counts the bytes actually read, not the size `stat` reported, so a file that grew before it was read (or reports size 0, like `/proc` files) cannot exceed it. Each file needs a `stat` and a read on the device. The snapshot also records the directories above each root that are not plain directories then (for example a symbolic link, with its target when the device can read it), for the restore check below; this costs one `stat` per directory above each root.

## Diff

Diffs are computed on the PC with the [`similar`](https://crates.io/crates/similar) crate (Myers line diff, unified output). It is small, dependency-free in its default configuration and widely used, and it handles missing final newlines and pathological inputs (a 2-second deadline) correctly, which a hand-written line diff would also need to handle.

| From | To | Needs a session |
| --- | --- | --- |
| version | version | no |
| version | current device content | yes |
| snapshot | snapshot | no |
| snapshot | current device state | yes |

File status is `added`, `removed`, `changed`, `unchanged`, or `unknown` (a side was skipped or did not cover the path). Text files (UTF-8 without NUL bytes, up to 2 MiB) include a unified `diff`, truncated at 256 KiB; binary files report only `changed` or `unchanged`, or `added`/`removed` with `binary: true` and no `diff`. Diffs compare content only: a permission-only change is `unchanged`. Comparisons with the current device state also return `currentSha256` (or `null` for an absent file) for use as a restore precondition, including for files added since a snapshot. A path the snapshot did not cover is `unknown` with the reason, never `added` or `removed`: outside its roots, below a path it skipped (an unreadable directory, a symbolic link, a limit), or any uncaptured path when the snapshot is truncated. Likewise, when the walk of the current device state stops at its 20,000-entry limit, captured files it never reached are `unknown`, not `removed`. Between two snapshots, a path captured by only one of them is `unknown` when the other did not cover it. Known limitation: it is also `unknown` when the other snapshot captured a path that differs from it only in letter case or Unicode normalization. Two stored snapshots cannot tell whether the device resolved those spellings to one entry, so on a case-sensitive device a new `makefile` next to an existing `Makefile` is `unknown`, not `added`. A comparison with the current device state checks such spellings on the device (device and inode) instead, and a restore checks them again before deleting. A captured path that is absent now is `removed`, also when it is itself a snapshot root or lies below a root that is gone, and when the diff is filtered to it.

## Restore

`history.restore` restores one version, or selected paths (default: every captured file) from a snapshot. It uses the device's normal write operations, so restores are themselves recorded and can be undone by restoring the result's `before` version:

- Text content to an existing text file uses `files.write` with the current content version (compare-and-swap).
- Text content to an absent path uses `files.create`, which refuses to overwrite.
- Binary content, or content replacing a binary file, is staged next to the destination (`files.create` and `files.append`) and installed with `files.install` against the observed signature, then verified by sha256. The device re-tests the signature in the same command as the `mv`. When the signature is metadata-only (the device has no hash tool and the file is larger than the PC hashing budget, for example 64 KiB over serial, or a native `stat` with whole-second times and no `sha256sum`), install first downloads the destination and compares it with the content the restore checked on the PC. A same-size rewrite of the same inode after that comparison, within the same second as the file's previous modification (or at any time when the device has no working `date -r`), is not detected.
- Installing to an absent path, and `files.create`, claim the name with `ln`, which fails if the path exists, so of two writers creating the same path only one succeeds. Where hard links are unavailable (no `ln`, or a filesystem without hard links such as FAT), the absence is re-tested in the same command as the `mv`, and a path created by another writer between that test and the `mv` is replaced.
- An `absent` state removes the file with `files.remove`. The device re-tests the observed metadata (and the content digest when it has a hash tool) in the same command, right before `rm`; a file that changed after the check is not deleted and the path fails with `CONFLICT`. An `absent` state recorded by a write that did not complete (an old manifest from before such states became `skipped`) is refused with `INVALID_REQUEST`. A selected snapshot path inside the snapshot's roots that was not captured is treated as absent, unless the path or any directory above it was skipped, or the snapshot was truncated: such a path is not covered by the snapshot, fails with `INVALID_REQUEST`, and is never deleted or overwritten. Deleting a file added since a snapshot requires its `expected` hash (the diff's `currentSha256`); without it the path fails with `CONFLICT`.
- A snapshot path is restored only through what the snapshot walked: every directory from the outermost snapshot root containing the path down to the path's parent must still be a directory. Every directory above that root (also above a root that is a single file) must still be what it was when the snapshot was taken: a directory, or the symbolic link (or other type) the snapshot recorded there; a recorded link must still point to the same target when the device could read the target (`readlink`) at capture. If one has changed, the path fails with `CONFLICT` and nothing more is written through it. The check is made with a `stat` per directory above the path before the restore reads the path, and the device re-tests it at the start of every command that writes the path or the staging copy next to it: creating, saving, removing or installing the path, creating, appending to, changing the mode of and removing the staging copy, the device's copy of the file before an editor save (devices without `sha256sum` and `md5sum`), and changing the path's mode. Each such command first tests every directory above the path (`test -d` and not `test -L`; for a recorded link `test -L` and, when the snapshot read its target, `readlink`) and writes nothing if one fails. A directory that is missing at that point also fails the test. Like the path's own precondition, this test is not atomic with the write that follows it in the same command: a directory replaced by a symbolic link between the test and the write (within one shell command) is not detected. A recorded link whose target was read at capture can only be re-tested on a device with `readlink`; without it, the check before reading already refuses the path. Reads are not re-tested: the restore's hash of the current file and the undo copy history stores right before a write can read through a directory replaced after the first check; the write is then refused and recorded as failed. A staging copy (or the device's copy before an editor save) created before the directory was replaced stays in that directory, since removing it through the new link is refused like any other write.
- When the content already matches and only the recorded mode differs, the mode is changed with `files.chmod` and the path reports `restored`. This change is recorded (before and after versions with their modes), so it can be undone. The `chmod` is bound to the file whose content was compared: it is guarded by the signature observed together with that content, which the device re-tests in the command that changes the mode. A file that replaced it since (for example a rotated file) keeps its mode, the path fails with `CONFLICT`, and no completed change is recorded.
- A path whose name is an internal staging name, or that lies below a directory with such a name (see [What is recorded](#what-is-recorded)), fails with `INVALID_REQUEST`: its changes are not recorded, so the restore could not be undone.
- Modes are compared and applied in full, setuid/setgid/sticky included (`4755`); a mode such as `000` or `007` (or `0`, as older records of stat-less devices stored mode `000`) is applied like any other.
- When a recorded mode is known and differs, it is restored with `files.chmod` after the content. That `chmod` is bound to the content the restore wrote: the restore takes a strong `files.stat` of the path, compares its content (device digest, PC-side hash within the budget, or a download) with the restored content, and the device re-tests that stat's signature in the command that changes the mode. A file that replaced the restored one in between (a rotated file, say) keeps its mode, and the path reports `partial`. With a metadata-only signature (no hash tool and a file above the PC hashing budget), a same-size rewrite of the same inode within the same second after the comparison is not detected, as for `files.install`. The recorded after state is then corrected to the mode actually on the device (a plain `stat` after the `chmod`), except when the mode was refused with `CONFLICT` because the path no longer leads to the restored file. If the mode fix fails, the path reports `partial` with the error: the content is restored, the mode is not. The same applies to binary content when no mode was recorded and the staged copy could not be given the previous mode.
- The before version of a restore records the file's mode, so undoing a text restore also puts the previous mode back.
- A `skipped` state cannot be restored.

Each write a restore makes must be undoable. Before writing, the current state is stored as the undo copy; if it cannot be (the store fails, the current file is unreadable, it is larger than `maxFileBytes`, or the staged copy of a binary restore cannot be examined with `stat`), the path fails and nothing is written. A blob already stored under the content's sha256 counts as the undo copy only if it holds exactly that content; a damaged blob is rewritten first. The undo copy of a file the restore deletes or overwrites must be the content the restore observed there: the restore hashes the current file first (the device digest, or a download when there is none), and history, which reads the file again to store it, must get that same content. If it gets something else, for example because the path was momentarily absent (its directory moved away) or held another file while history read it, the path fails with `CONFLICT` and nothing is written, even if the observed file is back by the time the device re-tests it. If recording is detached while a restore runs, the remaining writes are refused with `INVALID_REQUEST`. A history problem that leaves the device change in place (for example the previous mode could not be recorded, or the change ran unrecorded because recording was detached at the last moment) is reported in that path's `historyWarning`.

The optional `expected` map gives the current sha256 (or `null` for absent) that the caller observed, for example from a diff. A mismatch is a `CONFLICT` for that path and nothing is written. The current hash comes from a strong `files.stat` (a device-side `sha256sum`, or the PC within its hashing budget); the file is downloaded only when no digest is available. Without `expected`, the restore uses the state it reads immediately before writing. Each path reports `restored`, `deleted`, `unchanged`, `partial`, or `failed` with a structured error. Restoring "everything" from a snapshot does not delete files added since the snapshot; select those paths explicitly. Restore requires history to be attached to the session, and the device to support `files.stat`, `files.download`, `files.write`, `files.create`, `files.remove`, `files.chmod`, `files.append` and `files.install`.

## Operations

History operations are PC-side, so they are not part of a session's device operation list. They use a separate envelope that addresses a device instead of requiring a live session:

```json
{ "apiVersion": 1, "operation": "history.versions", "device": "profile-<id>", "input": { "path": "/etc/config/network" } }
```

Operations that touch the device take `session` instead (its id is the device id, and its generation is checked). Supplying both `device` and `session` with different ids is an `INVALID_REQUEST`.

| Source | Operation | Input | Needs |
| --- | --- | --- | --- |
| Read | `history.devices` | `null` | nothing |
| Read | `history.files` | `{}` | device |
| Read | `history.versions` | `{path}` | device |
| Read | `history.get` | `{version}` | device |
| Read | `history.snapshots` | `{}` | device |
| Read | `history.snapshot.get` | `{snapshot}` | device |
| Read | `history.diff` | `{from, to, paths?, context?}`; sides are `{version}`, `{snapshot}` or `{current: true}` | session for `current` |
| Write | `history.snapshot.create` | `{roots, name?, maxFiles?, maxBytes?}` | session |
| Write | `history.restore` | `{version, expected?}` or `{snapshot, paths?, expected?}` | session |
| Write | `history.snapshot.delete` | `{snapshot}` | device |

Descriptors (`history::descriptors()`) use the shared `OperationDescriptor` type. MCP exposes them as `history_read` and `history_write`, and `operations_list` includes them under `history` with each operation's `requires` value and availability for that session. See [MCP](mcp.md).

## Desktop

The desktop attaches history to every session when it connects (`crates/service/src/history.rs`), so editor saves, file creation, deletion, rename and restores are recorded exactly like MCP writes. The store is `<app data>/history/`, the same directory MCP uses (`SHELL_PROJECTION_APP_DIR` if set, otherwise the platform default); both processes lock each device directory, so they can run at the same time. In UI smoke tests the data directory is `<root>/profile` and the environment override is ignored, so history never reaches the real user directory.

**Preference.** *Record file history* (default on) is stored as `historyRecording` in `desktop-settings.json` and appears as a checkbox in the History and Snapshots windows. Changing it attaches or detaches recording on connected sessions immediately. While it is off nothing is recorded, and restores are refused (a restore must be recorded to be undoable). Existing history stays readable.

**Warnings.** If a write succeeded but its previous content could not be captured, the result carries `historyWarning`; the desktop shows it as a non-blocking notice and does not fail the write. A failure to attach history at connect time is shown the same way.

**Commands.** The renderer uses two commands, `history-read` and `history-write`, whose payload is the operation envelope described above (`{apiVersion: 1, operation, device | session, input}`). The desktop checks the session generation for `session`, serializes `history.restore` with the session's other writes, and rejects the result if the connection changed during the operation. PC-side reads (`history.devices`, `history.files`, `history.versions`, `history.get`, `history.snapshots`, `history.snapshot.get`, `history.snapshot.delete`, version-to-version and snapshot-to-snapshot `history.diff`) work with the device offline.

**File history window.** Open it with **History** in the editor, with **History** in the file manager toolbar or file context menu, or leave the path empty to see every file with history on that device. The file list can be filtered to *Deleted files* or the *Current folder*, so a removed file can be found and brought back. Versions are listed newest first. A selected version can be compared with the device's current content, with the editor text when the editor has unsaved changes, or with the previous version (the only comparison available offline). The diff pane is read-only. **Restore this version** asks for confirmation; it first asks to discard unsaved editor changes to that file, exactly like Reload, passes the sha256 seen in the diff as a precondition, restores through `history.restore` (which is recorded and undoable), and reloads the editor.

**Snapshots window** (Device Menu → Snapshots). Enter a folder (it defaults to the file manager's current folder) and an optional name to create a snapshot; files that were skipped, with the reason, are listed afterwards and in the snapshot's details. *Compare with the Device* lists changed, removed and added files; selecting a changed text file shows its diff. Tick files and choose *Restore Selected…* to restore them after a confirmation; the outcome of each path is shown. Deleting a snapshot removes only the PC record. Creating, comparing and restoring show a busy marker and disable the window's actions without blocking the rest of the desktop, and the window cannot be closed while one is running.

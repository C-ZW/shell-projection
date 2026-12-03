# File history and snapshots

Embedded devices rarely have git or spare flash, and one bad edit to a configuration file can make a device unreachable. Shell Projection therefore keeps file history on the PC: the PC acts as the device's memory.

History is implemented in `crates/core/src/history/` and is currently attached to sessions created by the stdio MCP server. The desktop does not attach it yet and has no history UI.

## What is recorded

When history is attached to a session, writes made through that session's write source are wrapped by an interceptor (`WriteSource::set_interceptor`, see `operations.rs`). The interceptor stores the previous state before the device write and the new state after a successful, verified write:

| Operation | Before | After |
| --- | --- | --- |
| `files.write` (editor save) | previous content | verified content returned by the write |
| `files.create` | absent | created content |
| `files.remove` of a regular file | content and mode | absent |
| `files.rename` of a regular file | source: content; destination: absent | source: absent; destination: content |
| `files.install` (transfer commit) | destination content, or absent | not captured (`skipped`), except for restores |

`files.create` and `files.rename` never overwrite on this project's drivers. Directories, symbolic links, `files.chmod` and `programs.run` are not recorded. Internal staging files (`.shell-projection-*`) are ignored.

Each recorded state is a version with a small JSON manifest: device id, absolute path, phase (`before`/`after`), state (`present`, `absent`, or `skipped` with a reason), size, mode when known, sha256, timestamp, operation, a `change` id shared by the before and after of one write, an outcome, and optionally a `cause` (for example `history.restore:<id>`).

The before manifest is written with outcome `pending` before the device is touched. It becomes `completed` when the write succeeds, or `failed` with the error when it fails; no after state is recorded for a failed write. A `pending` manifest left behind means the process stopped during the write and the result is unknown.

If the previous content cannot be captured (for example it is unreadable), the write still proceeds. A `skipped` state is recorded, and the write result carries `historyWarning`. Object results gain a `historyWarning` field; `null` results become `{"historyWarning": "..."}`. A path that does not exist is recorded as `absent`, not as a failure.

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

When either per-device limit is exceeded, unreferenced blobs are removed first, then the oldest versions, until both limits hold. The versions of the write being recorded, and `pending` versions younger than one hour, are never pruned. Snapshots are never pruned automatically; their blobs count toward `maxDeviceBytes`, so large snapshots reduce how much version history is retained.

## Snapshots

`history.snapshot.create` captures regular files under explicit paths or directory trees (for example `/etc/config`) into a named manifest that points at blobs in the same store. Symbolic links are not followed. Links, special files, files larger than `maxFileBytes`, and unreadable entries are listed in `skipped` with a reason. When `maxFiles` or `maxBytes` is reached, further files are skipped and the snapshot is marked `truncated`. Each file needs a `stat` and a read on the device.

## Diff

Diffs are computed on the PC with the [`similar`](https://crates.io/crates/similar) crate (Myers line diff, unified output). It is small, dependency-free in its default configuration and widely used, and it handles missing final newlines and pathological inputs (a 2-second deadline) correctly, which a hand-written line diff would also need to handle.

| From | To | Needs a session |
| --- | --- | --- |
| version | version | no |
| version | current device content | yes |
| snapshot | snapshot | no |
| snapshot | current device state | yes |

File status is `added`, `removed`, `changed`, `unchanged`, or `unknown` (a side was skipped). Text files (UTF-8 without NUL bytes, up to 2 MiB) include a unified `diff`, truncated at 256 KiB; binary files report only `changed` or `unchanged`. Comparisons with the current device state also return `currentSha256` (or `null` for an absent file) for use as a restore precondition.

## Restore

`history.restore` restores one version, or selected paths (default: every captured file) from a snapshot. It uses the device's normal write operations, so restores are themselves recorded and can be undone by restoring the result's `before` version:

- Text content to an existing text file uses `files.write` with the current content version (compare-and-swap).
- Text content to an absent path uses `files.create`, which refuses to overwrite.
- Binary content, or content replacing a binary file, is staged next to the destination and installed with `files.install` against the observed metadata signature, then verified by sha256.
- An `absent` state removes the file with `files.remove`. A selected snapshot path inside the snapshot's roots that was not captured (and not skipped) is treated as absent.
- When a recorded mode is known and differs, it is restored with `files.chmod`.
- A `skipped` state cannot be restored.

The optional `expected` map gives the current sha256 (or `null` for absent) that the caller observed, for example from a diff. A mismatch is a `CONFLICT` for that path and nothing is written. Without `expected`, the restore uses the state it reads immediately before writing. Each path reports `restored`, `deleted`, `unchanged`, or `failed` with a structured error. Restoring "everything" from a snapshot does not delete files added since the snapshot; select those paths explicitly. Restore requires history to be attached to the session.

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

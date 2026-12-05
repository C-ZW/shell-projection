# Local stdio MCP

Shell Projection includes a separate Rust MCP executable for a single local user. It creates its own device sessions; it does not attach to the running desktop, reuse its SSH credentials, or install anything on targets beyond their existing SSH/serial shell requirements.

## Build and configure

For standalone archives, installation, verified SSH fingerprints, and upgrades, see [Install and upgrade](install.md). The desktop is optional.

```sh
npm run build:mcp
```

Configure an MCP client to launch the resulting executable using an absolute path:

```json
{
  "mcpServers": {
    "shell-projection": {
      "command": "/absolute/path/to/shell-projection/target/release/shell-projection-mcp",
      "args": []
    }
  }
}
```

This is a generic MCP client configuration example, not an instruction to modify a specific agent's configuration. The executable uses newline-delimited JSON-RPC on stdin/stdout and supports MCP protocol version `2025-11-25`. Stdout contains protocol messages only. It does not open a network listener.

## Tools

For agent-authored HTML Apps, `app_schema`, `app_validate`, `app_install`, `app_list`, `app_get`, `app_update` and `app_remove` manage the shared desktop catalog. See [HTML Apps](html-apps.md) for source, bindings and JavaScript runtime semantics. Existing `app_describe` continues to describe declarative custom Apps.

| Tool | Purpose |
| --- | --- |
| `operations_list` | Discover supported operations, JSON Schemas, examples, limits and retry guidance for an exact session |
| `app_describe` | Validate an App definition and inspect its shared read/write descriptors without executing it |
| `session_connect` | Connect a local Mac, SSH target, or already authenticated serial shell |
| `session_list` | Discover this process's sessions, generations, device info, and capabilities |
| `session_disconnect` | Disconnect one exact session reference |
| `device_read` | Invoke a typed read operation using the [API v1 envelope](api.md) |
| `device_write` | Invoke a typed write operation using the same envelope |
| `files_transfer` | Copy/cut files or directories between explicit sessions using the shared transfer engine |
| `history_read` | Read PC-side file history: `history.devices`, `history.files`, `history.versions`, `history.get`, `history.snapshots`, `history.snapshot.get`, `history.diff` |
| `history_write` | `history.snapshot.create`, `history.restore` (writes the device; recorded and undoable), `history.snapshot.delete` |

Every session created by this server records file history on the PC under its session id, which is stable across reconnects; `session_connect` reports `history.enabled`. History tools take `{apiVersion: 1, operation, device | session, input}`: PC-side operations need only `device`, while snapshot creation, restore and diffs against `{current: true}` need a live `session`. `operations_list` lists history descriptors under `history`. See [file history](history.md).

Tool definitions include operation-specific JSON input schemas and read-only/destructive annotations. The schemas for `device_read` and `device_write` are generated from the Rust core operation catalog, and an object `input` with a field its operation's schema does not declare is refused with `INVALID_REQUEST` (the inputs only PC-side history restores give, `parents` and `expectedSha256`, are not reachable here; see [the device API](api.md#public-operations)). Call `operations_list` after connecting; use its optional `operation` filter to inspect a single operation, or `includeUnsupported: true` to see missing capabilities and adapter alternatives. Applications should use capability discovery before choosing an operation. Operation failures use MCP `isError: true` with a structured `{error: {code, message, recovery}}` payload; success returns `{data: ...}`. Both also include a JSON text content block for clients without structured-content support.

### Local example

The local driver drives the Mac the server runs on, so `{"type":"local"}` is accepted on macOS only. On another system `session_connect` fails with the same message as the desktop app (本機 driver 目前支援 macOS); connect to SSH targets instead.

Call `session_connect` with:

```json
{ "type": "local" }
```

Discover operations using the returned `session` reference:

```json
{
  "session": { "id": "profile-<returned ID>", "generation": 1796484455850 },
  "operation": "files.search"
}
```

Send this to `operations_list`. Then use the exact session reference in an operation request:

```json
{
  "apiVersion": 1,
  "session": { "id": "profile-<returned ID>", "generation": 1796484455850 },
  "operation": "files.search",
  "input": {
    "root": "/absolute/project/folder",
    "query": "configuration",
    "mode": "content",
    "recursive": true
  }
}
```

Send this to `device_read`. Searches remain in that session and folder; there is no global device search.

### SSH example

```json
{
  "type": "ssh",
  "host": "192.168.1.100",
  "port": 22,
  "username": "developer",
  "auth": "agent",
  "fingerprint": "SHA256:<independently verified device fingerprint>"
}
```

SSH agent, key-file, and password authentication are supported. For key files, use `keyPath` and an optional `passphrase`; for passwords, use `password`. Verify a fingerprint through a trusted device-management channel. The server requires the expected fingerprint and rejects a mismatch; it never automatically trusts an unknown host. Passwords and key passphrases are not written to disk by the server. Avoid putting secrets in committed client configuration or logs.

See [the shared operation interface](operation-interface.md) for descriptor fields and custom App introspection.

## Scope and execution

The MCP server uses the same Rust operation/source/target interfaces as the desktop. Read and write tools are separate, and unsupported or stale operations cannot be silently routed elsewhere. The agent runs with the connected account's existing permissions. Read/write classification is an API contract, not a sandbox for arbitrary shell commands.

Calls execute sequentially in this stdio process. The desktop's asynchronous progress/cancellation UI is not exposed as a separate MCP job service; `files_transfer` is a bounded synchronous tool call. Session lists identify disconnected sessions and mark their capabilities unavailable. Fatal SSH transport errors mark sessions disconnected, so `session_connect` can reconnect directly without a preceding `session_disconnect`. Reconnecting a dead session returns a new generation; disconnecting a dead session still requires its matching generation. Neither action replays device writes. Ending the process closes its connections. Completed destination items may remain after a partial transfer; inspect state before retrying. Interactive PTY rendering belongs to the desktop terminal; MCP clients should use `programs.run` for non-interactive commands and `files_transfer` for binary files.

Serial use requires a shell that is already authenticated; this adapter does not perform an interactive login conversation. When the device reboots or its shell logs out, the session falls back to the console: from then on its references answer `STALE_SESSION`, and `session_list` shows it with `state: "serial-login"`, `info: null` and no operation as supported. Calling `session_connect` again takes the new shell over and returns a new generation; the previous login's references stay stale even if that takeover or its probe fails (a call while the original shell is still in use returns the same generation). Until a probe succeeds, the session lists `info: null` and no operation as supported. Serial through MCP is tested against OpenWrt in QEMU (`npm run test:serial-qemu`), not on physical hardware; see [testing](testing.md#validation-status). Local operation currently uses the macOS driver.

## Validation

```sh
npm run test:mcp
npm run test:devices
```

The first command drives the actual stdio executable through initialization, discovery, local reads, scoped search, error handling, source separation, and reconnection. The device integration runner additionally tests MCP connections to its two real Docker OpenSSH targets with fixture fingerprints, plus abrupt socket loss, direct reconnection, and rejection of stale SSH generations. Neither modifies an agent's configuration or personal desktop settings.

Protocol references: [stdio transport](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) and [tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools).

For a GUI-free end-to-end task against an isolated Docker SSH target, run `npm run test:mcp:ssh`. It works without a local Mac session and runs on the GitHub-hosted Linux CI job. See [target and agent acceptance testing](testing.md) for the distinction between deterministic protocol tests and an actual agent evaluation.

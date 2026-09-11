# Operation interface for applications and agents

An integration should discover what it can do, understand its input and output, and explicitly choose where it runs. It should not need to reconstruct command lines from UI labels.

## Shared contract

Rust core owns `OperationDescriptor` in `crates/core/src/operation_catalog.rs`. Both built-in device operations and declarative custom App operations use these fields:

| Field | Meaning |
| --- | --- |
| `operation` | Stable operation ID; custom names are scoped to an App and read/write source |
| `source` | `read`, `write`, or interactive `session` |
| `description` | Purpose, side effects, limits, and preconditions |
| `inputSchema` | JSON Schema for the operation payload, not the transport envelope |
| `outputSchema` | JSON Schema for the successful operation result |
| `resultKind` | `json`, `bytes`, or `stream` |
| `examples` | Example input payloads; paths must be adapted and placeholder tokens replaced with values from actual reads |
| `retryGuidance` | Whether another read is appropriate and which state must be inspected before another write |

Input and output schemas allow tooling to construct forms and validate requests and results. They describe the existing executors; they do not replace executor validation or introduce a generic JSON Schema execution engine. Optional or platform-specific output fields remain optional; consumers should tolerate additional response fields. Custom JSON parsers have an unconstrained `data` schema because existing App definitions do not declare the shape of that JSON.

The descriptor does not contain an SSH connection, an HTTP client, a shell command, or credentials. An implementation binds an operation to its target. Session references retain both ID and generation, while custom App definitions retain target aliases that must be explicitly bound at runtime.

## Discover, then call

For MCP:

1. `session_connect` or `session_list` obtains an explicit session reference.
2. `operations_list` returns supported operations, schemas, limits and examples for that session and the MCP adapter. Set `operation` to request one exact ID; set `includeUnsupported` to true to inspect unavailable operations and reasons.
3. `device_read` or `device_write` invokes the operation through its matching source. Their tool input schemas are generated from the same core catalog, including the different input shape for each operation.
4. Inspect the result. For `programs.run`, inspect `code` and `stderr`; an ordinary nonzero process exit is not an MCP protocol error.
5. On failure, branch on `error.code`. `error.recovery` supplies explanatory recovery guidance. Never infer that retrying a write is safe solely because the connection is still live.

For desktop integrations, `device-operations` takes `{session, includeUnsupported?}` and returns the same descriptor format with desktop adapter availability. Actual operations retain the [API v1 envelope](api.md).

Driver capability and adapter availability are distinct. SSH can support a PTY even though stdio MCP cannot render it. MCP therefore excludes interactive terminal operations and binary byte-returning operations from supported discovery and rejects them before driver execution. It directs callers to `programs.run` or `files_transfer` instead. The desktop uses jobs for low-level chunked transfer operations.

## Custom App introspection

`app_describe` accepts `{definition: <custom App definition>}` through MCP. It validates the definition and returns shared descriptors plus each operation's `targetAlias` and `timeoutSeconds`. It does not install the App, establish bindings, or execute commands. The desktop equivalent is `custom-operations`, with the definition as its payload.

The current custom App executor accepts string-valued parameters, including numeric form values. Descriptor input schemas preserve that existing wire format. Parameter defaults and runtime credentials are not included in the descriptors. Read/write classification for custom commands is author-declared, not an operating-system sandbox.

Built-in driver operations still use Rust enums, and custom App operations still use names scoped to the App. Sharing descriptors does not yet merge those execution paths. Custom App execution through MCP, native HTTP sources, and arbitrary website-to-session bridges are not implemented by this change.

## Extending to HTTP sources

The intended extension is to keep this operation contract and add a provider implementation that binds an operation to an HTTP endpoint. An App could read `metrics.read` from an API and invoke `settings.write` on an explicitly selected SSH session. GUI and MCP should see the operation and schema rather than raw HTTP or shell details.

Before exposing such a provider, its implementation must define authentication ownership, input mapping, response parsing, side effects, timeouts, cancellation and retry behavior. HTTP method alone is insufficient to establish read-only semantics. Existing web App WebViews remain isolated from native device IPC. Arbitrary websites are not automatically granted session access.

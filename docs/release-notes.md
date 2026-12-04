Shell Projection 0.2.0 is an early single-user desktop and standalone stdio MCP release for headless devices.

- Device windows keep explicit session identities and generations; reads and writes share a capability-driven Rust API.
- Separate macOS Apple Silicon desktop and MCP packages are provided. MCP does not require the desktop application.
- File browsing, scoped search, versioned text editing, transfers, command execution, custom Apps and web Apps are available according to target capabilities.
- Pending editor operations protect the buffer, transfers use the opened directory, SSH failures permit direct reconnection, and Serial connections show login instructions.
- Transfers preserve the full source mode, setuid, setgid and sticky bits included, and keep staging directories private while copying. Ownership and ACLs are not preserved.
- Repeated HTML App opens share one runtime, and closing the window unloads it. File range selection remains valid after navigation, filtering, and sorting.
- MCP checks the requested SSH fingerprint before reusing a connection and rejects invalid port or baud-rate types instead of silently using defaults.
- Cut transfers recheck each source file immediately before deletion. Opaque file signatures now include subsecond timestamps to detect same-size edits within one second; detected changes stop the cut with a conflict and preserve the changed file.
- Navigation and search share request ordering, keeping the displayed path and file-operation directory consistent when responses arrive out of order.

- The bottom Dock now switches only open windows and hides when empty; launch tools from device windows or the system menu.
- macOS can open text files in the default local editor. Remote copies persist privately, require explicit version-checked writeback, and remain recoverable on conflicts or reconnection.
- SSH coordinates channel negotiation and pending writes to prevent concurrent file reads or upload backpressure from corrupting the connection, while allowing commands and terminal streaming to overlap.
- English and Traditional Chinese are available in Settings. The language persists across restarts and applies to built-in tools, native menus, and app-provided dialogs. Switching protects unsaved edits and preserves device connections; user files and app content retain their original text.

- Terminal input is queued in order per device and generation. Buffered input is cancelled after a failed write, and reconnects cannot redirect old input to another device.
- Editor reloads now show a completion status; cancelled or empty editor actions restore the previous status.
- Ten current-interface demo videos cover English tools and switching between English and Traditional Chinese.

No configuration migration is required for this release. Back up desktop settings before replacing an existing installation; restart MCP clients and establish fresh sessions after an upgrade.

The packages are not Developer ID signed or notarized. Physical embedded devices and Serial hardware have not yet been validated. Project source is licensed under MIT; archives include the license. See the included installation guide and README for requirements and limitations.

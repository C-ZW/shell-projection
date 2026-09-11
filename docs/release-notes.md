Shell Projection 0.2.0 is an early single-user desktop and standalone stdio MCP release for headless devices.

- Device windows keep explicit session identities and generations; reads and writes share a capability-driven Rust API.
- Separate macOS Apple Silicon desktop and MCP packages are provided. MCP does not require the desktop application.
- File browsing, scoped search, versioned text editing, transfers, command execution, custom Apps and web Apps are available according to target capabilities.
- Pending editor operations protect the buffer, transfers use the opened directory, SSH failures permit direct reconnection, and Serial connections show login instructions.

No configuration migration is required for this release. Back up desktop settings before replacing an existing installation; restart MCP clients and establish fresh sessions after an upgrade.

The packages are not Developer ID signed or notarized. Physical embedded devices and Serial hardware have not yet been validated. No open-source license has been selected. See the included installation guide and README for requirements and limitations.

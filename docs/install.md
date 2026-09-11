# Install and upgrade

Choose the standalone MCP executable if you only need agent access. The desktop application is optional; neither package installs software on your target.

## Available package format

The release workflow produces the following archives for **macOS Apple Silicon (arm64)**:

| Archive | Contents |
| --- | --- |
| `shell-projection-VERSION-macos-arm64.zip` | Desktop `.app`, setup documentation |
| `shell-projection-mcp-VERSION-macos-arm64.tar.gz` | Independent stdio MCP executable, API/setup documentation |
| `shell-projection-VERSION-SHA256SUMS` | SHA-256 checksums of both archives and the build manifest |
| `shell-projection-VERSION-manifest.json` | Version, source commit, architecture, and signing status |

These are package formats, not a claim that a release has already been published. Maintainers must run the GitHub Release workflow and publish its draft. Linux headless build/SSH tests run in CI, but Linux and Intel Mac release archives are not provided yet. The desktop has no Developer ID signing, notarization, or automatic updater at present.

Download archives and the matching checksum file from the same project release. Verify the complete download in one directory:

```sh
shasum -a 256 -c shell-projection-0.2.0-SHA256SUMS
```

If downloading only one package, compare its `shasum -a 256 ARCHIVE` output to the corresponding line in the checksum file. Checksums detect corruption; they are not a publisher signature.

## Standalone MCP: no GUI required

Extract the MCP archive and place the executable in a stable, user-owned location:

```sh
tar -xzf shell-projection-mcp-0.2.0-macos-arm64.tar.gz
mkdir -p "$HOME/.local/bin"
install -m 755 shell-projection-mcp-0.2.0-macos-arm64/shell-projection-mcp "$HOME/.local/bin/shell-projection-mcp"
```

Use the actual absolute path in your MCP client's configuration. Replace `YOUR_USER`; do not rely on the client expanding `~` or `$HOME`:

```json
{
  "mcpServers": {
    "shell-projection": {
      "command": "/Users/YOUR_USER/.local/bin/shell-projection-mcp",
      "args": []
    }
  }
}
```

This is a generic JSON example. Client-specific configuration file locations and formats differ. The MCP client launches the process and communicates over stdin/stdout; running the binary in a terminal waits for protocol input and does not open a window or network port. Rust, Node.js, the desktop app, and a target-side daemon are not needed to run this archive.

Restart the MCP client, confirm that it discovers eight tools, then connect using `session_connect`. Call `operations_list` before choosing operations. See [the MCP reference](mcp.md) for request shapes and limits. Sessions belong to that MCP process and end when it exits; desktop credentials and sessions are not shared.

### Verify an SSH host before connecting

Obtain the fingerprint through a trusted device console or from its administrator. For an OpenSSH Ed25519 host key, run **on the target**:

```sh
ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub -E sha256
```

The `-l` and `-E sha256` options print a SHA-256 fingerprint; see [OpenSSH ssh-keygen](https://man.openbsd.org/ssh-keygen). Use the fingerprint of the host key actually offered by the server. A network-only `ssh-keyscan` result does not independently establish the host's identity. Pass the verified `SHA256:...` value to MCP:

```json
{
  "type": "ssh",
  "host": "192.0.2.10",
  "port": 22,
  "username": "device-user",
  "auth": "agent",
  "fingerprint": "SHA256:REPLACE_WITH_VERIFIED_FINGERPRINT"
}
```

Agent authentication uses the SSH agent available to the MCP process. Password/key authentication is also supported; supply secrets at connection time rather than embedding them in this launch configuration. A mismatched fingerprint is rejected before authentication. Target-side requirements are documented in [README](../README.md#target-support).

## Desktop application

Extract the desktop ZIP and move `Shell Projection.app` into `~/Applications` or `/Applications`. Open it, select **Connect Device**, and choose SSH or Serial. Local Mac tools are under **System Settings → Advanced**.

The current artifacts are not Developer ID signed or notarized. macOS may require its standard confirmation flow for a downloaded application. See [Apple's guidance for opening apps](https://support.apple.com/en-us/102445); do not disable Gatekeeper globally. Organizations requiring notarized software should use their approved internal signing/distribution process.

Serial connections open the terminal for login. After reaching the target shell, select **Logged in, enable Serial GUI**. MCP Serial access instead requires an already authenticated shell; it does not conduct an interactive login.

## Build from source

For MCP only, use Rust 1.95 through rustup and the platform's compiler toolchain:

```sh
cargo build --locked --release -p shell-projection-mcp
```

This does not build Tauri or the frontend and does not require npm. On Ubuntu, install `build-essential`, `pkg-config`, `perl`, and `libudev-dev` first. The core uses vendored OpenSSL. The local driver currently targets macOS; a Linux MCP host should connect to SSH targets rather than request a local Mac session.

For the desktop on macOS, install Xcode Command Line Tools, Rust, and Node.js 22, then:

```sh
npm ci
npm run package -- -- --locked
```

Build both distribution archives with `npm run package:release`. See [the release procedure](releasing.md).

## Upgrade and rollback

1. Finish active file operations and save editor contents. Close the desktop and stop/restart the MCP client so no process is using the old executable.
2. Back up the desktop configuration directory while the app is closed: `~/Library/Application Support/dev.shell-projection.desktop/`. Keep the previous application/executable if rollback is needed.
3. Verify and extract the new archive. Replace only the application or MCP executable at the same installed path; keep the configuration directory.
4. Restart. Desktop connection profiles and App settings remain, but connections must be re-established. MCP clients must call `session_connect` again and use newly returned session references. Do not reuse cached session generations or blindly replay writes interrupted by the upgrade.

For rollback, stop the processes and restore the previous executable. If a future version migrates configuration incompatibly, restore its matching backup too. Check that version's release notes first. WebView website login data is managed separately from the JSON settings; copying those files does not migrate browser login state.

Uninstalling the binary or `.app` does not delete desktop settings. Remove those separately only if you intend to discard them.

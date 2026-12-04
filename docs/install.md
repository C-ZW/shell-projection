# Install and upgrade

Use this project's GitHub repository as the entry point. Download a published release for an installable application, or download/clone the source to build it yourself. Choose the standalone MCP executable if you only need agent access; the desktop is optional.

| GitHub route | Contents | Required setup |
| --- | --- | --- |
| **Releases → named desktop/MCP asset** | Built `.app` or executable | Apple Silicon Mac; no Rust, Node.js, or Docker |
| **Code → Download ZIP** or release **Source code** | Source files | Build prerequisites and commands below |
| **git clone** | Source checkout | Git, then the same build prerequisites and commands |

If there is no published release, use one of the source routes. Neither the desktop nor MCP requires a Shell Projection daemon on your target. Ordinary desktop startup needs no `.env`, database, account registration, or AI API key.

## Download a release from GitHub

The release workflow produces the following archives for **macOS Apple Silicon (arm64)**:

| Archive | Contents |
| --- | --- |
| `shell-projection-VERSION-macos-arm64.zip` | Desktop `.app`, setup documentation |
| `shell-projection-mcp-VERSION-macos-arm64.tar.gz` | Independent stdio MCP executable, API/setup documentation |
| `shell-projection-VERSION-SHA256SUMS` | SHA-256 checksums of both archives and the build manifest |
| `shell-projection-VERSION-manifest.json` | Version, source commit, architecture, and signing status |

These are package formats, not a claim that a release has already been published. Maintainers must run the GitHub Release workflow and publish its draft. Linux headless build/SSH tests run in CI, but Linux and Intel Mac release archives are not provided yet. The desktop has no Developer ID signing, notarization, or automatic updater at present.

Open the repository's **Releases** page and download the named desktop or MCP asset from the table, rather than the automatic **Source code** archive. Download the matching checksum file and manifest from the same release. Verify the complete download in one directory:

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

Restart the MCP client, confirm that it discovers seventeen tools (ten device, custom-App and file-history tools and seven HTML App catalog tools), then connect using `session_connect`. Call `operations_list` before choosing operations. See [the MCP reference](mcp.md) for request shapes and limits. Sessions belong to that MCP process and end when it exits; desktop credentials and sessions are not shared.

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

Extract the desktop ZIP and move `Shell Projection.app` into `~/Applications` or `/Applications`. Open it, select **Connect**, and choose SSH or Serial. Local Mac tools are under **Settings → Advanced**.

The current artifacts are not Developer ID signed or notarized. macOS may require its standard confirmation flow for a downloaded application. See [Apple's guidance for opening apps](https://support.apple.com/en-us/102445); do not disable Gatekeeper globally. Organizations requiring notarized software should use their approved internal signing/distribution process.

Serial connections open the terminal for login. After reaching the target shell, select **Logged In — Enable Serial GUI**. MCP Serial access instead requires an already authenticated shell; it does not conduct an interactive login.

## Clone or download source from GitHub

For the desktop, use macOS. Install these prerequisites first:

- Xcode Command Line Tools: run `xcode-select --install` and finish its installer. This also supplies Git.
- Rust through rustup; the repository's `rust-toolchain.toml` selects Rust 1.95.
- Node.js 22 or later with npm.

Clone the repository:

```sh
git clone https://github.com/C-ZW/shell-projection.git shell-projection
cd shell-projection
```

Alternatively, choose **Code → Download ZIP**, extract it, and open Terminal in the extracted directory containing `package.json` and `Cargo.toml`. The remaining commands are identical for both routes.

### Launch the desktop from source

```sh
npm ci
npm start
```

`npm start` launches the development application; keep the terminal running. First launch compiles Rust dependencies. Docker is not needed to start or build the application; it is used only by Docker integration tests.

To make a standalone desktop application:

```sh
npm run package -- -- --locked
```

Move `target/release/bundle/macos/Shell Projection.app` into Applications. See the desktop section above for first-launch and device connection steps.

### Build only the MCP server

From the same source directory, with Rust 1.95 and the platform compiler toolchain installed:

```sh
cargo build --locked --release -p shell-projection-mcp
```

The executable is `target/release/shell-projection-mcp`. Put its absolute path in the MCP client configuration shown above, or copy it to a stable location first. This build does not need npm or the desktop application.

On Ubuntu, install `build-essential`, `pkg-config`, `perl`, and `libudev-dev` first. The core uses vendored OpenSSL. The local driver currently targets macOS; a Linux MCP host should connect to SSH targets: `session_connect {"type":"local"}` is refused outside macOS with the same message as the desktop app ("本機 driver 目前支援 macOS"). Linux desktop and Linux distribution archives are not part of the current release scope.

Maintainers on macOS Apple Silicon can build both distribution archives with `npm run package:release`. See [the release procedure](releasing.md).

### First connection and later updates

For a local trial, open **Settings → Advanced → Open local Mac tools**. For SSH, prepare the host, port, username, authentication credentials and verified host fingerprint. For Serial, prepare the port and baud rate, then log in to the device shell. No project `.env` file is needed for these connection settings.

External text editing on macOS uses the default text editor through `open -t`; no CLI editor installation or environment variable is required. Select **Open With → Default Local Editor (Copy Remote Files First)** from a file. Remote copies are stored under the desktop configuration directory in `external-editor/`, with private permissions. Save in the external editor, then explicitly write back from the copy list. Restarting retains the copies but invalidates their old device-session binding; reopen the source and merge retained edits before writing. Local files open directly.

When updating a clone, stop the running application, preserve your own source changes, update to the desired revision, then rerun `npm ci` and launch or rebuild. When using a source ZIP, extract the new version into a fresh directory and repeat the commands. Application settings live outside the source folder; see the backup steps below.

## Upgrade and rollback

1. Finish active file operations and save editor contents. Write back or separately preserve any external editing copies. Close the desktop and stop/restart the MCP client so no process is using the old executable.
2. Back up the desktop configuration directory while the app is closed: `~/Library/Application Support/dev.shell-projection.desktop/`. Keep the previous application/executable if rollback is needed.
3. Verify and extract the new archive. Replace only the application or MCP executable at the same installed path; keep the configuration directory.
4. Restart. Desktop connection profiles and App settings remain, but connections must be re-established. MCP clients must call `session_connect` again and use newly returned session references. Do not reuse cached session generations or blindly replay writes interrupted by the upgrade.

For rollback, stop the processes and restore the previous executable. If a future version migrates configuration incompatibly, restore its matching backup too. Check that version's release notes first. WebView website login data is managed separately from the JSON settings; copying those files does not migrate browser login state.

Uninstalling the binary or `.app` does not delete desktop settings. The configuration directory also contains retained external editing copies. Remove it separately only if you intend to discard those files and settings.

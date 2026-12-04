# CI and release procedure

## GitHub-hosted CI

[CI](../.github/workflows/ci.yml) runs on pull requests, pushes to `main`/`master`, manual dispatch, and as a reusable prerequisite of Release. All jobs use fresh **GitHub-hosted** runners. No developer computer, self-hosted runner, private SSH endpoint, test password secret, physical board, or Serial adapter is required.

| Job | Runner | Checks |
| --- | --- | --- |
| macOS desktop and MCP | `macos-15` (arm64) | Version consistency, JS syntax, rustfmt, strict workspace Clippy, Rust tests, native WebView UI/restart tests, the same UI scenarios through the web server in headless Chrome (`npm run test:web`, using the Chrome installed on the runner), standalone MCP protocol/local operations |
| Linux headless core and SSH | `ubuntu-24.04` | CLI-only core, MCP, service and web crates: lint, tests (the web crate with the built UI embedded) and the MCP release build; Docker OpenSSH/BusyBox driver tests; a GUI-free MCP client task, file transfer, forced socket loss, direct reconnect, and stale-session rejection |

The Linux job installs CLI build dependencies only; it does not build Tauri or need a display server. Docker fixtures are created in that job, publish random loopback ports, mount no host directories, use disposable test-only credentials, and are removed afterward. macOS does not need Docker or a connection to the Linux job. The existing multi-device desktop/Docker suite remains available as `npm run test:devices` on a Mac with Docker, but is not a dependency of hosted CI.

Workflow job permissions default to read-only repository access. Actions are pinned to commit SHAs. No `pull_request_target` or secret-dependent test paths are used. JSON test reports are uploaded even after test failure when available. Configure branch protection to require both CI job names after the first successful GitHub run; repository settings cannot be enforced by these YAML files alone.

Runner choices follow [GitHub's hosted-runner reference](https://docs.github.com/en/actions/reference/runners/github-hosted-runners). macOS arm64 runners do not support nested virtualization, so the Docker tests deliberately live on Linux.

## Prepare a release

1. Update the shared version in `Cargo.toml`, `package.json`, `package-lock.json`, and `src-tauri/tauri.conf.json`; update the workspace packages in `Cargo.lock` through Cargo. `node scripts/check-version.cjs` checks all package/config versions, including the workspace entries in Cargo.lock.
2. Update [release-notes.md](release-notes.md), including behavior changes, migrations and known limitations. Do not claim untested platform support.
3. Commit the intended source and obtain passing CI. Confirm that the MIT LICENSE is included in both archives.
4. To create a release candidate, push a matching version tag such as `v0.2.0`. The release workflow independently reruns CI on that revision before packaging. Tag and source versions must match.

Do not place signing certificates, device credentials, or personal settings in the repository. Current releases are unsigned by Developer ID and not notarized. Signing and automatic updates are not implemented.

## What Release does

[Release](../.github/workflows/release.yml) can also be dispatched manually to build downloadable workflow artifacts without creating a public release. A version tag triggers the same checks and then:

1. Builds the macOS arm64 desktop and standalone MCP executable with locked dependencies.
2. Packages separate desktop ZIP and MCP tar.gz archives, installation/API documentation, a build manifest, and SHA-256 checksums under `dist/releases/`.
3. Runs the MCP integration suite against the packaged release executable and verifies archive checksums.
4. Uploads workflow artifacts and creates a **draft** GitHub Release. Only the packaging job has `contents: write`; its built-in `GITHUB_TOKEN` is used for the draft. No personal access token is needed.

Review the draft, download/check the archives, and publish it through GitHub when ready. The workflow never publishes a release automatically. A rerun against an existing draft/tag fails instead of silently replacing previously uploaded assets; delete the draft intentionally before retrying, or use a new version as appropriate.

## Local packaging for maintainers

Local execution is optional and is not used by hosted CI:

```sh
npm ci
npm run package:release
```

On macOS Apple Silicon this builds both binaries, validates architecture and bundle version, and creates the archives. `node scripts/package-release.cjs --skip-build` only repackages existing binaries for local inspection; its manifest records `rebuilt: false`. Do not use that option for tagged releases. Archives contain no personal settings or SSH credentials.

The release package is currently macOS arm64 only. Linux MCP receives build/SSH coverage in CI, but Linux distribution compatibility and macOS Intel packaging need separate validation before adding release assets. Physical target acceptance is described in [testing.md](testing.md).

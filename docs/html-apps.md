# Agent-authored personal HTML Apps

An agent can use Shell Projection MCP to discover devices, read sample data, author arbitrary HTML/CSS/JavaScript, and install a persistent desktop App. App code uses the runtime bridge to read fresh information and perform operations after the agent exits. Layout is ordinary HTML/CSS, not a dedicated layout language.

## Agent workflow

1. Call `app_schema` for the source format, runtime API and example.
2. Connect only the machines the user specifies using `session_connect`; discover their operations with `operations_list` and inspect data using `device_read`.
3. Call `app_validate` with `{definition}`. Validation checks structure, aliases and size, not JavaScript syntax or visual correctness.
4. Call `app_install` with `{definition, bindings}`. Installation stores source without executing it. The App appears in the running desktop's library and desktop shortcuts within approximately three seconds.
5. Use `app_list`, `app_get`, `app_update` and `app_remove` to manage Apps. Updates and removal require the exact current revision. `app_update` replaces the entire definition and binding map; use `app_get` first to preserve existing bindings.

The desktop and MCP share `html-apps.json` in the desktop application-data directory (on macOS `~/Library/Application Support/dev.shell-projection.desktop/`; elsewhere `$XDG_DATA_HOME/dev.shell-projection.desktop/` or `~/.local/share/dev.shell-projection.desktop/`, see [web front end](web.md#data-directory-and-the-front-end-lock)). Set `SHELL_PROJECTION_APP_DIR` to the same absolute directory for both processes to use an alternate catalog. The catalog uses an OS file lock for cross-process mutations and atomic file replacement. An open App is unloaded when its revision changes; reopen or reload it to execute the new code.

## Source format

```json
{
  "definition": {
    "name": "Device dashboard",
    "targets": {"near": "Local information", "far": "Remote information"},
    "html": "<button id='refresh'>Refresh</button><pre id='result'>Connect sources above</pre>",
    "css": "body { font: 14px system-ui; padding: 24px; } pre { white-space: pre-wrap; }",
    "javascript": "async function refresh(){try{const s=await shellProjection.session('far');const info=await shellProjection.read(s,'system.info',null);document.getElementById('result').textContent=JSON.stringify(info,null,2)}catch(e){document.getElementById('result').textContent=e.message}} document.getElementById('refresh').onclick=refresh; shellProjection.onDevicesChanged(refresh); refresh();"
  },
  "bindings": {}
}
```

`html` contains body markup; `css` and `javascript` are source strings. JavaScript runs after the body is parsed. Inline assets can use data URLs. External scripts, relative asset files and network access are not provided in this first version. Maximum combined source size is 512 KiB, with up to 16 target aliases and 64 installed Apps. Exported JSON with the shape above can also be imported using **Custom Apps → Import HTML App JSON**. Import installs the source only: any `bindings` in the file are ignored, so a file cannot choose which machines the App may operate. After importing, select a device for each target in the App's toolbar; that binds it. Source is trusted personal code; review code obtained from elsewhere before opening it.

## Explicit device bindings

Each binding maps a declared alias to a connection profile, for example `{ "far": { "type": "ssh", "host": "192.168.1.100", "port": 22, "username": "developer", "auth": "password" } }`. Local information requires the explicit profile `{ "type": "local" }`. An empty map creates no default machine. Passwords, passphrases, fingerprints and session generations are not persisted in bindings; the profile's stable endpoint ID is computed by the backend.

MCP and desktop sessions remain independent. Opening an App does not connect any device. Use the App's source toolbar to select a saved device or open a connection; a saved binding supplied by the agent can be connected there even if it is not yet in the desktop's connection list. SSH passwords and first-use fingerprint confirmation are handled by the desktop's normal connection flow. New connections become selectable after reloading the App. Saved bindings survive desktop restart, while actual sessions must be established again.

## JavaScript bridge

```js
const session = await shellProjection.session('far'); // {id, generation}
const catalog = await shellProjection.operations(session);
const file = await shellProjection.read(session, 'files.read', '/home/user/device.conf');
await shellProjection.write(session, 'files.write', {
  path: file.path,
  version: file.version,
  content: 'mode=verified\n'
});
const verified = await shellProjection.read(session, 'files.read', file.path);
const unsubscribe = shellProjection.onDevicesChanged(() => refresh());
```

Read and write calls use the existing operation catalog and return its data directly. An App can read from one explicit session and write to another. Preserve the same session between a read and its versioned write. Errors expose `code` and `message`; after `STALE_SESSION`, obtain a new session and fresh data before deciding whether to perform another write. The bridge never reconnects or replays operations automatically. Command execution is available through `write(session, 'programs.run', input)` according to the published schema. File-transfer jobs and interactive terminal streaming are not exposed by this initial bridge.

Apps run in sandboxed iframes served by an App-only local protocol. They cannot access the parent DOM, Tauri IPC or another App's state. Each frame establishes its own MessagePort bridge; the backend checks App revision, bound device identity, generation, operation source and capability. These checks do not make user-authored shell commands read-only or constrain all paths a connected account can access.

Close unloads the frame and its timers. Reopening runs the source again. Minimized Apps remain alive, so authors should choose sensible polling intervals. Desktop restart restores the installed source and binding settings, not previous output or JavaScript state.

## Verification

`npm run test:ui` tests native HTML/CSS execution, actual bridge reads, frame isolation, source separation, close and process restart. `npm run test:mcp` tests the management tools. Core tests cover revision conflicts, credential removal and corrupt-catalog preservation.

`npm run test:html:agent` is an opt-in macOS evaluation using the locally authenticated Codex CLI and disposable Docker SSH. It consumes model quota. A real agent discovers the format and authors a two-source App through MCP. The runner changes both source values after the agent exits, starts the actual desktop, verifies rendered values and Refresh behavior, tests stale sessions, then repeats with fresh data after a process restart. No user catalog or device is used. Reports and the generated source are written under `artifacts/`; fixture containers and temporary directories are cleaned up. This is a focused acceptance scenario, not a guarantee that every generated JavaScript program is correct.

# Desktop guide

Usage details for the desktop application. The overview is in the [README](../README.md); file history is in [history.md](history.md), the serial console log in [console-log.md](console-log.md), custom apps in [custom-apps.md](custom-apps.md), and HTML apps in [html-apps.md](html-apps.md). The same UI is also available in a browser tab through a local web server; see [web.md](web.md) for how it differs.

The desktop app is a front end over the shared backend crate `crates/service`, which the web server uses too. The desktop adds the native parts: IPC, dialogs, the menu, web-app windows and the exit confirmation. Both front ends share one data directory (see [Configuration and migration](#configuration-and-migration)), so they cannot run at the same time.

## Devices and windows

Saved SSH and serial devices appear as app entries on the desktop. Local Mac tools live under **Settings → Advanced** and do not appear as device shortcuts, including when a transfer opens a local session in the background. The normal connection dialog starts without a selected device or connection type and offers SSH/serial only. Open an entry to connect or focus its file manager. Password-based SSH connections prompt for credentials when offline; opening an already connected device reuses its session. Connections are established on demand after restarting the application.

Each device has its own file-manager, editor, command, process, and terminal windows on the shared desktop. Window titles identify the device; SSH titles include the port. Use **Device Menu** inside a device window to open another tool for that same device. The bottom switcher shows only open windows, including minimized windows, with device labels; it is hidden when no windows are open. Open settings and app managers from the top-left system menu. Changing focus never redirects a request already issued by another window.

| Action | Behavior |
| --- | --- |
| Open a device again | Restore its existing file-manager window and reuse the connection |
| Minimize a tool | Keep the tool state and connection |
| Close a tool | Close the window while keeping the connection; an unsaved editor prompts first |
| Disconnect from a device window | Disconnect only that device; retain editor text and mark snapshots offline |
| Reconnect | Keep windows bound to the same profile and reject requests from the previous session |
| Quit the main desktop | Close every device connection after the exit confirmation and settings flush |

File history and snapshots: the file writes, creations, removals and renames made in the desktop are recorded on the PC. Directories, symbolic links, permission changes, program runs and the content a transfer writes are not (see [file history](history.md)). In the editor or the file manager, choose **History** to see a file's versions (time, operation, size, before/after), compare one with the device content, and restore it after a confirmation. In the file manager's **History** window, the *Deleted files* filter lists files that were removed so they can be brought back. **Device Menu → Snapshots** creates a snapshot of a folder, compares it with the device (added, removed and changed files), and restores the files you tick. History is readable while the device is offline; comparing and restoring need a connection. Turn **Record file history** off in either window to stop recording (restores need recording on so they stay undoable). See [file history](history.md).

Choose **Settings → Interface language** for English or 繁體中文. Switching closes tool windows and reloads the desktop while device connections and background file jobs continue. Save open edits first; switching is blocked while edits are unsaved or an interactive operation is pending. Language is remembered in the desktop WebView’s local storage. User-authored app content, file contents, device names, and command output are not translated. See [language behavior](localization.md).

Tool windows can be dragged, resized, minimized, maximized, and closed. Double-click a title bar to toggle maximization. Each device currently supports one window per tool, with multiple document tabs in its editor. Web apps and custom apps share the same desktop.

| Shortcut | Action |
| --- | --- |
| F11 | Show the desktop or restore tool windows |
| Cmd/Ctrl + backtick | Switch tool windows |
| Cmd/Ctrl + W | Close the active tool window |
| Cmd/Ctrl + M | Minimize the active tool window |
| Cmd/Ctrl + S in a device editor | Save that device's current file |
| Enter on a file entry | Open the entry |

Native web-app windows use the operating system's window controls and are not managed by F11 or tool-window switching. Every device request from the desktop carries its device's profile ID and session generation.

## Files, search, and transfers

Select a file with a click, extend the selection with Cmd/Ctrl-click or Shift-click, and use Cmd/Ctrl+A to select all visible entries. Cmd/Ctrl+C, X, and V copy, cut, and paste files between Shell Projection device windows. File clipboard entries retain their original device and session generation; they are not retargeted after reconnection. The file clipboard is internal to Shell Projection, separate from the operating system's text clipboard.

Use the toolbar or context menu to create files/folders, rename, delete, inspect metadata, and edit octal permissions. The file list supports hidden entries, filtering, and sorting by name, type, size, or modification time. Metadata sorting reads additional information from the target. Batch deletion reports partial progress; directories must be empty.

Use Upload or Upload Folder to select PC content, Download to choose a PC destination folder, or copy/paste between connected devices. Paste, upload, and folder search use the last successfully opened directory, even if the address field contains an unsubmitted edit. The transfer dialog displays the destination device and path. Transfers run in the file-jobs window with progress, cancellation, and retry controls. Closing that window does not cancel its jobs. Same-name policies are rename, skip, or overwrite ordinary files; existing directories are not merged or overwritten. Selected items that share a name are refused unless rename is chosen, and pasting into a source's own folder (except with rename, which makes a renamed copy) or a folder inside it is refused even through a symbolic link. Copies keep the mode; setuid (setgid on a file) is kept only when the copy's owner (group) is the source's, otherwise it is dropped (the job snapshot lists it in `warnings`, and the file-jobs window shows it). A move keeps its source when the device did not apply the intended mode. Data is transferred in chunks, staged, and verified before committing; while a file is verified, the file-jobs window shows how much of it has been re-read. Cut removes source entries only after verification. Completed destinations remain after partial failures; source deletion is not a transaction. Retrying a move whose copy was already written does not copy it again: it removes the source only if it still matches the written copy.

Search starts from the file manager's current folder in its own session and displays a folder-like result list. Choose filename or literal content search, with optional subfolders. The target executes `find`/`grep`; no global index, cross-device search, or extra target service is used. Searching never follows symlink directories, and double-clicking a symlink in the file list does not open it as a folder; a path typed into the address field is listed with `cd`, which does follow links. The current search timeout is 30 seconds; cancellation discards a pending command's result when it returns. See [API limits and semantics](api.md).

Each device editor has independent document tabs. Search/replace and undo/redo operate on the current document; unsaved buffers remain when switching tabs. Save As creates another file or asks before overwriting an existing text file. The editor becomes read-only during pending editor operations, including Reload and Save As, and restores editing after completion, cancellation, or failure. Open With offers the built-in text editor, the Mac’s default text editor, download, program launcher, or terminal; an extension association can be saved as the default. The program launcher prepares a command for review. Terminal opening prepares a quoted executable path and waits for Enter; it does not translate arbitrary GUI programs into a local GUI.

Use **Open With → Default Local Editor (Copy Remote Files First)** to edit with a native Mac app (`open -t`; no additional configuration). Local files open directly. Remote text files are copied into a private folder on the Mac. Save in the external editor, then select **Write back to device** in **External editing copies**. Writes check the original content version and verify the result. Conflicts retain the local copy for manual merging; there is no automatic synchronization. Copies remain available after restarting, but an old session cannot write back: open a new copy from the reconnected device and merge your changes. Removing a record keeps its local file. The external-editor flow accepts UTF-8 text up to 1 MiB and is currently macOS-only. The built-in editor remains available without external apps.

Window positions/sizes and file associations are saved on the PC. Unsupported operations display a feature-unavailable prompt using the session's capability declaration, with a backend check as well.

## Web apps

1. Open the web-app library from the top-left system menu and select the add action.
2. Enter a URL and an optional name. The hostname is used when the name is empty; URLs without a scheme default to HTTPS.
3. Launch the entry from the desktop or web-app library to open it in a native WebView window. Launching it again restores the existing window.

The library supports search, editing, removal, navigation to the app's home URL, and closing windows. Close an app's window before editing or removing its entry. The native web menu provides back, forward, reload, and home actions. Links that request a new tab navigate within the existing app window.

Web apps do not require a target connection. They use the computer's network and system WebView; SSH tunneling is not automatic. Entries survive restarts, but websites are not automatically reopened. This feature integrates websites inside Shell Projection; it does not export a separate `.app` bundle for each website.

Website login data is managed by the system WebView and is separate from Safari's data. Web apps use the same default WebView data store, so same-origin sites can share login state. Session lifetime depends on the website. Removing an entry does not clear website data.

Sites that require additional login popups, custom URL schemes, browser extensions, or a supported standalone browser may not complete every flow. A download manager is not currently provided.

## Configuration and migration

Settings are stored on the computer in Tauri's application-data directory. On macOS:

```text
~/Library/Application Support/dev.shell-projection.desktop/
```

| File | Contents |
| --- | --- |
| `connections.json` | Connection profiles and trusted host fingerprints |
| `web-apps.json` | Web-app names and URLs |
| `custom-apps.json` | Custom-app definitions |
| `app-state.json` | Per-app target bindings, ordinary form values, and refresh preferences |
| `desktop-settings.json` | Window geometry, file-extension associations, and the history and console-log switches |
| `html-apps.json` | HTML App catalog |
| `front-end.lock` | Held while a Shell Projection front end uses this directory; records which one (and its process ID) |

Only one front end uses a data directory at a time. The desktop app takes the lock when it starts; the web server (`npm run web`, see [web.md](web.md)) takes the same lock on the same directory. While one runs, starting the other on that directory shows a message naming the one that is running (the desktop app or the web server, with its process ID), and the second one exits without reading or writing the profile. Quit the desktop app before starting the web server, and the other way round. The lock is released when the application exits, including after a crash. The MCP server does not take this lock; it shares only the history store, which it locks per device.

To migrate custom apps together with their preferences, close the application and copy `custom-apps.json`, `app-state.json`, and `connections.json` together. Copy `web-apps.json` to move website entries and `desktop-settings.json` to move window geometry and file associations as well. These files may contain private paths and form values; keep backups private.

Exporting an individual custom app includes its definition only. Importing it creates a new app identity and does not transfer private runtime preferences. A local target always refers to the computer running Shell Projection. Connection profiles may also contain machine-specific paths, such as a private-key path, that need updating after migration.

SSH passwords, private-key contents, and passphrases are not stored. WebView cookies and login data are managed separately and are not included in these JSON files. Older Electron settings are not imported automatically. There is no one-click backup or migration workflow yet.

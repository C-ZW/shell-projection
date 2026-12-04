(async () => {
  const frontendErrors = [];
  window.addEventListener('error', event => frontendErrors.push(event.message));
  window.addEventListener('unhandledrejection', event => frontendErrors.push(String(event.reason?.stack || event.reason)));

  const wait = async (predicate, label) => { window.__smokeStep?.(label); const end = Date.now() + 20000; while (Date.now() < end) { if (await predicate()) return; await new Promise(r => setTimeout(r, 40)); } throw new Error(`Timed out: ${label}`); };
  const check = (value, message) => { if (!value) throw new Error(message); };
  const set = (id, value) => { const node = document.querySelector(id); node.value = value; node.dispatchEvent(new Event('input', { bubbles: true })); };
  const type = (node, value) => { node.value = value; node.dispatchEvent(new Event('input', { bubbles: true })); };
  const click = selector => document.querySelector(selector).click();
  const launch = view => { click('#system-menu-button'); click(`#system-menu [data-view="${view}"]`); };
  const shortcut = selector => document.querySelector(selector).dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
  const localEntry = () => deviceApps.entries.find(entry => entry.profile.type === 'local' && entry.state === 'connected');
  // The browser front end opens a web app as a browser tab: there is no native window to track, show in the Dock or close.
  const web = window.__smokeFrontend === 'web';
  try {
    await wait(() => window.projection && typeof openDevice === 'function' && document.querySelector('#view-settings .window-titlebar'), 'frontend');
    const api = window.projection;
    check(uiLocale() === 'zh-TW', 'isolated UI profile starts in Traditional Chinese');
    await wait(() => typeof window.htmlSmoke === 'function', 'HTML runtime smoke');
    check(document.querySelector('.dock').hidden && !document.querySelector('#window-dock button'), 'empty Dock starts hidden');
    await window.htmlSmoke(false);
    check(document.querySelector('.dock').hidden, 'Dock hides after last HTML window closes');
    click('#connect-button');
    check(!document.querySelector('#connect-form [name="type"]:checked'), 'new connection has no initial device type');
    check(document.querySelector('#ssh-fields').hidden && document.querySelector('#serial-fields').hidden, 'connection fields wait for device type');
    check(document.querySelector('#submit-connect').disabled, 'connection requires an explicit device type');
    click('#close-connect');
    launch('webapps'); click('#add-webapp');
    set('#webapp-url', window.__smokeWebUrl); set('#webapp-name', '測試網頁應用');
    document.querySelector('#webapp-form').requestSubmit();
    await wait(() => document.querySelector('#webapp-shortcuts button'), 'web app shortcut without target');
    const webApp = (await api['webapps-list']())[0];
    check(webApp.name === '測試網頁應用', 'web app metadata');
    if (web) {
      // window.open must run synchronously inside the user's click (user activation), with the saved address and no opener.
      const opened = [], open = window.open;
      window.open = (...args) => { opened.push(args); return open.apply(window, args); };
      try { shortcut('#webapp-shortcuts button'); } finally { window.open = open; }
      check(opened.length === 1 && opened[0][0] === new URL(webApp.url).href && webApp.url === window.__smokeWebUrl && opened[0][1] === '_blank' && opened[0][2] === 'noopener,noreferrer', `web app opens as a tab inside the click: ${JSON.stringify(opened)}`);
      await wait(() => !state.busy, 'web app open settles');
      check(!(await api['webapps-list']())[0].running && !document.querySelector(`#window-dock [data-view="webapp-${webApp.id}"]`), 'a browser tab is not tracked as a running window');
      window.open = (...args) => { opened.push(args); return null; };
      try { await api['webapps-open']({ id: webApp.id }); } finally { window.open = open; }
      check(opened.length === 2 && opened[1][0] === opened[0][0], 'web app opens again from the command');
      let refused = null; try { await api['webapps-open']({ id: 'missing-web-app' }); } catch (error) { refused = error; }
      check(refused?.message === '找不到網頁應用', `unknown web app is refused: ${refused?.message}`);
    } else {
    shortcut('#webapp-shortcuts button');
    await wait(async () => (await api['webapps-list']())[0]?.running, 'independent native webview');
    await wait(() => document.querySelector(`#window-dock [data-view="webapp-${webApp.id}"]`), 'running native webview enters Dock');
    await api['webapps-open']({ id: webApp.id });
    }
    // Connect this Mac the way a user does (Settings > Advanced > Open local Mac tools) while a
    // custom App draft is unsaved: a draft must not block connecting a device.
    await api['custom-dirty'](true);
    launch('settings'); document.querySelector('#advanced-settings').open = true; click('#advanced-local-open');
    await wait(() => localEntry() && deviceApps.runtimes.get(localEntry().profile.id)?.tools.has('files'), 'local device connected from Settings');
    await api['custom-dirty'](false);
    const local = localEntry(), root = window.__smokeRoot;
    const runtime = deviceApps.runtimes.get(local.profile.id);
    const filesTool = runtime.tools.get('files');
    check(windows.windows.get(filesTool.id).open && !filesTool.node.hidden, 'Settings opens the device file manager window');
    await wait(() => filesTool.connection.textContent === '已連線', 'device window shows the connection');
    const rpc = (operation, input) => api['device-request']({ apiVersion: 1, session: { id: local.profile.id, generation: local.generation }, operation, input });
    const fileLabels = () => [...runtime.files.querySelectorAll('.device-file-name')];
    const fileLabel = name => fileLabels().find(node => node.querySelector('.file-label-text')?.textContent === name);
    const renderedNames = () => fileLabels().map(node => node.querySelector('.file-label-text')?.textContent);
    const navigate = path => { type(runtime.path, path); runtime.path.form.requestSubmit(); };
    // The file list shows exactly the directory's entries (hidden ones only on request).
    const listingDir = `${root}/listing`;
    navigate(listingDir);
    await wait(() => !runtime.pending.size && fileLabel('alpha.txt'), 'device file listing');
    check(JSON.stringify(renderedNames()) === JSON.stringify(['alpha.txt', 'beta.conf', 'nested']), `file list shows every visible entry: ${JSON.stringify(renderedNames())}`);
    const backendNames = (await rpc('files.list', listingDir)).entries.filter(entry => !entry.hidden).map(entry => entry.name).sort();
    check(JSON.stringify([...renderedNames()].sort()) === JSON.stringify(backendNames), `file list matches the device listing: ${JSON.stringify(backendNames)}`);
    check(filesTool.status.textContent.startsWith('3 個項目'), `file list count: ${filesTool.status.textContent}`);
    runtime.hiddenFiles.checked = true; runtime.hiddenFiles.dispatchEvent(new Event('change'));
    check(JSON.stringify(renderedNames()) === JSON.stringify(['.hidden-note', 'alpha.txt', 'beta.conf', 'nested']), `hidden files on request: ${JSON.stringify(renderedNames())}`);
    runtime.hiddenFiles.checked = false; runtime.hiddenFiles.dispatchEvent(new Event('change'));
    // Open, edit and save a file through the device editor window.
    navigate(root);
    await wait(() => !runtime.pending.size && fileLabel('device.conf'), 'real file listing');
    fileLabel('device.conf').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
    await wait(() => !runtime.pending.has('editor') && runtime.editorText?.value === 'mode=headless\n', 'read');
    const editorId = runtime.editorId, editorWindow = windows.windows.get(editorId), editorStatus = runtime.tools.get('editor').status;
    const path = runtime.file.path, opened = runtime.file;
    check(editorWindow.open && !editorWindow.node.hidden && path.endsWith('/device.conf'), 'double-click opens the device editor');
    check(runtime.save.disabled, 'unchanged file cannot be saved');
    type(runtime.editorText, 'mode=rust\n');
    check(runtime.dirty() && !runtime.save.disabled, 'edit enables save');
    runtime.save.click();
    await wait(() => !runtime.pending.has('editor') && editorStatus.textContent === '已寫入並驗證', 'save');
    check(!runtime.dirty() && runtime.file.content === 'mode=rust\n' && runtime.file.version !== opened.version, 'save adopts the written version');
    check((await rpc('files.read', path)).content === 'mode=rust\n', 'Rust save verification');
    // Window controls of the device editor.
    editorWindow.node.querySelector('[data-action="minimize"]').click(); check(editorWindow.node.hidden, 'minimize');
    document.querySelector(`#window-dock [data-view="${editorId}"]`).click(); check(!editorWindow.node.hidden, 'restore');
    editorWindow.node.querySelector('[data-action="maximize"]').click(); check(editorWindow.node.classList.contains('maximized'), 'maximize');
    editorWindow.node.querySelector('[data-action="maximize"]').click(); check(!editorWindow.node.classList.contains('maximized'), 'unmaximize');
    // Closing with unsaved text asks first; cancelling keeps window and text.
    type(runtime.editorText, 'unsaved\n'); editorWindow.node.querySelector('[data-action="close"]').click();
    await wait(() => document.querySelector('#action-dialog').open, 'dirty close'); click('#action-cancel');
    await wait(() => !editorWindow.closing, 'cancelled close settles');
    check(editorWindow.open && !editorWindow.node.hidden && runtime.editorText.value === 'unsaved\n' && runtime.dirty(), 'cancelled close keeps the editor and its text');
    // Another writer changes the file: saving with the version that was read is refused.
    const original = await rpc('files.read', path);
    await rpc('files.write', { path: original.path, version: original.version, content: 'external\n' });
    runtime.save.click();
    await wait(() => !runtime.pending.has('editor') && document.querySelector('#toast').textContent.includes('其他程序修改'), 'conflict');
    check(editorStatus.textContent.includes('其他程序修改') && runtime.editorText.value === 'unsaved\n' && runtime.dirty(), 'conflict keeps the local edit');
    check((await rpc('files.read', path)).content === 'external\n', 'conflict does not overwrite the other writer');
    // Run Command and Task Manager from the system menu open this device's tools.
    launch('launcher');
    const launcher = runtime.tools.get('launcher');
    check(launcher && windows.windows.get(launcher.id).open && windows.active === launcher.id, 'system menu opens the device Run Command window');
    runtime.commandCwd.value = root; runtime.commandInput.value = "printf 'Rust driver'; exit 3"; runtime.commandInput.form.requestSubmit();
    await wait(() => !runtime.pending.has('launcher') && /^Exit 3 · /.test(launcher.status.textContent), 'command');
    check(launcher.body.querySelector('pre.output').textContent === 'Rust driver', 'stdout');
    launch('processes');
    const processes = runtime.tools.get('processes');
    check(processes && windows.windows.get(processes.id).open && windows.active === processes.id, 'system menu opens the device Task Manager window');
    await wait(() => !runtime.pending.has('processes') && processes.body.querySelector('.device-file-row'), 'macOS processes');
    check(/^\d+ 個程序 · /.test(processes.status.textContent) && Number(processes.status.textContent.split(' ')[0]) === processes.body.querySelectorAll('.device-file-row').length, `process count: ${processes.status.textContent}`);
    await wait(async () => { try { return JSON.parse((await rpc('files.read', `${root}/web-fixture-result.json`)).content).nativeDenied; } catch { return false; } }, 'external webview loads and cannot access native API');
    if (web) {
      // The server has no window to close; the renderer only offers Close for a running window.
      let unsupported = null; try { await api['webapps-close']({ id: webApp.id }); } catch (error) { unsupported = error.code; }
      check(unsupported === 'UNSUPPORTED_OPERATION' && !(await api['webapps-list']())[0]?.running, 'web app close is not offered by the browser front end');
    } else {
    await api['webapps-close']({ id: webApp.id });
    await wait(async () => !(await api['webapps-list']())[0]?.running, 'close only web app');
    await wait(() => !document.querySelector(`#window-dock [data-view="webapp-${webApp.id}"]`), 'closed native webview leaves Dock');
    }
    check((await rpc('files.read', path)).content === 'external\n', 'closing web app preserves target');
    await api['webapps-save']({ id: webApp.id, name: '已改名', url: window.__smokeWebUrl });
    check((await api['webapps-list']())[0].name === '已改名', 'edit web app');
    await api['webapps-remove']({ id: webApp.id });
    await wait(() => !document.querySelector('#webapp-shortcuts button'), 'remove shortcut');
    // Build and run a custom App through the same controls the user operates.
    launch('customapps'); click('#custom-create');
    await wait(() => document.querySelector('#custom-preview-body [data-field="path"]'), 'custom app preview');
    const customDef = JSON.parse(document.querySelector('#custom-json').value);
    customDef.name = '原生日誌測試'; customDef.inputs[0].default = `${root}/device.conf`;
    customDef.inputs.push({ id: 'access_token', label: 'Sensitive input', kind: 'password', default: '', required: false });
    customDef.refresh_seconds = 0; customDef.read_on_open = false;
    set('#custom-json', JSON.stringify(customDef, null, 2)); click('#custom-preview');
    await wait(() => document.querySelector('#custom-preview-body [data-target="device"] option[value="local"]'), 'custom target selector');
    const previewTarget = document.querySelector('#custom-preview-body [data-target="device"]'); previewTarget.value = 'local'; previewTarget.dispatchEvent(new Event('change'));
    await wait(() => !previewTarget.disabled && previewTarget.value === 'local', 'target selection');
    click('#custom-preview-body [data-custom-read]');
    await wait(() => document.querySelector('#custom-preview-body .custom-output')?.textContent === 'external\n', 'preview executes Mac log driver');
    click('#custom-save'); await wait(() => document.querySelector('#custom-shortcuts button'), 'custom app installed');
    const installed = (await api['custom-list']())[0];
    check(installed.definition.name === '原生日誌測試', 'custom app persisted');
    shortcut('#custom-shortcuts button');
    const appSelector = `#view-custom-${installed.id}`;
    await wait(() => document.querySelector(`${appSelector} [data-target="device"] option[value="local"]`), 'custom runtime');
    const appTarget = document.querySelector(`${appSelector} [data-target="device"]`); appTarget.value = 'local'; appTarget.dispatchEvent(new Event('change'));
    click(`${appSelector} [data-custom-read]`);
    await wait(() => document.querySelector(`${appSelector} .custom-output`)?.textContent === 'external\n', 'installed custom app reads');
    click(`${appSelector} [data-action="minimize"]`); check(document.querySelector(appSelector).hidden, 'custom minimize'); click(`#window-dock [data-view="custom-${installed.id}"]`); check(!document.querySelector(appSelector).hidden, 'custom restore');
    // Use separate named sources, with a write button and refresh-after-write.
    const notesDef = JSON.parse(JSON.stringify(customDef));
    notesDef.name = '筆記測試'; notesDef.targets = { reader: 'Read target', writer: 'Write target' };
    notesDef.inputs = [{ id: 'path', label: 'Path', kind: 'text', default: `${root}/notes.txt`, required: true }, { id: 'text', label: 'Text', kind: 'textarea', default: "hello ' $(printf no)\n世界", required: true }];
    notesDef.implementation = { read: { notes: { target: 'reader', program: 'cat', args: ['{{path}}'], parser: 'text' } }, write: { append: { target: 'writer', program: 'sh', args: ['-c', 'printf \"%s\" \"$2\" > \"$1\"', 'app', '{{path}}', '{{text}}'], parser: 'text' } } };
    notesDef.views = [{ label: 'Notes', kind: 'output', source: 'notes' }]; notesDef.actions = [{ id: 'append', label: 'Write note', operation: 'append', refresh: ['notes'] }];
    const notes = await api['custom-save']({ definition: notesDef });
    await wait(() => document.querySelector(`#custom-shortcuts [data-view="custom-${notes.id}"]`), 'second app installed'); shortcut(`#custom-shortcuts [data-view="custom-${notes.id}"]`);
    const notesSelector = `#view-custom-${notes.id}`;
    await wait(() => document.querySelector(`${notesSelector} [data-target="reader"] option[value="local"]`), 'notes targets');
    for (const id of ['reader', 'writer']) { const node = document.querySelector(`${notesSelector} [data-target="${id}"]`); node.value = 'local'; node.dispatchEvent(new Event('change')); }
    click(`${notesSelector} [data-custom-action="append"]`);
    await wait(() => document.querySelector(`${notesSelector} [data-source="notes"] .custom-output`)?.textContent === notesDef.inputs[1].default, 'custom write and refresh preserve arguments');
    // A source bound to the connected device profile is routed by that device's session.
    const context = await api['custom-context']();
    check(context.sessions[local.profile.id] === local.generation, 'custom apps see the device session');
    const call = { id: notes.id, revision: notes.revision, operation: 'notes', parameters: {}, bindings: { reader: local.profile.id, writer: 'local' }, generations: context.sessions };
    check((await api['custom-read'](call)).result.stdout === notesDef.inputs[1].default, 'connected target binding');
    await api['device-disconnect']({ id: local.profile.id, generation: local.generation });
    await wait(() => filesTool.connection.textContent === '未連線', 'device window shows the disconnect');
    let staleRejected = false; try { await api['custom-read'](call); } catch { staleRejected = true; } check(staleRejected, 'stale connection rejected');
    check((await api['custom-read']({ ...call, bindings: { reader: 'local', writer: 'local' } })).result.stdout === notesDef.inputs[1].default, 'explicit local target survives disconnect');
    set(`${appSelector} [data-field="path"]`, `${root}/persist.log`);
    set(`${appSelector} [data-field="lines"]`, '17');
    set(`${appSelector} [data-field="access_token"]`, 'secret-must-not-persist');
    set(`${appSelector} [data-custom-interval]`, '11');
    const auto = document.querySelector(`${appSelector} [data-custom-auto]`); auto.checked = true; auto.dispatchEvent(new Event('change'));
    const reader = document.querySelector(`${notesSelector} [data-target="reader"]`); reader.value = local.profile.id; reader.dispatchEvent(new Event('change'));
    check(reader.value === local.profile.id, 'device profile offered as a custom App target');
    const notesAuto = document.querySelector(`${notesSelector} [data-custom-auto]`); notesAuto.checked = true; notesAuto.dispatchEvent(new Event('change'));
    // Quit immediately with writes queued; the shutdown handshake must flush them.
    await window.__smokeReport({ ok: true, verify_exit_flush: true, restart_app_id: installed.id, restart_notes_id: notes.id, restart_profile_id: local.profile.id, runtime: web ? 'Web / headless Chrome' : 'Tauri / WKWebView', tests: ['local device opened from Settings', 'device file list shows exactly the directory', 'device editor read/write', 'device save version conflict', 'device Run Command exit status', 'device Task Manager processes', 'concurrent windows', 'device window minimize/restore', 'device window maximize', 'device editor dirty close', 'device disconnect', 'web app creation without target', ...(web ? ['web app opens as a browser tab inside the click', 'web app tab loads without the projection socket'] : ['native webview loading', 'external IPC denied', 'web app lifecycle']), 'web app edit/remove', 'custom app editor and preview', 'custom app persistence and windows', 'custom app write and refresh', 'custom source target binding', 'custom stale session rejection', 'draft permits target connection'] });
  } catch (error) { await window.__smokeReport({ ok: false, error: `${error.message}\n${error.stack || ''}`, frontendErrors, locale: uiLocale(), devices: deviceApps.entries.map(entry => [entry.profile.type, entry.state]) }); }
})();

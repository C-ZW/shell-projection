'use strict';
const api = window.projection;
const $ = selector => document.querySelector(selector);
const state = { view: 'desktop', info: null, profile: null, connected: false, session: 0, listing: null, file: null, processes: [], fileRequest: 0, processRequest: 0, desktopRequest: 0, editorRequest: 0, processLoading: false, busy: 0, desktopEntries: [] };
const names = { desktop: t("桌面","Desktop"), files: t("檔案管理器","File Manager"), editor: t("文字編輯器","Text Editor"), launcher: t("執行命令","Run Command"), processes: t("工作管理員","Task Manager"), terminal: t("終端機","Terminal"), settings: t("系統設定","Settings"), webapps: t("網頁應用","Web Apps"), customapps: t("自訂 App","Custom Apps"), appbuilder: t("App 編輯器","App Builder") };
let toastTimer, term, fit, actionResolve, lastDirty = false;
function toast(message, error = false) { clearTimeout(toastTimer); $('#toast').textContent = message; $('#toast').className = error ? 'error' : ''; $('#toast').hidden = false; toastTimer = setTimeout(() => $('#toast').hidden = true, error ? 12000 : 5000); }
async function work(label, fn) { state.busy++; $('#activity').textContent = label; try { return await fn(); } catch (error) { toast(error.message, true); } finally { state.busy--; $('#activity').textContent = state.busy ? t("操作處理中…","Working…") : t("準備就緒","Ready"); } }
const join = (dir, name) => `${dir === '/' ? '' : dir}/${name}`;
const parent = value => value.replace(/\/+$/, '').replace(/\/[^/]*$/, '') || '/';
const date = value => new Date(value).toLocaleTimeString(uiLocale(), { hour12: false });
const bytes = value => value < 1024 ? `${value} B` : value < 1048576 ? `${(value / 1024).toFixed(1)} KiB` : `${(value / 1048576).toFixed(1)} MiB`;
const icon = type => ({ directory: '▱', file: '≡', link: '↗', special: '◇' })[type];
function displayFileType(type) { return ({directory:t('資料夾','Folder'),file:t('檔案','File'),link:t('符號連結','Symbolic link'),special:t('特殊檔案','Special file'),unknown:t('未知','Unknown')})[type] || type; }
function element(tag, text, className) { const el = document.createElement(tag); if (text !== undefined) el.textContent = text; if (className) el.className = className; return el; }
function button(label, action, className) { const el = element('button', label, className); el.type = 'button'; el.addEventListener('click', action); return el; }
function empty(container, message) { container.replaceChildren(element('p', message)); container.classList.add('empty-box'); }
function dirty() { return Boolean(state.file && $('#editor-content').value !== state.file.content); }
function ask(title, detail, { input, danger = false, confirm = t("確認","Confirm"), scope = t('遠端操作','Remote Operation') } = {}) {
  if (actionResolve) return Promise.resolve(null);
  $('#action-eyebrow').textContent = scope; $('#action-title').textContent = title; $('#action-detail').textContent = detail;
  $('#action-input').hidden = input === undefined; $('#action-input').value = input || '';
  $('#action-confirm').textContent = confirm; $('#action-confirm').className = danger ? 'danger' : 'primary';
  $('#action-dialog').showModal();
  if (input !== undefined) { $('#action-input').focus(); $('#action-input').select(); }
  return new Promise(resolve => actionResolve = resolve);
}
function finishAction(result) { $('#action-dialog').close(); const resolve = actionResolve; actionResolve = null; resolve?.(result); }
$('#action-form').addEventListener('submit', event => { event.preventDefault(); finishAction($('#action-input').hidden ? true : $('#action-input').value); });
$('#action-cancel').addEventListener('click', () => finishAction(null));
$('#action-dialog').addEventListener('cancel', event => { event.preventDefault(); finishAction(null); });
async function discard() { return !dirty() || await ask(t("放棄未儲存的變更？","Discard unsaved changes?"), t("目前編輯內容尚未寫回裝置。","Your edits have not been saved to the device."), { danger: true, confirm: t("放棄變更","Discard Changes") }); }
function updateEditor() {
  const changed = dirty();
  if (changed !== lastDirty) { lastDirty = changed; api['set-dirty'](changed).catch(error => toast(error.message, true)); }
  if (typeof windows !== 'undefined' && state.file) windows.setTitle('editor', `${state.file.path.split('/').pop()}${changed ? ' •' : ''}`);
  $('#editor-dirty').textContent = changed ? t("● 尚未儲存","● Unsaved") : '';
  $('#save-file').disabled = !state.connected || !state.info?.writable || !changed;
  $('#editor-state').textContent = !state.file ? t("未開啟檔案","No file open") : !state.connected ? t("連線中斷 · 本機編輯內容已保留","Disconnected · Your edits are preserved locally") : changed ? t("本機變更","Local changes") : t("已讀取遠端內容","Remote content loaded");
  $('#editor-size').textContent = `UTF-8${state.file ? ` · ${bytes(new TextEncoder().encode($('#editor-content').value).length)}` : ''}`;
}
const windows = new DesktopWindowManager({
  onFocus: view => { if (view.startsWith('device-')) { for (const runtime of deviceApps.runtimes.values()) if ([...runtime.tools.values()].some(tool => tool.id === view)) deviceApps.selected = runtime.id; } state.view = view; $('#view-title').textContent = names[view] || windows.windows.get(view)?.label || 'App'; if (view === 'terminal' && fit) requestAnimationFrame(() => fit.fit()); },
  beforeClose: async view => {
    if (view !== 'editor') return true;
    if ($('#editor-content').readOnly) { toast(t("正在儲存檔案，請稍候","Saving the file. Please wait.")); return false; }
    if (!await discard()) return false;
    state.editorRequest++;
    state.file = null; $('#editor-content').value = ''; $('#editor-content').disabled = true;
    $('#editor-reload').disabled = true; $('#editor-path').textContent = t("尚未開啟檔案","No file open");
    windows.setTitle('editor', names.editor); updateEditor(); return true;
  },
});
async function showView(view) {
  closeMenus();
  if (typeof deviceTool === 'function' && deviceTool(view)) return;
  if (view === 'desktop') { windows.showDesktop(); return; }
  windows.open(view);
  if (view === 'files' && state.connected && !state.listing) await loadFiles(state.info.home);
  if (view === 'processes' && state.connected) await loadProcesses();
  if (view === 'terminal') { ensureTerminal(); requestAnimationFrame(() => fit.fit()); }
}
document.querySelectorAll('[data-view]').forEach(el => el.addEventListener('click', () => showView(el.dataset.view)));
function closeMenus() {
  document.querySelectorAll('.popup-menu').forEach(menu => menu.hidden = true);
  $('#system-menu-button').setAttribute('aria-expanded', 'false');
}
function showMenu(menu, x, y) {
  closeMenus(); menu.hidden = false;
  menu.style.left = `${Math.max(5, Math.min(x, innerWidth - menu.offsetWidth - 8))}px`;
  menu.style.top = `${Math.max(36, Math.min(y, innerHeight - menu.offsetHeight - 8))}px`;
}
$('#system-menu-button').onclick = () => { const open = $('#system-menu').hidden; closeMenus(); $('#system-menu').hidden = !open; $('#system-menu-button').setAttribute('aria-expanded', String(open)); };
$('#menubar-windows').onclick = event => {
  const menu = $('#window-menu'); menu.replaceChildren();
  for (const [id, w] of windows.windows) if (w.open) menu.append(button(`${w.minimized ? '◇' : '✓'}  ${w.title.textContent}`, () => showView(id)));
  if (!menu.children.length) menu.append(element('p', t("沒有開啟的視窗","No open windows"), 'muted'));
  menu.append(element('hr'), button(t("顯示桌面","Show Desktop"), () => { closeMenus(); windows.showDesktop(); }));
  showMenu(menu, event.currentTarget.getBoundingClientRect().left, 37);
};
$('#menu-desktop').onclick = () => { closeMenus(); windows.showDesktop(); };
$('#menu-connect').onclick = () => { closeMenus(); openConnect(); };
document.addEventListener('pointerdown', event => { if (!event.target.closest('.popup-menu, #system-menu-button, #menubar-windows')) closeMenus(); });
document.addEventListener('keydown', event => {
  if (document.querySelector('dialog[open]')) return;
  if (event.key === 'Escape') closeMenus();
  if ((event.metaKey || event.ctrlKey) && event.key === '`') { event.preventDefault(); windows.cycle(); }
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'w' && windows.active) { event.preventDefault(); windows.close(windows.active); }
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'm' && windows.active) { event.preventDefault(); windows.minimize(windows.active); }
  if (event.key === 'F11') { event.preventDefault(); windows.showDesktop(); }
});
function tickClock() { $('#clock').textContent = new Date().toLocaleString(uiLocale(), { month: 'numeric', day: 'numeric', weekday: 'short', hour: '2-digit', minute: '2-digit', hour12: false }); }
tickClock(); setInterval(tickClock, 1000);
function selectDesktop(node) { document.querySelectorAll('.desktop-file').forEach(item => item.classList.toggle('selected', item === node)); }
function desktopAction(node, action) {
  node.addEventListener('click', () => selectDesktop(node)); node.addEventListener('dblclick', action);
  node.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); action(); } });
}
desktopAction($('#desktop-computer'), () => { const runtime = deviceApps.runtimes.get(deviceApps.selected); if (runtime) { runtime.open('files'); runtime.loadFiles('/'); } else showView('settings'); });
desktopAction($('#desktop-home'), () => { const runtime = deviceApps.runtimes.get(deviceApps.selected); if (runtime) { runtime.open('files'); runtime.loadFiles(runtime.entry.info?.home || '/'); } else openConnect(); });
for (const node of document.querySelectorAll('[data-location]')) node.onclick = () => {
  if (!state.connected) return openConnect();
  loadFiles(node.dataset.location === 'root' ? '/' : node.dataset.location === 'desktop' ? $('#desktop-path').value : state.info.home);
};
$('#desktop').addEventListener('pointerdown', event => { if (!event.target.closest('.app-window, .desktop-file')) selectDesktop(null); });
$('#desktop').addEventListener('contextmenu', event => {
  if (event.target.closest('.app-window')) return;
  event.preventDefault();
  const entry = state.desktopEntries.find(item => item.path === event.target.closest('[data-path]')?.dataset.path);
  const menu = $('#context-menu'); menu.replaceChildren();
  if (entry) {
    selectDesktop(event.target.closest('.desktop-file'));
    menu.append(button(t("開啟","Open"), () => { closeMenus(); openEntry(entry); }));
    if (entry.type === 'file') menu.append(button(t("下載…","Download…"), () => { closeMenus(); work(t("下載檔案…","Downloading files…"), () => api.download(entry.path)); }));
    menu.append(element('hr'), button(t("重新命名…","Rename…"), () => { closeMenus(); renameEntry(entry); }), button(t("刪除…","Delete…"), () => { closeMenus(); removeEntry(entry); }));
  } else {
    menu.append(button(t("新增資料夾…","New Folder…"), () => { closeMenus(); createFolder($('#desktop-path').value); }), button(t("重新整理桌面","Refresh Desktop"), () => { closeMenus(); loadDesktop(); }), element('hr'), button(t("桌面設定…","Desktop Settings…"), () => showView('settings')));
  }
  showMenu(menu, event.clientX, event.clientY);
});
function updateConnectFields() {
  const form = $('#connect-form'), type = form.elements.type.value;
  $('#ssh-fields').hidden = type !== 'ssh'; $('#serial-fields').hidden = type !== 'serial';
  $('#password-fields').hidden = form.elements.auth.value !== 'password';
  $('#key-fields').hidden = form.elements.auth.value !== 'key';
  if (form.dataset.connecting !== 'true') {
    $('#submit-connect').disabled = !type;
    $('#submit-connect').textContent = type ? t("連接裝置 ↗","Connect Device ↗") : t("先選擇連線方式","Choose a connection type");
  }
}
function openConnect(profile) {
  if (profile?.type === 'local') return openLocalTools(profile);
  const form = $('#connect-form'); form.reset(); $('#connect-error').textContent = '';
  if (profile) for (const [key, value] of Object.entries(profile)) if (form.elements.namedItem(key)) form.elements.namedItem(key).value = value;
  updateConnectFields(); $('#connection-dialog').showModal();
}
$('#connect-button').onclick = () => openConnect(); desktopAction($('#welcome-connect'), () => openConnect()); $('#add-target').onclick = () => openConnect();
$('#advanced-local-open').onclick = () => openLocalTools();
$('#close-connect').onclick = () => $('#connection-dialog').close();
$('#connect-form').onchange = updateConnectFields;
$('#choose-key').onclick = () => work(t("選擇私鑰…","Choose a private key…"), async () => { const selected = await api['choose-key'](); if (selected) $('#connect-form').elements.keyPath.value = selected; });
$('#scan-ports').onclick = () => work(t("掃描 Serial…","Scanning serial ports…"), async () => { const ports = await api['serial-ports'](); $('#serial-port-options').replaceChildren(...ports.map(port => { const opt = element('option', port.manufacturer || port.path); opt.value = port.path; return opt; })); toast(t("找到 {count} 個 Serial 裝置","Found {count} serial devices",{count:ports.length})); });
async function profiles() { const items = (await api.profiles()).filter(profile => profile.type !== 'local'); const el = $('#profiles'); el.replaceChildren(); if (!items.length) el.append(element('p', t("尚未儲存連線","No saved connections"), 'muted')); for (const item of items) { const b = button(item.label, async () => { await refreshDevices(); const entry = deviceApps.entries.find(entry => entry.profile.id === item.id); if (entry) openDevice(entry); }, 'profile'); b.title = `${item.type.toUpperCase()} · ${item.label}`; el.append(b); } }
$('#connect-form').addEventListener('submit', async event => {
  event.preventDefault();
  if (!event.target.elements.type.value) return;
  event.target.dataset.connecting = 'true';
  $('#submit-connect').disabled = true; $('#close-connect').disabled = true; $('#submit-connect').textContent = t("連線中…","Connecting…"); $('#connect-error').textContent = '';
  const values = Object.fromEntries(new FormData(event.target));
  try {
    const device = await api['device-connect'](values);
    await refreshDevices(); openDevice(device);
    $('#connection-dialog').close();
    $('#connect-form').elements.password.value = ''; $('#connect-form').elements.passphrase.value = '';
    await profiles();
  } catch (error) { $('#connect-error').textContent = error.message; }
  finally { delete event.target.dataset.connecting; $('#close-connect').disabled = false; updateConnectFields(); }
});
$('#connection-dialog').addEventListener('cancel', event => { if ($('#connect-form').dataset.connecting === 'true') event.preventDefault(); });
$('#disconnect-button').onclick = () => work(t("中斷連線…","Disconnecting…"), async () => { if (await ask(t("中斷裝置連線？","Disconnect this device?"), t("未儲存的編輯內容會保留在本機。正在執行的遠端程序可能繼續執行。","Unsaved edits will be kept locally. Remote processes may keep running."), { confirm: t("中斷連線","Disconnect") })) await api.disconnect(); });
api.subscribe('notice', message => toast(message, true));
api.subscribe('session', session => {
  state.session++;
  state.connected = session.state === 'connected';
  $('#welcome-connect').hidden = state.connected;
  $('#connection-state').className = `status${state.connected ? ' connected' : ''}`;
  $('#connection-state').replaceChildren(element('i'), document.createTextNode(state.connected ? t("已連線","Connected") : session.state === 'serial-login' ? t("等待 Serial 登入","Waiting for serial login") : t("未連線","Disconnected")));
  $('#connect-button').hidden = state.connected || session.state === 'serial-login';
  $('#disconnect-button').hidden = !state.connected && session.state !== 'serial-login';
  $('#serial-probe').hidden = session.state !== 'serial-login';
  $('#footer-dot').style.background = state.connected ? 'var(--accent)' : '#627681';
  if (session.state === 'disconnected') {
    $('#footer-target').textContent = t("已離線 · 顯示上次讀取內容","Offline · Showing the last loaded content");
    for (const selector of ['#file-timestamp', '#process-timestamp']) { $(selector).textContent = t("連線已中斷；此資料已過期","Disconnected; this data is out of date"); $(selector).classList.add('stale'); }
    $('#settings-status').textContent = t("離線","Offline"); $('#desktop-device-label').textContent = t("裝置已離線 · 檔案為上次讀取的快照","Device offline · Showing the last file snapshot");
    updateEditor(); return;
  }
  if (session.profile) state.profile = session.profile;
  if (session.state === 'serial-login') { state.info = null; state.listing = null; ensureTerminal(); term.reset(); showView('terminal'); $('#footer-target').textContent = state.profile.label; return; }
  state.info = session.info; $('#open-terminal').disabled = session.info.terminal === false; $('#terminal-help').textContent = session.info.terminal === false ? t("本機 Mac driver 請使用程式啟動器執行命令。","Use Run Command for commands on this Mac.") : t("SSH 使用獨立 PTY；Serial 在此完成登入，再切換為 GUI 模式。","SSH uses a separate PTY. For serial connections, log in here before enabling GUI mode."); state.listing = null; state.file = null; state.processes = [];
  $('#editor-content').value = ''; $('#editor-content').disabled = true; $('#editor-path').textContent = t("尚未開啟檔案","No file open"); $('#editor-reload').disabled = true;
  $('#file-path').value = session.info.home; $('#run-cwd').value = session.info.home; $('#desktop-path').value = join(session.info.home, 'Desktop');
  $('#footer-target').textContent = `${state.profile?.label || session.info.hostname} · ${session.info.type.toUpperCase()}`;
  $('#welcome-connect').hidden = true; $('#device-hostname').textContent = session.info.hostname; $('#explorer-host').textContent = session.info.hostname; $('#desktop-device-label').textContent = `${session.info.hostname} · ${session.info.os}`;
  $('#device-detail').textContent = `${session.info.user} · ${session.info.os} ${session.info.kernel} · ${session.info.arch}`;
  $('#settings-status').textContent = t("已連線","Connected");
  empty($('#file-list'), t("開啟位置以瀏覽檔案。","Open a location to browse files.")); empty($('#process-list'), t("重新整理以讀取程序。","Refresh to load processes.")); $('#file-count').textContent = ''; $('#process-count').textContent = ''; windows.setTitle('editor', names.editor); windows.setTitle('files', names.files);
  updateEditor(); loadDesktop(); if (term) term.reset();
});
async function loadDesktop() {
  if (!state.connected) return;
  const session = state.session, request = ++state.desktopRequest, target = $('#desktop-path').value;
  $('#desktop-message').textContent = t("正在讀取桌面…","Loading the desktop…");
  try {
    const result = await api.list(target);
    if (session !== state.session || request !== state.desktopRequest) return;
    const container = $('#desktop-items'); container.replaceChildren(); container.classList.remove('empty-box');
    state.desktopEntries = result.entries.filter(entry => !entry.hidden);
    $('#desktop-message').textContent = '';
    for (const entry of state.desktopEntries) {
      const node = button('', () => {}, 'desktop-file'); node.dataset.path = entry.path; node.title = entry.name;
      const image = element('i'); drawFileIcon(image, entry);
      node.append(image, element('span', entry.name)); desktopAction(node, () => openEntry(entry)); container.append(node);
    }
  } catch (error) {
    if (session === state.session && request === state.desktopRequest) { state.desktopEntries = []; $('#desktop-items').replaceChildren(); $('#desktop-message').textContent = t("桌面目錄無法讀取，可在系統設定選擇其他位置。","Cannot read the desktop folder. Choose another location in Settings."); }
  }
}
$('#desktop-path-form').onsubmit = event => { event.preventDefault(); loadDesktop(); };
async function loadFiles(target) {
  if (!state.connected) return toast(t("請先連接裝置","Connect a device first."), true);
  const session = state.session, request = ++state.fileRequest;
  $('#file-timestamp').textContent = t("讀取中…","Loading…");
  return work(t("讀取目錄…","Loading the folder…"), async () => {
    try {
      const result = await api.list(target);
      if (session !== state.session || request !== state.fileRequest) return;
      state.listing = result; $('#file-path').value = result.path; windows.setTitle('files', result.path === '/' ? t("檔案系統","File System") : result.path.split('/').pop()); renderFiles();
      $('#file-timestamp').classList.remove('stale'); $('#file-timestamp').textContent = t("遠端快照 · {time}","Remote snapshot · {time}",{time:date(result.fetchedAt)});
    } catch (error) { if (session === state.session && request === state.fileRequest) { state.listing = null; empty($('#file-list'), error.message); $('#file-timestamp').textContent = t("讀取失敗","Failed to load"); } throw error; }
  });
}
async function openEntry(entry) {
  if (entry.type === 'directory') { await showView('files'); return loadFiles(entry.path); }
  if (entry.type === 'file') return openFile(entry.path);
  toast(t("符號連結或特殊檔案請透過終端機檢查實際路徑。","Use the terminal to inspect symbolic links or special files."), true);
}
function table(headers) { const t = element('table', undefined, 'table'), head = element('thead'), row = element('tr'); headers.forEach(label => row.append(element('th', label))); head.append(row); const body = element('tbody'); t.append(head, body); return { table: t, body }; }
function validName(name) { if (!name || name === '.' || name === '..' || name.includes('/') || name.includes('\0')) { toast(t("請輸入有效名稱，不能包含 /","Enter a valid name without /."), true); return false; } return true; }
function renderFiles() {
  const container = $('#file-list'), listing = state.listing;
  if (!listing) return;
  const query = $('#file-search').value.toLowerCase();
  const entries = listing.entries.filter(entry => ($('#show-hidden').checked || !entry.hidden) && entry.name.toLowerCase().includes(query));
  $('#file-count').textContent = t("{count} 個項目","{count} items",{count:entries.length});
  if (!entries.length) return empty(container, t("沒有符合的檔案或目錄。","No matching files or folders."));
  container.classList.remove('empty-box'); const grid = table([t("名稱","Name"), t("類型","Type")]);
  for (const entry of entries) {
    const row = element('tr'), name = element('td'), type = element('td', { directory: t("資料夾","Folder"), file: t("檔案","File"), link: t("符號連結","Symbolic link"), special: t("特殊檔案","Special file") }[entry.type]);
    const open = button('', () => { for (const other of grid.body.children) other.classList.remove('selected'); row.classList.add('selected'); }, 'file-name'); const image = element('i'); drawFileIcon(image, entry); open.append(image, element('div', entry.name)); open.addEventListener('dblclick', () => openEntry(entry)); open.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); openEntry(entry); } }); name.append(open);
    row.oncontextmenu = event => {
      event.preventDefault();
      for (const other of grid.body.children) other.classList.remove('selected'); row.classList.add('selected');
      const menu = $('#context-menu'); menu.replaceChildren();
      const action = (label, fn) => menu.append(button(label, () => { closeMenus(); fn(); }));
      action(t("開啟","Open"), () => openEntry(entry));
      if (entry.type === 'file') action(t("下載…","Download…"), () => work(t("下載檔案…","Downloading files…"), () => api.download(entry.path)));
      action(t("重新命名…","Rename…"), () => renameEntry(entry)); action(t("刪除…","Delete…"), () => removeEntry(entry));
      showMenu(menu, event.clientX, event.clientY);
    };
    row.append(name, type); grid.body.append(row);
  }
  container.replaceChildren(grid.table);
}
$('#path-form').onsubmit = event => { event.preventDefault(); loadFiles($('#file-path').value); };
$('#parent-dir').onclick = () => loadFiles(parent(state.listing?.path || $('#file-path').value));
$('#refresh-files').onclick = () => loadFiles($('#file-path').value);
$('#show-hidden').onchange = renderFiles; $('#file-search').oninput = renderFiles;
async function refreshLocations() { if (state.listing) await loadFiles(state.listing.path); await loadDesktop(); }
async function renameEntry(entry) {
  if (!state.connected) return toast(t("請先連接裝置","Connect a device first."), true);
  const session = state.session;
  const name = await ask(t("重新命名","Rename"), entry.path, { input: entry.name });
  if (name === null || name === entry.name || !validName(name) || session !== state.session) return;
  await work(t("重新命名…","Rename…"), async () => { await api.rename({ from: entry.path, to: join(parent(entry.path), name) }); await refreshLocations(); });
}
async function removeEntry(entry) {
  if (!state.connected) return toast(t("請先連接裝置","Connect a device first."), true);
  const session = state.session;
  if (!await ask(t("刪除項目？","Delete this item?"), t("{path}\n\n將直接刪除，無法從垃圾桶復原。資料夾必須是空的。","{path}\n\nThis permanently deletes the item without moving it to the Trash. Folders must be empty.",{path:entry.path}), { danger: true, confirm: t("刪除","Delete") }) || session !== state.session) return;
  await work(t("刪除項目…","Deleting item…"), async () => { await api.remove({ path: entry.path, directory: entry.type === 'directory' }); await refreshLocations(); });
}
async function createFolder(dir) {
  if (!state.connected || !dir) return toast(t("請先連接裝置並選擇位置","Connect a device and choose a location first."), true);
  const session = state.session, name = await ask(t("新增資料夾","New Folder"), t("位置：{path}","Location: {path}",{path:dir}), { input: t("未命名資料夾","Untitled Folder") });
  if (name === null || !validName(name) || session !== state.session) return;
  await work(t("建立資料夾…","Creating folder…"), async () => { await api.mkdir(join(dir, name)); await refreshLocations(); });
}
$('#new-folder').onclick = () => createFolder(state.listing?.path);
async function openFile(path) {
  if (!await discard()) return;
  const session = state.session, request = ++state.editorRequest;
  await work(t("讀取文字檔…","Loading text file…"), async () => {
    const file = await api.read(path); if (session !== state.session || request !== state.editorRequest) return;
    state.file = file; $('#editor-content').value = file.content; $('#editor-content').disabled = false;
    $('#editor-path').textContent = path; windows.setTitle('editor', path.split('/').pop()); $('#editor-reload').disabled = false; updateEditor(); showView('editor');
  });
}
$('#editor-content').oninput = updateEditor;
$('#editor-reload').onclick = () => state.file && openFile(state.file.path);
async function saveFile() {
  if ($('#save-file').disabled || !state.file) return;
  const session = state.session, original = state.file, content = $('#editor-content').value;
  $('#save-file').disabled = true; $('#editor-content').readOnly = true;
  await work(t("寫回並驗證檔案…","Saving and verifying file…"), async () => {
    const file = await api.save({ path: original.path, content, version: original.version });
    if (session !== state.session || state.file !== original) return;
    state.file = file; toast(t("檔案已寫回並通過內容驗證","File saved and contents verified."));
  });
  $('#editor-content').readOnly = false; updateEditor();
}
$('#save-file').onclick = saveFile;
document.addEventListener('keydown', event => { if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 's') { event.preventDefault(); saveFile(); } });
$('#run-form').onsubmit = async event => {
  event.preventDefault(); if (!state.connected) return toast(t("請先連接裝置","Connect a device first."), true);
  const session = state.session;
  $('#run-button').disabled = true; $('#run-status').textContent = t('執行中','Running'); $('#run-output').textContent = t("正在等待遠端命令完成…","Waiting for the remote command to finish…");
  try {
    const result = await api.run({ command: $('#run-command').value, cwd: $('#run-cwd').value });
    if (session !== state.session) return;
    $('#run-status').textContent = `EXIT ${result.code} · ${date(result.finishedAt)}`;
    $('#run-output').textContent = `${result.stdout}${result.stderr ? `\n[stderr]\n${result.stderr}` : ''}` || t("（命令沒有輸出）","(The command produced no output.)");
  } catch (error) { if (session === state.session) { $('#run-status').textContent = t('結果未知／錯誤','Unknown / Error'); $('#run-output').textContent = error.message; } }
  finally { $('#run-button').disabled = false; }
};
async function loadProcesses() {
  if (!state.connected || state.processLoading) return;
  if (!state.info?.processes) return empty($('#process-list'), t("此裝置沒有可讀取的 Linux /proc 程序資訊。","No readable Linux /proc process information is available on this device."));
  const session = state.session, request = ++state.processRequest; state.processLoading = true;
  try {
    const result = await api.processes(); if (session !== state.session || request !== state.processRequest) return;
    state.processes = result.rows; renderProcesses(); $('#process-timestamp').classList.remove('stale'); $('#process-timestamp').textContent = t("Target 快照 · {time} · {memory}","Device snapshot · {time} · {memory}",{time:date(result.fetchedAt),memory:result.memory==='rss'?t("RSS：常駐記憶體","RSS: resident memory"):t("VM：虛擬記憶體","VM: virtual memory")});
  } catch (error) { if (session === state.session) { $('#process-timestamp').textContent = t("讀取失敗 · {error}","Failed to load · {error}",{error:error.message}); $('#process-timestamp').classList.add('stale'); } }
  finally { state.processLoading = false; }
}
function renderProcesses() {
  const query = $('#process-search').value.toLowerCase(), rows = state.processes.filter(row => `${row.pid} ${row.name}`.toLowerCase().includes(query));
  $('#process-count').textContent = t("{count} 個程序","{count} processes",{count:rows.length});
  if (!rows.length) return empty($('#process-list'), t("沒有可顯示的程序。","No processes to display."));
  const grid = table(['PID', t("程序","Processes"), t("狀態","Status"), 'PPID', state.info?.processMemory === 'rss' ? 'RSS' : 'VM', t("操作","Actions")]);
  for (const proc of rows) {
    const row = element('tr'); row.append(element('td', proc.pid, 'mono'), element('td', proc.name), element('td', proc.state), element('td', proc.ppid, 'mono'), element('td', bytes(proc.residentBytes ?? proc.virtualBytes), 'mono'));
    const action = element('td', undefined, 'file-actions');
    if (proc.pid > 1) action.append(button(t("終止","Terminate"), async () => {
      if (!await ask(t("終止遠端程序？","Terminate this remote process?"), t("{name} · PID {pid}\n\n發送 SIGTERM，程序可能影響裝置功能。","{name} · PID {pid}\n\nSend SIGTERM? Stopping this process may affect device functions.",{name:proc.name,pid:proc.pid}), { danger: true, confirm: t("發送 SIGTERM","Send SIGTERM") })) return;
      await work(t("終止程序…","Terminating process…"), async () => { await api.terminate({ pid: proc.pid, startTime: proc.startTime }); toast(t("已發送 SIGTERM","SIGTERM sent")); await loadProcesses(); });
    })); row.append(action); grid.body.append(row);
  }
  $('#process-list').classList.remove('empty-box'); $('#process-list').replaceChildren(grid.table);
}
$('#refresh-processes').onclick = loadProcesses; $('#process-search').oninput = renderProcesses;
setInterval(() => { if (windows.windows.get('processes').open && !windows.windows.get('processes').minimized && $('#auto-processes').checked && document.visibilityState === 'visible') loadProcesses(); }, 5000);
function ensureTerminal() {
  if (term) return;
  term = new Terminal({ cursorBlink: true, fontSize: 13, fontFamily: 'Menlo, Consolas, monospace', scrollback: 3000, theme: { background: '#0b141b', foreground: '#c5ddd3', cursor: '#98e3ca', selectionBackground: '#355e4d' } });
  fit = new FitAddon.FitAddon(); term.loadAddon(fit); term.open($('#terminal'));
  term.onData(data => api['terminal-write'](data).catch(error => toast(error.message, true)));
  term.onResize(size => api['terminal-resize'](size).catch(() => {}));
  new ResizeObserver(() => { if (windows.windows.get('terminal').open && !windows.windows.get('terminal').minimized) fit.fit(); }).observe($('#terminal'));
}
api.subscribe('terminal-data', data => { ensureTerminal(); term.write(data); });
$('#open-terminal').onclick = () => work(t("開啟 Shell…","Opening shell…"), async () => { ensureTerminal(); await api['terminal-open'](); fit.fit(); term.focus(); });
$('#serial-probe').onclick = () => work(t("偵測裝置能力…","Detecting device capabilities…"), async () => { await api['serial-probe'](); toast(t("Serial GUI 模式已啟用","Serial GUI mode enabled")); });
work(t("讀取連線設定…","Loading connection settings…"), profiles);

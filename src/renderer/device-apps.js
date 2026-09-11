'use strict';
// Device windows retain their own profile and generation; focus never routes IPC.
const deviceApps = { entries: [], runtimes: new Map(), selected: null, revision: 0, dirtyWrites: new Set() };
function deviceLocation(profile) {
  if (profile.type === 'local') return { kind: '本機', address: '這台 Mac', local: true };
  if (profile.type === 'ssh') return { kind: '遠端 · SSH', address: `${profile.username}@${profile.host}:${profile.port || 22}`, local: false };
  return { kind: '裝置 · Serial', address: profile.path || profile.label, local: false };
}
function deviceConnectionLabel(entry) {
  return entry.state === 'connected' ? '已連線' : entry.state === 'serial-login' ? '等待登入' : '未連線';
}
function deviceMenu(event, items) {
  const menu = $('#context-menu'); menu.replaceChildren();
  for (const [label, action] of items) menu.append(button(label, () => { closeMenus(); action(); }));
  const rect = event.currentTarget.getBoundingClientRect(); showMenu(menu, rect.left, rect.bottom + 4);
}
function deviceIcon() { const node = element('i'); drawIcon(node, 'computer'); return node; }
function trackDeviceDirty(id, value) {
  const promise = api['device-dirty']({ id, dirty: value }); deviceApps.dirtyWrites.add(promise);
  promise.catch(error => toast(error.message, true)).finally(() => deviceApps.dirtyWrites.delete(promise));
  return promise;
}
async function flushDevicePreferences() {
  await flushDesktopSettings();
  await Promise.all([...deviceApps.dirtyWrites]);
  await Promise.all([...deviceApps.runtimes.values()].map(runtime => api['device-dirty']({ id: runtime.editorId, dirty: runtime.dirty() })));
}
function renderDevices() {
  const dock = $('#device-dock'), shortcuts = $('#device-shortcuts'); dock.replaceChildren(); shortcuts.replaceChildren();
  for (const entry of deviceApps.entries.filter(entry => entry.profile.type !== 'local')) {
    const { profile } = entry, online = entry.state !== 'disconnected';
    const title = `${profile.label}${profile.type === 'ssh' ? ` :${profile.port}` : ''}`;
    const node = button('', () => openDevice(entry), online ? 'running' : '');
    node.dataset.device = profile.id; node.title = `${title} · ${deviceConnectionLabel(entry)}`;
    node.setAttribute('aria-label', `開啟裝置 ${title}`); node.append(deviceIcon(), element('span', title), element('b')); dock.append(node);
    const shortcut = button('', () => {}, 'desktop-file shortcut'); shortcut.dataset.device = profile.id;
    shortcut.append(deviceIcon(), element('span', title), element('small', deviceConnectionLabel(entry)));
    desktopAction(shortcut, () => openDevice(entry)); shortcuts.append(shortcut);
  }
  if (!state.connected) {
    const count = deviceApps.entries.filter(entry => entry.profile.type !== 'local' && entry.state !== 'disconnected').length;
    $('#connection-state').replaceChildren(element('i'), document.createTextNode(`${count} 台裝置已連線`));
    $('#connection-state').classList.toggle('connected', count > 0);
    $('#footer-target').textContent = count ? '裝置視窗各自連線' : 'Shell Projection';
  }
}
async function refreshDevices() {
  const revision = ++deviceApps.revision, entries = await api['device-list']();
  if (revision !== deviceApps.revision) return;
  deviceApps.entries = entries;
  for (const entry of entries) deviceApps.runtimes.get(entry.profile.id)?.update(entry);
  renderDevices();
}
function openLocalTools(profile = { type: 'local' }) {
  return work('開啟本機工具…', async () => {
    const entry = await api['device-connect'](profile);
    await refreshDevices(); openDevice(entry);
  });
}
function openDevice(entry) {
  let runtime = deviceApps.runtimes.get(entry.profile.id);
  if (!runtime) { runtime = new DeviceApp(entry); deviceApps.runtimes.set(entry.profile.id, runtime); }
  runtime.open(entry.state === 'serial-login' ? 'terminal' : 'files');
  if (entry.state === 'disconnected') {
    if (entry.profile.type === 'local') work('連接這台 Mac…', async () => { await api['device-connect'](entry.profile); await refreshDevices(); });
    else openConnect(entry.profile);
  }
  return runtime;
}
function deviceTool(view) {
  if (!['files', 'editor', 'launcher', 'processes', 'terminal'].includes(view)) return false;
  const runtime = deviceApps.runtimes.get(deviceApps.selected);
  if (!runtime) {
    if (state.connected) return false; // Existing IPC clients retain their explicit legacy session.
    showView('settings'); toast('先開啟要操作的裝置'); return true;
  }
  runtime.open(view); return true;
}
class DeviceApp {
  constructor(entry) {
    this.entry = entry; this.id = entry.profile.id; this.editorId = `device-${this.id}-editor`;
    this.tools = new Map(); this.file = null; this.editorText = null; this.pending = new Set(); this.listSequence = 0;
  }
  get online() { return this.entry.state === 'connected'; }
  dirty() { return Boolean(this.file && this.editorText && this.editorText.value !== this.file.content); }
  update(entry) {
    const changed = entry.generation !== this.entry.generation || entry.state !== this.entry.state;
    this.entry = entry;
    for (const tool of this.tools.values()) if (tool.connection) tool.connection.textContent = deviceConnectionLabel(entry);
    if (changed) {
      this.listSequence++;
      for (const tool of this.tools.values()) tool.status.textContent = this.online ? '已連線，請重新整理資料' : entry.state === 'serial-login' ? '等待登入 · 請先在終端機登入裝置' : '裝置離線 · 顯示上次讀取內容';
      if (this.term) { this.term.reset(); this.term.write('\r\n[連線狀態已變更]\r\n'); }
      if (this.online && this.tools.get('files')?.node && windows.windows.get(this.tools.get('files').id)?.open) this.loadFiles(this.path?.value || entry.info.home);
    }
    this.updateTerminalLogin();
    this.updateEditor();
  }
  rpc(command, payload, generation = this.entry.generation) {
    return api['device-request']({ apiVersion: 1, session: { id: this.id, generation }, operation: deviceOperationNames[command] || command, input: payload ?? null });
  }
  async task(tool, action) {
    if (this.pending.has(tool)) return;
    this.pending.add(tool); const generation = this.entry.generation;
    const editor = tool === 'editor' ? this.editorText : null;
    const wasReadOnly = editor?.readOnly;
    if (editor) editor.readOnly = true;
    const status = this.tools.get(tool)?.status;
    if (status) status.textContent = '執行中…';
    try {
      await action((command, payload) => this.rpc(command, payload, generation), generation);
    } catch (error) { if (status) status.textContent = error.message; toast(`${this.entry.profile.label}: ${error.message}`, true); }
    finally { if (editor) editor.readOnly = wasReadOnly; this.pending.delete(tool); this.updateEditor(); }
  }
  create(view) {
    const id = `device-${this.id}-${view}`, title = `${deviceLocation(this.entry.profile).kind} · ${this.entry.profile.label} — ${names[view]}`;
    const node = element('section', undefined, 'app-window device-window'); node.id = `view-${id}`; node.hidden = true; node.setAttribute('role', 'dialog'); node.setAttribute('aria-label', title);
    const body = element('div', undefined, 'window-content device-content');
    const toolbar = element('div', undefined, 'app-toolbar device-toolbar');
    const location = deviceLocation(this.entry.profile);
    toolbar.dataset.location = location.local ? 'local' : 'remote';
    const badge = element('strong', location.kind, 'device-location-badge');
    const identity = element('div', undefined, 'device-identity');
    identity.append(element('strong', location.address), element('small', location.local ? '此視窗中的檔案與命令都在這台 Mac' : '此視窗中的檔案與命令都在此裝置'));
    const connection = element('span', deviceConnectionLabel(this.entry), 'device-connection');
    toolbar.append(badge, identity, connection, button('裝置選單 ▾', event => deviceMenu(event, [
      ...['files', 'editor', 'launcher', 'processes', 'terminal'].filter(tool => tool !== view).map(tool => [names[tool], () => this.open(tool)]),
      ['連線…', () => openConnect(this.entry.profile)], ['中斷連線', () => this.disconnect()]
    ])));
    const status = element('div', deviceConnectionLabel(this.entry), 'fetch-time device-status'); status.setAttribute('role', 'status');
    body.append(toolbar); node.append(body); $('#window-layer').append(node); windows.register(id, title, view === 'files' ? 'folder' : view, node);
    const result = { id, node, body, status, connection }; this.tools.set(view, result);
    windows.windows.get(id).beforeClose = async () => {
      if (this.pending.has(view)) { toast('操作執行中，請稍候'); return false; }
      if (view === 'editor' && this.dirty()) {
        if (!await ask(`關閉 ${this.entry.profile.label} 的編輯器？`, '未儲存的內容將被放棄，裝置連線保持。', { danger: true, confirm: '放棄變更' })) return false;
        this.discardDocuments?.(); this.editorText.value = this.file.content; this.updateEditor(); await trackDeviceDirty(this.editorId, false);
      }
      return true;
    };
    node.addEventListener('pointerdown', () => deviceApps.selected = this.id);
    node.addEventListener('focusin', () => deviceApps.selected = this.id);
    if (view === 'files') this.buildFiles(body);
    if (view === 'editor') this.buildEditor(body);
    if (view === 'launcher') this.buildLauncher(body);
    if (view === 'processes') this.buildProcesses(body);
    if (view === 'terminal') this.buildTerminal(body);
    body.append(status); return result;
  }
  open(view) {
    deviceApps.selected = this.id;
    const tool = this.tools.get(view) || this.create(view); windows.open(tool.id);
    if (view === 'files' && !this.listing && this.online) this.loadFiles(this.entry.info.home);
    if (view === 'terminal') requestAnimationFrame(() => this.fit?.fit());
  }
  async disconnect() {
    const generation = this.entry.generation;
    if (!await ask(`中斷 ${this.entry.profile.label}？`, '其他裝置保持連線。未儲存的文字保留在視窗中，遠端程序可能繼續執行。', { confirm: '中斷連線' })) return;
    await work('中斷裝置…', async () => { await api['device-disconnect']({ id: this.id, generation }); await refreshDevices(); });
  }
  buildFiles(body) {
    const bar = element('form', undefined, 'pathbar'); this.path = element('input'); this.path.setAttribute('aria-label', '裝置目錄'); this.path.value = this.entry.info?.home || '/';
    bar.append(button('↑', () => this.loadFiles(parent(this.path.value))), this.path, button('前往', () => this.loadFiles(this.path.value)), button('↻', () => this.loadFiles(this.path.value)), button('新增資料夾', () => this.task('files', async rpc => {
      const path = this.path.value, name = await ask('新增資料夾', this.entry.profile.label, { input: '', confirm: '建立' });
      if (!name) return; if (name.includes('/') || ['.', '..'].includes(name)) throw new Error('資料夾名稱無效');
      await rpc('mkdir', join(path, name)); await this.loadFiles(path);
    })));
    bar.onsubmit = event => { event.preventDefault(); this.loadFiles(this.path.value); };
    this.files = element('div', '連線後即可瀏覽檔案。', 'file-list device-files'); body.append(bar, this.files);
  }
  async loadFiles(path) {
    if (!this.online || !this.files) return;
    const generation = this.entry.generation, sequence = ++this.listSequence;
    try {
      const listing = await this.rpc('list', path, generation);
      if (generation !== this.entry.generation || sequence !== this.listSequence) return;
      this.listing = listing; this.path.value = listing.path; this.files.replaceChildren();
      for (const entry of listing.entries) {
        const row = element('div', undefined, 'device-file-row'); row.dataset.path = entry.path;
        const label = button(`${icon(entry.type)}  ${entry.name}`, () => { for (const item of this.files.children) item.classList.toggle('selected', item === row); }, 'device-file-name');
        label.ondblclick = () => this.openEntry(entry); label.onkeydown = event => { if (event.key === 'Enter') this.openEntry(entry); };
        row.append(label, button('開啟', () => this.openEntry(entry)));
        if (entry.type === 'file') row.append(button('下載', () => this.task('files', rpc => rpc('download', entry.path))));
        row.append(button('改名', () => this.task('files', async rpc => {
          const name = await ask('重新命名', `${this.entry.profile.label} · ${entry.path}`, { input: entry.name }); if (!name || name === entry.name) return;
          if (name.includes('/') || ['.', '..'].includes(name)) throw new Error('名稱無效');
          await rpc('rename', { from: entry.path, to: join(listing.path, name) }); await this.loadFiles(listing.path);
        })), button('刪除', () => this.task('files', async rpc => {
          if (!await ask('刪除項目？', `${this.entry.profile.label} · ${entry.path}`, { danger: true, confirm: '刪除' })) return;
          await rpc('remove', { path: entry.path, directory: entry.type === 'directory' }); await this.loadFiles(listing.path);
        }))); this.files.append(row);
      }
      if (!listing.entries.length) this.files.append(element('p', '空目錄'));
      this.tools.get('files').status.textContent = `${listing.entries.length} 個項目 · ${date(listing.fetchedAt)}`;
    } catch (error) { if (sequence === this.listSequence) this.tools.get('files').status.textContent = error.message; }
  }
  openEntry(entry) {
    if (entry.type === 'directory') return this.loadFiles(entry.path);
    this.open('editor');
    return this.task('editor', async (rpc, generation) => {
      if (this.dirty() && !await ask('放棄未儲存的變更？', this.entry.profile.label, { danger: true, confirm: '放棄變更' })) return;
      const file = await rpc('read', entry.path); if (generation !== this.entry.generation) return;
      this.file = file; this.editorText.value = file.content; this.editorText.disabled = false; this.updateEditor();
      this.tools.get('editor').status.textContent = '已讀取裝置內容';
    });
  }
  buildEditor(body) {
    const bar = element('div', undefined, 'app-toolbar');
    this.save = button('儲存', () => this.task('editor', async (rpc, generation) => {
      if (!this.file) return; const content = this.editorText.value;
      const saved = await rpc('save', { path: this.file.path, version: this.file.version, content });
      if (generation !== this.entry.generation) return;
      this.file = saved; this.tools.get('editor').status.textContent = '已寫入並驗證';
    }), 'primary');
    bar.append(this.save, button('重新讀取', () => { if (this.file) this.openEntry({ path: this.file.path, type: 'file' }); }));
    this.editorPath = element('div', '從這台裝置的檔案管理器開啟文字檔。', 'editor-head');
    this.editorText = element('textarea', undefined, 'editor'); this.editorText.disabled = true; this.editorText.spellcheck = false; this.editorText.setAttribute('aria-label', '裝置文字檔內容');
    this.editorText.addEventListener('input', () => this.updateEditor());
    this.editorText.addEventListener('keydown', event => { if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 's') { event.preventDefault(); event.stopPropagation(); if (!this.save.disabled) this.save.click(); } });
    body.append(bar, this.editorPath, this.editorText); this.updateEditor();
  }
  updateEditor() {
    if (!this.editorText) return;
    const changed = this.dirty();
    if (changed !== this.lastDirty) { this.lastDirty = changed; trackDeviceDirty(this.editorId, changed); }
    this.save.disabled = !this.online || !this.entry.info?.writable || !changed || this.pending.has('editor');
    this.editorPath.textContent = `${this.file?.path || '尚未開啟檔案'}${changed ? ' · 尚未儲存' : ''}`;
  }
  buildLauncher(body) {
    const form = element('form', undefined, 'command-form');
    const cwd = element('input'); cwd.value = this.entry.info?.home || '/'; cwd.required = true; cwd.setAttribute('aria-label', '工作目錄');
    const command = element('textarea', undefined, 'code-input'); command.required = true; command.placeholder = 'uname -a'; command.setAttribute('aria-label', 'Shell 命令');
    const submit = element('button', '執行', 'primary'); submit.type = 'submit';
    const output = element('pre', '', 'output'); output.setAttribute('aria-label', '命令輸出');
    this.commandCwd = cwd; this.commandInput = command;
    form.append(element('label', '工作目錄'), cwd, element('label', 'Shell 命令'), command, submit);
    form.onsubmit = event => { event.preventDefault(); this.task('launcher', async (rpc, generation) => {
      submit.disabled = true;
      try { const result = await rpc('run', { cwd: cwd.value, command: command.value }); if (generation !== this.entry.generation) return;
        output.textContent = `${result.stdout}${result.stderr ? `\n[stderr]\n${result.stderr}` : ''}`;
        this.tools.get('launcher').status.textContent = `Exit ${result.code} · ${date(result.finishedAt)}`;
      } finally { submit.disabled = false; }
    }); };
    body.append(form, output);
  }
  buildProcesses(body) {
    const list = element('div', '', 'file-list device-files');
    const refresh = () => this.task('processes', async (rpc, generation) => {
      const result = await rpc('processes'); if (generation !== this.entry.generation) return;
      list.replaceChildren();
      for (const process of result.rows) {
        const row = element('div', undefined, 'device-file-row'); row.append(element('span', `${process.pid} · ${process.name}`, 'device-file-name'), element('small', `${process.state} · ${bytes(process.residentBytes ?? process.virtualBytes ?? 0)} ${process.residentBytes !== undefined ? 'RSS' : 'VM'}`));
        row.append(button('終止', () => this.task('processes', async action => {
          if (!await ask('終止程序？', `${this.entry.profile.label} · PID ${process.pid} · ${process.name}`, { danger: true, confirm: 'SIGTERM' })) return;
          await action('terminate', { pid: process.pid, startTime: process.startTime }); row.remove();
        }))); list.append(row);
      }
      this.tools.get('processes').status.textContent = `${result.rows.length} 個程序 · ${date(result.fetchedAt)}`;
    });
    body.append(button('重新整理', refresh), list); if (this.online) queueMicrotask(refresh);
  }
  updateTerminalLogin() {
    if (!this.serialLoginHelp) return;
    const waiting = this.entry.state === 'serial-login';
    this.serialLoginHelp.hidden = !waiting;
    this.serialProbe.hidden = !waiting;
  }
  buildTerminal(body) {
    const bar = element('div', undefined, 'app-toolbar');
    bar.append(button('開啟 Shell', () => this.task('terminal', async rpc => { await rpc('terminal-open'); this.fit.fit(); this.term.focus(); })), button('已登入，啟用 Serial GUI', () => this.task('terminal', async rpc => { await rpc('serial-probe'); await refreshDevices(); if (this.online) this.open('files'); })));
    bar.children[0].disabled = this.entry.profile.type === 'local';
    this.serialProbe = bar.children[1];
    this.serialLoginHelp = element('p', 'Serial 已連接，等待登入。請在下方終端機登入裝置（若沒有提示，可按 Enter）；看到 Shell 提示符後，按「已登入，啟用 Serial GUI」。', 'serial-login-help');
    this.serialLoginHelp.setAttribute('role', 'status');
    this.updateTerminalLogin();
    if (this.entry.profile.type === 'local') bar.append(element('span', '本機 Mac 請使用執行命令。'));
    const node = element('div', undefined, 'terminal'); body.append(this.serialLoginHelp, bar, node);
    this.term = new Terminal({ cursorBlink: true, fontSize: 13, scrollback: 5000 }); this.fit = new FitAddon.FitAddon(); this.term.loadAddon(this.fit); this.term.open(node);
    this.term.onData(data => this.rpc('terminal-write', data).catch(error => { this.tools.get('terminal').status.textContent = error.message; }));
    this.term.onResize(size => { if (this.entry.state !== 'disconnected') this.rpc('terminal-resize', size).catch(() => {}); });
    this.observer = new ResizeObserver(() => { if (!this.tools.get('terminal').node.hidden) this.fit.fit(); }); this.observer.observe(node);
  }
}
api.subscribe('devices-changed', () => refreshDevices().catch(error => toast(error.message, true)));
api.subscribe('device-terminal', event => { const runtime = deviceApps.runtimes.get(event.id); if (runtime?.entry.generation === event.generation) runtime.term?.write(event.data); });
refreshDevices().catch(error => toast(error.message, true));

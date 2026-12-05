'use strict';
// Device windows retain their own profile and generation; focus never routes IPC.
const deviceApps = { entries: [], runtimes: new Map(), selected: null, revision: 0, dirtyWrites: new Set() };
// A device's tool windows: the system menu opens them for the selected device, and each Device Menu lists the others.
const deviceTools = ['files', 'editor', 'launcher', 'processes', 'terminal'];
// DeviceApp is completed by device-files.js and device-history.js. Until every renderer script has run
// (DOMContentLoaded follows the last parser-blocking script), the device list is not loaded, so no
// shortcut exists and no device runtime can be created from a half-defined DeviceApp.
if (document.readyState === 'loading') deviceApps.starting = new Promise(resolve => document.addEventListener('DOMContentLoaded', () => { deviceApps.starting = null; resolve(); }, { once: true }));
function deviceLocation(profile) {
  if (profile.type === 'local') return { kind: t("本機","Local"), address: t("這台 Mac","This Mac"), local: true };
  if (profile.type === 'ssh') return { kind: t("遠端 · SSH","Remote · SSH"), address: `${profile.username}@${profile.host}:${profile.port || 22}`, local: false };
  return { kind: t("裝置 · Serial","Device · Serial"), address: profile.path || profile.label, local: false };
}
function deviceConnectionLabel(entry) {
  return entry.state === 'connected' ? t("已連線","Connected") : entry.state === 'serial-login' ? t("等待登入","Waiting for login") : t("未連線","Disconnected");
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
  const shortcuts = $('#device-shortcuts'); shortcuts.replaceChildren();
  for (const entry of deviceApps.entries.filter(entry => entry.profile.type !== 'local')) {
    const { profile } = entry;
    const title = `${profile.label}${profile.type === 'ssh' ? ` :${profile.port || 22}` : ''}`;
    const shortcut = button('', () => {}, 'desktop-file shortcut'); shortcut.dataset.device = profile.id;
    shortcut.append(deviceIcon(), element('span', title), element('small', deviceConnectionLabel(entry)));
    desktopAction(shortcut, () => openDevice(entry)); shortcuts.append(shortcut);
  }
  const count = deviceApps.entries.filter(entry => entry.profile.type !== 'local' && entry.state !== 'disconnected').length;
  $('#connection-state').replaceChildren(element('i'), document.createTextNode(t("{count} 台裝置已連線",count===1?"{count} device connected":"{count} devices connected",{count})));
  $('#connection-state').classList.toggle('connected', count > 0);
  $('#footer-target').textContent = count ? t("裝置視窗各自連線","Each device window has its own connection") : 'Shell Projection';
}
async function refreshDevices() {
  if (deviceApps.starting) await deviceApps.starting;
  const revision = ++deviceApps.revision, entries = await api['device-list']();
  if (revision !== deviceApps.revision) return;
  deviceApps.entries = entries;
  for (const entry of entries) deviceApps.runtimes.get(entry.profile.id)?.update(entry);
  renderDevices();
}
function openLocalTools(profile = { type: 'local' }) {
  return work(t("開啟本機工具…","Opening local tools…"), async () => {
    const entry = await api['device-connect'](profile);
    await refreshDevices(); openDevice(entry);
  });
}
function openDevice(entry) {
  let runtime = deviceApps.runtimes.get(entry.profile.id);
  if (!runtime) { runtime = new DeviceApp(entry); deviceApps.runtimes.set(entry.profile.id, runtime); }
  runtime.open(entry.state === 'serial-login' ? 'terminal' : 'files');
  if (entry.state === 'disconnected') {
    if (entry.profile.type === 'local') work(t("連接這台 Mac…","Connecting to this Mac…"), async () => { await api['device-connect'](entry.profile); await refreshDevices(); });
    else openConnect(entry.profile);
  }
  return runtime;
}
function deviceTool(view) {
  if (!deviceTools.includes(view)) return false;
  const runtime = deviceApps.runtimes.get(deviceApps.selected);
  if (!runtime) {
    showView('settings'); toast(t("先開啟要操作的裝置","Open the device you want to use first.")); return true;
  }
  runtime.open(view); return true;
}
// DeviceApp.rpc short name -> core operation name (scripts/check-operation-names.cjs compares it with the Rust sources).
const deviceOperationNames = { list:'files.list', read:'files.read', stat:'files.stat', save:'files.write', create:'files.create', chmod:'files.chmod', mkdir:'files.mkdir', rename:'files.rename', remove:'files.remove', processes:'processes.list', terminate:'processes.terminate', run:'programs.run', 'terminal-open':'terminal.open', 'terminal-write':'terminal.write', 'terminal-resize':'terminal.resize', 'serial-probe':'serial.probe' };
// xterm's DOM renderer blinks the cursor with an infinite CSS animation, which keeps the WebView
// producing frames for as long as a terminal exists. Blink while there is activity and stop after a quiet spell.
const CURSOR_BLINK_IDLE_MS = 5000;
function idleCursorBlink(term, idleMs = CURSOR_BLINK_IDLE_MS) {
  let timer = null;
  const set = on => { if (term.options.cursorBlink !== on) term.options.cursorBlink = on; };
  const stop = () => { if (timer !== null) { clearTimeout(timer); timer = null; } set(false); };
  const touch = () => { set(true); if (timer !== null) clearTimeout(timer); timer = setTimeout(stop, idleMs); };
  touch();
  return { touch, stop };
}
class DeviceApp {
  constructor(entry) {
    this.entry = entry; this.id = entry.profile.id; this.editorId = `device-${this.id}-editor`;
    this.tools = new Map(); this.file = null; this.editorText = null; this.pending = new Set(); this.listSequence = 0;
    // Terminal output of a generation this window has not adopted yet (see terminalOutput).
    this.laterOutput = []; this.newestGeneration = entry.generation ?? 0;
  }
  get online() { return this.entry.state === 'connected'; }
  update(entry) {
    const changed = entry.generation !== this.entry.generation || entry.state !== this.entry.state;
    // Like cached file rows, process rows of an earlier login must not become actionable on a new one.
    if (entry.generation !== this.entry.generation) this.processList?.replaceChildren();
    this.entry = entry;
    if (entry.generation > this.newestGeneration) this.newestGeneration = entry.generation;
    for (const tool of this.tools.values()) if (tool.connection) tool.connection.textContent = deviceConnectionLabel(entry);
    if (changed) {
      this.listSequence++;
      for (const tool of this.tools.values()) tool.status.textContent = this.online ? t("已連線，請重新整理資料","Connected. Refresh to load current data.") : entry.state === 'serial-login' ? t("等待登入 · 請先在終端機登入裝置","Waiting for login · Log in through the terminal first") : t("裝置離線 · 顯示上次讀取內容","Device offline · Showing the last loaded content");
      if (this.term) { this.term.reset(); this.writeTerminal(t('\r\n[連線狀態已變更]\r\n','\r\n[Connection state changed]\r\n')); }
      this.replayLaterOutput();
      const files = this.tools.get('files');
      if (files) {
        this.listLoading = null; this.cancelSearch();
        if (this.online) {
          const path = this.resetFileListing();
          if (windows.windows.get(files.id)?.open) this.loadFiles(path);
        }
      }
    }
    this.updateTerminalLogin();
    this.updateEditor();
    this.updateHistory(entry);
  }
  // A device-terminal event. Generations only grow, and a transition (a takeover, a return to the
  // console, a shell lost to a reboot) issues the new one before this window has learned it: output
  // of a newer generation is kept until update() adopts that generation, older output is dropped.
  writeTerminal(data) { this.term?.write(data); this.cursorBlink?.touch(); }
  terminalOutput(event) {
    if (event.generation === this.entry.generation) { this.writeTerminal(event.data); return; }
    if (!(event.generation > this.newestGeneration)) return;
    this.laterOutput.push(event); this.laterOutputSize = (this.laterOutputSize || 0) + event.data.length;
    while (this.laterOutputSize > 262144 && this.laterOutput.length) this.laterOutputSize -= this.laterOutput.shift().data.length;
  }
  replayLaterOutput() {
    const generation = this.entry.generation, kept = [];
    for (const event of this.laterOutput) {
      if (event.generation === generation) this.writeTerminal(event.data);
      else if (event.generation > generation) kept.push(event);
    }
    this.laterOutput = kept; this.laterOutputSize = kept.reduce((size, event) => size + event.data.length, 0);
  }
  // The answer of serial-probe: the reference its own transition registered. Adopted at once (not
  // from a later device list, which may already show another client's next transition).
  adoptTransition(reply) {
    const generation = reply?.session?.generation;
    if (reply?.session?.id !== this.id || !Number.isInteger(generation) || generation < this.newestGeneration) return false;
    this.update({ ...this.entry, generation, state: reply.state, info: reply.info ?? null });
    return true;
  }
  rpc(command, payload, generation = this.entry.generation) {
    return api['device-request']({ apiVersion: 1, session: { id: this.id, generation }, operation: deviceOperationNames[command] || command, input: payload ?? null });
  }
  async task(tool, action) {
    if (this.pending.has(tool)) return;
    const generation = this.entry.generation;
    const run = async () => {
      const status = this.tools.get(tool)?.status;
      const previousStatus = status?.textContent, runningStatus = t("執行中…","Running…");
      if (status) status.textContent = runningStatus;
      try {
        await action((command, payload) => this.rpc(command, payload, generation), generation);
        // An action that set no status of its own (finished, cancelled, returned early) leaves the previous one.
        if (status?.textContent === runningStatus && generation === this.entry.generation) status.textContent = previousStatus;
      } catch (error) { this.fail(tool, error); }
    };
    if (tool === 'editor') return this.lockEditor(run);
    this.pending.add(tool);
    try { await run(); } finally { this.pending.delete(tool); this.updateEditor(); }
  }
  setStatus(tool, text) { const status = this.tools.get(tool)?.status; if (status) status.textContent = text; }
  // A failed operation: the tool's status line keeps the message and the shared error display shows it.
  fail(tool, error) { this.setStatus(tool, error.message); toast(`${this.entry.profile.label}: ${error.message}`, true); }
  // Refuses, with a notice, while the editor lock is held.
  editorBusy() { if (!this.pending.has('editor')) return false; toast(t("正在處理編輯器操作","An editor operation is running.")); return true; }
  // The editor lock: while action runs no other editor task starts and the text cannot be typed into.
  // Editor tasks hold it, and so do history and snapshot restores (device-history.js) while they reread files.
  async lockEditor(action) {
    const editor = this.editorText, wasReadOnly = editor?.readOnly;
    this.pending.add('editor'); if (editor) editor.readOnly = true;
    try { return await action(); }
    finally { if (editor) editor.readOnly = wasReadOnly; this.pending.delete('editor'); this.updateEditor(); }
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
    identity.append(element('strong', location.address), element('small', location.local ? t("此視窗中的檔案與命令都在這台 Mac","Files and commands in this window belong to this Mac") : t("此視窗中的檔案與命令都在此裝置","Files and commands in this window belong to this device")));
    const connection = element('span', deviceConnectionLabel(this.entry), 'device-connection');
    toolbar.append(badge, identity, connection, button(t("裝置選單 ▾","Device Menu ▾"), event => deviceMenu(event, [
      ...deviceTools.filter(tool => tool !== view).map(tool => [names[tool], () => this.open(tool)]),
      ...(this.entry.profile.type === 'serial' && this.online ? [[t("回到主控台","Back to Console"), () => this.backToConsole()]] : []),
      [names.snapshots, () => this.open('snapshots')], [t("連線…","Connect…"), () => openConnect(this.entry.profile)], [t("中斷連線","Disconnect"), () => this.disconnect()]
    ])));
    const status = element('div', deviceConnectionLabel(this.entry), 'fetch-time device-status'); status.setAttribute('role', 'status');
    body.append(toolbar); node.append(body); $('#window-layer').append(node); windows.register(id, title, view === 'files' ? 'folder' : view, node);
    const result = { id, node, body, status, connection }; this.tools.set(view, result);
    const dockWindow = windows.windows.get(id);
    dockWindow.device = this.id; // focusing the window selects this device (onFocus in app.js)
    const toolLabel = {files:t("檔案","File"),editor:t("編輯器","Editor"),launcher:t("執行命令","Run Command"),processes:t("程序","Processes"),terminal:t("終端機","Terminal")}[view] || names[view];
    dockWindow.dockLabel = `${this.entry.profile.label} · ${toolLabel}`;
    dockWindow.dockTitle = `${this.entry.profile.label} · ${names[view]} · ${location.address}`;
    windows.windows.get(id).beforeClose = async () => {
      if (this.pending.has(view)) { toast(t("操作執行中，請稍候","An operation is running. Please wait.")); return false; }
      if (view === 'editor' && this.dirty()) {
        if (!await ask(t("關閉 {device} 的編輯器？","Close the editor for {device}?",{device:this.entry.profile.label}), t("未儲存的內容將被放棄，裝置連線保持。","Unsaved edits will be discarded. The device will stay connected."), { danger: true, confirm: t("放棄變更","Discard Changes") })) return false;
        this.discardDocuments(); this.updateEditor(); await trackDeviceDirty(this.editorId, false);
      }
      return true;
    };
    if (view === 'files') this.buildFiles(body);
    if (view === 'editor') this.buildEditor(body);
    if (view === 'launcher') this.buildLauncher(body);
    if (view === 'processes') this.buildProcesses(body);
    if (view === 'terminal') this.buildTerminal(body);
    if (view === 'history') body.append(this.buildHistory());
    if (view === 'snapshots') body.append(this.buildSnapshots());
    body.append(status); return result;
  }
  open(view) {
    const tool = this.tools.get(view) || this.create(view); windows.open(tool.id);
    if (view === 'files' && !this.listing && this.online && this.listLoading === null) this.loadFiles(this.path.value);
    if (view === 'terminal') requestAnimationFrame(() => this.fit?.fit());
    if (view === 'history') this.historyOpened();
    if (view === 'snapshots') this.snapshotsOpened();
  }
  async disconnect() {
    const generation = this.entry.generation;
    if (!await ask(t("中斷 {device}？","Disconnect {device}?",{device:this.entry.profile.label}), t("其他裝置保持連線。未儲存的文字保留在視窗中，遠端程序可能繼續執行。","Other devices will stay connected. Unsaved text will remain in this window. Remote processes may keep running."), { confirm: t("中斷連線","Disconnect") })) return;
    await work(t("中斷裝置…","Disconnecting device…"), async () => { await api['device-disconnect']({ id: this.id, generation }); await refreshDevices(); });
  }
  async backToConsole() {
    // Serial only: release GUI mode without reconnecting. The transport waits for an operation in flight.
    const busy = [...this.pending].filter(tool => tool !== 'terminal');
    if (busy.length && !await ask(t("回到主控台？","Return to the console?"), t("{device} 仍有操作執行中。將等待它們完成，再還原終端機設定並移除裝置上的暫存目錄；之後可再次啟用 Serial GUI。","Operations are still running on {device}. They finish first; then the terminal settings are restored and the staging folder on the device is removed. You can enable Serial GUI again afterwards.",{device:this.entry.profile.label}), { confirm: t("回到主控台","Back to Console") })) return;
    this.open('terminal');
    await this.task('terminal', async rpc => { this.adoptTransition(await rpc('serial-probe', false)); await refreshDevices(); this.fit?.fit(); });
  }
  // Each step lives in the file that owns that feature; the order here is the order they run.
  buildFiles(body) {
    this.buildFilesBrowser(body); // device-files.js
    this.buildFilesContextMenu(); // device-files.js
    this.buildFilesHistory(); // device-history.js
  }
  buildEditor(body) {
    this.initEditorDocuments(); // device-files.js: before the base, whose last step calls updateEditor
    this.buildEditorBase(body);
    this.buildEditorTabs(body); // device-files.js
    this.buildEditorHistory(); // device-history.js
  }
  buildEditorBase(body) {
    const bar = element('div', undefined, 'app-toolbar');
    this.save = button(t("儲存","Save"), () => this.task('editor', async (rpc, generation) => {
      if (!this.file) return; const was = this.file; // device-files.js: the editor holds LF text; was.eol says how the file is written
      // A document read under another generation (a previous login) is written to this one only on request.
      if (was.generation !== generation && !await ask(t("儲存到目前的連線？","Save to the current connection?"), t("{path} 是在先前的連線讀取的，裝置連線已變更（例如重新登入）。儲存會寫入目前的連線；若該檔案的內容已與讀取時不同，儲存會因衝突而失敗。要改用目前的內容，請按「重新讀取」（會放棄未儲存的變更）。","{path} was read under a previous connection, and the device connection has changed (for example, a new login). Saving writes to the current connection; if the file no longer has the content that was read, the save fails with a conflict. To use the current content instead, select Reload (unsaved changes are discarded).",{path:was.path}), { confirm: t("儲存到目前的連線","Save to Current Connection") })) return;
      const saved = editorFile(await rpc('save', { path: was.path, version: was.version, content: editorWire(was, this.editorText.value) }), was.eol, generation);
      if (generation !== this.entry.generation) return;
      this.file = saved; this.tools.get('editor').status.textContent = t("已寫入並驗證","Saved and verified") + (was.eol === 'mixed' ? t("；換行已統一為 LF","; line endings were unified to LF") : '');
    }), 'primary');
    bar.append(this.save, button(t("重新讀取","Reload"), () => this.reloadEditorFile())); // device-files.js
    this.editorPath = element('div', t("從這台裝置的檔案管理器開啟文字檔。","Open a text file from this device’s file manager."), 'editor-head');
    this.editorText = element('textarea', undefined, 'editor'); this.editorText.disabled = true; this.editorText.spellcheck = false; this.editorText.setAttribute('aria-label', t("裝置文字檔內容","Device text file contents"));
    this.editorText.addEventListener('input', () => this.updateEditor());
    this.editorText.addEventListener('keydown', event => { if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 's') { event.preventDefault(); event.stopPropagation(); if (!this.save.disabled) this.save.click(); } });
    body.append(bar, this.editorPath, this.editorText); this.updateEditor();
  }
  updateEditor() {
    if (!this.editorText) return;
    const changed = this.dirty();
    if (changed !== this.lastDirty) { this.lastDirty = changed; trackDeviceDirty(this.editorId, changed); }
    const earlier = this.file && this.file.generation !== this.entry.generation ? t(" · 讀取自先前的連線"," · Read under a previous connection") : '';
    this.editorPath.textContent = `${this.file?.path || t("尚未開啟檔案","No file open")}${changed ? t(" · 尚未儲存"," · Unsaved") : ''}${earlier}`;
    this.updateEditorDocuments(); // device-files.js: Save button and tabs
  }
  buildLauncher(body) {
    const form = element('form', undefined, 'command-form');
    const cwd = element('input'); cwd.value = this.entry.info?.home || '/'; cwd.required = true; cwd.setAttribute('aria-label', t("工作目錄","Working directory"));
    const command = element('textarea', undefined, 'code-input'); command.required = true; command.placeholder = 'uname -a'; command.setAttribute('aria-label', t("Shell 命令","Shell command"));
    const submit = element('button', t("執行","Run"), 'primary'); submit.type = 'submit';
    const output = element('pre', '', 'output'); output.setAttribute('aria-label', t("命令輸出","Command output"));
    this.commandCwd = cwd; this.commandInput = command;
    form.append(element('label', t("工作目錄","Working directory")), cwd, element('label', t("Shell 命令","Shell command")), command, submit);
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
    const list = element('div', '', 'file-list device-files'); this.processList = list;
    const refresh = () => this.task('processes', async (rpc, generation) => {
      const result = await rpc('processes'); if (generation !== this.entry.generation) return;
      list.replaceChildren();
      for (const process of result.rows) {
        const row = element('div', undefined, 'device-file-row'); row.append(element('span', `${process.pid} · ${process.name}`, 'device-file-name'), element('small', `${process.state} · ${bytes(process.residentBytes ?? process.virtualBytes ?? 0)} ${process.residentBytes !== undefined ? 'RSS' : 'VM'}`));
        row.append(button(t("終止","Terminate"), () => generation !== this.entry.generation ? undefined : this.task('processes', async action => {
          if (!await ask(t("終止程序？","Terminate this process?"), `${this.entry.profile.label} · PID ${process.pid} · ${process.name}`, { danger: true, confirm: 'SIGTERM' })) return;
          if (generation !== this.entry.generation) return;
          await action('terminate', { pid: process.pid, startTime: process.startTime }); row.remove();
        }))); list.append(row);
      }
      this.tools.get('processes').status.textContent = t("{count} 個程序 · {time}","{count} processes · {time}",{count:result.rows.length,time:date(result.fetchedAt)});
    });
    body.append(button(t("重新整理","Refresh"), refresh), list); if (this.online) queueMicrotask(refresh);
  }
  updateTerminalLogin() {
    if (!this.serialLoginHelp) return;
    const waiting = this.entry.state === 'serial-login';
    this.serialLoginHelp.hidden = !waiting;
    this.serialProbe.hidden = !waiting;
    this.serialConsole.hidden = !(this.entry.profile.type === 'serial' && this.online);
  }
  buildConsoleLog() {
    const panel = element('div', undefined, 'console-log-panel'); panel.hidden = true;
    const path = element('small', '', 'console-log-path'), view = element('pre', '', 'output console-log-view');
    view.setAttribute('aria-label', t("主控台紀錄（唯讀）","Console log (read-only)")); view.tabIndex = 0;
    const keep = element('input'); keep.type = 'checkbox'; keep.checked = desktopPrefs.value.serialConsoleLog !== false;
    keep.onchange = () => { desktopPrefs.value.serialConsoleLog = keep.checked; storeDesktopSettings(); };
    const keepLabel = element('label', undefined, 'console-log-keep'); keepLabel.append(keep, ' ', t("保留主控台紀錄","Keep console log"));
    const note = element('small', t("僅涵蓋主控台／登入階段；啟用 Serial GUI 後不再記錄。紀錄以 0600 權限儲存在本機。","Covers the console/login phase only; logging stops once Serial GUI takes over. Stored locally with 0600 permissions."));
    const refresh = async () => {
      try {
        const [info, tail] = await Promise.all([api['console-log-info']({ id: this.id }), api['console-log-tail']({ id: this.id })]);
        path.textContent = `${info.path} · ${bytes(info.size)}`; keep.checked = info.enabled;
        view.textContent = tail.text || t("（尚無紀錄）","(No log yet)");
        if (tail.truncated) view.textContent = `${t("…（僅顯示最後 256 KiB）","… (showing the last 256 KiB)")}\n${view.textContent}`;
        view.scrollTop = view.scrollHeight;
      } catch (error) { toast(error.message, true); }
    };
    const clear = async () => {
      if (!await ask(t("清除主控台紀錄？","Clear the console log?"), t("將刪除此裝置已儲存的主控台紀錄（含輪替檔），無法復原。","This deletes the saved console log for this device, including the rotated file. This cannot be undone."), { danger: true, confirm: t("清除","Clear") })) return;
      try { await api['console-log-clear']({ id: this.id }); } catch (error) { toast(error.message, true); }
      await refresh();
    };
    const reveal = () => api['console-log-reveal']({ id: this.id }).catch(error => toast(error.message, true));
    const actions = element('div', undefined, 'app-toolbar');
    const revealButton = button(t("在 Finder 顯示","Reveal in Finder"), reveal); revealButton.dataset.needs = 'reveal-in-finder';
    actions.append(button(t("重新整理","Refresh"), refresh), button(t("清除","Clear"), clear), revealButton, keepLabel);
    panel.append(actions, path, view, note); this.consoleLog = { panel, refresh };
    return panel;
  }
  toggleConsoleLog() {
    const { panel, refresh } = this.consoleLog; panel.hidden = !panel.hidden;
    if (!panel.hidden) refresh(); else this.fit.fit();
  }
  buildTerminal(body) {
    const bar = element('div', undefined, 'app-toolbar');
    bar.append(button(t("開啟 Shell","Open Shell"), () => this.task('terminal', async rpc => { await rpc('terminal-open'); this.fit.fit(); this.term.focus(); })), button(t("已登入，啟用 Serial GUI","Logged In — Enable Serial GUI"), () => this.task('terminal', async rpc => { const probed = await rpc('serial-probe'); this.adoptTransition(probed); await refreshDevices(); if (this.online && this.entry.generation === probed?.session?.generation) this.open('files'); })));
    bar.children[0].disabled = this.entry.profile.type === 'local';
    this.serialProbe = bar.children[1];
    this.serialConsole = button(t("回到主控台","Back to Console"), () => this.backToConsole()); bar.append(this.serialConsole);
    this.serialLoginHelp = element('p', t("Serial 已連接，等待登入。請在下方終端機登入裝置（若沒有提示，可按 Enter）；看到 Shell 提示符後，按「已登入，啟用 Serial GUI」。","Serial connected. Log in using the terminal below (press Enter if no prompt appears). At the shell prompt, select “Logged In — Enable Serial GUI”."), 'serial-login-help');
    this.serialLoginHelp.setAttribute('role', 'status');
    this.updateTerminalLogin();
    if (this.entry.profile.type === 'local') bar.append(element('span', t("本機 Mac 請使用執行命令。","Use Run Command on this Mac.")));
    if (this.entry.profile.type === 'serial') bar.append(button(t("主控台紀錄","Console log"), () => this.toggleConsoleLog()));
    const node = element('div', undefined, 'terminal'); body.append(this.serialLoginHelp, bar);
    if (this.entry.profile.type === 'serial') body.append(this.buildConsoleLog());
    body.append(node);
    this.term = new Terminal({ cursorBlink: true, fontSize: 13, scrollback: 5000 }); this.cursorBlink = idleCursorBlink(this.term); const terminalWindow = windows.windows.get(this.tools.get('terminal')?.id); if (terminalWindow) { const closed = terminalWindow.onClose; terminalWindow.onClose = () => { closed?.(); this.cursorBlink.stop(); }; } this.fit = new FitAddon.FitAddon(); this.term.loadAddon(this.fit); this.term.open(node);
    this.term.onData(data => { this.cursorBlink.touch(); return this.rpc('terminal-write', data).catch(error => { this.tools.get('terminal').status.textContent = error.message; }); });
    this.term.onResize(size => { if (this.entry.state !== 'disconnected') this.rpc('terminal-resize', size).catch(() => {}); });
    this.observer = new ResizeObserver(() => { if (!this.tools.get('terminal').node.hidden) this.fit.fit(); }); this.observer.observe(node);
  }
}
api.subscribe('devices-changed', () => refreshDevices().catch(error => toast(error.message, true)));
api.subscribe('device-terminal', event => deviceApps.runtimes.get(event.id)?.terminalOutput(event));
refreshDevices().catch(error => toast(error.message, true));

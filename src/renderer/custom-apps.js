'use strict';
const customApps = { entries: [], runtimes: new Map(), revision: 0, editing: null, preview: null, previewRevision: 0, baseline: '', busy: false };
let customExecuting = false;
const preferenceWriters = new Set();
function rememberCustomField(field) { return field.remember !== false && !field.sensitive && field.kind !== 'password' && !['password', 'passphrase', 'token', 'secret', 'api_key', 'apikey', 'credential'].some(word => field.id.toLowerCase().includes(word)); }
async function flushCustomPreferences() { await Promise.all([...preferenceWriters].map(runtime => runtime.flushPreferences())); }
const customTemplates = {
  log: {
    version: 1, name: t("日誌查看器", "Log viewer"), icon: 'terminal', description: t("讀取指定日誌的最後幾行。", "Read the last lines of a specified log file."), targets: { device: t("日誌所在裝置", "Log device") },
    inputs: [{ id: 'path', label: t("日誌絕對路徑", "Absolute log path"), kind: 'text', default: '', required: true }, { id: 'lines', label: t("最後幾行", "Number of last lines"), kind: 'number', default: '100', required: true, min: 1, max: 5000 }],
    implementation: { read: { logs: { target: 'device', program: 'sh', args: ['-c', t('case "$1" in /*) ;; *) printf "請使用絕對路徑" >&2; exit 2;; esac\ntail -n "$2" "$1"', 'case "$1" in /*) ;; *) printf "Use an absolute path" >&2; exit 2;; esac\ntail -n "$2" "$1"'), 'log-viewer', '{{path}}', '{{lines}}'], parser: 'text', timeout_seconds: 15 } }, write: {} },
    views: [{ label: t("日誌", "Logs"), kind: 'output', source: 'logs' }], actions: [], refresh_seconds: 5, read_on_open: true,
  },
  notes: {
    version: 1, name: t("測試筆記", "Test notes"), icon: 'editor', description: t("在自行指定的檔案追加文字，完成後重新讀取。", "Append text to a file you specify, then read it again."), targets: { reader: t("讀取裝置", "Read device"), writer: t("寫入裝置", "Write device") },
    inputs: [{ id: 'path', label: t("筆記絕對路徑", "Absolute notes path"), kind: 'text', default: '', required: true }, { id: 'content', label: t("追加內容", "Text to append"), kind: 'textarea', default: '', required: false }],
    implementation: {
      read: { notes: { target: 'reader', program: 'sh', args: ['-c', t('case "$1" in /*) ;; *) exit 2;; esac\nif [ -f "$1" ]; then tail -n 200 "$1"; else printf "尚未建立筆記\\n"; fi', 'case "$1" in /*) ;; *) exit 2;; esac\nif [ -f "$1" ]; then tail -n 200 "$1"; else printf "No notes yet\\n"; fi'), 'notes', '{{path}}'], parser: 'text', timeout_seconds: 15 } },
      write: { append: { target: 'writer', program: 'sh', args: ['-c', 'case "$1" in /*) ;; *) exit 2;; esac\nprintf "%s\\n" "$2" >> "$1"', 'notes', '{{path}}', '{{content}}'], parser: 'text', timeout_seconds: 15 } },
    },
    views: [{ label: t("筆記內容", "Notes"), kind: 'output', source: 'notes' }], actions: [{ id: 'append', label: t("追加筆記", "Append note"), operation: 'append', refresh: ['notes'] }], refresh_seconds: 0, read_on_open: false,
  },
  blank: {
    version: 1, name: t("我的 App", "My app"), icon: 'launcher', description: '', targets: { device: t("操作裝置", "Target device") }, inputs: [],
    implementation: { read: { info: { target: 'device', program: 'uname', args: ['-a'], parser: 'text', timeout_seconds: 10 } }, write: {} },
    views: [{ label: t("系統資訊", "System information"), kind: 'text', source: 'info' }], actions: [], refresh_seconds: 0, read_on_open: true,
  },
};
function customDefinition() { return JSON.parse($('#custom-json').value); }
function customSetDirty() {
  window.customDraftDirty = $('#custom-json').value !== customApps.baseline;
  $('#custom-dirty').textContent = window.customDraftDirty ? t("尚未儲存", "Unsaved") : t("已儲存", "Saved"); api['custom-dirty'](window.customDraftDirty).catch(error => toast(error.message, true));
}
function customClearPreview() {
  customApps.previewRevision++; customApps.preview?.dispose(); customApps.preview = null;
}
function customDraftChanged() {
  customSetDirty();
  customClearPreview();
  $('#custom-preview-body').replaceChildren(element('p', t("定義已變更，按「套用預覽」檢查畫面。", "Definition changed. Click “Apply preview” to check the layout."), 'muted'));
}
function customShowDefinition(definition) {
  $('#custom-json').value = JSON.stringify(definition, null, 2);
  $('#custom-name').value = definition.name; $('#custom-icon').value = definition.icon;
}
async function customOpenEditor(entry = null, definition = null) {
  if (customApps.busy || customApps.preview?.busy) { toast(t("試跑或儲存中，請稍候", "Testing or saving. Please wait.")); return; }
  if (window.customDraftDirty && !await ask(t("放棄目前的 App 變更？", "Discard current app changes?"), t("尚未儲存的定義將會遺失。", "Unsaved definition changes will be lost."), { danger: true, confirm: t("放棄", "Discard"), scope: t("自訂 App", "Custom app") })) return;
  customClearPreview(); customApps.editing = entry;
  customShowDefinition(definition || entry?.definition || structuredClone(customTemplates.log));
  customApps.baseline = entry ? $('#custom-json').value : '';
  customSetDirty(); $('#custom-builder-error').textContent = '';
  showView('appbuilder'); await customApplyPreview();
}
async function customApplyPreview() {
  if (customApps.busy || customApps.preview?.busy) { toast(t("試跑或儲存中，請稍候", "Testing or saving. Please wait.")); return; }
  const revision = ++customApps.previewRevision;
  const draft = $('#custom-json').value;
  const current = () => revision === customApps.previewRevision && draft === $('#custom-json').value;
  $('#custom-builder-error').textContent = '';
  try {
    const definition = await api['custom-validate'](JSON.parse(draft));
    if (!current() || customApps.busy || customApps.preview?.busy) return;
    customApps.preview?.dispose();
    $('#custom-name').value = definition.name; $('#custom-icon').value = definition.icon;
    const runtime = new CustomRuntime(definition, null, $('#custom-preview-body'), true);
    customApps.preview = runtime; await runtime.mount();
  } catch (error) { if (current()) $('#custom-builder-error').textContent = error.message; }
}
// While a preview runs, the App builder's definition and the controls that would replace the preview are locked.
function customLockBuilder(locked) { $('#custom-json').readOnly = locked; for (const id of ['custom-name', 'custom-icon', 'custom-save', 'custom-preview', 'custom-use-template']) $(`#${id}`).disabled = locked; }
function customAppIcon(definition) { const icon = element('i'); drawIcon(icon, definition.icon); return icon; }
async function customRefresh() {
  const revision = ++customApps.revision, entries = await api['custom-list']();
  if (revision !== customApps.revision) return;
  for (const [id, runtime] of customApps.runtimes) {
    const saved = entries.find(entry => entry.id === id);
    if (!saved || saved.revision !== runtime.saved.revision) {
      runtime.dispose(); windows.unregister(`custom-${id}`); customApps.runtimes.delete(id);
    }
  }
  customApps.entries = entries; customRenderLibrary();
}
function customRenderLibrary() {
  const list = $('#custom-list'), filter = $('#custom-search').value.toLocaleLowerCase(); list.replaceChildren();
  for (const entry of customApps.entries.filter(entry => `${entry.definition.name} ${entry.definition.description}`.toLocaleLowerCase().includes(filter))) {
    const definition = entry.definition, row = element('article', undefined, 'webapp-row'); row.dataset.customApp = entry.id;
    const info = element('div', undefined, 'webapp-info');
    info.append(element('strong', definition.name), element('small', definition.description || t("自訂裝置應用", "Custom device app")), element('small', t('{reads} 個讀取 · {writes} 個修改', '{reads} reads · {writes} writes', {reads:Object.keys(definition.implementation.read).length,writes:Object.keys(definition.implementation.write).length})));
    const actions = element('div', undefined, 'webapp-actions');
    actions.append(button(t("開啟", "Open"), () => customOpenApp(entry), 'primary'), button(t("編輯", "Edit"), () => customOpenEditor(entry)), button(t("複製", "Duplicate"), () => customOpenEditor(null, { ...structuredClone(definition), name: t('{name} 副本', '{name} copy', {name:definition.name}) })), button(t("匯出", "Export"), () => work(t("匯出 App…", "Exporting app…"), () => api['custom-export']({ id: entry.id }))), button(t("移除", "Remove"), async () => {
      if (customApps.runtimes.get(entry.id)?.busy) { toast(t("App 執行中，請稍候", "App is running. Please wait.")); return; }
      if (!await ask(t('移除「{name}」？', 'Remove “{name}”?', {name:definition.name}), t("移除定義與桌面入口，裝置上的檔案不會刪除。", "Remove the definition and desktop shortcut. Files on the device will be kept."), { danger: true, confirm: t("移除", "Remove"), scope: t("自訂 App", "Custom app") })) return;
      await work(t("移除 App…", "Removing app…"), async () => { await customApps.runtimes.get(entry.id)?.flushPreferences(); await api['custom-remove']({ id: entry.id, revision: entry.revision }); await customRefresh(); });
    }));
    row.append(customAppIcon(definition), info, actions); list.append(row);
  }
  if (!list.childElementCount) list.append(element('p', filter ? t("沒有符合的 App。", "No matching apps.") : t("建立自己的工具。從日誌查看器開始，或匯入 App 定義檔。", "Build your own tools. Start with the log viewer or import an app definition."), 'webapp-empty'));
  $('#custom-count').textContent = t('{count} 個 App', '{count} apps', {count:customApps.entries.length});
  $('#custom-shortcuts').replaceChildren();
  for (const entry of customApps.entries) {
    const shortcut = button('', () => {}, 'desktop-file shortcut'); shortcut.dataset.view = `custom-${entry.id}`; shortcut.title = entry.definition.name; shortcut.setAttribute('aria-label', entry.definition.name);
    shortcut.append(customAppIcon(entry.definition), element('span', entry.definition.name));
    shortcut.addEventListener('dblclick', () => customOpenApp(entry)); shortcut.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); customOpenApp(entry); } });
    $('#custom-shortcuts').append(shortcut);
  }
  windows.syncDock();
}
async function customOpenApp(entry) {
  const id = `custom-${entry.id}`;
  const existing = customApps.runtimes.get(entry.id);
  if (existing?.mountFailed) {
    // The form was never enabled. Retry opening rather than reusing a half-initialized window.
    existing.dispose(); windows.unregister(id); customApps.runtimes.delete(entry.id);
  } else if (existing) {
    const reopening = !windows.windows.get(id).open;
    windows.open(id);
    if (reopening) {
      existing.stopped = false;
      if (existing.preferencesReady) { await existing.loadContext(); existing.resumeReads(); }
    }
    return;
  }
  const node = element('section', undefined, 'app-window'); node.id = `view-${id}`; node.hidden = true; node.setAttribute('role', 'dialog'); node.setAttribute('aria-label', entry.definition.name);
  const content = element('div', undefined, 'window-content custom-runtime-window'); node.append(content); $('#window-layer').append(node);
  windows.register(id, entry.definition.name, entry.definition.icon, node);
  const runtime = new CustomRuntime(entry.definition, entry, content, false); customApps.runtimes.set(entry.id, runtime);
  const frame = windows.windows.get(id);
  const unlock = () => { runtime.busy = false; if (runtime.preferencesReady && !runtime.disposed) runtime.setControlsDisabled(false); };
  frame.beforeClose = async () => {
    if (runtime.busy) { toast(t("操作執行中，請等待結果後關閉", "An operation is running. Wait for the result before closing.")); return false; }
    runtime.busy = true; clearTimeout(runtime.timer);
    if (runtime.preferencesReady) runtime.setControlsDisabled(true);
    try { await runtime.flushPreferences(); return true; }
    catch (error) { unlock(); runtime.schedule(); toast(error.message, true); return false; }
  };
  frame.onClose = () => { runtime.stop(); unlock(); }; windows.open(id);
  try { await runtime.mount(); } catch (error) {
    runtime.mountFailed = true;
    if (runtime.status) runtime.status.textContent = error.message;
    toast(error.message, true);
  }
}
class CustomRuntime {
  constructor(definition, saved, root, preview) {
    this.definition = definition; this.saved = saved; this.root = root; this.preview = preview;
    this.inputs = new Map(); this.bindings = new Map(); this.outputs = new Map(); this.sequence = 0; this.busy = false; this.disposed = false; this.stopped = false; this.context = null; this.timer = null;
    this.contextRequest = 0; this.saveChain = Promise.resolve(); this.saveNumber = 0; this.saveError = null; this.preferencesReady = false; this.pauseAuto = false; this.initialBindings = {};
    this.mountFailed = false; this.resettingPreferences = false;
  }
  async mount() {
    this.root.replaceChildren();
    const form = element('form', undefined, 'custom-runtime-form'); this.form = form;
    if (this.definition.description) form.append(element('p', this.definition.description, 'muted'));
    const targets = element('div', undefined, 'custom-targets');
    for (const [id, label] of Object.entries(this.definition.targets)) {
      const field = element('label', label), select = element('select'); select.dataset.target = id; select.setAttribute('aria-label', label);
      select.append(new Option(t("選擇裝置…", "Select device…"), '')); field.append(select, button(t("連線…", "Connect…"), () => { const profile = this.context?.profiles.find(profile => profile.id === select.value); if (profile) openConnect(profile); else if (!select.value) openConnect(); else toast(select.value === 'local' ? t("這台 Mac 不需要建立連線", "This Mac does not require a connection") : t("找不到原連線設定，請重新綁定裝置", "Original connection profile not found. Bind a device again.")); })); targets.append(field); this.bindings.set(id, select);
      select.addEventListener('change', async () => { this.invalidate(t("操作裝置已變更，請重新讀取。", "Target device changed. Read again to update.")); this.persistPreferences(); await this.loadContext(); if (!this.preview && this.definition.read_on_open && this.ready()) this.readAll(); });
    }
    form.append(targets);
    const inputs = element('div', undefined, 'custom-fields');
    for (const field of this.definition.inputs) {
      const label = element('label', field.label), input = element(field.kind === 'textarea' ? 'textarea' : 'input');
      if (field.kind !== 'textarea') input.type = field.kind === 'number' ? 'number' : field.kind === 'password' || field.sensitive ? 'password' : 'text';
      input.value = field.default; input.required = field.required; input.dataset.field = field.id; input.setAttribute('aria-label', field.label); input.maxLength = 8192;
      if (field.min != null) input.min = field.min; if (field.max != null) input.max = field.max;
      input.addEventListener('input', () => { this.invalidate(t("參數已變更，請重新讀取。", "Parameters changed. Read again to update.")); this.persistPreferences(); });
      if (!rememberCustomField(field)) label.append(element('small', t("不記住此欄位", "This field is not saved"), 'muted'));
      label.append(input); inputs.append(label); this.inputs.set(field.id, input);
    }
    form.append(inputs);
    const toolbar = element('div', undefined, 'custom-actions');
    this.refresh = element('button', this.preview ? t("試跑讀取", "Test read") : t("重新讀取", "Read again"), 'primary'); this.refresh.type = 'submit'; this.refresh.dataset.customRead = '';
    toolbar.append(this.refresh);
    for (const action of this.definition.actions) {
      const control = button(action.label, () => this.write(action)); control.dataset.customAction = action.id; toolbar.append(control);
    }
    this.auto = element('input'); this.auto.type = 'checkbox'; this.auto.dataset.customAuto = '';
    this.interval = element('input'); this.interval.type = 'number'; this.interval.min = 5; this.interval.max = 3600; this.interval.required = true; this.interval.value = Math.max(5, this.definition.refresh_seconds); this.interval.dataset.customInterval = ''; this.interval.setAttribute('aria-label', t("更新間隔秒數", "Refresh interval in seconds"));
    if (!this.preview) {
      const label = element('label', t("自動更新", "Auto refresh")); label.prepend(this.auto); toolbar.append(label, this.interval, element('span', t("秒", "seconds")));
      toolbar.append(button(t("恢復使用設定", "Reset preferences"), () => this.resetPreferences()));
      this.auto.addEventListener('change', () => { this.pauseAuto = false; this.persistPreferences(); this.schedule(); });
      this.interval.addEventListener('input', () => { this.pauseAuto = false; this.persistPreferences(); this.schedule(); });
    }
    form.append(toolbar); form.addEventListener('submit', event => { event.preventDefault(); this.readAll(); });
    this.status = element('p', t("選擇裝置並填入參數後即可執行。", "Select devices and fill in the parameters to run."), 'custom-status'); this.status.setAttribute('role', 'status');
    this.root.append(form, this.status);
    for (const view of this.definition.views) {
      const panel = element('section', undefined, 'custom-output-panel'); panel.append(element('h3', view.label));
      const body = element('div', t("尚未讀取", "Not read yet"), 'custom-result'); body.dataset.source = view.source;
      panel.append(body); this.root.append(panel);
      if (!this.outputs.has(view.source)) this.outputs.set(view.source, []);
      this.outputs.get(view.source).push({ view, body });
    }
    this.actionResult = element('div', undefined, 'custom-action-result'); this.root.append(this.actionResult);
    this.preferenceStatus = element('p', this.preview ? t("預覽值不保存", "Preview values are not saved") : t("正在還原使用設定…", "Restoring preferences…"), 'custom-preference-status'); this.preferenceStatus.setAttribute('role', 'status'); this.root.append(this.preferenceStatus);
    this.setControlsDisabled(true);
    let changed = false;
    if (!this.preview) {
      const loaded = await api['custom-state-load']({ id: this.saved.id, revision: this.saved.revision });
      if (this.disposed) return;
      changed = loaded.definition_changed; this.initialBindings = loaded.preferences.bindings;
      for (const [id, input] of this.inputs) if (Object.hasOwn(loaded.preferences.parameters, id)) input.value = loaded.preferences.parameters[id];
      this.auto.checked = loaded.preferences.auto_refresh; this.interval.value = loaded.preferences.refresh_seconds;
      this.preferenceStatus.textContent = changed ? t("App 定義已更新，請確認設定後手動讀取。", "App definition updated. Check the settings, then read manually.") : t("使用設定會自動儲存", "Preferences are saved automatically");
    }
    await this.loadContext();
    if (this.disposed) return;
    if (!this.context) throw new Error(t("無法載入裝置設定，已保留原使用設定。", "Could not load device settings. Existing preferences were preserved."));
    this.preferencesReady = true;
    if (!this.preview) preferenceWriters.add(this);
    if (!this.busy) {
      this.setControlsDisabled(false);
      if (!changed) this.resumeReads();
    }
  }
  setControlsDisabled(disabled) { for (const control of this.form.querySelectorAll('input, textarea, select, button')) control.disabled = disabled; }
  preferenceSnapshot() {
    return { bindings: Object.fromEntries([...this.bindings].filter(([,input]) => input.value).map(([id,input]) => [id,input.value])), parameters: Object.fromEntries(this.definition.inputs.filter(rememberCustomField).map(field => [field.id,this.inputs.get(field.id).value])), auto_refresh: this.auto.checked, refresh_seconds: Number(this.interval.value) };
  }
  persistPreferences() {
    if (this.preview || !this.preferencesReady || this.disposed || this.resettingPreferences) return this.saveChain;
    const snapshot = this.preferenceSnapshot(), number = ++this.saveNumber;
    this.preferenceStatus.textContent = t("正在儲存使用設定…", "Saving preferences…");
    this.saveChain = this.saveChain.then(() => api['custom-state-save']({ id: this.saved.id, revision: this.saved.revision, preferences: snapshot })).then(() => {
      if (number === this.saveNumber) { this.saveError = null; this.preferenceStatus.textContent = t("使用設定已儲存", "Preferences saved"); }
    }).catch(error => { if (number === this.saveNumber) { this.saveError = error; this.preferenceStatus.textContent = t('未能儲存：{error}', 'Could not save: {error}', {error:error.message}); } });
    return this.saveChain;
  }
  async flushPreferences() {
    await this.saveChain;
    if (this.disposed) { preferenceWriters.delete(this); return; }
    if (this.saveError) { await this.persistPreferences(); if (this.saveError) throw this.saveError; }
  }
  async resetPreferences() {
    if (this.preview || this.busy || !this.preferencesReady || this.disposed) return;
    this.busy = true; this.resettingPreferences = true; clearTimeout(this.timer); this.setControlsDisabled(true);
    // Serialize reset after prior saves; don't let new form saves undo it while it is in flight.
    this.saveChain = this.saveChain.then(async () => {
      await api['custom-state-reset']({ id: this.saved.id, revision: this.saved.revision });
      this.saveError = null;
      if (this.disposed) return;
      this.initialBindings = {}; for (const select of this.bindings.values()) select.value = '';
      for (const field of this.definition.inputs) this.inputs.get(field.id).value = field.default;
      this.auto.checked = false; this.interval.value = Math.max(5, this.definition.refresh_seconds); this.pauseAuto = true;
      this.invalidate(t("已恢復預設值，請重新選擇裝置。", "Defaults restored. Select devices again.")); this.preferenceStatus.textContent = t("已清除記住的使用設定", "Saved preferences cleared");
    }).catch(error => toast(error.message, true));
    try { await this.saveChain; }
    finally {
      this.busy = false; this.resettingPreferences = false;
      if (!this.disposed) { this.setControlsDisabled(false); this.schedule(); }
    }
  }
  async loadContext() {
    const request = ++this.contextRequest;
    try {
      const context = await api['custom-context'](); if (this.disposed || request !== this.contextRequest) return;
      this.context = context;
      for (const [id, select] of this.bindings) {
        const value = Object.hasOwn(this.initialBindings, id) ? this.initialBindings[id] : select.value;
        select.replaceChildren(new Option(t("選擇裝置…", "Select device…"), ''));
        const advanced = element('optgroup'); advanced.label = t("進階 · 本機", "Advanced · Local");
        if (context.local) advanced.append(new Option(t("這台 Mac", "This Mac"), 'local'));
        for (const profile of context.profiles) {
          const label = `${profile.label}${profile.type === 'ssh' ? ` :${profile.port || 22}` : ''} · ${context.sessions[profile.id] !== undefined ? t("已連線", "Connected") : t("未連線", "Disconnected")}`;
          if (profile.type === 'local') advanced.append(new Option(label, profile.id));
          else select.append(new Option(label, profile.id));
        }
        if (advanced.children.length) select.append(advanced);
        if (value && ![...select.options].some(option => option.value === value)) select.append(new Option(t("原裝置設定不存在，請重新綁定", "Original device profile not found. Bind a device again."), value));
        select.value = value;
      }
      this.initialBindings = {};
      if ([...this.bindings.values()].some(select => select.value && select.value !== 'local' && context.sessions[select.value] === undefined)) this.status.textContent = t("原裝置尚未連線。綁定已保留，請連接原裝置後再讀取。", "Original device is disconnected. Binding preserved; reconnect the device before reading.");
    } catch (error) { if (!this.disposed) this.status.textContent = error.message; }
  }
  ready() { return Boolean(this.context) && [...this.bindings.values()].every(input => input.value === 'local' ? this.context.local : input.value && this.context.sessions[input.value] !== undefined) && [...this.inputs.values()].every(input => input.checkValidity()) && this.interval.checkValidity(); }
  resumeReads() {
    if (this.preview || this.stopped || this.disposed || !this.preferencesReady || !this.ready()) return;
    if (this.definition.read_on_open || this.auto.checked) this.readAll();
  }
  invalidate(message) {
    this.sequence++; clearTimeout(this.timer); this.status.textContent = message; this.status.classList.add('stale');
    for (const panels of this.outputs.values()) for (const { body } of panels) body.classList.add('stale');
  }
  async connectionChanged() {
    const before = this.context?.sessions || {};
    await this.loadContext();
    const after = this.context?.sessions || {};
    const affected = [...this.bindings.values()].some(select => select.value && select.value !== 'local' && before[select.value] !== after[select.value]);
    if (affected) { this.invalidate(t("連線已變更；綁定已保留，等待原裝置連線。", "Connection changed; binding preserved. Waiting for the original device to reconnect.")); this.pauseAuto = true; this.resumeReads(); }
  }

  async request(source, operation) {
    const command = `custom-${this.preview ? 'preview-' : ''}${source}`;
    const payload = { operation, parameters: Object.fromEntries([...this.inputs].map(([id, input]) => [id, input.value])), bindings: Object.fromEntries([...this.bindings].map(([id, input]) => [id, input.value])), generations: this.context.sessions };
    if (this.preview) payload.definition = this.definition; else { payload.id = this.saved.id; payload.revision = this.saved.revision; }
    return api[command](payload);
  }
  async perform(fn, automatic = false) {
    if (api.languageChanging()) { this.schedule(); return; }
    if (this.disposed || this.stopped || this.busy || customExecuting) { if (!automatic && !this.disposed) this.status.textContent = t("App 操作執行中，請稍候。", "An app operation is in progress. Please wait."); this.schedule(); return; }
    if (!this.ready()) { if (!automatic) { this.form.reportValidity(); this.status.textContent = t("請連接所選裝置，並確認表單值與更新間隔。", "Connect the selected devices and check the form values and refresh interval."); } return; }
    if (!automatic) this.persistPreferences();
    this.busy = true; customExecuting = true; clearTimeout(this.timer); this.sequence++;
    if (this.preview) customLockBuilder(true);
    const sequence = this.sequence;
    this.setControlsDisabled(true);
    this.status.textContent = t("執行中…", "Running…"); this.status.classList.remove('stale');
    try { await fn(sequence); }
    catch (error) { if (!this.disposed && sequence === this.sequence) { this.status.textContent = t('執行失敗：{error}', 'Failed: {error}', {error:error.message}); this.status.classList.add('stale'); this.pauseAuto = true; for (const panels of this.outputs.values()) for (const { body } of panels) body.classList.add('stale'); } }
    finally { this.busy = false; customExecuting = false; if (this.preview) customLockBuilder(false); if (!this.disposed) { this.setControlsDisabled(false); this.schedule(); } }
  }
  async readSources(sources, sequence) {
    for (const source of sources) {
      if (this.disposed || sequence !== this.sequence) return;
      const response = await this.request('read', source); if (this.disposed || sequence !== this.sequence) return;
      for (const { view, body } of this.outputs.get(source) || []) this.renderResult(body, view.kind, response.result);
      const result = response.result;
      if (result.code !== 0 || result.parse_error) throw new Error(result.parse_error || t('EXIT {code}：{error}', 'EXIT {code}: {error}', {code:result.code,error:result.stderr || t('命令未成功', 'Command failed')}));
      this.status.textContent = t('已更新 · {time} · {target}', 'Updated · {time} · {target}', {time:new Date(result.finished_at).toLocaleTimeString(uiLocale()),target:response.target === 'local' ? t('這台 Mac', 'This Mac') : t('已連線裝置', 'Connected device')});
    }
  }
  readAll(automatic = false) { if (!automatic) this.pauseAuto = false; return this.perform(sequence => this.readSources([...new Set(this.definition.views.map(view => view.source))], sequence), automatic); }
  write(action) {
    return this.perform(async sequence => {
      if (action.confirmation && !await ask(action.label, action.confirmation, { confirm: t("執行", "Run"), scope: t("自訂 App", "Custom app") })) { this.status.textContent = t("已取消", "Cancelled"); return; }
      if (this.disposed || sequence !== this.sequence) return;
      const response = await this.request('write', action.operation); if (this.disposed || sequence !== this.sequence) return;
      this.renderResult(this.actionResult, 'output', response.result);
      if (response.result.code !== 0 || response.result.parse_error) throw new Error(response.result.parse_error || t('EXIT {code}：{error}', 'EXIT {code}: {error}', {code:response.result.code,error:response.result.stderr}));
      this.status.textContent = t('{action} 已完成', '{action} completed', {action:action.label});
      await this.readSources(action.refresh, sequence);
    });
  }
  renderResult(body, kind, result) {
    body.replaceChildren(); body.classList.remove('stale'); const data = result.data;
    if (result.code === 0 && !result.parse_error && kind === 'table') {
      if (!Array.isArray(data) || data.some(row => !row || typeof row !== 'object' || Array.isArray(row))) throw new Error(t("表格需要 JSON 物件陣列", "Tables require an array of JSON objects"));
      const table = element('table'), head = element('thead'), tr = element('tr'), rows = element('tbody');
      const columns = [...new Set(data.slice(0, 500).flatMap(row => Object.keys(row)))].slice(0, 30);
      for (const key of columns) tr.append(element('th', key)); head.append(tr);
      for (const row of data.slice(0, 500)) { const line = element('tr'); for (const key of columns) line.append(element('td', typeof row[key] === 'object' ? JSON.stringify(row[key]) : String(row[key] ?? ''))); rows.append(line); }
      table.append(head, rows); body.append(table); if (data.length > 500) body.append(element('p', t("畫面顯示前 500 筆；完整輸出見下方。", "Showing the first 500 rows; see the full output below.")));
      if (!data.length) body.append(element('p', t("沒有資料。", "No data.")));
    } else if (result.code === 0 && !result.parse_error && kind === 'list') {
      if (!Array.isArray(data)) throw new Error(t("列表需要 lines 或 JSON 陣列", "Lists require lines or a JSON array"));
      const list = element('ul'); for (const item of data.slice(0, 1000)) list.append(element('li', typeof item === 'string' ? item : JSON.stringify(item))); body.append(list);
      if (!data.length) body.append(element('p', t("沒有資料。", "No data.")));
      if (data.length > 1000) body.append(element('p', t("畫面顯示前 1000 筆；完整輸出見下方。", "Showing the first 1,000 items; see the full output below.")));
    } else body.append(element(kind === 'text' ? 'p' : 'pre', typeof data === 'string' ? data : result.parse_error ? result.stdout : JSON.stringify(data, null, 2), 'custom-output'));
    const details = element('details'), summary = element('summary', t('原始輸出 · EXIT {code}', 'Raw output · EXIT {code}', {code:result.code}));
    details.append(summary, element('pre', `stdout\n${result.stdout}\n\nstderr\n${result.stderr}${result.parse_error ? `\n\n${result.parse_error}` : ''}`)); body.append(details);
  }
  schedule() {
    clearTimeout(this.timer);
    if (this.preview || this.disposed || this.stopped || !this.auto?.checked || this.pauseAuto || !this.ready()) return;
    this.timer = setTimeout(() => { if (!this.root.closest('.app-window')?.hidden && !document.hidden) this.readAll(true); else this.schedule(); }, Number(this.interval.value) * 1000);
  }
  stop() { this.stopped = true; this.sequence++; clearTimeout(this.timer); }
  dispose() { this.disposed = true; this.stop(); }
}
$('#custom-create').addEventListener('click', () => customOpenEditor());
$('#custom-import').addEventListener('click', () => work(t("匯入 App…", "Importing app…"), async () => { const definition = await api['custom-import'](); if (definition) await customOpenEditor(null, definition); }));
$('#custom-search').addEventListener('input', customRenderLibrary);
$('#custom-json').addEventListener('input', customDraftChanged);
for (const id of ['custom-name', 'custom-icon']) $(`#${id}`).addEventListener('input', () => {
  try { const definition = customDefinition(); definition.name = $('#custom-name').value; definition.icon = $('#custom-icon').value; $('#custom-json').value = JSON.stringify(definition, null, 2); customDraftChanged(); }
  catch { $('#custom-builder-error').textContent = t("請先修正 JSON 格式，再修改名稱或圖示。", "Fix the JSON syntax before changing the name or icon."); }
});
$('#custom-use-template').addEventListener('click', () => customOpenEditor(null, structuredClone(customTemplates[$('#custom-template').value])));
$('#custom-preview').addEventListener('click', customApplyPreview);
$('#custom-save').addEventListener('click', async () => {
  if (customApps.busy || customApps.preview?.busy) { toast(t("操作執行中，請稍候", "An operation is running. Please wait.")); return; }
  customApps.busy = true; $('#custom-save').disabled = true; $('#custom-json').readOnly = true;
  try {
    await flushCustomPreferences();
    const draft = $('#custom-json').value;
    const saved = await api['custom-save']({ id: customApps.editing?.id, revision: customApps.editing?.revision, definition: JSON.parse(draft) });
    customApps.editing = saved; customApps.baseline = draft; customSetDirty(); await customRefresh(); toast(t("App 已加入桌面", "App added to desktop"));
  } catch (error) { $('#custom-builder-error').textContent = error.message; }
  finally { customApps.busy = false; $('#custom-save').disabled = false; $('#custom-json').readOnly = false; }
});
windows.windows.get('appbuilder').beforeClose = async () => {
  if (customApps.busy || customApps.preview?.busy) { toast(t("操作執行中，請稍候", "An operation is running. Please wait.")); return false; }
  if (window.customDraftDirty && !await ask(t("放棄 App 的未儲存變更？", "Discard unsaved app changes?"), t("App 定義尚未保存。", "The app definition has not been saved."), { danger: true, confirm: t("放棄", "Discard"), scope: t("自訂 App", "Custom app") })) return false;
  customApps.previewRevision++; customApps.busy = true; customLockBuilder(true);
  try {
    await api['custom-dirty'](false); window.customDraftDirty = false; customClearPreview(); return true;
  } catch (error) { toast(error.message, true); return false; }
  finally { customApps.busy = false; customLockBuilder(false); }
};
api.subscribe('custom-changed', () => customRefresh().catch(error => toast(error.message, true)));
api.subscribe('devices-changed', () => { customApps.preview?.connectionChanged(); for (const runtime of customApps.runtimes.values()) runtime.connectionChanged(); });
customRefresh().catch(error => { $('#custom-list').textContent = error.message; $('#custom-count').textContent = t("無法載入", "Could not load"); });

api.subscribe('flush-settings', async () => {
  try { await flushCustomPreferences(); await flushDevicePreferences(); await api['finish-exit'](true); }
  catch (error) { toast(t('設定尚未保存：{error}', 'Settings have not been saved: {error}', {error:error.message}), true); await api['finish-exit'](false).catch(() => {}); }
});

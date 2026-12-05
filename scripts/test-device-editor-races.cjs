'use strict';
// Node-level checks of the file manager, editor, History, Snapshots and Custom Apps with a stub DOM and a
// scripted backend: unsaved text, restores and reloads that race with dialogs or tab switches,
// snapshot comparisons across reconnects, Save As onto another open tab, terminal prefill and
// offline actions. The native UI tests cover the same windows against real devices.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { rendererMap } = require('./operation-names.cjs');

const tick = () => new Promise(resolve => setImmediate(resolve));
async function until(test, label, rounds = 400) {
  for (let i = 0; i < rounds; i++) { if (test()) return; await tick(); }
  throw new Error(`Timed out: ${label}`);
}

class FakeElement {
  constructor(tag) {
    this.tagName = String(tag).toUpperCase(); this.children = []; this.parentElement = null; this.listeners = {};
    this.dataset = {}; this.attributes = {}; this.style = {}; this.className = ''; this.ownText = '';
    this.value = ''; this.hidden = false; this.disabled = false; this.readOnly = false; this.checked = false;
    this.selectionStart = 0; this.selectionEnd = 0;
    const self = this;
    this.classList = {
      add: (...names) => { for (const name of names) if (!self.classes().includes(name)) self.className = `${self.className} ${name}`.trim(); },
      remove: (...names) => { self.className = self.classes().filter(name => !names.includes(name)).join(' '); },
      contains: name => self.classes().includes(name),
      toggle: (name, force) => { const on = force === undefined ? !self.classes().includes(name) : force; if (on) self.classList.add(name); else self.classList.remove(name); return on; },
    };
  }
  // A real <textarea> normalizes CR LF and lone CR to LF whenever its value is set.
  get value() { return this.fieldValue; }
  set value(text) { this.fieldValue = this.tagName === 'TEXTAREA' ? String(text).replace(/\r\n?/g, '\n') : text; }
  classes() { return this.className.split(/\s+/).filter(Boolean); }
  get textContent() { return this.ownText + this.children.map(child => child.textContent).join(''); }
  set textContent(text) { this.children = []; this.ownText = String(text); }
  adopt(node) { if (typeof node === 'string') { const text = new FakeElement('#text'); text.ownText = node; node = text; } node.remove(); node.parentElement = this; return node; }
  append(...nodes) { for (const node of nodes) this.children.push(this.adopt(node)); }
  prepend(...nodes) { this.children.unshift(...nodes.map(node => this.adopt(node))); }
  get childElementCount() { return this.children.length; }
  get options() { return this.descendants().filter(node => node.tagName === 'OPTION'); }
  checkValidity() { return true; }
  replaceChildren(...nodes) { for (const child of this.children) child.parentElement = null; this.children = []; this.ownText = ''; this.append(...nodes); }
  insertBefore(node, ref) { node = this.adopt(node); const index = this.children.indexOf(ref); if (index < 0) this.children.push(node); else this.children.splice(index, 0, node); return node; }
  remove() { if (this.parentElement) { const list = this.parentElement.children, index = list.indexOf(this); if (index >= 0) list.splice(index, 1); this.parentElement = null; } }
  replaceWith(node) { const parent = this.parentElement; if (!parent) return; const index = parent.children.indexOf(this); this.remove(); node = parent.adopt(node); parent.children.splice(index, 0, node); }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name] ?? null; }
  addEventListener(type, listener) { (this.listeners[type] ||= []).push(listener); }
  dispatchEvent(event) { event.target ||= this; for (const listener of this.listeners[event.type] || []) listener.call(this, event); if (typeof this[`on${event.type}`] === 'function') this[`on${event.type}`](event); return true; }
  click() { if (this.disabled) return; this.dispatchEvent({ type: 'click', target: this, shiftKey: false, metaKey: false, ctrlKey: false }); }
  focus() {} select() {} showModal() {} close() {} setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; }
  getBoundingClientRect() { return { left: 0, bottom: 0 }; }
  matches(selector) {
    const match = /^([a-z]+)?((?:\.[\w-]+)*)(?:\[([\w-]+)="([^"]*)"\])?$/i.exec(selector.trim());
    if (!match) return false;
    const [, tag, classes, attribute, value] = match;
    if (tag && this.tagName !== tag.toUpperCase()) return false;
    if (classes && !classes.split('.').filter(Boolean).every(name => this.classes().includes(name))) return false;
    if (attribute) {
      const actual = attribute.startsWith('data-') ? this.dataset[attribute.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] : attribute === 'value' ? this.value : this.attributes[attribute];
      if (actual !== value) return false;
    }
    return true;
  }
  descendants() { return this.children.flatMap(child => [child, ...child.descendants()]); }
  querySelectorAll(selector) {
    if (selector.includes(',')) return [...new Set(selector.split(',').flatMap(part => this.querySelectorAll(part)))];
    const parts = selector.trim().split(/\s+(?![^[]*\])/);
    let scope = [this];
    for (const part of parts) scope = [...new Set(scope.flatMap(node => node.descendants().filter(item => item.matches(part))))];
    return scope;
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  closest() { return null; }
}

function load({ loading = false, preferences } = {}) {
  const backend = { requests: [], history: [], handlers: {}, deviceLists: 0, list: [], subscribers: {} };
  const asks = [], toasts = [], picks = [];
  const windowsStub = {
    windows: new Map(),
    register(id, _title, _icon, node) { this.windows.set(id, { node, open: false }); },
    unregister(id) { this.windows.get(id)?.node.remove(); this.windows.delete(id); },
    syncDock() {},
    restoreRect() {}, open(id) { const w = this.windows.get(id); if (w) w.open = true; },
  };
  // PC-side list reads answer at once; everything else waits for the test to answer it.
  const automatic = { 'history.files': { files: [] }, 'history.versions': { versions: [] }, 'history.snapshots': { snapshots: [] } };
  const pending = (list, request) => new Promise((resolve, reject) => { list.push({ ...request, resolve, reject }); if (request.operation in automatic) resolve(automatic[request.operation]); });
  const api = new Proxy({}, { get(_target, name) {
    if (Object.hasOwn(backend.handlers, name)) return backend.handlers[name];
    if (name === 'subscribe') return (topic, listener) => { (backend.subscribers[topic] ||= []).push(listener); };
    if (name === 'preferences-load') return async () => preferences ?? { version: 1, windows: {}, associations: {} };
    if (name === 'device-list') return async () => { backend.deviceLists++; return structuredClone(backend.list); };
    if (name === 'device-request') return envelope => pending(backend.requests, { operation: envelope.operation, input: envelope.input, generation: envelope.session.generation });
    if (typeof name === 'string' && name.startsWith('device-pick')) return async () => { picks.push(name); return null; };
    if (name === 'history-read' || name === 'history-write') return envelope => pending(backend.history, { kind: name, operation: envelope.operation, input: envelope.input, generation: envelope.session?.generation ?? null });
    return async () => null;
  } });
  const loaded = []; const document = { readyState: loading ? 'loading' : 'complete', addEventListener: (type, listener) => { if (type === 'DOMContentLoaded') loaded.push(listener); }, createElement: tag => new FakeElement(tag), createTextNode: text => text, querySelector: () => new FakeElement('div'), querySelectorAll: () => [], body: new FakeElement('body') };
  const $ = () => { const node = new FakeElement('div'); node.parentElement = new FakeElement('div'); return node; };
  const context = vm.createContext({
    console, setTimeout, clearTimeout, setImmediate, queueMicrotask, structuredClone, Promise, Map, Set, Uint32Array,
    window: { addEventListener() {}, projection: api }, document, api, $,
    uiLocale: () => 'zh-TW',
    t: (zh, _en, params = {}) => zh.replace(/\{([A-Za-z0-9_]+)\}/g, (match, key) => Object.hasOwn(params, key) ? String(params[key]) : match),
    localizeError: message => message,
    toast: (message, error = false) => toasts.push({ message, error }),
    ask: (title, detail, options = {}) => new Promise(resolve => asks.push({ title, detail, options, resolve })),
    work: async (_label, action) => { try { return await action(); } catch (error) { toasts.push({ message: error.message, error: true }); } },
    element(tag, text, className) { const node = document.createElement(tag); if (text !== undefined) node.textContent = text; if (className) node.className = className; return node; },
    button(label, action, className) { const node = context.element('button', label, className); node.type = 'button'; node.addEventListener('click', action); return node; },
    Option: class extends FakeElement { constructor(text, value) { super('option'); this.textContent = text; this.value = value; } },
    Event: class { constructor(type) { this.type = type; } },
    names: { files: 'Files', editor: 'Editor', launcher: 'Run', processes: 'Processes', terminal: 'Terminal' },
    windows: windowsStub,
    bytes: value => `${value} B`, date: value => String(value), join: (dir, name) => `${dir === '/' ? '' : dir}/${name}`,
    parent: value => value.replace(/\/+$/, '').replace(/\/[^/]*$/, '') || '/', drawIcon() {}, drawFileIcon() {},
    displayFileType: type => type, closeMenus() {}, showMenu() {}, openConnect() {}, desktopAction() {}, showView() {},
    openExternalEditor() {}, openExternalCopies() {}, requestAnimationFrame: callback => setImmediate(callback),
    // Keeps what is on screen: reset clears it.
    Terminal: class { constructor() { this.output = ''; this.options = { cursorBlink: true }; } loadAddon() {} open() {} onData() {} onResize() {} focus() {} reset() { this.output = ''; } write(data) { this.output += data; } },
    FitAddon: { FitAddon: class { fit() {} } }, ResizeObserver: class { observe() {} },
  });
  for (const file of ['device-apps.js', 'device-files.js', 'device-history.js']) vm.runInContext(fs.readFileSync(path.join(__dirname, '../src/renderer', file), 'utf8'), context, { filename: file });
  const emit = (topic, payload) => { for (const listener of backend.subscribers[topic] || []) listener(payload); };
  return { context, backend, asks, toasts, picks, automatic, emit, finishLoading: () => loaded.splice(0).forEach(listener => listener()) };
}

function setup(options) {
  const h = load(options);
  const entry = { profile: { id: 'profile-aa', label: 'Board', type: 'ssh' }, generation: 1, state: 'connected', info: { writable: true, home: '/root' } };
  const runtime = vm.runInContext('(entry => new DeviceApp(entry))', h.context)(entry);
  runtime.create('editor'); runtime.create('history'); runtime.create('snapshots');
  h.runtime = runtime; h.entry = entry;
  // A user typing: only possible while the editor accepts input.
  h.type = text => { const editor = runtime.editorText; if (editor.readOnly || editor.disabled) return false; editor.value = text; editor.dispatchEvent({ type: 'input' }); return true; };
  h.request = async (operation, label) => { let found; await until(() => (found = h.backend.requests.find(item => item.operation === operation && !item.done)), label || operation); found.done = true; return found; };
  h.historyCall = async (operation, label) => { let found; await until(() => (found = h.backend.history.find(item => item.operation === operation && !item.done)), label || operation); found.done = true; return found; };
  h.nextAsk = async label => { let found; await until(() => (found = h.asks.find(item => !item.done)), label); found.done = true; return found; };
  // Answer every request still waiting (rereads with `file()`, comparisons with no differences)
  // until `done` settles.
  h.drain = async (done, file) => {
    let settled = false; done.finally(() => { settled = true; });
    for (let i = 0; i < 400 && !settled; i++) {
      await tick();
      for (const request of h.backend.requests.filter(item => !item.done)) { request.done = true; request.resolve(file(request)); }
      for (const call of h.backend.history.filter(item => !item.done && item.operation === 'history.diff')) { call.done = true; call.resolve({ files: [], skipped: [], changed: [], removed: [], added: [] }); }
    }
    await done;
  };
  h.open = async (file, content) => {
    const opening = runtime.openEntry({ path: file, name: file.split('/').pop(), type: 'file' }, 'editor');
    (await h.request('files.read', `open ${file}`)).resolve({ path: file, content, version: `v-${content}` });
    await opening;
    assert.equal(runtime.currentDocument, file);
  };
  return h;
}
const version = file => ({ id: 'ver-1', path: file, state: 'present', timestamp: 0, operation: 'files.write', phase: 'after' });

function loadCustomApp() {
  const h = load(), nodes = new Map();
  h.context.$ = selector => { if (!nodes.has(selector)) nodes.set(selector, new FakeElement('div')); return nodes.get(selector); };
  h.context.windows.windows.set('appbuilder', {});
  const entry = { id:'app', revision:1, definition:{ name:'Fixture', icon:'file', description:'', targets:{ device:'Device' },
    inputs:[{ id:'path', label:'Path', kind:'text', default:'/default' }], implementation:{read:{},write:{}},
    views:[], actions:[], refresh_seconds:5, read_on_open:false } };
  h.preferences = { bindings:{device:'p1'}, parameters:{path:'/saved'}, auto_refresh:false, refresh_seconds:5 };
  const {handlers} = h.backend;
  handlers['custom-list'] = async () => [entry];
  handlers['custom-state-load'] = async () => ({ definition_changed:false, preferences:h.preferences });
  handlers['custom-context'] = async () => ({ local:false, profiles:[{type:'ssh',id:'p1',label:'Fixture device'}], sessions:{p1:1} });
  vm.runInContext(fs.readFileSync(path.join(__dirname, '../src/renderer/custom-apps.js'), 'utf8'), h.context, { filename:'custom-apps.js' });
  h.open = async () => { await tick(); await h.context.customOpenApp(entry); return vm.runInContext("customApps.runtimes.get('app')", h.context); };
  h.frame = () => h.context.windows.windows.get('custom-app');
  return h;
}

const tests = {
  // DeviceApp is completed by device-files.js and device-history.js: nothing may load the device
  // list (and so render shortcuts or open device windows) before every renderer script has run.
  async 'device list waits for every renderer script'() {
    const h = load({ loading: true });
    const early = vm.runInContext('refreshDevices()', h.context);
    for (let i = 0; i < 10; i++) await tick();
    assert.equal(h.backend.deviceLists, 0, 'the device list was requested while scripts were still loading');
    h.finishLoading(); await early;
    assert.equal(h.backend.deviceLists, 2, 'startup and explicit refresh both load the list once scripts have run');
    const after = load();
    await vm.runInContext('refreshDevices()', after.context);
    assert.equal(after.backend.deviceLists, 2, 'after loading, refresh is not delayed');
  },
  // buildEditor and buildFiles run their steps in a fixed order (device-apps.js); the History
  // controls and the Reload button must end up in the toolbars the earlier steps built.
  async 'editor and file windows keep their controls in the right toolbars'() {
    const h = setup(), r = h.runtime;
    const labels = node => node.children.map(child => child.textContent);
    const editor = r.tools.get('editor').body;
    assert.deepEqual(editor.children.map(child => child.className), ['app-toolbar device-toolbar', 'app-toolbar', 'app-toolbar editor-tabs', 'editor-head', 'app-toolbar file-tools', 'editor', 'fetch-time device-status']);
    assert.deepEqual(labels(editor.children[1]), ['儲存', '重新讀取']);
    assert.equal(editor.children[4], r.editorActions);
    assert.equal(labels(r.editorActions).at(-1), '歷史版本');
    assert.equal(r.historyButton, r.editorActions.children.at(-1));
    await h.open('/a.txt', 'one\n');
    editor.children[1].children[1].click();
    (await h.request('files.read', 'reload rereads the file')).resolve({ path: '/a.txt', content: 'two\n', version: 'v-two' });
    for (let i = 0; i < 20; i++) await tick();
    assert.equal(r.editorText.value, 'two\n');
    assert.equal(r.tools.get('editor').status.textContent, '已重新讀取裝置內容');
    const files = r.create('files').body;
    assert.deepEqual(files.children.map(child => child.className), ['app-toolbar device-toolbar', 'pathbar', 'app-toolbar file-tools', 'list-toolbar', 'pathbar', 'fetch-time', 'file-list device-files', 'fetch-time device-status']);
    assert.equal(files.children[2], r.fileActions);
    assert.deepEqual(labels(r.fileActions).slice(-2), ['搜尋與篩選', '歷史版本']);
    assert.equal(typeof r.files.oncontextmenu, 'function');
  },
  // The aliases in device-apps.js reach the backend as canonical names; a lost alias would send "save".
  // (check-operation-names.cjs compares the same map with the Rust sources.)
  async 'device requests carry the canonical operation names from device-apps.js'() {
    const h = setup(), r = h.runtime, map = rendererMap();
    await h.open('/a.txt', 'one\n');
    h.type('two\n');
    r.save.click();
    const write = await h.request('files.write', 'Save sends files.write');
    assert.deepEqual(JSON.parse(JSON.stringify(write.input)), { path: '/a.txt', version: 'v-one\n', content: 'two\n' });
    write.resolve({ path: '/a.txt', content: 'two\n', version: 'v-two' });
    for (let i = 0; i < 20; i++) await tick();
    assert.equal(r.tools.get('editor').status.textContent, '已寫入並驗證');
    for (const [alias, canonical] of Object.entries(map)) {
      const sent = r.rpc(alias, null); sent.catch(() => {});
      const request = h.backend.requests.at(-1);
      assert.equal(request.operation, canonical, `rpc('${alias}') is sent as ${canonical}`);
      request.done = true; request.resolve(null); await sent;
    }
  },
  // A1: text typed while the restore confirmation is open is not overwritten.
  async 'history restore keeps text typed during the confirmation'() {
    const h = setup(), r = h.runtime;
    await h.open('/a.txt', 'one\n');
    r.historyUi.selected = version('/a.txt');
    const done = r.historyRestore();
    const confirm = await h.nextAsk('restore confirmation');
    assert.ok(h.type('typed during dialog\n'), 'the editor accepts input while the dialog is open');
    confirm.resolve(true);
    for (let i = 0; i < 20; i++) await tick();
    const restore = h.backend.history.find(item => item.operation === 'history.restore');
    if (restore) restore.resolve({ results: [{ path: '/a.txt', outcome: 'restored' }] });
    await h.drain(done, () => ({ path: '/a.txt', content: 'restored\n', version: 'v2' }));
    for (let i = 0; i < 20; i++) await tick();
    assert.equal(r.editorText.value, 'typed during dialog\n');
  },
  // A1: the editor stays locked until the reread has landed.
  async 'history restore keeps the editor locked until the reread finishes'() {
    const h = setup(), r = h.runtime;
    await h.open('/a.txt', 'one\n');
    r.historyUi.selected = version('/a.txt');
    const done = r.historyRestore();
    (await h.nextAsk('restore confirmation')).resolve(true);
    (await h.historyCall('history.restore')).resolve({ results: [{ path: '/a.txt', outcome: 'restored' }] });
    const read = await h.request('files.read', 'reread after restore');
    const typed = h.type('typed during reread\n');
    read.resolve({ path: '/a.txt', content: 'restored\n', version: 'v2' });
    await done;
    if (typed) assert.equal(r.editorText.value, 'typed during reread\n', 'text typed during the reread was overwritten');
    else assert.equal(r.editorText.value, 'restored\n');
    const status = h.backend.history.find(item => item.operation === 'history.files');
    assert.ok(status, 'history list refreshed after the restore');
  },
  // C5: a delayed reread lands only in the tab of its own path.
  async 'history reread never lands in another tab'() {
    const h = setup(), r = h.runtime;
    await h.open('/a.txt', 'A\n');
    await h.open('/b.txt', 'B\n');
    h.type('B draft\n');
    r.switchDocument('/a.txt');
    r.historyUi.selected = version('/a.txt');
    const done = r.historyRestore();
    (await h.nextAsk('restore confirmation')).resolve(true);
    (await h.historyCall('history.restore')).resolve({ results: [{ path: '/a.txt', outcome: 'restored' }] });
    const read = await h.request('files.read', 'reread after restore');
    r.switchDocument('/b.txt');
    read.resolve({ path: '/a.txt', content: 'A restored\n', version: 'v2' });
    await done;
    const b = r.documents.get('/b.txt'), a = r.documents.get('/a.txt');
    assert.equal(b.file.path, '/b.txt'); assert.equal(b.value, 'B draft\n');
    assert.equal(a.file.path, '/a.txt'); assert.equal(a.value, 'A restored\n');
    assert.equal(r.file.path, r.currentDocument, 'the editor file matches its tab');
    assert.equal(r.editorText.value, r.documents.get(r.currentDocument).value);
  },
  // A1: a binary file cannot be reread, but the device restore still succeeded.
  async 'history restore reports success when the reread fails'() {
    const h = setup(), r = h.runtime;
    await h.open('/a.txt', 'one\n');
    r.historyUi.selected = version('/a.txt');
    const done = r.historyRestore();
    (await h.nextAsk('restore confirmation')).resolve(true);
    (await h.historyCall('history.restore')).resolve({ results: [{ path: '/a.txt', outcome: 'restored' }] });
    (await h.request('files.read', 'reread after restore')).reject(new Error('not text'));
    await h.historyCall('history.files', 'history list refreshed after a failed reread');
    await done;
  },
  // A1: snapshot restore keeps text typed during the confirmation.
  async 'snapshot restore keeps text typed during the confirmation'() {
    const h = setup(), r = h.runtime, ui = r.snapshotsUi;
    await h.open('/s/a.txt', 'a1\n');
    ui.selected = { id: 's1', name: 'snap', roots: ['/s'] };
    const comparing = r.snapshotCompare();
    (await h.historyCall('history.diff')).resolve({ files: [{ path: '/s/a.txt', status: 'changed', currentSha256: 'x' }], skipped: [], changed: ['/s/a.txt'], removed: [], added: [] });
    await comparing;
    ui.checked.add('/s/a.txt');
    const done = r.snapshotRestore();
    const confirm = await h.nextAsk('snapshot confirmation');
    assert.ok(h.type('typed during dialog\n'));
    confirm.resolve(true);
    for (let i = 0; i < 20; i++) await tick();
    const restore = h.backend.history.find(item => item.operation === 'history.restore');
    if (restore) {
      restore.resolve({ results: [{ path: '/s/a.txt', outcome: 'restored' }] });
      for (let i = 0; i < 20; i++) await tick();
      const read = h.backend.requests.find(item => item.operation === 'files.read' && !item.done);
      if (read) read.resolve({ path: '/s/a.txt', content: 'restored\n', version: 'v2' });
      for (let i = 0; i < 20; i++) await tick();
      const again = h.backend.history.find(item => item.operation === 'history.diff' && !item.done);
      if (again) again.resolve({ files: [], skipped: [], changed: [], removed: [], added: [] });
    }
    await done;
    assert.equal(r.editorText.value, 'typed during dialog\n');
  },
  // A1: snapshot restore locks the open editor while it runs.
  async 'snapshot restore locks the editor while it runs'() {
    const h = setup(), r = h.runtime, ui = r.snapshotsUi;
    await h.open('/s/a.txt', 'a1\n');
    ui.selected = { id: 's1', name: 'snap', roots: ['/s'] };
    const comparing = r.snapshotCompare();
    (await h.historyCall('history.diff')).resolve({ files: [{ path: '/s/a.txt', status: 'changed', currentSha256: 'x' }], skipped: [], changed: ['/s/a.txt'], removed: [], added: [] });
    await comparing;
    ui.checked.add('/s/a.txt');
    const done = r.snapshotRestore();
    (await h.nextAsk('snapshot confirmation')).resolve(true);
    const restore = await h.historyCall('history.restore');
    const typed = h.type('typed during restore\n');
    restore.resolve({ results: [{ path: '/s/a.txt', outcome: 'restored' }] });
    const read = await h.request('files.read', 'snapshot reread');
    const typedLater = h.type('typed during reread\n');
    read.resolve({ path: '/s/a.txt', content: 'restored\n', version: 'v2' });
    (await h.historyCall('history.diff', 'comparison after restore')).resolve({ files: [], skipped: [], changed: [], removed: [], added: [] });
    await done;
    assert.ok(!typed && !typedLater, 'the editor accepted input during the restore');
    assert.equal(r.editorText.value, 'restored\n');
    assert.ok(!r.editorText.readOnly && !r.pending.has('editor'), 'the editor is unlocked afterwards');
  },
  // A1: a failed path is not reloaded or announced as restored.
  async 'snapshot restore does not reload failed paths'() {
    const h = setup(), r = h.runtime, ui = r.snapshotsUi;
    await h.open('/s/a.txt', 'a1\n');
    ui.selected = { id: 's1', name: 'snap', roots: ['/s'] };
    const comparing = r.snapshotCompare();
    (await h.historyCall('history.diff')).resolve({ files: [{ path: '/s/a.txt', status: 'changed', currentSha256: 'x' }], skipped: [], changed: ['/s/a.txt'], removed: [], added: [] });
    await comparing;
    ui.checked.add('/s/a.txt');
    const reads = h.backend.requests.length, status = r.tools.get('editor').status.textContent;
    const done = r.snapshotRestore();
    (await h.nextAsk('snapshot confirmation')).resolve(true);
    (await h.historyCall('history.restore')).resolve({ results: [{ path: '/s/a.txt', outcome: 'failed', error: { code: 'CONFLICT', message: 'changed' } }] });
    await h.drain(done, () => ({ path: '/s/a.txt', content: 'other\n', version: 'v3' }));
    assert.equal(h.backend.requests.length, reads, 'a failed path was reread');
    assert.equal(r.tools.get('editor').status.textContent, status);
  },
  // C8: a comparison from an earlier connection is never applied to the next one.
  async 'snapshot comparison does not survive a reconnect'() {
    const h = setup(), r = h.runtime, ui = r.snapshotsUi;
    ui.selected = { id: 's1', name: 'snap', roots: ['/s'] };
    const comparing = r.snapshotCompare();
    (await h.historyCall('history.diff')).resolve({ files: [{ path: '/s/new.txt', status: 'added', currentSha256: 'x' }], skipped: [], changed: [], removed: [], added: ['/s/new.txt'] });
    await comparing;
    ui.checked.add('/s/new.txt');
    r.update({ ...h.entry, state: 'disconnected', generation: undefined });
    r.update({ ...h.entry, generation: 2 });
    assert.ok(ui.restore.disabled, 'Restore is still enabled after reconnecting');
    const done = r.snapshotRestore();
    for (let i = 0; i < 20; i++) await tick();
    const ask = h.asks.find(item => !item.done); if (ask) { ask.done = true; ask.resolve(true); }
    for (let i = 0; i < 20; i++) await tick();
    assert.ok(!h.backend.history.some(item => item.operation === 'history.restore'), 'a stale comparison was restored on the new connection');
    await Promise.race([done, tick()]);
  },
  // C9: Save As onto another open tab never drops its unsaved draft silently, whichever spelling
  // of the path is typed (the backend normalizes it: //b.txt, /./b.txt, /dir/../b.txt -> /b.txt).
  async 'save as onto an open tab with unsaved edits asks first'() {
    for (const typed of ['/b.txt', '//b.txt', '/./b.txt', '/dir/../b.txt', '/dir/./../b.txt']) {
      const h = setup(), r = h.runtime;
      await h.open('/a.txt', 'A\n');
      await h.open('/b.txt', 'B\n');
      h.type('B draft\n');
      r.switchDocument('/a.txt');
      const done = r.saveAs();
      (await h.nextAsk('save as path')).resolve(typed);
      let saved = false, discardAsked = false;
      for (let i = 0; i < 200 && !saved; i++) {
        await tick();
        const ask = h.asks.find(item => !item.done);
        if (ask) { ask.done = true; if (ask.title.includes('放棄')) discardAsked = true; ask.resolve(ask.title === '覆寫既有檔案？'); }
        for (const request of h.backend.requests.filter(item => !item.done)) {
          request.done = true;
          if (request.operation === 'files.stat') request.resolve({ exists: true, type: 'file' });
          else if (request.operation === 'files.read') request.resolve({ path: '/b.txt', content: 'B\n', version: 'v-B' });
          else if (request.operation === 'files.write') { saved = true; request.resolve({ path: '/b.txt', content: 'A\n', version: 'v-A' }); }
        }
      }
      await done;
      assert.ok(discardAsked, `${typed}: the discard question was not asked`);
      assert.equal(r.documents.get('/b.txt').value, 'B draft\n', `${typed}: the draft in the other tab was replaced without asking`);
      assert.ok(!saved, `${typed}: the device file was overwritten although the draft was kept`);
    }
  },
  // C9: if the backend returns another path than the one typed (a spelling the renderer did not
  // foresee), another tab's unsaved draft is still never replaced without asking.
  async 'save as never replaces a draft at the returned path unasked'() {
    const h = setup(), r = h.runtime;
    await h.open('/a.txt', 'A\n');
    await h.open('/b.txt', 'B\n');
    h.type('B draft\n');
    r.switchDocument('/a.txt');
    const done = r.saveAs();
    (await h.nextAsk('save as path')).resolve('/c.txt');
    let discardAsked = false;
    for (let i = 0; i < 200; i++) {
      await tick();
      const ask = h.asks.find(item => !item.done);
      if (ask) { ask.done = true; if (ask.title.includes('放棄')) discardAsked = true; ask.resolve(false); }
      for (const request of h.backend.requests.filter(item => !item.done)) {
        request.done = true;
        if (request.operation === 'files.stat') request.resolve({ exists: false });
        else if (request.operation === 'files.create') request.resolve({ path: '/b.txt', content: 'A\n', version: 'v-A' });
      }
      if (discardAsked) break;
    }
    await done;
    assert.ok(discardAsked, 'the discard question was not asked for the returned path');
    assert.equal(r.documents.get('/b.txt').value, 'B draft\n', 'the draft at the returned path was replaced');
    assert.equal(r.documents.get('/b.txt').file.content, 'B\n');
  },
  // A history restore leaves its button usable once the task has finished.
  async 'history restore re-enables the restore button when it finishes'() {
    const h = setup(), r = h.runtime;
    await h.open('/a.txt', 'one\n');
    r.historyUi.selected = version('/a.txt');
    h.automatic['history.versions'] = { versions: [version('/a.txt')] };
    r.historyUi.refreshState();
    assert.ok(!r.historyUi.restore.disabled, 'precondition: restore enabled');
    const done = r.historyRestore();
    (await h.nextAsk('restore confirmation')).resolve(true);
    (await h.historyCall('history.restore')).resolve({ results: [{ path: '/a.txt', outcome: 'restored' }] });
    await h.drain(done, () => ({ path: '/a.txt', content: 'restored\n', version: 'v2' }));
    assert.ok(r.historyUi.selected, 'a version is still selected');
    assert.ok(!r.historyUi.restore.disabled, 'the Restore button stays disabled after the restore finished');
  },
  // C10: control characters in a file name are never typed into a live terminal.
  async 'terminal prefill refuses paths with control characters'() {
    const h = setup(), r = h.runtime;
    for (const name of ['a\x7fb', 'a\x15b', 'a\nb', 'a\x1b[2Jb']) {
      const before = h.backend.requests.length;
      const done = r.openEntry({ path: `/tmp/${name}`, name, type: 'file' }, 'terminal');
      for (let i = 0; i < 20; i++) { await tick(); for (const request of h.backend.requests.filter(item => !item.done && item.operation === 'terminal.open')) { request.done = true; request.resolve(null); } }
      assert.ok(!h.backend.requests.slice(before).some(item => item.operation === 'terminal.write'), `typed ${JSON.stringify(name)} into the terminal`);
      for (const request of h.backend.requests.filter(item => !item.done)) { request.done = true; request.resolve(null); }
      await done;
    }
    const done = r.openEntry({ path: "/tmp/it's ok", name: "it's ok", type: 'file' }, 'terminal');
    (await h.request('terminal.open')).resolve(null);
    const write = await h.request('terminal.write');
    assert.equal(write.input, "'/tmp/it'\\''s ok'");
    write.resolve(null); await done;
  },
  // Snapshot diff: unknown rows show the reason and can never be restored.
  async 'snapshot unknown rows show the reason and are not restorable'() {
    const h = setup(), r = h.runtime, ui = r.snapshotsUi;
    ui.selected = { id: 's1', name: 'snap', roots: ['/s'] };
    const comparing = r.snapshotCompare();
    (await h.historyCall('history.diff')).resolve({ files: [{ path: '/s/a.txt', status: 'changed', currentSha256: 'x' }, { path: '/s/u.txt', status: 'unknown', reason: 'not covered by the snapshot (outside its roots)' }], skipped: [], changed: ['/s/a.txt'], removed: [], added: [] });
    await comparing;
    const row = [...ui.fileBox.querySelectorAll('div')].find(item => item.dataset.path === '/s/u.txt');
    assert.ok(row, 'unknown row rendered');
    assert.ok(row.textContent.includes('outside its roots'), 'unknown row shows its reason');
    assert.ok(row.querySelector('input').disabled, 'unknown row checkbox is disabled');
    ui.selectAll.click();
    assert.ok(!ui.checked.has('/s/u.txt') && ui.checked.has('/s/a.txt'), 'Select All skips unknown rows');
    ui.checked.add('/s/u.txt');
    const done = r.snapshotRestore();
    (await h.nextAsk('snapshot confirmation')).resolve(true);
    const restore = await h.historyCall('history.restore');
    assert.deepEqual([...restore.input.paths], ['/s/a.txt'], 'unknown path is not sent to restore');
    restore.resolve({ results: [{ path: '/s/a.txt', outcome: 'restored' }] });
    await h.drain(done, () => null);
  },
  // Restore results carry a per-path historyWarning that must reach the user.
  async 'snapshot restore shows historyWarning'() {
    const h = setup(), r = h.runtime, ui = r.snapshotsUi;
    ui.selected = { id: 's1', name: 'snap', roots: ['/s'] };
    const comparing = r.snapshotCompare();
    (await h.historyCall('history.diff')).resolve({ files: [{ path: '/s/a.txt', status: 'changed', currentSha256: 'x' }], skipped: [], changed: ['/s/a.txt'], removed: [], added: [] });
    await comparing;
    ui.checked.add('/s/a.txt');
    const done = r.snapshotRestore();
    (await h.nextAsk('snapshot confirmation')).resolve(true);
    (await h.historyCall('history.restore')).resolve({ results: [{ path: '/s/a.txt', outcome: 'restored', historyWarning: 'WARN-NOT-RECORDED' }] });
    await h.drain(done, () => null);
    assert.ok(ui.results.textContent.includes('WARN-NOT-RECORDED'), 'warning shown in the restore results');
    assert.ok(h.toasts.some(item => item.message.includes('歷史記錄警告') || item.message.includes('history warning')), 'toast mentions the warning');
  },
  async 'history restore shows historyWarning'() {
    const h = setup(), r = h.runtime;
    await h.open('/a.txt', 'one\n');
    r.historyUi.selected = version('/a.txt');
    const done = r.historyRestore();
    (await h.nextAsk('restore confirmation')).resolve(true);
    (await h.historyCall('history.restore')).resolve({ results: [{ path: '/a.txt', outcome: 'restored', historyWarning: 'WARN-NOT-RECORDED' }] });
    await h.drain(done, () => ({ path: '/a.txt', content: 'restored\n', version: 'v2' }));
    assert.ok(r.tools.get('history').status.textContent.includes('WARN-NOT-RECORDED'), 'history status shows the warning');
    assert.ok(h.toasts.some(item => item.message.includes('WARN-NOT-RECORDED')), 'toast shows the warning');
  },
  // A9: offline file actions do not open input dialogs, and snapshot selection is disabled.
  async 'offline actions do not open dialogs'() {
    const h = setup(), r = h.runtime, ui = r.snapshotsUi;
    await h.open('/a.txt', 'A\n');
    r.listing = { path: '/root', entries: [{ path: '/root/x', name: 'x', type: 'file' }] };
    ui.selected = { id: 's1', name: 'snap', roots: ['/s'] };
    const comparing = r.snapshotCompare();
    (await h.historyCall('history.diff')).resolve({ files: [{ path: '/s/a.txt', status: 'changed', currentSha256: 'x' }], skipped: [], changed: ['/s/a.txt'], removed: [], added: [] });
    await comparing;
    r.update({ ...h.entry, state: 'disconnected', generation: undefined });
    assert.ok(ui.selectAll.disabled && ui.selectNone.disabled && ui.restore.disabled, 'snapshot selection stays enabled offline');
    assert.ok([...ui.fileBox.querySelectorAll('input')].every(box => box.disabled), 'snapshot checkboxes stay enabled offline');
    r.selection = new Set(['/root/x']);
    for (const [label, action] of [['new file', () => r.newItem(false)], ['rename', () => r.renameFile(r.listing.entries[0])], ['delete', () => r.deleteFiles()], ['save as', () => r.saveAs()]]) {
      const before = h.asks.length;
      const done = action();
      for (let i = 0; i < 10; i++) await tick();
      const opened = h.asks.slice(before);
      for (const ask of opened) { ask.done = true; ask.resolve(null); }
      await done;
      assert.equal(opened.length, 0, `${label} opened a dialog while offline`);
    }
    // Pickers and option dialogs are not opened either.
    const chooser = [];
    h.context.chooseFileOption = async (...args) => { chooser.push(args[0]); return null; };
    vm.runInContext("fileClipboard.value = { source: { id: 'profile-aa', generation: 1 }, paths: ['/root/x'], cut: false }", h.context);
    for (const [label, action] of [['paste', () => r.pasteFiles()], ['upload files', () => r.uploadFiles()], ['upload folder', () => r.uploadFolder()], ['download', () => r.downloadFiles()], ['open with', () => r.openWith({ path: '/root/x', name: 'x', type: 'file' })]]) {
      const before = h.asks.length;
      await action();
      for (let i = 0; i < 10; i++) await tick();
      assert.equal(h.asks.length - before, 0, `${label} opened a dialog while offline`);
      assert.equal(chooser.length, 0, `${label} opened an option dialog while offline`);
      assert.equal(h.picks.length, 0, `${label} opened a picker while offline`);
    }
  },
  async 'a completed cut clears only the clipboard entry it pasted'() {
    const h = setup(), r = h.runtime, jobs = [];
    const clipboard = () => vm.runInContext('fileClipboard.value', h.context);
    r.listing = { path: '/destination', entries: [] };
    h.context.chooseFileOption = async () => 'rename';
    h.context.startFileJob = async (request, complete) => { jobs.push({ request, complete }); return jobs.length; };
    r.selection = new Set(['/original']); r.copyFiles(true);
    await r.pasteFiles();
    assert.deepEqual(Array.from(jobs[0].request.input.paths), ['/original']);
    assert.equal(jobs[0].request.input.cut, true);
    r.selection = new Set(['/newer']); r.copyFiles(false);
    const newer = clipboard();
    jobs[0].complete({ state: 'completed' });
    assert.equal(clipboard(), newer, 'completion preserves a newer Copy');

    r.copyFiles(true);
    await r.pasteFiles();
    jobs[1].complete({ state: 'completed' });
    assert.equal(clipboard(), null, 'a cut that is still current is consumed');
  },
  async 'a closed file manager cannot reuse rows from the previous connection'() {
    const h = setup(), r = h.runtime;
    r.open('files'); r.sortFiles.value = 'name';
    const first = await h.request('files.list');
    first.resolve({path:'/fixture', entries:[{path:'/fixture/stale', name:'stale', type:'file'}], fetchedAt:1}); await tick();
    r.selection.add('/fixture/stale');
    h.context.windows.windows.get(r.tools.get('files').id).open = false;
    r.update({...h.entry, state:'disconnected', generation:undefined});
    r.update({...h.entry, generation:2});
    assert.equal(r.selection.size, 0, 'the previous session selection is no longer actionable');
    assert.ok(!r.files.textContent.includes('stale'));
    r.copyFiles(false);
    assert.equal(vm.runInContext('fileClipboard.value', h.context), null, 'old rows cannot be copied with a new session reference');
    await r.deleteFiles();
    assert.equal(h.asks.length, 0, 'Delete does not act while there is no current listing');
    assert.equal(h.toasts.filter(item => item.error).length, 0, 'no listing is not an error');
    r.open('files');
    const current = await h.request('files.list');
    assert.equal(current.generation, 2);
    assert.equal(current.input, '/fixture', 'reopen refreshes the previously committed directory');
    current.resolve({path:'/fixture',entries:[{path:'/fixture/current',name:'current',type:'file'}],fetchedAt:2}); await tick();
    assert.ok(r.files.textContent.includes('current'));
  },
  async 'Select All selects exactly the visible entries and a filter drops hidden selections'() {
    const h = setup(), r = h.runtime;
    r.create('files'); r.sortFiles.value = 'name';
    r.listing = { path: '/d', fetchedAt: 1, entries: ['alpha', 'beta', 'alpine'].map(name => ({ path: `/d/${name}`, name, type: 'file' })) };
    r.renderFiles();
    r.selection.add('/d/beta');
    r.filter.value = 'al'; r.filter.dispatchEvent({ type: 'input' });
    assert.deepEqual([...r.selection], [], 'a selection that the filter hides is dropped');
    r.selection.add('/d/beta'); // stale entry left by an earlier state
    r.filter.parentElement.children.find(node => node.textContent === '全選').click();
    assert.deepEqual([...r.selection].sort(), ['/d/alpha', '/d/alpine'], 'Select All replaces the selection with the visible entries');
    r.selection.add('/d/beta');
    r.files.onkeydown({ key: 'a', metaKey: true, target: { matches: () => false }, preventDefault() {}, stopPropagation() {} });
    assert.deepEqual([...r.selection].sort(), ['/d/alpha', '/d/alpine'], 'Cmd+A also replaces');
  },
  async 'process rows of an earlier login are not kept or actionable after a new login'() {
    const h = setup(), r = h.runtime;
    r.create('processes');
    const first = await h.request('processes.list');
    first.resolve({ rows: [{ pid: 7, name: 'sshd', state: 'S', startTime: 5, residentBytes: 1 }], fetchedAt: 1 }); await tick(); await tick();
    const rows = () => r.tools.get('processes').node.descendants().filter(node => node.className.includes('device-file-row'));
    assert.equal(rows().length, 1);
    const terminate = rows()[0].descendants().find(node => node.tagName === 'BUTTON');
    r.update({ ...h.entry, state: 'disconnected', generation: undefined });
    r.update({ ...h.entry, generation: 2 });
    assert.equal(rows().length, 0, 'the previous login process rows are gone');
    terminate.click(); await tick(); await tick();
    assert.equal(h.asks.length, 0, 'an old row cannot ask to terminate on the new login');
  },
  async 'a transfer completion leaves navigation and search in control of the file listing'() {
    const h = setup(), r = h.runtime, completions = [];
    r.create('files'); r.sortFiles.value = 'name';
    r.listing = { path: '/destination', entries: [] }; r.path.value = '/destination';
    h.context.chooseFileOption = async () => 'rename';
    h.context.startFileJob = async (_request, complete) => completions.push(complete);
    r.selection.add('/destination/file'); r.copyFiles(false);
    await r.pasteFiles();

    const navigation = r.loadFiles('/next');
    const list = await h.request('files.list');
    completions[0]({state:'completed'});
    assert.equal(h.backend.requests.filter(request => request.operation === 'files.list').length, 1, 'completion must not issue a stale list over pending navigation');
    list.resolve({ path: '/next', entries: [], fetchedAt: 1 }); await navigation;
    assert.equal(r.path.value, '/next');

    await r.pasteFiles();
    r.path.value = '/typed-but-not-opened'; r.selection.add('/next/selected');
    completions[1]({state:'completed'});
    const refresh = await h.request('files.list');
    assert.equal(refresh.input, '/next', 'a transfer into the open directory can still refresh it');
    refresh.resolve({path:'/next',entries:[{path:'/next/selected',name:'selected',type:'file'}],fetchedAt:2}); await tick();
    assert.equal(r.path.value, '/typed-but-not-opened');
    assert.ok(r.selection.has('/next/selected'));

    await r.pasteFiles();
    r.searchQuery.value = 'file';
    await r.searchFiles();
    const search = r.searchJob;
    completions[2]({state:'completed'});
    assert.equal(r.searchJob, search, 'a background completion must not cancel the active search');
    completions[3]({state:'completed',result:{path:'/next',entries:[],search:true,fetchedAt:3}});
    assert.equal(r.listing.search, true);
  },
  async 'the file manager jobs button shows cached and retained jobs'() {
    const h = setup(), r = h.runtime, layer = new FakeElement('div');
    h.context.$ = selector => selector === '#window-layer' ? layer : layer.descendants().find(node => `#${node.id}` === selector) || null;
    r.create('files');
    const job = (id, root) => ({id, kind:'search', input:{root}, state:'completed', revision:1});
    vm.runInContext('updateFileJob', h.context)(job(1, '/cached'));
    let resolveList;
    h.backend.handlers['device-job-list'] = () => new Promise(resolve => { resolveList = resolve; });
    const open = r.fileActions.children.find(node => node.textContent === '檔案工作').listeners.click[0]();
    const jobs = h.context.$('#file-jobs');
    assert.match(jobs.textContent, /\/cached/, 'cached events render before the snapshot returns');
    assert.equal(typeof resolveList, 'function', 'opening from the File Manager requests retained jobs');
    resolveList([job(2, '/retained')]); await open;
    assert.match(jobs.textContent, /\/retained/);
  },
  async 'progress events repaint the job list at most about five times a second and state changes at once'() {
    const h = setup(), layer = new FakeElement('div');
    h.context.$ = selector => selector === '#window-layer' ? layer : layer.descendants().find(node => `#${node.id}` === selector) || null;
    vm.runInContext('jobWindow()', h.context);
    const list = h.context.$('#file-jobs');
    let renders = 0; const replace = list.replaceChildren.bind(list); list.replaceChildren = (...nodes) => { renders++; replace(...nodes); };
    const update = vm.runInContext('updateFileJob', h.context);
    const job = {id:1, kind:'transfer', input:{paths:['/a'], directory:'/b'}, state:'running', completedPaths:[], skippedPaths:[], total:100};
    for (let i = 1; i <= 40; i++) update({...job, revision:i, bytes:i});
    assert.ok(renders <= 2, `40 progress events rendered ${renders} times at once`);
    await new Promise(resolve => setTimeout(resolve, 300));
    assert.ok(renders <= 3, `the trailing render is one more render, not ${renders}`);
    assert.match(list.textContent, /40 B \/ 100 B/, 'the trailing render shows the last progress');
    for (let i = 41; i <= 60; i++) update({...job, revision:i, bytes:i});
    update({...job, revision:61, bytes:100, state:'completed'});
    assert.match(list.textContent, /完成 · /, 'a state change renders at once');
    assert.match(list.textContent, /100 B \/ 100 B/);
    const before = renders;
    await new Promise(resolve => setTimeout(resolve, 300));
    assert.ok(renders - before <= 1, 'a leftover trailing render does no harm');
    assert.match(list.textContent, /完成 · /, 'a late trailing render keeps the final state');
    update({...job, id:2, revision:1, bytes:5});
    assert.match(list.textContent, /5 B \/ 100 B/, 'a new job renders at once');
    update({...job, id:2, revision:2, bytes:6, warnings:['w']});
    assert.match(list.textContent, /警告：w/, 'a new warning renders at once');
  },
  async 'a transfer being verified shows the bytes re-read, not a frozen 100%'() {
    const h = setup(), layer = new FakeElement('div');
    h.context.$ = selector => selector === '#window-layer' ? layer : layer.descendants().find(node => `#${node.id}` === selector) || null;
    vm.runInContext('jobWindow()', h.context);
    const list = h.context.$('#file-jobs'), bar = () => list.descendants().find(node => node.tagName === 'PROGRESS');
    const update = vm.runInContext('updateFileJob', h.context);
    const job = {id:1, kind:'transfer', input:{paths:['/a'], directory:'/b'}, state:'running', completedPaths:[], skippedPaths:[], total:100};
    update({...job, revision:1, bytes:100, phase:'copying'});
    assert.match(list.textContent, /100 B \/ 100 B/);
    update({...job, revision:2, bytes:100, phase:'verifying', verified:0, verifyTotal:200});
    assert.match(list.textContent, /驗證中/, 'the phase change renders at once');
    assert.match(list.textContent, /已驗證 0 B \/ 200 B/);
    assert.deepEqual([bar().value, bar().max], [0, 200]);
    update({...job, revision:3, bytes:100, phase:'verifying', verified:120, verifyTotal:200});
    await new Promise(resolve => setTimeout(resolve, 300));
    assert.match(list.textContent, /已驗證 120 B \/ 200 B/, 'verification progress repaints like copy progress');
    assert.deepEqual([bar().value, bar().max], [120, 200]);
    update({...job, revision:4, bytes:100, phase:'installing', verified:200, verifyTotal:200});
    assert.match(list.textContent, /100 B \/ 100 B/, 'after verification the bar shows the copy again');
    assert.doesNotMatch(list.textContent, /已驗證/);
    assert.deepEqual([bar().value, bar().max], [100, 100]);
    update({...job, revision:5, bytes:100, phase:'verifying', verified:50, verifyTotal:200, state:'failed', error:'x'});
    assert.doesNotMatch(list.textContent, /已驗證/, 'a job that stopped while verifying shows what was copied');
    update({...job, id:2, revision:1, bytes:7, phase:'verifying'});
    assert.match(list.textContent, /7 B \/ 100 B/, 'a status without verification counts shows the copy');
  },
  async 'a completed transfer displays the service warnings'() {
    const h = setup(), layer = new FakeElement('div');
    h.context.$ = selector => selector === '#window-layer' ? layer : layer.descendants().find(node => '#' + node.id === selector) || null;
    h.context.localizeError = warning => warning === 'mode-warning' ? 'localized warning' : warning;
    vm.runInContext('jobWindow()', h.context);
    vm.runInContext('updateFileJob', h.context)({
      id: 3, kind: 'transfer', input: { paths: ['/a'], directory: '/other' }, state: 'completed', revision: 1,
      completedPaths: ['/a'], skippedPaths: [], warnings: ['mode-warning'],
    });
    assert.match(h.context.$('#file-jobs').textContent, /警告：localized warning/);
  },
  async 'job retry is blocked after an uncertain install and compares canonical roots'() {
    const h = setup(), layer = new FakeElement('div'), restarts = [];
    h.context.$ = selector => selector === '#window-layer' ? layer : layer.descendants().find(node => `#${node.id}` === selector) || null;
    h.context.startFileJob = async request => restarts.push(request);
    const update = vm.runInContext('updateFileJob', h.context);
    const job = {id:1, kind:'transfer', state:'failed', revision:1, completedPaths:['/source/done'], skippedPaths:[],
      copiedPaths:[{path:'/source/finish',target:'/dest/finish'}],
      input:{paths:['/source/./done','/source/../source/finish','/source/remaining'], finish:[{path:'/source/./finish',target:'/dest/finish'}], directory:'/dest', cut:true}};
    vm.runInContext('jobWindow()', h.context);
    update({...job, id:2, retryBlocked:true, phase:'install-unknown', input:{...job.input, directory:'/uncertain'}});
    update(job);
    const rows = h.context.$('#file-jobs').children;
    assert.equal(rows.find(row => row.textContent.includes('/uncertain')).descendants().filter(node => node.tagName === 'BUTTON').length, 0);
    const retry = rows.find(row => row.textContent.includes('/dest')).descendants().find(node => node.tagName === 'BUTTON').listeners.click[0];
    await retry();
    assert.deepEqual(Array.from(restarts[0].input.paths), ['/source/remaining']);
    assert.equal(restarts[0].input.finish.length, 1);
    assert.equal(restarts[0].input.finish[0].path, '/source/finish');
    update({...job, revision:2, retryBlocked:true, phase:'finalizing'});
    await retry();
    assert.equal(restarts.length, 1, 'a previously rendered button cannot bypass a more recent retry block');
    assert.equal(restarts[0].retryOf, 1, 'the retry names the job it retries');
    update({...job, revision:3, retriedBy:9});
    assert.equal(h.context.$('#file-jobs').children.find(row => row.textContent.includes('/dest')).descendants().filter(node => node.tagName === 'BUTTON').length, 0, 'a retried job offers no Retry');
  },
  async 'reopening a custom app retries a failed initial load'() {
    for (const command of ['custom-state-load','custom-context']) {
      const h = loadCustomApp(), handle = h.backend.handlers[command];
      h.backend.handlers[command] = async () => { throw new Error('temporary connection loss'); };
      const failed = await h.open();
      assert.equal(failed.preferencesReady, false);
      assert.equal(failed.inputs.get('path').disabled, true);
      const frame = h.frame();
      assert.ok(await frame.beforeClose()); frame.open = false; frame.onClose();
      h.backend.handlers[command] = handle;
      const reopened = await h.open();
      assert.equal(reopened.preferencesReady, true, `${command} recovery reloads preferences and context`);
      assert.equal(reopened.inputs.get('path').disabled, false);
      assert.equal(reopened.inputs.get('path').value, '/saved');
      assert.equal(reopened.bindings.get('device').value, 'p1');
    }
  },
  async 'only the current custom app preview validation may install a form'() {
    const h = loadCustomApp();
    const [{definition}] = await h.backend.handlers['custom-list']();
    h.context.$('#custom-json').value = JSON.stringify(definition);
    const validations = [];
    h.backend.handlers['custom-validate'] = input => new Promise(resolve => validations.push(() => resolve(input)));
    const old = h.context.customApplyPreview(), next = h.context.customApplyPreview();
    validations[1](); await next;
    const preview = () => vm.runInContext('customApps.preview', h.context);
    const live = preview(); live.inputs.get('path').value = '/entered';
    validations[0](); await old;
    assert.ok(preview() === live, 'an older validation must not remount the form');
    assert.equal(live.inputs.get('path').value, '/entered');

    const closing = h.context.customApplyPreview();
    assert.ok(await h.context.windows.windows.get('appbuilder').beforeClose());
    validations[2](); await closing;
    assert.equal(preview(), null, 'validation finishing after the editor closes cannot recreate a preview');
  },
  async 'closing a custom app locks inputs until preferences finish saving'() {
    const h = loadCustomApp(), app = await h.open(), input = app.inputs.get('path');
    let finishSave;
    h.backend.handlers['custom-state-save'] = async ({preferences}) => {
      await new Promise(resolve => { finishSave = resolve; }); h.preferences = preferences;
    };
    input.value = '/before-close'; input.dispatchEvent({type:'input'});
    await until(() => finishSave, 'pending autosave');
    const frame = h.frame(), closing = frame.beforeClose();
    assert.equal(input.disabled, true, 'the window must not admit changes while flushing');
    assert.equal(app.busy, true, 'other actions cannot start while flushing');
    finishSave(); assert.ok(await closing);
    frame.open = false; frame.onClose();
    assert.equal(h.preferences.parameters.path, '/before-close');
    await h.open();
    assert.equal(input.disabled, false, 'the form becomes editable again after reopening');
  },
  async 'custom app reset waits for prior saves and blocks competing saves'() {
    const h = loadCustomApp(), app = await h.open(), input = app.inputs.get('path'), saves = [];
    let finishSave, finishReset;
    h.backend.handlers['custom-state-save'] = async ({preferences}) => {
      saves.push(preferences);
      await new Promise(resolve => { finishSave = resolve; });
      h.preferences = preferences;
    };
    h.backend.handlers['custom-state-reset'] = async () => {
      await new Promise(resolve => { finishReset = resolve; });
      h.preferences = { bindings:{}, parameters:{}, auto_refresh:false, refresh_seconds:5 };
    };
    input.value = '/before-reset'; input.dispatchEvent({type:'input'});
    await until(() => finishSave, 'preexisting save');
    const resetting = app.resetPreferences();
    assert.equal(input.disabled, true, 'the form is locked as soon as Reset starts');
    assert.equal(finishReset, undefined, 'a previous autosave must finish before reset');
    assert.equal(await h.frame().beforeClose(), false, 'the App cannot close mid-reset');
    finishSave(); await until(() => finishReset, 'reset after preexisting save');
    const late = app.persistPreferences(); // A delayed save callback may try to run during Reset.
    finishReset(); await Promise.all([late, resetting]);
    assert.equal(saves.length, 1, 'no late save resurrects the old preferences');
    assert.deepEqual(h.preferences.parameters, {});
    assert.equal(input.value, '/default');
    assert.equal(app.bindings.get('device').value, '');
    assert.equal(input.disabled, false);
  },
  async 'history recording controls agree on loaded settings and later changes'() {
    let loadPreferences;
    const h = setup({preferences:new Promise(resolve => { loadPreferences = resolve; })}), r = h.runtime;
    const recordBox = view => r.tools.get(view).node.descendants().find(node => node.tagName === 'INPUT' && node.type === 'checkbox');
    const history = recordBox('history'), snapshots = recordBox('snapshots');
    assert.ok(history.disabled && snapshots.disabled, 'settings cannot change before their saved value loads');
    loadPreferences({version:1, windows:{}, associations:{}, historyRecording:false}); await tick();
    assert.ok(!history.disabled && !snapshots.disabled);
    assert.equal(history.checked, false); assert.equal(snapshots.checked, false);
    history.checked = true; history.onchange();
    assert.equal(snapshots.checked, true);
    snapshots.checked = false; snapshots.onchange();
    assert.equal(history.checked, false);
    assert.equal(vm.runInContext('historyRecordingOn()',h.context), false);
  },
  // A real textarea turns CRLF into LF (the double above does too): a CRLF file must not look
  // modified when untouched, and saving must not change the endings of the lines the user left alone.
  async 'a CRLF file is clean when untouched and keeps CRLF when saved'() {
    const h = setup(), r = h.runtime;
    await h.open('/crlf.txt', 'a\r\nb\r\n');
    assert.equal(r.editorText.value, 'a\nb\n');
    assert.ok(!r.dirty(), 'an untouched CRLF file is dirty');
    assert.ok(r.save.disabled, 'Save is enabled for an untouched CRLF file');
    assert.ok(!r.tabs.textContent.includes('•'), 'the tab is marked modified');
    h.type('a\nB\nc\n');
    assert.ok(r.dirty() && !r.save.disabled);
    r.save.click();
    const write = await h.request('files.write', 'Save');
    assert.equal(write.input.content, 'a\r\nB\r\nc\r\n', 'Save changed the line endings');
    write.resolve({ path: '/crlf.txt', content: 'a\r\nB\r\nc\r\n', version: 'v2' });
    for (let i = 0; i < 20; i++) await tick();
    assert.ok(!r.dirty(), 'dirty after a save');
    h.type('x\n'); r.save.click();
    assert.equal((await h.request('files.write', 'second Save')).input.content, 'x\r\n', 'the style is lost after the first save');
  },
  async 'Reload of a CRLF file is clean'() {
    const h = setup(), r = h.runtime;
    await h.open('/crlf.txt', 'a\r\nb\r\n');
    const reloading = r.reloadEditorFile();
    (await h.request('files.read', 'reload')).resolve({ path: '/crlf.txt', content: 'a\r\nb\r\n', version: 'v1' });
    await reloading;
    assert.ok(!r.dirty(), 'dirty after Reload');
  },
  // Mixed endings cannot be kept per line through a textarea: the file is saved with LF throughout,
  // and the user is told when it is read.
  async 'a file with mixed line endings is clean when untouched, saved with LF, and announced'() {
    const h = setup(), r = h.runtime;
    await h.open('/mixed.txt', 'a\r\nb\nc\r\n');
    assert.ok(!r.dirty(), 'an untouched mixed file is dirty');
    assert.ok(/LF/.test(r.tools.get('editor').status.textContent) && /CRLF/.test(r.tools.get('editor').status.textContent), 'the user is not told about the mixed endings');
    h.type('a\nb\nC\n'); r.save.click();
    assert.equal((await h.request('files.write', 'Save')).input.content, 'a\nb\nC\n');
  },
  async 'an LF file is saved unchanged'() {
    const h = setup(), r = h.runtime;
    await h.open('/lf.txt', 'a\nb\n');
    h.type('a\nB\n'); r.save.click();
    assert.equal((await h.request('files.write', 'Save')).input.content, 'a\nB\n');
  },
  // The history/editor comparison drops no final empty line: a trailing-newline difference is a difference.
  async 'the history line diff shows a missing final newline'() {
    const h = setup(), diff = h.context.historyLineDiff, labels = ['a', 'b'];
    assert.notEqual(diff('abc', 'abc\n', labels), '', 'abc and abc+newline reported identical');
    assert.notEqual(diff('abc\n', 'abc', labels), '');
    assert.ok(diff('abc', 'abc\n', labels).includes('No newline at end of file') || diff('abc', 'abc\n', labels).includes('檔案結尾沒有換行'));
    assert.equal(diff('abc\n', 'abc\n', labels), '');
    assert.equal(diff('abc', 'abc', labels), '');
    assert.equal(diff('', '', labels), '');
    assert.notEqual(diff('a\nb', 'a\nb\n\n', labels), '');
    assert.notEqual(diff('a\n', 'a\n\n', labels), '', 'an added empty line is a difference');
  },
  async 'the history line diff handles a long file with a small edit'() {
    const h = setup(), diff = h.context.historyLineDiff, labels = ['a', 'b'];
    const lines = Array.from({ length: 5000 }, (_, index) => `line ${index + 1}`);
    const edited = [...lines]; edited[2499] = 'changed';
    const out = diff(lines.join('\n') + '\n', edited.join('\n') + '\n', labels);
    assert.equal(out, ['--- a', '+++ b', '@@ -2497,7 +2497,7 @@', ' line 2497', ' line 2498', ' line 2499', '-line 2500', '+changed', ' line 2501', ' line 2502', ' line 2503', ''].join('\n'));
    // A line inserted in the middle and a block removed from it.
    const inserted = [...lines.slice(0, 10), 'new', ...lines.slice(10)];
    assert.ok(diff(lines.join('\n') + '\n', inserted.join('\n') + '\n', labels).includes('@@ -8,6 +8,7 @@'));
    assert.ok(diff(lines.join('\n') + '\n', lines.slice(0, 20).concat(lines.slice(4000)).join('\n') + '\n', labels).includes('-line 21'));
    // Little in common: still too large.
    const other = Array.from({ length: 5000 }, (_, index) => `other ${index}`);
    assert.throws(() => diff(lines.join('\n'), other.join('\n'), labels), /Too large|檔案太大/);
  },
  // Closing the editor window with unsaved text asks first; only an accepted discard resets the text,
  // and a dirty background tab with no current file (the current document was closed) must not throw.
  async 'closing the editor window asks before discarding and survives having no current file'() {
    const h = setup(), r = h.runtime;
    const close = () => vm.runInContext('windows', h.context).windows.get(r.editorId).beforeClose();
    await h.open('/a.txt', 'one\n');
    h.type('typed\n');
    let closing = close();
    (await h.nextAsk('discard prompt')).resolve(false);
    assert.equal(await closing, false);
    assert.equal(r.editorText.value, 'typed\n', 'a declined discard keeps the unsaved text');
    closing = close();
    (await h.nextAsk('discard prompt again')).resolve(true);
    assert.equal(await closing, true);
    assert.equal(r.editorText.value, 'one\n');
    h.type('typed again\n');
    await h.open('/b.txt', 'two\n');
    r.documents.get('/a.txt').value = 'unsaved background text\n';
    r.currentDocument = null; r.file = null; r.editorText.value = '';
    assert.ok(r.dirty(), 'a background tab with unsaved text is dirty');
    closing = close();
    (await h.nextAsk('discard prompt without a current file')).resolve(true);
    assert.equal(await closing, true);
    assert.equal(r.documents.get('/a.txt').value, 'one\n');
  },
  // File Information with a fallback stat that has no size or no modified time shows a placeholder.
  async 'file information shows a placeholder for a missing size or modified time'() {
    const h = setup(), r = h.runtime;
    const info = r.fileInfo({ path: '/dev/null', name: 'null' });
    const stat = await h.request('files.stat', 'stat of /dev/null');
    stat.resolve({ type: 'special', mode: '666', uid: '0', gid: '0', signature: 'x' });
    const ask = await h.nextAsk('file information dialog');
    assert.ok(!/NaN|Invalid Date|undefined/.test(ask.detail), `no broken values in: ${ask.detail}`);
    assert.ok(ask.detail.includes('未知'), 'a neutral placeholder stands in');
    ask.resolve(null); await info;
  },
  // The upload and download entry points refuse with a hint when the web server has no PC-side tools.
  async 'upload and download refuse on a web server without local tools'() {
    const h = setup(), r = h.runtime;
    const root = { dataset: { localTools: 'false' } };
    vm.runInContext('document', h.context).documentElement = root;
    for (const name of ['uploadFiles', 'uploadFolder', 'downloadFiles']) {
      r.selection = new Set(['/a']);
      await r[name]();
    }
    assert.deepEqual(h.picks, [], 'no picker was opened');
    assert.equal(h.toasts.length, 3);
    assert.ok(h.toasts.every(toast => toast.message.includes('macOS')), 'the hint names macOS');
    root.dataset.localTools = 'true'; h.toasts.length = 0; r.listing = { path: '/', entries: [] };
    await r.uploadFiles();
    assert.deepEqual(h.picks, ['device-pick-files'], 'with local tools the picker opens');
  },
  // A task that ends without setting a status of its own must not leave the footer on "Running…".
  async 'a finished or cancelled task never leaves the status on Running'() {
    const h = setup(), r = h.runtime;
    r.create('files'); r.listing = { path: '/root', entries: [{ path: '/root/x', name: 'x', type: 'file' }] };
    const status = r.tools.get('files').status;
    status.textContent = 'before';
    const rename = r.renameFile(r.listing.entries[0]);
    (await h.nextAsk('rename dialog')).resolve(null); await rename;
    assert.equal(status.textContent, 'before', 'a cancelled dialog restores the status');
    await r.task('files', async () => 'done');
    assert.equal(status.textContent, 'before', 'a task that returns a value restores the status');
    await r.task('files', async () => { r.setStatus('files', 'mine'); });
    assert.equal(status.textContent, 'mine', 'a status set by the task is kept');
    await r.task('files', async () => { throw new Error('boom'); });
    assert.equal(status.textContent, 'boom', 'a failure keeps its message');
  },
  // Delete sends the signature it read, so a file replaced after the stat is not removed.
  async 'delete passes the stat signature of a regular file'() {
    const h = setup(), r = h.runtime;
    r.create('files'); r.loadFiles = async () => {};
    r.listing = { path: '/root', entries: [{ path: '/root/f', name: 'f', type: 'file' }, { path: '/root/d', name: 'd', type: 'directory' }] };
    r.selection = new Set(['/root/f', '/root/d']);
    const deleting = r.deleteFiles();
    (await h.nextAsk('delete confirmation')).resolve(true);
    (await h.request('files.stat', 'stat f')).resolve({ type: 'file', signature: 'file:abc' });
    const file = await h.request('files.remove', 'remove f');
    assert.deepEqual(JSON.parse(JSON.stringify(file.input)), { path: '/root/f', directory: false, expected: 'file:abc' });
    file.resolve(null);
    (await h.request('files.stat', 'stat d')).resolve({ type: 'directory', signature: 'dir:abc' });
    const dir = await h.request('files.remove', 'remove d');
    assert.deepEqual(JSON.parse(JSON.stringify(dir.input)), { path: '/root/d', directory: true });
    dir.resolve(null); await deleting;
  },
  // An open document belongs to the login that supplied it. After the connection changed (a new
  // serial login may hold the same bytes at that path), Save keeps the draft and writes only after
  // an explicit choice; Reload is the other way out.
  async 'save after a generation change asks before writing to the new login'() {
    const h = setup(), r = h.runtime;
    await h.open('/a.txt', 'one\n');
    h.type('draft\n');
    r.update({ ...h.entry, generation: 2 });
    r.save.click();
    for (let i = 0; i < 20; i++) await tick();
    assert.ok(!h.backend.requests.some(item => item.operation === 'files.write'), 'the draft was written to the new login without asking');
    const question = await h.nextAsk('save to the new login');
    assert.ok(r.editorPath.textContent.includes('先前的連線'), `the editor does not say where the file came from: ${r.editorPath.textContent}`);
    question.resolve(false);
    for (let i = 0; i < 20; i++) await tick();
    assert.ok(!h.backend.requests.some(item => item.operation === 'files.write'), 'a declined question still wrote');
    assert.equal(r.editorText.value, 'draft\n', 'the draft was not kept');
    assert.ok(r.dirty());
    r.save.click();
    (await h.nextAsk('save to the new login again')).resolve(true);
    const write = await h.request('files.write', 'the chosen save');
    assert.equal(write.generation, 2);
    assert.deepEqual(JSON.parse(JSON.stringify(write.input)), { path: '/a.txt', version: 'v-one\n', content: 'draft\n' });
    write.resolve({ path: '/a.txt', content: 'draft\n', version: 'v-draft' });
    for (let i = 0; i < 20; i++) await tick();
    assert.equal(r.file.generation, 2, 'the saved document belongs to the login it was written to');
    h.type('more\n'); r.save.click();
    for (let i = 0; i < 20; i++) await tick();
    assert.ok(!h.asks.some(item => !item.done), 'a document of the current login asked again');
    (await h.request('files.write', 'a plain save')).resolve({ path: '/a.txt', content: 'more\n', version: 'v-more' });
    for (let i = 0; i < 20; i++) await tick();
    // Reload after another change re-pins the document without a question at Save.
    r.update({ ...h.entry, generation: 3 });
    const reloading = r.reloadEditorFile();
    (await h.request('files.read', 'reload under the new login')).resolve({ path: '/a.txt', content: 'three\n', version: 'v-three' });
    await reloading;
    assert.equal(r.file.generation, 3);
    h.type('after reload\n'); r.save.click();
    for (let i = 0; i < 20; i++) await tick();
    assert.ok(!h.asks.some(item => !item.done), 'Save asked after a reload under the current login');
    assert.equal((await h.request('files.write', 'save after reload')).generation, 3);
  },
  // serial.probe answers with the reference of its own transition: the window adopts it at once, so
  // terminal output of the new generation (which can arrive before that answer or the device list)
  // is shown, not dropped, and a later reset does not wipe it.
  async 'a serial transition adopts its own generation and keeps the console text of it'() {
    const h = load();
    const entry = { profile: { id: 'profile-ser', label: 'Serial', type: 'serial', path: '/dev/x' }, generation: 3, state: 'serial-login', info: null };
    const r = vm.runInContext('(entry => { const runtime = new DeviceApp(entry); deviceApps.runtimes.set(entry.profile.id, runtime); return runtime; })', h.context)(entry);
    r.create('terminal');
    const pending = name => until(() => h.backend.requests.find(item => item.operation === name && !item.done), name).then(() => { const found = h.backend.requests.find(item => item.operation === name && !item.done); found.done = true; return found; });
    r.serialProbe.click();
    const probe = await pending('serial.probe');
    assert.equal(probe.generation, 3);
    h.emit('device-terminal', { id: 'profile-ser', generation: 4, data: 'gui-start ' });
    probe.resolve({ session: { id: 'profile-ser', generation: 4 }, state: 'connected', info: { home: '/root', writable: true } });
    for (let i = 0; i < 40; i++) await tick();
    assert.equal(r.entry.generation, 4, 'the window did not adopt the generation of its own probe');
    assert.equal(r.entry.state, 'connected');
    assert.ok(r.term.output.includes('gui-start'), `output of the new login was lost: ${JSON.stringify(r.term.output)}`);
    // Back to the console: the console prints before the answer arrives.
    const back = r.backToConsole();
    const release = await pending('serial.probe');
    assert.equal(release.input, false);
    h.emit('device-terminal', { id: 'profile-ser', generation: 5, data: 'login: ' });
    release.resolve({ session: { id: 'profile-ser', generation: 5 }, state: 'serial-login', info: null });
    await back;
    assert.equal(r.entry.generation, 5);
    assert.ok(r.term.output.includes('login: '), `the console prompt was lost: ${JSON.stringify(r.term.output)}`);
    // Output of an older generation is never shown.
    h.emit('device-terminal', { id: 'profile-ser', generation: 4, data: 'stale' });
    assert.ok(!r.term.output.includes('stale'));
  },
  // A shell lost on its own (reboot, logout) gets a new generation before devices-changed has been
  // handled: what the console prints meanwhile shows up once the window follows the device list.
  async 'console text of a fallback survives the terminal reset'() {
    const h = load();
    const entry = { profile: { id: 'profile-ser', label: 'Serial', type: 'serial', path: '/dev/x' }, generation: 4, state: 'connected', info: { home: '/root', writable: true } };
    const r = vm.runInContext('(entry => { const runtime = new DeviceApp(entry); deviceApps.runtimes.set(entry.profile.id, runtime); return runtime; })', h.context)(entry);
    r.create('terminal');
    h.emit('device-terminal', { id: 'profile-ser', generation: 4, data: 'old shell ' });
    h.emit('device-terminal', { id: 'profile-ser', generation: 6, data: 'U-Boot 2024 ' });
    h.backend.list = [{ ...entry, generation: 6, state: 'serial-login', info: null }];
    await vm.runInContext('refreshDevices()', h.context);
    assert.equal(r.entry.generation, 6);
    assert.ok(r.term.output.includes('U-Boot 2024'), `the reboot text was lost: ${JSON.stringify(r.term.output)}`);
    assert.ok(!r.term.output.includes('old shell'), 'the reset kept the previous shell output');
  },
  // Without PC-side tools (web server on Linux) Open With does not offer the external editor.
  async 'open with hides the external editor without local tools'() {
    const h = setup(), r = h.runtime, offered = [];
    const document = vm.runInContext('document', h.context);
    document.documentElement = { dataset: { localTools: 'false' } };
    h.context.chooseFileOption = async (_title, options) => { offered.push(options.map(option => option[0])); return null; };
    await r.openWith({ path: '/root/x', name: 'x', type: 'file' });
    assert.ok(!offered[0].includes('external'), `offered: ${offered[0]}`);
    // A stored association of 'external' does not start the download either.
    let started = 0; h.context.openExternalEditor = () => { started++; };
    r.open = () => {}; r.openEntry({ path: '/root/x', name: 'x', type: 'file' }, 'external');
    assert.equal(started, 0, 'the external editor was started');
    document.documentElement.dataset.localTools = 'true';
    await r.openWith({ path: '/root/x', name: 'x', type: 'file' });
    assert.ok(offered[1].includes('external'), 'offered with local tools');
  },
};

(async () => {
  const only = process.argv[2];
  let failed = 0;
  for (const [name, test] of Object.entries(tests)) {
    if (only && !name.includes(only)) continue;
    let timer;
    const watchdog = new Promise((_resolve, reject) => { timer = setTimeout(() => reject(new Error('did not finish (an awaited request was never answered)')), 5000); });
    try { await Promise.race([test(), watchdog]); console.log(`ok - ${name}`); }
    catch (error) { failed++; console.log(`not ok - ${name}\n  ${error.message}`); }
    finally { clearTimeout(timer); }
  }
  if (failed) { console.error(`${failed} device editor check(s) failed`); process.exit(1); }
})();

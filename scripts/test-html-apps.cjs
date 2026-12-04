'use strict';
// Node-level checks of the HTML Apps library (src/renderer/html-apps.js) with a stub DOM and a
// scripted backend: the polled list, a transient refresh failure, the order of the document URL
// and the device list when an App opens, rebinding, and the import confirmation.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const tick = () => new Promise(resolve => setImmediate(resolve));
async function until(test, label, rounds = 400) {
  for (let i = 0; i < rounds; i++) { if (test()) return; await tick(); }
  throw new Error(`Timed out: ${label}`);
}

class Node_ {
  constructor(tag) { this.tag = tag; this.children = []; this.ownText = ''; this.dataset = {}; this.attributes = {}; this.replaced = 0; this.listeners = {}; this.hidden = false; this.className = ''; this.style = {}; }
  get textContent() { return this.ownText + this.children.map(child => child.textContent).join(''); }
  set textContent(text) { this.children = []; this.ownText = String(text); }
  append(...nodes) { for (const node of nodes) this.children.push(typeof node === 'string' ? Object.assign(new Node_('#text'), { ownText: node }) : node); }
  replaceChildren(...nodes) { this.replaced++; this.children = []; this.ownText = ''; this.append(...nodes); }
  after() {}
  remove() {}
  setAttribute(name, value) { this.attributes[name] = String(value); }
  addEventListener(type, listener) { (this.listeners[type] ||= []).push(listener); }
  click() { if (!this.disabled) for (const listener of this.listeners.click || []) listener({ type: 'click' }); }
}

const profiles = [{ id: 'p1', label: 'Board One' }, { id: 'p2', label: 'Board Two' }];
function load({ list, error = null, bindings = {} }) {
  const h = { calls: [], order: [], asks: [], toasts: [], pickers: [], list, listError: error, buttons: [], sessions: [], connects: [] };
  const entries = new Map();
  const nodes = new Map();
  const $ = selector => { if (!nodes.has(selector)) nodes.set(selector, new Node_('div')); return nodes.get(selector); };
  const api = {
    'html-catalog': async ({ operation, input }) => {
      h.calls.push(operation);
      if (operation === 'app_list') { if (h.listError) throw new Error(h.listError); return h.list; }
      if (operation === 'app_get') return entries.get(input.id) || { id: input.id, revision: 1, bindings, definition: { name: 'App', targets: { one: 'One', two: 'Two' } } };
      if (operation === 'app_update') {
        await h.update?.(input);
        const entry = { ...input, revision: input.revision + 1 };
        entries.set(entry.id, entry);
        h.list = h.list.map(item => item.id === entry.id ? { ...item, revision: entry.revision } : item);
        return entry;
      }
      return {};
    },
    'device-list': async () => { h.order.push('device-list'); return profiles.map(profile => ({ profile })); },
    'html-session': async input => { h.sessions.push(input); return { id: 'session' }; },
    htmlAppUrl: async () => { h.order.push('url'); return 'http://127.0.0.1/app'; },
    subscribe() {}, languageChanging: () => false,
  };
  const windowsStub = { windows: new Map(), syncDock() {}, open() {}, register(id, _title, _icon, node) { this.windows.set(id, { node }); }, unregister() {} };
  const context = vm.createContext({
    console, setTimeout, clearTimeout, setInterval: () => 0, Promise, Map, Set, JSON, Object, Array, Number, Error,
    api, $, windows: windowsStub, document: { hidden: false },
    crypto: { randomUUID: () => 'channel' }, addEventListener() {}, removeEventListener() {},
    Option: class extends Node_ { constructor(text, value) { super('option'); this.ownText = text; this.value = value; } },
    t: (zh, _en, params = {}) => zh.replace(/\{([A-Za-z0-9_]+)\}/g, (match, key) => Object.hasOwn(params, key) ? String(params[key]) : match),
    element(tag, text, className) { const node = new Node_(tag); if (text !== undefined) node.ownText = text; if (className) node.className = className; if (tag === 'input') h.pickers.push(node); return node; },
    button(label, action) { const node = new Node_('button'); node.ownText = label; node.addEventListener('click', action); h.buttons.push(node); return node; },
    toast: (message, error = false) => h.toasts.push({ message, error }),
    ask: (title, detail) => { h.asks.push({ title, detail }); return Promise.resolve(true); },
    work: async (_label, action) => action(),
    customAppIcon: () => new Node_('i'), desktopAction() {}, openConnect: profile => h.connects.push(profile),
  });
  vm.runInContext(fs.readFileSync(path.join(__dirname, '../src/renderer/html-apps.js'), 'utf8'), context, { filename: 'html-apps.js' });
  h.context = context; h.library = $('#custom-list'); h.nodes = nodes;
  // The script's own first refresh runs at load; let it finish before a test drives another.
  h.refresh = async () => { await tick(); await vm.runInContext('refreshHtmlApps()', context); };
  h.open = id => vm.runInContext('openHtmlApp', context)(id);
  return h;
}
const apps = (...names) => names.map((name, i) => ({ id: `a${i}`, name, revision: 1 }));
const libraryText = h => vm.runInContext('htmlLibrary', h.context).textContent;
const controls = runtime => runtime.node.children[0].children[0].children;
function connectFrame(runtime) {
  const replies = [], port = { postMessage: reply => replies.push(reply), close() {} };
  runtime.listener({ source: runtime.frame.contentWindow, data: { channel: runtime.channel, attach: true }, ports: [port] });
  return { replies, session: () => port.onmessage({ data: { id: 1, method: 'session', payload: { alias: 'one' } } }) };
}

const tests = {
  async 'a failed refresh keeps the last good list'() {
    const h = load({ list: apps('Alpha') });
    await h.refresh();
    assert.ok(libraryText(h).includes('Alpha'));
    h.listError = 'socket closed';
    await h.refresh();
    assert.ok(libraryText(h).includes('Alpha'), 'the list survives a transient failure');
    assert.ok(!libraryText(h).includes('socket closed'), 'the error text does not replace the library');
  },
  async 'a first refresh that fails shows the error'() {
    const h = load({ list: [], error: 'socket closed' });
    await h.refresh();
    assert.ok(libraryText(h).includes('socket closed'));
  },
  async 'an unchanged catalog does not rebuild the DOM'() {
    const h = load({ list: apps('Alpha', 'Beta') });
    await h.refresh();
    const library = vm.runInContext('htmlLibrary', h.context), shortcuts = vm.runInContext('htmlShortcuts', h.context);
    const before = [library.replaced, shortcuts.replaced];
    await h.refresh(); await h.refresh();
    assert.deepEqual([library.replaced, shortcuts.replaced], before, 'no rebuild while the catalog is the same');
    h.list = [{ ...h.list[0], revision: 2 }, h.list[1]];
    await h.refresh();
    assert.ok(library.replaced > before[0], 'a changed revision rebuilds');
  },
  async 'opening an App asks for devices once and mints the document URL last'() {
    const h = load({ list: apps('Alpha') });
    await h.open('a0');
    assert.deepEqual(h.order, ['device-list', 'url'], 'one device-list for two targets, then the URL');
  },
  async 'a pending or rejected rebind cannot redirect the displayed target or run old operations'() {
    const h = load({ list: apps('Alpha'), bindings: { one: profiles[0] } });
    const runtime = await h.open('a0'), frame = connectFrame(runtime);
    const [, select, connect, other] = controls(runtime);
    let rejectUpdate;
    h.update = () => new Promise((_resolve, reject) => { rejectUpdate = reject; });
    select.value = 'p2';
    const failed = assert.rejects(select.onchange(), /could not save binding/);
    assert.equal(select.value, 'p1', 'only the saved binding is displayed during the save');
    assert.ok(select.disabled && connect.disabled && other.disabled, 'all binding controls are locked');
    connect.click();
    assert.equal(h.connects.length, 0);
    await frame.session();
    assert.equal(frame.replies[0].error.code, 'OPERATION_FAILED');
    assert.equal(h.sessions.length, 0, 'the iframe cannot send an operation through the old binding');

    rejectUpdate(new Error('could not save binding')); await failed;
    assert.equal(select.value, 'p1');
    assert.ok(!select.disabled && !connect.disabled && !other.disabled, 'a rejected save unlocks the old binding');
    connect.click();
    assert.deepEqual(h.connects, [profiles[0]]);
    await frame.session();
    assert.equal(h.sessions[0].revision, 1);
  },
  async 'a successful rebind reloads with the saved target and revision'() {
    const h = load({ list: apps('Alpha'), bindings: { one: profiles[0] } });
    const prior = await h.open('a0');
    const [, select] = controls(prior);
    select.value = 'p2'; await select.onchange();
    assert.equal(prior.disposed, true);
    const runtime = await h.open('a0'), [, saved, connect] = controls(runtime);
    assert.equal(saved.value, 'p2');
    connect.click(); assert.deepEqual(h.connects, [profiles[1]]);
    const frame = connectFrame(runtime);
    await frame.session();
    assert.equal(h.sessions[0].revision, 2);
  },
  async 'an older catalog response does not dispose the newly reloaded App'() {
    const h = load({ list: apps('Alpha'), bindings: { one: profiles[0] } });
    await h.refresh();
    const original = await h.open('a0'), [, select] = controls(original);
    const oldList = h.list, catalog = h.context.api['html-catalog'];
    let finishPoll;
    h.context.api['html-catalog'] = request => request.operation === 'app_list' ? new Promise(resolve => { finishPoll = resolve; }) : catalog(request);
    const polling = h.context.refreshHtmlApps();
    select.value = 'p2'; await select.onchange();
    const reloaded = await h.open('a0');
    assert.equal(reloaded.entry.revision, 2);
    finishPoll(oldList); await polling;
    assert.equal(reloaded.disposed, false, 'a revision-1 response is older than this runtime');
    h.context.api['html-catalog'] = catalog;
    h.list = [{...h.list[0], revision:3}]; await h.refresh();
    assert.equal(reloaded.disposed, true, 'a genuinely newer catalog still invalidates the window');
  },
  async 'importing a file with bindings says they are ignored'() {
    const h = load({ list: [] });
    const importButton = h.buttons.find(b => b.ownText.includes('HTML App JSON'));
    importButton.click();
    const picker = h.pickers.at(-1);
    picker.files = [{ size: 10, text: async () => JSON.stringify({ name: 'X', bindings: { one: { id: 'p1' } } }) }];
    await picker.onchange();
    assert.equal(h.asks.length, 1);
    assert.ok(h.asks[0].detail.includes('忽略'), 'the confirmation says the bindings are ignored');
    assert.ok(h.toasts.some(toast => toast.message.includes('忽略')), 'the result says so too');
    h.asks.length = 0; h.toasts.length = 0;
    importButton.click();
    const plain = h.pickers.at(-1);
    plain.files = [{ size: 10, text: async () => JSON.stringify({ name: 'X' }) }];
    await plain.onchange();
    assert.ok(!h.asks[0].detail.includes('忽略'), 'a file without bindings says nothing about them');
    assert.equal(h.toasts.length, 0);
  },
};

(async () => {
  const only = process.argv[2];
  let failed = 0;
  for (const [name, test] of Object.entries(tests)) {
    if (only && !name.includes(only)) continue;
    try { await test(); console.log(`ok - ${name}`); }
    catch (error) { failed++; console.log(`not ok - ${name}\n  ${error.message}`); }
  }
  if (failed) { console.error(`${failed} HTML Apps check(s) failed`); process.exit(1); }
})();

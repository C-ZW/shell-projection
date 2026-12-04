'use strict';
// Node-level checks of the HTML Apps library (src/renderer/html-apps.js) with a stub DOM and a
// scripted backend: the polled list, a transient refresh failure, the order of the document URL
// and the device list when an App opens, and the import confirmation.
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
  click() { for (const listener of this.listeners.click || []) listener({ type: 'click' }); }
}

function load({ list, error = null }) {
  const h = { calls: [], order: [], asks: [], toasts: [], pickers: [], list, listError: error, buttons: [] };
  const nodes = new Map();
  const $ = selector => { if (!nodes.has(selector)) nodes.set(selector, new Node_('div')); return nodes.get(selector); };
  const api = {
    'html-catalog': async ({ operation, input }) => {
      h.calls.push(operation);
      if (operation === 'app_list') { if (h.listError) throw new Error(h.listError); return h.list; }
      if (operation === 'app_get') return { id: input.id, revision: 1, bindings: {}, definition: { name: 'App', targets: { one: 'One', two: 'Two' } } };
      return {};
    },
    'device-list': async () => { h.order.push('device-list'); return [{ profile: { id: 'p1', label: 'Board' } }]; },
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
    customAppIcon: () => new Node_('i'), desktopAction() {}, openConnect() {},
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

'use strict';
// Terminal input ordering in the bridge (src/renderer/bridge.js), first at the request level and
// then through real device terminal windows (DeviceApp from device-apps.js, device-files.js and
// device-history.js) on a stub DOM, with a native side that finishes requests in any order.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const renderer = file => fs.readFileSync(path.join(__dirname, '../src/renderer', file), 'utf8');
const tick = () => new Promise(resolve => setImmediate(resolve));
async function until(test, label, rounds = 200) {
  for (let i = 0; i < rounds; i++) { if (test()) return; await tick(); }
  throw new Error(`Timed out: ${label}`);
}

// Just enough DOM for DeviceApp to build its terminal window.
class FakeElement {
  constructor(tag) {
    this.tagName = String(tag).toUpperCase(); this.children = []; this.parentElement = null; this.listeners = {};
    this.dataset = {}; this.attributes = {}; this.style = {}; this.className = ''; this.ownText = '';
    this.value = ''; this.hidden = false; this.disabled = false;
    this.classList = { add() {}, remove() {}, contains: () => false, toggle() {} };
  }
  get textContent() { return this.ownText + this.children.map(child => child.textContent).join(''); }
  set textContent(text) { this.children = []; this.ownText = String(text); }
  adopt(node) { if (typeof node === 'string') { const text = new FakeElement('#text'); text.ownText = node; node = text; } node.parentElement = this; return node; }
  append(...nodes) { for (const node of nodes) this.children.push(this.adopt(node)); }
  prepend(...nodes) { this.children.unshift(...nodes.map(node => this.adopt(node))); }
  replaceChildren(...nodes) { this.children = []; this.ownText = ''; this.append(...nodes); }
  insertBefore(node, ref) { node = this.adopt(node); const index = this.children.indexOf(ref); if (index < 0) this.children.push(node); else this.children.splice(index, 0, node); return node; }
  remove() {}
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name] ?? null; }
  addEventListener(type, listener) { (this.listeners[type] ||= []).push(listener); }
  click() { if (!this.disabled) for (const listener of this.listeners.click || []) listener.call(this, { type: 'click', target: this }); }
  focus() {}
  descendants() { return this.children.flatMap(child => [child, ...child.descendants()]); }
  querySelectorAll() { return []; }
  querySelector() { return null; }
}

function harness({ deviceWindows = false } = {}) {
  const calls = [], listeners = {}, toasts = [];
  const backend = { devices: [] };
  const automatic = { 'device-list': () => structuredClone(backend.devices), 'preferences-load': () => ({ version: 1, windows: {}, associations: {} }), 'device-job-list': () => [] };
  const native = {
    core: { invoke: (_name, request) => {
      // Only terminal requests wait for the test; every other native call answers at once
      // (opening a device window first lists its home folder).
      if (request.command !== 'device-request') return Promise.resolve(automatic[request.command]?.() ?? null);
      if (!request.payload?.operation?.startsWith('terminal.')) return Promise.resolve(request.payload?.operation === 'files.list' ? { path: request.payload.input, entries: [], fetchedAt: 0 } : null);
      return new Promise((resolve, reject) => calls.push({ ...request, resolve, reject }));
    } },
    event: { listen: async (topic, callback) => { listeners[topic] = callback; return () => {}; } },
  };
  const terminals = [];
  const document = { createElement: tag => new FakeElement(tag), createTextNode: text => text, body: new FakeElement('body') };
  const context = vm.createContext({
    console, setTimeout, clearTimeout, setImmediate, queueMicrotask, structuredClone, Promise, Map, Set,
    window: { __TAURI__: native, dispatchEvent() {}, addEventListener() {} }, CustomEvent: class {}, document,
    uiLocale: () => 'en', t: (_zh, en, params = {}) => en.replace(/\{(\w+)\}/g, (match, key) => Object.hasOwn(params, key) ? String(params[key]) : match),
    localizeError: message => message,
  });
  vm.runInContext(renderer('bridge.js'), context, { filename: 'bridge.js' });
  if (deviceWindows) {
    Object.assign(context, {
      $: () => { const node = new FakeElement('div'); node.parentElement = new FakeElement('div'); return node; },
      element(tag, text, className) { const node = document.createElement(tag); if (text !== undefined) node.textContent = text; if (className) node.className = className; return node; },
      button(label, action, className) { const node = context.element('button', label, className); node.type = 'button'; node.addEventListener('click', action); return node; },
      names: { files: 'File Manager', editor: 'Text Editor', launcher: 'Run Command', processes: 'Task Manager', terminal: 'Terminal' },
      windows: { windows: new Map(), register(id, title, _icon, node) { this.windows.set(id, { node, title: { textContent: title }, open: false }); }, open(id) { this.windows.get(id).open = true; }, maximize() {}, applyRect() {} },
      state: { connected: false, busy: 0 },
      toast: message => toasts.push(message), ask: async () => true,
      work: async (_label, action) => { try { return await action(); } catch (error) { toasts.push(error.message); } },
      bytes: value => `${value} B`, date: value => String(value), join: (dir, name) => `${dir === '/' ? '' : dir}/${name}`,
      parent: value => value.replace(/\/+$/, '').replace(/\/[^/]*$/, '') || '/', icon: () => '', drawIcon() {}, drawFileIcon() {},
      displayFileType: type => type, closeMenus() {}, showMenu() {}, openConnect() {}, desktopAction() {}, showView() {},
      openExternalEditor() {}, openExternalCopies() {}, requestAnimationFrame: callback => setImmediate(callback),
      Option: class extends FakeElement { constructor(text, value) { super('option'); this.textContent = text; this.value = value; } },
      Terminal: class { constructor() { terminals.push(this); this.written = []; } loadAddon() {} open() {} onData(callback) { this.input = callback; } onResize(callback) { this.resized = callback; } focus() {} reset() {} write(data) { this.written.push(data); } },
      FitAddon: { FitAddon: class { fit() {} } }, ResizeObserver: class { observe() {} },
    });
    vm.runInContext('const api = window.projection;', context);
    for (const file of ['device-apps.js', 'device-files.js', 'device-history.js']) vm.runInContext(renderer(file), context, { filename: file });
  }
  return { api: context.window.projection, calls, listeners, toasts, backend, context };
}
const write = (api,text,id='a',generation=1) => api['device-request']({apiVersion:1,session:{id,generation},operation:'terminal.write',input:text});
const sshDevice = (id, generation) => ({ profile: { id, type: 'ssh', label: id, host: '127.0.0.1', port: 22, username: 'fixture' }, info: { home: '/home/fixture', writable: true }, generation, state: 'connected' });
// Open a device's terminal window the way the desktop does, and type into its xterm.
function terminalWindow(h, entry) {
  const runtime = h.context.openDevice(entry);
  runtime.open('terminal');
  assert.equal(typeof runtime.term.input, 'function', 'the terminal window forwards keystrokes');
  return runtime;
}
const terminalWrites = h => h.calls.filter(call => call.payload.operation === 'terminal.write');
// Values built inside the renderer context have that context's prototypes.
const plain = value => JSON.parse(JSON.stringify(value));
const target = call => `${call.payload.session.id}@${call.payload.session.generation}`;

(async () => {
  // An adversarial native scheduler may finish any admitted blocking worker first.
  // Only admitting one write makes that scheduling freedom harmless.
  let h = harness();
  const command = 'hostname; uptime\r';
  const pending = [...command].map(char=>write(h.api,char));
  await tick();
  assert.equal(h.calls.length,1,'rapid input must not spawn concurrent workers');
  assert.equal(h.api.pendingRequests(),command.length);
  assert.equal(h.api.beginLanguageChange(),false,'queued input blocks language reload');
  let received='';
  for (let i=0;i<command.length;i++) {
    assert.equal(h.calls.length,i+1);
    received+=h.calls[i].payload.input;
    h.calls[i].resolve(null);
    await tick();
  }
  await Promise.all(pending);
  assert.equal(received,command);
  assert.equal(h.api.pendingRequests(),0);

  h=harness();
  const a=write(h.api,'a'), b=write(h.api,'b','b'), next=write(h.api,'c','a',2);
  await tick();
  assert.equal(h.calls.length,3,'independent terminals and generations must not block each other');
  h.calls.forEach(call=>call.resolve(null));
  await Promise.all([a,b,next]);

  h=harness();
  const failed=Promise.allSettled([write(h.api,'x'),write(h.api,'y'),write(h.api,'z')]);
  await tick();
  h.calls[0].reject({code:'CONNECTION_LOST',message:'lost'});
  const results=await failed;
  assert.deepEqual(results.map(result=>result.reason.code),['CONNECTION_LOST','CANCELLED','CANCELLED']);
  assert.equal(h.calls.length,1,'do not replay queued input after uncertain delivery');
  const fresh=write(h.api,'new'); await tick(); h.calls[1].resolve(null); await fresh;

  h=harness();
  const first=write(h.api,'a');
  const envelope={apiVersion:1,session:{id:'a',generation:1},operation:'terminal.write',input:'b'};
  const queued=h.api['device-request'](envelope);
  envelope.session.generation=2;
  await tick(); h.calls[0].resolve(null); await tick();
  assert.equal(h.calls[1].payload.session.generation,1,'queued input retains original session for backend stale check');
  h.calls[1].reject({code:'STALE_SESSION',message:'stale'});
  await first; await assert.rejects(queued,{code:'STALE_SESSION'});

  // Device terminal window: keystrokes typed quickly reach the device once each, in order, with
  // the window's own session, and hold off a language reload until they are delivered.
  h = harness({ deviceWindows: true });
  h.backend.devices = [sshDevice('profile-a', 1)];
  let runtime = terminalWindow(h, h.backend.devices[0]);
  for (const char of command) runtime.term.input(char);
  await until(() => terminalWrites(h).length === 1, 'first keystroke admitted');
  for (let i = 0; i < 5; i++) await tick();
  assert.equal(terminalWrites(h).length, 1, 'a device terminal never has two keystrokes in flight');
  assert.equal(h.api.beginLanguageChange(), false, 'typed input blocks language reload');
  received = '';
  for (let i = 0; i < command.length; i++) {
    await until(() => terminalWrites(h).length === i + 1, `keystroke ${i + 1} admitted`);
    const call = terminalWrites(h)[i];
    assert.deepEqual(plain(call.payload), { apiVersion: 1, session: { id: 'profile-a', generation: 1 }, operation: 'terminal.write', input: command[i] }, 'keystroke uses the window session and the terminal.write operation');
    received += call.payload.input;
    call.resolve(null);
  }
  await until(() => h.api.pendingRequests() === 0, 'all keystrokes delivered');
  assert.equal(received, command);
  assert.equal(terminalWrites(h).length, command.length, 'each keystroke is sent exactly once');
  // Open Shell and resizing go to the same session.
  const openShell = runtime.tools.get('terminal').body.descendants().find(node => node.tagName === 'BUTTON' && node.textContent === 'Open Shell');
  openShell.click();
  await until(() => h.calls.some(call => call.payload.operation === 'terminal.open'), 'Open Shell request');
  const opening = h.calls.find(call => call.payload.operation === 'terminal.open');
  assert.deepEqual(plain(opening.payload.session), { id: 'profile-a', generation: 1 }); opening.resolve(true);
  runtime.term.resized({ cols: 120, rows: 40 });
  await until(() => h.calls.some(call => call.payload.operation === 'terminal.resize'), 'resize request');
  const resizing = h.calls.find(call => call.payload.operation === 'terminal.resize');
  assert.deepEqual(plain([resizing.payload.session, resizing.payload.input]), [{ id: 'profile-a', generation: 1 }, { cols: 120, rows: 40 }]); resizing.resolve(null);

  // Two device windows type at the same time without waiting for each other.
  h = harness({ deviceWindows: true });
  h.backend.devices = [sshDevice('profile-a', 1), sshDevice('profile-b', 1)];
  const [windowA, windowB] = h.backend.devices.map(entry => terminalWindow(h, entry));
  windowA.term.input('a'); windowA.term.input('A'); windowB.term.input('b');
  await until(() => terminalWrites(h).length === 2, 'both windows admitted');
  assert.deepEqual(terminalWrites(h).map(target), ['profile-a@1', 'profile-b@1'], 'each window writes to its own device');
  terminalWrites(h).forEach(call => call.resolve(null));
  await until(() => terminalWrites(h).length === 3, 'queued keystroke of A follows');
  assert.equal(target(terminalWrites(h)[2]), 'profile-a@1'); assert.equal(terminalWrites(h)[2].payload.input, 'A');
  terminalWrites(h)[2].resolve(null);

  // A failed keystroke cancels the ones queued behind it (never replayed) and the window says so.
  h = harness({ deviceWindows: true });
  h.backend.devices = [sshDevice('profile-a', 1)];
  runtime = terminalWindow(h, h.backend.devices[0]);
  for (const char of 'xyz') runtime.term.input(char);
  await until(() => terminalWrites(h).length === 1, 'first keystroke admitted');
  terminalWrites(h)[0].reject({ code: 'CONNECTION_LOST', message: 'lost' });
  await until(() => h.api.pendingRequests() === 0, 'queue settled');
  for (let i = 0; i < 5; i++) await tick();
  assert.equal(terminalWrites(h).length, 1, 'queued keystrokes are not sent after an uncertain delivery');
  assert.equal(runtime.tools.get('terminal').status.textContent, 'The previous terminal input failed. Subsequent input was not sent.', 'the window reports the cancelled input');
  runtime.term.input('n');
  await until(() => terminalWrites(h).length === 2, 'new input after the failure');
  assert.equal(terminalWrites(h)[1].payload.input, 'n'); terminalWrites(h)[1].resolve(null);

  // Reconnect while keystrokes are queued: the device list reports a new generation and the window
  // follows it, but input admitted before keeps the old session (the backend refuses it as stale)
  // and input typed afterwards goes to the new session without waiting behind the old queue.
  h = harness({ deviceWindows: true });
  h.backend.devices = [sshDevice('profile-a', 1)];
  runtime = terminalWindow(h, h.backend.devices[0]);
  runtime.term.input('a'); runtime.term.input('b');
  await until(() => terminalWrites(h).length === 1, 'first keystroke admitted');
  h.backend.devices = [sshDevice('profile-a', 2)];
  h.listeners['devices-changed']({ payload: null });
  await until(() => runtime.entry.generation === 2, 'window follows the reconnect');
  assert.ok(runtime.term.written.some(text => text.includes('Connection state changed')), 'terminal shows the connection change');
  runtime.term.input('c');
  await until(() => terminalWrites(h).length === 2, 'new-generation keystroke admitted at once');
  assert.deepEqual(terminalWrites(h).map(call => [target(call), call.payload.input]), [['profile-a@1', 'a'], ['profile-a@2', 'c']], 'new input is not queued behind the old session');
  terminalWrites(h)[0].resolve(null);
  await until(() => terminalWrites(h).length === 3, 'queued old keystroke released');
  assert.deepEqual([target(terminalWrites(h)[2]), terminalWrites(h)[2].payload.input], ['profile-a@1', 'b'], 'queued input keeps the session it was typed for');
  terminalWrites(h)[2].reject({ code: 'STALE_SESSION', message: 'STALE_SESSION: device connection changed' });
  terminalWrites(h)[1].resolve(null);
  await until(() => h.api.pendingRequests() === 0, 'all settled');
  assert.equal(terminalWrites(h).filter(call => call.payload.session.generation === 2).map(call => call.payload.input).join(''), 'c', 'no old input is retargeted to the new session');
  console.log('terminal input passed: rapid FIFO, independent sessions, failure cancellation, immutable generation, device terminal windows (ordering, own session, cancellation, reconnect)');
})().catch(error => { console.error(error); process.exitCode = 1; });

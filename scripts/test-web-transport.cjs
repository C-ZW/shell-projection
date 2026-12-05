'use strict';
// The web front end's transport (src/renderer/transport-web.js) under the real bridge (bridge.js) and error mapping
// (error-i18n.js), on a stub DOM with a fake WebSocket and a fake clock: claim, queueing, response and error shapes
// (compared with the desktop's native path), terminal-write ordering, server prompts, reconnect, shutdown, the
// beforeunload guard, webapps-open user activation, htmlAppUrl and the PC path chooser. Also checks that html-apps.js
// obtains the HTML-app URL before it builds anything, and that the desktop bundle does not contain the transport.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const renderer = file => fs.readFileSync(path.join(__dirname, '../src/renderer', file), 'utf8');
const tick = () => new Promise(resolve => setImmediate(resolve));
const settle = async (rounds = 5) => { for (let i = 0; i < rounds; i++) await tick(); };
const plain = value => JSON.parse(JSON.stringify(value));
// A promise that never settles lets node exit 0 without finishing; that must fail.
let finished = false;
process.on('exit', code => { if (code === 0 && !finished) { console.error('Web transport test stopped before finishing (a promise never settled)'); process.exitCode = 1; } });

class FakeElement {
  constructor(tag) {
    this.tagName = String(tag).toUpperCase(); this.children = []; this.parentElement = null; this.listeners = {};
    this.dataset = {}; this.attributes = {}; this.style = {}; this.className = ''; this.ownText = '';
    this.value = ''; this.hidden = false; this.disabled = false; this.checked = false; this.open = false; this.type = '';
    this.classList = { add() {}, remove() {}, contains: () => false, toggle() {} };
  }
  get textContent() { return this.ownText + this.children.map(child => child.textContent).join(''); }
  set textContent(text) { this.children = []; this.ownText = String(text); }
  adopt(node) { if (typeof node === 'string') { const text = new FakeElement('#text'); text.ownText = node; node = text; } node.parentElement = this; return node; }
  append(...nodes) { for (const node of nodes) this.children.push(this.adopt(node)); }
  after(node) { this.parentElement?.append(node); }
  replaceChildren(...nodes) { this.children = []; this.ownText = ''; this.append(...nodes); }
  remove() { const parent = this.parentElement; if (parent) { parent.children = parent.children.filter(child => child !== this); this.parentElement = null; } }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name] ?? null; }
  addEventListener(type, listener) { (this.listeners[type] ||= []).push(listener); }
  dispatch(type, extra = {}) {
    const event = { type, target: this, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, ...extra };
    for (const listener of this.listeners[type] || []) listener.call(this, event);
    return event;
  }
  click() { if (!this.disabled) this.dispatch('click'); }
  showModal() { this.open = true; }
  close() { this.open = false; }
  focus() {}
  descendants() { return this.children.flatMap(child => [child, ...child.descendants()]); }
}
const byHook = (root, hook) => root.descendants().filter(node => node.dataset.webHook === hook);
const oneHook = (root, hook) => { const found = byHook(root, hook); assert.equal(found.length, 1, `exactly one ${hook}`); return found[0]; };
const formOf = node => { let current = node; while (current && current.tagName !== 'FORM') current = current.parentElement; return current; };

class FakeWebSocket {
  constructor(url) { this.url = url; this.sent = []; this.closed = null; FakeWebSocket.instances.push(this); }
  send(text) { if (this.closed !== null) throw new Error('closed'); this.sent.push(JSON.parse(text)); }
  close(code = 1000) { if (this.closed !== null) return; this.closed = code; setImmediate(() => this.onclose?.({ code })); }
  open() { this.onopen?.(); }
  deliver(message) { this.onmessage?.({ data: JSON.stringify(message) }); }
  drop(code = 1006) { this.closed = code; this.onclose?.({ code }); }
  requests(command) { return this.sent.filter(message => message.type === 'request' && (!command || message.command === command)); }
}

// A page as the web server serves it: i18n stubs, error-i18n.js, transport-web.js, then bridge.js.
function page({ hash = '#token=test-token', locale = 'en', stored = null } = {}) {
  FakeWebSocket.instances = [];
  const clock = { now: 1000, timers: new Map(), next: 1 };
  const storage = new Map(stored ? [['projection.webToken', stored]] : []);
  const windowListeners = {}, opened = [], toasts = [], replaced = [];
  const location = { hash, pathname: '/', search: '', host: '127.0.0.1:47321', protocol: 'http:', reloads: 0, reload() { this.reloads++; } };
  const body = new FakeElement('body');
  const documentElement = new FakeElement('html');
  const document = { createElement: tag => new FakeElement(tag), createTextNode: text => text, body, documentElement };
  const sandbox = {
    console, setImmediate, queueMicrotask, structuredClone, URL, URLSearchParams, document, location,
    Date: class extends Date { static now() { return clock.now; } },
    setTimeout: (fn, ms = 0) => { const id = clock.next++; clock.timers.set(id, { fn, due: clock.now + ms }); return id; },
    clearTimeout: id => { clock.timers.delete(id); },
    history: { state: null, replaceState(_state, _title, url) { replaced.push(url); location.hash = ''; } },
    sessionStorage: { getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, String(value)) },
    WebSocket: FakeWebSocket, CustomEvent: class { constructor(type, init) { this.type = type; this.detail = init?.detail; } },
    addEventListener: (type, listener) => (windowListeners[type] ||= []).push(listener),
    removeEventListener() {},
    dispatchEvent: event => { for (const listener of windowListeners[event.type] || []) listener(event); },
    open: (...args) => { opened.push(args); return null; },
    uiLocale: () => locale,
    t: (zh, en, params = {}) => (locale === 'en' ? en : zh).replace(/\{(\w+)\}/g, (match, key) => Object.hasOwn(params, key) ? String(params[key]) : match),
    toast: message => toasts.push(message),
    languageChangeBlocked: () => null,
  };
  const context = vm.createContext(sandbox);
  context.window = context;
  for (const file of ['error-i18n.js', 'transport-web.js', 'bridge.js']) vm.runInContext(renderer(file), context, { filename: file });
  const advance = async ms => {
    const target = clock.now + ms;
    for (;;) {
      await settle();
      const due = [...clock.timers].filter(([, timer]) => timer.due <= target).sort((a, b) => a[1].due - b[1].due)[0];
      if (!due) break;
      clock.timers.delete(due[0]); clock.now = Math.max(clock.now, due[1].due); due[1].fn();
    }
    clock.now = target; await settle();
  };
  const fire = (type, extra = {}) => {
    const event = { type, defaultPrevented: false, returnValue: undefined, preventDefault() { this.defaultPrevented = true; }, ...extra };
    for (const listener of windowListeners[type] || []) listener(event);
    return event;
  };
  return { context, api: context.projection, body, documentElement, storage, replaced, opened, toasts, location, clock, advance, fire, sockets: FakeWebSocket.instances };
}
// Authenticate and claim; answer the bridge's startup language-set. Returns the socket.
async function ready(p, hello = {}) {
  const ws = p.sockets.at(-1);
  ws.open();
  ws.deliver({ type: 'hello', protocol: 1, platform: 'macos', localTools: true, externalEditor: true, revealInFinder: true, ...hello });
  ws.deliver({ type: 'claim', ok: true });
  await settle();
  for (const request of ws.requests('language-set')) if (!ws.answered?.has(request.id)) respond(ws, request, null);
  await settle();
  return ws;
}
function respond(ws, request, result) { (ws.answered ||= new Set()).add(request.id); ws.deliver({ type: 'response', id: request.id, ok: true, result }); }
function reject(ws, request, error) { (ws.answered ||= new Set()).add(request.id); ws.deliver({ type: 'response', id: request.id, ok: false, error }); }
const lastRequest = (ws, command) => ws.requests(command).at(-1);
const unanswered = ws => ws.requests().filter(request => !ws.answered?.has(request.id));

// The desktop's bridge over a fake native IPC, for comparing what callers receive.
function desktop(answer, locale = 'en') {
  const calls = [], unsupported = [];
  const context = vm.createContext({
    console, structuredClone, uiLocale: () => locale, t: (zh, en) => locale === 'en' ? en : zh,
    CustomEvent: class { constructor(type, init) { this.type = type; this.detail = init?.detail; } },
    window: {
      __TAURI__: { core: { invoke: async (name, request) => { calls.push([name, request]); return request.command === 'language-set' ? null : answer(request); }, convertFileSrc: (id, scheme) => `${scheme}://localhost/${id}` }, event: { listen: async () => () => {} } },
      dispatchEvent: event => unsupported.push(event.detail),
    },
  });
  vm.runInContext(renderer('error-i18n.js'), context);
  vm.runInContext(renderer('bridge.js'), context);
  return { api: context.window.projection, calls, unsupported };
}
const outcome = async promise => { try { return { ok: true, value: plain(await promise) }; } catch (error) { return { ok: false, name: error.constructor.name, message: error.message, code: error.code }; } };

(async () => {
  // ---- Token, claim and queueing ----
  let p = page();
  assert.equal(p.documentElement.dataset.frontend, 'web');
  assert.equal(p.storage.get('projection.webToken'), 'test-token', 'the token moves to sessionStorage');
  assert.deepEqual(p.replaced, ['/'], 'the token leaves the address bar');
  assert.equal(p.sockets.length, 1);
  assert.equal(p.sockets[0].url, 'ws://127.0.0.1:47321/ws');
  let ws = p.sockets[0];
  const listed = p.api['device-list']();
  ws.open();
  assert.deepEqual(ws.sent, [{ type: 'auth', token: 'test-token' }], 'auth is the first message');
  ws.deliver({ type: 'hello', protocol: 1, platform: 'macos', localTools: true, externalEditor: false, revealInFinder: true });
  assert.equal(p.documentElement.dataset.localTools, 'true');
  assert.equal(p.documentElement.dataset.externalEditor, 'false');
  assert.equal(p.documentElement.dataset.revealInFinder, 'true');
  assert.equal(p.documentElement.dataset.platform, 'macos');
  assert.deepEqual(ws.sent.at(-1), { type: 'claim' });
  // Refused: retried for 2 s (a reload's old socket may still hold the page), then the overlay offers Retry.
  for (let i = 0; i < 20 && !byHook(p.body, 'overlay').length; i++) { ws.deliver({ type: 'claim', ok: false, reason: 'in-use' }); await p.advance(250); }
  const claims = ws.sent.filter(message => message.type === 'claim').length;
  assert(claims >= 8 && claims <= 10, `claims retried for about 2 s (${claims})`);
  const overlay = oneHook(p.body, 'overlay');
  assert.equal(overlay.dataset.kind, 'in-use'); assert.equal(overlay.open, true);
  // Chrome closes a modal dialog on Escape when its cancel cannot be prevented (no user activation since it was shown).
  // The tab cannot work without the claim, so the overlay comes back.
  const dismiss = node => { node.dispatch('cancel', { cancelable: false }); node.open = false; node.dispatch('close'); };
  dismiss(overlay); await p.advance(0);
  assert.equal(overlay.open, true, 'Escape does not dismiss the in-use overlay');
  dismiss(overlay); await p.advance(0);
  assert.equal(overlay.open, true, 'nor a second Escape');
  assert.equal(oneHook(p.body, 'overlay'), overlay);
  assert.equal(ws.requests().length, 0, 'requests wait for the claim');
  oneHook(overlay, 'overlay-action').click();
  assert.deepEqual(ws.sent.at(-1), { type: 'claim' }, 'Retry claims again');
  assert.equal(byHook(p.body, 'overlay').length, 0);
  ws.deliver({ type: 'claim', ok: true });
  await settle();
  assert.deepEqual(ws.requests().map(request => request.command), ['language-set'], 'the startup language goes first');
  assert.deepEqual(ws.requests()[0].payload, { language: 'en' });
  respond(ws, ws.requests()[0], null); await settle();
  assert.deepEqual(ws.requests().map(request => request.command), ['language-set', 'device-list']);
  respond(ws, lastRequest(ws, 'device-list'), [{ profile: { id: 'a' } }]);
  assert.deepEqual(plain(await listed), [{ profile: { id: 'a' } }]);
  assert.equal(new Set(ws.requests().map(request => request.id)).size, ws.requests().length, 'request ids are unique');

  // A stored token is reused after a reload (no fragment); with none, the page asks for the printed address.
  p = page({ hash: '', stored: 'kept' }); p.sockets[0].open();
  assert.deepEqual(p.sockets[0].sent[0], { type: 'auth', token: 'kept' });
  p = page({ hash: '' });
  assert.equal(p.sockets.length, 0, 'no token, no socket');
  assert.equal(oneHook(p.body, 'overlay').dataset.kind, 'auth');
  dismiss(oneHook(p.body, 'overlay')); await p.advance(0);
  assert.equal(oneHook(p.body, 'overlay').open, true, 'Escape does not dismiss the authorization overlay');
  await assert.rejects(p.api['device-list'](), /Not connected to the server/);
  p.location.hash = '#token=late'; p.fire('hashchange');
  assert.equal(p.sockets.length, 1, 'opening the printed address in the tab connects');
  assert.equal(byHook(p.body, 'overlay').length, 0);
  // A wrong token: the server closes with 4401; no reconnect.
  p = page(); p.sockets[0].open(); p.sockets[0].drop(4401); await p.advance(20000);
  assert.equal(p.sockets.length, 1); assert.equal(oneHook(p.body, 'overlay').dataset.kind, 'auth');
  // A different protocol version.
  p = page(); p.sockets[0].open(); p.sockets[0].deliver({ type: 'hello', protocol: 2 });
  assert.equal(oneHook(p.body, 'overlay').dataset.kind, 'protocol');

  // ---- Responses and errors reach callers exactly as on the desktop ----
  const apiErrors = [
    { code: 'STALE_SESSION', message: 'STALE_SESSION: 裝置未連線', recovery: 'List or reconnect sessions.' },
    { code: 'UNSUPPORTED_OPERATION', message: 'UNSUPPORTED_OPERATION: 此裝置不支援 files.search。內容搜尋需要 grep', recovery: 'Discover operations.' },
    { code: 'OPERATION_FAILED', message: '全新錯誤：/tmp/中文.txt', recovery: 'Inspect affected state before retrying.' },
    { code: 'PAGE_INACTIVE', message: '此分頁不是目前的控制分頁', recovery: '' },
  ];
  for (const locale of ['en', 'zh-TW']) {
    for (const error of apiErrors) {
      const native = desktop(() => { throw error; }, locale);
      const expected = await outcome(native.api['device-request']({ apiVersion: 1, operation: 'files.read' }));
      p = page({ locale }); ws = await ready(p);
      const unsupported = []; p.context.addEventListener('projection-unsupported', event => unsupported.push(event.detail));
      const pending = outcome(p.api['device-request']({ apiVersion: 1, operation: 'files.read' }));
      await settle(); reject(ws, lastRequest(ws, 'device-request'), error);
      assert.deepEqual(await pending, expected, `same Error for ${error.code} (${locale})`);
      assert.deepEqual(unsupported, native.unsupported, 'unsupported operations are announced the same way');
    }
  }
  {
    const value = { path: '/tmp', entries: [{ name: 'a', type: 'file' }], fetchedAt: 1 };
    const native = desktop(() => value);
    p = page(); ws = await ready(p);
    const pending = outcome(p.api['device-request']({ apiVersion: 1, operation: 'files.list', input: '/tmp' }));
    await settle();
    assert.deepEqual(lastRequest(ws, 'device-request').payload, { apiVersion: 1, operation: 'files.list', input: '/tmp' }, 'the payload goes to the server unchanged');
    respond(ws, lastRequest(ws, 'device-request'), value);
    assert.deepEqual(await pending, await outcome(native.api['device-request']({ apiVersion: 1, operation: 'files.list', input: '/tmp' })));
    // The desktop still sends exactly the request it always sent.
    assert.deepEqual(plain(native.calls), [['request', { command: 'language-set', payload: { language: 'en' } }], ['request', { command: 'device-request', payload: { apiVersion: 1, operation: 'files.list', input: '/tmp' } }]]);
    const noPayload = desktop(() => 'ok'); await noPayload.api.profiles();
    assert.deepEqual(plain(noPayload.calls[1]), ['request', { command: 'profiles', payload: null }]);
    assert.equal(await noPayload.api.htmlAppUrl('app-1', 'chan'), 'htmlapp://localhost/app-1?chan', 'desktop htmlAppUrl is the convertFileSrc expression');
  }
  // Server-sent error mappings for web-only failures.
  p = page(); ws = await ready(p);
  assert.equal(p.context.localizeError('無法讀取資料夾：Permission denied (os error 13)'), 'Could not read the folder: Permission denied (os error 13)');
  assert.equal(p.context.localizeError(p.context.localizeError('無法讀取資料夾：/Users/u/中文')), 'Could not read the folder: /Users/u/中文', 'idempotent with a Chinese path');
  assert.equal(p.context.localizeError('此分頁不是目前的控制分頁'), 'This tab is not the tab that controls Shell Projection.');

  // ---- Terminal input keeps its order through the web transport ----
  p = page(); ws = await ready(p);
  const write = (text, generation = 1) => p.api['device-request']({ apiVersion: 1, session: { id: 'a', generation }, operation: 'terminal.write', input: text });
  const typed = [...'ls\r'].map(char => write(char));
  await settle();
  for (let i = 0; i < 3; i++) {
    assert.equal(unanswered(ws).length, 1, 'one terminal write on the wire at a time');
    assert.equal(unanswered(ws)[0].payload.input, 'ls\r'[i]);
    respond(ws, unanswered(ws)[0], null); await settle();
  }
  await Promise.all(typed);
  const failing = Promise.allSettled([write('x'), write('y'), write('z')]);
  await settle();
  reject(ws, unanswered(ws)[0], { code: 'OPERATION_FAILED', message: 'lost', recovery: '' });
  assert.deepEqual((await failing).map(result => result.reason.code), ['OPERATION_FAILED', 'CANCELLED', 'CANCELLED']);
  assert.equal(ws.requests('device-request').filter(request => ['x', 'y', 'z'].includes(request.payload.input)).length, 1, 'queued input is not sent after a failure');

  // ---- Server prompts: an in-page dialog owned by the transport ----
  p = page(); ws = await ready(p);
  ws.deliver({ type: 'prompt', id: 7, title: '信任此主機？', message: 'SHA256:abc', accept: '信任', cancel: '取消' });
  ws.deliver({ type: 'prompt', id: 8, title: 'Second', message: 'two', accept: 'Yes', cancel: 'No' });
  let prompt = oneHook(p.body, 'prompt');
  assert.equal(prompt.open, true);
  assert.equal(oneHook(prompt, 'prompt-title').textContent, '信任此主機？');
  assert.equal(oneHook(prompt, 'prompt-message').textContent, 'SHA256:abc');
  assert.equal(oneHook(prompt, 'prompt-accept').textContent, '信任');
  formOf(oneHook(prompt, 'prompt-accept')).dispatch('submit');
  assert.deepEqual(ws.sent.at(-1), { type: 'prompt-reply', id: 7, approved: true });
  prompt = oneHook(p.body, 'prompt');
  assert.equal(oneHook(prompt, 'prompt-title').textContent, 'Second', 'queued prompts follow one another');
  assert.equal(prompt.dispatch('cancel').defaultPrevented, true);
  assert.deepEqual(ws.sent.at(-1), { type: 'prompt-reply', id: 8, approved: false }, 'Escape declines');
  assert.equal(byHook(p.body, 'prompt').length, 0);
  ws.deliver({ type: 'prompt', id: 9, title: 'Timed out', message: '', accept: 'OK', cancel: 'Cancel' });
  const before = ws.sent.length;
  ws.deliver({ type: 'prompt-cancel', id: 9 });
  assert.equal(byHook(p.body, 'prompt').length, 0, 'the server can withdraw a prompt');
  assert.equal(ws.sent.length, before, 'a withdrawn prompt is not answered');
  ws.deliver({ type: 'prompt', id: 10, title: 'Lost', message: '', accept: 'OK', cancel: 'Cancel' });
  oneHook(oneHook(p.body, 'prompt'), 'prompt-cancel');
  ws.drop(); await settle();
  assert.equal(byHook(p.body, 'prompt').length, 0, 'a prompt goes with its connection');

  // ---- Socket loss: in-flight requests fail as "result unknown", reconnect, re-claim, re-read ----
  p = page(); ws = await ready(p);
  const devicesChanged = [], jobs = [];
  p.api.subscribe('devices-changed', payload => devicesChanged.push(payload));
  p.api.subscribe('device-job', job => jobs.push(plain(job)));
  p.api['device-dirty']({ id: 'editor-a', dirty: true }); p.api['device-dirty']({ id: 'editor-b', dirty: true }); p.api['custom-dirty'](true);
  await settle();
  p.api['device-dirty']({ id: 'editor-b', dirty: false }); await settle();
  for (const request of unanswered(ws)) respond(ws, request, null);
  const writing = outcome(p.api['device-request']({ apiVersion: 1, session: { id: 'a', generation: 1 }, operation: 'files.write', input: { path: '/tmp/a' } }));
  await settle();
  ws.drop(1006); await settle();
  const lost = await writing;
  assert.equal(lost.ok, false); assert.equal(lost.code, 'OPERATION_FAILED');
  assert.match(lost.message, /connection to the server was lost\. The operation result is unknown/);
  const banner = oneHook(p.body, 'banner');
  assert.equal(banner.hidden, false); assert.match(banner.textContent, /^Connection to the server lost/);
  const offline = await outcome(p.api['device-list']());
  assert.match(offline.message, /Not connected to the server\. The operation was not sent\./, 'nothing is queued behind a lost connection');
  await p.advance(499); assert.equal(p.sockets.length, 1, 'first retry after 0.5 s');
  await p.advance(1); assert.equal(p.sockets.length, 2);
  p.sockets[1].drop(); await p.advance(999); assert.equal(p.sockets.length, 2, 'backoff doubles');
  await p.advance(1); assert.equal(p.sockets.length, 3);
  for (let i = 0; i < 5; i++) { p.sockets.at(-1).drop(); await p.advance(5000); }
  assert.equal(p.sockets.length, 8, 'backoff stops growing at 5 s');
  ws = p.sockets.at(-1); ws.open();
  ws.deliver({ type: 'hello', protocol: 1, platform: 'macos', localTools: true, externalEditor: true, revealInFinder: true });
  ws.deliver({ type: 'claim', ok: true }); await settle();
  assert.equal(banner.hidden, true, 'the banner goes after the re-claim');
  assert.deepEqual(ws.requests().map(request => request.command), ['language-set']);
  respond(ws, ws.requests()[0], null); await settle();
  assert.deepEqual(ws.requests().map(request => [request.command, request.payload]), [['language-set', { language: 'en' }], ['device-dirty', { id: 'editor-a', dirty: true }], ['custom-dirty', true], ['device-job-list', null]], 'page state the server forgot is sent again; jobs are re-read');
  assert.deepEqual(devicesChanged, [null], 'devices are re-read as after devices-changed');
  respond(ws, lastRequest(ws, 'device-job-list'), [{ id: 3, state: 'completed', revision: 4 }]); await settle();
  assert.deepEqual(jobs, [{ id: 3, state: 'completed', revision: 4 }]);
  assert.deepEqual(p.toasts, ['Reconnected to the server.']);
  // A refused re-claim (another tab took over meanwhile) shows the overlay, and requests stay refused.
  ws.drop(); await p.advance(500); ws = p.sockets.at(-1); ws.open();
  ws.deliver({ type: 'hello', protocol: 1 });
  for (let i = 0; i < 12; i++) { ws.deliver({ type: 'claim', ok: false, reason: 'in-use' }); await p.advance(250); }
  assert.equal(oneHook(p.body, 'overlay').dataset.kind, 'in-use');
  assert.match((await outcome(p.api['device-list']())).message, /not sent/);

  // ---- Server shutdown: banner, no reconnect, editor text untouched ----
  p = page(); ws = await ready(p);
  const flushes = [];
  p.api.subscribe('flush-settings', () => flushes.push(p.api['finish-exit'](true)));
  const busy = outcome(p.api['device-request']({ apiVersion: 1, operation: 'files.read' }));
  ws.deliver({ type: 'event', topic: 'flush-settings', payload: null }); await settle();
  assert.equal(flushes.length, 1);
  assert.deepEqual(lastRequest(ws, 'finish-exit').payload, true, 'the exit handshake works as on the desktop');
  respond(ws, lastRequest(ws, 'finish-exit'), null);
  ws.deliver({ type: 'shutdown' }); await settle();
  assert.equal(await flushes[0], null);
  assert.equal(ws.closed, 1000, 'the page closes its socket');
  const stopped = await busy;
  assert.match(stopped.message, /^The server stopped\. The operation result is unknown/);
  const stoppedBanner = oneHook(p.body, 'banner');
  assert.match(stoppedBanner.className, /stopped/); assert.match(stoppedBanner.textContent, /^The server has stopped\. Unsaved text is still in this tab/);
  await p.advance(60000);
  assert.equal(p.sockets.length, 1, 'no reconnect after an explicit shutdown');
  assert.match((await outcome(p.api['device-list']())).message, /^The server has stopped\. The operation was not sent\./);

  // ---- beforeunload uses the renderer's unsaved-or-busy predicate ----
  p = page(); ws = await ready(p);
  assert.equal(p.fire('beforeunload').defaultPrevented, false, 'nothing unsaved: no question');
  p.context.languageChangeBlocked = () => 'Save or close unsaved edits before changing language.';
  let unload = p.fire('beforeunload');
  assert.equal(unload.defaultPrevented, true); assert.equal(unload.returnValue, '');
  ws.drop(); await settle();
  assert.equal(p.fire('beforeunload').defaultPrevented, true, 'still asks while disconnected');
  assert.equal(p.api.beginLanguageChange(), true);
  assert.equal(p.fire('beforeunload').defaultPrevented, false, 'the language-switch reload already passed the same check');
  p.api.endLanguageChange();
  p.context.languageChangeBlocked = () => { throw new Error('not loaded yet'); };
  assert.equal(p.fire('beforeunload').defaultPrevented, false);
  p.fire('pagehide'); await p.advance(10000);
  assert.equal(p.sockets.length, 1, 'an unloading page does not reconnect');

  // ---- webapps-open: window.open inside the click's task, from the last webapps-list ----
  p = page(); ws = await ready(p);
  const appsListed = p.api['webapps-list'](); await settle();
  respond(ws, lastRequest(ws, 'webapps-list'), [{ id: 'w1', name: 'Docs', url: 'https://example.com/docs', running: false }, { id: 'w2', name: 'Bad', url: 'javascript:alert(1)', running: false }]);
  await appsListed;
  const opening = p.api['webapps-open']({ id: 'w1' });
  assert.deepEqual(plain(p.opened), [['https://example.com/docs', '_blank', 'noopener,noreferrer']], 'opened synchronously, before any await');
  assert.equal(await opening, null, 'returns what the native command returns');
  await assert.rejects(p.api['webapps-open']({ id: 'w2' }), error => error.code === 'INVALID_REQUEST');
  await assert.rejects(p.api['webapps-open']({ id: 'missing' }), /The web app was not found/);
  assert.equal(p.opened.length, 1, 'only http and https addresses open');
  assert.equal(ws.requests('webapps-open').length, 0, 'webapps-open never reaches the server');

  // ---- htmlAppUrl ----
  const urlPending = p.api.htmlAppUrl('app-1', 'chan-1'); await settle();
  assert.deepEqual(lastRequest(ws, 'web-htmlapp-url').payload, { id: 'app-1', channel: 'chan-1' });
  respond(ws, lastRequest(ws, 'web-htmlapp-url'), '/htmlapp/cap123?chan-1');
  assert.equal(await urlPending, '/htmlapp/cap123?chan-1');
  const badUrl = p.api.htmlAppUrl('app-1', 'chan-2'); await settle();
  respond(ws, lastRequest(ws, 'web-htmlapp-url'), 'https://example.com/');
  await assert.rejects(badUrl, /invalid HTML app address/);

  // ---- PC path chooser: each picker returns what the native command returns ----
  p = page(); ws = await ready(p);
  const chooser = () => oneHook(p.body, 'chooser');
  const listing = async (path, parent, entries) => { await settle(); const request = lastRequest(ws, 'pc-list'); assert(!ws.answered?.has(request.id), 'a pc-list request is waiting'); respond(ws, request, { path, parent, entries }); await settle(); return request.payload; };
  const entry = name => oneHook(chooser(), 'chooser-list').descendants().find(node => node.dataset.webHook === 'chooser-entry' && node.dataset.name === name);
  const confirm = () => formOf(oneHook(chooser(), 'chooser-confirm')).dispatch('submit');
  const home = [{ name: 'notes.txt', dir: false }, { name: '.ssh', dir: true }, { name: 'Documents', dir: true }, { name: '.zshrc', dir: false }];
  // choose-key: one file path, hidden entries shown.
  let picked = p.api['choose-key']();
  assert.deepEqual(await listing('/Users/u', '/Users', home), { path: null }, 'the chooser starts in the home directory');
  assert.equal(chooser().dataset.mode, 'key');
  assert.deepEqual(oneHook(chooser(), 'chooser-list').descendants().filter(node => node.dataset.webHook === 'chooser-entry').map(node => node.dataset.name), ['.ssh', 'Documents', '.zshrc', 'notes.txt'], 'folders first, hidden items shown for keys');
  assert.equal(oneHook(chooser(), 'chooser-confirm').disabled, true, 'nothing chosen yet');
  entry('.ssh').click();
  assert.deepEqual(await listing('/Users/u/.ssh', '/Users/u', [{ name: 'id_ed25519', dir: false }, { name: 'id_ed25519.pub', dir: false }]), { path: '/Users/u/.ssh' });
  entry('id_ed25519').click(); confirm();
  assert.equal(await picked, '/Users/u/.ssh/id_ed25519');
  assert.equal(byHook(p.body, 'chooser').length, 0);
  picked = p.api['choose-key'](); await listing('/Users/u/.ssh', '/Users/u', [{ name: 'id_rsa', dir: false }]);
  entry('id_rsa').click(); entry('id_rsa').dispatch('dblclick');
  assert.equal(await picked, '/Users/u/.ssh/id_rsa', 'a double click chooses the file');
  picked = p.api['choose-key'](); await listing('/Users/u/.ssh', '/Users/u', []);
  oneHook(chooser(), 'chooser-cancel').click();
  assert.equal(await picked, null, 'cancelled: null');
  picked = p.api['choose-key'](); await listing('/Users/u/.ssh', '/Users/u', []);
  assert.equal(chooser().dispatch('cancel').defaultPrevented, true);
  assert.equal(await picked, null, 'Escape: null');
  // device-pick-files: several paths; [] when cancelled. Starts where the last pick ended; hidden items off.
  picked = p.api['device-pick-files']();
  assert.deepEqual(await listing('/Users/u', '/Users', home), { path: '/Users/u/.ssh' });
  assert.equal(entry('.zshrc'), undefined, 'hidden items are off for uploads');
  oneHook(chooser(), 'chooser-hidden').checked = true; oneHook(chooser(), 'chooser-hidden').dispatch('change');
  entry('notes.txt').click(); entry('.zshrc').click(); entry('notes.txt').click(); entry('notes.txt').click();
  assert.match(oneHook(chooser(), 'chooser-summary').textContent, /2 files selected/);
  oneHook(chooser(), 'chooser-hidden').checked = false; oneHook(chooser(), 'chooser-hidden').dispatch('change');
  assert.match(oneHook(chooser(), 'chooser-summary').textContent, /1 file selected/, 'hiding items drops them from the selection');
  oneHook(chooser(), 'chooser-hidden').checked = true; oneHook(chooser(), 'chooser-hidden').dispatch('change');
  entry('.zshrc').click();
  confirm();
  assert.deepEqual(plain(await picked), ['/Users/u/.zshrc', '/Users/u/notes.txt']);
  picked = p.api['device-pick-files'](); await listing('/Users/u', '/Users', home);
  oneHook(chooser(), 'chooser-cancel').click();
  assert.deepEqual(plain(await picked), [], 'cancelled: an empty list');
  // device-pick-folder: the current folder; null when cancelled. Files cannot be picked.
  picked = p.api['device-pick-folder'](); await listing('/Users/u', '/Users', home);
  assert.equal(entry('notes.txt').disabled, true);
  entry('Documents').click();
  assert.equal(oneHook(chooser(), 'chooser-confirm').disabled, true, 'cannot choose the old folder while navigating');
  confirm();
  assert.equal(chooser().open, true, 'submitting during navigation does not close the chooser');
  await listing('/Users/u/Documents', '/Users/u', [{ name: 'Reports', dir: true }]);
  oneHook(chooser(), 'chooser-up').click();
  assert.deepEqual(await listing('/Users/u', '/Users', home), { path: '/Users/u' }, 'Up lists the parent');
  oneHook(chooser(), 'chooser-path').value = '/Volumes/other'; oneHook(chooser(), 'chooser-go').click();
  const superseded = lastRequest(ws, 'pc-list');
  oneHook(chooser(), 'chooser-path').value = '/Volumes/data'; oneHook(chooser(), 'chooser-go').click();
  respond(ws, superseded, { path: '/Volumes/other', parent: '/Volumes', entries: [] }); await settle();
  assert.equal(oneHook(chooser(), 'chooser-confirm').disabled, true, 'a superseded response does not enable confirmation');
  assert.deepEqual(await listing('/Volumes/data', '/Volumes', []), { path: '/Volumes/data' }, 'a typed path is listed');
  confirm();
  assert.equal(await picked, '/Volumes/data');
  picked = p.api['device-pick-folder'](); await listing('/Volumes/data', '/Volumes', []);
  oneHook(chooser(), 'chooser-cancel').click();
  assert.equal(await picked, null);
  // A listing error stays in the chooser, localized.
  picked = p.api['device-pick-folder'](); await settle();
  reject(ws, lastRequest(ws, 'pc-list'), { code: 'OPERATION_FAILED', message: '無法讀取資料夾：Permission denied (os error 13)', recovery: '' }); await settle();
  assert.equal(oneHook(chooser(), 'chooser-error').textContent, 'Could not read the folder: Permission denied (os error 13)');
  oneHook(chooser(), 'chooser-home').click();
  assert.deepEqual(await listing('/Users/u', '/Users', home), { path: null }, 'Home lists the home directory');
  oneHook(chooser(), 'chooser-cancel').click(); await picked;
  // custom-import: a .json file, read by the server; null when cancelled, without a request.
  picked = p.api['custom-import']();
  await listing('/Users/u', '/Users', [{ name: 'app.json', dir: false }, { name: 'readme.txt', dir: false }]);
  assert.equal(entry('readme.txt').disabled, true, 'only .json files');
  entry('app.json').click(); confirm(); await settle();
  assert.deepEqual(lastRequest(ws, 'custom-import').payload, { path: '/Users/u/app.json' });
  respond(ws, lastRequest(ws, 'custom-import'), { name: 'Imported', version: 1 });
  assert.deepEqual(plain(await picked), { name: 'Imported', version: 1 }, 'returns the validated definition');
  picked = p.api['custom-import'](); await listing('/Users/u', '/Users', []);
  oneHook(chooser(), 'chooser-cancel').click();
  assert.equal(await picked, null);
  assert.equal(ws.requests('custom-import').length, 1, 'a cancelled import sends nothing');
  // custom-export: folder and file name, written by the server; true, or false when cancelled.
  picked = p.api['custom-export']({ id: 'app-1' });
  await listing('/Users/u', '/Users', [{ name: 'custom-app.json', dir: false }, { name: 'apps', dir: true }]);
  assert.equal(oneHook(chooser(), 'chooser-name').value, 'custom-app.json');
  confirm(); await settle();
  assert.equal(ws.requests('custom-export').length, 0, 'an existing file is not replaced without a second click');
  assert.match(oneHook(chooser(), 'chooser-error').textContent, /Click Replace again/);
  assert.equal(oneHook(chooser(), 'chooser-confirm').textContent, 'Replace');
  confirm(); await settle();
  assert.deepEqual(lastRequest(ws, 'custom-export').payload, { id: 'app-1', path: '/Users/u/custom-app.json' });
  respond(ws, lastRequest(ws, 'custom-export'), true);
  assert.equal(await picked, true);
  picked = p.api['custom-export']({ id: 'app-1' }); await listing('/Users/u', '/Users', [{ name: 'apps', dir: true }]);
  const name = oneHook(chooser(), 'chooser-name');
  name.value = 'apps'; name.dispatch('input'); confirm();
  assert.match(oneHook(chooser(), 'chooser-error').textContent, /A folder with this name exists/);
  name.value = '../x.json'; name.dispatch('input'); confirm();
  assert.match(oneHook(chooser(), 'chooser-error').textContent, /Names cannot contain/);
  name.value = 'mine.json'; name.dispatch('input'); confirm(); await settle();
  assert.deepEqual(lastRequest(ws, 'custom-export').payload, { id: 'app-1', path: '/Users/u/mine.json' });
  respond(ws, lastRequest(ws, 'custom-export'), true); assert.equal(await picked, true);
  picked = p.api['custom-export']({ id: 'app-1' }); await listing('/Users/u', '/Users', []);
  oneHook(chooser(), 'chooser-cancel').click();
  assert.equal(await picked, false, 'cancelled: false');
  assert.equal(ws.requests('custom-export').length, 2);
  // A case-insensitive volume treats custom-app.json and Custom-App.json as one file: ask before replacing it.
  picked = p.api['custom-export']({ id: 'app-1' });
  await listing('/Users/u', '/Users', [{ name: 'Custom-App.json', dir: false }, { name: 'Apps', dir: true }]);
  const folded = oneHook(chooser(), 'chooser-name');
  folded.value = 'custom-app.json'; folded.dispatch('input'); confirm(); await settle();
  assert.equal(ws.requests('custom-export').length, 2, 'a name differing only in case is not replaced without a second click');
  assert.match(oneHook(chooser(), 'chooser-error').textContent, /Click Replace again/);
  folded.value = 'apps'; folded.dispatch('input'); confirm();
  assert.match(oneHook(chooser(), 'chooser-error').textContent, /A folder with this name exists/, 'a folder differing only in case is not a free name');
  oneHook(chooser(), 'chooser-cancel').click();
  assert.equal(await picked, false);
  // The native pickers are never sent to the server; a disconnected page does not open a chooser.
  for (const command of ['choose-key', 'device-pick-files', 'device-pick-folder']) assert.equal(ws.requests(command).length, 0);
  ws.drop(); await settle();
  await assert.rejects(p.api['choose-key'](), /not sent/);
  assert.equal(byHook(p.body, 'chooser').length, 0);

  // ---- Chinese strings come from t() ----
  p = page({ locale: 'zh-TW' }); ws = await ready(p);
  picked = p.api['device-pick-folder'](); await listing('/', null, []);
  assert.equal(oneHook(chooser(), 'chooser-confirm').textContent, '選擇此資料夾');
  assert.equal(oneHook(chooser(), 'chooser-up').disabled, true, 'no parent above /');
  confirm(); assert.equal(await picked, '/');
  ws.drop(); await settle();
  assert.match(oneHook(p.body, 'banner').textContent, /^與伺服器的連線中斷/);

  await htmlAppsTest();
  // The desktop bundle never ships the web transport (npm test builds dist-web first).
  if (fs.existsSync(path.join(__dirname, '../dist-web/index.html'))) assert.equal(fs.existsSync(path.join(__dirname, '../dist-web/transport-web.js')), false, 'dist-web must not contain transport-web.js');
  finished = true;
  console.log('Web transport passed: token, claim retry and overlay, queueing, desktop-identical results and errors, terminal ordering, prompts, reconnect and re-claim, shutdown, beforeunload, webapps-open activation, htmlAppUrl, PC path chooser shapes, HTML-app URL before DOM');
})().catch(error => { console.error(error); process.exit(1); });

// html-apps.js asks for the document URL before it builds DOM or listeners; a failed URL leaves nothing behind.
async function htmlAppsTest() {
  const order = [], listeners = new Set(), layer = new FakeElement('div'), nodes = {};
  let revision = 1, urlFailure = null;
  const $ = selector => { if (selector === '#window-layer') return layer; return nodes[selector] ||= Object.assign(new FakeElement('div'), { parentElement: new FakeElement('div') }); };
  const document = { createElement: tag => { order.push(`create:${tag}`); return new FakeElement(tag); } };
  const windows = { windows: new Map(), register(id, title, icon, node) { this.windows.set(id, { node, open: false }); }, open(id) { this.windows.get(id).open = true; }, unregister(id) { this.windows.delete(id); }, syncDock() {} };
  const api = {
    'html-catalog': async ({ operation, input }) => operation === 'app_list' ? [{ id: 'h1', name: 'H', revision }] : { id: input.id, revision, bindings: {}, definition: { name: 'H', targets: {} } },
    'device-list': async () => [],
    htmlAppUrl: async (id, channel) => { order.push(`url:${id}`); if (urlFailure) throw urlFailure; return `/htmlapp/cap?${channel}`; },
    languageChanging: () => false, subscribe() {},
  };
  const context = vm.createContext({
    console, document, $, api, windows, crypto: { randomUUID: () => 'chan-uuid' }, setInterval() {},
    t: (_zh, en, params = {}) => en.replace(/\{(\w+)\}/g, (match, key) => Object.hasOwn(params, key) ? String(params[key]) : match),
    element(tag, text, className) { const node = document.createElement(tag); if (text !== undefined) node.textContent = text; if (className) node.className = className; return node; },
    button(label, action, className) { const node = context.element('button', label, className); node.addEventListener('click', action); return node; },
    customAppIcon: () => new FakeElement('i'), desktopAction() {}, work: async (_label, action) => action(), ask: async () => true, toast() {}, openConnect() {},
    addEventListener: (type, listener) => { order.push(`listen:${type}`); listeners.add(listener); }, removeEventListener: (type, listener) => listeners.delete(listener),
  });
  vm.runInContext(renderer('html-apps.js'), context, { filename: 'html-apps.js' });
  await settle();
  urlFailure = Object.assign(new Error('no capability'), { code: 'OPERATION_FAILED' });
  order.length = 0;
  await assert.rejects(context.openHtmlApp('h1'), /no capability/);
  assert.deepEqual(order, ['url:h1'], 'no DOM is built when the URL cannot be obtained');
  assert.equal(layer.children.length, 0); assert.equal(listeners.size, 0);
  urlFailure = null; order.length = 0;
  const runtime = await context.openHtmlApp('h1');
  assert.equal(order[0], 'url:h1', 'the URL comes before any DOM');
  assert(order.indexOf('create:section') > 0);
  assert(order.lastIndexOf('url:h1') < order.indexOf('listen:message'), 'no await for the URL between the message listener and registration');
  assert.equal(runtime.frame.src, '/htmlapp/cap?chan-uuid');
  assert.equal(runtime.channel, 'chan-uuid', 'the frame and the MessagePort listener share one channel');
  assert.equal(listeners.size, 1);
  // The 3 s refresh still disposes an app whose definition changed.
  revision = 2; await context.refreshHtmlApps();
  assert.equal(runtime.disposed, true); assert.equal(listeners.size, 0);
  assert.equal(runtime.status.textContent, 'App updated. Please reload.');
}

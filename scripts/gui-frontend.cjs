'use strict';
// How the GUI scenarios (src-tauri/src/smoke*.js) reach a front end. Used by test-ui.cjs, test-devices.cjs and
// test-i18n-ui.cjs; `--frontend=web` selects the browser front end, the default is the desktop app.
//
// - launchTauri(root): the debug desktop app with SHELL_PROJECTION_SMOKE=<root> (a visible WebView window).
// - launchWeb(root): the debug web server (crates/web) with SHELL_PROJECTION_SMOKE=<root> on a port picked once per
//   test root (so localStorage, which belongs to the origin, survives a restart), plus headless system Chrome with a
//   throwaway profile under the root. The server ends the run itself when the page reports (/__smoke/report); a page
//   can ask the driver to stop the server with SIGINT and start it again on the same port by logging
//   "driver: restart-server", and to press a real Escape key in the tab titled T with "driver: press-escape T" (the
//   DevTools protocol over --remote-debugging-pipe; a key event dispatched by script is not trusted and does not
//   reach a <dialog>'s cancel handling). "driver: click X Y T" is a real left click at viewport point (X, Y) in tab T;
//   "driver: silent-listener open" holds a loopback port that never answers (number in <root>/silent-port.txt) until
//   "driver: silent-listener close". Chrome is closed when the server exits; if Chrome dies first the run fails.
//
// Nothing is downloaded: Chrome comes from SP_CHROME, the macOS application, or google-chrome/chromium on PATH.
const { spawn, execFileSync } = require('node:child_process');
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');

const DEFAULT_TIMEOUT_MS = 150000;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

/** `--frontend=web` → 'web'; otherwise 'tauri'. Unknown values are an error. */
function frontendFromArgs(argv = process.argv.slice(2)) {
  let frontend = 'tauri';
  for (const arg of argv) {
    const match = /^--frontend=(.*)$/.exec(arg);
    if (!match) throw new Error(`Unknown argument: ${arg}`);
    if (!['tauri', 'web'].includes(match[1])) throw new Error(`Unknown front end: ${match[1]} (use tauri or web)`);
    frontend = match[1];
  }
  return frontend;
}

/** Artifact file names: web runs write artifacts/web-*, so desktop artifacts are never overwritten. */
function artifactName(frontend, name) { return frontend === 'web' ? `web-${name}` : name; }

function buildTauri() { execFileSync('cargo', ['build', '--locked', '-p', 'shell-projection'], { stdio: 'inherit' }); }
function buildWeb() { execFileSync('cargo', ['build', '--locked', '-p', 'shell-projection-web'], { stdio: 'inherit' }); }

// ---- Desktop ----

/** Runs the desktop app on `root` until it exits; resolves with its exit code. */
function launchTauri(root, { timeoutMs = DEFAULT_TIMEOUT_MS, timeoutMessage = 'Native UI smoke timed out', onTimeout } = {}) {
  const child = spawn(path.resolve('target/debug/shell-projection'), [], { env: { ...process.env, SHELL_PROJECTION_SMOKE: root }, stdio: 'inherit' });
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { onTimeout?.(child.pid); child.kill('SIGKILL'); reject(new Error(timeoutMessage)); }, timeoutMs);
    child.on('error', error => { clearTimeout(timer); reject(error); });
    child.on('exit', code => { clearTimeout(timer); resolve(code); });
  });
}

// ---- Web ----

function onPath(name) {
  for (const dir of String(process.env.PATH || '').split(path.delimiter)) {
    if (!dir) continue;
    const candidate = path.join(dir, name);
    try { fs.accessSync(candidate, fs.constants.X_OK); if (fs.statSync(candidate).isFile()) return candidate; } catch { /* next */ }
  }
  return null;
}
/** The Chrome executable, or an error that says how to provide one. Never downloads anything. */
function findChrome() {
  if (process.env.SP_CHROME) {
    try { fs.accessSync(process.env.SP_CHROME, fs.constants.X_OK); return process.env.SP_CHROME; }
    catch { throw new Error(`SP_CHROME=${process.env.SP_CHROME} is not an executable file`); }
  }
  const mac = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
  try { fs.accessSync(mac, fs.constants.X_OK); return mac; } catch { /* not macOS or not installed */ }
  for (const name of ['google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser']) {
    const found = onPath(name);
    if (found) return found;
  }
  throw new Error('The web GUI tests need Google Chrome or Chromium: install it, or set SP_CHROME to its executable. Nothing is downloaded.');
}

const ports = new Map();
/** One loopback port per test root, picked once and reused by every launch on that root. */
async function portFor(root) {
  const key = path.resolve(root);
  if (!ports.has(key)) {
    ports.set(key, await new Promise((resolve, reject) => {
      const probe = net.createServer();
      probe.on('error', reject);
      probe.listen(0, '127.0.0.1', () => { const { port } = probe.address(); probe.close(() => resolve(port)); });
    }));
  }
  return ports.get(key);
}

function exited(child) {
  return new Promise(resolve => {
    if (child.exitCode !== null || child.signalCode !== null) return resolve({ code: child.exitCode, signal: child.signalCode });
    child.once('exit', (code, signal) => resolve({ code, signal }));
  });
}
async function stop(child, signal, graceMs) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  child.kill(signal);
  const done = await Promise.race([exited(child), sleep(graceMs).then(() => null)]);
  if (!done) { child.kill('SIGKILL'); await exited(child); }
}
function tail(file, lines = 30) {
  try { return fs.readFileSync(file, 'utf8').trimEnd().split('\n').slice(-lines).join('\n'); } catch { return '(no log)'; }
}
function keepArtifact(root, file, suffix) {
  try { fs.mkdirSync('artifacts', { recursive: true }); fs.copyFileSync(file, path.join('artifacts', `${path.basename(root)}-${suffix}`)); } catch { /* nothing to keep */ }
}

/** Starts the web server on the root's port; resolves with {child, url} once it has written its address. */
async function startServer(root, port) {
  const urlFile = path.join(root, 'server-url.txt');
  fs.rmSync(urlFile, { force: true });
  // stdout carries the address with the token: not echoed into the test output.
  const child = spawn(path.resolve('target/debug/shell-projection-web'), ['--port', String(port), '--url-file', urlFile], { env: { ...process.env, SHELL_PROJECTION_SMOKE: root }, stdio: ['ignore', 'ignore', 'inherit'] });
  let failed = null;
  child.once('error', error => { failed = error; });
  const end = Date.now() + 15000;
  while (Date.now() < end) {
    if (failed) throw failed;
    // A page waiting for a restarted server may report (and so end it) before this loop sees the address.
    try { const url = fs.readFileSync(urlFile, 'utf8'); if (url.endsWith('\n')) return { child, url: url.trim() }; } catch { /* not yet */ }
    if (child.exitCode !== null || child.signalCode !== null) throw new Error(`The web server exited before it was ready (code ${child.exitCode}, signal ${child.signalCode})`);
    await sleep(50);
  }
  child.kill('SIGKILL');
  throw new Error('The web server did not write its address within 15 s');
}

function startChrome(root, url) {
  const chrome = findChrome();
  const log = fs.openSync(path.join(root, 'chrome.log'), 'a');
  const args = [
    '--headless', `--user-data-dir=${path.join(root, 'chrome')}`,
    '--no-first-run', '--no-default-browser-check', '--disable-sync', '--disable-background-networking',
    '--disable-component-update', '--disable-default-apps', '--disable-extensions', '--disable-features=Translate,MediaRouter,OptimizationHints',
    '--disable-background-timer-throttling', '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows',
    // The scenarios open the web-app fixture and a second tab with window.open from script (no user gesture).
    '--disable-popup-blocking',
    '--use-mock-keychain', '--password-store=basic', '--window-size=1440,900',
    // Page console messages go to chrome.log (kept in artifacts/ when a run fails).
    '--enable-logging=stderr',
    // DevTools protocol on fds 3/4, used only to close the browser the way a user does (see closeChrome).
    '--remote-debugging-pipe',
    url,
  ];
  const child = spawn(chrome, args, { stdio: ['ignore', log, log, 'pipe', 'pipe'] });
  fs.closeSync(log);
  for (const pipe of [child.stdio[3], child.stdio[4]]) pipe.on('error', () => { /* Chrome is gone */ });
  child.devtools = devtools(child);
  return child;
}
// A minimal DevTools protocol client over the pipe: one JSON message per NUL-terminated chunk in each direction.
function devtools(child) {
  let buffer = '', next = 0;
  const waiting = new Map();
  child.stdio[4].setEncoding('utf8');
  child.stdio[4].on('data', chunk => {
    buffer += chunk;
    for (let end; (end = buffer.indexOf('\0')) >= 0; buffer = buffer.slice(end + 1)) {
      const message = JSON.parse(buffer.slice(0, end)), pending = waiting.get(message.id);
      if (!pending) continue;
      waiting.delete(message.id);
      if (message.error) pending.reject(new Error(`DevTools ${pending.method}: ${message.error.message}`)); else pending.resolve(message.result);
    }
  });
  child.once('exit', () => { for (const pending of waiting.values()) pending.reject(new Error('Chrome exited')); waiting.clear(); });
  return (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    const id = ++next;
    waiting.set(id, { method, resolve, reject });
    child.stdio[3].write(`${JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) })}\0`);
  });
}
// A real (trusted) Escape key press in the tab whose document title is `title`.
async function pressEscape(chrome, title) {
  const { targetInfos } = await chrome.devtools('Target.getTargets');
  const target = targetInfos.find(info => info.type === 'page' && info.title === title);
  if (!target) throw new Error(`No tab titled ${title}`);
  const { sessionId } = await chrome.devtools('Target.attachToTarget', { targetId: target.targetId, flatten: true });
  for (const type of ['keyDown', 'keyUp']) await chrome.devtools('Input.dispatchKeyEvent', { type, key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 }, sessionId);
  await chrome.devtools('Target.detachFromTarget', { sessionId });
}
// A real (trusted) left click at viewport point (x, y) in the tab titled `title`; it counts as user activation.
async function clickAt(chrome, argument) {
  const [, x, y, title] = /^(\d+) (\d+) (.+)$/.exec(argument || '') || [];
  if (!title) throw new Error(`driver: click needs "x y title", got ${argument}`);
  const { targetInfos } = await chrome.devtools('Target.getTargets');
  const target = targetInfos.find(info => info.type === 'page' && info.title === title);
  if (!target) throw new Error(`No tab titled ${title}`);
  const { sessionId } = await chrome.devtools('Target.attachToTarget', { targetId: target.targetId, flatten: true });
  for (const type of ['mousePressed', 'mouseReleased']) await chrome.devtools('Input.dispatchMouseEvent', { type, x: Number(x), y: Number(y), button: 'left', clickCount: 1 }, sessionId);
  await chrome.devtools('Target.detachFromTarget', { sessionId });
}
// A loopback TCP port that accepts connections and never answers, its number written to <root>/silent-port.txt: an
// SSH connection attempt to it stays in progress (waiting for the server's banner) until the port is closed.
function silentListener(root) {
  const sockets = new Set();
  const server = net.createServer(socket => { sockets.add(socket); socket.on('error', () => {}); socket.on('close', () => sockets.delete(socket)); });
  return new Promise((resolve, reject) => {
    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      fs.writeFileSync(path.join(root, 'silent-port.txt'), `${server.address().port}\n`);
      resolve({ close: () => { for (const socket of sockets) socket.destroy(); server.close(); } });
    });
  });
}
// A full browser shutdown. SIGTERM ends headless Chrome without committing pending localStorage writes when a page
// has a beforeunload or pagehide listener (transport-web.js has both), and the i18n scenario needs those writes after
// a restart; Browser.close commits them. SIGTERM, then SIGKILL, only if it does not exit.
async function closeChrome(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  try { child.stdio[3].write(`${JSON.stringify({ id: 1, method: 'Browser.close' })}\0`); } catch { /* pipe closed */ }
  const done = await Promise.race([exited(child), sleep(10000).then(() => null)]);
  if (!done) await stop(child, 'SIGTERM', 5000);
}

/**
 * Runs the web front end on `root` until the server exits; resolves with the server's exit code.
 * `onRestart(code)` is called after each driver-requested SIGINT stop with that server's exit code.
 */
async function launchWeb(root, { timeoutMs = DEFAULT_TIMEOUT_MS, timeoutMessage = 'Web UI smoke timed out', onTimeout, onRestart } = {}) {
  const port = await portFor(root);
  const progress = path.join(root, 'progress.log');
  let progressOffset = 0;
  try { progressOffset = fs.statSync(progress).size; } catch { /* no log yet */ }
  const firstOffset = progressOffset;
  let server = null, chrome = null, silent = null;
  try {
    server = await startServer(root, port);
    chrome = startChrome(root, server.url);
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      if (chrome.exitCode !== null || chrome.signalCode !== null) {
        throw new Error(`Chrome exited (code ${chrome.exitCode}, signal ${chrome.signalCode}) while the web server was running. Chrome log:\n${tail(path.join(root, 'chrome.log'))}`);
      }
      if (server.child.exitCode !== null || server.child.signalCode !== null) break;
      if (Date.now() > deadline) { onTimeout?.(server.child.pid); throw new Error(timeoutMessage); }
      // Requests from the page, logged as "driver: <action>".
      let size = 0;
      try { size = fs.statSync(progress).size; } catch { /* no log yet */ }
      if (size > progressOffset) {
        const fd = fs.openSync(progress, 'r'), buffer = Buffer.alloc(size - progressOffset);
        fs.readSync(fd, buffer, 0, buffer.length, progressOffset); fs.closeSync(fd);
        const text = buffer.toString('utf8'), complete = text.lastIndexOf('\n') + 1;
        progressOffset += Buffer.byteLength(text.slice(0, complete));
        for (const line of text.slice(0, complete).split('\n')) {
          const [, action, argument] = / driver: (\S+)(?: (.+))?$/.exec(line) || [];
          if (!action) continue;
          if (action === 'press-escape') { await pressEscape(chrome, argument); continue; }
          if (action === 'click') { await clickAt(chrome, argument); continue; }
          if (action === 'silent-listener' && argument === 'open' && !silent) { silent = await silentListener(root); continue; }
          if (action === 'silent-listener' && argument === 'close' && silent) { silent.close(); silent = null; continue; }
          if (action !== 'restart-server') throw new Error(`Unknown driver request from the page: ${action}`);
          // SIGINT exercises the server's own exit handshake (flush, shutdown message), then the same port again.
          server.child.kill('SIGINT');
          const { code, signal } = await Promise.race([exited(server.child), sleep(15000).then(() => ({ code: null, signal: 'timeout' }))]);
          if (signal) throw new Error(`The web server did not exit cleanly on SIGINT (${signal})`);
          onRestart?.(code);
          server = await startServer(root, port);
        }
      }
      await sleep(100);
    }
    const code = server.child.exitCode;
    await closeChrome(chrome);
    // The page logs Content-Security-Policy violations and failed resource loads (/__smoke/prelude.js).
    let log = '';
    try { log = fs.readFileSync(progress).subarray(firstOffset).toString('utf8'); } catch { /* no log */ }
    const problems = log.split('\n').filter(line => / (csp violation|resource failed): /.test(line));
    if (problems.length) throw new Error(`The page reported problems:\n${problems.join('\n')}`);
    return code;
  } catch (error) {
    keepArtifact(root, path.join(root, 'chrome.log'), 'chrome.log');
    throw error;
  } finally {
    silent?.close();
    await stop(server?.child, 'SIGKILL', 5000);
    await closeChrome(chrome);
  }
}

module.exports = { frontendFromArgs, artifactName, buildTauri, buildWeb, launchTauri, launchWeb, portFor, findChrome };

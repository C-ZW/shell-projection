// Only the browser front end (crates/web + transport-web.js) has these: run by `npm run test:web` after the shared
// scenarios. The page reloads itself once (phase in sessionStorage) and asks the driver once to stop the server with
// SIGINT and start it again on the same port ("driver: restart-server"); it then reports to the restarted server.
// The test root holds device.conf, pc/upload/{first,second}.txt, an empty pc/download and device/fetch-me.txt.
(async () => {
  // The second tab this scenario opens loads the same page (and this script): it only has to show the overlay.
  if (window.name === 'smoke-second-tab') { window.__smokeLoaded = true; return; }
  const violations = [];
  document.addEventListener('securitypolicyviolation', event => violations.push(`${event.effectiveDirective} ${event.blockedURI}`));
  const wait = async (predicate, label) => { window.__smokeStep?.(label); const end = Date.now() + 20000; while (Date.now() < end) { if (await predicate()) return; await new Promise(resolve => setTimeout(resolve, 40)); } throw new Error(`Timed out: ${label}`); };
  const check = (value, message) => { if (!value) throw new Error(message); };
  const type = (node, value) => { node.value = value; node.dispatchEvent(new Event('input', { bubbles: true })); };
  const hook = (node, name) => node?.querySelector(`[data-web-hook="${name}"]`);
  const phaseKey = 'projection.web-smoke.phase', sessionKey = 'projection.web-smoke.session', testsKey = 'projection.web-smoke.tests';
  const root = window.__smokeRoot, file = `${root}/device.conf`;
  const tests = JSON.parse(sessionStorage.getItem(testsKey) || '[]');
  const passed = name => { tests.push(name); sessionStorage.setItem(testsKey, JSON.stringify(tests)); };
  const banner = () => document.querySelector('[data-web-hook="banner"]');
  // What the page would do on a reload or close: the beforeunload handler's decision, without a real navigation.
  const unloadGuarded = () => { const event = new Event('beforeunload', { cancelable: true }); window.dispatchEvent(event); return event.defaultPrevented; };
  const localEntry = () => deviceApps.entries.find(entry => entry.profile.type === 'local' && entry.state === 'connected');
  const rpc = (entry, operation, input) => api['device-request']({ apiVersion: 1, session: { id: entry.profile.id, generation: entry.generation }, operation: deviceOperationNames[operation] || operation, input: input ?? null });
  const openEditor = async (entry, text) => {
    const runtime = openDevice(entry);
    await runtime.loadFiles(root);
    await runtime.openEntry({ path: file, name: 'device.conf', type: 'file' }, 'editor');
    await wait(() => !runtime.pending.size && runtime.editorText?.value === 'mode=headless\n', 'editor read the file');
    type(runtime.editorText, text);
    check(runtime.dirty(), 'editor text is unsaved');
    return runtime;
  };
  // The in-page PC path chooser, driven the way a user does: Up to /, then one click per folder, then the entries.
  const chooser = () => document.querySelector('[data-web-hook="chooser"]');
  const chooserPath = () => hook(chooser(), 'chooser-path')?.value;
  const chooseFolder = async (mode, folder) => {
    await wait(() => chooser()?.open && chooser().dataset.mode === mode && chooserPath(), `path chooser opens (${mode})`);
    const node = chooser();
    while (chooserPath() !== '/') { const before = chooserPath(); hook(node, 'chooser-up').click(); await wait(() => chooserPath() !== before, `chooser goes up from ${before}`); }
    check(hook(node, 'chooser-up').disabled, 'chooser cannot go above /');
    for (const name of folder.split('/').filter(Boolean)) {
      const entry = [...node.querySelectorAll('[data-web-hook="chooser-entry"]')].find(row => row.dataset.name === name && row.dataset.dir === 'true');
      check(entry, `chooser lists folder ${name} in ${chooserPath()}`);
      const before = chooserPath(); entry.click(); await wait(() => chooserPath() !== before && chooserPath().endsWith(`/${name}`), `chooser opens ${name}`);
    }
    return node;
  };
  const pickEntries = (node, names) => {
    for (const name of names) {
      const entry = [...node.querySelectorAll('[data-web-hook="chooser-entry"]')].find(row => row.dataset.name === name && row.dataset.dir === 'false');
      check(entry && !entry.disabled, `chooser offers file ${name}`); entry.click();
    }
  };
  const topmost = node => { const box = node.getBoundingClientRect(); return node.contains(document.elementFromPoint(box.left + box.width / 2, box.top + 20)); };
  // The driver starts the server again on the same port after a stop; the smoke routes need no token.
  const serverReachable = () => wait(() => window.__smokeProgress('page: server reachable').then(() => true, () => false), 'the server is reachable');
  // Every transfer asks how to handle existing names first (as in smoke_devices.js).
  const answerConflictPolicy = async () => { await wait(() => !chooser() && document.querySelector('dialog:not([id])[open]'), 'conflict policy dialog'); document.querySelector('dialog:not([id])[open] form').requestSubmit(); };
  const transfers = () => [...fileJobs.entries.values()].filter(job => job.kind === 'transfer' && job.state === 'completed').length;

  try {
    await wait(() => window.projection && typeof openDevice === 'function' && document.querySelector('#view-settings .window-titlebar'), 'frontend');
    check(document.documentElement.dataset.frontend === 'web', 'the web transport marks the page');
    await wait(() => document.documentElement.dataset.platform, 'the server says hello');
    check(document.documentElement.dataset.platform === 'macos', 'hello names the platform');
    const phase = sessionStorage.getItem(phaseKey) || 'start';
    if (phase === 'start') {
      const flags = document.documentElement.dataset;
      check(flags.localTools === 'true' && flags.externalEditor === 'true' && flags.revealInFinder === 'true', `hello capability flags: ${JSON.stringify({ ...flags })}`);
      check(getComputedStyle(document.querySelector('#advanced-settings')).display !== 'none', 'local tools are offered on macOS');
      passed('hello capability flags');
      // xterm renders under the page's Content-Security-Policy (no inline script; inline styles allowed).
      const serial = window.openSmokeSerial();
      serial.runtime.term.write('csp-terminal-ok');
      await wait(() => serial.runtime.term.element?.querySelector('.xterm-rows')?.textContent.includes('csp-terminal-ok'), 'xterm renders under the CSP');
      await window.closeSmokeSerial(serial.runtime);
      passed('xterm renders under the CSP');

      const entry = await api['device-connect']({ type: 'local' });
      await wait(() => localEntry(), 'local device listed');
      const runtime = await openEditor(entry, 'unsaved web text\n');
      // A reload or close with unsaved text is guarded; without it, it is not.
      check(unloadGuarded(), 'beforeunload asks while the editor has unsaved text');
      passed('reload/close guarded by beforeunload while text is unsaved');

      // Cmd/Ctrl+W and F11 belong to the browser; Cmd/Ctrl+M still minimizes the active window.
      const editorWindow = windows.windows.get(runtime.editorId);
      check(windows.active === runtime.editorId, 'the editor is the active window');
      const key = init => { const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }); document.dispatchEvent(event); return event.defaultPrevented; };
      check(!key({ key: 'w', ctrlKey: true }) && !key({ key: 'w', metaKey: true }) && editorWindow.open && !editorWindow.closing, 'Cmd/Ctrl+W is left to the browser');
      check(!key({ key: 'F11' }) && !editorWindow.node.hidden, 'F11 is left to the browser');
      check(key({ key: 'm', metaKey: true }) && editorWindow.node.hidden, 'Cmd+M still minimizes');
      document.querySelector(`#window-dock [data-view="${runtime.editorId}"]`).click();
      check(!editorWindow.node.hidden && runtime.editorText.value === 'unsaved web text\n', 'the editor comes back from the Dock');
      passed('browser-owned keys are not bound');

      // The chooser opened over the connection dialog stacks on top of it and fills the key path.
      document.querySelector('#connect-button').click();
      const connection = document.querySelector('#connection-dialog');
      check(connection.open, 'connection dialog open');
      document.querySelector('#connect-form [name="type"][value="ssh"]').click();
      const auth = document.querySelector('#connect-form [name="auth"]'); auth.value = 'key'; auth.dispatchEvent(new Event('change', { bubbles: true }));
      await wait(() => !document.querySelector('#key-fields').hidden, 'key fields shown');
      document.querySelector('#choose-key').click();
      let node = await chooseFolder('key', `${root}/pc/upload`);
      check(topmost(node) && connection.open, 'the path chooser is on top of the connection dialog');
      check(hook(node, 'chooser-hidden').checked, 'the key chooser shows hidden items');
      pickEntries(node, ['first.txt']); hook(node, 'chooser-confirm').click();
      await wait(() => !chooser() && document.querySelector('#connect-form').elements.keyPath.value, 'key chooser closes and fills the key path');
      const keyPath = document.querySelector('#connect-form').elements.keyPath.value;
      check(keyPath.startsWith('/') && keyPath.endsWith('/pc/upload/first.txt') && connection.open, `chosen key path fills the form: ${keyPath}`);
      // Chrome fires a dialog's close event with the next rendered frame (before the animation callbacks), not as a task:
      // on a slow runner or a hidden page it can arrive after the dialog was opened again, and would then look like a
      // close during the attempt below. Wait for it here, so that what is recorded below is the attempt's own.
      let closeDelivered = false;
      connection.addEventListener('close', () => { closeDelivered = true; }, { once: true });
      document.querySelector('#close-connect').click();
      check(!connection.open, 'connection dialog closes');
      await wait(() => closeDelivered, 'the close event of the closed connection dialog is delivered');
      passed('PC path chooser over the connection dialog');

      // While a connection attempt is in progress its dialog refuses Escape: closed, the attempt would go on with its
      // error shown nowhere. The SSH attempt goes to a loopback port the driver holds without answering, so it stays in
      // progress until the driver closes the port. Connect is a real click (user activation): Chrome lets the page
      // prevent the cancel of the first Escape, and closes the dialog on the second although its cancel is prevented.
      await window.__smokeProgress('driver: silent-listener open');
      let silentPort = null;
      await wait(async () => { try { silentPort = (await rpc(entry, 'read', `${root}/silent-port.txt`)).content.trim(); return /^\d+$/.test(silentPort); } catch { return false; } }, 'the driver holds a silent port');
      const pageTitle = document.title;
      document.title = 'smoke-connect-target';
      const form = document.querySelector('#connect-form');
      document.querySelector('#connect-button').click();
      check(connection.open, 'connection dialog open for the silent port');
      // From here to the end of the attempt the dialog must neither close nor fire close; every event is kept with its
      // time, whether the browser made it, and the open state, so that a failure explains itself.
      const connectStart = performance.now();
      const connectEvents = [];
      const recordEvent = event => connectEvents.push(`${event.type}@${Math.round(performance.now() - connectStart)}ms trusted=${event.isTrusted} cancelable=${event.cancelable} open=${connection.open} activation=${navigator.userActivation.isActive}`);
      connection.addEventListener('cancel', recordEvent); connection.addEventListener('close', recordEvent);
      form.querySelector('[name="type"][value="ssh"]').click();
      form.elements.host.value = '127.0.0.1'; form.elements.port.value = silentPort; form.elements.username.value = 'smoke';
      form.elements.auth.value = 'agent'; form.elements.auth.dispatchEvent(new Event('change', { bubbles: true }));
      const submit = document.querySelector('#submit-connect'), box = submit.getBoundingClientRect();
      const point = [Math.round(box.left + box.width / 2), Math.round(box.top + box.height / 2)];
      check(!submit.disabled && submit.contains(document.elementFromPoint(...point)), 'the Connect button can be clicked');
      let trustedClicks = 0;
      submit.addEventListener('click', event => { if (event.isTrusted) trustedClicks++; });
      await window.__smokeProgress(`driver: click ${point[0]} ${point[1]} smoke-connect-target`);
      await wait(() => trustedClicks === 1 && form.dataset.connecting === 'true', 'a real click on Connect starts the attempt');
      // Chrome closes the dialog, if at all, while handling the key press; it must not close even for a moment.
      let connectEscapes = 0;
      const countEscape = event => { if (event.key === 'Escape' && event.isTrusted) connectEscapes++; };
      window.addEventListener('keydown', countEscape, true);
      for (const count of [1, 2, 3]) {
        await window.__smokeProgress('driver: press-escape smoke-connect-target');
        await wait(() => connectEscapes === count, `trusted Escape ${count} reaches the page`);
        await new Promise(resolve => setTimeout(resolve, 0));
        check(connection.open && !connectEvents.some(event => event.startsWith('close')) && form.dataset.connecting === 'true', `Escape ${count} does not close the connection dialog while connecting: open=${connection.open} connecting=${form.dataset.connecting} at ${Math.round(performance.now() - connectStart)}ms events=${JSON.stringify(connectEvents)}`);
      }
      window.removeEventListener('keydown', countEscape, true);
      connection.removeEventListener('cancel', recordEvent); connection.removeEventListener('close', recordEvent);
      await window.__smokeProgress('driver: silent-listener close');
      await wait(() => form.dataset.connecting !== 'true', 'the attempt fails once the port closes');
      check(connection.open && document.querySelector('#connect-error').textContent, `the failure shows in the open dialog: ${document.querySelector('#connect-error').textContent}`);
      document.querySelector('#close-connect').click();
      check(!connection.open, 'connection dialog closes after the attempt');
      document.title = pageTitle;
      passed('Escape does not close the connection dialog while connecting; the failure shows in it');

      // Upload from a PC folder and download to one, through the chooser.
      type(runtime.editorText, 'mode=headless\n');
      await rpc(entry, 'mkdir', `${root}/device/incoming`);
      await runtime.loadFiles(`${root}/device/incoming`);
      const before = transfers();
      const uploading = runtime.uploadFiles();
      node = await chooseFolder('files', `${root}/pc/upload`);
      check(hook(node, 'chooser-confirm').disabled, 'nothing selected yet');
      pickEntries(node, ['first.txt', 'second.txt']);
      check(hook(node, 'chooser-summary').textContent === '已選取 2 個檔案', `two files selected: ${hook(node, 'chooser-summary').textContent}`);
      hook(node, 'chooser-confirm').click();
      await answerConflictPolicy();
      await uploading;
      await wait(() => transfers() > before, 'upload finished');
      for (const name of ['first.txt', 'second.txt']) check((await rpc(entry, 'read', `${root}/device/incoming/${name}`)).content === (await rpc(entry, 'read', `${root}/pc/upload/${name}`)).content, `uploaded ${name}`);
      await runtime.loadFiles(`${root}/device`);
      const label = [...runtime.files.querySelectorAll('.device-file-name')].find(item => item.textContent.includes('fetch-me.txt'));
      check(label, 'device file listed'); label.click();
      check(runtime.selection.size === 1, 'device file selected');
      const downloading = runtime.downloadFiles();
      node = await chooseFolder('folder', `${root}/pc/download`);
      hook(node, 'chooser-confirm').click();
      await answerConflictPolicy();
      await downloading;
      await wait(() => transfers() > before + 1, 'download finished');
      check((await rpc(entry, 'read', `${root}/pc/download/fetch-me.txt`)).content === 'downloaded through the chooser\n', 'downloaded file');
      passed('upload and download through the PC path chooser');

      // Nothing unsaved and nothing running: a reload is not guarded and keeps the device session.
      await wait(() => !languageChangeBlocked() && !api.pendingRequests(), 'idle before reload');
      check(!unloadGuarded(), 'beforeunload lets a clean, idle page go');
      sessionStorage.setItem(sessionKey, JSON.stringify({ id: entry.profile.id, generation: entry.generation }));
      sessionStorage.setItem(phaseKey, 'after-reload');
      location.reload();
      return;
    }
    if (phase === 'after-reload') {
      const saved = JSON.parse(sessionStorage.getItem(sessionKey));
      // The old socket of the reloaded page may still hold the lease: the page retries for 2 s without an overlay.
      const listed = await api['device-list']();
      check(!document.querySelector('[data-web-hook="overlay"]'), 'the reloaded page claimed without the in-use overlay');
      check(listed.some(item => item.profile.id === saved.id && item.state === 'connected' && item.generation === saved.generation), 'a reload keeps the device session');
      await wait(() => deviceApps.entries.some(item => item.profile.id === saved.id && item.state === 'connected'), 'the reloaded page re-reads the devices');
      passed('reload keeps device connections and re-reads state');

      // A lost socket: requests in flight fail as "result unknown", the banner shows, the page re-claims and resends its
      // dirty state, and the editor text is never touched. Sockets opened from here on record how they close.
      const closes = [];
      window.WebSocket = class extends WebSocket { constructor(...args) { super(...args); this.addEventListener('close', event => closes.push(event.code)); } };
      const entry = deviceApps.entries.find(item => item.profile.id === saved.id);
      const runtime = await openEditor(entry, 'kept through socket loss and server stop\n');
      const slow = rpc(entry, 'run', { cwd: root, command: 'sleep 2; printf late' }).then(() => null, error => error);
      await new Promise(resolve => setTimeout(resolve, 200));
      let dropped = await fetch('/__smoke/drop-socket', { method: 'POST' });
      check(dropped.status === 204, `the debug server drops the controller socket: ${dropped.status}`);
      await wait(() => banner() && !banner().hidden && banner().classList.contains('lost'), 'connection-lost banner');
      const failure = await slow;
      check(failure?.message?.includes('操作結果未知'), `in-flight request fails as result unknown: ${failure?.message}`);
      await wait(() => banner().hidden && document.querySelector('#toast').textContent.includes('已重新連線到伺服器'), 'reconnected and re-claimed');
      check(!document.querySelector('[data-web-hook="overlay"]'), 'the re-claim needed no overlay');
      check(runtime.editorText.value === 'kept through socket loss and server stop\n' && runtime.dirty(), 'the editor text survives the lost socket');
      check((await api['device-list']()).some(item => item.profile.id === entry.profile.id && item.state === 'connected' && item.generation === entry.generation), 'the device session survives the lost socket');
      await wait(async () => { const log = (await rpc(entry, 'read', `${root}/progress.log`)).content; return / > device-dirty/.test(log.slice(log.lastIndexOf('smoke: controller socket dropped'))); }, 'the page resends its unsaved-editor state after the re-claim');
      // A second loss, now of a recorded socket: an abnormal close (no close frame), and the page connects again.
      dropped = await fetch('/__smoke/drop-socket', { method: 'POST' });
      check(dropped.status === 204, 'second drop');
      await wait(() => closes.length === 1 && banner().hidden && !document.querySelector('[data-web-hook="overlay"]'), 'reconnected after the second loss');
      check(closes[0] === 1006, `a lost socket closes abnormally: ${closes}`);
      passed('socket loss: banner, result-unknown failure, re-claim, dirty state resent, editor text kept');

      // A second tab of the same desktop gets the "open in another tab" overlay; this tab keeps working.
      const second = window.open(location.pathname, 'smoke-second-tab');
      check(second, 'second tab opened');
      await wait(() => { try { return hook(second.document, 'overlay')?.dataset.kind === 'in-use' && hook(second.document, 'overlay').open; } catch { return false; } }, 'second tab shows the in-use overlay');
      check(!second.document.querySelector('[data-web-hook="banner"]:not([hidden])'), 'second tab shows no connection banner');
      // A real Escape (a trusted key press, from the driver) must not dismiss the overlay: without the claim the tab
      // cannot work, and nothing else would tell the user why.
      const overlay = hook(second.document, 'overlay');
      second.document.title = 'smoke-escape-target';
      let escapes = 0;
      const afterCancel = [];
      second.addEventListener('keydown', event => { if (event.key === 'Escape' && event.isTrusted) escapes++; }, true);
      // Chrome cancels the topmost modal dialog on Escape and, when the cancel cannot be prevented (no user activation),
      // closes it. Look at the overlay one task after the cancel (the second tab's timers run in order).
      overlay.addEventListener('cancel', event => { const cancelable = event.cancelable; second.setTimeout(() => afterCancel.push({ cancelable, open: overlay.open }), 0); });
      for (const count of [1, 2]) {
        await window.__smokeProgress('driver: press-escape smoke-escape-target');
        await wait(() => escapes === count && afterCancel.length === count, `trusted Escape ${count} handled by the second tab`);
        check(afterCancel[count - 1].open && hook(second.document, 'overlay') === overlay && overlay.open && overlay.dataset.kind === 'in-use', `Escape ${count} does not dismiss the in-use overlay: ${JSON.stringify(afterCancel)}`);
      }
      second.document.title = 'Shell Projection';
      // Without a token a tab cannot authorize; opening the printed address in it (a new fragment) connects it.
      second.sessionStorage.removeItem('projection.webToken');
      second.location.reload();
      await wait(() => { try { return second.document.readyState === 'complete' && hook(second.document, 'overlay')?.dataset.kind === 'auth'; } catch { return false; } }, 'a tab without the token shows the authorization overlay');
      const printed = new URL((await rpc(entry, 'read', `${root}/server-url.txt`)).content.trim());
      second.location.hash = printed.hash;
      await wait(() => { try { return hook(second.document, 'overlay')?.dataset.kind === 'in-use'; } catch { return false; } }, 'the printed address authorizes the tab, which finds this tab in control');
      check(!second.location.hash && second.sessionStorage.getItem('projection.webToken') === printed.hash.slice('#token='.length), 'the token moves from the address bar to the tab');
      second.close();
      await wait(() => second.closed, 'second tab closed');
      check((await api['device-list']()).length >= 1 && !document.querySelector('[data-web-hook="overlay"]'), 'the controlling tab keeps working');
      passed('a second tab gets the in-use overlay, which Escape does not dismiss; a tab without the token is authorized by the printed address');

      // Stopping the server (SIGINT, by the driver): settings are flushed, the "server stopped" banner shows, unsaved text stays.
      await window.__smokeProgress('driver: restart-server');
      await wait(() => banner() && !banner().hidden && banner().classList.contains('stopped'), 'server-stopped banner');
      await wait(() => closes.length === 2, 'the stopped socket closes');
      check(closes[1] === 1000, `after the shutdown message the socket closes normally: ${closes}`);
      check(runtime.editorText.value === 'kept through socket loss and server stop\n' && runtime.dirty(), 'the editor text stays after the server stops');
      check(unloadGuarded(), 'closing the stopped tab with unsaved text is still guarded');
      let refused = null; try { await api['device-list'](); } catch (error) { refused = error; }
      check(refused?.message === '伺服器已停止；操作未送出。', `requests after the stop are not sent: ${refused?.message}`);
      check(!document.querySelector('[data-web-hook="overlay"]'), 'no overlay after the stop');
      passed('server stop: settings flushed, stopped banner, editor text kept, nothing sent');
      check(!violations.length, `no Content-Security-Policy violations: ${violations.join('; ')}`);
      sessionStorage.removeItem(phaseKey); sessionStorage.removeItem(sessionKey); sessionStorage.removeItem(testsKey);
      await serverReachable();
      await window.__smokeReport({ ok: true, runtime: 'Web / headless Chrome', tests });
      return;
    }
    throw new Error(`Unexpected web smoke phase: ${phase}`);
  } catch (error) {
    sessionStorage.removeItem(phaseKey);
    // After the stop request the report goes to the restarted server.
    await serverReachable().catch(() => {});
    await window.__smokeReport({ ok: false, error: `${error.message}\n${error.stack || ''}`, tests, violations });
  }
})();

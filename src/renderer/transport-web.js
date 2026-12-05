'use strict';
// Web front end only. The web server's index.html loads this file after i18n.js and error-i18n.js and before
// bridge.js; the desktop bundle (dist-web) never contains it. It defines window.projectionTransport, which bridge.js
// uses instead of the desktop's native IPC: one authenticated WebSocket for requests, events and prompts, plus
// in-page replacements for the desktop's native pickers and dialogs. Admission, language pause, terminal-write
// ordering and error mapping stay in bridge.js for both front ends.
(() => {
  const PROTOCOL = 1;
  const TOKEN_KEY = 'projection.webToken';
  const CLAIM_RETRY_MS = 2000, CLAIM_RETRY_STEP_MS = 250;
  const BACKOFF_FIRST_MS = 500, BACKOFF_MAX_MS = 5000;
  // The recovery text the server's ApiError carries for OPERATION_FAILED (crates/core/src/api.rs).
  const RECOVERY = 'Inspect affected state before retrying. A failed or cancelled write may have partially completed.';
  const root = document.documentElement;
  root.dataset.frontend = 'web';

  const apiError = (message, code = 'OPERATION_FAILED') => ({code, message, recovery: RECOVERY});
  const resultUnknown = () => apiError(stopped
    ? t('伺服器已停止；操作結果未知，請先查證再重試。', 'The server stopped. The operation result is unknown; check the state before retrying.')
    : t('與伺服器的連線中斷；操作結果未知，請先查證再重試。', 'The connection to the server was lost. The operation result is unknown; check the state before retrying.'));
  const notSent = () => apiError(stopped
    ? t('伺服器已停止；操作未送出。', 'The server has stopped. The operation was not sent.')
    : t('未連線到伺服器；操作未送出。', 'Not connected to the server. The operation was not sent.'));

  const listeners = new Map();            // topic → Set of handlers
  const inflight = new Map();             // request id → {command, payload, resolve, reject}
  const queued = [];                      // requests made before the first claim
  const dirtyDevices = new Set();         // device-dirty ids last sent as dirty; the server forgets them with the socket
  const webappUrls = new Map();           // id → URL from the last webapps-list, for a synchronous window.open
  let dirtyCustom = false;
  let token = takeToken();
  let socket = null, phase = 'idle', everClaimed = false, stopped = false, fatal = null, unloading = false;
  let nextId = 1, backoff = BACKOFF_FIRST_MS, reconnectTimer = null, claimTimer = null, claimDeadline = 0;

  function make(tag, {text, className, hook, type} = {}) {
    const node = document.createElement(tag);
    if (text !== undefined) node.textContent = text;
    if (className) node.className = className;
    if (hook) node.dataset.webHook = hook;
    if (type) node.type = type;
    return node;
  }
  function tokenFromHash() {
    const value = new URLSearchParams(String(location.hash || '').replace(/^#/, '')).get('token');
    return value && value.length <= 512 ? value : null;
  }
  // The token arrives once in the URL fragment (never sent over HTTP), moves to sessionStorage and leaves the address bar.
  function takeToken() {
    const fresh = tokenFromHash();
    if (fresh) {
      try { sessionStorage.setItem(TOKEN_KEY, fresh); } catch { /* kept in memory for this page */ }
      history.replaceState(history.state, '', `${location.pathname}${location.search}`);
      return fresh;
    }
    try { return sessionStorage.getItem(TOKEN_KEY); } catch { return null; }
  }

  // ---- Banner (non-blocking) and overlay (blocking) ----
  let bannerNode = null;
  function banner(text, kind = 'lost') {
    if (!bannerNode) { bannerNode = make('div', {className: 'web-banner', hook: 'banner'}); document.body.append(bannerNode); }
    bannerNode.textContent = text; bannerNode.className = `web-banner ${kind}`;
    bannerNode.setAttribute('role', kind === 'stopped' ? 'alert' : 'status');
    bannerNode.hidden = false;
  }
  function hideBanner() { if (bannerNode) bannerNode.hidden = true; }
  let overlayNode = null;
  function overlay(kind) {
    const texts = {
      'in-use': [t('此桌面已在另一個分頁開啟', 'This desktop is open in another tab'), t('一次只能由一個分頁操作 Shell Projection。請關閉另一個分頁，或重新整理這個分頁；然後按「重試」。', 'Only one tab can operate Shell Projection at a time. Close the other tab or reload this one, then click Retry.'), t('重試', 'Retry'), retryClaim],
      auth: [t('無法驗證此分頁', 'This tab could not be authorized'), t('請開啟伺服器啟動時顯示的完整網址（含 #token=…）。', 'Open the full address the server printed when it started (including #token=…).'), null, null],
      protocol: [t('伺服器版本與此頁面不符', 'The server version does not match this page'), t('請重新整理此頁。', 'Reload this page.'), t('重新整理', 'Reload'), () => location.reload()],
    }[kind];
    if (overlayNode?.dataset.kind === kind && overlayNode.open) return;
    hideOverlay();
    overlayNode = make('dialog', {className: 'web-overlay', hook: 'overlay'}); overlayNode.dataset.kind = kind;
    const form = make('form');
    form.append(make('span', {text: 'SHELL PROJECTION', className: 'eyebrow'}), make('h2', {text: texts[0], hook: 'overlay-title'}), make('p', {text: texts[1], className: 'muted'}));
    if (texts[2]) {
      const footer = make('div', {className: 'dialog-footer'}), action = make('button', {text: texts[2], className: 'primary', hook: 'overlay-action', type: 'button'});
      action.addEventListener('click', texts[3]); footer.append(action); form.append(footer);
    }
    overlayNode.append(form);
    // Chrome closes a modal dialog on Escape anyway when its cancel cannot be prevented (no user activation since it
    // was shown). The tab cannot work until this condition is resolved, so the overlay comes back, in a task of its own
    // (reopened inside its own close event, Chrome closes it on the next Escape without firing close again).
    const node = overlayNode, restore = () => setTimeout(() => { if (overlayNode === node && !node.open) node.showModal(); }, 0);
    node.addEventListener('cancel', event => { event.preventDefault(); if (!event.cancelable) restore(); });
    node.addEventListener('close', restore);
    document.body.append(overlayNode); overlayNode.showModal();
  }
  function hideOverlay() { if (overlayNode) { if (overlayNode.open) overlayNode.close(); overlayNode.remove(); overlayNode = null; } }
  function fail(kind) {
    fatal = kind; phase = 'fatal'; clearTimeout(reconnectTimer); clearTimeout(claimTimer);
    for (const entry of queued.splice(0)) entry.reject(notSent());
    for (const [id, entry] of inflight) { inflight.delete(id); entry.reject(resultUnknown()); }
    prompts.dropAll();
    overlay(kind);
    if (socket) { const closing = socket; socket = null; try { closing.close(1000); } catch { /* already closed */ } }
  }

  // ---- Socket, authentication and claim ----
  function connect() {
    reconnectTimer = null;
    if (stopped || fatal || unloading || socket) return;
    if (!token) return fail('auth');
    phase = 'connecting';
    let ws;
    try { ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`); }
    catch { phase = 'down'; return scheduleReconnect(); }
    socket = ws;
    ws.onopen = () => { if (socket === ws) send({type: 'auth', token}); };
    ws.onmessage = event => { if (socket === ws) receive(event.data); };
    ws.onerror = () => {};
    ws.onclose = event => { if (socket === ws) closed(event.code); };
  }
  function scheduleReconnect() {
    clearTimeout(reconnectTimer);
    reconnectTimer = setTimeout(connect, backoff);
    backoff = Math.min(backoff * 2, BACKOFF_MAX_MS);
  }
  function send(message) { if (!socket) return false; try { socket.send(JSON.stringify(message)); return true; } catch { return false; } }
  function receive(text) {
    let message;
    try { message = JSON.parse(text); } catch { return; }
    if (!message || typeof message !== 'object') return;
    if (message.type === 'hello') hello(message);
    else if (message.type === 'claim') claimed(message);
    else if (message.type === 'response') respond(message);
    else if (message.type === 'event') emit(message.topic, message.payload);
    else if (message.type === 'prompt') prompts.show(message);
    else if (message.type === 'prompt-cancel') prompts.cancel(message.id);
    else if (message.type === 'shutdown') shutdown();
  }
  function hello(message) {
    if (phase !== 'connecting') return;
    if (message.protocol !== PROTOCOL) return fail('protocol');
    root.dataset.platform = typeof message.platform === 'string' ? message.platform : '';
    root.dataset.localTools = String(message.localTools === true);
    root.dataset.externalEditor = String(message.externalEditor === true);
    root.dataset.revealInFinder = String(message.revealInFinder === true);
    phase = 'claiming'; claimDeadline = Date.now() + CLAIM_RETRY_MS; sendClaim();
  }
  function sendClaim() { claimTimer = null; if (phase === 'claiming') send({type: 'claim'}); }
  // A refused claim is retried for 2 s (a reload's old socket may still hold the page), then the overlay asks.
  function claimed(message) {
    if (phase !== 'claiming') return;
    if (message.ok === true) return granted();
    if (Date.now() < claimDeadline) { claimTimer = setTimeout(sendClaim, CLAIM_RETRY_STEP_MS); return; }
    overlay('in-use');
  }
  function retryClaim() {
    hideOverlay();
    if (phase === 'claiming') { claimDeadline = Date.now() + CLAIM_RETRY_MS; sendClaim(); }
    else if (phase === 'down') { backoff = BACKOFF_FIRST_MS; clearTimeout(reconnectTimer); connect(); }
  }
  function granted() {
    const reclaimed = everClaimed;
    phase = 'ready'; everClaimed = true; backoff = BACKOFF_FIRST_MS;
    hideOverlay(); hideBanner();
    for (const entry of queued.splice(0)) transmit(entry);
    if (reclaimed) resync();
  }
  // After a re-claim the page keeps its windows and editor text; it tells the server what the old socket's page
  // state was, then re-reads devices and jobs the way a freshly loaded page does.
  async function resync() {
    await request('language-set', {language: uiLocale()}).catch(() => {});
    for (const id of [...dirtyDevices]) request('device-dirty', {id, dirty: true}).catch(() => {});
    if (dirtyCustom) request('custom-dirty', true).catch(() => {});
    emit('devices-changed', null);
    try { const jobs = await request('device-job-list', null); if (Array.isArray(jobs)) for (const job of jobs) emit('device-job', job); }
    catch { /* the next device-job event or a manual refresh reads them */ }
    if (phase === 'ready' && typeof toast === 'function') toast(t('已重新連線到伺服器。', 'Reconnected to the server.'));
  }
  function closed(code) {
    socket = null; phase = stopped ? 'stopped' : 'down'; clearTimeout(claimTimer);
    prompts.dropAll();
    for (const [id, entry] of inflight) { inflight.delete(id); entry.reject(resultUnknown()); }
    if (unloading || fatal) return;
    if (stopped) return;
    if (code === 4401) return fail('auth');
    if (code === 4400) return fail('protocol');
    banner(everClaimed
      ? t('與伺服器的連線中斷，正在重新連線…畫面與未儲存的文字都會保留。', 'Connection to the server lost. Reconnecting… Windows and unsaved text are kept.')
      : t('無法連線到伺服器，正在重試…', 'Cannot reach the server. Retrying…'));
    scheduleReconnect();
  }
  function shutdown() {
    stopped = true; phase = 'stopped'; clearTimeout(reconnectTimer); clearTimeout(claimTimer);
    for (const entry of queued.splice(0)) entry.reject(notSent());
    hideOverlay();
    banner(t('伺服器已停止。未儲存的文字仍在這個分頁中；關閉前請先複製保存。', 'The server has stopped. Unsaved text is still in this tab; copy it before closing.'), 'stopped');
    if (socket) { const closing = socket; try { closing.close(1000); } catch { closed(1000); } }
  }

  // ---- Requests and events ----
  function request(command, payload) {
    return new Promise((resolve, reject) => {
      const entry = {id: nextId++, command, payload, resolve, reject};
      if (phase === 'ready') transmit(entry);
      else if (stopped || fatal || everClaimed) reject(notSent());
      else queued.push(entry);
    });
  }
  function transmit(entry) {
    inflight.set(entry.id, entry);
    if (entry.command === 'device-dirty' && typeof entry.payload?.id === 'string') {
      if (entry.payload.dirty === true) dirtyDevices.add(entry.payload.id); else dirtyDevices.delete(entry.payload.id);
    }
    if (entry.command === 'custom-dirty') dirtyCustom = entry.payload === true;
    if (!send({type: 'request', id: entry.id, command: entry.command, payload: entry.payload ?? null})) {
      inflight.delete(entry.id); entry.reject(notSent());
    }
  }
  function respond(message) {
    const entry = inflight.get(message.id);
    if (!entry) return;
    inflight.delete(message.id);
    if (message.ok === true) {
      if (entry.command === 'webapps-list' && Array.isArray(message.result)) {
        webappUrls.clear();
        for (const app of message.result) if (app && typeof app.id === 'string' && typeof app.url === 'string') webappUrls.set(app.id, app.url);
      }
      entry.resolve(message.result ?? null);
    } else {
      const error = message.error;
      entry.reject(error && typeof error === 'object' && typeof error.message === 'string' ? error : apiError(String(error ?? 'unknown error')));
    }
  }
  function emit(topic, payload) {
    for (const handler of [...(listeners.get(topic) || [])]) {
      try { handler(payload); } catch (error) { console.error(error); }
    }
  }

  // ---- Prompts from the server (SSH host-key trust and every other confirmation) ----
  const prompts = {
    queue: [], active: null, node: null,
    show(message) {
      if (!Number.isSafeInteger(message.id)) return;
      this.queue.push({...message, socket});
      if (!this.active) this.next();
    },
    next() {
      this.active = this.queue.shift() || null;
      if (!this.active) return;
      const prompt = this.active;
      const node = this.node = make('dialog', {className: 'web-prompt', hook: 'prompt'});
      const form = make('form'), footer = make('div', {className: 'dialog-footer'});
      const cancel = make('button', {text: String(prompt.cancel || t('取消', 'Cancel')), hook: 'prompt-cancel', type: 'button'});
      const accept = make('button', {text: String(prompt.accept || t('確認', 'Confirm')), className: 'primary', hook: 'prompt-accept', type: 'submit'});
      form.append(make('span', {text: t('這台電腦', 'This computer'), className: 'eyebrow'}), make('h2', {text: String(prompt.title ?? ''), hook: 'prompt-title'}), make('p', {text: String(prompt.message ?? ''), className: 'muted web-prompt-message', hook: 'prompt-message'}));
      footer.append(cancel, accept); form.append(footer); node.append(form);
      form.addEventListener('submit', event => { event.preventDefault(); this.answer(prompt, true); });
      cancel.addEventListener('click', () => this.answer(prompt, false));
      node.addEventListener('cancel', event => { event.preventDefault(); this.answer(prompt, false); });
      document.body.append(node); node.showModal(); cancel.focus();
    },
    answer(prompt, approved) {
      if (this.active !== prompt) return;
      if (socket === prompt.socket) send({type: 'prompt-reply', id: prompt.id, approved});
      this.close();
    },
    close() { if (this.node) { if (this.node.open) this.node.close(); this.node.remove(); } this.node = null; this.active = null; this.next(); },
    cancel(id) {
      this.queue = this.queue.filter(prompt => prompt.id !== id);
      if (this.active?.id === id) this.close();
    },
    // A prompt belongs to its connection: the server answers it with false when the socket goes.
    dropAll() { this.queue = []; if (this.node) { if (this.node.open) this.node.close(); this.node.remove(); } this.node = null; this.active = null; },
  };

  // ---- PC path chooser: the in-page stand-in for the desktop's native file and folder pickers ----
  const chooserModes = {
    key: {title: () => t('選擇 SSH 私鑰', 'Choose SSH private key'), pick: 'file', hidden: true, cancelled: null},
    files: {title: () => t('選擇要上傳的檔案', 'Choose files to upload'), pick: 'files', cancelled: 'empty-list'},
    folder: {title: () => t('選擇資料夾', 'Choose folder'), pick: 'folder', cancelled: null},
    import: {title: () => t('匯入 App 定義', 'Import App definition'), pick: 'file', accept: name => /\.json$/i.test(name), cancelled: null},
    export: {title: () => t('匯出 App 定義', 'Export App definition'), pick: 'save', name: 'custom-app.json', cancelled: null},
  };
  const joinPath = (dir, name) => `${dir === '/' ? '' : String(dir).replace(/\/+$/, '')}/${name}`;
  let chooserOpen = false, lastDirectory = null;
  function choosePath(modeName) {
    const mode = chooserModes[modeName];
    // What the native picker returns when cancelled: null, false, or a fresh empty list.
    const cancelled = () => mode.cancelled === 'empty-list' ? [] : mode.cancelled;
    if (chooserOpen) return Promise.resolve(cancelled());
    chooserOpen = true;
    return new Promise(resolve => {
      const state = {path: null, parent: null, entries: [], selected: new Set(), sequence: 0, replace: null, loading: false};
      const node = make('dialog', {className: 'web-path-chooser', hook: 'chooser'}); node.dataset.mode = modeName;
      const form = make('form');
      const up = make('button', {text: '↑', hook: 'chooser-up', type: 'button'}); up.setAttribute('aria-label', t('上一層', 'Up one level'));
      const home = make('button', {text: t('家目錄', 'Home'), hook: 'chooser-home', type: 'button'});
      const pathInput = make('input', {hook: 'chooser-path'}); pathInput.setAttribute('aria-label', t('路徑', 'Path')); pathInput.spellcheck = false;
      const go = make('button', {text: t('前往', 'Go'), hook: 'chooser-go', type: 'button'});
      const bar = make('div', {className: 'web-path-bar'}); bar.append(up, home, pathInput, go);
      const list = make('div', {className: 'web-path-list', hook: 'chooser-list'}); list.setAttribute('role', 'listbox');
      if (mode.pick === 'files') list.setAttribute('aria-multiselectable', 'true');
      const showHidden = make('input', {hook: 'chooser-hidden', type: 'checkbox'}); showHidden.checked = Boolean(mode.hidden);
      const hiddenLabel = make('label', {className: 'web-path-hidden'}); hiddenLabel.append(showHidden, t('顯示隱藏項目', 'Show hidden items'));
      const summary = make('span', {hook: 'chooser-summary'});
      const options = make('div', {className: 'web-path-options'}); options.append(hiddenLabel, summary);
      const nameInput = make('input', {hook: 'chooser-name'}); nameInput.value = mode.name || ''; nameInput.spellcheck = false;
      const nameLabel = make('label', {className: 'web-path-name'}); nameLabel.append(t('檔名', 'File name'), nameInput);
      const error = make('p', {className: 'inline-error', hook: 'chooser-error'}); error.setAttribute('role', 'alert');
      const footer = make('div', {className: 'dialog-footer'});
      const cancel = make('button', {text: t('取消', 'Cancel'), hook: 'chooser-cancel', type: 'button'});
      const confirm = make('button', {className: 'primary', hook: 'chooser-confirm', type: 'submit'});
      footer.append(cancel, confirm);
      form.append(make('span', {text: t('這台電腦', 'This computer'), className: 'eyebrow'}), make('h2', {text: mode.title()}), bar, list, ...(mode.pick === 'save' ? [nameLabel] : []), options, error, footer);
      node.append(form);

      const finish = value => {
        if (!chooserOpen || node.dataset.finished) return;
        node.dataset.finished = 'true'; chooserOpen = false; state.sequence++;
        if (node.open) node.close(); node.remove(); resolve(value);
      };
      const confirmLabel = () => mode.pick === 'save' ? (state.replace ? t('取代', 'Replace') : t('儲存', 'Save')) : mode.pick === 'folder' ? t('選擇此資料夾', 'Choose This Folder') : t('選擇', 'Choose');
      const update = () => {
        confirm.textContent = confirmLabel();
        const ready = state.path !== null && !state.loading;
        confirm.disabled = !ready || ((mode.pick === 'file' || mode.pick === 'files') && !state.selected.size) || (mode.pick === 'save' && !nameInput.value.trim());
        up.disabled = !state.parent;
        summary.textContent = mode.pick === 'files' && state.selected.size ? t('已選取 {count} 個檔案', state.selected.size === 1 ? '{count} file selected' : '{count} files selected', {count: state.selected.size}) : '';
      };
      // Selection changes restyle the rows in place, so a double click still lands on the row it started on.
      const showSelection = () => {
        for (const row of list.children) {
          if (row.dataset.webHook !== 'chooser-entry') continue;
          const selected = state.selected.has(row.dataset.name);
          row.classList.toggle('selected', selected); row.setAttribute('aria-selected', String(selected));
        }
        update();
      };
      const render = () => {
        list.replaceChildren();
        const visible = state.entries.filter(entry => showHidden.checked || !entry.name.startsWith('.'))
          .sort((a, b) => (b.dir - a.dir) || a.name.localeCompare(b.name, undefined, {numeric: true}));
        state.selected = new Set([...state.selected].filter(name => visible.some(entry => entry.name === name)));
        for (const entry of visible) {
          const usable = entry.dir || ((mode.pick === 'file' || mode.pick === 'files' || mode.pick === 'save') && (!mode.accept || mode.accept(entry.name)));
          const row = make('button', {className: `web-path-entry${usable ? '' : ' disabled'}`, hook: 'chooser-entry', type: 'button'});
          row.dataset.name = entry.name; row.dataset.dir = String(entry.dir);
          row.setAttribute('role', 'option');
          row.append(make('span', {text: entry.dir ? '▸' : '', className: 'web-path-kind'}), make('span', {text: entry.name}));
          if (!usable) row.disabled = true;
          row.addEventListener('click', () => {
            if (entry.dir) return load(joinPath(state.path, entry.name));
            if (mode.pick === 'save') { nameInput.value = entry.name; state.replace = null; error.textContent = ''; return update(); }
            if (mode.pick === 'files') { if (state.selected.has(entry.name)) state.selected.delete(entry.name); else state.selected.add(entry.name); }
            else state.selected = new Set([entry.name]);
            showSelection();
          });
          if (mode.pick === 'file') row.addEventListener('dblclick', () => { if (!entry.dir) { state.selected = new Set([entry.name]); submit(); } });
          list.append(row);
        }
        if (!visible.length) list.append(make('p', {text: t('此資料夾沒有項目。', 'This folder is empty.'), className: 'muted'}));
        showSelection();
      };
      const load = async path => {
        const sequence = ++state.sequence; error.textContent = '';
        // The old listing remains visible during navigation, but cannot be submitted.
        state.loading = true; update();
        try {
          const listing = await request('pc-list', {path});
          if (sequence !== state.sequence) return;
          if (!listing || typeof listing.path !== 'string' || !Array.isArray(listing.entries)) throw apiError(t('伺服器傳回的資料夾內容無效。', 'The server returned an invalid folder listing.'));
          state.path = listing.path; state.parent = typeof listing.parent === 'string' ? listing.parent : null;
          state.entries = listing.entries.filter(entry => entry && typeof entry.name === 'string').map(entry => ({name: entry.name, dir: entry.dir === true}));
          state.selected = new Set(); state.replace = null; pathInput.value = state.path;
          render();
        } catch (failure) {
          if (sequence !== state.sequence) return;
          error.textContent = localizeError(failure?.message || String(failure), failure?.code);
          pathInput.value = state.path ?? (typeof path === 'string' ? path : '');
        } finally {
          if (sequence === state.sequence) { state.loading = false; update(); }
        }
      };
      const submit = () => {
        if (confirm.disabled || state.path === null) return;
        const files = state.entries.filter(entry => !entry.dir && state.selected.has(entry.name));
        let value;
        if (mode.pick === 'folder') value = state.path;
        else if (mode.pick === 'file') { if (!files.length) return; value = joinPath(state.path, files[0].name); }
        else if (mode.pick === 'files') { if (!files.length) return; value = files.map(entry => entry.name).sort((a, b) => a.localeCompare(b, undefined, {numeric: true})).map(name => joinPath(state.path, name)); }
        else {
          const name = nameInput.value.trim();
          if (!name || name.includes('/') || name.includes('\0') || name === '.' || name === '..') { error.textContent = t('名稱不可包含斜線或使用 . / ..', 'Names cannot contain / or be . or ..'); return; }
          // Case-insensitive: on a case-insensitive volume a name that differs only in case is the same entry.
          const folded = name.toLocaleLowerCase(), existing = state.entries.find(entry => entry.name.toLocaleLowerCase() === folded);
          if (existing?.dir) { error.textContent = t('已有同名資料夾，請改用其他檔名。', 'A folder with this name exists. Choose another file name.'); return; }
          if (existing && state.replace !== name) { state.replace = name; error.textContent = t('已有同名檔案。再按一次「取代」會覆寫它。', 'A file with this name exists. Click Replace again to overwrite it.'); update(); return; }
          value = joinPath(state.path, name);
        }
        lastDirectory = state.path;
        finish(value);
      };
      form.addEventListener('submit', event => { event.preventDefault(); submit(); });
      cancel.addEventListener('click', () => finish(cancelled()));
      node.addEventListener('cancel', event => { event.preventDefault(); finish(cancelled()); });
      up.addEventListener('click', () => { if (state.parent) load(state.parent); });
      home.addEventListener('click', () => load(null));
      go.addEventListener('click', () => load(pathInput.value.trim()));
      pathInput.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); load(pathInput.value.trim()); } });
      showHidden.addEventListener('change', render);
      nameInput.addEventListener('input', () => { state.replace = null; error.textContent = ''; update(); });
      document.body.append(node); node.showModal();
      update(); load(lastDirectory);
    });
  }
  function requireReady() { if (phase !== 'ready') throw notSent(); }

  // ---- The transport bridge.js uses ----
  // Runs synchronously inside the click's task, before bridge.js awaits anything, so the browser still counts the
  // click as user activation and does not block the new tab.
  function prepare(command, payload) {
    if (command !== 'webapps-open') return undefined;
    const url = webappUrls.get(payload?.id);
    let parsed = null;
    try { parsed = url ? new URL(url) : null; } catch { parsed = null; }
    if (!parsed) return {error: apiError(t('找不到網頁應用', 'The web app was not found.'))};
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return {error: apiError(t('網頁應用只能開啟 http 或 https 網址。', 'Web apps can only open http or https addresses.'), 'INVALID_REQUEST')};
    window.open(parsed.href, '_blank', 'noopener,noreferrer');
    return {opened: true};
  }
  async function invoke(command, payload, prepared) {
    switch (command) {
      case 'choose-key': requireReady(); return choosePath('key');
      case 'device-pick-files': requireReady(); return choosePath('files');
      case 'device-pick-folder': requireReady(); return choosePath('folder');
      case 'custom-import': {
        requireReady();
        const path = await choosePath('import');
        return path === null ? null : request('custom-import', {path});
      }
      case 'custom-export': {
        requireReady();
        const path = await choosePath('export');
        return path === null ? false : request('custom-export', {id: payload?.id, path});
      }
      // A browser tab is a bookmark-style launcher: prepare() opened it; the server has no window to track.
      case 'webapps-open': if (prepared?.error) throw prepared.error; return null;
      default: return request(command, payload);
    }
  }
  function listen(topic, handler) {
    if (!listeners.has(topic)) listeners.set(topic, new Set());
    listeners.get(topic).add(handler);
    return Promise.resolve(() => { listeners.get(topic)?.delete(handler); });
  }
  async function htmlAppUrl(id, channel) {
    const url = await request('web-htmlapp-url', {id, channel});
    if (typeof url !== 'string' || !url.startsWith('/htmlapp/')) throw apiError(t('伺服器傳回的 HTML App 位址無效。', 'The server returned an invalid HTML app address.'));
    return url;
  }

  // A reload or close with unsaved text or a running operation asks first, using the renderer's own predicate
  // (language-settings.js). The language switch reloads only after that same check passed.
  addEventListener('beforeunload', event => {
    if (window.projection?.languageChanging?.()) return;
    let blocked = null;
    try { blocked = typeof languageChangeBlocked === 'function' ? languageChangeBlocked() : null; } catch { blocked = null; }
    if (!blocked) return;
    event.preventDefault(); event.returnValue = '';
  });
  addEventListener('pagehide', () => { unloading = true; });
  addEventListener('pageshow', event => { if (event.persisted) { unloading = false; if (!socket && !stopped && !fatal) connect(); } });
  // Opening the printed address again in this tab only changes the fragment.
  addEventListener('hashchange', () => {
    if (!tokenFromHash()) return;
    token = takeToken();
    if (fatal === 'auth') { fatal = null; hideOverlay(); backoff = BACKOFF_FIRST_MS; connect(); }
  });

  window.projectionTransport = Object.freeze({invoke, listen, prepare, htmlAppUrl});
  connect();
})();

'use strict';
const htmlApps = { entries: [], running: new Map(), opening: new Map(), refreshing: false, shown: null };
const htmlCatalog = (operation, input = {}) => api['html-catalog']({operation, input});
const htmlShortcuts = element('div'); htmlShortcuts.id = 'html-shortcuts'; $('#custom-shortcuts').after(htmlShortcuts);
const htmlLibrary = element('div'); htmlLibrary.id = 'html-library'; $('#custom-list').after(htmlLibrary);
const htmlImport = button(t("匯入 HTML App JSON", "Import HTML App JSON"), async () => {
  const picker = element('input'); picker.type = 'file'; picker.accept = '.json';
  picker.onchange = async () => work(t("安裝 HTML App…", "Installing HTML App…"), async () => {
    const file = picker.files[0]; if (!file) return;
    if (file.size > 600 * 1024) throw new Error(t("App 檔案過大", "App file is too large"));
    const input = JSON.parse(await file.text());
    await htmlCatalog('app_validate', input);
    // An imported file never chooses which devices an App may operate: the service drops its bindings.
    const ignored = input && typeof input === 'object' && input.bindings && typeof input.bindings === 'object' && Object.keys(input.bindings).length > 0;
    const note = ignored ? t("\n\n檔案內的裝置綁定會被忽略；安裝後請自行綁定裝置。", "\n\nThe device bindings in this file are ignored; bind devices yourself after installing.") : '';
    if (!await ask(t("安裝 HTML App？", "Install HTML App?"), t("開啟後會執行此 App 的 JavaScript，並可操作你綁定的裝置。", "Opening this app runs its JavaScript and allows it to operate the devices you bind to it.") + note, {confirm:t("安裝", "Install")})) return;
    await htmlCatalog('app_install', input); await refreshHtmlApps();
    if (ignored) toast(t("已安裝；檔案內的裝置綁定已忽略。", "Installed; the device bindings in the file were ignored."));
  }); picker.click();
}); $('#custom-import').after(htmlImport);
async function refreshHtmlApps() {
  if (htmlApps.refreshing) return;
  htmlApps.refreshing = true;
  try {
    const running = new Map(htmlApps.running);
    const entries = await htmlCatalog('app_list');
    for (const [id, runtime] of running) {
      // A catalog snapshot cannot speak for an iframe opened after the request.
      if (htmlApps.running.get(id) !== runtime) continue;
      const next = entries.find(a => a.id === id);
      if (!next || next.revision > runtime.entry.revision) {
        runtime.dispose(); runtime.status.textContent = next ? t("App 已更新，請重新載入", "App updated. Please reload.") : t("App 已移除", "App removed");
      }
    }
    htmlApps.entries = entries;
    // Nothing tells the page when another process (an agent through MCP) changes the catalog, so the list is polled;
    // the DOM is rebuilt only when an App was added, removed, renamed or updated.
    const shown = JSON.stringify(entries.map(a => [a.id, a.name, a.revision]));
    if (shown === htmlApps.shown) return;
    htmlApps.shown = shown; htmlShortcuts.replaceChildren(); htmlLibrary.replaceChildren(element('h3', 'HTML Apps'));
    for (const entry of entries) {
      const open = () => work(t("開啟 HTML App…", "Opening HTML App…"), () => openHtmlApp(entry.id));
      const shortcut = button('', () => {}, 'desktop-file shortcut'); shortcut.dataset.htmlApp = entry.id;
      shortcut.append(customAppIcon({icon:'launcher'}), element('span', entry.name)); desktopAction(shortcut, open); htmlShortcuts.append(shortcut);
      const row = element('article', undefined, 'webapp-row'); row.append(element('strong', entry.name), button(t("開啟", "Open"), open), button(t("移除", "Remove"), () => work(t("移除 App…", "Removing app…"), async () => {
        if (await ask(t("移除 HTML App？", "Remove HTML App?"), entry.name, {confirm:t("移除", "Remove"), danger:true})) { await htmlCatalog('app_remove', {id:entry.id, revision:entry.revision}); await refreshHtmlApps(); }
      }))); htmlLibrary.append(row);
    }
    windows.syncDock();
  } catch (error) {
    // A transient failure (the web socket is down, the language is switching) keeps the last good list.
    if (htmlApps.shown === null) htmlLibrary.textContent = error.message;
  }
  finally { htmlApps.refreshing = false; }
}
async function openHtmlApp(id) {
  if (htmlApps.opening.has(id)) return htmlApps.opening.get(id);
  const opening = createHtmlApp(id);
  htmlApps.opening.set(id, opening);
  try { return await opening; }
  finally { htmlApps.opening.delete(id); }
}
async function createHtmlApp(id) {
  let runtime = htmlApps.running.get(id);
  if (runtime && !runtime.disposed) { windows.open(`html-${id}`); return runtime; }
  if (runtime) { windows.unregister(`html-${id}`); htmlApps.running.delete(id); }
  const entry = await htmlCatalog('app_get', {id});
  const profiles = (await api['device-list']()).map(e => e.profile);
  // The single-use capability is minted after every other await, before any DOM or listener exists:
  // from here to htmlApps.running.set no await remains.
  const channel = crypto.randomUUID(), documentUrl = await api.htmlAppUrl(entry.id, channel);
  const node = element('section', undefined, 'app-window'); node.id = `view-html-${id}`; node.hidden = true;
  const content = element('div', undefined, 'window-content html-content'); node.append(content); $('#window-layer').append(node);
  const toolbar = element('div', undefined, 'html-toolbar'); content.append(toolbar);
  const status = element('span', t("選擇並連接資料來源", "Select and connect data sources")); toolbar.append(status);
  const bindingControls = [], savingSource = t("儲存來源…", "Saving source…");
  const inProgress = t("操作進行中，請稍候", "An operation is in progress. Please wait.");
  runtime = {entry, node, status, channel, disposed:false, pending:0, rebinding:false, dispose() {
    if (this.disposed) return;
    this.disposed = true;
    for (const control of bindingControls) control.disabled = true;
    this.port?.close(); this.frame?.remove(); removeEventListener('message', this.listener);
  }};
  try {
    const reload = button(t("重新載入", "Reload"), () => work(t("載入 App…", "Loading app…"), async () => {
      if (runtime.pending || runtime.rebinding) throw new Error(inProgress);
      runtime.dispose(); await openHtmlApp(id);
    }));
    for (const [alias, label] of Object.entries(entry.definition.targets)) {
      const select = element('select'); select.setAttribute('aria-label', label); select.append(new Option(t('{label}：未綁定', '{label}: Not bound', {label}), ''));
      const bound = entry.bindings[alias], choices = [...profiles]; if (bound && !choices.some(p => p.id === bound.id)) choices.push(bound);
      for (const profile of choices) select.append(new Option(profile.label, profile.id));
      select.value = bound?.id || '';
      const connect = button(t("連接", "Connect"), () => { if (!runtime.disposed && !runtime.rebinding) openConnect(bound); });
      bindingControls.push(select, connect);
      select.onchange = () => work(savingSource, async () => {
        const requested = select.value;
        // The current frame and Connect button still belong to the saved binding.
        select.value = bound?.id || '';
        if (runtime.disposed || requested === select.value) return;
        if (runtime.pending || runtime.rebinding) throw new Error(inProgress);
        const bindings = {...entry.bindings};
        if (requested) bindings[alias] = choices.find(p => p.id === requested); else delete bindings[alias];
        const previousStatus = status.textContent;
        runtime.rebinding = true; reload.disabled = true;
        for (const control of bindingControls) control.disabled = true;
        status.textContent = savingSource;
        try {
          await htmlCatalog('app_update', {...entry, bindings});
          runtime.dispose(); await openHtmlApp(id); await refreshHtmlApps();
        } finally {
          runtime.rebinding = false; reload.disabled = false;
          if (!runtime.disposed) {
            for (const control of bindingControls) control.disabled = false;
            status.textContent = previousStatus;
          }
        }
      });
      toolbar.append(select, connect);
    }
    toolbar.append(reload);
    const frame = element('iframe'); frame.title = entry.definition.name; frame.setAttribute('sandbox', 'allow-scripts'); runtime.frame = frame;
    const request = async event => {
      if (runtime.disposed) return;
      const {id:requestId, method, payload} = event.data;
      if (!Number.isSafeInteger(requestId)) return;
      const reply = data => { if (!runtime.disposed) runtime.port.postMessage({id:requestId, ...data}); };
      if (api.languageChanging()) { reply({error:{code:'OPERATION_FAILED',message:t('正在切換語言，請稍候。','Changing language. Please wait.')}}); return; }
      if (runtime.rebinding) { reply({error:{code:'OPERATION_FAILED',message:inProgress}}); return; }
      if (!['session','operations','read','write'].includes(method) || runtime.pending >= 8) { reply({error:{code:'INVALID_REQUEST',message:'Unknown method or too many pending calls'}}); return; }
      runtime.pending++;
      try {
        const result = await api[`html-${method}`]({...payload, id:entry.id, revision:entry.revision});
        reply({result}); status.textContent = t("已更新", "Updated");
      } catch (error) { status.textContent = error.message; reply({error:{code:error.code,message:error.message}}); }
      finally { runtime.pending--; }
    };
    runtime.listener = event => {
      if (runtime.disposed || runtime.port || event.source !== frame.contentWindow || event.data?.channel !== runtime.channel || !event.data.attach || !event.ports[0]) return;
      runtime.port = event.ports[0]; runtime.port.onmessage = request;
    };
    addEventListener('message', runtime.listener);
    frame.src = documentUrl;
    content.append(frame); htmlApps.running.set(id, runtime);
    windows.register(`html-${id}`, entry.definition.name, 'launcher', node);
    const registered = windows.windows.get(`html-${id}`);
    registered.beforeClose = () => { if (runtime.pending || runtime.rebinding) { toast(inProgress); return false; } return true; };
    registered.onClose = () => runtime.dispose(); windows.open(`html-${id}`); return runtime;
  } catch (error) {
    runtime.dispose();
    if (htmlApps.running.get(id) === runtime) htmlApps.running.delete(id);
    if (windows.windows.get(`html-${id}`)?.node === node) windows.unregister(`html-${id}`);
    node.remove();
    throw error;
  }
}
api.subscribe('devices-changed', () => { for (const runtime of htmlApps.running.values()) if (!runtime.disposed) runtime.port?.postMessage({event:'devices'}); });
refreshHtmlApps(); setInterval(() => { if (!document.hidden) refreshHtmlApps(); }, 3000);

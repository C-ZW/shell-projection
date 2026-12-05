'use strict';
const api = window.projection;
const $ = selector => document.querySelector(selector);
const state = { busy: 0 };
const names = { desktop: t("桌面","Desktop"), files: t("檔案管理器","File Manager"), editor: t("文字編輯器","Text Editor"), launcher: t("執行命令","Run Command"), processes: t("工作管理員","Task Manager"), terminal: t("終端機","Terminal") };
let toastTimer, actionResolve;
function toast(message, error = false) { clearTimeout(toastTimer); $('#toast').textContent = message; $('#toast').className = error ? 'error' : ''; $('#toast').hidden = false; toastTimer = setTimeout(() => $('#toast').hidden = true, error ? 12000 : 5000); }
async function work(label, fn) { state.busy++; $('#activity').textContent = label; try { return await fn(); } catch (error) { toast(error.message, true); } finally { state.busy--; $('#activity').textContent = state.busy ? t("操作處理中…","Working…") : t("準備就緒","Ready"); } }
const join = (dir, name) => `${dir === '/' ? '' : dir}/${name}`;
const parent = value => value.replace(/\/+$/, '').replace(/\/[^/]*$/, '') || '/';
const date = value => new Date(value).toLocaleTimeString(uiLocale(), { hour12: false });
const bytes = value => value < 1024 ? `${value} B` : value < 1048576 ? `${(value / 1024).toFixed(1)} KiB` : `${(value / 1048576).toFixed(1)} MiB`;
function displayFileType(type) { return ({directory:t('資料夾','Folder'),file:t('檔案','File'),link:t('符號連結','Symbolic link'),special:t('特殊檔案','Special file'),unknown:t('未知','Unknown')})[type] || type; }
function element(tag, text, className) { const el = document.createElement(tag); if (text !== undefined) el.textContent = text; if (className) el.className = className; return el; }
function button(label, action, className) { const el = element('button', label, className); el.type = 'button'; el.addEventListener('click', action); return el; }
function ask(title, detail, { input, danger = false, confirm = t("確認","Confirm"), scope = t('遠端操作','Remote Operation') } = {}) {
  if (actionResolve) return Promise.resolve(null);
  $('#action-eyebrow').textContent = scope; $('#action-title').textContent = title; $('#action-detail').textContent = detail;
  $('#action-input').hidden = input === undefined; $('#action-input').value = input || '';
  $('#action-confirm').textContent = confirm; $('#action-confirm').className = danger ? 'danger' : 'primary';
  $('#action-dialog').showModal();
  if (input !== undefined) { $('#action-input').focus(); $('#action-input').select(); }
  return new Promise(resolve => actionResolve = resolve);
}
function finishAction(result) { $('#action-dialog').close(); const resolve = actionResolve; actionResolve = null; resolve?.(result); }
$('#action-form').addEventListener('submit', event => { event.preventDefault(); finishAction($('#action-input').hidden ? true : $('#action-input').value); });
$('#action-cancel').addEventListener('click', () => finishAction(null));
$('#action-dialog').addEventListener('cancel', event => { event.preventDefault(); finishAction(null); });
const windows = new DesktopWindowManager({
  onFocus: view => { const device = windows.windows.get(view)?.device; if (device) deviceApps.selected = device; $('#view-title').textContent = names[view] || windows.windows.get(view)?.label || 'App'; },
});
function showView(view) {
  closeMenus();
  if (deviceTool(view)) return;
  windows.open(view);
}
document.querySelectorAll('[data-view]').forEach(el => el.addEventListener('click', () => showView(el.dataset.view)));
function closeMenus() {
  document.querySelectorAll('.popup-menu').forEach(menu => menu.hidden = true);
  $('#system-menu-button').setAttribute('aria-expanded', 'false');
}
function showMenu(menu, x, y) {
  closeMenus(); menu.hidden = false;
  menu.style.left = `${Math.max(5, Math.min(x, innerWidth - menu.offsetWidth - 8))}px`;
  menu.style.top = `${Math.max(36, Math.min(y, innerHeight - menu.offsetHeight - 8))}px`;
}
$('#system-menu-button').onclick = () => { const open = $('#system-menu').hidden; closeMenus(); $('#system-menu').hidden = !open; $('#system-menu-button').setAttribute('aria-expanded', String(open)); };
$('#menubar-windows').onclick = event => {
  const menu = $('#window-menu'); menu.replaceChildren();
  for (const [id, w] of windows.windows) if (w.open) menu.append(button(`${w.minimized ? '◇' : '✓'}  ${w.title.textContent}`, () => showView(id)));
  if (!menu.children.length) menu.append(element('p', t("沒有開啟的視窗","No open windows"), 'muted'));
  menu.append(element('hr'), button(t("顯示桌面","Show Desktop"), () => { closeMenus(); windows.showDesktop(); }));
  showMenu(menu, event.currentTarget.getBoundingClientRect().left, 37);
};
$('#menu-desktop').onclick = () => { closeMenus(); windows.showDesktop(); };
$('#menu-connect').onclick = () => { closeMenus(); openConnect(); };
document.addEventListener('pointerdown', event => { if (!event.target.closest('.popup-menu, #system-menu-button, #menubar-windows')) closeMenus(); });
// In a browser tab, Cmd/Ctrl+W and F11 belong to the browser (close tab, full screen).
const browserOwnsKeys = document.documentElement.dataset.frontend === 'web';
document.addEventListener('keydown', event => {
  if (document.querySelector('dialog[open]')) return;
  if (event.key === 'Escape') closeMenus();
  if ((event.metaKey || event.ctrlKey) && event.key === '`') { event.preventDefault(); windows.cycle(); }
  if (!browserOwnsKeys && (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'w' && windows.active) { event.preventDefault(); windows.close(windows.active); }
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'm' && windows.active) { event.preventDefault(); windows.minimize(windows.active); }
  if (!browserOwnsKeys && event.key === 'F11') { event.preventDefault(); windows.showDesktop(); }
});
// The text has no seconds: write it only when it changes, and wake once a minute, on the minute (the delay is recomputed every time, so sleep/wake and clock changes cannot drift it).
function tickClock() {
  const now = new Date(), clock = $('#clock');
  const text = now.toLocaleString(uiLocale(), { month: 'numeric', day: 'numeric', weekday: 'short', hour: '2-digit', minute: '2-digit', hour12: false });
  if (clock.textContent !== text) clock.textContent = text;
  setTimeout(tickClock, 60000 - (now.getSeconds() * 1000 + now.getMilliseconds()) + 50);
}
tickClock();
function selectDesktop(node) { document.querySelectorAll('.desktop-file').forEach(item => item.classList.toggle('selected', item === node)); }
function desktopAction(node, action) {
  node.addEventListener('click', () => selectDesktop(node)); node.addEventListener('dblclick', action);
  node.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); action(); } });
}
desktopAction($('#desktop-computer'), () => { const runtime = deviceApps.runtimes.get(deviceApps.selected); if (runtime) { runtime.open('files'); runtime.loadFiles('/'); } else showView('settings'); });
desktopAction($('#desktop-home'), () => { const runtime = deviceApps.runtimes.get(deviceApps.selected); if (runtime) { runtime.open('files'); runtime.loadFiles(runtime.entry.info?.home || '/'); } else openConnect(); });
$('#desktop').addEventListener('pointerdown', event => { if (!event.target.closest('.app-window, .desktop-file')) selectDesktop(null); });
$('#desktop').addEventListener('contextmenu', event => { if (!event.target.closest('.app-window')) event.preventDefault(); });
function updateConnectFields() {
  const form = $('#connect-form'), type = form.elements.type.value;
  $('#ssh-fields').hidden = type !== 'ssh'; $('#serial-fields').hidden = type !== 'serial';
  $('#password-fields').hidden = form.elements.auth.value !== 'password';
  $('#key-fields').hidden = form.elements.auth.value !== 'key';
  if (form.dataset.connecting !== 'true') {
    $('#submit-connect').disabled = !type;
    $('#submit-connect').textContent = type ? t("連接裝置 ↗","Connect Device ↗") : t("先選擇連線方式","Choose a connection type");
  }
}
function openConnect(profile) {
  if (profile?.type === 'local') return openLocalTools(profile);
  const form = $('#connect-form'); form.reset(); $('#connect-error').textContent = '';
  if (profile) for (const [key, value] of Object.entries(profile)) if (form.elements.namedItem(key)) form.elements.namedItem(key).value = value;
  updateConnectFields(); $('#connection-dialog').showModal();
}
$('#connect-button').onclick = () => openConnect(); desktopAction($('#welcome-connect'), () => openConnect()); $('#add-target').onclick = () => openConnect();
$('#advanced-local-open').onclick = () => openLocalTools();
$('#close-connect').onclick = () => $('#connection-dialog').close();
$('#connect-form').onchange = updateConnectFields;
$('#choose-key').onclick = () => work(t("選擇私鑰…","Choose a private key…"), async () => { const selected = await api['choose-key'](); if (selected) $('#connect-form').elements.keyPath.value = selected; });
$('#scan-ports').onclick = () => work(t("掃描 Serial…","Scanning serial ports…"), async () => { const ports = await api['serial-ports'](); $('#serial-port-options').replaceChildren(...ports.map(port => { const opt = element('option', port.manufacturer || port.path); opt.value = port.path; return opt; })); toast(t("找到 {count} 個 Serial 裝置","Found {count} serial devices",{count:ports.length})); });
async function profiles() { const items = (await api.profiles()).filter(profile => profile.type !== 'local'); const el = $('#profiles'); el.replaceChildren(); if (!items.length) el.append(element('p', t("尚未儲存連線","No saved connections"), 'muted')); for (const item of items) { const b = button(item.label, async () => { await refreshDevices(); const entry = deviceApps.entries.find(entry => entry.profile.id === item.id); if (entry) openDevice(entry); }, 'profile'); b.title = `${item.type.toUpperCase()} · ${item.label}`; el.append(b); } }
$('#connect-form').addEventListener('submit', async event => {
  event.preventDefault();
  if (!event.target.elements.type.value) return;
  event.target.dataset.connecting = 'true';
  $('#submit-connect').disabled = true; $('#close-connect').disabled = true; $('#submit-connect').textContent = t("連線中…","Connecting…"); $('#connect-error').textContent = '';
  const values = Object.fromEntries(new FormData(event.target));
  try {
    const device = await api['device-connect'](values);
    await refreshDevices(); openDevice(device);
    $('#connection-dialog').close();
    $('#connect-form').elements.password.value = ''; $('#connect-form').elements.passphrase.value = '';
    await profiles();
  } catch (error) { $('#connect-error').textContent = error.message; }
  finally { delete event.target.dataset.connecting; $('#close-connect').disabled = false; updateConnectFields(); }
});
$('#connection-dialog').addEventListener('cancel', event => { if ($('#connect-form').dataset.connecting === 'true') event.preventDefault(); });
// While connecting, the dialog stays: it is where the attempt's failure is shown. Preventing its cancel is not enough in
// Chrome, which closes a modal dialog on Escape anyway when there has been no user activation since the last prevented
// cancel (a second Escape). A prevented Escape keydown sends no close request at all. A dialog on top (the host-key
// prompt, the PC path chooser) keeps its own Escape.
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && $('#connect-form').dataset.connecting === 'true' && $('#connection-dialog').open && !document.querySelector('dialog[open]:not(#connection-dialog)')) event.preventDefault();
}, true);
api.subscribe('notice', message => toast(message, true));
work(t("讀取連線設定…","Loading connection settings…"), profiles);

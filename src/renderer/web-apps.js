'use strict';
// This catalog belongs to the PC, so target session changes do not clear it.
const webApps = { entries: [], editing: null, revision: 0, saving: false };
windows.externalWindows = () => webApps.entries.filter(entry => entry.running).map(entry => ({ id:`webapp-${entry.id}`, label:entry.name, icon:'web', open:()=>webAppAction('webapps-open',entry) }));
function webAppIcon(entry) {
  const icon = element('i', [...entry.name][0].toLocaleUpperCase(), 'webapp-icon');
  let hue = 0; for (const char of entry.id) hue = (hue * 31 + char.charCodeAt(0)) % 360;
  icon.style.background = `hsl(${hue} 48% 78%)`; icon.style.color = `hsl(${hue} 40% 24%)`;
  icon.setAttribute('aria-hidden', 'true'); return icon;
}
async function refreshWebApps() {
  const revision = ++webApps.revision;
  const entries = await api['webapps-list']();
  if (revision !== webApps.revision) return;
  webApps.entries = entries; renderWebApps();
}
function webAppAction(command, entry) {
  return work(t("開啟網頁應用…", "Opening web app…"), async () => { await api[command]({ id: entry.id }); await refreshWebApps(); });
}
function editWebApp(entry = null) {
  webApps.editing = entry?.id || null;
  $('#webapp-dialog-title').textContent = entry ? t("編輯網頁應用", "Edit web app") : t("新增網頁應用", "Add web app");
  $('#webapp-submit').textContent = entry ? t("儲存", "Save") : t("加入應用程式", "Add app");
  $('#webapp-url').value = entry?.url || ''; $('#webapp-name').value = entry?.name || '';
  $('#webapp-error').textContent = ''; $('#webapp-dialog').showModal(); $('#webapp-url').focus();
}
function renderWebApps() {
  const filter = $('#webapp-search').value.trim().toLocaleLowerCase();
  const list = $('#webapp-list'); list.replaceChildren();
  for (const entry of webApps.entries.filter(entry => `${entry.name} ${entry.url}`.toLocaleLowerCase().includes(filter))) {
    const row = element('article', undefined, 'webapp-row'); row.dataset.webapp = entry.id;
    const info = element('div', undefined, 'webapp-info');
    info.append(element('strong', entry.name), element('small', entry.url), element('small', entry.running ? t("● 已開啟", "● Open") : t("已加入桌面", "Added to desktop")));
    const actions = element('div', undefined, 'webapp-actions');
    actions.append(button(entry.running ? t("顯示視窗", "Show window") : t("開啟", "Open"), () => webAppAction('webapps-open', entry), 'primary'));
    if (entry.running) {
      actions.append(button(t("回首頁", "Go to home page"), () => webAppAction('webapps-home', entry)), button(t("關閉視窗", "Close window"), () => webAppAction('webapps-close', entry)));
    } else {
      actions.append(button(t("編輯", "Edit"), () => editWebApp(entry)), button(t("移除", "Remove"), async () => {
        if (!await ask(t('移除「{name}」？', 'Remove “{name}”?', {name:entry.name}), t("移除桌面入口。網站帳號和網站資料不會刪除。", "Remove the desktop shortcut. Website accounts and data will be kept."), { danger: true, confirm: t("移除", "Remove") })) return;
        await webAppAction('webapps-remove', entry);
      }));
    }
    row.append(webAppIcon(entry), info, actions); list.append(row);
  }
  if (!list.childElementCount) list.append(element('p', filter ? t("沒有符合的應用程式。", "No matching apps.") : t("把常用網站放進桌面。按「新增網頁應用」，輸入網址即可開始。", "Add your favorite websites to the desktop. Click “Add web app” and enter a URL to get started."), 'webapp-empty'));
  $('#webapp-count').textContent = t('{count} 個應用程式', '{count} apps', {count:webApps.entries.length});
  $('#webapp-shortcuts').replaceChildren();
  for (const entry of webApps.entries) {
    const shortcut = button('', () => {}, 'desktop-file shortcut'); shortcut.dataset.webapp = entry.id;
    shortcut.title = entry.url; shortcut.setAttribute('aria-label', t('開啟 {name}', 'Open {name}', {name:entry.name}));
    shortcut.append(webAppIcon(entry), element('span', entry.name));
    shortcut.addEventListener('dblclick', () => webAppAction('webapps-open', entry));
    shortcut.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); webAppAction('webapps-open', entry); } });
    $('#webapp-shortcuts').append(shortcut);
  }
  $('#desktop').classList.toggle('has-webapps', webApps.entries.length > 0); windows.syncDock();
}
$('#add-webapp').addEventListener('click', () => editWebApp());
$('#webapp-search').addEventListener('input', renderWebApps);
$('#webapp-cancel').addEventListener('click', () => { if (!webApps.saving) $('#webapp-dialog').close(); });
$('#webapp-dialog').addEventListener('cancel', event => { if (webApps.saving) event.preventDefault(); });
$('#webapp-form').addEventListener('submit', async event => {
  event.preventDefault(); if (webApps.saving) return;
  webApps.saving = true; $('#webapp-submit').disabled = true; $('#webapp-error').textContent = '';
  try {
    await api['webapps-save']({ id: webApps.editing, name: $('#webapp-name').value, url: $('#webapp-url').value });
    $('#webapp-dialog').close(); await refreshWebApps(); toast(t("網頁應用已儲存", "Web app saved"));
  } catch (error) { $('#webapp-error').textContent = error.message; }
  finally { webApps.saving = false; $('#webapp-submit').disabled = false; }
});
api.subscribe('webapps-changed', () => refreshWebApps().catch(error => toast(error.message, true)));
refreshWebApps().catch(error => { $('#webapp-list').textContent = error.message; $('#webapp-count').textContent = t("無法載入", "Could not load"); toast(error.message, true); });

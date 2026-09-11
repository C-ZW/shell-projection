'use strict';
// This catalog belongs to the PC, so target session changes do not clear it.
const webApps = { entries: [], editing: null, revision: 0, saving: false };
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
  return work('開啟網頁應用…', async () => { await api[command]({ id: entry.id }); await refreshWebApps(); });
}
function editWebApp(entry = null) {
  webApps.editing = entry?.id || null;
  $('#webapp-dialog-title').textContent = entry ? '編輯網頁應用' : '新增網頁應用';
  $('#webapp-submit').textContent = entry ? '儲存' : '加入應用程式';
  $('#webapp-url').value = entry?.url || ''; $('#webapp-name').value = entry?.name || '';
  $('#webapp-error').textContent = ''; $('#webapp-dialog').showModal(); $('#webapp-url').focus();
}
function renderWebApps() {
  const filter = $('#webapp-search').value.trim().toLocaleLowerCase();
  const list = $('#webapp-list'); list.replaceChildren();
  for (const entry of webApps.entries.filter(entry => `${entry.name} ${entry.url}`.toLocaleLowerCase().includes(filter))) {
    const row = element('article', undefined, 'webapp-row'); row.dataset.webapp = entry.id;
    const info = element('div', undefined, 'webapp-info');
    info.append(element('strong', entry.name), element('small', entry.url), element('small', entry.running ? '● 已開啟' : '已加入桌面'));
    const actions = element('div', undefined, 'webapp-actions');
    actions.append(button(entry.running ? '顯示視窗' : '開啟', () => webAppAction('webapps-open', entry), 'primary'));
    if (entry.running) {
      actions.append(button('回首頁', () => webAppAction('webapps-home', entry)), button('關閉視窗', () => webAppAction('webapps-close', entry)));
    } else {
      actions.append(button('編輯', () => editWebApp(entry)), button('移除', async () => {
        if (!await ask(`移除「${entry.name}」？`, '移除桌面與 Dock 的入口。網站帳號和網站資料不會刪除。', { danger: true, confirm: '移除' })) return;
        await webAppAction('webapps-remove', entry);
      }));
    }
    row.append(webAppIcon(entry), info, actions); list.append(row);
  }
  if (!list.childElementCount) list.append(element('p', filter ? '沒有符合的應用程式。' : '把常用網站放進桌面。按「新增網頁應用」，輸入網址即可開始。', 'webapp-empty'));
  $('#webapp-count').textContent = `${webApps.entries.length} 個應用程式`;
  $('#webapp-dock').replaceChildren(); $('#webapp-shortcuts').replaceChildren();
  for (const entry of webApps.entries) {
    const dock = button('', () => webAppAction('webapps-open', entry), entry.running ? 'running' : '');
    dock.dataset.webapp = entry.id; dock.title = entry.name; dock.setAttribute('aria-label', `開啟 ${entry.name}`);
    dock.append(webAppIcon(entry), element('span', entry.name), element('b')); $('#webapp-dock').append(dock);
    const shortcut = button('', () => {}, 'desktop-file shortcut'); shortcut.dataset.webapp = entry.id;
    shortcut.title = entry.url; shortcut.setAttribute('aria-label', `開啟 ${entry.name}`);
    shortcut.append(webAppIcon(entry), element('span', entry.name));
    shortcut.addEventListener('dblclick', () => webAppAction('webapps-open', entry));
    shortcut.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); webAppAction('webapps-open', entry); } });
    $('#webapp-shortcuts').append(shortcut);
  }
  $('#desktop').classList.toggle('has-webapps', webApps.entries.length > 0);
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
    $('#webapp-dialog').close(); await refreshWebApps(); toast('網頁應用已儲存');
  } catch (error) { $('#webapp-error').textContent = error.message; }
  finally { webApps.saving = false; $('#webapp-submit').disabled = false; }
});
api.subscribe('webapps-changed', () => refreshWebApps().catch(error => toast(error.message, true)));
refreshWebApps().catch(error => { $('#webapp-list').textContent = error.message; $('#webapp-count').textContent = '無法載入'; toast(error.message, true); });

'use strict';
const externalCopies = { entries: [], revision: 0, busy: new Set(), errors: new Map() };
const externalCopyLabels = { pending:t("等待手動寫回", "Waiting for manual write-back"), saved:t("上次寫回成功", "Last write-back succeeded"), conflict:t("裝置檔案已變更 · 副本已保留", "Device file changed · Copy preserved"), stale_session:t("連線已變更 · 副本已保留", "Connection changed · Copy preserved"), missing:t("找不到本機副本", "Local copy not found"), launch_failed:t("無法開啟預設編輯器", "Could not open the default editor"), error:t("操作失敗 · 副本已保留", "Operation failed · Copy preserved") };
function externalCopiesWindow() {
  if (windows.windows.has('external-copies')) return;
  const node=element('section',undefined,'app-window');node.id='view-external-copies';node.hidden=true;node.setAttribute('role','dialog');node.setAttribute('aria-label',t("外部編輯副本", "External editing copies"));
  const body=element('div',undefined,'window-content external-copies-content');
  const toolbar=element('div',undefined,'app-toolbar');toolbar.append(button(t("重新整理", "Refresh"),()=>work(t("讀取編輯副本…", "Loading editing copies…"),refreshExternalCopies)));
  const explanation=element('p',t("請先在本機編輯器儲存，再按「寫回裝置」。副本不會自動同步；發生衝突或連線變更時，保留副本，重新從裝置開啟新副本並合併內容。", "Save in your local editor, then click “Write back to device”. Copies do not sync automatically. If a conflict occurs or the connection changes, keep your copy, open a new copy from the device, and merge your changes."),'external-copy-help');
  const list=element('div',undefined,'webapp-list');list.id='external-copies-list';body.append(toolbar,explanation,list);node.append(body);$('#window-layer').append(node);windows.register('external-copies',t("外部編輯副本", "External editing copies"),'editor',node);
}
async function refreshExternalCopies() {
  const revision=++externalCopies.revision;
  const entries=await api['external-editor-list']({});if(revision!==externalCopies.revision)return;
  externalCopies.entries=entries;renderExternalCopies();
}
function openExternalCopies() {
  externalCopiesWindow();windows.open('external-copies');renderExternalCopies();
  return work(t("讀取編輯副本…", "Loading editing copies…"),refreshExternalCopies);
}
async function externalCopyAction(entry,action) {
  if(externalCopies.busy.has(entry.id))return;
  externalCopies.busy.add(entry.id);externalCopies.errors.delete(entry.id);renderExternalCopies();
  try {
    if(action==='save'&&!await ask(t("將本機副本寫回裝置？", "Write the local copy back to the device?"),t('{device}\n裝置檔案：{path}\n本機副本：{localPath}\n\n請先在外部編輯器儲存。裝置內容若已變更，會保留副本並停止寫回。', '{device}\nDevice file: {path}\nLocal copy: {localPath}\n\nSave in the external editor first. If the device file has changed, the copy will be preserved and write-back will stop.', {device:entry.deviceLabel,path:entry.path,localPath:entry.localPath}),{confirm:t("寫回裝置", "Write back to device")}))return;
    if(action==='remove'&&!await ask(t("從清單移除此副本？", "Remove this copy from the list?"),t('{path}\n\n本機副本檔案會保留。移除後無法從此清單寫回裝置。', '{path}\n\nThe local copy will be kept. After removal, you cannot write it back from this list.', {path:entry.localPath}),{danger:true,confirm:t("移除記錄", "Remove record")}))return;
    await api[`external-editor-${action}`]({id:entry.id});
    if(action==='save')toast(t("已寫回裝置；本機副本仍保留", "Written back to the device; local copy preserved"));
    await refreshExternalCopies();
  } catch(error) {
    externalCopies.errors.set(entry.id,error.message);toast(error.message,true);
    await refreshExternalCopies().catch(()=>{});
  } finally {externalCopies.busy.delete(entry.id);renderExternalCopies();}
}
function renderExternalCopies() {
  const list=$('#external-copies-list');if(!list)return;list.replaceChildren();
  for(const entry of externalCopies.entries) {
    const row=element('article',undefined,'webapp-row external-copy-row');row.dataset.copy=entry.id;
    const info=element('div',undefined,'webapp-info');info.append(element('strong',`${entry.deviceLabel} · ${entry.path}`),element('small',t('本機副本：{path}', 'Local copy: {path}', {path:entry.localPath})),element('small',externalCopyLabels[entry.status]||entry.status||t("等待手動寫回", "Waiting for manual write-back")));
    const error=externalCopies.errors.get(entry.id);if(error)info.append(element('p',error,'inline-error'));
    const actions=element('div',undefined,'webapp-actions');
    for(const [action,label] of [['reopen',t("開啟副本", "Open copy")],['save',t("寫回裝置", "Write back to device")],['remove',t("移除記錄", "Remove record")]]) {
      const control=button(label,()=>externalCopyAction(entry,action),action==='save'?'primary':undefined);control.dataset.externalAction=action;control.disabled=externalCopies.busy.has(entry.id)||(action==='save'&&['stale_session','missing'].includes(entry.status));actions.append(control);
    }
    row.append(info,actions);list.append(row);
  }
  if(!externalCopies.entries.length)list.append(element('p',t("尚無外部編輯副本。從檔案的「開啟方式」選擇本機預設編輯器。", "No external editing copies yet. Choose the default local editor from a file’s “Open with” menu."),'webapp-empty'));
}
function openExternalEditor(runtime,entry) {
  const session=sessionReference(runtime),remote=runtime.entry.profile.type!=='local';
  return work(t("開啟本機預設編輯器…", "Opening the default local editor…"),async()=>{
    try {const result=await api['external-editor-open']({session,path:entry.path});if(!result.remote)toast(t("已使用本機預設編輯器開啟原始檔案", "Opened the original file in the default local editor"));}
    finally {if(remote)await openExternalCopies();}
  });
}
const externalCopiesMenuItem=button(t("外部編輯副本…", "External editing copies…"),()=>{closeMenus();openExternalCopies();});externalCopiesMenuItem.dataset.needs='external-editor';
$('#system-menu').insertBefore(externalCopiesMenuItem,$('#menu-desktop'));

api.subscribe('devices-changed',()=>{if(windows.windows.get('external-copies')?.open)refreshExternalCopies().catch(error=>toast(error.message,true));});

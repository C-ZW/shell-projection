'use strict';
let changingLanguage = false;
function languageChangeBlocked() {
  if (dirty() || window.customDraftDirty || [...deviceApps.runtimes.values()].some(runtime => runtime.dirty())) {
    return t('請先儲存或關閉尚未儲存的編輯內容，再切換語言。','Save or close unsaved edits before changing language.');
  }
  if (state.busy || customApps.busy || customApps.preview?.busy || webApps.saving || externalCopies.busy.size
      || [...deviceApps.runtimes.values()].some(runtime => runtime.pending.size)
      || [...customApps.runtimes.values()].some(runtime => runtime.busy)
      || htmlApps.opening.size || [...htmlApps.running.values()].some(runtime => runtime.pending)) {
    return t('請等待目前操作完成後再切換語言。','Wait for the current operation to finish before changing language.');
  }
  return null;
}
async function changeInterfaceLanguage(language) {
  const control = $('#interface-language');
  if (!['zh-TW','en'].includes(language)) throw new Error('Invalid language');
  if (language === uiLocale() || changingLanguage) { control.value = uiLocale(); return false; }
  const blocked = languageChangeBlocked();
  if (blocked) { control.value = uiLocale(); toast(blocked, true); return false; }
  changingLanguage = true; control.disabled = true;
  let requestsPaused = false, reloading = false;
  try {
    if (!await ask(t('切換介面語言？','Change interface language?'),
      t('工具視窗會關閉並重新開啟桌面。裝置連線與背景檔案工作會繼續，已儲存的設定和外部編輯副本會保留。','Tool windows will close and the desktop will reload. Device connections and background file jobs will continue. Saved settings and external editing copies will be kept.'),
      {confirm:t('切換語言','Change language')})) return false;
    if (!api.beginLanguageChange()) throw new Error(t('請等待目前操作完成後再切換語言。','Wait for the current operation to finish before changing language.'));
    requestsPaused = true;
    document.body.inert = true;
    const changed = languageChangeBlocked();
    if (changed) throw new Error(changed);
    await flushCustomPreferences(); await flushDevicePreferences();
    const finalBlock = languageChangeBlocked();
    if (finalBlock || api.pendingRequests()) throw new Error(finalBlock || t('請等待目前操作完成後再切換語言。','Wait for the current operation to finish before changing language.'));
    // Persist only after settings are safely flushed. Revert on native failure.
    localStorage.setItem(LANGUAGE_KEY, language);
    try { await api['language-set']({language}); }
    catch (error) { localStorage.setItem(LANGUAGE_KEY, uiLocale()); throw error; }
    // Keep admission closed until the old document is destroyed.
    reloading = true;
    window.location.reload();
    return true;
  } catch (error) { toast(localizeError(error.message,error.code), true); return false; }
  finally {
    if (!reloading) {
      if (requestsPaused) api.endLanguageChange();
      document.body.inert = false; changingLanguage = false; control.disabled = false; control.value = uiLocale();
    }
  }
}
$('#interface-language').value = uiLocale();
$('#interface-language').addEventListener('change', event => changeInterfaceLanguage(event.target.value));

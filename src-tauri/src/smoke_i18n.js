(async () => {
  const wait = async (predicate, label) => {
    const end = Date.now() + 20000;
    while (Date.now() < end) { if (await predicate()) return; await new Promise(resolve => setTimeout(resolve, 40)); }
    throw new Error(`Timed out: ${label}`);
  };
  const check = (condition, label) => { if (!condition) throw new Error(label); };
  const click = selector => { const node = document.querySelector(selector); check(node, `Missing control: ${selector}`); node.click(); };
  const phaseKey = 'projection.i18n-smoke.phase';
  const sessionKey = 'projection.i18n-smoke.session';
  const filename = '中文.txt';
  const content = '檔案 儲存 連接\n中文內容：mode=原始\n';
  const path = `${window.__smokeRoot}/${filename}`;
  const report = result => window.__TAURI__.core.invoke('smoke_report', {result});
  const savedSession = () => JSON.parse(localStorage.getItem(sessionKey));
  const rememberSession = entry => localStorage.setItem(sessionKey, JSON.stringify({id:entry.profile.id,generation:entry.generation}));
  const settings = () => { click('#system-menu-button'); click('#system-menu [data-view="settings"]'); };
  const switchLanguage = async (language, nextPhase, confirmation) => {
    await wait(() => !languageChangeBlocked() && !api.pendingRequests(), 'language switch is ready');
    settings();
    const select = document.querySelector('#interface-language'); select.value = language; select.dispatchEvent(new Event('change', {bubbles:true}));
    await wait(() => document.querySelector('#action-dialog').open, 'language confirmation dialog');
    check(document.querySelector('#action-confirm').textContent === confirmation, 'language confirmation uses the current language');
    localStorage.setItem(phaseKey, nextPhase);
    click('#action-confirm');
    // The page reload continues this phase machine in a fresh JavaScript context.
  };
  const connectedFromReload = async () => {
    const session = savedSession();
    const entry = (await api['device-list']()).find(item => item.profile.id === session.id);
    check(entry?.state === 'connected' && entry.generation === session.generation, 'language reload preserves the native device session');
    return entry;
  };
  const verifyDevice = async (entry, english) => {
    const runtime = openDevice(entry);
    await runtime.loadFiles(window.__smokeRoot);
    await wait(() => !runtime.pending.size, 'localized device file list');
    check([...runtime.files.querySelectorAll('.device-file-name')].some(node => node.textContent === filename), 'Chinese filename remains unchanged');
    check(runtime.sortFiles.getAttribute('aria-label') === (english ? 'Sort' : '排序'), 'dynamic file control accessible label is localized');
    check(runtime.sortFiles.options[0].textContent === (english ? 'Name' : '名稱'), 'dynamic file sorting option is localized');
    const fileWindow = runtime.tools.get('files');
    check(windows.windows.get(fileWindow.id).title.textContent.includes(english ? 'File Manager' : '檔案管理器'), 'device window title is localized');
    check(windows.windows.get(fileWindow.id).title.textContent.includes(entry.profile.label), 'device label remains intact');
    await runtime.openEntry({path,name:filename,type:'file'}, 'editor');
    await wait(() => !runtime.pending.size && runtime.editorText?.value === content, 'Chinese file contents remain intact');
    check(runtime.save.textContent.includes(english ? 'Save' : '儲存'), 'editor save action is localized');
    // Serial console log panel strings on a simulated serial-login device with no log yet.
    const serial = window.openSmokeSerial();
    const consoleLog = await window.consoleLogPanelSmoke({runtime:serial.runtime,wait,check,english});
    await wait(() => consoleLog.view.textContent === consoleLog.empty, 'console log empty state is localized');
    await window.closeSmokeSerial(serial.runtime);
    return runtime;
  };
  try {
    await wait(() => typeof changeInterfaceLanguage === 'function' && window.projection && typeof openDevice === 'function' && document.querySelector('#view-settings .window-titlebar'), 'i18n desktop ready');
    if (window.__smokeI18nIsolationProbe) {
      check(uiLocale()==='zh-TW'&&document.documentElement.lang==='zh-TW','a distinct root starts in Traditional Chinese while the original root stores English');
      check(localStorage.getItem('projection.language')===null&&localStorage.getItem(phaseKey)===null&&localStorage.getItem(sessionKey)===null,'a distinct root has no language preference, test phase, or saved session marker');
      check((await api['device-list']()).length===0,'a distinct root has no saved device profiles or sessions');
      const preferences=await api['preferences-load']();
      check(Object.keys(preferences.associations).length===0&&Object.keys(preferences.windows).length===0,'a distinct root has no inherited desktop preferences');
      check(document.querySelector('#menubar-files').textContent==='檔案','isolated probe renders Traditional Chinese menus');
      await report({ok:true,phase:'distinct-root-isolated',tests:['Distinct smoke roots isolate language, localStorage markers, devices and desktop preferences']});
      return;
    }
    const phase = localStorage.getItem(phaseKey) || 'start';
    if (phase === 'start') {
      check(uiLocale() === 'zh-TW' && document.documentElement.lang === 'zh-TW', 'isolated profile starts in Traditional Chinese');
      check(document.querySelector('#menubar-files').textContent === '檔案', 'initial Traditional Chinese menu');
      const entry = await api['device-connect']({type:'local',label:'測試裝置'});check(entry.profile.label==='測試裝置','Chinese device label is preserved');rememberSession(entry);
      await wait(()=>desktopPrefs.ready,'desktop preferences ready');
      desktopPrefs.value.associations['i18n-probe']='editor';await flushDesktopSettings();
      await switchLanguage('en', 'english', '切換語言');
      return;
    }
    if (phase === 'english') {
      check(uiLocale() === 'en' && document.documentElement.lang === 'en', 'actual language change reloads in English');
      // Persist the next process phase before the native assertions, rather than
      // racing WebKit storage shutdown immediately before smoke_report exits.
      localStorage.setItem(phaseKey, 'restart-en');
      check(document.querySelector('#menubar-files').textContent === 'Files', 'English static menu');
      check(document.querySelector('#interface-language').getAttribute('aria-label') === 'Interface language', 'English settings accessible label');
      check(document.querySelector('#system-menu [data-view="settings"]').textContent === 'Settings…', 'English settings menu');
      const entry = await connectedFromReload();
      const runtime = await verifyDevice(entry, true);
      let failure;
      try { await api['device-request']({apiVersion:1,session:savedSession(),operation:'files.read',input:'relative-path'}); }
      catch (error) { failure = error; }
      check(failure?.code === 'INVALID_REQUEST' && failure.message.includes('A valid absolute path is required.'), 'real native validation error is English with stable code');
      toast(failure.message, true);
      check(document.querySelector('#toast').textContent.includes('A valid absolute path is required.'), 'English native error is displayed');
      const edited = '未儲存中文內容：不要遺失\n';
      runtime.editorText.value = edited; runtime.editorText.dispatchEvent(new Event('input', {bubbles:true}));
      check(runtime.dirty(), 'editor is dirty before blocked language change');
      settings();
      const language = document.querySelector('#interface-language');language.value = 'zh-TW';language.dispatchEvent(new Event('change', {bubbles:true}));
      await wait(() => language.value === 'en' && document.querySelector('#toast').textContent.includes('Save or close unsaved edits'), 'dirty editor blocks language switching');
      check(uiLocale() === 'en' && !document.querySelector('#action-dialog').open && runtime.editorText.value === edited, 'blocked language change keeps all unsaved text');
      runtime.editorText.value = content;runtime.editorText.dispatchEvent(new Event('input', {bubbles:true}));
      await wait(() => !languageChangeBlocked() && !api.pendingRequests(), 'editor restored before restart');
      await report({ok:true,phase:'english-before-restart',tests:['Traditional Chinese to English via settings and confirmation','Native sessions survive language reload','English static menus and dynamic device controls','Serial console log panel in English','Chinese filenames, device labels and contents preserved','English native validation error retains its code','Dirty editor blocks language switch without losing text']});
      return;
    }
    if (phase === 'restart-en') {
      check(uiLocale() === 'en' && localStorage.getItem('projection.language') === 'en', 'English preference persists across process restart');
      check(document.querySelector('#menubar-files').textContent === 'Files', 'restarted process renders English');
      check((await api['preferences-load']()).associations['i18n-probe']==='editor','original root retains its preferences after another root is launched');
      check((await api['device-list']()).every(entry => entry.state === 'disconnected'), 'process restart does not reconnect devices automatically');
      const entry = await api['device-connect']({type:'local'});rememberSession(entry);
      await verifyDevice(entry, true);
      await switchLanguage('zh-TW', 'final-zh', 'Change language');
      return;
    }
    if (phase === 'final-zh') {
      check(uiLocale() === 'zh-TW' && document.documentElement.lang === 'zh-TW' && localStorage.getItem('projection.language') === 'zh-TW', 'actual language switch restores Traditional Chinese');
      check(document.querySelector('#menubar-files').textContent === '檔案' && document.querySelector('#interface-language').getAttribute('aria-label') === '介面語言', 'Traditional Chinese menus and accessible labels restored');
      await verifyDevice(await connectedFromReload(), false);
      localStorage.removeItem(phaseKey);localStorage.removeItem(sessionKey);
      await report({ok:true,phase:'restored-traditional-chinese',tests:['English persists across process restart','Language preference does not reconnect devices','English to Traditional Chinese via settings and confirmation','Restored Chinese dynamic device UI and untouched file data','Serial console log panel in Traditional Chinese']});
      return;
    }
    throw new Error(`Unexpected i18n smoke phase: ${phase}`);
  } catch (error) {
    await report({ok:false,error:`${error.message}\n${error.stack || ''}`});
  }
})();

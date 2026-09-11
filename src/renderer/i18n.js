'use strict';
// Only built-in UI is translated. File contents, paths, device names and app
// definitions are data, and never pass through a document-wide live translator.
const LANGUAGE_KEY = 'projection.language';
function storedLanguage() {
  try { return localStorage.getItem(LANGUAGE_KEY) === 'en' ? 'en' : 'zh-TW'; }
  catch { return 'zh-TW'; }
}
const selectedLanguage = storedLanguage();
function uiLocale() { return selectedLanguage; }
function t(zh, en, params = {}) {
  const template = uiLocale() === 'en' ? en : zh;
  return template.replace(/\{([A-Za-z0-9_]+)\}/g, (match, key) => Object.hasOwn(params, key) ? String(params[key]) : match);
}
const staticEnglish = {
  '桌面':'Desktop','檔案':'Files','視窗':'Windows','未連線':'Disconnected','尚未連線':'Not connected',
  '連接':'Connect','連接裝置':'Connect device','連接裝置…':'Connect device…','中斷連線':'Disconnect',
  '系統選單':'System menu','裝置':'Devices','裝置家目錄':'Device home','裝置 App 捷徑':'Device shortcuts',
  '自訂 App 捷徑':'Custom app shortcuts','網頁應用捷徑':'Web app shortcuts','桌面檔案':'Desktop files',
  '你的裝置，你的桌面。':'Your devices. Your workspace.','檔案管理器':'File manager','位置':'Locations',
  '個人資料夾':'Home folder','檔案系統':'File system','上一層':'Parent folder','遠端目錄':'Device directory',
  '前往':'Go','重新讀取':'Reload','新增資料夾':'New folder','顯示隱藏檔':'Show hidden files',
  '搜尋名稱…':'Search names…','篩選檔案':'Filter files','連線後即可瀏覽檔案。':'Connect a device to browse its files.',
  '文字編輯器':'Text editor','儲存':'Save','尚未開啟檔案':'No file open','遠端文字檔內容':'Device file contents',
  '從檔案管理器開啟文字檔。':'Open a text file from the file manager.','未開啟檔案':'No file open',
  '執行命令':'Run command','工作目錄':'Working directory','Shell 命令':'Shell command','例如：uname -a':'Example: uname -a',
  '單次執行上限 60 秒；互動程式使用 SSH 終端機。':'Commands have a 60-second limit. Use the SSH terminal for interactive programs.',
  '執行 ▶':'Run ▶','執行輸出':'Output','尚未執行命令。':'No command has run yet.','工作管理員':'Process manager',
  '每 5 秒更新':'Refresh every 5 seconds','搜尋程序或 PID…':'Search processes or PID…','篩選程序':'Filter processes',
  '重新整理':'Refresh','連線後即可讀取程序。':'Connect a device to view its processes.','終端機':'Terminal',
  'SSH 互動式 Shell':'Interactive SSH shell','已登入，啟用 GUI':'Logged in, enable GUI','開啟 Shell':'Open shell',
  '自訂 App':'Custom apps','＋ 建立 App':'+ Create app','匯入定義檔':'Import definition','搜尋自訂 App':'Search custom apps',
  '搜尋 App…':'Search apps…','這台電腦的應用程式':'Apps on this computer','App 編輯器':'App builder',
  '儲存 App':'Save app','套用預覽':'Apply preview','App 範本':'App template','日誌查看器':'Log viewer',
  '測試筆記':'Test notes','空白 App':'Blank app','套用範本':'Apply template','名稱':'Name','圖示':'Icon',
  '資料夾':'Folder','程序':'Processes','文字':'Text','設定':'Settings','程式':'Program','電腦':'Computer',
  'App 定義 · JSON':'App definition · JSON','App JSON 定義':'App JSON definition',
  '可定義表單、畫面、read／write 與各操作的 target。Shell 腳本使用固定程式碼及位置參數。':'Define forms, views, reads, writes and operation targets. Shell scripts use fixed code and positional arguments.',
  '預覽與試跑':'Preview and test','網頁應用':'Web apps','＋ 新增網頁應用':'+ Add web app','搜尋網頁應用':'Search web apps',
  '搜尋應用程式…':'Search apps…','載入中…':'Loading…','在這台電腦開啟':'Opens on this computer',
  '系統設定':'Settings','系統設定…':'Settings…','尚未連接裝置':'No device connected',
  '連接 SSH／Serial 裝置，或調整桌面設定。':'Connect an SSH or serial device, or adjust desktop settings.',
  '離線':'Offline','新增連線':'New connection','桌面位置':'Desktop folder','將裝置上的目錄顯示在桌面。':'Display a device directory on the desktop.',
  '桌面目錄':'Desktop directory','套用':'Apply','進階':'Advanced','本機工具':'Local tools',
  '開啟這台 Mac 的檔案與程序工具，供本機操作或開發測試使用。上傳、下載不需要手動開啟。':'Open file and process tools for this Mac. Uploads and downloads do not require opening these tools.',
  '開啟本機 Mac 工具':'Open local Mac tools','關於這個桌面':'About this desktop',
  '檔案與程序由連接的裝置提供，桌面介面在這台電腦執行。':'Files and processes come from connected devices. The desktop interface runs on this computer.',
  '開啟中的視窗':'Open windows','內建文字編輯器':'Built-in text editor','顯示桌面':'Show desktop','準備就緒':'Ready',
  '關閉':'Close','連接你的裝置':'Connect your device','尚未選擇裝置。請先選擇連線方式。':'Choose a connection method to get started.',
  '主機位置':'Host','連接埠':'Port','使用者':'Username','驗證方式':'Authentication','密碼':'Password',
  '私鑰檔案':'Private key','僅用於本次連線，不儲存':'Used for this connection only; not saved','私鑰路徑':'Private key path',
  '選擇':'Choose','私鑰密語':'Key passphrase','Serial 裝置':'Serial device','掃描':'Scan','鮑率':'Baud rate',
  '8N1。連線後先在主控台登入。GUI 模式需要 POSIX Shell、base64 與 base64 -d。文字儲存限 SSH。':'8N1. Log in through the terminal first. GUI mode needs a POSIX shell, base64 and base64 -d. Text saving requires SSH.',
  '連線設定會儲存；密碼與密語不會。':'Connection settings are saved; passwords and passphrases are not.',
  '先選擇連線方式':'Choose a connection method','取消':'Cancel','確認':'Confirm','新增網頁應用':'Add web app',
  '加入桌面，以應用程式視窗開啟。':'Add a desktop shortcut that opens in its own app window.','網址':'URL',
  '留空時使用網站名稱':'Leave blank to use the website name','加入應用程式':'Add app',
  '介面語言':'Interface language','切換語言會重新開啟桌面，請先儲存編輯內容。':'Changing language reloads the desktop. Save your edits first.'
};
function translateStaticUI(root) {
  if (uiLocale() !== 'en') return;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes = [];
  while (walker.nextNode()) nodes.push(walker.currentNode);
  for (const node of nodes) {
    if (node.parentElement?.closest('script,style,textarea,pre,code')) continue;
    const key = node.nodeValue.trim();
    if (Object.hasOwn(staticEnglish, key)) node.nodeValue = node.nodeValue.replace(key, staticEnglish[key]);
  }
  for (const element of root.querySelectorAll('[aria-label],[title],[placeholder]')) {
    for (const attribute of ['aria-label','title','placeholder']) {
      const value = element.getAttribute(attribute);
      if (Object.hasOwn(staticEnglish, value)) element.setAttribute(attribute, staticEnglish[value]);
    }
  }
}
document.documentElement.lang = uiLocale();
// Run once, before application scripts can insert any user or device content.
translateStaticUI(document.body);

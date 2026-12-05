'use strict';
// Common file API client. Clipboard and jobs retain source + generation, never focus.
const desktopPrefs = { value: { version: 1, windows: {}, associations: {} }, ready: false, chain: Promise.resolve(), timer: null };
const fileClipboard = { value: null };
const fileJobs = { entries: new Map(), watchers: new Map() };
window.addEventListener('projection-unsupported', event => { ask(t("此裝置不支援此操作","This device does not support this operation"), event.detail, { confirm: t("知道了","OK"), scope: t("功能未實作","Unsupported Operation") }); });
function storeDesktopSettings() {
  if (!desktopPrefs.ready) return;
  clearTimeout(desktopPrefs.timer);
  desktopPrefs.timer = setTimeout(() => { desktopPrefs.chain = desktopPrefs.chain.catch(() => {}).then(() => api['preferences-save'](structuredClone(desktopPrefs.value))); desktopPrefs.chain.catch(error => toast(error.message, true)); }, 200);
}
async function flushDesktopSettings() {
  clearTimeout(desktopPrefs.timer); await desktopPrefs.chain.catch(() => {});
  if (desktopPrefs.ready) await api['preferences-save'](structuredClone(desktopPrefs.value));
}
windows.savedRect=id=>desktopPrefs.value.windows[id];
windows.onRectChange=(id,w)=>{desktopPrefs.value.windows[id]={...w.rect,maximized:w.maximized};storeDesktopSettings();};
desktopPrefs.loaded=api['preferences-load']().then(value => {
  desktopPrefs.value = value; desktopPrefs.ready = true;
  for (const id of windows.windows.keys()) windows.restoreRect(id);
}).catch(error=>toast(error.message,true));
function sessionReference(runtime) { return { id:runtime.id,generation:runtime.entry.generation }; }
// The PC's own session: the source of an upload, the destination of a download.
// A web server outside macOS has no PC-side local device, so uploads and downloads cannot work (the desktop app leaves the flag unset).
const localToolsMissing=()=>document.documentElement?.dataset?.localTools==='false';
const localToolsHint=()=>t("此伺服器未在 macOS 上執行，無法上傳或下載；請在 macOS 上執行 shell-projection-web。","This server is not running on macOS, so uploads and downloads are unavailable. Run shell-projection-web on macOS.");
function refuseWithoutLocalTools(){if(!localToolsMissing())return false;toast(localToolsHint(),true);return true;}
async function localSessionReference() { const local=await api['device-connect']({type:'local'}); return { id:local.profile.id,generation:local.generation }; }
function fileNameValid(name) { if (!name || name.includes('/') || name.includes('\0') || ['.','..'].includes(name)) throw new Error(t("名稱不可包含斜線或使用 . / ..","Names cannot contain / or be . or ..")); return name; }
function selectField(options,label) { const input=element('select');input.setAttribute('aria-label',label);for (const [value,text] of options) input.append(new Option(text,value));return input; }
function jobWindow() {
  if (!windows.windows.has('transfers')) {
    const node=element('section',undefined,'app-window');node.id='view-transfers';node.hidden=true;node.setAttribute('role','dialog');node.setAttribute('aria-label',t("檔案工作","File Jobs"));
    const body=element('div',undefined,'window-content');const list=element('div',undefined,'webapp-list');list.id='file-jobs';body.append(element('div',t("傳輸與搜尋 · 關閉此視窗不會取消工作","Transfers and searches · Closing this window does not cancel jobs"),'app-toolbar'),list);node.append(body);$('#window-layer').append(node);windows.register('transfers',t("檔案工作","File Jobs"),'folder',node);
  }
  windows.open('transfers');renderJobs();
}
function retryableFileJob(job) {return job&&['failed','cancelled'].includes(job.state)&&!job.retryBlocked&&!job.retriedBy;}
function renderJobs() {
  const list=$('#file-jobs');if(!list)return;list.replaceChildren();
  for(const job of [...fileJobs.entries.values()].reverse()) {
    const row=element('article',undefined,'webapp-row');const info=element('div',undefined,'webapp-info');
    const title=job.kind==='search'?t("搜尋 {path}","Search {path}",{path:job.input.root}):t("{action} {count} 個項目 → {path}","{action} {count} items → {path}",{action:job.input.cut?t("移動","Move"):t("複製","Copy"),count:job.input.paths.length+(job.input.finish?.length||0),path:job.input.directory});
    info.append(element('strong',title),element('small',`${({running:t("執行中","Running"),completed:t("完成","Completed"),failed:t("失敗","Failed"),cancelled:t("已取消","Cancelled")})[job.state]} · ${({copying:t('複製中','Copying'),verifying:t('驗證中','Verifying'),installing:t('安裝中','Installing'),finalizing:t('正在完成','Finalizing'),'install-unknown':t('安裝結果未知','Installation result unknown'),committed:t('已寫入','Written')})[job.phase]||job.phase||''}`));
    if(job.kind==='transfer') {
      // While a copy is verified, the bar follows the bytes re-read for it (`verified` of `verifyTotal`).
      const verifying=job.state==='running'&&job.phase==='verifying'&&Number.isFinite(job.verifyTotal), counts={completed:job.completedPaths.length,skipped:job.skippedPaths.length};
      const progress=element('progress');progress.max=(verifying?job.verifyTotal:job.total)||1;progress.value=(verifying?job.verified:job.bytes)||0;
      info.append(progress,element('small',verifying?t("已驗證 {verified} / {total} · {completed} 完成，{skipped} 略過","Verified {verified} / {total} · {completed} completed, {skipped} skipped",{verified:bytes(job.verified||0),total:bytes(job.verifyTotal),...counts}):t("{bytes} / {total} · {completed} 完成，{skipped} 略過","{bytes} / {total} · {completed} completed, {skipped} skipped",{bytes:bytes(job.bytes||0),total:bytes(job.total||0),...counts})));
    }
    if(job.error)info.append(element('small',localizeError(job.error,job.code)));
    for(const warning of job.warnings||[])info.append(element('small',t("警告：{message}","Warning: {message}",{message:localizeError(warning)})));
    const actions=element('div',undefined,'webapp-actions');
    if(job.state==='running')actions.append(button(t("取消","Cancel"),()=>work(t("取消工作…","Cancelling job…"),()=>api['device-job-cancel']({id:job.id}))));
    if(retryableFileJob(job))actions.append(button(t("重試","Retry"),()=>work(t("重試工作…","Retrying job…"),async()=>{
      const current=fileJobs.entries.get(job.id);if(!retryableFileJob(current))return;
      const input=structuredClone(current.input);
      if(current.kind==='transfer'){
        // A cut root whose copy was installed but whose source remains: Retry only finishes the removal.
        const completed=new Set(current.completedPaths.map(normalizeDevicePath)), pending=new Map();
        if(input.cut)for(const item of [...(input.finish||[]),...(current.copiedPaths||[])]){
          const path=normalizeDevicePath(item.path);if(!completed.has(path))pending.set(path,item);
        }
        input.paths=input.paths.filter(path=>{const key=normalizeDevicePath(path);return !completed.has(key)&&!pending.has(key);});
        if(pending.size)input.finish=[...pending.values()];else delete input.finish;
      }
      if(current.kind==='transfer'&&!input.paths.length&&!input.finish)return;
      await startFileJob({kind:current.kind,source:current.source,destination:current.destination,input,retryOf:current.id});
    })));
    row.append(info,actions);list.append(row);
  }
}
// The core reports progress once per 256 KiB chunk; repaint the list about 5 times a second, with a trailing repaint.
// Anything but a plain progress change (state, phase, error, warning, retry flags, a new job) repaints at once.
const jobRender={timer:null,at:0};
function renderJobsNow() {if(jobRender.timer!==null){clearTimeout(jobRender.timer);jobRender.timer=null;}jobRender.at=Date.now();renderJobs();}
function renderJobsSoon() {
  if(jobRender.timer!==null)return;
  jobRender.timer=setTimeout(renderJobsNow,Math.max(0,200-(Date.now()-jobRender.at)));
}
function jobChangedShape(before,job) {
  return !before||['state','phase','error','retryBlocked','retriedBy'].some(key=>before[key]!==job[key])||(before.warnings?.length||0)!==(job.warnings?.length||0);
}
function updateFileJob(job) {
  const before=fileJobs.entries.get(job.id);
  if ((before?.revision || 0) > (job.revision || 0)) return;
  fileJobs.entries.set(job.id,job);if(jobChangedShape(before,job))renderJobsNow();else renderJobsSoon();
  if(job.state!=='running') {const callback=fileJobs.watchers.get(job.id);if(callback){fileJobs.watchers.delete(job.id);callback(job);}}
}
async function refreshFileJobs() {
  for(const job of await api['device-job-list']())updateFileJob(job);
}
function openFileJobs() {
  jobWindow();
  return work(t("讀取檔案工作…","Loading file jobs…"),refreshFileJobs);
}
async function startFileJob(request,callback) {
  const result=await api['device-job-start']({apiVersion:1,...request});
  if(callback)fileJobs.watchers.set(result.id,callback);
  await refreshFileJobs();
  if(request.kind==='transfer')jobWindow();return result.id;
}
api.subscribe('device-job',updateFileJob);
const jobsButton=button(t("檔案工作","File Jobs"),openFileJobs,'profile');$('#profiles').parentElement.append(jobsButton);
DeviceApp.prototype.buildFilesBrowser=function(body) {
  this.selection=new Set();this.selectionAnchor=null;this.searchJob=null;this.searchSequence=null;this.listLoading=null;this.visibleEntries=[];
  const bar=element('form',undefined,'pathbar');this.path=element('input');this.path.setAttribute('aria-label',t("裝置目錄","Device folder"));this.path.value=this.entry.info?.home||'/';
  bar.append(button('↑',()=>this.loadFiles(parent(this.path.value))),this.path,button(t("前往","Go"),()=>this.loadFiles(this.path.value)),button('↻',()=>this.loadFiles(this.path.value)));
  bar.onsubmit=event=>{event.preventDefault();this.loadFiles(this.path.value);};
  const actions=element('div',undefined,'app-toolbar file-tools');
  const local=this.entry.profile.type==='local';
  actions.append(button(t("家目錄","Home"),()=>this.loadFiles(this.entry.info?.home||'/')),button(t("桌面","Desktop"),()=>this.loadFiles(join(this.entry.info?.home||'/','Desktop'))));
  actions.append(button(t("新增 ▾","New ▾"),event=>deviceMenu(event,[[t("新增檔案…","New File…"),()=>this.newItem(false)],[t("新增資料夾…","New Folder…"),()=>this.newItem(true)]])));
  const uploadButton=button(local?t("從本機其他位置加入 ▾","Add from This Mac ▾"):t("從 PC 傳入此裝置 ▾","Upload from This Computer ▾"),event=>deviceMenu(event,[[t("選擇檔案…","Choose Files…"),()=>this.uploadFiles()],[t("選擇資料夾…","Choose Folder…"),()=>this.uploadFolder()]]));
  if(localToolsMissing()){uploadButton.disabled=true;uploadButton.title=localToolsHint();}
  actions.append(uploadButton);
  const externalCopiesButton=button(t("外部編輯副本","External Editing Copies"),()=>openExternalCopies());externalCopiesButton.dataset.needs='external-editor';
  actions.append(button(t("檔案工作","File Jobs"),openFileJobs),externalCopiesButton);
  const filters=element('div',undefined,'list-toolbar');this.filter=element('input');this.filter.placeholder=t("篩選目前列表…","Filter this list…");this.filter.setAttribute('aria-label',t("篩選檔名","Filter filenames"));
  this.hiddenFiles=element('input');this.hiddenFiles.type='checkbox';const hidden=element('label');hidden.append(this.hiddenFiles,document.createTextNode(t(" 顯示隱藏檔"," Show hidden files")));
  this.sortFiles=selectField([['name',t("名稱","Name")],['type',t("類型","Type")],['size',t("大小","Size")],['modified',t("修改時間","Modified")]],t("排序","Sort"));this.selectionCount=element('span','','muted');
  filters.append(this.filter,hidden,this.sortFiles,button(t("全選","Select All"),()=>{this.selection=new Set(this.visibleEntries.map(entry=>entry.path));this.renderFiles();}),this.selectionCount);
  this.filter.oninput=()=>this.renderFiles();this.hiddenFiles.onchange=()=>this.renderFiles();this.sortFiles.onchange=()=>this.enrichAndRender();
  const search=element('form',undefined,'pathbar');this.searchQuery=element('input');this.searchQuery.placeholder=t("在此資料夾搜尋…","Search this folder…");this.searchQuery.setAttribute('aria-label',t("搜尋文字","Find text"));
  this.searchMode=selectField([['name',t("檔名","Filename")],['content',t("檔案內容","File contents")]],t("搜尋模式","Search mode"));this.recursive=element('input');this.recursive.type='checkbox';this.recursive.checked=true;const recursiveLabel=element('label');recursiveLabel.append(this.recursive,document.createTextNode(t(" 含子資料夾"," Include subfolders")));
  const searchButton=element('button',t("搜尋","Search"));searchButton.type='submit';search.append(this.searchQuery,this.searchMode,recursiveLabel,searchButton,button(t("取消搜尋","Cancel Search"),()=>{if(this.searchSequence!==this.listSequence)return;this.listSequence++;this.cancelSearch();this.searchScope.textContent=t("搜尋已取消","Search cancelled");}));
  search.onsubmit=event=>{event.preventDefault();this.searchFiles();};
  this.searchScope=element('div',t("搜尋僅限這個 session 的目前資料夾。","Search is limited to this connection’s current folder."),'fetch-time');
  this.files=element('div',t("連線後即可瀏覽檔案。","Connect to browse files."),'file-list device-files');this.files.tabIndex=0;this.files.setAttribute('role','listbox');this.files.setAttribute('aria-multiselectable','true');
  this.files.onkeydown=event=>{if(event.target.matches('input,textarea,select'))return;const key=event.key.toLowerCase();if(event.metaKey||event.ctrlKey){if(['a','c','x','v'].includes(key)){event.preventDefault();event.stopPropagation();if(key==='a'){this.selection=new Set(this.visibleEntries.map(entry=>entry.path));this.renderFiles();}else if(key==='v')this.pasteFiles();else this.copyFiles(key==='x');}}else if(key==='delete'||key==='backspace'){event.preventDefault();this.deleteFiles();}};
  filters.hidden=true;search.hidden=true;
  const searchToggle=button(t("搜尋與篩選","Search and Filter"),()=>{filters.hidden=!filters.hidden;search.hidden=filters.hidden;searchToggle.setAttribute('aria-expanded',String(!search.hidden));if(!search.hidden)this.searchQuery.focus();});searchToggle.setAttribute('aria-expanded','false');actions.append(searchToggle);
  this.fileActions=actions;
  body.append(bar,actions,filters,search,this.searchScope,this.files);
};
// Cached rows may be shown offline, but must not become actionable on a new connection.
DeviceApp.prototype.resetFileListing=function(){
  const path=this.listing?.path||this.entry.info?.home||'/';
  this.listing=null;this.path.value=path;this.visibleEntries=[];this.selection.clear();this.selectionAnchor=null;
  this.files.textContent=t("請重新讀取此連線的資料夾。","Reload a folder from this connection.");
  this.searchScope.textContent='';this.updateSelection();
  return path;
};
DeviceApp.prototype.cancelSearch=function(){
  const id=this.searchJob;this.searchJob=null;this.searchSequence=null;
  if(id)api['device-job-cancel']({id}).catch(()=>{});
};
DeviceApp.prototype.loadFiles=async function(path,{background=false}={}) {
  if(!this.online||!this.files)return;
  // A background refresh must not interrupt navigation or search, or replace search results.
  if(background&&(this.listLoading!==null||this.searchSequence!==null||this.listing?.path!==path||this.listing?.search))return;
  const generation=this.entry.generation,sequence=++this.listSequence;
  if(!background){this.listLoading=sequence;this.cancelSearch();this.tools.get('files').status.textContent=t("正在讀取…","Loading…");}
  try{const listing=await this.rpc('list',path,generation);if(generation!==this.entry.generation||sequence!==this.listSequence)return;
    this.listing=listing;
    if(background){
      const paths=new Set(listing.entries.map(entry=>entry.path));
      for(const selected of this.selection)if(!paths.has(selected))this.selection.delete(selected);
      if(!paths.has(this.selectionAnchor))this.selectionAnchor=null;
    }else{
      this.path.value=listing.path;this.selection.clear();this.selectionAnchor=null;this.searchScope.textContent=`${deviceLocation(this.entry.profile).kind} · ${listing.path}`;
    }
    await this.enrichAndRender();
  }catch(error){if(!background&&sequence===this.listSequence)this.tools.get('files').status.textContent=error.message;}
  finally{if(this.listLoading===sequence)this.listLoading=null;}
};
DeviceApp.prototype.enrichAndRender=async function(){
  const listing=this.listing,generation=this.entry.generation;if(!listing)return;
  if(['size','modified'].includes(this.sortFiles.value)) {
    this.tools.get('files').status.textContent=t("讀取檔案資訊…","Loading file information…");
    for(const entry of listing.entries){if(this.listing!==listing||this.entry.generation!==generation)return;if(entry.size===undefined){try{Object.assign(entry,await this.rpc('stat',entry.path,generation));}catch(error){this.tools.get('files').status.textContent=error.message;break;}}}
  }if(this.listing===listing&&this.entry.generation===generation)this.renderFiles();
};
DeviceApp.prototype.renderFiles=function(){
  const listing=this.listing;if(!listing)return;this.files.replaceChildren();const query=this.filter.value.toLocaleLowerCase(),sort=this.sortFiles.value;
  this.visibleEntries=this.listing.entries.filter(entry=>(this.hiddenFiles.checked||!entry.hidden)&&`${entry.name} ${entry.relative||''}`.toLocaleLowerCase().includes(query)).sort((a,b)=>sort==='size'||sort==='modified'?Number(b[sort]||0)-Number(a[sort]||0):(sort==='type'?a.type.localeCompare(b.type):0)||a.name.localeCompare(b.name));
  // Entries the filter or the hidden-file switch no longer shows must not stay selected: Cut and Delete would act on them unseen.
  const shown=new Set(this.visibleEntries.map(entry=>entry.path));for(const selected of this.selection)if(!shown.has(selected))this.selection.delete(selected);
  for(const [index,entry] of this.visibleEntries.entries()){
    const row=element('div',undefined,'device-file-row');row.dataset.path=entry.path;row.setAttribute('role','option');row.setAttribute('aria-selected',String(this.selection.has(entry.path)));row.classList.toggle('selected',this.selection.has(entry.path));
    // Keep the range anchor tied to a file, even when filtering or sorting changes row indices.
    const label=button('',event=>{if(this.listing!==listing)return;const anchor=this.visibleEntries.findIndex(item=>item.path===this.selectionAnchor);if(event.shiftKey&&anchor!==-1){const start=Math.min(index,anchor),end=Math.max(index,anchor);for(let i=start;i<=end;i++)this.selection.add(this.visibleEntries[i].path);}else if(event.metaKey||event.ctrlKey){this.selection.has(entry.path)?this.selection.delete(entry.path):this.selection.add(entry.path);}else{this.selection.clear();this.selection.add(entry.path);}this.selectionAnchor=entry.path;this.updateSelection();},'device-file-name');
    const artwork=element('i');drawFileIcon(artwork,entry);label.append(artwork,element('span',entry.relative||entry.name,'file-label-text'));
    const open=()=>{if(this.listing===listing)this.openEntry(entry);};
    label.ondblclick=open;label.onkeydown=event=>{if(event.key==='Enter')open();};
    // Preserve native double-click: selection updates classes, not the click target.
    label.addEventListener('mousedown',event=>{if(event.detail>1)event.preventDefault();});
    row.append(label);if(entry.size!==undefined)row.append(element('small',bytes(entry.size)));
    this.files.append(row);
  }
  if(!this.visibleEntries.length)this.files.append(element('p',t("沒有符合的項目。","No matching items.")));
  this.selectionCount.textContent=t("{count} 已選取","{count} selected",{count:this.selection.size});
  this.tools.get('files').status.textContent=t("{count} 個項目 · {time}{limit}{warning}","{count} items · {time}{limit}{warning}",{count:this.visibleEntries.length,time:date(this.listing.fetchedAt),limit:this.listing.budget?.exhausted?t(' · 已達 PC 端內容搜尋上限，結果不完整',' · PC-side content search budget reached; results are partial'):this.listing.budget?.changed?t(' · 搜尋期間檔案已變更，結果不完整',' · A file changed during the search; results are partial'):this.listing.truncated?t(' · 結果達上限',' · Result limit reached'):'',warning:this.listing.warning?` · ${this.listing.warning}`:''});
};
// Only a successfully loaded listing commits an operation's directory.
DeviceApp.prototype.currentDirectory=function(){
  if(!this.listing?.path)throw new Error(t("請先開啟目的資料夾，再執行檔案操作。","Open the destination folder before performing file operations."));
  return this.listing.path;
};
// Device actions stop before their dialogs while the device is offline.
DeviceApp.prototype.offlineRefused=function(){if(this.online)return false;toast(t("裝置離線；此操作需要連線。","The device is offline. This action needs a connection."),true);return true;};
DeviceApp.prototype.newItem=function(directory){if(this.offlineRefused())return;return this.task('files',async(rpc,generation)=>{const root=this.currentDirectory();const name=await ask(directory?t("新增資料夾","New Folder"):t("新增檔案","New File"),`${this.entry.profile.label} · ${root}`,{input:'',confirm:t("建立","Create")});if(name===null)return;const path=join(root,fileNameValid(name));await rpc(directory?'mkdir':'create',directory?path:{path,content:''});if(!this.online||generation!==this.entry.generation)return;await this.loadFiles(root);if(!directory&&this.online&&generation===this.entry.generation)await this.openEntry({path,name,type:'file'},'editor');});};
DeviceApp.prototype.copyFiles=function(cut){if(this.offlineRefused())return;if(!this.selection.size)return toast(t("先選取檔案或資料夾","Select files or folders first."));fileClipboard.value={source:sessionReference(this),paths:[...this.selection],cut};toast(t("{action} {count} 個項目","{action} {count} items",{action:cut?t("已剪下","Cut"):t("已複製","Copied"),count:this.selection.size}));};
DeviceApp.prototype.pasteFiles=function(){if(this.offlineRefused())return;return work(t("貼上檔案…","Pasting files…"),async()=>{const clip=fileClipboard.value;if(!clip)return toast(t("檔案剪貼簿是空的","The file clipboard is empty."));await this.transferFiles(clip);});};
DeviceApp.prototype.transferFiles=async function(transfer){
  const {source,paths,cut=false,destination=sessionReference(this),directory=this.currentDirectory()}=transfer;
  const conflict=await chooseFileOption(t("同名項目的處理方式","Handle items with the same name"),[['rename',t("保留兩份（自動改名）","Keep Both (Rename Automatically)")],['skip',t("略過同名項目","Skip Existing Items")],['overwrite',t("覆寫同名一般檔案","Overwrite Existing Regular Files")]], t("目的地：{device} · {path}\n資料夾不會被覆寫；取消或失敗時，已完成的檔案會保留。","Destination: {device} · {path}\nFolders will not be overwritten. Completed files are kept if the job fails or is cancelled.",{device:deviceApps.entries.find(entry=>entry.profile.id===destination.id)?.profile.label||destination.id,path:directory}));if(!conflict)return;
  await startFileJob({kind:'transfer',source,destination,input:{paths,directory,conflict,cut}},job=>{
    // A job can finish after the user has copied or cut something else.
    if(cut&&job.state==='completed'&&fileClipboard.value===transfer)fileClipboard.value=null;
    if(destination.id===this.id&&destination.generation===this.entry.generation)this.loadFiles(directory,{background:true});
  });
};
DeviceApp.prototype.uploadFiles=function(){if(refuseWithoutLocalTools()||this.offlineRefused())return;return work(t("選擇上傳檔案…","Choose files to upload…"),async()=>{const destination=sessionReference(this),directory=this.currentDirectory();const paths=await api['device-pick-files']();if(!paths.length)return;const source=await localSessionReference();await this.transferFiles({source,paths,destination,directory});});};
DeviceApp.prototype.downloadFiles=function(){if(refuseWithoutLocalTools()||this.offlineRefused())return;return work(t("下載檔案…","Downloading files…"),async()=>{if(!this.selection.size)return toast(t("先選取檔案或資料夾","Select files or folders first."));const source=sessionReference(this),paths=[...this.selection];const directory=await api['device-pick-folder']();if(!directory)return;const destination=await localSessionReference();await this.transferFiles({source,paths,destination,directory});});};
DeviceApp.prototype.deleteFiles=function(){if(this.offlineRefused())return;return this.task('files',async(rpc,generation)=>{const entries=this.listing?.entries.filter(entry=>this.selection.has(entry.path))||[];if(!entries.length)return;if(!await ask(t("刪除 {count} 個項目？","Delete {count} items?",{count:entries.length}),t("{device}\n{paths}\n資料夾只刪除空目錄。","{device}\n{paths}\nOnly empty folders can be deleted.",{device:this.entry.profile.label,paths:entries.map(e=>e.path).join('\n')}),{danger:true,confirm:t("刪除","Delete")}))return;let removed=0;try{for(const entry of entries){const info=await rpc('stat',entry.path);const directory=info.type==='directory';await rpc('remove',directory||info.type!=='file'?{path:entry.path,directory}:{path:entry.path,directory,expected:info.signature});removed++;}}finally{if(this.listing&&generation===this.entry.generation)await this.loadFiles(this.currentDirectory());toast(t("已刪除 {count} 個項目","Deleted {count} items",{count:removed}));}});};
DeviceApp.prototype.renameFile=function(entry){if(this.offlineRefused())return;return this.task('files',async(rpc,generation)=>{const name=await ask(t("重新命名","Rename"),`${this.entry.profile.label} · ${entry.path}`,{input:entry.name});if(!name||name===entry.name)return;await rpc('rename',{from:entry.path,to:join(parent(entry.path),fileNameValid(name))});if(this.listing&&generation===this.entry.generation)await this.loadFiles(this.currentDirectory());});};
DeviceApp.prototype.searchFiles=function(){return work(t("搜尋目前資料夾…","Searching the current folder…"),async()=>{
  const source=sessionReference(this),root=this.currentDirectory(),sequence=++this.listSequence;
  const input={root,query:this.searchQuery.value,mode:this.searchMode.value,recursive:this.recursive.checked};
  const current=()=>this.listSequence===sequence&&this.entry.generation===source.generation;
  this.cancelSearch();this.searchSequence=sequence;
  this.searchScope.textContent=t("搜尋中：{device} · {path}","Searching: {device} · {path}",{device:this.entry.profile.label,path:root});
  let finished=false;
  const id=await startFileJob({kind:'search',source,input},job=>{
    finished=true;
    if(!current())return;this.searchJob=null;this.searchSequence=null;
    if(job.state==='completed'){this.listing=job.result;this.path.value=job.result.path;this.selection.clear();this.selectionAnchor=null;this.searchScope.textContent=t("搜尋結果資料夾：{device} · {path}","Search results: {device} · {path}",{device:this.entry.profile.label,path:root});this.renderFiles();}else this.tools.get('files').status.textContent=localizeError(job.error,job.code);
  });
  // Starting a job may finish after a newer navigation, search, or cancellation.
  if(!current()){if(!finished)await api['device-job-cancel']({id}).catch(()=>{});return;}
  if(!finished)this.searchJob=id;
});};
async function chooseFileOption(title,options,detail=''){
  const dialog=element('dialog');const form=element('form');const select=selectField(options,title);const confirm=element('button',t("確認","Confirm"),'primary');confirm.type='submit';form.append(element('h2',title),element('p',detail,'muted'),select,button(t("取消","Cancel"),()=>{dialog.close();}),confirm);dialog.append(form);document.body.append(dialog);
  return new Promise(resolve=>{let value=null;form.onsubmit=event=>{event.preventDefault();value=select.value;dialog.close();};dialog.onclose=()=>{dialog.remove();resolve(value);};dialog.showModal();});
}
DeviceApp.prototype.fileInfo=function(entry){if(this.offlineRefused())return;return this.task('files',async rpc=>{
  const info=await rpc('stat',entry.path);const mode=await ask(t("檔案資訊與權限","File Information and Permissions"),t("{path}\n類型：{type} · {size}\n修改：{modified}\nUID：{uid} · GID：{gid}{link}\n權限（八進位，例如 644 / 755）：","{path}\nType: {type} · {size}\nModified: {modified}\nUID: {uid} · GID: {gid}{link}\nPermissions (octal, e.g. 644 / 755):",{path:entry.path,type:displayFileType(info.type),size:info.size===undefined||info.size===null?t('未知','Unknown'):bytes(info.size),modified:info.modified===undefined||info.modified===null||!Number.isFinite(Number(info.modified))?t('未知','Unknown'):new Date(Number(info.modified)*1000).toLocaleString(uiLocale()),uid:info.uid,gid:info.gid,link:info.link?t('\n連結：{path}','\nLink: {path}',{path:info.link}):''}),{input:info.mode,confirm:t("套用權限","Apply Permissions")});
  if(mode===null||mode===info.mode)return;await rpc('chmod',{path:entry.path,mode,signature:info.signature});toast(t("權限已更新","Permissions updated"));
});};
// A path as one single-quoted shell word, for the terminal and launcher input.
function shellQuote(path){return `'${path.replaceAll("'","'\\''")}'`;}
// The key of a file association (desktopPrefs.value.associations): the lowercased extension, or '(none)'.
function associationKey(entry){const name=entry.name||entry.path.split('/').pop();return name.includes('.')?name.split('.').pop().toLowerCase():'(none)';}
DeviceApp.prototype.openWith=async function(entry){
  if(this.offlineRefused())return;
  const choice=await chooseFileOption(t("開啟方式","Open With"),[['editor',t("內建文字編輯器","Built-in Text Editor")],...(localToolsMissing()?[]:[['external',t("本機預設編輯器（遠端檔案先建立副本）","Default Local Editor (Copy Remote Files First)")],['download',t("下載至 PC","Download to This Computer")]]),['launcher',t("程式啟動器（先檢查再執行）","Run Command (Review Before Running)")],['terminal',t("終端機（帶入指令，按 Enter 執行）","Terminal (Press Enter to Run)")]],entry.path);if(!choice)return;
  const ext=associationKey(entry);
  if(await ask(t("設為預設開啟方式？","Use as the default app?"),t("副檔名：{extension}","File extension: {extension}",{extension:ext}),{confirm:t("設為預設","Set as Default")})){desktopPrefs.value.associations[ext]=choice;storeDesktopSettings();}
  return this.openEntry(entry,choice);
};

// Multiple documents share one editor window, with independent text/history/version.
// A tab's document: the file as last read or written, the text in the tab, and its undo history.
// A <textarea> turns CRLF and a lone CR into LF, so the editor works on LF text and the file's own style
// is kept in file.eol: 'crlf' (every break is CRLF) is restored on save, 'lf' needs nothing, 'mixed' (CRLF
// together with LF, or a lone CR) cannot be kept per line and is saved with LF throughout; the user is told.
// generation: the session generation that supplied the file; Save asks before writing it under another (device-apps.js).
function editorFile(file,fallback='lf',generation){
  const raw=file&&file.content;if(typeof raw!=='string')return file;
  const crlf=/\r\n/.test(raw),bare=/\r(?!\n)|(?<!\r)\n/.test(raw),cr=/\r(?!\n)/.test(raw);
  const eol=!crlf&&!bare?fallback:!bare?'crlf':!crlf&&!cr?'lf':'mixed';
  return {...file,content:raw.replace(/\r\n?/g,'\n'),eol,generation};
}
function editorWire(file,text){return file&&file.eol==='crlf'?text.replace(/\n/g,'\r\n'):text;}
function editorEolNote(file){return file&&file.eol==='mixed'?t("；此檔混用 CRLF 與 LF，儲存時會統一為 LF","; this file mixes CRLF and LF line endings and will be saved with LF throughout"):'';}
function editorDocument(file,value=file.content){return {file,value,history:[value],index:0};}
DeviceApp.prototype.initEditorDocuments=function(){this.documents=new Map();this.currentDocument=null;this.restoringDocument=false;};
DeviceApp.prototype.buildEditorTabs=function(body){
  this.tabs=element('div',undefined,'app-toolbar editor-tabs');body.insertBefore(this.tabs,this.editorPath);
  const actions=element('div',undefined,'app-toolbar file-tools');
  actions.append(button(t("另存新檔","Save As"),()=>this.saveAs()),button(t("復原","Undo"),()=>this.undoEdit(-1)),button(t("重做","Redo"),()=>this.undoEdit(1)),button(t("關閉此檔","Close File"),()=>this.closeDocument()));
  const find=element('input');find.placeholder=t("搜尋文字","Find text");find.setAttribute('aria-label',t("搜尋編輯內容","Search editor contents"));const replacement=element('input');replacement.placeholder=t("取代文字","Replace with");replacement.setAttribute('aria-label',t("取代文字","Replace with"));
  actions.append(find,replacement,button(t("下一個","Find Next"),()=>this.findText(find.value)),button(t("取代","Replace"),()=>this.replaceText(find.value,replacement.value,false)),button(t("全部取代","Replace All"),()=>this.replaceText(find.value,replacement.value,true)));
  body.insertBefore(actions,this.editorText);this.editorActions=actions;
  this.editorText.addEventListener('input',()=>{if(this.restoringDocument||!this.currentDocument)return;this.recordDocument();});
  this.editorText.addEventListener('keydown',event=>{
    if((event.metaKey||event.ctrlKey)&&event.key.toLowerCase()==='z'){event.preventDefault();event.stopPropagation();this.undoEdit(event.shiftKey?1:-1);}
    if((event.metaKey||event.ctrlKey)&&event.key.toLowerCase()==='f'){event.preventDefault();event.stopPropagation();find.focus();}
  });
};
DeviceApp.prototype.captureDocument=function(){if(!this.currentDocument)return;const document=this.documents.get(this.currentDocument);document.file=this.file;document.value=this.editorText.value;};
DeviceApp.prototype.recordDocument=function(){
  this.captureDocument();const doc=this.documents.get(this.currentDocument);if(!doc)return;
  if(doc.history[doc.index]!==doc.value){doc.history.splice(doc.index+1);doc.history.push(doc.value);if(doc.history.length>30)doc.history.shift();doc.index=doc.history.length-1;}
  this.renderTabs();this.updateEditor();
};
DeviceApp.prototype.switchDocument=function(path){
  if(this.editorBusy())return;this.captureDocument();const doc=this.documents.get(path);if(!doc)return;
  this.currentDocument=path;this.file=doc.file;this.editorText.value=doc.value;this.editorText.disabled=false;this.renderTabs();this.updateEditor();
};
DeviceApp.prototype.renderTabs=function(){if(!this.tabs)return;this.tabs.replaceChildren();for(const [path,doc] of this.documents){const title=`${path.split('/').pop()}${doc.value!==doc.file.content?' •':''}`;const b=button(title,()=>this.switchDocument(path),path===this.currentDocument?'primary':'');b.title=path;this.tabs.append(b);}};
DeviceApp.prototype.dirty=function(){
  if(this.file&&this.editorText&&this.file.content!==this.editorText.value)return true;
  return Boolean(this.documents&&[...this.documents].some(([path,doc])=>path!==this.currentDocument&&doc.value!==doc.file.content));
};
DeviceApp.prototype.updateEditorDocuments=function(){
  this.save.disabled=!this.online||!this.entry.info?.writable||!this.file||this.file.content===this.editorText.value||this.pending.has('editor');
  this.captureDocument();this.renderTabs();
};
DeviceApp.prototype.discardDocuments=function(){if(!this.documents)return;for(const doc of this.documents.values())Object.assign(doc,editorDocument(doc.file));if(this.file)this.editorText.value=this.file.content;};
DeviceApp.prototype.openEntry=function(entry,override){
  if(entry.type==='directory')return this.loadFiles(entry.path);
  const ext=associationKey(entry);
  let choice=override||desktopPrefs.value.associations[ext]||'editor';
  // The external editor and the download need PC-side tools; a stored association falls back to the built-in editor.
  if((choice==='external'||choice==='download')&&localToolsMissing())choice='editor';
  if(choice==='external')return openExternalEditor(this,entry);
  if(choice==='download'){this.selection=new Set([entry.path]);return this.downloadFiles();}
  // Terminal input is keystrokes: a control character in the name (DEL, Ctrl-U, newline, ESC) would edit or run the line.
  if(choice==='terminal'&&/[\u0000-\u001f\u007f-\u009f]/.test(entry.path))return toast(t("檔案路徑含控制字元，無法帶入終端機。","The file path contains control characters, so it cannot be typed into the terminal."),true);
  if(choice==='terminal'){this.open('terminal');return this.task('terminal',async rpc=>{await rpc('terminal-open');await rpc('terminal-write',shellQuote(entry.path));this.term.focus();});}
  if(choice==='launcher'){this.open('launcher');this.commandCwd.value=parent(entry.path);this.commandInput.value=shellQuote(entry.path);return;}
  this.open('editor');
  if(this.documents.has(entry.path)){this.switchDocument(entry.path);return Promise.resolve();}
  return this.task('editor',async(rpc,generation)=>{
    if(entry.type==='unknown'){const info=await rpc('stat',entry.path);if(info.type==='directory'){await this.loadFiles(entry.path);this.open('files');return;}}
    const file=editorFile(await rpc('read',entry.path),undefined,generation);if(generation!==this.entry.generation)return;
    this.captureDocument();this.documents.set(file.path,editorDocument(file));this.currentDocument=file.path;this.file=file;this.editorText.value=file.content;this.editorText.disabled=false;this.updateEditor();this.tools.get('editor').status.textContent=t("已讀取裝置內容","Device content loaded")+editorEolNote(file);
  });
};
DeviceApp.prototype.closeDocument=async function(){
  if(!this.currentDocument||this.pending.has('editor'))return;const path=this.currentDocument;
  if(this.file.content!==this.editorText.value&&!await ask(t("放棄這個檔案的變更？","Discard changes to this file?"),path,{danger:true,confirm:t("放棄變更","Discard Changes")}))return;
  this.documents.delete(path);this.currentDocument=null;this.file=null;this.editorText.value='';this.editorText.disabled=true;
  const next=this.documents.keys().next().value;if(next)this.switchDocument(next);this.renderTabs();this.updateEditor();
};
DeviceApp.prototype.undoEdit=function(delta){const doc=this.documents?.get(this.currentDocument);if(!doc||this.pending.has('editor'))return;const index=doc.index+delta;if(index<0||index>=doc.history.length)return;doc.index=index;this.editorText.value=doc.history[index];doc.value=this.editorText.value;this.updateEditor();};
DeviceApp.prototype.findText=function(query){if(!query||!this.file)return false;const text=this.editorText.value;let index=text.indexOf(query,this.editorText.selectionEnd);if(index<0)index=text.indexOf(query);if(index<0){toast(t("沒有符合的文字","No matching text"));return false;}this.editorText.focus();this.editorText.setSelectionRange(index,index+query.length);return true;};
DeviceApp.prototype.replaceText=function(query,replacement,all){if(!query||!this.file||this.pending.has('editor'))return;if(all){this.editorText.value=this.editorText.value.split(query).join(replacement);}else{if(this.editorText.value.slice(this.editorText.selectionStart,this.editorText.selectionEnd)!==query&&!this.findText(query))return;this.editorText.setRangeText(replacement,this.editorText.selectionStart,this.editorText.selectionEnd,'end');}this.recordDocument();};
// The same normalization the backend applies to a device path (absolute_path in crates/core/src/target.rs).
function normalizeDevicePath(value){if(typeof value!=='string'||!value.startsWith('/'))return value;const parts=[];for(const part of value.split('/')){if(part===''||part==='.')continue;if(part==='..')parts.pop();else parts.push(part);}return '/'+parts.join('/');}
// Save As over a path open in another tab with unsaved changes replaces that draft; ask first.
function askDiscardOtherTab(path){return ask(t("放棄另一個分頁的未儲存變更？","Discard unsaved changes in the other tab?"),t("{path} 已在另一個分頁開啟，且有尚未儲存的變更；另存後會被取代。","{path} is open in another tab with unsaved changes. Saving over it replaces them.",{path}),{danger:true,confirm:t("放棄變更","Discard Changes")});}
DeviceApp.prototype.saveAs=function(){if(this.offlineRefused())return;return this.task('editor',async(rpc,generation)=>{
  if(!this.file)return false;const content=this.editorText.value,eol=this.file.eol;const typed=await ask(t("另存新檔","Save As"),this.entry.profile.label,{input:this.file.path,confirm:t("儲存","Save")});if(!typed)return false;const path=normalizeDevicePath(typed);
  // The destination may be open in another tab; its unsaved draft and undo history are replaced.
  const draft=path!==this.currentDocument&&this.documents.get(path);
  if(draft&&draft.value!==draft.file.content&&!await askDiscardOtherTab(path))return false;
  let result;const existing=await rpc('stat',path);
  if(existing.exists){if(!await ask(t("覆寫既有檔案？","Overwrite the existing file?"),path,{danger:true,confirm:t("覆寫","Overwrite")}))return false;const original=await rpc('read',path);result=editorFile(await rpc('save',{path,version:original.version,content:editorWire({eol},content)}),eol,generation);}
  else result=editorFile(await rpc('create',{path,content:editorWire({eol},content)}),eol,generation);
  if(generation!==this.entry.generation)return;
  // The backend may resolve the path differently than foreseen here; never replace another tab's draft unasked.
  const other=result.path!==path&&result.path!==this.currentDocument&&this.documents.get(result.path);
  if(other&&other.value!==other.file.content&&!await askDiscardOtherTab(result.path)){this.tools.get('editor').status.textContent=t("已另存至 {path}；另一個分頁的未儲存變更已保留","Saved to {path}; the other tab's unsaved changes were kept",{path:result.path});return;}
  if(generation!==this.entry.generation)return;this.captureDocument();this.documents.set(result.path,editorDocument(result,content));this.currentDocument=result.path;this.file=result;this.editorText.value=content;this.updateEditor();this.tools.get('editor').status.textContent=t("已另存新檔","Saved as a new file");
});};
// Refresh really rereads the current file instead of selecting its existing tab.
DeviceApp.prototype.reloadEditorFile=function(){return this.offlineRefused()||this.task('editor',async(rpc,generation)=>{
  if(!this.file)return false;const path=this.file.path;if(this.file.content!==this.editorText.value&&!await ask(t("放棄目前檔案的變更？","Discard changes to the current file?"),path,{danger:true,confirm:t("重新讀取","Reload")}))return false;
  const file=editorFile(await rpc('read',path),undefined,generation);if(generation!==this.entry.generation)return;this.file=file;this.editorText.value=file.content;this.documents.set(path,editorDocument(file));this.updateEditor();this.tools.get('editor').status.textContent=t("已重新讀取裝置內容","Device content reloaded")+editorEolNote(file);
});};

DeviceApp.prototype.updateSelection=function(){for(const row of this.files.children){const selected=this.selection.has(row.dataset.path);row.classList.toggle('selected',selected);row.setAttribute('aria-selected',String(selected));}this.selectionCount.textContent=t("{count} 已選取","{count} selected",{count:this.selection.size});};
DeviceApp.prototype.buildFilesContextMenu=function(){
  this.files.oncontextmenu=event=>{
    event.preventDefault();const listing=this.listing,row=event.target.closest('[data-path]');const entry=listing?.entries.find(e=>e.path===row?.dataset.path);
    if(entry&&!this.selection.has(entry.path)){this.selection.clear();this.selection.add(entry.path);this.updateSelection();}
    const menu=$('#context-menu');menu.replaceChildren();
    const action=(label,fn)=>menu.append(button(label,()=>{closeMenus();if(this.listing===listing)fn();}));
    if(entry){action(t("開啟","Open"),()=>this.openEntry(entry));action(t("開啟方式…","Open With…"),()=>this.openWith(entry));if(entry.type==='file')action(t("歷史版本…","History…"),()=>this.openHistory(entry.path));action(t("複製","Copy"),()=>this.copyFiles(false));action(t("剪下","Cut"),()=>this.copyFiles(true));if(!localToolsMissing())action(this.entry.profile.type==='local'?t("複製到本機其他位置…","Copy to Another Location on This Mac…"):t("下載至 PC…","Download to This Computer…"),()=>this.downloadFiles());action(t("重新命名…","Rename…"),()=>this.renameFile(entry));action(t("資訊與權限…","Information and Permissions…"),()=>this.fileInfo(entry));action(t("刪除…","Delete…"),()=>this.deleteFiles());}
    action(t("貼上","Paste"),()=>this.pasteFiles());action(t("新增檔案…","New File…"),()=>this.newItem(false));action(t("新增資料夾…","New Folder…"),()=>this.newItem(true));showMenu(menu,event.clientX,event.clientY);
  };
};
DeviceApp.prototype.uploadFolder=function(){if(refuseWithoutLocalTools()||this.offlineRefused())return;return work(t("選擇上傳資料夾…","Choose a folder to upload…"),async()=>{const destination=sessionReference(this),directory=this.currentDirectory();const folder=await api['device-pick-folder']();if(!folder)return;const source=await localSessionReference();await this.transferFiles({source,paths:[folder],destination,directory});});};

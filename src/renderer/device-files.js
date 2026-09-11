'use strict';
// Common file API client. Clipboard and jobs retain source + generation, never focus.
const desktopPrefs = { value: { version: 1, windows: {}, associations: {} }, ready: false, chain: Promise.resolve(), timer: null };
const fileClipboard = { value: null };
const fileJobs = { entries: new Map(), watchers: new Map() };
window.addEventListener('projection-unsupported', event => { ask('此裝置不支援此操作', event.detail, { confirm: '知道了', scope: '功能未實作' }); });
function storeDesktopSettings() {
  if (!desktopPrefs.ready) return;
  clearTimeout(desktopPrefs.timer);
  desktopPrefs.timer = setTimeout(() => { desktopPrefs.chain = desktopPrefs.chain.catch(() => {}).then(() => api['preferences-save'](structuredClone(desktopPrefs.value))); desktopPrefs.chain.catch(error => toast(error.message, true)); }, 200);
}
async function flushDesktopSettings() {
  clearTimeout(desktopPrefs.timer); await desktopPrefs.chain.catch(() => {});
  if (desktopPrefs.ready) await api['preferences-save'](structuredClone(desktopPrefs.value));
}
const registerWindow = windows.register.bind(windows);
windows.register = function(id, ...args) {
  registerWindow(id, ...args); const w = this.windows.get(id), rect = desktopPrefs.value.windows[id];
  if (rect) { w.rect = { x:rect.x,y:rect.y,width:rect.width,height:rect.height }; w.maximized = Boolean(rect.maximized); this.applyRect(id); }
  w.node.addEventListener('pointerup', () => { desktopPrefs.value.windows[id] = { ...w.rect, maximized: w.maximized }; storeDesktopSettings(); });
};
const maximizeWindow = windows.maximize.bind(windows);
windows.maximize = function(id) { maximizeWindow(id); const w = this.windows.get(id); desktopPrefs.value.windows[id] = { ...w.rect, maximized:w.maximized }; storeDesktopSettings(); };
api['preferences-load']().then(value => {
  desktopPrefs.value = value; desktopPrefs.ready = true;
  for (const [id,w] of windows.windows) {
    const rect=value.windows[id]; if (rect) { w.rect={x:rect.x,y:rect.y,width:rect.width,height:rect.height};w.maximized=Boolean(rect.maximized);windows.applyRect(id); }
    w.node.addEventListener('pointerup',()=>{desktopPrefs.value.windows[id]={...w.rect,maximized:w.maximized};storeDesktopSettings();});
  }
}).catch(error=>toast(error.message,true));
function sessionReference(runtime) { return { id:runtime.id,generation:runtime.entry.generation }; }
function fileNameValid(name) { if (!name || name.includes('/') || name.includes('\0') || ['.','..'].includes(name)) throw new Error('名稱不可包含斜線或使用 . / ..'); return name; }
function selectField(options,label) { const input=element('select');input.setAttribute('aria-label',label);for (const [value,text] of options) input.append(new Option(text,value));return input; }
function jobWindow() {
  if (windows.windows.has('transfers')) {windows.open('transfers');return $('#file-jobs');}
  const node=element('section',undefined,'app-window');node.id='view-transfers';node.hidden=true;node.setAttribute('role','dialog');node.setAttribute('aria-label','檔案工作');
  const body=element('div',undefined,'window-content');const list=element('div',undefined,'webapp-list');list.id='file-jobs';body.append(element('div','傳輸與搜尋 · 關閉此視窗不會取消工作','app-toolbar'),list);node.append(body);$('#window-layer').append(node);windows.register('transfers','檔案工作','folder',node);windows.open('transfers');return list;
}
function renderJobs() {
  const list=$('#file-jobs');if(!list)return;list.replaceChildren();
  for(const job of [...fileJobs.entries.values()].reverse()) {
    const row=element('article',undefined,'webapp-row');const info=element('div',undefined,'webapp-info');
    const title=job.kind==='search'?`搜尋 ${job.input.root}`:`${job.input.cut?'移動':'複製'} ${job.input.paths.length} 個項目 → ${job.input.directory}`;
    info.append(element('strong',title),element('small',`${({running:'執行中',completed:'完成',failed:'失敗',cancelled:'已取消'})[job.state]} · ${job.phase||''}`));
    if(job.kind==='transfer') {const progress=element('progress');progress.max=job.total||1;progress.value=job.bytes||0;info.append(progress,element('small',`${bytes(job.bytes||0)} / ${bytes(job.total||0)} · ${job.completedPaths.length} 完成，${job.skippedPaths.length} 略過`));}
    if(job.error)info.append(element('small',job.error));
    const actions=element('div',undefined,'webapp-actions');
    if(job.state==='running')actions.append(button('取消',()=>work('取消工作…',()=>api['device-job-cancel']({id:job.id}))));
    if(['failed','cancelled'].includes(job.state))actions.append(button('重試',()=>work('重試工作…',async()=>{
      const input=structuredClone(job.input);if(job.kind==='transfer')input.paths=input.paths.filter(path=>!job.completedPaths.includes(path));
      if(job.kind==='transfer'&&!input.paths.length)return;
      await startFileJob({kind:job.kind,source:job.source,destination:job.destination,input});
    })));
    row.append(info,actions);list.append(row);
  }
}
function updateFileJob(job) {
  if ((fileJobs.entries.get(job.id)?.revision || 0) > (job.revision || 0)) return;
  fileJobs.entries.set(job.id,job);renderJobs();
  if(job.state!=='running') {const callback=fileJobs.watchers.get(job.id);if(callback){fileJobs.watchers.delete(job.id);callback(job);}}
}
async function startFileJob(request,callback) {
  const result=await api['device-job-start']({apiVersion:1,...request});
  if(callback)fileJobs.watchers.set(result.id,callback);
  for(const job of await api['device-job-list']())updateFileJob(job);
  if(request.kind==='transfer')jobWindow();renderJobs();return result.id;
}
api.subscribe('device-job',updateFileJob);
const jobsButton=button('檔案工作',()=>{jobWindow();api['device-job-list']().then(jobs=>jobs.forEach(updateFileJob));},'profile');$('#profiles').parentElement.append(jobsButton);
DeviceApp.prototype.buildFiles=function(body) {
  this.selection=new Set();this.selectionAnchor=null;this.searchJob=null;this.searchEpoch=0;
  const bar=element('form',undefined,'pathbar');this.path=element('input');this.path.setAttribute('aria-label','裝置目錄');this.path.value=this.entry.info?.home||'/';
  bar.append(button('↑',()=>this.loadFiles(parent(this.path.value))),this.path,button('前往',()=>this.loadFiles(this.path.value)),button('↻',()=>this.loadFiles(this.path.value)));
  bar.onsubmit=event=>{event.preventDefault();this.loadFiles(this.path.value);};
  const actions=element('div',undefined,'app-toolbar file-tools');
  const local=this.entry.profile.type==='local';
  actions.append(button('家目錄',()=>this.loadFiles(this.entry.info?.home||'/')),button('桌面',()=>this.loadFiles(join(this.entry.info?.home||'/','Desktop'))));
  actions.append(button('新增 ▾',event=>deviceMenu(event,[['新增檔案…',()=>this.newItem(false)],['新增資料夾…',()=>this.newItem(true)]])));
  actions.append(button(local?'從本機其他位置加入 ▾':'從 PC 傳入此裝置 ▾',event=>deviceMenu(event,[['選擇檔案…',()=>this.uploadFiles()],['選擇資料夾…',()=>this.uploadFolder()]])));
  actions.append(button('檔案工作',()=>jobWindow()));
  const filters=element('div',undefined,'list-toolbar');this.filter=element('input');this.filter.placeholder='篩選目前列表…';this.filter.setAttribute('aria-label','篩選檔名');
  this.hiddenFiles=element('input');this.hiddenFiles.type='checkbox';const hidden=element('label');hidden.append(this.hiddenFiles,document.createTextNode(' 顯示隱藏檔'));
  this.sortFiles=selectField([['name','名稱'],['type','類型'],['size','大小'],['modified','修改時間']],'排序');this.selectionCount=element('span','','muted');
  filters.append(this.filter,hidden,this.sortFiles,button('全選',()=>{this.visibleEntries.forEach(entry=>this.selection.add(entry.path));this.renderFiles();}),this.selectionCount);
  this.filter.oninput=()=>this.renderFiles();this.hiddenFiles.onchange=()=>this.renderFiles();this.sortFiles.onchange=()=>this.enrichAndRender();
  const search=element('form',undefined,'pathbar');this.searchQuery=element('input');this.searchQuery.placeholder='在此資料夾搜尋…';this.searchQuery.setAttribute('aria-label','搜尋文字');
  this.searchMode=selectField([['name','檔名'],['content','檔案內容']],'搜尋模式');this.recursive=element('input');this.recursive.type='checkbox';this.recursive.checked=true;const recursiveLabel=element('label');recursiveLabel.append(this.recursive,document.createTextNode(' 含子資料夾'));
  const searchButton=element('button','搜尋');searchButton.type='submit';search.append(this.searchQuery,this.searchMode,recursiveLabel,searchButton,button('取消搜尋',()=>{if(this.searchJob)api['device-job-cancel']({id:this.searchJob});}));
  search.onsubmit=event=>{event.preventDefault();this.searchFiles();};
  this.searchScope=element('div','搜尋僅限這個 session 的目前資料夾。','fetch-time');
  this.files=element('div','連線後即可瀏覽檔案。','file-list device-files');this.files.tabIndex=0;this.files.setAttribute('role','listbox');this.files.setAttribute('aria-multiselectable','true');
  this.files.onkeydown=event=>{if(event.target.matches('input,textarea,select'))return;const key=event.key.toLowerCase();if(event.metaKey||event.ctrlKey){if(['a','c','x','v'].includes(key)){event.preventDefault();event.stopPropagation();if(key==='a'){this.visibleEntries.forEach(entry=>this.selection.add(entry.path));this.renderFiles();}else if(key==='v')this.pasteFiles();else this.copyFiles(key==='x');}}else if(key==='delete'||key==='backspace'){event.preventDefault();this.deleteFiles();}};
  filters.hidden=true;search.hidden=true;
  const searchToggle=button('搜尋與篩選',()=>{filters.hidden=!filters.hidden;search.hidden=filters.hidden;searchToggle.setAttribute('aria-expanded',String(!search.hidden));if(!search.hidden)this.searchQuery.focus();});searchToggle.setAttribute('aria-expanded','false');actions.append(searchToggle);
  body.append(bar,actions,filters,search,this.searchScope,this.files);
};
DeviceApp.prototype.loadFiles=async function(path) {
  if(!this.online||!this.files)return;
  if(this.searchJob)api['device-job-cancel']({id:this.searchJob}).catch(()=>{});this.searchJob=null;this.searchEpoch++;
  const generation=this.entry.generation,sequence=++this.listSequence;
  this.tools.get('files').status.textContent='正在讀取…';
  try{const listing=await this.rpc('list',path,generation);if(generation!==this.entry.generation||sequence!==this.listSequence)return;
    this.listing=listing;this.path.value=listing.path;this.selection.clear();this.searchScope.textContent=`${deviceLocation(this.entry.profile).kind} · ${listing.path}`;await this.enrichAndRender();
  }catch(error){if(sequence===this.listSequence)this.tools.get('files').status.textContent=error.message;}
};
DeviceApp.prototype.enrichAndRender=async function(){
  const listing=this.listing,generation=this.entry.generation;if(!listing)return;
  if(['size','modified'].includes(this.sortFiles.value)) {
    this.tools.get('files').status.textContent='讀取檔案資訊…';
    for(const entry of listing.entries){if(this.listing!==listing||this.entry.generation!==generation)return;if(entry.size===undefined){try{Object.assign(entry,await this.rpc('stat',entry.path,generation));}catch(error){this.tools.get('files').status.textContent=error.message;break;}}}
  }if(this.listing===listing)this.renderFiles();
};
DeviceApp.prototype.renderFiles=function(){
  if(!this.listing)return;this.files.replaceChildren();const query=this.filter.value.toLocaleLowerCase(),sort=this.sortFiles.value;
  this.visibleEntries=this.listing.entries.filter(entry=>(this.hiddenFiles.checked||!entry.hidden)&&`${entry.name} ${entry.relative||''}`.toLocaleLowerCase().includes(query)).sort((a,b)=>sort==='size'||sort==='modified'?Number(b[sort]||0)-Number(a[sort]||0):(sort==='type'?a.type.localeCompare(b.type):0)||a.name.localeCompare(b.name));
  for(const [index,entry] of this.visibleEntries.entries()){
    const row=element('div',undefined,'device-file-row');row.dataset.path=entry.path;row.setAttribute('role','option');row.setAttribute('aria-selected',String(this.selection.has(entry.path)));row.classList.toggle('selected',this.selection.has(entry.path));
    const label=button('',event=>{if(event.shiftKey&&this.selectionAnchor!==null){const start=Math.min(index,this.selectionAnchor),end=Math.max(index,this.selectionAnchor);for(let i=start;i<=end;i++)this.selection.add(this.visibleEntries[i].path);}else if(event.metaKey||event.ctrlKey){this.selection.has(entry.path)?this.selection.delete(entry.path):this.selection.add(entry.path);}else{this.selection.clear();this.selection.add(entry.path);}this.selectionAnchor=index;this.updateSelection();},'device-file-name');
    const artwork=element('i');drawFileIcon(artwork,entry);label.append(artwork,element('span',entry.relative||entry.name,'file-label-text'));
    label.ondblclick=()=>this.openEntry(entry);label.onkeydown=event=>{if(event.key==='Enter')this.openEntry(entry);};
    // Preserve native double-click: selection updates classes, not the click target.
    label.onclick=null; label.addEventListener('mousedown',event=>{if(event.detail>1)event.preventDefault();});
    row.append(label);if(entry.size!==undefined)row.append(element('small',bytes(entry.size)));
    this.files.append(row);
  }
  if(!this.visibleEntries.length)this.files.append(element('p','沒有符合的項目。'));
  this.selectionCount.textContent=`${this.selection.size} 已選取`;
  this.tools.get('files').status.textContent=`${this.visibleEntries.length} 個項目 · ${date(this.listing.fetchedAt)}${this.listing.truncated?' · 結果達上限':''}${this.listing.warning?` · ${this.listing.warning}`:''}`;
};
// Only a successfully loaded listing commits an operation's directory.
DeviceApp.prototype.currentDirectory=function(){
  if(!this.listing?.path)throw new Error('請先開啟目的資料夾，再執行檔案操作。');
  return this.listing.path;
};
DeviceApp.prototype.newItem=function(directory){return this.task('files',async rpc=>{const root=this.currentDirectory();const name=await ask(directory?'新增資料夾':'新增檔案',`${this.entry.profile.label} · ${root}`,{input:'',confirm:'建立'});if(name===null)return;const path=join(root,fileNameValid(name));await rpc(directory?'mkdir':'create',directory?path:{path,content:''});await this.loadFiles(root);if(!directory)await this.openEntry({path,name,type:'file'},'editor');});};
DeviceApp.prototype.copyFiles=function(cut){if(!this.selection.size)return toast('先選取檔案或資料夾');fileClipboard.value={source:sessionReference(this),paths:[...this.selection],cut};toast(`${cut?'已剪下':'已複製'} ${this.selection.size} 個項目`);};
DeviceApp.prototype.pasteFiles=function(){return work('貼上檔案…',async()=>{const clip=fileClipboard.value;if(!clip)return toast('檔案剪貼簿是空的');await this.transferFiles(clip.source,clip.paths,clip.cut);});};
DeviceApp.prototype.transferFiles=async function(source,paths,cut=false,destination=sessionReference(this),directory=this.currentDirectory()){
  const conflict=await chooseFileOption('同名項目的處理方式',[['rename','保留兩份（自動改名）'],['skip','略過同名項目'],['overwrite','覆寫同名一般檔案']], `目的地：${deviceApps.entries.find(entry=>entry.profile.id===destination.id)?.profile.label||destination.id} · ${directory}\n資料夾不會被覆寫；取消或失敗時，已完成的檔案會保留。`);if(!conflict)return;
  await startFileJob({kind:'transfer',source,destination,input:{paths,directory,conflict,cut}},job=>{this.loadFiles(this.currentDirectory());if(cut&&job.state==='completed')fileClipboard.value=null;});
};
DeviceApp.prototype.uploadFiles=function(){return work('選擇上傳檔案…',async()=>{const destination=sessionReference(this),directory=this.currentDirectory();const paths=await api['device-pick-files']();if(!paths.length)return;const local=await api['device-connect']({type:'local'});await this.transferFiles({id:local.profile.id,generation:local.generation},paths,false,destination,directory);});};
DeviceApp.prototype.downloadFiles=function(){return work('下載檔案…',async()=>{if(!this.selection.size)return toast('先選取檔案或資料夾');const source=sessionReference(this),paths=[...this.selection];const directory=await api['device-pick-folder']();if(!directory)return;const local=await api['device-connect']({type:'local'});await this.transferFiles(source,paths,false,{id:local.profile.id,generation:local.generation},directory);});};
DeviceApp.prototype.deleteFiles=function(){return this.task('files',async rpc=>{const entries=this.listing.entries.filter(entry=>this.selection.has(entry.path));if(!entries.length)return;if(!await ask(`刪除 ${entries.length} 個項目？`,`${this.entry.profile.label}\n${entries.map(e=>e.path).join('\n')}\n資料夾只刪除空目錄。`,{danger:true,confirm:'刪除'}))return;let removed=0;try{for(const entry of entries){const info=await rpc('stat',entry.path);await rpc('remove',{path:entry.path,directory:info.type==='directory'});removed++;}}finally{await this.loadFiles(this.currentDirectory());toast(`已刪除 ${removed} 個項目`);}});};
DeviceApp.prototype.renameFile=function(entry){return this.task('files',async rpc=>{const name=await ask('重新命名',`${this.entry.profile.label} · ${entry.path}`,{input:entry.name});if(!name||name===entry.name)return;await rpc('rename',{from:entry.path,to:join(parent(entry.path),fileNameValid(name))});await this.loadFiles(this.currentDirectory());});};
DeviceApp.prototype.searchFiles=function(){return work('搜尋目前資料夾…',async()=>{
  const source=sessionReference(this),root=this.currentDirectory(),epoch=++this.searchEpoch;if(this.searchJob)await api['device-job-cancel']({id:this.searchJob});
  this.searchScope.textContent=`搜尋中：${this.entry.profile.label} · ${root}`;
  this.searchJob=await startFileJob({kind:'search',source,input:{root,query:this.searchQuery.value,mode:this.searchMode.value,recursive:this.recursive.checked}},job=>{
    if(this.searchEpoch!==epoch||this.entry.generation!==source.generation)return;this.searchJob=null;
    if(job.state==='completed'){this.listing=job.result;this.selection.clear();this.searchScope.textContent=`搜尋結果資料夾：${this.entry.profile.label} · ${root}`;this.renderFiles();}else this.tools.get('files').status.textContent=job.error;
  });
});};
async function chooseFileOption(title,options,detail=''){
  const dialog=element('dialog');const form=element('form');const select=selectField(options,title);const confirm=element('button','確認','primary');confirm.type='submit';form.append(element('h2',title),element('p',detail,'muted'),select,button('取消',()=>{dialog.close();}),confirm);dialog.append(form);document.body.append(dialog);
  return new Promise(resolve=>{let value=null;form.onsubmit=event=>{event.preventDefault();value=select.value;dialog.close();};dialog.onclose=()=>{dialog.remove();resolve(value);};dialog.showModal();});
}
DeviceApp.prototype.fileInfo=function(entry){return this.task('files',async rpc=>{
  const info=await rpc('stat',entry.path);const mode=await ask('檔案資訊與權限',`${entry.path}\n類型：${info.type} · ${bytes(info.size)}\n修改：${new Date(Number(info.modified)*1000).toLocaleString()}\nUID：${info.uid} · GID：${info.gid}${info.link?`\n連結：${info.link}`:''}\n權限（八進位，例如 644 / 755）：`,{input:info.mode,confirm:'套用權限'});
  if(mode===null||mode===info.mode)return;await rpc('chmod',{path:entry.path,mode,signature:info.signature});toast('權限已更新');
});};
DeviceApp.prototype.openWith=async function(entry){
  const choice=await chooseFileOption('開啟方式',[['editor','文字編輯器'],['download','下載至 PC'],['launcher','程式啟動器（先檢查再執行）'],['terminal','終端機（帶入指令，按 Enter 執行）']],entry.path);if(!choice)return;
  const ext=entry.name.includes('.')?entry.name.split('.').pop().toLowerCase():'(none)';
  if(await ask('設為預設開啟方式？',`副檔名：${ext}`,{confirm:'設為預設'})){desktopPrefs.value.associations[ext]=choice;storeDesktopSettings();}
  return this.openEntry(entry,choice);
};

// Multiple documents share one editor window, with independent text/history/version.
const baseBuildEditor=DeviceApp.prototype.buildEditor;
DeviceApp.prototype.buildEditor=function(body){
  this.documents=new Map();this.currentDocument=null;this.restoringDocument=false;
  baseBuildEditor.call(this,body);
  this.tabs=element('div',undefined,'app-toolbar editor-tabs');body.insertBefore(this.tabs,this.editorPath);
  const actions=element('div',undefined,'app-toolbar file-tools');
  actions.append(button('另存新檔',()=>this.saveAs()),button('復原',()=>this.undoEdit(-1)),button('重做',()=>this.undoEdit(1)),button('關閉此檔',()=>this.closeDocument()));
  const find=element('input');find.placeholder='搜尋文字';find.setAttribute('aria-label','搜尋編輯內容');const replacement=element('input');replacement.placeholder='取代文字';replacement.setAttribute('aria-label','取代文字');
  actions.append(find,replacement,button('下一個',()=>this.findText(find.value)),button('取代',()=>this.replaceText(find.value,replacement.value,false)),button('全部取代',()=>this.replaceText(find.value,replacement.value,true)));
  body.insertBefore(actions,this.editorText);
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
  if(this.pending.has('editor'))return toast('正在處理編輯器操作');this.captureDocument();const doc=this.documents.get(path);if(!doc)return;
  this.currentDocument=path;this.file=doc.file;this.editorText.value=doc.value;this.editorText.disabled=false;this.renderTabs();this.updateEditor();
};
DeviceApp.prototype.renderTabs=function(){if(!this.tabs)return;this.tabs.replaceChildren();for(const [path,doc] of this.documents){const title=`${path.split('/').pop()}${doc.value!==doc.file.content?' •':''}`;const b=button(title,()=>this.switchDocument(path),path===this.currentDocument?'primary':'');b.title=path;this.tabs.append(b);}};
DeviceApp.prototype.dirty=function(){
  if(this.file&&this.editorText&&this.file.content!==this.editorText.value)return true;
  return Boolean(this.documents&&[...this.documents].some(([path,doc])=>path!==this.currentDocument&&doc.value!==doc.file.content));
};
const baseUpdateEditor=DeviceApp.prototype.updateEditor;
DeviceApp.prototype.updateEditor=function(){
  baseUpdateEditor.call(this);if(!this.editorText)return;
  this.save.disabled=!this.online||!this.entry.info?.writable||!this.file||this.file.content===this.editorText.value||this.pending.has('editor');
  this.captureDocument();this.renderTabs();
};
DeviceApp.prototype.discardDocuments=function(){if(!this.documents)return;for(const doc of this.documents.values()){doc.value=doc.file.content;doc.history=[doc.value];doc.index=0;}if(this.file)this.editorText.value=this.file.content;};
DeviceApp.prototype.openEntry=function(entry,override){
  if(entry.type==='directory')return this.loadFiles(entry.path);
  const ext=(entry.name||entry.path.split('/').pop()).includes('.')?(entry.name||entry.path).split('.').pop().toLowerCase():'(none)';
  const choice=override||desktopPrefs.value.associations[ext]||'editor';
  if(choice==='download'){this.selection=new Set([entry.path]);return this.downloadFiles();}
  if(choice==='terminal'){this.open('terminal');return this.task('terminal',async rpc=>{await rpc('terminal-open');await rpc('terminal-write',`'${entry.path.replaceAll("'","'\\''")}'`);this.term.focus();});}
  if(choice==='launcher'){this.open('launcher');this.commandCwd.value=parent(entry.path);this.commandInput.value=`'${entry.path.replaceAll("'","'\\''")}'`;return;}
  this.open('editor');
  if(this.documents.has(entry.path)){this.switchDocument(entry.path);return Promise.resolve();}
  return this.task('editor',async(rpc,generation)=>{
    if(entry.type==='unknown'){const info=await rpc('stat',entry.path);if(info.type==='directory'){await this.loadFiles(entry.path);this.open('files');return;}}
    const file=await rpc('read',entry.path);if(generation!==this.entry.generation)return;
    this.captureDocument();this.documents.set(file.path,{file,value:file.content,history:[file.content],index:0});this.currentDocument=file.path;this.file=file;this.editorText.value=file.content;this.editorText.disabled=false;this.updateEditor();this.tools.get('editor').status.textContent='已讀取裝置內容';
  });
};
DeviceApp.prototype.closeDocument=async function(){
  if(!this.currentDocument||this.pending.has('editor'))return;const path=this.currentDocument;
  if(this.file.content!==this.editorText.value&&!await ask('放棄這個檔案的變更？',path,{danger:true,confirm:'放棄變更'}))return;
  this.documents.delete(path);this.currentDocument=null;this.file=null;this.editorText.value='';this.editorText.disabled=true;
  const next=this.documents.keys().next().value;if(next)this.switchDocument(next);this.renderTabs();this.updateEditor();
};
DeviceApp.prototype.undoEdit=function(delta){const doc=this.documents?.get(this.currentDocument);if(!doc||this.pending.has('editor'))return;const index=doc.index+delta;if(index<0||index>=doc.history.length)return;doc.index=index;this.editorText.value=doc.history[index];doc.value=this.editorText.value;this.updateEditor();};
DeviceApp.prototype.findText=function(query){if(!query||!this.file)return false;const text=this.editorText.value;let index=text.indexOf(query,this.editorText.selectionEnd);if(index<0)index=text.indexOf(query);if(index<0){toast('沒有符合的文字');return false;}this.editorText.focus();this.editorText.setSelectionRange(index,index+query.length);return true;};
DeviceApp.prototype.replaceText=function(query,replacement,all){if(!query||!this.file||this.pending.has('editor'))return;if(all){this.editorText.value=this.editorText.value.split(query).join(replacement);}else{if(this.editorText.value.slice(this.editorText.selectionStart,this.editorText.selectionEnd)!==query&&!this.findText(query))return;this.editorText.setRangeText(replacement,this.editorText.selectionStart,this.editorText.selectionEnd,'end');}this.recordDocument();};
DeviceApp.prototype.saveAs=function(){return this.task('editor',async(rpc,generation)=>{
  if(!this.file)return;const content=this.editorText.value;const path=await ask('另存新檔',this.entry.profile.label,{input:this.file.path,confirm:'儲存'});if(!path)return;
  let result;const existing=await rpc('stat',path);
  if(existing.exists){if(!await ask('覆寫既有檔案？',path,{danger:true,confirm:'覆寫'}))return;const original=await rpc('read',path);result=await rpc('save',{path,version:original.version,content});}
  else result=await rpc('create',{path,content});
  if(generation!==this.entry.generation)return;this.captureDocument();this.documents.set(result.path,{file:result,value:content,history:[content],index:0});this.currentDocument=result.path;this.file=result;this.editorText.value=content;this.updateEditor();this.tools.get('editor').status.textContent='已另存新檔';
});};
// Refresh really rereads the current file instead of selecting its existing tab.
const buildEditorWithTabs=DeviceApp.prototype.buildEditor;
DeviceApp.prototype.buildEditor=function(body){buildEditorWithTabs.call(this,body);const reload=[...body.querySelectorAll('button')].find(b=>b.textContent==='重新讀取');reload.replaceWith(button('重新讀取',()=>this.task('editor',async(rpc,generation)=>{
  if(!this.file)return;const path=this.file.path;if(this.file.content!==this.editorText.value&&!await ask('放棄目前檔案的變更？',path,{danger:true,confirm:'重新讀取'}))return;
  const file=await rpc('read',path);if(generation!==this.entry.generation)return;this.file=file;this.editorText.value=file.content;this.documents.set(path,{file,value:file.content,history:[file.content],index:0});this.updateEditor();
})));};

DeviceApp.prototype.updateSelection=function(){for(const row of this.files.children){const selected=this.selection.has(row.dataset.path);row.classList.toggle('selected',selected);row.setAttribute('aria-selected',String(selected));}this.selectionCount.textContent=`${this.selection.size} 已選取`;};
const buildFilesWithTools=DeviceApp.prototype.buildFiles;
DeviceApp.prototype.buildFiles=function(body){
  buildFilesWithTools.call(this,body);
  this.files.oncontextmenu=event=>{
    event.preventDefault();const row=event.target.closest('[data-path]');const entry=this.listing?.entries.find(e=>e.path===row?.dataset.path);
    if(entry&&!this.selection.has(entry.path)){this.selection.clear();this.selection.add(entry.path);this.updateSelection();}
    const menu=$('#context-menu');menu.replaceChildren();
    const action=(label,fn)=>menu.append(button(label,()=>{closeMenus();fn();}));
    if(entry){action('開啟',()=>this.openEntry(entry));action('開啟方式…',()=>this.openWith(entry));action('複製',()=>this.copyFiles(false));action('剪下',()=>this.copyFiles(true));action(this.entry.profile.type==='local'?'複製到本機其他位置…':'下載至 PC…',()=>this.downloadFiles());action('重新命名…',()=>this.renameFile(entry));action('資訊與權限…',()=>this.fileInfo(entry));action('刪除…',()=>this.deleteFiles());}
    action('貼上',()=>this.pasteFiles());action('新增檔案…',()=>this.newItem(false));action('新增資料夾…',()=>this.newItem(true));showMenu(menu,event.clientX,event.clientY);
  };
};
DeviceApp.prototype.uploadFolder=function(){return work('選擇上傳資料夾…',async()=>{const destination=sessionReference(this),directory=this.currentDirectory();const folder=await api['device-pick-folder']();if(!folder)return;const local=await api['device-connect']({type:'local'});await this.transferFiles({id:local.profile.id,generation:local.generation},[folder],false,destination,directory);});};

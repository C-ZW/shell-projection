const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const source = fs.readFileSync('src/renderer/i18n.js','utf8');
function context(language) {
  const storage = new Map(language ? [['projection.language',language]] : []);
  const text = {nodeValue:'  桌面  ',parentElement:{closest:()=>false}};
  const content = {nodeValue:'桌面',parentElement:{closest:()=>true}};
  const attributes = {'aria-label':'系統選單',placeholder:'中文檔案.txt'};
  const document = {documentElement:{},body:{querySelectorAll:()=>[{getAttribute:key=>attributes[key],setAttribute:(key,value)=>attributes[key]=value}]},createTreeWalker:()=>{
    let index=-1;const nodes=[text,content];return {nextNode(){return ++index<nodes.length;},get currentNode(){return nodes[index];}};
  }};
  const ctx = vm.createContext({document,NodeFilter:{SHOW_TEXT:4},localStorage:{getItem:key=>storage.get(key),setItem:(key,value)=>storage.set(key,value)}});
  vm.runInContext(source,ctx);
  return {ctx,storage,text,content,attributes,document};
}
for (const language of ['zh-TW','en']) {
  const {ctx,text,content,attributes,document}=context(language);
  assert.equal(vm.runInContext("t('檔案 {path}', 'File {path}', {path:'中文檔案$&.txt'})",ctx),language==='en'?'File 中文檔案$&.txt':'檔案 中文檔案$&.txt');
  assert.equal(document.documentElement.lang,language);
  assert.equal(text.nodeValue,language==='en'?'  Desktop  ':'  桌面  ');
  assert.equal(content.nodeValue,'桌面'); // Code/file-content containers are untouched.
  assert.equal(attributes.placeholder,'中文檔案.txt');
  assert.equal(attributes['aria-label'],language==='en'?'System menu':'系統選單');
}
assert.equal(vm.runInContext('uiLocale()',context('unsupported').ctx),'zh-TW');
const {ctx}=context('en');
const html=fs.readFileSync('src/renderer/index.html','utf8');
const staticLabels=[...html.matchAll(/>([^<>]+)</g)].map(match=>match[1].trim());
for(const match of html.matchAll(/(?:aria-label|title|placeholder)="([^"]+)"/g))staticLabels.push(match[1]);
for(const label of staticLabels.filter(label=>/[\u3400-\u9fff]/.test(label)&&label!=='繁體中文')) {
  assert.equal(vm.runInContext(`Object.hasOwn(staticEnglish, ${JSON.stringify(label)})`,ctx),true,`Untranslated static UI: ${label}`);
}
// The table only translates index.html; an entry it does not use is left over from removed markup.
for(const key of vm.runInContext('Object.keys(staticEnglish)',ctx))assert(staticLabels.includes(key),`staticEnglish entry not used by index.html: ${key}`);
async function bridgeAdmission() {
  const calls=[];let initializationFailures=1, releaseWrite;
  const ctx=vm.createContext({uiLocale:()=> 'en',t:(_zh,en)=>en,localizeError:message=>message,
    window:{__TAURI__:{core:{invoke:async(_request,{command})=>{
      calls.push(command);
      if(command==='language-set' && initializationFailures-->0)throw new Error('transient menu failure');
      if(command==='device-request')await new Promise(resolve=>{releaseWrite=resolve;});
      return command;
    }},event:{listen:async()=>()=>{}}},dispatchEvent(){}},CustomEvent:class{}});
  vm.runInContext(fs.readFileSync('src/renderer/bridge.js','utf8'),ctx);
  await new Promise(resolve=>setImmediate(resolve));
  const api=ctx.window.projection;
  assert.equal(await api['device-list'](),'device-list');
  assert.equal(calls.filter(command=>command==='language-set').length,2,'Failed startup locale can be retried');
  // A device write admitted before the switch, as DeviceApp.rpc sends it.
  const writing=api['device-request']({apiVersion:1,session:{id:'profile-a',generation:1},operation:'files.write',input:{path:'/tmp/a',version:'v',content:'x'}});
  assert.equal(api.beginLanguageChange(),false,'Queued requests block language changes before native invocation');
  await new Promise(resolve=>setImmediate(resolve));releaseWrite();await writing;
  assert.equal(api.beginLanguageChange(),true);
  for(const command of ['device-request','device-connect','device-disconnect','history-write','html-write','custom-read']) {
    const before=calls.length;await assert.rejects(api[command]({}),/Changing language/);assert.equal(calls.length,before,'Paused requests never reach native');
  }
  assert.equal(await api['preferences-save']({}),'preferences-save','Required settings flush remains allowed');
  assert.equal(await api['device-dirty']({}),'device-dirty');
  assert.equal(api.pendingRequests(),0);
  api.endLanguageChange();assert.equal(await api['device-list'](),'device-list','Failed or cancelled switches can resume');
  initializationFailures=1;vm.runInContext('languageReady=null',ctx);
  await assert.rejects(api['device-list'](),/transient menu failure/);
  await api['language-set']({language:'zh-TW'});
  const localeCalls=calls.filter(command=>command==='language-set').length;
  await api['preferences-save']({});
  assert.equal(calls.filter(command=>command==='language-set').length,localeCalls,'A successful explicit switch never reinitializes the old locale');
}
async function switching(overrides={}) {
  const setup=context('zh-TW'), control={value:'en',disabled:false,addEventListener(){}};
  Object.assign(setup.ctx,{
    $:()=>control,window:{customDraftDirty:false,location:{reload(){setup.reloaded=true;}}},
    state:{busy:0},deviceApps:{runtimes:new Map()},customApps:{busy:false,runtimes:new Map()},
    htmlApps:{opening:new Map(),running:new Map()},webApps:{saving:false},externalCopies:{busy:new Set()},
    toast:message=>{setup.message=message;},ask:async()=>true,
    flushCustomPreferences:async()=>{},flushDevicePreferences:async()=>{},
    api:{'language-set':async()=>{}},localizeError:message=>message,...overrides
  });
  Object.assign(setup.ctx.api, {beginLanguageChange:()=>{setup.paused=true;return true;},endLanguageChange:()=>{setup.paused=false;},pendingRequests:()=>0}, overrides.admission || {});
  vm.runInContext(fs.readFileSync('src/renderer/language-settings.js','utf8'),setup.ctx);
  setup.result=await vm.runInContext("changeInterfaceLanguage('en')",setup.ctx);
  return setup;
}
(async()=>{
  // Unsaved text or a running operation in any device window, a busy desktop or a pending HTML App call blocks the switch.
  const deviceRuntime=(overrides,others=[])=>new Map([...others,['profile-a',{dirty:()=>false,pending:new Set(),...overrides}]]);
  const cleanRuntime=['profile-b',{dirty:()=>false,pending:new Set()}];
  for(const overrides of [{deviceApps:{runtimes:deviceRuntime({dirty:()=>true})}},{deviceApps:{runtimes:deviceRuntime({dirty:()=>true},[cleanRuntime])}},{deviceApps:{runtimes:deviceRuntime({pending:new Set(['editor'])})}},{state:{busy:1}},{htmlApps:{opening:new Map(),running:new Map([['app',{pending:1}]])}}]){
    const result=await switching(overrides);assert.equal(result.result,false);assert.equal(result.storage.get('projection.language'),'zh-TW');assert(!result.reloaded);
  }
  for(const overrides of [{ask:async()=>false},{flushDevicePreferences:async()=>{throw new Error('disk full');}},{api:{'language-set':async()=>{throw new Error('native failure');}}}]){
    const result=await switching(overrides);assert.equal(result.result,false);assert.equal(result.storage.get('projection.language'),'zh-TW');assert(!result.reloaded);
  }
  const refused=await switching({admission:{beginLanguageChange:()=>false}});assert.equal(refused.result,false);assert(!refused.reloaded);
  const changingState={busy:0};
  const raced=await switching({state:changingState,flushDevicePreferences:async()=>{changingState.busy=1;}});
  assert.equal(raced.result,false);assert(!raced.reloaded);assert.equal(raced.paused,false);assert.equal(raced.document.body.inert,false);
  await bridgeAdmission();
  const result=await switching();assert.equal(result.result,true);assert.equal(result.storage.get('projection.language'),'en');assert.equal(result.reloaded,true);assert.equal(result.document.body.inert,true);assert.equal(result.paused,true);
  console.log('i18n passed: both locales, static UI coverage, data preservation, persistence, busy/dirty guards and failure recovery');
})().catch(error=>{console.error(error);process.exitCode=1;});

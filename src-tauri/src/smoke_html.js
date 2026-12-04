window.htmlSmoke = async restore => {
  const wait = async (fn, label) => { const end = Date.now()+20000; while(Date.now()<end) { if(await fn()) return; await new Promise(r=>setTimeout(r,50)); } throw new Error(`HTML App: ${label}`); };
  const check = (ok, label) => { if(!ok) throw new Error(`HTML App: ${label}`); };
  await wait(()=>typeof openHtmlApp==='function','runtime loaded');
  const api=window.projection;
  let saved;
  if(restore) {
    saved=(await htmlCatalog('app_list')).find(a=>a.name==='HTML smoke');
    check(saved,'persisted catalog');
    saved=await htmlCatalog('app_get',{id:saved.id});
    let offline=false; try{await api['html-session']({id:saved.id,revision:saved.revision,alias:'near'});}catch(e){offline=e.code==='STALE_SESSION';}
    check(offline,'restart does not connect default machine');
  } else {
    saved=await htmlCatalog('app_install',{definition:{name:'HTML smoke',targets:{near:'Near'},html:'<h1 id="value">Waiting</h1>',css:'h1{color:rgb(12, 34, 56)}',javascript:`(async()=>{try{let isolated=false;try{parent.document.body}catch{isolated=true}const s=await shellProjection.session('near');const info=await shellProjection.read(s,'system.info',null);const path=${JSON.stringify(window.__smokeRoot+'/html-bridge.txt')};const file=await shellProjection.read(s,'files.read',path);await shellProjection.write(s,'files.write',{path,version:file.version,content:file.content+'.'});let conflict=false;try{await shellProjection.write(s,'files.write',{path,version:file.version,content:'wrong'})}catch(e){conflict=e.code==='CONFLICT'}const verified=await shellProjection.read(s,'files.read',path);document.getElementById('value').textContent=info.hostname;parent.postMessage({htmlSmoke:true,isolated,native:!window.__TAURI__,color:getComputedStyle(document.querySelector('h1')).color,hostname:info.hostname,written:verified.content===file.content+'.',conflict},'*')}catch(e){parent.postMessage({htmlSmoke:true,error:e.message},'*')}})();`}});
    // An imported App arrives unbound (the file cannot choose devices); binding is the user's own step.
    check(Object.keys(saved.bindings).length===0,'imported App is unbound');
    saved=await htmlCatalog('app_update',{...saved,bindings:{near:{type:'local'}}});
  }
  const local=await api['device-connect']({type:'local'});
  if(!restore)await api['device-request']({apiVersion:1,session:{id:local.profile.id,generation:local.generation},operation:'files.create',input:{path:window.__smokeRoot+'/html-bridge.txt',content:'seed'}});
  let evidence;
  const listener=e=>{if(e.data?.htmlSmoke)evidence=e.data;};addEventListener('message',listener);
  const [runtime, concurrentRuntime]=await Promise.all([openHtmlApp(saved.id),openHtmlApp(saved.id)]);
  check(runtime===concurrentRuntime,'concurrent opens share one runtime');
  const dockNode=document.querySelector(`#window-dock [data-view="html-${saved.id}"]`);dockNode.focus();windows.setTitle(`html-${saved.id}`,'HTML smoke updated title');
  check(document.querySelector(`#window-dock [data-view="html-${saved.id}"]`)===dockNode&&document.activeElement===dockNode&&dockNode.textContent.includes('HTML smoke updated title'),'Dock title changes preserve focused node');windows.setTitle(`html-${saved.id}`,saved.definition.name);
  check(document.querySelector(`#window-dock [data-view="html-${saved.id}"]`)&&!document.querySelector('.dock').hidden,'open HTML App enters Dock');
  check(document.querySelectorAll(`#view-html-${saved.id}`).length===1,'concurrent opens create one window');
  await wait(()=>evidence,'script executed');removeEventListener('message',listener);
  check(!evidence.error&&evidence.isolated&&evidence.native,'isolated bridge read');
  check(evidence.written&&evidence.conflict,'bridge write/readback and conflict protection');
  check(evidence.color==='rgb(12, 34, 56)'&&evidence.hostname===local.info.hostname,'HTML/CSS and real local information');
  let wrong=false;try{await api['html-read']({id:saved.id,revision:saved.revision,session:{id:'wrong',generation:local.generation},operation:'system.info',input:null});}catch{wrong=true;}check(wrong,'unbound target refused');
  let source=false;try{await api['html-read']({id:saved.id,revision:saved.revision,session:{id:local.profile.id,generation:local.generation},operation:'files.create',input:{path:'/tmp/must-not-create'}});}catch(e){source=e.code==='UNSUPPORTED_OPERATION';}check(source,'source separation');
  const catalog=await api['html-operations']({id:saved.id,revision:saved.revision,session:{id:local.profile.id,generation:local.generation}});
  check(catalog.operations.filter(o=>o.descriptor.source==='session'||o.descriptor.resultKind!=='json').every(o=>!o.capability.supported),'bridge capability boundary');
  await windows.close(`html-${saved.id}`);check(runtime.disposed&&concurrentRuntime.disposed&&!runtime.frame.isConnected,'close unloads all concurrently opened JS');
  check(!document.querySelector(`#window-dock [data-view="html-${saved.id}"]`),'closed HTML App leaves Dock');
  await api['device-disconnect']({id:local.profile.id,generation:local.generation});
  if(restore)await htmlCatalog('app_remove',{id:saved.id,revision:saved.revision});
};

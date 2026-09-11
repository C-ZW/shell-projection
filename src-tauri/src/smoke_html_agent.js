(async () => {
  const wait=async(fn,label)=>{const end=Date.now()+45000;while(Date.now()<end){if(await fn())return;await new Promise(r=>setTimeout(r,100));}throw new Error(label);};
  const check=(ok,label)=>{if(!ok)throw new Error(label);};
  try {
    await wait(()=>typeof openHtmlApp==='function','HTML runtime loaded');
    const api=window.projection;
    const before=await api['device-list']();check(before.every(e=>e.state==='disconnected'),'No automatic sessions on startup');
    const local=await api['device-connect']({type:'local'});
    const session={id:local.profile.id,generation:local.generation};
    const fixture=JSON.parse((await api['device-request']({apiVersion:1,session,operation:'files.read',input:`${window.__smokeRoot}/html-agent.json`})).content);
    // The fixture independently verifies the disposable SSH host fingerprint.
    const remote=await api['device-connect']({...fixture.remote,trust:true});
    const apps=await htmlCatalog('app_list');check(apps.length===1,'Agent installed one HTML App');
    await refreshHtmlApps();check(document.querySelector('#html-shortcuts button')&&!document.querySelector('#window-dock button'),'Installed App has a desktop shortcut without an unopened Dock entry');
    let observed;
    const listener=event=>{if(event.data?.htmlAgentObservation)observed=event.data;};addEventListener('message',listener);
    const runtime=await openHtmlApp(apps[0].id);
    check(document.querySelector(`#window-dock [data-view="html-${apps[0].id}"]`),'Open HTML App enters Dock');
    await wait(()=>observed?.text.includes(fixture.nearExpected)&&observed?.text.includes(fixture.farExpected),`Generated layout renders BOTH fresh sources; last observation: ${JSON.stringify(observed)}`);
    check(observed.width>300&&observed.height>150,'App has usable layout dimensions');
    const original=await api['device-request']({apiVersion:1,session,operation:'files.read',input:fixture.nearPath});
    const refreshed=`${fixture.nearExpected}-refreshed`;
    await api['device-request']({apiVersion:1,session,operation:'files.write',input:{path:fixture.nearPath,version:original.version,content:refreshed+'\n'}});
    runtime.frame.contentWindow.postMessage({htmlAgentRefresh:true},'*');
    await wait(()=>observed?.text.includes(refreshed),'Refresh button reads new data');
    const old=await api['html-session']({id:runtime.entry.id,revision:runtime.entry.revision,alias:'far'});
    await api['device-disconnect']({id:remote.profile.id,generation:remote.generation});
    let rejected=false;try{await api['html-read']({id:runtime.entry.id,revision:runtime.entry.revision,session:old,operation:'system.info',input:null});}catch(e){rejected=e.code==='STALE_SESSION';}check(rejected,'Disconnected session rejected');
    const renewed=await api['device-connect']({...fixture.remote,trust:true});check(renewed.generation!==old.generation,'Fresh generation');
    rejected=false;try{await api['html-read']({id:runtime.entry.id,revision:runtime.entry.revision,session:old,operation:'system.info',input:null});}catch(e){rejected=e.code==='STALE_SESSION';}check(rejected,'Old generation rejected after reconnect');
    removeEventListener('message',listener);
    await window.__TAURI__.core.invoke('smoke_report',{result:{ok:true,tests:['Agent-installed HTML/CSS/JS executes in native WebView','Fresh local and SSH data rendered','Refresh reads changed data','Saved explicit bindings','No automatic startup connection','Stale generation rejected','Desktop and Dock entries']}});
  } catch(error) {
    await window.__TAURI__.core.invoke('smoke_report',{result:{ok:false,error:`${error.message}\n${error.stack||''}`}});
  }
})();

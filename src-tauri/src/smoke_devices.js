(async () => {
  const wait = async (predicate, label) => { window.__smokeStep?.(label); const end = Date.now() + 20000; while (Date.now() < end) { if (await predicate()) return; await new Promise(resolve => setTimeout(resolve, 40)); } throw new Error(`Timed out: ${label}`); };
  const check = (value, message) => { if (!value) throw new Error(message); };
  const clickText = (node, text) => { const found = [...node.querySelectorAll('button')].find(node => node.textContent === text); check(found, `Button ${text}`); found.click(); };
  try {
    check(document.querySelector('.dock').hidden&&!document.querySelector('#window-dock button'),'Dock starts empty before device tools open');
    // The local driver reads test configuration only; it is not a remote GUI dependency.
    const local = await api['device-connect']({ type: 'local' });
    const configs = JSON.parse((await api['device-request']({ apiVersion: 1, session: { id: local.profile.id, generation: local.generation }, operation: 'files.read', input: `${window.__smokeRoot}/devices.json` })).content);
    const a = await api['device-connect'](configs[0]);
    let b;
    if (window.__smokeFrontend === 'web') {
      // The browser run leaves B's host key untrusted: its first connection asks through the page's own dialog
      // (never window.confirm). Cancelling refuses the connection; accepting trusts the key and connects.
      const prompt = () => document.querySelector('[data-web-hook="prompt"]');
      const part = name => prompt()?.querySelector(`[data-web-hook="${name}"]`);
      const promptShown = async () => {
        await wait(() => prompt()?.open, 'SSH host-key prompt in the page');
        check(part('prompt-title').textContent === '確認 SSH 主機身分' && part('prompt-message').textContent.includes(configs[1].fingerprint) && part('prompt-message').textContent.includes(`127.0.0.1:${configs[1].port}`), `host-key prompt shows the endpoint and fingerprint: ${part('prompt-message').textContent}`);
        check(part('prompt-accept').textContent === '信任並連線' && part('prompt-cancel').textContent === '取消', 'host-key prompt buttons');
        check(document.activeElement === part('prompt-cancel'), 'the safe answer has the focus');
      };
      const refusing = api['device-connect'](configs[1]).then(() => null, error => error);
      await promptShown();
      part('prompt-cancel').click();
      check(!prompt() && await refusing && !(await api['device-list']()).some(entry => entry.profile.port === configs[1].port && entry.state === 'connected'), 'a cancelled host-key prompt refuses the connection');
      // Accepted from the connection dialog, as a user connects: the prompt stacks on top of that dialog.
      document.querySelector('#connect-button').click();
      const connection = document.querySelector('#connection-dialog'), form = document.querySelector('#connect-form');
      form.querySelector('[name="type"][value="ssh"]').click();
      for (const name of ['host', 'port', 'username', 'password']) form.elements[name].value = String(configs[1][name]);
      form.elements.auth.value = 'password'; form.dispatchEvent(new Event('change'));
      form.requestSubmit();
      await promptShown();
      const box = prompt().getBoundingClientRect();
      check(connection.open && prompt().contains(document.elementFromPoint(box.left + box.width / 2, box.top + 20)), 'the host-key prompt is on top of the connection dialog');
      part('prompt-accept').click();
      await wait(() => !connection.open, 'connection dialog closes after the key is trusted');
      check(!form.elements.password.value, 'the password is cleared after connecting');
      b = (await api['device-list']()).find(entry => entry.profile.port === configs[1].port && entry.state === 'connected');
      check(b, 'an accepted host-key prompt connects');
    } else b = await api['device-connect'](configs[1]);
    check(a.profile.id !== b.profile.id, 'distinct device identities');
    const described=await api['device-operations']({session:{id:a.profile.id,generation:a.generation},includeUnsupported:true});
    check(described.operations.some(op=>op.descriptor.operation==='terminal.open'&&op.capability.supported),'desktop PTY catalog');
    check(described.operations.some(op=>op.descriptor.operation==='files.chunk'&&!op.capability.supported),'desktop transfer adapter boundary');
    const appDescription=await api['custom-operations'](structuredClone(customTemplates.blank));
    check(appDescription.operations[0].descriptor.source==='read'&&appDescription.operations[0].targetAlias==='device','desktop custom App descriptor');
    const rpc = (entry, command, payload) => api['device-request']({ apiVersion: 1, session: { id: entry.profile.id, generation: entry.generation }, operation: deviceOperationNames[command] || command, input: payload ?? null });
    const path = '/home/fixture/Desktop/device.txt';
    check((await rpc(a, 'read', path)).content === 'A original\n', 'A content');
    check((await rpc(b, 'read', path)).content === 'B original\n', 'B content');
    check((await api['device-list']()).filter(entry => entry.state === 'connected').length === 3, 'three concurrent sessions');
    const again = await api['device-connect'](configs[0]); check(again.generation === a.generation, 'duplicate open reuses session');
    await refreshDevices();
    document.querySelector(`#device-shortcuts [data-device="${a.profile.id}"]`).dispatchEvent(new MouseEvent('dblclick', {bubbles:true}));
    document.querySelector(`#device-shortcuts [data-device="${b.profile.id}"]`).dispatchEvent(new MouseEvent('dblclick', {bubbles:true}));
    const ar = deviceApps.runtimes.get(a.profile.id), br = deviceApps.runtimes.get(b.profile.id);
    await ar.loadFiles('/home/fixture/Desktop'); await br.loadFiles('/home/fixture/Desktop');
    await ar.openEntry({ path, type: 'file' }); await br.openEntry({ path, type: 'file' });
    check(ar.editorText.value === 'A original\n' && br.editorText.value === 'B original\n', `independent editors: ${JSON.stringify([ar.editorText.value,br.editorText.value,ar.tools.get('editor').status.textContent,br.tools.get('editor').status.textContent])}`);
    ar.editorText.value = 'A edited\n'; ar.editorText.dispatchEvent(new Event('input'));
    br.open('editor'); ar.save.click();
    await wait(() => !ar.pending.has('editor') && !ar.dirty(), 'save A while B focused');
    check((await rpc(a, 'read', path)).content === 'A edited\n', 'saved A');
    check((await rpc(b, 'read', path)).content === 'B original\n', 'B unchanged');
    ar.editorText.value = 'unsaved'; ar.editorText.dispatchEvent(new Event('input'));
    const close = windows.close(ar.editorId);
    await wait(() => document.querySelector('#action-dialog').open, 'dirty editor close'); document.querySelector('#action-cancel').click(); await close;
    check(windows.windows.get(ar.editorId).open && ar.dirty(), 'cancel retains editor');
    ar.editorText.value = ar.file.content; ar.editorText.dispatchEvent(new Event('input'));
    const filesId=ar.tools.get('files').id;
    const dockEntry=()=>document.querySelector(`#window-dock [data-view="${filesId}"]`);
    check(dockEntry()?.textContent===`${a.profile.label} · 檔案`, 'device Dock uses concise friendly visible label');
    check(dockEntry()?.title.includes(String(a.profile.port))&&dockEntry()?.getAttribute('aria-label').includes(String(a.profile.port)), 'device Dock tooltip and accessible label identify its port');
    const secondDockEntry=document.querySelector(`#window-dock [data-view="${br.tools.get('files').id}"]`);
    check(secondDockEntry?.textContent===`${b.profile.label} · 檔案`&&secondDockEntry.title.includes(String(b.profile.port))&&secondDockEntry.getAttribute('aria-label').includes(String(b.profile.port)), 'second device Dock retains endpoint identity without verbose visible text');
    const stableDockEntry=dockEntry();stableDockEntry.focus();const filesTitle=windows.windows.get(filesId).title.textContent;windows.setTitle(filesId,`${filesTitle} · smoke`);
    check(dockEntry()===stableDockEntry&&document.activeElement===stableDockEntry,'Dock sync preserves focused node');windows.setTitle(filesId,filesTitle);
    windows.minimize(filesId); check(dockEntry()&&ar.tools.get('files').node.hidden, 'minimized device window remains in Dock');
    check(!dockEntry().classList.contains('active')&&dockEntry().getAttribute('aria-pressed')==='false','minimized Dock entry clears active state');
    dockEntry().click(); check(!ar.tools.get('files').node.hidden, 'Dock restores minimized device window');
    await windows.close(ar.tools.get('files').id); check((await rpc(a, 'read', path)).content === 'A edited\n', 'close retains connection');
    check(!dockEntry(),'closed device window leaves Dock');
    ar.open('terminal'); br.open('terminal');
    clickText(ar.tools.get('terminal').body, '開啟 Shell'); clickText(br.tools.get('terminal').body, '開啟 Shell');
    await wait(() => !ar.pending.has('terminal') && !br.pending.has('terminal'), 'PTY open');
    await rpc(a, 'terminal-write', "printf '\\101\\137\\117\\116\\114\\131\\n'\n");
    await rpc(b, 'terminal-write', "printf '\\102\\137\\117\\116\\114\\131\\n'\n");
    const terminalText = runtime => { const buffer = runtime.term.buffer.active; return Array.from({ length: buffer.length }, (_, i) => buffer.getLine(i)?.translateToString()).join('\n'); };
    await wait(() => terminalText(ar).includes('A_ONLY') && terminalText(br).includes('B_ONLY'), 'PTY output');
    check(!terminalText(ar).includes('B_ONLY') && !terminalText(br).includes('A_ONLY'), 'PTY isolation');
    const context = await api['custom-context']();
    check(context.sessions[a.profile.id] === a.generation && context.sessions[b.profile.id] === b.generation, 'custom apps see both targets');
    const definition = structuredClone(customTemplates.log);
    const customRead = entry => api['custom-preview-read']({ definition, operation: 'logs', parameters: { path, lines: '10' }, bindings: { device: entry.profile.id }, generations: context.sessions });
    check((await customRead(a)).result.stdout === 'A edited\n', 'custom app routes A');
    check((await customRead(b)).result.stdout === 'B original\n', 'custom app routes B');
    const base='/home/fixture/Desktop/operations';
    await rpc(a,'run',{cwd:'/home/fixture',command:`mkdir -p '${base}/nested'; printf 'needle A one\\n' > '${base}/one.txt'; printf 'needle A two\\n' > '${base}/two.txt'; printf outside > /home/fixture/needle-outside.txt`});
    await rpc(b,'mkdir','/home/fixture/Desktop/incoming');
    await ar.loadFiles(base); await br.loadFiles('/home/fixture/Desktop/incoming');
    // Range selection follows a file identity after sorting and resets across listings.
    await rpc(a,'run',{cwd:base,command:"mkdir -p nested z-dir; printf child > nested/child.txt"});
    await ar.loadFiles(base);
    const selectFile=(name,shiftKey=false)=>{const node=[...ar.files.querySelectorAll('.device-file-name')].find(node=>node.textContent===name);check(node,`selection row ${name}`);node.dispatchEvent(new MouseEvent('click',{bubbles:true,shiftKey}));};
    selectFile('two.txt');ar.sortFiles.value='type';ar.sortFiles.dispatchEvent(new Event('change'));
    selectFile('one.txt',true);
    check(ar.selection.size===2&&ar.selection.has(`${base}/one.txt`)&&ar.selection.has(`${base}/two.txt`),'range anchor survives sorting by identity');
    ar.sortFiles.value='name';ar.sortFiles.dispatchEvent(new Event('change'));selectFile('two.txt');
    ar.filter.value='one.txt';ar.filter.dispatchEvent(new Event('input'));selectFile('one.txt',true);
    check(ar.selection.size===1&&ar.selection.has(`${base}/one.txt`),'filtered-out anchor starts a fresh selection');
    ar.filter.value='';ar.filter.dispatchEvent(new Event('input'));selectFile('two.txt');
    await ar.loadFiles(`${base}/nested`);selectFile('child.txt',true);
    check(ar.selection.size===1&&ar.selection.has(`${base}/nested/child.txt`)&&ar.selectionCount.textContent==='1 已選取','shorter directory Shift selection renders without stale index');
    await ar.loadFiles(base);
    const labels=[...ar.files.querySelectorAll('.device-file-name')];labels.find(n=>n.textContent.includes('one.txt')).click();labels.find(n=>n.textContent.includes('two.txt')).dispatchEvent(new MouseEvent('click',{bubbles:true,metaKey:true}));
    check(ar.selection.size===2,'multi-selection');ar.copyFiles(false);check(fileClipboard.value.source.id===a.profile.id,'clipboard pins source');
    br.path.value='/home/fixture/Desktop'; // Typed but never navigated: paste must still target incoming.
    const pasting=br.pasteFiles();await wait(()=>document.querySelector('dialog:not([id])[open]'),'conflict policy dialog');document.querySelector('dialog:not([id])[open] form').requestSubmit();await pasting;
    await wait(()=>[...fileJobs.entries.values()].some(j=>j.kind==='transfer'&&j.state==='completed'),'cross-device paste');
    check((await rpc(b,'read','/home/fixture/Desktop/incoming/one.txt')).content==='needle A one\n','pasted A to B');
    check(!(await rpc(b,'stat','/home/fixture/Desktop/one.txt')).exists,'uncommitted address cannot redirect paste');
    ar.searchQuery.value='needle';ar.searchMode.value='content';await ar.searchFiles();await wait(()=>ar.listing?.search,'folder search results');
    check(ar.listing.entries.length===2&&ar.listing.root===base,'search stays in folder and session');
    // Both response orders must honor the later search of the committed directory.
    const navigationRpc=ar.rpc,originalStartFileJob=startFileJob;
    const searched=structuredClone(ar.listing),nestedListing=await navigationRpc.call(ar,'list',`${base}/nested`);
    try {
      for(const searchFirst of [false,true]) {
        ar.listing={...searched,search:false};ar.path.value=`${base}/nested`;
        let finishList,finishSearch;
        ar.rpc=function(command,...args){return command==='list'?new Promise(resolve=>{finishList=()=>resolve(nestedListing);}):navigationRpc.call(this,command,...args);};
        startFileJob=async(request,callback)=>{finishSearch=()=>callback({state:'completed',result:structuredClone(searched)});return 987654;};
        const navigation=ar.loadFiles(`${base}/nested`);await ar.searchFiles();
        if(searchFirst){finishSearch();finishList();await navigation;}else{finishList();await navigation;finishSearch();}
        check(ar.path.value===base&&ar.listing.path===base&&ar.currentDirectory()===base&&ar.listing.search,'later search wins both completion orders');
        check(ar.searchJob===null,'completed search does not remain running');
      }
      // A completion can arrive while startFileJob is still waiting for its ID.
      let finishStartup,deliverSearch;
      startFileJob=(request,callback)=>new Promise(resolve=>{finishStartup=()=>resolve(987654);deliverSearch=()=>callback({state:'completed',result:structuredClone(searched)});});
      const startup=ar.searchFiles();ar.rpc=navigationRpc;await ar.loadFiles(`${base}/nested`);
      deliverSearch();finishStartup();await startup;
      check(ar.path.value===`${base}/nested`&&ar.currentDirectory()===`${base}/nested`&&ar.searchJob===null,'late search startup cannot reclaim navigation or job handle');
      startFileJob=async(request,callback)=>{callback({state:'completed',result:structuredClone(searched)});return 987654;};
      await ar.searchFiles();check(ar.searchJob===null,'completion before job ID does not resurrect finished search');
    } finally {ar.rpc=navigationRpc;startFileJob=originalStartFileJob;}
    await ar.loadFiles(base);
    await ar.openEntry({path:`${base}/one.txt`,name:'one.txt',type:'file'},'editor');
    ar.replaceText('needle','changed',true);check(ar.editorText.value.includes('changed'),'replace all');ar.undoEdit(-1);check(ar.editorText.value.includes('needle'),'undo replacement');ar.undoEdit(1);
    await ar.openEntry({path:`${base}/two.txt`,name:'two.txt',type:'file'},'editor');ar.switchDocument(`${base}/one.txt`);check(ar.editorText.value.includes('changed'),'document tabs preserve unsaved text');
    const savingAs=ar.saveAs();await wait(()=>document.querySelector('#action-dialog').open,'save as dialog');document.querySelector('#action-input').value=`${base}/saved.txt`;document.querySelector('#action-confirm').click();await savingAs;check((await rpc(a,'read',`${base}/saved.txt`)).content.includes('changed'),'save as creates file');
    // Exercise the real editor with a deferred RPC, including cancel/error paths.
    const savedRpc=ar.rpc;
    let releaseRead;
    ar.rpc=function(command,...args){if(command==='read')return new Promise(resolve=>{releaseRead=()=>resolve(savedRpc.call(this,command,...args));});return savedRpc.call(this,command,...args);};
    clickText(ar.tools.get('editor').body,'重新讀取');
    await wait(()=>releaseRead,'reload waiting for SSH');
    check(ar.editorText.readOnly,'reload locks text before awaiting SSH');
    const beforeReload=ar.editorText.value;ar.editorText.focus();document.execCommand('insertText',false,'must not replace text');
    check(ar.editorText.value===beforeReload,'native input cannot mutate pending reload');
    releaseRead();await wait(()=>!ar.pending.has('editor'),'reload completion');
    check(!ar.editorText.readOnly,'reload restores editing');check(ar.tools.get('editor').status.textContent===t('已重新讀取裝置內容','Device content reloaded'),'reload reports completion');ar.rpc=savedRpc;
    const completedStatus=ar.tools.get('editor').status.textContent;
    ar.editorText.value+='unsaved reload cancellation';ar.editorText.dispatchEvent(new Event('input'));
    clickText(ar.tools.get('editor').body,'重新讀取');await wait(()=>$('#action-dialog').open,'dirty reload confirmation');$('#action-cancel').click();await wait(()=>!ar.pending.has('editor'),'cancelled reload completes');
    check(ar.tools.get('editor').status.textContent===completedStatus&&!ar.editorText.readOnly&&ar.editorText.value.endsWith('unsaved reload cancellation'),'cancelled reload preserves status and edits');
    ar.editorText.value=beforeReload;ar.editorText.dispatchEvent(new Event('input'));
    const emptyEditorRuntime=openDevice(local);emptyEditorRuntime.open('editor');
    const emptyEditorStatus=emptyEditorRuntime.tools.get('editor').status.textContent;
    clickText(emptyEditorRuntime.tools.get('editor').body,'重新讀取');await wait(()=>!emptyEditorRuntime.pending.has('editor'),'no-file reload completes');
    check(!emptyEditorRuntime.file&&emptyEditorRuntime.tools.get('editor').status.textContent===emptyEditorStatus,'no-file reload preserves status');
    await windows.close(emptyEditorRuntime.editorId);
    const samePath=ar.saveAs();await wait(()=>$('#action-dialog').open,'same-path save dialog');$('#action-confirm').click();
    await wait(()=>$('#action-dialog').open && $('#action-confirm').textContent==='覆寫','same-path overwrite dialog');
    check(ar.editorText.readOnly,'save as locks text through overwrite confirmation');$('#action-confirm').click();await samePath;
    check(!ar.editorText.readOnly && ar.editorText.value===beforeReload,'same-path save retains content and unlocks');
    const statusBeforeCancel=ar.tools.get('editor').status.textContent;
    const cancelled=ar.saveAs();await wait(()=>$('#action-dialog').open,'cancel save as');$('#action-cancel').click();await cancelled;
    check(!ar.editorText.readOnly && ar.editorText.value===beforeReload&&ar.tools.get('editor').status.textContent===statusBeforeCancel,'cancel restores editable buffer and previous status');
    ar.rpc=async()=>{throw new Error('simulated read failure');};clickText(ar.tools.get('editor').body,'重新讀取');
    await wait(()=>!ar.pending.has('editor'),'failed reload');ar.rpc=savedRpc;
    check(!ar.editorText.readOnly && ar.editorText.value===beforeReload,'failed reload retains content and unlocks');
    // A serial-login session needs a terminal immediately, before any file reads.
    const {entry:serialEntry,runtime:serialRuntime}=window.openSmokeSerial();
    check(serialRuntime.tools.has('terminal')&&!serialRuntime.tools.has('files'),'Serial login opens terminal first');
    check(serialRuntime.tools.get('terminal').connection.textContent==='等待登入'&&!serialRuntime.serialLoginHelp.hidden&&!serialRuntime.serialProbe.hidden,'Serial login guidance and state');
    serialRuntime.update({...serialEntry,state:'connected',info:{home:'/tmp',writable:true}});
    check(serialRuntime.serialLoginHelp.hidden&&serialRuntime.serialProbe.hidden,'Serial login guidance clears after probe');
    await window.closeSmokeSerial(serialRuntime);
    await window.consoleLogSmoke({local,rpc,wait,check});
    const info=await rpc(a,'stat',`${base}/saved.txt`);await ar.rpc('chmod',{path:`${base}/saved.txt`,mode:'755',signature:info.signature});check((await rpc(a,'stat',`${base}/saved.txt`)).mode==='755','permissions');
    // Exercise external editing through Open With and the recoverable-copy panel.
    const externalPath=`${base}/external.txt`;
    await rpc(a,'create',{path:externalPath,content:'remote original\n'});
    const openingExternal=ar.openWith({path:externalPath,name:'external.txt',type:'file'});
    await wait(()=>document.querySelector('dialog[open] select[aria-label="開啟方式"]'),'external Open With choice');
    const externalChoice=document.querySelector('dialog[open] select[aria-label="開啟方式"]');externalChoice.value='external';externalChoice.closest('form').requestSubmit();
    await wait(()=>document.querySelector('#action-dialog').open,'external default association prompt');document.querySelector('#action-cancel').click();await openingExternal;
    const externalCopy=externalCopies.entries.find(entry=>entry.path===externalPath);
    check(externalCopy?.remote&&externalCopy.localPath!==externalPath,'remote editor receives a recoverable local copy');
    check((await rpc(local,'read',`${window.__smokeRoot}/external-editor-launched.txt`)).content===externalCopy.localPath,'native editor launch receives local copy path');
    check((await rpc(local,'read',externalCopy.localPath)).content==='remote original\n','external local copy has remote contents');
    check(document.querySelector(`#window-dock [data-view="external-copies"]`),'external copies panel enters Dock');
    const editExternal=async content=>{const document=await rpc(local,'read',externalCopy.localPath);await rpc(local,'save',{path:document.path,version:document.version,content});};
    const externalAction=async action=>{
      document.querySelector(`#external-copies-list [data-copy="${externalCopy.id}"] [data-external-action="${action}"]`).click();
      await wait(()=>document.querySelector('#action-dialog').open,`external ${action} confirmation`);document.querySelector('#action-confirm').click();
      await wait(()=>!externalCopies.busy.has(externalCopy.id),`external ${action} completed`);
    };
    await editExternal('edited in local editor\n');
    check((await rpc(a,'read',externalPath)).content==='remote original\n','external edit never auto-writes remote file');
    await externalAction('save');check((await rpc(a,'read',externalPath)).content==='edited in local editor\n','confirmed external writeback');
    const remoteBeforeConflict=await rpc(a,'read',externalPath);await rpc(a,'save',{path:externalPath,version:remoteBeforeConflict.version,content:'another remote writer\n'});
    await editExternal('local work preserved\n');await externalAction('save');
    check(externalCopies.entries.find(entry=>entry.id===externalCopy.id)?.status==='conflict','external writeback conflict visible');
    check((await rpc(a,'read',externalPath)).content==='another remote writer\n'&&(await rpc(local,'read',externalCopy.localPath)).content==='local work preserved\n','external conflict preserves both versions');
    const localRuntime=openDevice(local);let unavailable=false;try{await localRuntime.rpc('terminal-open');}catch(error){unavailable=error.code==='UNSUPPORTED_OPERATION';}
    check(unavailable,'unsupported operation has stable code');await wait(()=>document.querySelector('#action-dialog').open,'unsupported feature prompt');document.querySelector('#action-confirm').click();
    const editorWindow=windows.windows.get(ar.editorId);editorWindow.rect={x:30,y:40,width:700,height:440};editorWindow.node.dispatchEvent(new Event('pointerup'));await flushDesktopSettings();check((await api['preferences-load']()).windows[ar.editorId].width===700,'window geometry persisted');
    ar.discardDocuments();ar.updateEditor();
    window.__smokeStep?.('history scenario');
    const historyRun=await window.historySmoke({runtime:ar,entry:a,local,rpc,wait,check,base});
    const pending = rpc(a, 'run', { cwd: '/home/fixture', command: 'sleep 1; printf old' }).then(() => false, () => true);
    await new Promise(resolve => setTimeout(resolve, 100));
    await api['device-disconnect']({ id: a.profile.id, generation: a.generation });
    check(await pending, 'in-flight disconnected result rejected');
    await window.historyOfflineSmoke({runtime:ar,entry:a,check,path:historyRun.path});
    check((await rpc(b, 'read', path)).content === 'B original\n', 'disconnect A preserves B');
    let failed = false;
    try { await api['device-connect']({ ...configs[0], password: 'wrong' }); } catch { failed = true; }
    check(failed && (await rpc(b, 'read', path)).content === 'B original\n', 'failed connect preserves B');
    const renewed = await api['device-connect'](configs[0]); check(renewed.generation !== a.generation, 'reconnect gets new generation');
    let rejected = false; try { await rpc(a, 'save', { path, version: '', content: 'wrong device' }); } catch { rejected = true; }
    check(rejected, 'old generation cannot write after reconnect');
    rejected = false; try { await customRead(a); } catch { rejected = true; } check(rejected, 'custom stale generation rejected');
    await refreshDevices(); check(ar.entry.generation === renewed.generation, 'window remains bound through reconnect');
    let staleExternal=false;try{await api['external-editor-save']({id:externalCopy.id});}catch(error){staleExternal=error.code==='STALE_SESSION';}
    check(staleExternal,'external copy cannot write through a reconnected generation');
    await refreshExternalCopies();check(document.querySelector(`#external-copies-list [data-copy="${externalCopy.id}"] [data-external-action="save"]`).disabled,'stale external copy writeback disabled');
    await externalAction('remove');check(!externalCopies.entries.some(entry=>entry.id===externalCopy.id)&&(await rpc(local,'read',externalCopy.localPath)).content==='local work preserved\n','untracking external copy preserves local work');
    await flushDevicePreferences();
    await window.__smokeReport({ ok: true, tests: [...(window.__smokeFrontend === 'web' ? ['SSH host-key prompt in the page: cancel refuses, accept trusts'] : []), 'compact open-window Dock', 'device labels in Dock', 'external Open With', 'manual external writeback', 'external conflict recovery', 'external stale session guard', 'external copy removal preserves file', 'file history editor save, restore and undelete', 'snapshot create, diff, restore and delete', 'history readable offline', 'shared operation discovery', 'three simultaneous devices', 'duplicate open reuses session', 'independent device editors', 'write target independent of focus', 'dirty close preserves text', 'minimize and restore', 'close keeps connection', 'PTY output isolation', 'custom apps route multiple sessions', 'in-flight disconnect rejection', 'disconnect isolates one device', 'failed connection preserves others', 'reconnect generation guard', 'bound windows survive reconnect', 'multi-selection and clipboard', 'range selection across sorting, filtering and directories', 'cross-device paste with conflict policy', 'session-folder search', 'navigation and search response ordering', 'editor replace and undo', 'multiple document buffers', 'save as', 'editor pending operation locks and recovery', 'committed transfer destination', 'Serial login guidance', 'serial console log panel: path, size, Refresh and Clear', 'permissions', 'unsupported feature prompt', 'window position persistence'] });
  } catch (error) {
    window.__smokeStep?.(`failed: ${error.message || error}`);
    await window.__smokeReport({ ok: false, error: `${error.message || error}\n${error.stack || ''}` });
  }
})();

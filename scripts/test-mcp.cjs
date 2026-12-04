const {spawn,execFileSync}=require('node:child_process');
const net=require('node:net');
const fs=require('node:fs/promises'),os=require('node:os'),path=require('node:path'),readline=require('node:readline');
(async()=>{
 if(!process.env.PROJECTION_MCP_BINARY)execFileSync('cargo',['build','--locked','-p','shell-projection-mcp'],{stdio:'inherit'});
 const root=await fs.mkdtemp(path.join(os.tmpdir(),'projection-mcp-'));
 await fs.mkdir(path.join(root,'folder'));await fs.writeFile(path.join(root,'folder','test.txt'),'mcp original\n');await fs.writeFile(path.join(root,'outside.txt'),'mcp original\n');
 const child=spawn(path.resolve(process.env.PROJECTION_MCP_BINARY||'target/debug/shell-projection-mcp'),[],{env:{...process.env,SHELL_PROJECTION_APP_DIR:path.join(root,'apps')},stdio:['pipe','pipe','inherit']});const pending=new Map();let id=0;
 const lines=readline.createInterface({input:child.stdout});lines.on('line',line=>{const message=JSON.parse(line);const request=pending.get(message.id);if(request){pending.delete(message.id);clearTimeout(request.timer);request.resolve(message);}});
 const call=(method,params)=>new Promise((resolve,reject)=>{const next=++id;const timer=setTimeout(()=>reject(new Error(`MCP timeout: ${method}`)),45000);pending.set(next,{resolve,timer});child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:next,method,params})+'\n');});
 const tool=async(name,args)=>{const response=await call('tools/call',{name,arguments:args});if(response.error)throw new Error(JSON.stringify(response.error));return response.result;};
 const check=(ok,msg)=>{if(!ok)throw new Error(msg);};
 try{
  const init=await call('initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'test',version:'1'}});check(init.result.protocolVersion==='2025-11-25','protocol negotiation');child.stdin.write(JSON.stringify({jsonrpc:'2.0',method:'notifications/initialized'})+'\n');
  const tools=(await call('tools/list')).result.tools;check(tools.length===17,'tool discovery');check(tools.find(t=>t.name==='history_read').annotations.readOnlyHint&&!tools.find(t=>t.name==='history_write').annotations.readOnlyHint,'history read/write separation');check(tools.find(t=>t.name==='device_read').inputSchema.oneOf.length>0,'operation-specific request schemas');
  check((await tool('app_schema',{})).structuredContent.data.runtime.includes('shellProjection'),'HTML App SDK discovery');
  const htmlDefinition={name:'MCP HTML',html:'<h1>Test</h1>',targets:{device:'Device'}};
  const installed=(await tool('app_install',{definition:htmlDefinition})).structuredContent.data;
  check(installed.revision===1&&Object.keys(installed.bindings).length===0,'install without initial device');
  check((await tool('app_get',{id:installed.id})).structuredContent.data.definition.html===htmlDefinition.html,'read App source');
  check((await tool('app_list',{})).structuredContent.data.length===1,'shared App catalog');
  check((await tool('app_update',{id:installed.id,revision:99,definition:htmlDefinition})).isError,'stale App update');
  check(!(await tool('app_remove',{id:installed.id,revision:1})).isError,'remove HTML App');
  const local=(await tool('session_connect',{type:'local'})).structuredContent.data;check(local.capabilities.operations['files.search'].supported,'search capability');
  const catalog=(await tool('operations_list',{session:local.session})).structuredContent.data;
  check(catalog.operations.every(op=>op.capability.supported),'supported operations only');
  check(catalog.operations.find(op=>op.descriptor.operation==='files.read').descriptor.inputSchema.type==='string','discover path-string input');
  const unavailable=(await tool('operations_list',{session:local.session,includeUnsupported:true,operation:'files.download'})).structuredContent.data;
  check(unavailable.operations.length===1&&!unavailable.operations[0].capability.supported,'binary adapter boundary');
  const appDefinition=JSON.parse(await fs.readFile(path.resolve('examples/custom-apps/notes.json'),'utf8'));
  const app=(await tool('app_describe',{definition:appDefinition})).structuredContent.data;
  check(app.operations.some(op=>op.descriptor.source==='read')&&app.operations.some(op=>op.descriptor.source==='write'),'shared custom App descriptors');
  check((await tool('app_describe',{definition:{}})).structuredContent.error.code==='INVALID_REQUEST','invalid App definition');
  const request={apiVersion:1,session:local.session,operation:'files.read',input:path.join(root,'folder','test.txt')};
  check((await tool('device_read',request)).structuredContent.data.content==='mcp original\n','read operation');
  check((await tool('device_read',{...request,input:{path:request.input}})).structuredContent.error.code==='INVALID_REQUEST','invalid path shape is actionable');
  const invalidSearch=await tool('device_read',{...request,operation:'files.search',input:{root:path.join(root,'folder'),query:'mcp',mode:'name',recursive:'false'}});check(invalidSearch.structuredContent.error.code==='INVALID_REQUEST','invalid recursion flag cannot silently broaden search');
  const invalidCreate=await tool('device_write',{...request,operation:'files.create',input:{path:path.join(root,'invalid.txt'),content:false}});check(invalidCreate.structuredContent.error.code==='INVALID_REQUEST','invalid content type is rejected');
  check(await fs.stat(path.join(root,'invalid.txt')).then(()=>false,()=>true),'invalid content did not create a file');
  const internal=await tool('device_write',{...request,operation:'files.create',input:{path:path.join(root,'internal.txt'),content:'x',parents:[{path:root,type:'directory'}]}});check(internal.structuredContent.error?.code==='INVALID_REQUEST','restore-only inputs are refused');
  check(await fs.stat(path.join(root,'internal.txt')).then(()=>false,()=>true),'a refused restore-only input did not create a file');
  const search=await tool('device_read',{...request,operation:'files.search',input:{root:path.join(root,'folder'),query:'mcp original',mode:'content'}});check(search.structuredContent.data.entries.length===1,'folder bounded grep');
  const unsupported=await tool('device_read',{...request,operation:'terminal.open'});check(unsupported.isError&&unsupported.structuredContent.error.code==='UNSUPPORTED_OPERATION','unsupported structured error');
  const wrongSource=await tool('device_read',{...request,operation:'files.create',input:{path:path.join(root,'should-not-exist')}});check(wrongSource.isError,'read/write separation');
  const binary=await tool('device_read',{...request,operation:'files.download',input:'/definitely-missing-file'});check(binary.structuredContent.error.code==='UNSUPPORTED_OPERATION','reject binary before driver IO');
  const created=await tool('device_write',{...request,operation:'files.create',input:{path:path.join(root,'created.txt'),content:'created'}});check(!created.isError,'create through write schema');
  const updated=await tool('device_write',{...request,operation:'files.write',input:{path:path.join(root,'created.txt'),content:'updated',version:created.structuredContent.data.version}});check(updated.structuredContent.data.content==='updated','read-derived version precondition');
  check((await fs.readFile(path.join(root,'created.txt'),'utf8'))==='updated','actual write state');
  const conflict=await tool('device_write',{...request,operation:'files.write',input:{path:path.join(root,'created.txt'),content:'must not replace',version:created.structuredContent.data.version}});check(conflict.structuredContent.error.code==='CONFLICT','stale version has a conflict code');
  check((await fs.readFile(path.join(root,'created.txt'),'utf8'))==='updated','conflicting write did not change data');
  const createdPath=path.join(root,'created.txt');check(local.history.enabled&&local.history.device===local.session.id,'history attached to session');
  check(catalog.history.some(op=>op.descriptor.operation==='history.restore'&&op.requires==='session'&&op.capability.supported),'history descriptors in discovery');
  const hist=(operation,input,extra={})=>tool(operation.startsWith('history.restore')||operation.startsWith('history.snapshot.c')||operation.startsWith('history.snapshot.d')?'history_write':'history_read',{apiVersion:1,operation,device:local.session.id,input,...extra});
  const versions=(await hist('history.versions',{path:createdPath})).structuredContent.data.versions;
  check(versions.map(v=>`${v.phase}:${v.state}:${v.outcome}`).join()==='before:present:failed,after:present:completed,before:present:completed,after:present:completed,before:absent:completed','history recorded create, write and failed write');
  const original=versions.find(v=>v.phase==='after'&&v.operation==='files.create');check((await hist('history.get',{version:original.id})).structuredContent.data.content==='created','history content');
  check((await hist('history.diff',{from:{version:original.id},to:{current:true}})).structuredContent.error.code==='INVALID_REQUEST','current diff needs a session');
  const diff=(await hist('history.diff',{from:{version:original.id},to:{current:true}},{device:undefined,session:local.session})).structuredContent.data;check(diff.files[0].status==='changed'&&diff.files[0].diff.includes('-created'),'diff against current device content');
  check((await tool('history_read',{apiVersion:1,operation:'history.restore',device:local.session.id,input:{version:original.id}})).structuredContent.error.code==='UNSUPPORTED_OPERATION','history read/write sources are separate');
  const restored=(await hist('history.restore',{version:original.id,expected:{[createdPath]:diff.files[0].currentSha256}},{device:undefined,session:local.session})).structuredContent.data.results[0];check(restored.outcome==='restored'&&(await fs.readFile(createdPath,'utf8'))==='created','restore through verified write');
  const undone=(await hist('history.restore',{version:restored.before},{device:undefined,session:local.session})).structuredContent.data.results[0];check(undone.outcome==='restored'&&(await fs.readFile(createdPath,'utf8'))==='updated','undo restore');
  const snapshot=(await hist('history.snapshot.create',{roots:[path.join(root,'folder')],name:'mcp'},{device:undefined,session:local.session})).structuredContent.data;check(snapshot.files===1,'snapshot through MCP');
  await fs.writeFile(path.join(root,'folder','test.txt'),'changed\n');
  const snapDiff=(await hist('history.diff',{from:{snapshot:snapshot.id},to:{current:true}},{device:undefined,session:local.session})).structuredContent.data;check(snapDiff.changed.length===1,'snapshot diff through MCP');
  check((await hist('history.restore',{snapshot:snapshot.id},{device:undefined,session:local.session})).structuredContent.data.results[0].outcome==='restored'&&(await fs.readFile(path.join(root,'folder','test.txt'),'utf8'))==='mcp original\n','snapshot restore through MCP');
  const bad=await tool('device_read',{...request,apiVersion:9});check(bad.structuredContent.error.code==='INVALID_REQUEST','API version rejection');
  const transferDir=path.join(root,'copied');await fs.mkdir(transferDir);const binaryPath=path.join(root,'binary.bin');const bytes=Buffer.from([0,1,255,128,10]);await fs.writeFile(binaryPath,bytes);
  const transferred=await tool('files_transfer',{source:local.session,destination:local.session,input:{paths:[binaryPath],directory:transferDir,conflict:'error',cut:false}});check(!transferred.isError,'binary transfer remains supported through transfer tool');check((await fs.readFile(path.join(transferDir,'binary.bin'))).equals(bytes),'MCP transfer preserves binary bytes');
  const fixtures=JSON.parse(process.env.PROJECTION_MCP_FIXTURE||'[]');
  for(const [index,fixture] of fixtures.entries()){const connected=await tool('session_connect',fixture);check(!connected.isError,'SSH MCP connection');const device=connected.structuredContent.data;const result=await tool('device_read',{apiVersion:1,session:device.session,operation:'files.read',input:'/home/fixture/Desktop/device.txt'});check(result.structuredContent.data.content.includes('original')||result.structuredContent.data.content.includes('edited'),'MCP SSH actual data');const folder=path.join(root,`ssh-transfer-${index}`);await fs.mkdir(folder);const transfer=await tool('files_transfer',{source:device.session,destination:local.session,input:{paths:['/home/fixture/Desktop/device.txt'],directory:folder,conflict:'error',cut:false}});check(!transfer.isError,'MCP SSH to local transfer');check(await fs.readFile(path.join(folder,'device.txt'),'utf8')===result.structuredContent.data.content,'MCP SSH transfer data');}
  if(fixtures.length){
   // Drop only our proxy's sockets; the Docker SSH host and its key stay stable.
   const fixture=fixtures[0],sockets=new Set();
   const proxy=net.createServer(client=>{const upstream=net.connect(fixture.port,fixture.host);for(const socket of [client,upstream]){sockets.add(socket);socket.on('error',()=>{});socket.on('close',()=>sockets.delete(socket));}client.pipe(upstream).pipe(client);client.on('close',()=>upstream.destroy());upstream.on('close',()=>client.destroy());});
   await new Promise((resolve,reject)=>{proxy.once('error',reject);proxy.listen(0,'127.0.0.1',resolve);});
   try{
    const config={...fixture,host:'127.0.0.1',port:proxy.address().port};
    const initial=await tool('session_connect',config);check(!initial.isError,'proxy SSH connection');const session=initial.structuredContent.data.session;
    for(const socket of sockets)socket.destroy();
    const failed=await tool('device_read',{apiVersion:1,session,operation:'files.read',input:'/home/fixture/Desktop/device.txt'});check(failed.isError,'dropped SSH read fails');
    const listed=(await tool('session_list',{})).structuredContent.data;check(listed.find(entry=>entry.session.id===session.id)?.state==='disconnected','MCP reports SSH socket loss');
    const reconnect=await tool('session_connect',config);check(!reconnect.isError,'MCP reconnect needs no explicit disconnect');const renewed=reconnect.structuredContent.data.session;
    check(renewed.id===session.id&&renewed.generation!==session.generation,'MCP reconnect replaces dead generation');
    check(!(await tool('device_read',{apiVersion:1,session:renewed,operation:'files.read',input:'/home/fixture/Desktop/device.txt'})).isError,'renewed SSH can read');
    check((await tool('device_read',{apiVersion:1,session,operation:'files.read',input:'/home/fixture/Desktop/device.txt'})).structuredContent.error.code==='STALE_SESSION','old SSH reference stays invalid');
    await tool('session_disconnect',{session:renewed});
   }finally{for(const socket of sockets)socket.destroy();await new Promise(resolve=>proxy.close(resolve));}
  }
  await tool('session_disconnect',{session:local.session});const renewed=(await tool('session_connect',{type:'local'})).structuredContent.data;check(renewed.session.generation!==local.session.generation,'fresh generation');const stale=await tool('device_read',request);check(stale.structuredContent.error.code==='STALE_SESSION'&&stale.structuredContent.error.recovery.includes('Do not retarget'),'stale request recovery');check((await tool('operations_list',{session:local.session})).structuredContent.error.code==='STALE_SESSION','stale discovery rejected');
  console.log(`MCP passed: initialize, discovery, operation schemas, custom App descriptors, versioned writes, file history, snapshots, diff and restore, binary transfers, capabilities, typed reads, folder search, unsupported errors, source separation, version checks, reconnect${fixtures.length?', Docker SSH sessions and abrupt-disconnect recovery':''}`);
 }finally{child.stdin.end();child.kill();lines.close();for(const request of pending.values())clearTimeout(request.timer);await fs.rm(root,{recursive:true,force:true});}
})().catch(error=>{console.error(error);process.exitCode=1;});

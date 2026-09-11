// Disposable recording fixtures. Never reads personal profiles or credentials.
const {execFileSync, spawn} = require('node:child_process');
const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const http = require('node:http');
const readline = require('node:readline');
const {randomUUID} = require('node:crypto');
const repo = path.resolve(__dirname, '..');
const docker = (...args) => execFileSync('docker', args, {encoding:'utf8',stdio:['ignore','pipe','pipe']}).trim();
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
const privateJson = (file, value) => fs.writeFile(file, JSON.stringify(value,null,2)+'\n',{mode:0o600});
function mcpClient(appDir) {
  const child = spawn(path.resolve(process.env.PROJECTION_MCP_BINARY || path.join(repo,'target/debug/shell-projection-mcp')), [], {env:{...process.env,SHELL_PROJECTION_APP_DIR:appDir},stdio:['pipe','pipe','inherit']});
  const pending = new Map(); let sequence=0;
  const lines=readline.createInterface({input:child.stdout});
  const fail=error=>{for(const item of pending.values()){clearTimeout(item.timer);item.reject(error);}pending.clear();};
  child.on('error',fail); child.on('exit',code=>fail(new Error(`MCP exited: ${code}`))); child.stdin.on('error',fail);
  lines.on('line',line=>{let response;try{response=JSON.parse(line);}catch{return fail(new Error('Invalid MCP JSON'));}const item=pending.get(response.id);if(item){pending.delete(response.id);clearTimeout(item.timer);response.error?item.reject(new Error(JSON.stringify(response.error))):item.resolve(response.result);}});
  const call=(method,params)=>new Promise((resolve,reject)=>{const id=++sequence;const timer=setTimeout(()=>{pending.delete(id);reject(new Error(`MCP timeout: ${method}`));},45000);pending.set(id,{resolve,reject,timer});child.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params})+'\n');});
  return {call,async tool(name,args){const result=await call('tools/call',{name,arguments:args});if(result.isError)throw new Error(result.structuredContent.error.message);return result.structuredContent.data;},close(){fail(new Error('MCP client closed'));lines.close();child.stdin.end();child.kill();}};
}
function dashboardDefinition() {
  return {name:'Device Pulse',targets:{a:'Device A',b:'Device B'},html:'<header><div><small>LIVE DEVICE DATA</small><h1>Device Pulse</h1><p>Two machines. One workspace.</p></div><button id="refresh">Refresh data</button></header><main><article><span>DEVICE A</span><h2 id="a-status">Connecting…</h2><p>Requests <strong id="a-requests">—</strong></p><p>Latency <strong id="a-latency">—</strong></p></article><article><span>DEVICE B</span><h2 id="b-status">Connecting…</h2><p>Requests <strong id="b-requests">—</strong></p><p>Latency <strong id="b-latency">—</strong></p></article></main><footer id="updated">Connect the saved devices above.</footer>',css:'*{box-sizing:border-box}body{margin:0;padding:32px;background:#f4f8f6;color:#173b2d;font:15px system-ui}header{display:flex;align-items:center;justify-content:space-between;gap:20px}small,article>span{font-size:11px;letter-spacing:2px;color:#46715c}h1{font-size:34px;margin:9px 0}header p,footer{color:#62796c}button{background:#20734d;color:white;border:0;border-radius:10px;padding:13px 20px;cursor:pointer}main{display:grid;grid-template-columns:1fr 1fr;gap:20px;margin:28px 0}article{padding:24px;border:1px solid #d7e5dd;border-radius:16px;background:white}h2{font-size:27px;margin:14px 0 24px}article p{display:flex;justify-content:space-between;border-top:1px solid #e7eee9;padding-top:16px}strong{font-size:22px}',javascript:`async function refresh(){const button=document.getElementById('refresh');button.disabled=true;try{for(const alias of ['a','b']){const session=await shellProjection.session(alias);const file=await shellProjection.read(session,'files.read','/home/fixture/Desktop/metrics.json');const metrics=JSON.parse(file.content);for(const key of ['status','requests','latency'])document.getElementById(alias+'-'+key).textContent=metrics[key]+(key==='latency'?' ms':'');}document.getElementById('updated').textContent='Updated '+new Date().toLocaleTimeString();}catch(error){document.getElementById('updated').textContent=error.message;}finally{button.disabled=false;}}document.getElementById('refresh').onclick=refresh;shellProjection.onDevicesChanged(refresh);refresh();`};
}
async function prepareDemo(root) {
  root=path.resolve(root);const appDir=path.join(root,'profile');const containers=[];let server,client,cleaned=false;
  const cleanup=async()=>{if(cleaned)return;cleaned=true;client?.close();if(server){server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}for(const name of containers.reverse()){try{docker('rm','-f',name);}catch(error){console.error(`Fixture cleanup ${name}: ${error.message}`);}}};
  try {
    await fs.mkdir(root,{recursive:true});await fs.mkdir(appDir,{recursive:true});
    if((await fs.readdir(appDir)).length)throw new Error('Refusing to overwrite an existing app profile');
    await fs.writeFile(path.join(root,'demo-mode'),'recording fixtures\n');
    if(!process.env.PROJECTION_MCP_BINARY)execFileSync('cargo',['build','--locked','-p','shell-projection-mcp'],{cwd:repo,stdio:'inherit'});
    try{docker('image','inspect','shell-projection-ssh-test:local');}catch{execFileSync('docker',['build','-t','shell-projection-ssh-test:local','tests/ssh'],{cwd:repo,stdio:'inherit'});}
    const profiles=[],hosts={};
    for(const [index,label] of ['A','B'].entries()){
      const name=`projection-demo-${label.toLowerCase()}-${randomUUID().slice(0,8)}`;
      docker('run','-d','--rm','--name',name,'--hostname',`device-${label.toLowerCase()}`,'-p','127.0.0.1::22','shell-projection-ssh-test:local','sh','-c','ssh-keygen -A && exec /usr/sbin/sshd -D -e -h /etc/ssh/ssh_host_ed25519_key');containers.push(name);
      let fingerprint;
      for(let attempt=0;attempt<60;attempt++){try{fingerprint=docker('exec',name,'ssh-keygen','-lf','/etc/ssh/ssh_host_ed25519_key.pub','-E','sha256').split(' ')[1];if(docker('exec',name,'sh','-c','nc -w 1 127.0.0.1 22 </dev/null').includes('SSH-2.0-'))break;}catch{}fingerprint=undefined;await delay(250);}
      if(!fingerprint)throw new Error(`Device ${label} did not become ready`);
      const port=Number(docker('port',name,'22/tcp').split(':').pop());
      profiles.push({type:'ssh',label:`Device ${label}`,host:'127.0.0.1',port,username:'fixture',auth:'password',password:'test-only',fingerprint});hosts[`[127.0.0.1]:${port}`]=fingerprint;
      for(const [file,content] of Object.entries({'device.conf':`device=device-${label.toLowerCase()}\nmode=development\nrefresh_seconds=5\n`,'notes.log':`Device ${label} ready\nSSH connection verified\n`,'metrics.json':JSON.stringify({status:'Healthy',requests:index?864:1280,latency:index?18:24})+'\n'})){
        execFileSync('docker',['exec','-i','-u','fixture',name,'sh','-c',`cat > /home/fixture/Desktop/${file}`],{input:content});
      }
    }
    server=http.createServer((request,response)=>{response.writeHead(200,{'Content-Type':'text/html; charset=utf-8','Cache-Control':'no-store'});response.end('<!doctype html><meta charset="utf-8"><title>Device Console</title><style>body{font:18px system-ui;background:#f3f7f5;color:#193c2d;margin:60px}small{letter-spacing:3px}h1{font-size:48px}section{background:white;padding:32px;border-radius:18px;max-width:650px}strong{color:#248456}</style><small>DEVICE CONSOLE</small><h1>Your tools, in one workspace.</h1><section><h2>Service overview</h2><p><strong>● All systems operational</strong></p><p>Device A · Connected</p><p>Device B · Connected</p><p>This page is served by the disposable local demo fixture.</p></section>');});
    await new Promise((resolve,reject)=>{server.once('error',reject);server.listen(0,'127.0.0.1',resolve);});const webUrl=`http://127.0.0.1:${server.address().port}/`;
    client=mcpClient(appDir);await client.call('initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'demo-fixtures',version:'1'}});
    const htmlApp=await client.tool('app_install',{definition:dashboardDefinition(),bindings:{a:profiles[0],b:profiles[1]}});
    const savedProfiles=profiles.map((profile,index)=>({...htmlApp.bindings[index?'b':'a'],label:profile.label}));
    for(let i=0;i<profiles.length;i++)profiles[i].id=savedProfiles[i].id;
    client.close();client=null;
    await privateJson(path.join(appDir,'connections.json'),{profiles:savedProfiles,hosts});
    const definition=JSON.parse(await fs.readFile(path.join(repo,'examples/custom-apps/notes.json'),'utf8'));definition.name='Device Notes';definition.inputs[0].default='/home/fixture/Desktop/notes.log';definition.inputs[1].default='Health check complete';
    const customApp={id:randomUUID(),revision:1,definition};await privateJson(path.join(appDir,'custom-apps.json'),[customApp]);
    const webApp={id:randomUUID(),name:'Device Console',url:webUrl};await privateJson(path.join(appDir,'web-apps.json'),[webApp]);
    await fs.writeFile(path.join(root,'web-url.txt'),webUrl);
    const config={root,appDir,profiles,containers,webUrl,htmlApp,customApp,webApp,paths:{config:'/home/fixture/Desktop/device.conf',notes:'/home/fixture/Desktop/notes.log',metrics:'/home/fixture/Desktop/metrics.json'}};
    await privateJson(path.join(root,'demo-config.json'),config);
    return {...config,cleanup};
  }catch(error){await cleanup();throw error;}
}
module.exports={prepareDemo,mcpClient};
if(require.main===module)(async()=>{const root=process.argv[2]||await fs.mkdtemp(path.join(os.tmpdir(),'projection-demo-'));const fixture=await prepareDemo(root);console.log(`Demo fixtures ready: ${root}\nWeb fixture: ${fixture.webUrl}\nStart desktop with SHELL_PROJECTION_SMOKE=${root} and SHELL_PROJECTION_APP_DIR=${fixture.appDir}`);let stopping=false;for(const signal of ['SIGINT','SIGTERM'])process.on(signal,async()=>{if(stopping)return;stopping=true;await fixture.cleanup();process.exit(0);});})().catch(error=>{console.error(error);process.exitCode=1;});

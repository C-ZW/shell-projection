// Real model authors an App via MCP; native WebView checks fresh local/SSH values.
const {spawn, execFileSync} = require('node:child_process');
const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const {randomUUID, createHash} = require('node:crypto');
const docker = (...args) => execFileSync('docker', args, {encoding:'utf8',stdio:['ignore','pipe','pipe']}).trim();
const check = (ok, message) => { if (!ok) throw new Error(message); };
const delay = ms => new Promise(resolve=>setTimeout(resolve,ms));
function execute(command, args, env, cwd, limit=600000) {
  return new Promise((resolve,reject)=>{
    const child=spawn(command,args,{env,cwd,stdio:['ignore','pipe','pipe']});let stdout='',stderr='',timedOut=false;
    const timer=setTimeout(()=>{timedOut=true;child.kill('SIGKILL');},limit);
    child.stdout.on('data',data=>{stdout+=data;process.stdout.write('.');});
    child.stderr.on('data',data=>{stderr+=data;});
    child.on('error',error=>{clearTimeout(timer);reject(error);});
    child.on('exit',code=>{clearTimeout(timer);resolve({code,stdout,stderr,timedOut});});
  });
}
(async()=>{
  const root=await fs.mkdtemp(path.join(os.tmpdir(),'projection-html-agent-'));
  const name=`projection-html-agent-${process.pid}`, appDir=path.join(root,'profile');
  const report={ok:false,startedAt:new Date().toISOString(),model:process.env.PROJECTION_AGENT_MODEL||'account default (not pinned)',tests:[]};
  let created=false;
  try {
    check(process.platform==='darwin','Native HTML Agent acceptance currently requires macOS');
    report.codexVersion=execFileSync('codex',['--version'],{encoding:'utf8'}).trim();
    report.commit=execFileSync('git',['rev-parse','HEAD'],{encoding:'utf8'}).trim();
    report.dirty=!!execFileSync('git',['status','--porcelain'],{encoding:'utf8'}).trim();
    execFileSync(process.execPath,['scripts/build-frontend.cjs'],{stdio:'inherit'});
    execFileSync('cargo',['build','--locked','-p','shell-projection','-p','shell-projection-mcp'],{stdio:'inherit'});
    execFileSync('docker',['build','-t','shell-projection-ssh-test:local','tests/ssh'],{stdio:'inherit'});
    docker('run','-d','--rm','--name',name,'-p','127.0.0.1::22','shell-projection-ssh-test:local','sh','-c','ssh-keygen -A && exec /usr/sbin/sshd -D -e -h /etc/ssh/ssh_host_ed25519_key');created=true;
    let fingerprint;
    for(let i=0;i<60;i++){
      try{fingerprint=docker('exec',name,'ssh-keygen','-lf','/etc/ssh/ssh_host_ed25519_key.pub','-E','sha256').split(' ')[1];if(docker('exec',name,'sh','-c','nc -w 1 127.0.0.1 22 </dev/null').includes('SSH-2.0-'))break;}catch{}
      fingerprint=undefined;await delay(250);
    }
    check(fingerprint,'SSH fixture ready');
    const remote={type:'ssh',host:'127.0.0.1',port:Number(docker('port',name,'22/tcp').split(':').pop()),username:'fixture',auth:'password',password:'test-only',fingerprint};
    await fs.mkdir(appDir);await fs.mkdir(path.join(root,'agent'));
    const nearPath=path.join(root,'near.txt'),farPath='/home/fixture/far.txt';
    await fs.writeFile(nearPath,'near-initial\n');
    docker('exec',name,'sh','-c',"printf 'far-initial\\n' > /home/fixture/far.txt && chown fixture:fixture /home/fixture/far.txt");
    const prompt=`Use only shell_projection MCP tools for this task. Create and install exactly one personal HTML App named Two machines. Discover the App format and runtime API through MCP, connect the local machine (type local) and this remote device: ${JSON.stringify(remote)}. Discover operations and read these explicitly authorized files: near=${nearPath}, far=${farPath}. Do not change any device file.
Design your own responsive HTML/CSS layout with two clearly labeled panels showing the live content of each file, and a visible Refresh button with id refresh that rereads both sources. Use target aliases near and far, bind them to the explicitly supplied local/remote profiles, and keep credentials out of App source. Show connection/errors in the UI and read when opened or when connections change. The App must continue to work after this agent exits and after desktop restart. Validate and install it using MCP. Do not hardcode the observed file contents; they will change before the App is opened. No shell or filesystem tools.`;
    const args=['exec','--ignore-user-config','--ephemeral','--skip-git-repo-check','--approve-for-me','--json','--color','never','-C',path.join(root,'agent'),
      '-c',`mcp_servers.shell_projection.command=${JSON.stringify(path.resolve('target/debug/shell-projection-mcp'))}`,
      '-c',`mcp_servers.shell_projection.env.SHELL_PROJECTION_APP_DIR=${JSON.stringify(appDir)}`];
    if(process.env.PROJECTION_AGENT_MODEL)args.push('--model',process.env.PROJECTION_AGENT_MODEL);
    args.push(prompt);
    console.log('Agent is authoring a two-machine HTML App through MCP…');
    const agent=await execute('codex',args,process.env,path.join(root,'agent'));process.stdout.write('\n');
    report.codexExitCode=agent.code;
    const events=agent.stdout.split('\n').filter(Boolean).map(line=>{try{return JSON.parse(line);}catch{return{};}});
    const calls=events.filter(e=>e.type==='item.completed'&&e.item?.type==='mcp_tool_call').map(e=>e.item);
    report.calls=calls.map(c=>({server:c.server,tool:c.tool,operation:c.arguments?.operation,status:c.status,errorCode:c.result?.structured_content?.error?.code}));
    report.usage=events.findLast(e=>e.type==='turn.completed')?.usage;
    check(agent.code===0&&!agent.timedOut,'Agent exited unsuccessfully');
    for(const tool of ['app_schema','session_connect','operations_list','device_read','app_validate','app_install'])check(calls.some(c=>c.server==='shell_projection'&&c.tool===tool&&c.status==='completed'),`Missing successful MCP tool: ${tool}`);
    check(!events.some(e=>e.item?.type==='command_execution'),'Agent used a shell instead of MCP');
    const catalog=JSON.parse(await fs.readFile(path.join(appDir,'html-apps.json'),'utf8'));check(catalog.length===1,'Exactly one installed App');
    const installed=catalog[0];
    check(installed.bindings.near?.type==='local'&&installed.bindings.far?.host==='127.0.0.1'&&installed.bindings.far?.port===remote.port,'Exact supplied machine bindings');
    check(!JSON.stringify(installed).includes('test-only'),'No saved test password');
    check(await fs.readFile(nearPath,'utf8')==='near-initial\n'&&docker('exec',name,'cat',farPath)==='far-initial','Agent preserved device data');
    report.appSourceSha256=createHash('sha256').update(JSON.stringify(installed)).digest('hex');
    await fs.mkdir('artifacts',{recursive:true});
    await fs.writeFile('artifacts/html-agent-generated-app.json',JSON.stringify(installed,null,2));
    report.tests.push('Agent discovered, authored, validated and installed HTML App using MCP');
    await fs.writeFile(path.join(appDir,'connections.json'),JSON.stringify({profiles:[],hosts:{[`[127.0.0.1]:${remote.port}`]:fingerprint}}),{mode:0o600});
    for(const phase of ['initial','restart']){
      const nearExpected=`near-${randomUUID()}`,farExpected=`far-${randomUUID()}`;
      await fs.writeFile(nearPath,nearExpected+'\n');
      docker('exec',name,'sh','-c',`printf '%s\\n' '${farExpected}' > /home/fixture/far.txt`);
      await fs.writeFile(path.join(root,'html-agent.json'),JSON.stringify({remote,nearPath,nearExpected,farExpected}),{mode:0o600});
      console.log(`Native ${phase}: testing fresh data, refresh and session lifecycle…`);
      const native=await execute(path.resolve('target/debug/shell-projection'),[],{...process.env,SHELL_PROJECTION_SMOKE:root,SHELL_PROJECTION_APP_DIR:appDir},process.cwd(),150000);
      const result=JSON.parse(await fs.readFile(path.join(root,'result.json'),'utf8'));
      check(native.code===0&&result.ok,`${phase}: ${result.error||native.stderr||'Native test failed'}`);
      report.tests.push(...result.tests.map(test=>`${phase}: ${test}`));
      await fs.unlink(path.join(root,'result.json'));
    }
    report.ok=true;console.log('HTML Agent acceptance passed, including desktop restart.');
  }catch(error){report.error=error.message;process.exitCode=1;console.error(error.message);}
  finally{
    if(created)docker('rm','-f',name);
    await fs.rm(root,{recursive:true,force:true});
    report.finishedAt=new Date().toISOString();await fs.mkdir('artifacts',{recursive:true});await fs.writeFile('artifacts/html-agent-acceptance.json',JSON.stringify(report,null,2)+'\n');
  }
})();

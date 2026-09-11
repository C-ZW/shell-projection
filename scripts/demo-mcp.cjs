// Curated terminal walkthrough of real MCP calls against a disposable demo device.
const fs=require('node:fs/promises');
const path=require('node:path');
const {mcpClient}=require('./demo-fixtures.cjs');
const pause=()=>new Promise(resolve=>setTimeout(resolve,Number(process.env.PROJECTION_DEMO_DELAY_MS||1800)));
(async()=>{
  const root=process.argv[2];if(!root)throw new Error('Usage: node scripts/demo-mcp.cjs DEMO_ROOT');
  await fs.access(path.join(root,'demo-mode'));
  const config=JSON.parse(await fs.readFile(path.join(root,'demo-config.json'),'utf8'));
  if(!config.profiles.every(profile=>profile.host==='127.0.0.1'&&profile.username==='fixture'&&profile.password==='test-only'))throw new Error('Only disposable local demo fixtures are allowed');
  const client=mcpClient(config.appDir);
  const step=async(name,input,summary)=>{console.log(`\n→ ${name}`);if(input)console.log(JSON.stringify(input,null,2));await pause();const data=await client.tool(name,input);console.log(JSON.stringify(summary?summary(data):data,null,2));await pause();return data;};
  try{
    console.log('SHELL PROJECTION  /  MCP\nReal SSH device · typed operations · verified writes');
    await client.call('initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'recorded-demo',version:'1'}});
    console.log('\n→ session_connect\nDevice A · SSH · independently verified fixture host key');await pause();
    const connected=await client.tool('session_connect',config.profiles[0]);const session=connected.session;
    console.log(JSON.stringify({session,device:connected.info.hostname},null,2));await pause();
    await step('operations_list',{session,operation:'files.write'},data=>({operation:data.operations[0].descriptor.operation,supported:data.operations[0].capability.supported}));
    const file='/home/fixture/Desktop/mcp-demo.conf';
    const invoke=(operation,input)=>({apiVersion:1,session,operation,input});
    const exists=await client.tool('device_read',invoke('files.stat',file));
    if(!exists.exists)await client.tool('device_write',invoke('files.create',{path:file,content:'mode=development\n'}));
    else{const current=await client.tool('device_read',invoke('files.read',file));await client.tool('device_write',invoke('files.write',{path:file,version:current.version,content:'mode=development\n'}));}
    const before=await step('device_read',invoke('files.read',file),data=>({content:data.content,version:data.version}));
    await step('device_write',invoke('files.write',{path:file,version:before.version,content:'mode=verified\n'}),data=>({content:data.content,version:data.version}));
    const verified=await step('device_read',invoke('files.read',file),data=>({content:data.content}));
    if(verified.content!=='mode=verified\n')throw new Error('Readback did not match');
    console.log('\n✓ Read → versioned write → readback verified.\nNo desktop required.');await pause();
  }finally{client.close();}
})().catch(error=>{console.error(error.message);process.exitCode=1;});

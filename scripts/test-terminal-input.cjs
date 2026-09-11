'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const source = fs.readFileSync('src/renderer/bridge.js', 'utf8');
const tick = () => new Promise(resolve => setImmediate(resolve));
function harness() {
  const calls = [], listeners = {};
  const context = {uiLocale:()=> 'en', t:(_zh,en)=>en, localizeError:message=>message,
    CustomEvent:class {}, window:{dispatchEvent() {}, __TAURI__:{
      core:{invoke:(_name,request)=> {
        if (request.command === 'language-set') return Promise.resolve(null);
        return new Promise((resolve,reject)=>calls.push({...request,resolve,reject}));
      }}, event:{listen:async (topic,callback)=>{listeners[topic]=callback; return ()=>{};}}
    }}};
  vm.runInNewContext(source, context);
  return {api:context.window.projection,calls,listeners};
}
const write = (api,text,id='a',generation=1) => api['device-request']({apiVersion:1,session:{id,generation},operation:'terminal.write',input:text});
(async () => {
  // An adversarial native scheduler may finish any admitted blocking worker first.
  // Only admitting one write makes that scheduling freedom harmless.
  let h = harness();
  const command = 'hostname; uptime\r';
  const pending = [...command].map(char=>write(h.api,char));
  await tick();
  assert.equal(h.calls.length,1,'rapid input must not spawn concurrent workers');
  assert.equal(h.api.pendingRequests(),command.length);
  assert.equal(h.api.beginLanguageChange(),false,'queued input blocks language reload');
  let received='';
  for (let i=0;i<command.length;i++) {
    assert.equal(h.calls.length,i+1);
    received+=h.calls[i].payload.input;
    h.calls[i].resolve(null);
    await tick();
  }
  await Promise.all(pending);
  assert.equal(received,command);
  assert.equal(h.api.pendingRequests(),0);

  h=harness();
  const a=write(h.api,'a'), b=write(h.api,'b','b'), next=write(h.api,'c','a',2);
  await tick();
  assert.equal(h.calls.length,3,'independent terminals and generations must not block each other');
  h.calls.forEach(call=>call.resolve(null));
  await Promise.all([a,b,next]);

  h=harness();
  const failed=Promise.allSettled([write(h.api,'x'),write(h.api,'y'),write(h.api,'z')]);
  await tick();
  h.calls[0].reject({code:'CONNECTION_LOST',message:'lost'});
  const results=await failed;
  assert.deepEqual(results.map(result=>result.reason.code),['CONNECTION_LOST','CANCELLED','CANCELLED']);
  assert.equal(h.calls.length,1,'do not replay queued input after uncertain delivery');
  const fresh=write(h.api,'new'); await tick(); h.calls[1].resolve(null); await fresh;

  h=harness();
  const first=write(h.api,'a');
  const envelope={apiVersion:1,session:{id:'a',generation:1},operation:'terminal.write',input:'b'};
  const queued=h.api['device-request'](envelope);
  envelope.session.generation=2;
  await tick(); h.calls[0].resolve(null); await tick();
  assert.equal(h.calls[1].payload.session.generation,1,'queued input retains original session for backend stale check');
  h.calls[1].reject({code:'STALE_SESSION',message:'stale'});
  await first; await assert.rejects(queued,{code:'STALE_SESSION'});

  h=harness();
  h.api.subscribe('session',()=>{});
  h.listeners.session({payload:{profile:{id:'old'},generation:1}});
  const old=h.api['terminal-write']('a');
  const stale=h.api['terminal-write']('b');
  const staleResult=assert.rejects(stale,{code:'STALE_SESSION'});
  await tick();
  const reconnect=h.api.connect({}); await tick();
  h.calls.find(call=>call.command==='connect').resolve(null);
  h.listeners.session({payload:{profile:{id:'new'},generation:2}});
  // Simulate the reconnect worker finishing before the first write worker starts.
  // Its immutable target must still be old, never the now-selected new device.
  assert.equal(h.calls[0].command,'device-request');
  assert.equal(h.calls[0].payload.id,'old');
  assert.equal(h.calls[0].payload.generation,1);
  assert.equal(h.calls[0].payload.payload,'a');
  h.calls[0].resolve(null);
  await Promise.all([old,reconnect,staleResult]);
  assert.equal(h.calls.filter(call=>call.payload?.command==='terminal-write').length,1);
  h=harness();
  await assert.rejects(h.api['terminal-write']('unbound'),{code:'STALE_SESSION'});
  assert.equal(h.calls.length,0,'legacy input without a known session must fail closed');
  console.log('terminal input passed: rapid FIFO, independent sessions, failure cancellation, immutable generation, reconnect invalidation');
})().catch(error=>{console.error(error);process.exitCode=1;});

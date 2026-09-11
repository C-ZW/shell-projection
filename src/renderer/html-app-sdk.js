'use strict';
(() => {
  const token = window.__shellProjectionToken; delete window.__shellProjectionToken;
  const ports = new MessageChannel(), port = ports.port1;
  parent.postMessage({channel:token, attach:true}, '*', [ports.port2]);
  const pending = new Map(), listeners = new Set(); let sequence = 0;
  port.onmessage = event => {
    if (event.data.event === 'devices') { for (const fn of listeners) fn(); return; }
    const request = pending.get(event.data.id); if (!request) return;
    pending.delete(event.data.id); clearTimeout(request.timer);
    if (event.data.error) request.reject(Object.assign(new Error(event.data.error.message), {code:event.data.error.code})); else request.resolve(event.data.result);
  };
  const call = (method, payload) => new Promise((resolve, reject) => {
    const id = ++sequence;
    const timer = setTimeout(() => { pending.delete(id); reject(Object.assign(new Error('Request timed out; inspect state before retrying a write'), {code:'TIMEOUT'})); }, 90000);
    pending.set(id, {resolve, reject, timer}); port.postMessage({id, method, payload});
  });
  window.shellProjection = Object.freeze({
    session: alias => call('session', {alias}),
    operations: session => call('operations', {session}),
    read: (session, operation, input = null) => call('read', {session, operation, input}),
    write: (session, operation, input = null) => call('write', {session, operation, input}),
    onDevicesChanged: fn => { listeners.add(fn); return () => listeners.delete(fn); },
  });
})();

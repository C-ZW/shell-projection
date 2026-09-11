'use strict';
// Frontend only: no filesystem, shell, credentials, or drivers execute here.
const native = window.__TAURI__;
const subscriptions = [];
const projection = {};
for (const command of ['device-operations', 'custom-operations', 'preferences-load', 'preferences-save', 'device-job-start', 'device-job-list', 'device-job-cancel', 'device-pick-files', 'device-pick-folder', 'device-list', 'device-connect', 'device-disconnect', 'device-request', 'device-dirty', 'finish-exit', 'custom-state-load', 'custom-state-save', 'custom-state-reset', 'custom-dirty', 'custom-context', 'custom-list', 'custom-save', 'custom-remove', 'custom-validate', 'custom-import', 'custom-export', 'custom-read', 'custom-write', 'custom-preview-read', 'custom-preview-write', 'webapps-list', 'webapps-save', 'webapps-remove', 'webapps-open', 'webapps-close', 'webapps-home', 'profiles', 'serial-ports', 'choose-key', 'connect', 'disconnect', 'serial-probe', 'list', 'read', 'save', 'mkdir', 'rename', 'remove', 'download', 'processes', 'terminate', 'run', 'terminal-open', 'terminal-write', 'terminal-resize', 'set-dirty']) {
  projection[command] = async payload => {
    await Promise.all(subscriptions);
    try { return await native.core.invoke('request', { command, payload: payload ?? null }); }
    catch (error) { const failure = new Error(typeof error === 'string' ? error : error.message || String(error)); failure.code = error?.code || 'OPERATION_FAILED'; if (failure.code === 'UNSUPPORTED_OPERATION') window.dispatchEvent(new CustomEvent('projection-unsupported', { detail: failure.message })); throw failure; }
  };
}
projection.subscribe = (topic, listener) => {
  if (!['device-job', 'devices-changed', 'device-terminal', 'session', 'notice', 'terminal-data', 'webapps-changed', 'custom-changed', 'flush-settings'].includes(topic)) throw new Error('Invalid event');
  const ready = native.event.listen(topic, event => listener(event.payload));
  subscriptions.push(ready);
  return () => ready.then(unlisten => unlisten());
};
window.projection = Object.freeze(projection);

const deviceOperationNames = { list:'files.list', read:'files.read', stat:'files.stat', search:'files.search', save:'files.write', create:'files.create', chmod:'files.chmod', mkdir:'files.mkdir', rename:'files.rename', remove:'files.remove', download:'files.download', processes:'processes.list', terminate:'processes.terminate', run:'programs.run', 'terminal-open':'terminal.open', 'terminal-write':'terminal.write', 'terminal-resize':'terminal.resize', 'serial-probe':'serial.probe' };

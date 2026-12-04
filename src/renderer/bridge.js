'use strict';
// Frontend only: no filesystem, shell, credentials, or drivers execute here.
const native = window.__TAURI__;
const subscriptions = [];
let languageReady, nativeLanguagePending = false;
function initializeNativeLanguage() {
  if (!languageReady) {
    nativeLanguagePending = true;
    const pending = native.core.invoke('request', {command:'language-set',payload:{language:uiLocale()}});
    languageReady = pending;
    pending.then(() => { nativeLanguagePending = false; }, () => { nativeLanguagePending = false; if (languageReady === pending) languageReady = null; });
  }
  return languageReady;
}
initializeNativeLanguage();
let languageRequestsPaused = false, activeRequests = 0;
const languageFlushCommands = new Set(['language-set','preferences-save','custom-state-save','device-dirty','custom-dirty']);
const projection = {};
projection.beginLanguageChange = () => {
  if (activeRequests || nativeLanguagePending) return false;
  languageRequestsPaused = true;
  return true;
};
projection.endLanguageChange = () => { languageRequestsPaused = false; };
projection.pendingRequests = () => activeRequests + Number(nativeLanguagePending);
projection.languageChanging = () => languageRequestsPaused;
// One outstanding write per terminal: native blocking workers are not FIFO.
const terminalWrites = new Map();
function terminalFailure(code, zh, en) { return Object.assign(new Error(t(zh, en)), {code}); }
async function invokeProjection(command, payload) {
  const checkAdmission = () => {
    if (languageRequestsPaused && !languageFlushCommands.has(command)) throw new Error(t('正在切換語言，請稍候。','Changing language. Please wait.'));
  };
  checkAdmission();
  let terminalKey;
  if (command === 'device-request' && (payload?.operation === 'terminal.write' || payload?.command === 'terminal-write')) {
    // Capture the destination at admission; never retarget queued input after reconnect.
    payload = {...payload, ...(payload.session ? {session:{...payload.session}} : {})};
    terminalKey = JSON.stringify(['device', payload.session?.id ?? payload.id, payload.session?.generation ?? payload.generation]);
  }
  activeRequests++;
  const execute = async () => {
    await Promise.all(command === 'language-set' ? subscriptions : [initializeNativeLanguage(), ...subscriptions]);
    checkAdmission();
    const result = await native.core.invoke('request', {command, payload:payload ?? null});
    if (command === 'language-set') languageReady = Promise.resolve(result);
    return result;
  };
  try {
    if (!terminalKey) return await execute();
    const previous = terminalWrites.get(terminalKey);
    const pending = previous ? previous.then(execute, () => {
      throw terminalFailure('CANCELLED', '先前的終端輸入失敗，未送出後續輸入。', 'The previous terminal input failed. Subsequent input was not sent.');
    }) : execute();
    terminalWrites.set(terminalKey, pending);
    const cleanup = () => { if (terminalWrites.get(terminalKey) === pending) terminalWrites.delete(terminalKey); };
    pending.then(cleanup, cleanup);
    return await pending;
  } finally { activeRequests--; }
}
for (const command of ['html-catalog','html-session','html-operations','html-read','html-write']) {
  projection[command] = async payload => {
    try { return await invokeProjection(command, payload); }
    catch (error) { throw Object.assign(new Error(localizeError(error.message || String(error), error.code)), {code:error.code || 'OPERATION_FAILED'}); }
  };
}
for (const command of ['language-set', 'external-editor-open', 'external-editor-list', 'external-editor-reopen', 'external-editor-save', 'external-editor-remove', 'device-operations', 'custom-operations', 'preferences-load', 'preferences-save', 'console-log-info', 'console-log-tail', 'console-log-clear', 'console-log-reveal', 'history-read', 'history-write', 'device-job-start', 'device-job-list', 'device-job-cancel', 'device-pick-files', 'device-pick-folder', 'device-list', 'device-connect', 'device-disconnect', 'device-request', 'device-dirty', 'finish-exit', 'custom-state-load', 'custom-state-save', 'custom-state-reset', 'custom-dirty', 'custom-context', 'custom-list', 'custom-save', 'custom-remove', 'custom-validate', 'custom-import', 'custom-export', 'custom-read', 'custom-write', 'custom-preview-read', 'custom-preview-write', 'webapps-list', 'webapps-save', 'webapps-remove', 'webapps-open', 'webapps-close', 'webapps-home', 'profiles', 'serial-ports', 'choose-key']) {
  projection[command] = async payload => {
    try { return await invokeProjection(command, payload); }
    catch (error) { const failure = new Error(localizeError(typeof error === 'string' ? error : error.message || String(error), error?.code)); failure.code = error?.code || 'OPERATION_FAILED'; if (failure.code === 'UNSUPPORTED_OPERATION') window.dispatchEvent(new CustomEvent('projection-unsupported', { detail: failure.message })); throw failure; }
  };
}
projection.subscribe = (topic, listener) => {
  if (!['device-job', 'devices-changed', 'device-terminal', 'notice', 'webapps-changed', 'custom-changed', 'flush-settings'].includes(topic)) throw new Error('Invalid event');
  const ready = native.event.listen(topic, event => {
    listener(topic === 'notice' && typeof event.payload === 'string' ? localizeError(event.payload) : event.payload);
  });
  subscriptions.push(ready);
  return () => ready.then(unlisten => unlisten());
};
window.projection = Object.freeze(projection);

const deviceOperationNames = { list:'files.list', read:'files.read', stat:'files.stat', search:'files.search', save:'files.write', create:'files.create', chmod:'files.chmod', mkdir:'files.mkdir', rename:'files.rename', remove:'files.remove', download:'files.download', processes:'processes.list', terminate:'processes.terminate', run:'programs.run', 'terminal-open':'terminal.open', 'terminal-write':'terminal.write', 'terminal-resize':'terminal.resize', 'serial-probe':'serial.probe' };

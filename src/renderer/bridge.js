'use strict';
// Frontend only: no filesystem, shell, credentials, or drivers execute here.
// The front end supplies the transport: the desktop's native IPC by default, or the object the web server's
// transport-web.js defines before this file. Admission, language pause, terminal ordering and error mapping stay here.
function tauriTransport(native) {
  return {
    invoke: (command, payload) => native.core.invoke('request', {command, payload}),
    listen: (topic, handler) => native.event.listen(topic, event => handler(event.payload)),
    htmlAppUrl: async (id, channel) => `${native.core.convertFileSrc(id, 'htmlapp')}?${channel}`,
  };
}
const transport = window.projectionTransport || tauriTransport(window.__TAURI__);
const subscriptions = [];
let languageReady, nativeLanguagePending = false;
function initializeNativeLanguage() {
  if (!languageReady) {
    nativeLanguagePending = true;
    const pending = transport.invoke('language-set', {language:uiLocale()});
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
  // Synchronous, still inside the caller's task (user activation), before the first await below.
  const prepared = transport.prepare?.(command, payload);
  let terminalKey;
  if (command === 'device-request' && payload?.operation === 'terminal.write') {
    // Capture the destination at admission; never retarget queued input after reconnect.
    payload = {...payload, ...(payload.session ? {session:{...payload.session}} : {})};
    terminalKey = JSON.stringify(['device', payload.session?.id, payload.session?.generation]);
  }
  activeRequests++;
  const execute = async () => {
    await Promise.all(command === 'language-set' ? subscriptions : [initializeNativeLanguage(), ...subscriptions]);
    checkAdmission();
    const result = await transport.invoke(command, payload ?? null, prepared);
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
// Each command rejects with an Error carrying a localized message and a code. An unsupported device operation is also
// announced to the desktop (device-files.js shows it); html-* failures go back to the HTML app that asked, unannounced.
function projectionFailure(error, announceUnsupported) {
  const failure = new Error(localizeError(typeof error === 'string' ? error : error.message || String(error), error?.code)); failure.code = error?.code || 'OPERATION_FAILED'; if (announceUnsupported && failure.code === 'UNSUPPORTED_OPERATION') window.dispatchEvent(new CustomEvent('projection-unsupported', { detail: failure.message })); return failure;
}
function exposeCommands(commands, announceUnsupported) {
  for (const command of commands) projection[command] = async payload => {
    try { return await invokeProjection(command, payload); }
    catch (error) { throw projectionFailure(error, announceUnsupported); }
  };
}
exposeCommands(['html-catalog','html-session','html-operations','html-read','html-write'], false);
exposeCommands(['language-set', 'external-editor-open', 'external-editor-list', 'external-editor-reopen', 'external-editor-save', 'external-editor-remove', 'device-operations', 'custom-operations', 'preferences-load', 'preferences-save', 'console-log-info', 'console-log-tail', 'console-log-clear', 'console-log-reveal', 'history-read', 'history-write', 'device-job-start', 'device-job-list', 'device-job-cancel', 'device-pick-files', 'device-pick-folder', 'device-list', 'device-connect', 'device-disconnect', 'device-request', 'device-dirty', 'finish-exit', 'custom-state-load', 'custom-state-save', 'custom-state-reset', 'custom-dirty', 'custom-context', 'custom-list', 'custom-save', 'custom-remove', 'custom-validate', 'custom-import', 'custom-export', 'custom-read', 'custom-write', 'custom-preview-read', 'custom-preview-write', 'webapps-list', 'webapps-save', 'webapps-remove', 'webapps-open', 'webapps-close', 'webapps-home', 'profiles', 'serial-ports', 'choose-key'], true);
// The document URL of an installed HTML app for one sandboxed frame; channel pairs the frame with its MessagePort.
projection.htmlAppUrl = async (id, channel) => {
  try { return await transport.htmlAppUrl(id, channel); }
  catch (error) { throw projectionFailure(error, false); }
};
projection.subscribe = (topic, listener) => {
  if (!['device-job', 'devices-changed', 'device-terminal', 'notice', 'webapps-changed', 'custom-changed', 'flush-settings'].includes(topic)) throw new Error('Invalid event');
  const ready = transport.listen(topic, payload => {
    listener(topic === 'notice' && typeof payload === 'string' ? localizeError(payload) : payload);
  });
  subscriptions.push(ready);
  return () => ready.then(unlisten => unlisten());
};
window.projection = Object.freeze(projection);

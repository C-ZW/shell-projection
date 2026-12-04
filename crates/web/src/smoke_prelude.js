'use strict';
// Debug test runs of the web server only (served at /__smoke/prelude.js when SHELL_PROJECTION_SMOKE is set; index.html
// loads it right after transport-web.js). The web counterpart of src-tauri/src/smoke_progress.js: the scenarios report
// through window.__smokeReport and window.__smokeProgress; step names, uncaught errors, failed resource loads, CSP
// violations and unhandled rejections go to <smoke root>/progress.log, which the test scripts print when a run fails.
(() => {
  const post = async (route, body) => {
    const response = await fetch(route, {method: 'POST', body, cache: 'no-store', headers: {'Content-Type': 'text/plain;charset=UTF-8'}});
    if (!response.ok) throw new Error(`${route}: HTTP ${response.status}`);
  };
  window.__smokeFrontend = 'web';
  window.__smokeProgress = line => post('/__smoke/progress', String(line));
  window.__smokeReport = result => post('/__smoke/report', JSON.stringify(result));
  window.__smokeStep = line => window.__smokeProgress(`step: ${line}`).catch(() => {});
  const progress = line => window.__smokeProgress(line).catch(() => {});
  addEventListener('error', event => {
    // Capturing also sees elements whose resource failed to load (they do not bubble to window).
    if (event.target && event.target !== window) { progress(`resource failed: <${event.target.localName}> ${event.target.src || event.target.href || ''}`); return; }
    progress(`uncaught: ${event.message} at ${event.filename}:${event.lineno}:${event.colno}`);
  }, true);
  addEventListener('unhandledrejection', event => progress(`unhandled rejection: ${event.reason?.stack || event.reason?.message || event.reason}`));
  document.addEventListener('securitypolicyviolation', event => progress(`csp violation: ${event.effectiveDirective} blocked ${event.blockedURI || '(inline)'} at ${event.sourceFile}:${event.lineNumber}`));
  setTimeout(() => {
    if (window.__smokeLoaded) return;
    window.__smokeReport({ok: false, error: 'Smoke scenario script did not load (syntax or startup error)'});
  }, 5000);
  // A heartbeat distinguishes a blocked page (no ticks) from a slow or hung request.
  setInterval(() => progress('tick'), 10000);
  addEventListener('visibilitychange', () => progress(`visibility: ${document.visibilityState}`));
  // The desktop evaluates the scenario once the page has finished loading; do the same.
  addEventListener('load', () => {
    progress(`page loaded, visibility: ${document.visibilityState}, focus: ${document.hasFocus()}`);
    const script = document.createElement('script');
    script.src = '/__smoke/scenario.js';
    document.body.append(script);
  }, {once: true});
})();

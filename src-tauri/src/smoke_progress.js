// Debug test runs only: step names, uncaught errors and unhandled rejections go to
// <smoke root>/progress.log, which the test scripts print when a run fails or times out.
// The scenarios report through window.__smokeReport and window.__smokeProgress; this desktop prelude defines them
// over the native smoke commands (a web front end supplies its own prelude).
window.__smokeFrontend = 'tauri';
window.__smokeProgress = line => window.__TAURI__.core.invoke('smoke_progress', { line });
window.__smokeReport = result => window.__TAURI__.core.invoke('smoke_report', { result });
window.__smokeStep = line => window.__smokeProgress(`step: ${line}`).catch(() => {});
addEventListener('error', event => window.__smokeProgress(`uncaught: ${event.message} at ${event.filename}:${event.lineno}:${event.colno}`).catch(() => {}));
addEventListener('unhandledrejection', event => window.__smokeProgress(`unhandled rejection: ${event.reason?.stack || event.reason?.message || event.reason}`).catch(() => {}));
setTimeout(() => {
  if (window.__smokeLoaded) return;
  window.__smokeReport({ ok: false, error: 'Smoke scenario script did not load (syntax or startup error)' });
}, 5000);
// A heartbeat distinguishes a blocked page (no ticks) from a slow or hung request.
setInterval(() => window.__smokeProgress('tick').catch(() => {}), 10000);
addEventListener('visibilitychange', () => window.__smokeProgress(`visibility: ${document.visibilityState}`).catch(() => {}));
window.__smokeProgress(`page loaded, visibility: ${document.visibilityState}, focus: ${document.hasFocus()}`).catch(() => {});

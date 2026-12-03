// Debug test runs only: step names, uncaught errors and unhandled rejections go to
// <smoke root>/progress.log, which the test scripts print when a run fails or times out.
window.__smokeStep = line => window.__TAURI__.core.invoke('smoke_progress', { line: `step: ${line}` }).catch(() => {});
addEventListener('error', event => window.__TAURI__.core.invoke('smoke_progress', { line: `uncaught: ${event.message} at ${event.filename}:${event.lineno}:${event.colno}` }).catch(() => {}));
addEventListener('unhandledrejection', event => window.__TAURI__.core.invoke('smoke_progress', { line: `unhandled rejection: ${event.reason?.stack || event.reason?.message || event.reason}` }).catch(() => {}));
setTimeout(() => {
  if (window.__smokeLoaded) return;
  window.__TAURI__.core.invoke('smoke_report', { result: { ok: false, error: 'Smoke scenario script did not load (syntax or startup error)' } });
}, 5000);
// A heartbeat distinguishes a blocked page (no ticks) from a slow or hung request.
setInterval(() => window.__TAURI__.core.invoke('smoke_progress', { line: 'tick' }).catch(() => {}), 10000);
addEventListener('visibilitychange', () => window.__TAURI__.core.invoke('smoke_progress', { line: `visibility: ${document.visibilityState}` }).catch(() => {}));
window.__TAURI__.core.invoke('smoke_progress', { line: `page loaded, visibility: ${document.visibilityState}, focus: ${document.hasFocus()}` }).catch(() => {});

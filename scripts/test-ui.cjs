const { execFileSync } = require('node:child_process');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const { printSmokeProgress } = require('./smoke-progress.cjs');
const { frontendFromArgs, buildTauri, buildWeb, launchTauri, launchWeb, portFor } = require('./gui-frontend.cjs');
const frontend = frontendFromArgs();
const web = frontend === 'web';
(async () => {
  if (process.platform !== 'darwin') throw new Error(web ? 'The web UI smoke uses the local macOS device' : 'Native UI smoke currently uses the macOS driver');
  execFileSync(process.execPath, ['scripts/build-frontend.cjs'], { stdio: 'inherit' });
  execFileSync(process.execPath, ['scripts/test-device-editor-races.cjs'], { stdio: 'inherit' });
  if (web) buildWeb(); else buildTauri();
  const launch = root => web ? launchWeb(root, { timeoutMessage: 'Web UI smoke timed out' }) : launchTauri(root, { timeoutMessage: 'Native UI smoke timed out' });
  const artifact = path.join('artifacts', web ? 'web-smoke.json' : 'tauri-smoke.json');
  const root = await fs.mkdtemp(path.join(os.tmpdir(), web ? 'web-ui-' : 'projection-tauri-'));
  const roots = [root];
  await fs.writeFile(path.join(root, 'device.conf'), 'mode=headless\n');
  // A directory with known entries: the device file manager must show exactly these.
  await fs.mkdir(path.join(root, 'listing', 'nested'), { recursive: true });
  for (const name of ['alpha.txt', 'beta.conf', '.hidden-note']) await fs.writeFile(path.join(root, 'listing', name), `${name}\n`);
  // In the browser the web app opens as a tab of the same browser: it must not reach the projection server's socket.
  const projectionPort = web ? await portFor(root) : null;
  let fixtureResult;
  const server = http.createServer(async (request, response) => {
    if (request.url === '/result' && request.method === 'POST') {
      let body = ''; for await (const chunk of request) { body += chunk; if (body.length > 10000) { response.writeHead(413).end(); return; } }
      fixtureResult = JSON.parse(body);
      await fs.writeFile(path.join(root, 'web-fixture-result.json'), JSON.stringify(fixtureResult));
      response.end('ok'); return;
    }
    response.writeHead(200, { 'Content-Type': 'text/html', 'X-Frame-Options': 'DENY', 'Content-Security-Policy': "frame-ancestors 'none'" });
    response.end(`<!doctype html><title>Web app fixture</title><h1>Independent web application</h1><input aria-label="Web app input" value="Works without an iframe"><script>
      (async () => {
        const results = { loaded: true, nativeDenied: false, eventsDenied: false };
        const native = window.__TAURI__;
        try { if (!native) throw new Error('No native bridge'); await native.core.invoke('request', { command: 'profiles' }); } catch { results.nativeDenied = true; }
        try { if (!native) throw new Error('No native bridge'); await native.event.listen('device-terminal', () => {}); } catch { results.eventsDenied = true; }${web ? `
        results.openerSevered = window.opener === null;
        results.socketDenied = await new Promise(resolve => {
          const socket = new WebSocket('ws://127.0.0.1:${projectionPort}/ws');
          socket.onopen = () => { socket.close(); resolve(false); };
          socket.onerror = () => resolve(true);
          setTimeout(() => resolve(false), 5000);
        });` : ''}
        await fetch('/result', { method: 'POST', body: JSON.stringify(results) });${web ? `
        // A tab opened by script may close itself; the desktop tab is in front again.
        window.close();` : ''}
      })();
    </script>`);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  await fs.writeFile(path.join(root, 'web-url.txt'), `http://127.0.0.1:${server.address().port}/`);
  try {
    const code = await launch(root);
    const report = JSON.parse(await fs.readFile(path.join(root, 'result.json'), 'utf8'));
    if(report.ok) report.tests.push('HTML App isolated HTML/CSS/JS runtime', 'HTML bridge read/write and version conflict', 'HTML App binding and capability boundary', 'HTML App concurrent opens share one runtime and close unloads it');
    await fs.mkdir('artifacts', { recursive: true });
    await fs.writeFile(artifact, JSON.stringify(report, null, 2));
    if (code !== 0 || !report.ok) throw new Error(report.error || `${web ? 'Web server' : 'Native app'} exited ${code}`);
    if (await fs.readFile(path.join(root, 'device.conf'), 'utf8') !== 'external\n') throw new Error('Conflict handling overwrote the target');
    if (!fixtureResult?.loaded || !fixtureResult.nativeDenied || !fixtureResult.eventsDenied) throw new Error('External webview security checks failed: ' + JSON.stringify(fixtureResult));
    if (web && (!fixtureResult.openerSevered || !fixtureResult.socketDenied)) throw new Error('Web app tab security checks failed: ' + JSON.stringify(fixtureResult));
    const stateFile = await fs.readFile(path.join(root, 'profile', 'app-state.json'), 'utf8');
    if (stateFile.includes('secret-must-not-persist') || stateFile.includes('stdout')) throw new Error('Preferences contain secret/output');
    await fs.writeFile(path.join(root, 'persist.log'), 'fresh after restart\n');
    await fs.writeFile(path.join(root, 'restore-phase'), '1');
    await fs.unlink(path.join(root, 'result.json'));
    const restartedCode = await launch(root);
    const restarted = JSON.parse(await fs.readFile(path.join(root, 'result.json'), 'utf8'));
    if (restartedCode !== 0 || !restarted.ok) throw new Error(restarted.error || 'Restart test failed');
    const finalState = JSON.parse(await fs.readFile(path.join(root, 'profile', 'app-state.json'), 'utf8'));
    if (Object.keys(finalState.apps).length) throw new Error('Removed apps left preferences behind');
    report.tests.push(...restarted.tests);
    report.tests.push('HTML App source and bindings survive restart without automatic connections');
    if (web) report.tests.push(...await webOnly(roots));
    await fs.writeFile(artifact, JSON.stringify(report, null, 2));
    console.log(`${web ? 'Web UI (headless Chrome)' : 'Native Tauri UI'} passed: ${report.tests.join(', ')}`);
  } catch (error) { for (const each of roots) printSmokeProgress(each); throw error;
  } finally { await new Promise(resolve => server.close(resolve)); for (const each of roots) await fs.rm(each, { recursive: true, force: true }); }
})().catch(error => { console.error(error); process.exitCode = 1; });

// What only the browser front end has (src-tauri/src/smoke_web.js), on a fresh profile.
async function webOnly(roots) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'web-page-'));
  roots.push(root);
  await fs.writeFile(path.join(root, 'web-scenario'), '1');
  await fs.writeFile(path.join(root, 'device.conf'), 'mode=headless\n');
  // PC folders for the in-page path chooser: files to upload, and an empty download destination.
  await fs.mkdir(path.join(root, 'pc', 'upload'), { recursive: true });
  await fs.mkdir(path.join(root, 'pc', 'download'), { recursive: true });
  await fs.writeFile(path.join(root, 'pc', 'upload', 'first.txt'), 'first upload\n');
  await fs.writeFile(path.join(root, 'pc', 'upload', 'second.txt'), 'second upload\n');
  await fs.mkdir(path.join(root, 'device'), { recursive: true });
  await fs.writeFile(path.join(root, 'device', 'fetch-me.txt'), 'downloaded through the chooser\n');
  const stops = [];
  const code = await launchWeb(root, { timeoutMessage: 'Web-only UI smoke timed out', onRestart: stopped => stops.push(stopped) });
  const report = JSON.parse(await fs.readFile(path.join(root, 'result.json'), 'utf8'));
  await fs.writeFile(path.join('artifacts', 'web-page-smoke.json'), JSON.stringify(report, null, 2));
  if (code !== 0 || !report.ok) throw new Error(report.error || `Web server exited ${code}`);
  if (JSON.stringify(stops) !== '[0]') throw new Error(`The server stopped by SIGINT exited with ${JSON.stringify(stops)}`);
  const log = await fs.readFile(path.join(root, 'progress.log'), 'utf8');
  if (!/ < finish-exit ok /.test(log.slice(log.indexOf('driver: restart-server')))) throw new Error('SIGINT did not run the settings flush (no successful finish-exit after the stop request)');
  if (await fs.readFile(path.join(root, 'pc', 'download', 'fetch-me.txt'), 'utf8') !== 'downloaded through the chooser\n') throw new Error('Download through the PC path chooser did not arrive');
  for (const name of ['first.txt', 'second.txt']) {
    if (await fs.readFile(path.join(root, 'device', 'incoming', name), 'utf8') !== await fs.readFile(path.join(root, 'pc', 'upload', name), 'utf8')) throw new Error(`Upload of ${name} through the PC path chooser did not arrive`);
  }
  return [...report.tests, 'SIGINT runs the settings flush and exits 0'];
}

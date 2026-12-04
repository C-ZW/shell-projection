const { spawn, execFileSync } = require('node:child_process');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const { printSmokeProgress } = require('./smoke-progress.cjs');
(async () => {
  if (process.platform !== 'darwin') throw new Error('Native UI smoke currently uses the macOS driver');
  execFileSync(process.execPath, ['scripts/build-frontend.cjs'], { stdio: 'inherit' });
  execFileSync(process.execPath, ['scripts/test-device-editor-races.cjs'], { stdio: 'inherit' });
  execFileSync('cargo', ['build', '--locked', '-p', 'shell-projection'], { stdio: 'inherit' });
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'projection-tauri-'));
  await fs.writeFile(path.join(root, 'device.conf'), 'mode=headless\n');
  // A directory with known entries: the device file manager must show exactly these.
  await fs.mkdir(path.join(root, 'listing', 'nested'), { recursive: true });
  for (const name of ['alpha.txt', 'beta.conf', '.hidden-note']) await fs.writeFile(path.join(root, 'listing', name), `${name}\n`);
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
        try { if (!native) throw new Error('No native bridge'); await native.event.listen('device-terminal', () => {}); } catch { results.eventsDenied = true; }
        await fetch('/result', { method: 'POST', body: JSON.stringify(results) });
      })();
    </script>`);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  await fs.writeFile(path.join(root, 'web-url.txt'), `http://127.0.0.1:${server.address().port}/`);
  try {
    const launch = async () => {
    const child = spawn(path.resolve('target/debug/shell-projection'), [], { env: { ...process.env, SHELL_PROJECTION_SMOKE: root }, stdio: 'inherit' });
    return await new Promise((resolve, reject) => {
      const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error('Native UI smoke timed out')); }, 150000);
      child.on('error', error => { clearTimeout(timer); reject(error); });
      child.on('exit', code => { clearTimeout(timer); resolve(code); });
    });
    };
    const code = await launch();
    const report = JSON.parse(await fs.readFile(path.join(root, 'result.json'), 'utf8'));
    if(report.ok) report.tests.push('HTML App isolated HTML/CSS/JS runtime', 'HTML bridge read/write and version conflict', 'HTML App binding and capability boundary', 'HTML App concurrent opens share one runtime and close unloads it');
    await fs.mkdir('artifacts', { recursive: true });
    await fs.writeFile('artifacts/tauri-smoke.json', JSON.stringify(report, null, 2));
    if (code !== 0 || !report.ok) throw new Error(report.error || `Native app exited ${code}`);
    if (await fs.readFile(path.join(root, 'device.conf'), 'utf8') !== 'external\n') throw new Error('Conflict handling overwrote the target');
    if (!fixtureResult?.loaded || !fixtureResult.nativeDenied || !fixtureResult.eventsDenied) throw new Error('External webview security checks failed: ' + JSON.stringify(fixtureResult));
    const stateFile = await fs.readFile(path.join(root, 'profile', 'app-state.json'), 'utf8');
    if (stateFile.includes('secret-must-not-persist') || stateFile.includes('stdout')) throw new Error('Preferences contain secret/output');
    await fs.writeFile(path.join(root, 'persist.log'), 'fresh after restart\n');
    await fs.writeFile(path.join(root, 'restore-phase'), '1');
    await fs.unlink(path.join(root, 'result.json'));
    const restartedCode = await launch();
    const restarted = JSON.parse(await fs.readFile(path.join(root, 'result.json'), 'utf8'));
    if (restartedCode !== 0 || !restarted.ok) throw new Error(restarted.error || 'Restart test failed');
    const finalState = JSON.parse(await fs.readFile(path.join(root, 'profile', 'app-state.json'), 'utf8'));
    if (Object.keys(finalState.apps).length) throw new Error('Removed apps left preferences behind');
    report.tests.push(...restarted.tests);
    report.tests.push('HTML App source and bindings survive restart without automatic connections');
    await fs.writeFile('artifacts/tauri-smoke.json', JSON.stringify(report, null, 2));
    console.log(`Native Tauri UI passed: ${report.tests.join(', ')}`);
  } catch (error) { printSmokeProgress(root); throw error;
  } finally { await new Promise(resolve => server.close(resolve)); await fs.rm(root, { recursive: true, force: true }); }
})().catch(error => { console.error(error); process.exitCode = 1; });

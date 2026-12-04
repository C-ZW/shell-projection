// Two real Linux devices and the native desktop, using an isolated app profile.
const { execFileSync } = require('node:child_process');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const { printSmokeProgress, keepSmokeProgress, sampleHungApp } = require('./smoke-progress.cjs');
const { frontendFromArgs, artifactName, buildTauri, buildWeb, launchTauri, launchWeb } = require('./gui-frontend.cjs');
const frontend = frontendFromArgs();
const web = frontend === 'web';
const docker = (...args) => execFileSync('docker', args, { encoding: 'utf8' }).trim();
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
// WebKit moves the page of a hidden or fully covered window into a background-priority process
// (backgroundThrottling "disabled" does not prevent it). On a busy machine that process gets almost
// no CPU: steps slow down, heartbeat ticks thin out, and the run stalls until it times out.
function explainHiddenWindow(root) {
  let log;
  try { log = require('node:fs').readFileSync(path.join(root, 'progress.log'), 'utf8'); } catch { return; }
  if ([...log.matchAll(/visibility: (visible|hidden)/g)].at(-1)?.[1] !== 'hidden') return;
  console.error('--- The app window was hidden or covered when the run ended (locked screen, another Space, a covering window).');
  console.error('--- Its page then runs at background priority; with sparse ticks and slow steps above, CPU starvation is the likely cause, not the step itself.');
}
(async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), web ? 'web-devices-' : 'projection-devices-'));
  const containers = [];
  try {
    execFileSync('docker', ['build', '-t', 'shell-projection-ssh-test:local', 'tests/ssh'], { stdio: 'inherit' });
    const profiles = [], hosts = {};
    for (const label of ['A', 'B']) {
      const name = `projection-device-${label.toLowerCase()}-${process.pid}`;
      docker('run', '-d', '--rm', '--name', name, '--hostname', `device-${label}`, '-p', '127.0.0.1::22', 'shell-projection-ssh-test:local', 'sh', '-c', 'ssh-keygen -A && exec /usr/sbin/sshd -D -e -h /etc/ssh/ssh_host_ed25519_key'); containers.push(name);
      let fingerprint;
      for (let i = 0; i < 60; i++) {
        try { fingerprint = docker('exec', name, 'ssh-keygen', '-lf', '/etc/ssh/ssh_host_ed25519_key.pub', '-E', 'sha256').split(' ')[1]; break; } catch { await sleep(300); }
      }
      if (!fingerprint) throw new Error('Fixture host key missing');
      const port = Number(docker('port', name, '22/tcp').split(':').pop());
      // The browser run leaves device B untrusted: its first connection goes through the in-page host-key prompt.
      if (!web || label === 'A') hosts[`[127.0.0.1]:${port}`] = fingerprint;
      profiles.push({ type: 'ssh', host: '127.0.0.1', port, username: 'fixture', auth: 'password', password: 'test-only', fingerprint });
      docker('exec', '-u', 'fixture', name, 'sh', '-c', `printf '${label} original\n' > /home/fixture/Desktop/device.txt`);
    }
    await fs.mkdir(path.join(root, 'profile'));
    await fs.writeFile(path.join(root, 'profile', 'connections.json'), JSON.stringify({ profiles: [], hosts }), { mode: 0o600 });
    await fs.writeFile(path.join(root, 'devices.json'), JSON.stringify(profiles), { mode: 0o600 });
    // Console log of the simulated serial-login device (smoke_console_log.js), including a rotated file.
    const serialLogs = path.join(root, 'profile', 'serial-logs');
    await fs.mkdir(serialLogs, { mode: 0o700 });
    await fs.writeFile(path.join(serialLogs, 'profile-5e71a1.log'), '=== serial session /dev/test 115200 ===\n[2026-01-01T00:00:00Z] U-Boot smoke console line\n', { mode: 0o600 });
    await fs.writeFile(path.join(serialLogs, 'profile-5e71a1.log.1'), '[2025-12-31T23:59:59Z] rotated smoke line\n', { mode: 0o600 });
    execFileSync(process.execPath, ['scripts/build-frontend.cjs'], { stdio: 'inherit' });
    if (web) buildWeb(); else buildTauri();
    const timeout = { timeoutMessage: 'Device UI test timeout', onTimeout: pid => sampleHungApp(pid, artifactName(frontend, 'device-ui')) };
    const code = await (web ? launchWeb(root, timeout) : launchTauri(root, timeout));
    const result = JSON.parse(await fs.readFile(path.join(root, 'result.json'), 'utf8'));
    await fs.mkdir('artifacts', { recursive: true });
    await fs.writeFile(path.join('artifacts', artifactName(frontend, 'device-smoke.json')), JSON.stringify(result, null, 2));
    if (code !== 0 || !result.ok) throw new Error(result.error || 'Device test failed');
    if (web) {
      // The host key accepted in the page is remembered, exactly as the desktop's native prompt remembers it.
      const trusted = JSON.parse(await fs.readFile(path.join(root, 'profile', 'connections.json'), 'utf8')).hosts || {};
      if (trusted[`[127.0.0.1]:${profiles[1].port}`] !== profiles[1].fingerprint) throw new Error('The host key accepted in the page was not remembered');
    }
    // History is recorded in the isolated profile, not the real application data directory.
    const stored = await fs.readdir(path.join(root, 'profile', 'history'));
    if (!stored.some(name => name.startsWith('profile-'))) throw new Error('Desktop history was not stored in the smoke profile');
    const a = docker('exec', containers[0], 'cat', '/home/fixture/Desktop/device.txt');
    const b = docker('exec', containers[1], 'cat', '/home/fixture/Desktop/device.txt');
    if (a !== 'A edited' || b !== 'B original') throw new Error(`Write isolation failed: ${a} / ${b}`);
    console.log(web ? 'Device UI (headless Chrome) passed:' : 'Device UI passed:', result.tests.join(', '));
    execFileSync(process.execPath, ['scripts/test-mcp.cjs'], { stdio: 'inherit', env: { ...process.env, PROJECTION_MCP_FIXTURE: JSON.stringify(profiles) } });
  } catch (error) {
    printSmokeProgress(root);
    if (!web) explainHiddenWindow(root);
    throw error;
  } finally {
    keepSmokeProgress(root);
    for (const name of containers.reverse()) docker('rm', '-f', name);
    await fs.rm(root, { recursive: true, force: true });
  }
})().catch(error => { console.error(error); process.exitCode = 1; });

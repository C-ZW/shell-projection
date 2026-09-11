// Real OpenSSH + BusyBox integration. Publishes only to the host loopback interface.
const { execFileSync, spawn } = require('node:child_process');
const net = require('node:net');
const image = 'shell-projection-ssh-test:local';
const name = `shell-projection-ssh-test-${process.pid}`;
const docker = (...args) => execFileSync('docker', args, { encoding: 'utf8' }).trim();
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
async function ready(port) {
  for (let attempt = 0; attempt < 60; attempt++) {
    const ok = await new Promise(resolve => {
      const socket = net.connect(port, '127.0.0.1');
      let banner = '';
      const done = value => { socket.destroy(); resolve(value); };
      socket.setTimeout(1000, () => done(false));
      socket.on('error', () => done(false));
      socket.on('data', data => { banner += data; if (banner.includes('SSH-2.0-')) done(true); });
      socket.on('end', () => done(false));
    });
    if (ok) return;
    await sleep(500);
  }
  throw new Error('OpenSSH did not become ready');
}
(async () => {
  let created = false;
  try {
    execFileSync('docker', ['build', '-t', image, 'tests/ssh'], { stdio: 'inherit' });
    docker('run', '-d', '--rm', '--name', name, '-p', '127.0.0.1::22', image);
    created = true;
    const port = Number(docker('port', name, '22/tcp').split(':').pop());
    await ready(port);
    console.log(`Testing real OpenSSH at 127.0.0.1:${port}`);
    const status = await new Promise((resolve, reject) => {
      const child = spawn('cargo', ['test', '--locked', '-p', 'shell-projection-core', '--test', 'ssh_docker', '--', '--ignored', '--nocapture'], {
        stdio: 'inherit', env: { ...process.env, PROJECTION_SSH_TEST_PORT: String(port) },
      });
      child.on('error', reject);
      child.on('exit', code => resolve(code ?? 1));
    });
    if (status) throw new Error(`SSH tests exited ${status}`);
  } finally {
    if (created) docker('rm', '-f', name);
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });

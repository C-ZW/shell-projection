// Test-only loopback SSH server. Never bundled with the Rust desktop.
const { Server } = require('ssh2');
const { generateKeyPairSync } = require('node:crypto');
const { spawn } = require('node:child_process');
const key = generateKeyPairSync('rsa', { modulusLength: 2048 }).privateKey.export({ type: 'pkcs1', format: 'pem' });
const clients = new Set();
// Test control drops the raw socket without sending an SSH disconnect packet.
process.stdin.on('data', () => { for (const client of clients) client._sock.destroy(); });
const server = new Server({ hostKeys: [key] }, client => {
  clients.add(client); client.on('close', () => clients.delete(client));
  client.on('error', () => {});
  client.on('authentication', ctx => ctx.method === 'password' && ctx.username === 'fixture' && ctx.password === 'test-only' ? ctx.accept() : ctx.reject());
  client.on('ready', () => client.on('session', accept => {
    const session = accept();
    const run = (channel, args) => {
      const child = spawn('/bin/sh', args);
      channel.on('error', () => {});
      channel.pipe(child.stdin); child.stdout.on('data', chunk => channel.write(chunk)); child.stderr.on('data', chunk => channel.stderr.write(chunk));
      child.stdin.on('error', () => {});
      channel.on('close', () => child.kill());
      child.on('close', code => { if (!channel.destroyed) { channel.exit(code ?? 1); channel.end(); } });
    };
    session.on('pty', accept => accept());
    session.on('window-change', accept => accept?.());
    session.on('shell', accept => run(accept(), []));
    session.on('exec', (accept, _reject, info) => run(accept(), ['-c', info.command]));
  }));
});
server.listen(0, '127.0.0.1', () => console.log(server.address().port));

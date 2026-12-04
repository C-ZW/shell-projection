// A real stdio MCP client + disposable OpenSSH target. No local driver or GUI.
const { execFileSync, spawn } = require('node:child_process');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const net = require('node:net');
const readline = require('node:readline');
const docker = (...args) => execFileSync('docker', args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const check = (condition, message) => { if (!condition) throw new Error(message); };
(async () => {
  const name = `projection-mcp-ssh-${process.pid}`;
  const sockets = new Set(), pending = new Map(), tests = [];
  let created = false, proxy, child, lines, sequence = 0, failure, appDir;
  try {
    // The MCP process writes device history and the HTML App catalog under its app directory: keep that out of the real one.
    appDir = await fs.mkdtemp(path.join(os.tmpdir(), 'projection-mcp-ssh-'));
    if (!process.env.PROJECTION_MCP_BINARY) execFileSync('cargo', ['build', '--locked', '-p', 'shell-projection-mcp'], { stdio: 'inherit' });
    execFileSync('docker', ['build', '-t', 'shell-projection-ssh-test:local', 'tests/ssh'], { stdio: 'inherit' });
    docker('run', '-d', '--rm', '--name', name, '-p', '127.0.0.1::22', 'shell-projection-ssh-test:local', 'sh', '-c', 'ssh-keygen -A && exec /usr/sbin/sshd -D -e -h /etc/ssh/ssh_host_ed25519_key'); created = true;
    let fingerprint;
    for (let i = 0; i < 60; i++) {
      try {
        fingerprint = docker('exec', name, 'ssh-keygen', '-lf', '/etc/ssh/ssh_host_ed25519_key.pub', '-E', 'sha256').split(' ')[1];
        if (docker('exec', name, 'sh', '-c', 'nc -w 1 127.0.0.1 22 </dev/null').includes('SSH-2.0-')) break;
      } catch { /* Wait for this isolated fixture, never a user's host. */ }
      fingerprint = undefined; await sleep(250);
    }
    check(fingerprint?.startsWith('SHA256:'), 'OpenSSH fixture did not become ready');
    const port = Number(docker('port', name, '22/tcp').split(':').pop());
    proxy = net.createServer(client => {
      const upstream = net.connect(port, '127.0.0.1');
      for (const socket of [client, upstream]) { sockets.add(socket); socket.on('error', () => {}); socket.on('close', () => sockets.delete(socket)); }
      client.pipe(upstream).pipe(client); client.on('close', () => upstream.destroy()); upstream.on('close', () => client.destroy());
    });
    await new Promise((resolve, reject) => { proxy.once('error', reject); proxy.listen(0, '127.0.0.1', resolve); });
    child = spawn(path.resolve(process.env.PROJECTION_MCP_BINARY || 'target/debug/shell-projection-mcp'), [], { env: { ...process.env, SHELL_PROJECTION_APP_DIR: path.join(appDir, 'apps') }, stdio: ['pipe', 'pipe', 'inherit'] });
    const failPending = error => { for (const request of pending.values()) { clearTimeout(request.timer); request.reject(error); } pending.clear(); };
    child.on('error', failPending); child.on('exit', code => failPending(new Error(`MCP exited: ${code}`)));
    child.stdin.on('error', failPending);
    lines = readline.createInterface({ input: child.stdout });
    lines.on('line', line => {
      let response; try { response = JSON.parse(line); } catch { failPending(new Error('MCP emitted non-JSON stdout')); return; }
      const request = pending.get(response.id); if (request) { pending.delete(response.id); clearTimeout(request.timer); request.resolve(response); }
    });
    const call = (method, params) => new Promise((resolve, reject) => {
      const id = ++sequence; const timer = setTimeout(() => { pending.delete(id); reject(new Error(`MCP timeout: ${method}`)); }, 45000);
      pending.set(id, { resolve, reject, timer }); child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });
    const tool = async (name, args) => {
      const response = await call('tools/call', { name, arguments: args });
      check(!response.error, `Protocol error calling ${name}`); return response.result;
    };
    const data = result => { check(!result.isError, result.structuredContent?.error?.message || 'MCP operation failed'); return result.structuredContent.data; };
    check((await call('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'headless-acceptance', version: '1' } })).result.protocolVersion === '2025-11-25', 'MCP initialize');
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
    const tools = (await call('tools/list')).result.tools;
    check(tools.some(tool => tool.name === 'operations_list') && tools.some(tool => tool.name === 'device_write'), 'Tool discovery');
    tests.push('stdio initialization and discovery without GUI');
    const config = { type: 'ssh', host: '127.0.0.1', port: proxy.address().port, username: 'fixture', auth: 'password', password: 'test-only', fingerprint };
    const session = data(await tool('session_connect', config)).session;
    for (const fingerprint of ['SHA256:INCORRECT', undefined]) {
      const rejected = await tool('session_connect', { ...config, fingerprint });
      check(rejected.isError && rejected.structuredContent.error.code === 'INVALID_REQUEST', 'Reusing SSH requires the matching verified fingerprint');
    }
    const malformedPort = await tool('session_connect', { ...config, port: String(config.port) });
    check(malformedPort.isError && malformedPort.structuredContent.error.code === 'INVALID_REQUEST', 'String port cannot reuse a session or select a default endpoint');
    const reused = data(await tool('session_connect', config)).session;
    check(reused.id === session.id && reused.generation === session.generation, 'Matching fingerprint preserves the existing connection');
    tests.push('SSH fingerprint and numeric input validation before session reuse');
    const catalog = data(await tool('operations_list', { session }));
    check(catalog.operations.some(op => op.descriptor.operation === 'files.write' && op.capability.supported), 'Discover writable files');
    check(catalog.operations.find(op => op.descriptor.operation === 'files.read').descriptor.inputSchema.type === 'string', 'Discover read input shape');
    const invoke = async (source, operation, input, reference = session) => tool(source, { apiVersion: 1, session: reference, operation, input });
    const root = `/home/fixture/mcp-acceptance-${process.pid}`, file = `${root}/device.conf`;
    data(await invoke('device_write', 'files.mkdir', root));
    data(await invoke('device_write', 'files.create', { path: file, content: 'mode=headless\n' }));
    data(await invoke('device_write', 'files.create', { path: '/home/fixture/outside.conf', content: 'mode=headless\n' }));
    const found = data(await invoke('device_read', 'files.search', { root, query: 'mode=headless', mode: 'content', recursive: true }));
    check(found.entries.length === 1 && found.entries[0].path === file, 'Search stays within requested folder');
    const original = data(await invoke('device_read', 'files.read', file));
    data(await invoke('device_write', 'files.write', { path: file, version: original.version, content: 'mode=verified\n' }));
    check(data(await invoke('device_read', 'files.read', file)).content === 'mode=verified\n', 'Read back the actual write');
    tests.push('connect, discover, search, versioned edit, verify');
    const conflict = await invoke('device_write', 'files.write', { path: file, version: original.version, content: 'must not overwrite\n' });
    check(conflict.isError && conflict.structuredContent.error.code === 'CONFLICT', 'Stale version rejects write');
    check(data(await invoke('device_read', 'files.read', file)).content === 'mode=verified\n', 'Conflict preserves target');
    const invalid = await invoke('device_read', 'files.read', { path: file });
    check(invalid.isError && invalid.structuredContent.error.code === 'INVALID_REQUEST', 'Wrong input shape is actionable');
    check((await invoke('device_read', 'files.create', { path: `${root}/wrong-source` })).isError, 'Read/write source separation');
    check(!(data(await invoke('device_read', 'files.stat', `${root}/wrong-source`))).exists, 'Wrong source has no write side effect');
    tests.push('conflicts, actionable errors, and source separation');
    const destination = `${root}/copy`; data(await invoke('device_write', 'files.mkdir', destination));
    data(await tool('files_transfer', { source: session, destination: session, input: { paths: [file], directory: destination, conflict: 'error', cut: false } }));
    check(data(await invoke('device_read', 'files.read', `${destination}/device.conf`)).content === 'mode=verified\n', 'SSH transfer readback');
    tests.push('file transfer without a local session');
    for (const socket of sockets) socket.destroy();
    check((await invoke('device_read', 'files.read', file)).isError, 'Socket loss fails current operation');
    check(data(await tool('session_list', {})).find(entry => entry.session.id === session.id).state === 'disconnected', 'Disconnected state');
    const renewed = data(await tool('session_connect', config)).session;
    check(renewed.id === session.id && renewed.generation !== session.generation, 'Direct reconnect gets a new generation');
    const stale = await invoke('device_write', 'files.write', { path: file, version: original.version, content: 'stale\n' });
    check(stale.isError && stale.structuredContent.error.code === 'STALE_SESSION', 'Stale session cannot write');
    check(data(await invoke('device_read', 'files.read', file, renewed)).content === 'mode=verified\n', 'Reconnect preserves device data');
    tests.push('abrupt disconnect, direct reconnect, stale generation protection');
    data(await tool('session_disconnect', { session: renewed }));
    console.log(`Headless MCP SSH passed: ${tests.join(', ')}`);
  } catch (error) { failure = error; throw error; }
  finally {
    for (const request of pending.values()) clearTimeout(request.timer);
    lines?.close(); child?.stdin.end(); child?.kill();
    for (const socket of sockets) socket.destroy();
    if (proxy) await new Promise(resolve => proxy.close(resolve));
    if (created) docker('rm', '-f', name);
    if (appDir) await fs.rm(appDir, { recursive: true, force: true });
    await fs.mkdir('artifacts', { recursive: true });
    await fs.writeFile('artifacts/mcp-ssh-smoke.json', JSON.stringify({ ok: !failure, tests, ...(failure ? { error: failure.message } : {}) }, null, 2) + '\n');
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });

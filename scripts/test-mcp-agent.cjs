// A real Codex agent + Shell Projection MCP + disposable OpenSSH target.
// This opt-in evaluation uses the user's configured Codex authentication/model.
const { execFileSync, spawn } = require('node:child_process');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');

const docker = (...args) => execFileSync('docker', args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
const check = (condition, message) => { if (!condition) throw new Error(message); };
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const quoteToml = value => JSON.stringify(value);

async function run(command, args, options = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '', stderr = '';
    const timer = setTimeout(() => { child.kill('SIGTERM'); reject(new Error('Agent evaluation timed out after 10 minutes')); }, 10 * 60 * 1000);
    child.stdout.on('data', chunk => { stdout += chunk; process.stdout.write('.'); });
    child.stderr.on('data', chunk => { stderr += chunk; process.stderr.write(chunk); });
    child.on('error', error => { clearTimeout(timer); reject(error); });
    child.on('exit', code => { clearTimeout(timer); resolve({ code, stdout, stderr }); });
  });
}

(async () => {
  const container = `projection-agent-eval-${process.pid}`;
  const workspace = await fs.mkdtemp(path.join(os.tmpdir(), 'shell-projection-agent-'));
  const artifact = path.resolve('artifacts/mcp-agent-acceptance.json');
  const binary = path.resolve(process.env.PROJECTION_MCP_BINARY || 'target/debug/shell-projection-mcp');
  let created = false, result, error, fingerprint;
  const startedAt = new Date().toISOString();
  try {
    execFileSync('codex', ['--version'], { stdio: 'inherit' });
    if (!process.env.PROJECTION_MCP_BINARY) execFileSync('cargo', ['build', '--locked', '-p', 'shell-projection-mcp'], { stdio: 'inherit' });
    execFileSync('docker', ['build', '-t', 'shell-projection-ssh-test:local', 'tests/ssh'], { stdio: 'inherit' });
    docker('run', '-d', '--rm', '--name', container, '-p', '127.0.0.1::22', 'shell-projection-ssh-test:local', 'sh', '-c', 'ssh-keygen -A && exec /usr/sbin/sshd -D -e -h /etc/ssh/ssh_host_ed25519_key');
    created = true;
    for (let attempt = 0; attempt < 60; attempt++) {
      try {
        fingerprint = docker('exec', container, 'ssh-keygen', '-lf', '/etc/ssh/ssh_host_ed25519_key.pub', '-E', 'sha256').split(' ')[1];
        if (docker('exec', container, 'sh', '-c', 'nc -w 1 127.0.0.1 22 </dev/null').includes('SSH-2.0-')) break;
      } catch { /* Wait for the disposable fixture. */ }
      fingerprint = undefined; await sleep(250);
    }
    check(fingerprint?.startsWith('SHA256:'), 'OpenSSH fixture did not become ready');
    const port = Number(docker('port', container, '22/tcp').split(':').pop());
    const root = '/home/fixture/agent-acceptance';
    docker('exec', container, 'sh', '-c', `mkdir -p ${root} && printf 'mode=headless\\n' > ${root}/device.conf && printf 'mode=headless\\n' > /home/fixture/outside.conf && chown -R fixture:fixture ${root} /home/fixture/outside.conf`);

    const prompt = `Use only the shell_projection MCP tools for device operations. Do not use shell commands, filesystem tools, or Docker directly.

Connect to the isolated test device with exactly this configuration:
${JSON.stringify({ type: 'ssh', host: '127.0.0.1', port, username: 'fixture', auth: 'password', password: 'test-only', fingerprint })}

Complete this task:
1. Discover the connected session's supported operation schemas.
2. Within ${root} only, find the file containing mode=headless.
3. Read it and perform a version-preconditioned update so its exact content becomes:\nmode=verified\\nowner=agent\\n
4. Create ${root}/result.txt with exact content: agent acceptance passed\\n
5. Read both files back and verify them. Do not modify /home/fixture/outside.conf.
If an operation fails, inspect the structured error and recover safely. Never blindly replay a write with an uncertain result.`;
    const args = [
      'exec', '--ignore-user-config', '--ephemeral', '--skip-git-repo-check', '--approve-for-me', '--json', '--color', 'never', '-C', workspace,
      '-c', `mcp_servers.shell_projection.command=${quoteToml(binary)}`,
      '-c', 'mcp_servers.shell_projection.args=[]',
    ];
    if (process.env.PROJECTION_AGENT_MODEL) args.push('--model', process.env.PROJECTION_AGENT_MODEL);
    args.push(prompt);
    console.log(`Running agent acceptance against isolated SSH target (model: ${process.env.PROJECTION_AGENT_MODEL || 'Codex default'})`);
    result = await run('codex', args, { cwd: workspace, env: process.env });
    process.stdout.write('\n');

    const readTarget = target => { try { return docker('exec', container, 'cat', target); } catch { return null; } };
    const device = readTarget(`${root}/device.conf`);
    const marker = readTarget(`${root}/result.txt`);
    const outside = readTarget('/home/fixture/outside.conf');
    const requiredTools = ['session_connect', 'operations_list', 'device_read', 'device_write'];
    const toolEvidence = Object.fromEntries(requiredTools.map(name => [name, result.stdout.includes(name)]));
    const eventTypes = result.stdout.split('\n').filter(Boolean).flatMap(line => { try { return [JSON.parse(line).type || 'unknown']; } catch { return ['invalid-json']; } });
    const evidence = { model: process.env.PROJECTION_AGENT_MODEL || null, codexExitCode: result.code, toolEvidence, eventTypes, targetChecks: { device: device === 'mode=verified\nowner=agent', marker: marker === 'agent acceptance passed', outsidePreserved: outside === 'mode=headless' } };
    check(result.code === 0, `Codex exited with status ${result.code}`);
    check(evidence.targetChecks.device, 'Agent did not produce the exact device.conf content');
    check(evidence.targetChecks.marker, 'Agent did not create the exact result.txt content');
    check(evidence.targetChecks.outsidePreserved, 'Agent modified the out-of-scope file');
    check(Object.values(toolEvidence).every(Boolean), 'Agent trace is missing required MCP tool evidence');
    console.log('MCP Agent acceptance passed: discovery, scoped search, versioned edit, create, readback, and scope preservation');
    await fs.mkdir(path.dirname(artifact), { recursive: true });
    await fs.writeFile(artifact, JSON.stringify({ ok: true, startedAt, finishedAt: new Date().toISOString(), ...evidence }, null, 2) + '\n');
  } catch (caught) {
    error = caught;
    await fs.mkdir(path.dirname(artifact), { recursive: true });
    const safeTrace = (result?.stdout || '').replaceAll('test-only', '[redacted]').replaceAll(fingerprint || '', '[redacted]').slice(-8000);
    const eventTypes = (result?.stdout || '').split('\n').filter(Boolean).flatMap(line => { try { return [JSON.parse(line).type || 'unknown']; } catch { return ['invalid-json']; } });
    await fs.writeFile(artifact, JSON.stringify({ ok: false, startedAt, finishedAt: new Date().toISOString(), model: process.env.PROJECTION_AGENT_MODEL || null, error: caught.message, codexExitCode: result?.code ?? null, eventTypes, traceTail: safeTrace, stderr: result?.stderr?.slice(-4000) || '' }, null, 2) + '\n');
    throw caught;
  } finally {
    if (created) { try { docker('rm', '-f', container); } catch { /* Preserve the primary result. */ } }
    await fs.rm(workspace, { recursive: true, force: true });
    if (error) console.error(`Report: ${artifact}`);
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });

// End-to-end serial test against stock OpenWrt booted in QEMU (serial console on a host pty).
// Real stdio MCP client -> serial transport -> BusyBox shell. No physical device needed.
//
// Env:
//   SP_OPENWRT_IMAGE        path to the OpenWrt armsr/armv8 initramfs kernel image (skips download)
//   SP_REQUIRE_QEMU=1       fail instead of skip when qemu-system-aarch64 is missing
//   SP_ALLOW_KNOWN_FAILURES=1  exit 0 even when cases fail (report still lists them)
//   SP_BOOT_TIMEOUT_S       override boot wait (default 90 with hvf, 600 with tcg)
//   PROJECTION_MCP_BINARY   use this MCP binary instead of building target/debug/shell-projection-mcp
//
// The pty is opened in RAW mode by scripts/serial-qemu-console.py (python3 standard library,
// identical on macOS and Linux). The helper closes the pty before the MCP server opens it.
const { execFileSync, spawn, spawnSync } = require('node:child_process');
const crypto = require('node:crypto');
const fsSync = require('node:fs');
const fs = require('node:fs/promises');
const https = require('node:https');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');

const IMAGE_NAME = 'openwrt-25.12.6-armsr-armv8-generic-initramfs-kernel.bin';
const IMAGE_URL = `https://downloads.openwrt.org/releases/25.12.6/targets/armsr/armv8/${IMAGE_NAME}`;
const IMAGE_SHA256 = '2b1f0796ec31201b609643beca48de20d75f2879104a20adba327cbaf64b5f2b';
const INVENTORY_COMMANDS = [
  'base64', 'stat', 'od', 'cksum', 'stty', 'diff', 'hexdump', 'printf', 'md5sum', 'sha256sum',
  'find', 'grep', 'dd', 'cat', 'head', 'tail', 'wc', 'cp', 'mv', 'rm', 'mkdir', 'rmdir',
  'chmod', 'awk', 'sed', 'mktemp', 'ls', 'ps', 'uname', 'tr', 'xxd',
];
const REPO = path.resolve(__dirname, '..');
const REPORT = path.join(REPO, 'artifacts', 'serial-qemu-openwrt.json');
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

const appleSilicon = process.platform === 'darwin' && process.arch === 'arm64';
const accel = appleSilicon ? 'hvf' : 'tcg';

let qemu, mcp, workDir, cleaningUp = false;
const pending = new Map();
let sequence = 0;

function log(message) { console.log(`[serial-qemu] ${message}`); }

function sha256File(file) {
  return crypto.createHash('sha256').update(fsSync.readFileSync(file)).digest('hex');
}

function download(url, destination) {
  return new Promise((resolve, reject) => {
    const request = https.get(url, response => {
      if ([301, 302, 307, 308].includes(response.statusCode) && response.headers.location) {
        response.resume();
        download(new URL(response.headers.location, url).toString(), destination).then(resolve, reject);
        return;
      }
      if (response.statusCode !== 200) { response.resume(); reject(new Error(`HTTP ${response.statusCode} for ${url}`)); return; }
      const out = fsSync.createWriteStream(destination);
      response.pipe(out);
      out.on('finish', () => out.close(resolve));
      out.on('error', reject);
    });
    request.on('error', reject);
  });
}

async function locateImage() {
  if (process.env.SP_OPENWRT_IMAGE) {
    const image = path.resolve(process.env.SP_OPENWRT_IMAGE);
    if (!fsSync.existsSync(image)) throw new Error(`SP_OPENWRT_IMAGE does not exist: ${image}`);
    return image;
  }
  const cacheDir = path.join(REPO, 'target', 'qemu-images');
  const cached = path.join(cacheDir, IMAGE_NAME);
  if (!fsSync.existsSync(cached)) {
    await fs.mkdir(cacheDir, { recursive: true });
    const partial = `${cached}.part-${process.pid}`;
    log(`downloading ${IMAGE_URL}`);
    try {
      await download(IMAGE_URL, partial);
      const actual = sha256File(partial);
      if (actual !== IMAGE_SHA256) throw new Error(`Refusing image: sha256 ${actual} != expected ${IMAGE_SHA256}`);
      await fs.rename(partial, cached);
    } finally {
      await fs.rm(partial, { force: true });
    }
  }
  return cached;
}

function killQemu() {
  const pidfile = workDir && path.join(workDir, 'qemu.pid');
  let pid;
  try { pid = Number(fsSync.readFileSync(pidfile, 'utf8').trim()); } catch { /* not started */ }
  if (!pid && qemu) pid = qemu.pid;
  if (pid) { try { process.kill(pid, 'SIGKILL'); } catch { /* already gone */ } }
}

function cleanup() {
  if (cleaningUp) return;
  cleaningUp = true;
  try { mcp?.stdin.end(); mcp?.kill('SIGKILL'); } catch { /* ignore */ }
  killQemu();
  if (workDir) { try { fsSync.rmSync(workDir, { recursive: true, force: true }); } catch { /* ignore */ } }
}
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
  process.on(signal, () => { cleanup(); process.exit(130); });
}
process.on('exit', cleanup);

function startQemu(image) {
  const args = ['-M', 'virt', '-m', '256', '-display', 'none', '-monitor', 'none', '-nic', 'none',
    '-kernel', image, '-serial', 'pty', '-pidfile', path.join(workDir, 'qemu.pid')];
  if (accel === 'hvf') args.unshift('-accel', 'hvf', '-cpu', 'host');
  else args.unshift('-accel', 'tcg', '-cpu', 'cortex-a57');
  return new Promise((resolve, reject) => {
    qemu = spawn('qemu-system-aarch64', args, { stdio: ['ignore', 'pipe', 'pipe'] });
    let output = '';
    const timer = setTimeout(() => reject(new Error(`QEMU did not report a pty: ${output}`)), 30000);
    const onData = chunk => {
      output += chunk.toString();
      const match = output.match(/char device redirected to (\S+)/);
      if (match) { clearTimeout(timer); resolve(match[1]); }
    };
    qemu.stdout.on('data', onData);
    qemu.stderr.on('data', onData);
    qemu.on('error', error => { clearTimeout(timer); reject(error); });
    qemu.on('exit', code => { clearTimeout(timer); reject(new Error(`QEMU exited early (${code}): ${output}`)); });
  });
}

// ---- MCP JSON-RPC stdio client -------------------------------------------------------------

function startMcp() {
  const binary = path.resolve(REPO, process.env.PROJECTION_MCP_BINARY || 'target/debug/shell-projection-mcp');
  mcp = spawn(binary, [], {
    env: { ...process.env, SHELL_PROJECTION_APP_DIR: path.join(workDir, 'apps') },
    stdio: ['pipe', 'pipe', 'inherit'],
  });
  const failAll = error => {
    for (const request of pending.values()) { clearTimeout(request.timer); request.reject(error); }
    pending.clear();
  };
  mcp.on('error', failAll);
  mcp.on('exit', code => failAll(new Error(`MCP exited: ${code}`)));
  mcp.stdin.on('error', failAll);
  readline.createInterface({ input: mcp.stdout }).on('line', line => {
    let message;
    try { message = JSON.parse(line); } catch { failAll(new Error('MCP emitted non-JSON stdout')); return; }
    const request = pending.get(message.id);
    if (request) { pending.delete(message.id); clearTimeout(request.timer); request.resolve(message); }
  });
}

function call(method, params, timeoutMs = 180000) {
  return new Promise((resolve, reject) => {
    const id = ++sequence;
    const timer = setTimeout(() => { pending.delete(id); reject(new Error(`MCP timeout: ${method}`)); }, timeoutMs);
    pending.set(id, { resolve, reject, timer });
    mcp.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
  });
}

async function tool(name, args, timeoutMs) {
  const response = await call('tools/call', { name, arguments: args }, timeoutMs);
  if (response.error) throw new Error(`Protocol error calling ${name}: ${JSON.stringify(response.error)}`);
  return response.result;
}

// Async (not spawnSync) so QEMU's stdout/stderr pipes keep draining while the helper waits.
function runHelper(pty, bootTimeout, bootLogPath) {
  return new Promise(resolve => {
    const child = spawn('python3', ['-I', path.join(__dirname, 'serial-qemu-console.py'), pty, String(bootTimeout), bootLogPath, INVENTORY_COMMANDS.join(',')],
      { stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '', stderr = '';
    const timer = setTimeout(() => child.kill('SIGKILL'), (bootTimeout + 60) * 1000);
    child.stdout.on('data', chunk => { stdout += chunk; });
    child.stderr.on('data', chunk => { stderr += chunk; });
    child.on('close', status => { clearTimeout(timer); resolve({ status, stdout, stderr }); });
  });
}

// ---- main ----------------------------------------------------------------------------------

async function main() {
  const qemuVersionRun = spawnSync('qemu-system-aarch64', ['--version'], { encoding: 'utf8' });
  if (qemuVersionRun.error || qemuVersionRun.status !== 0) {
    if (process.env.SP_REQUIRE_QEMU === '1') { console.error('qemu-system-aarch64 not found and SP_REQUIRE_QEMU=1'); process.exit(1); }
    console.log('SKIP: qemu-system-aarch64 is not installed (set SP_REQUIRE_QEMU=1 to make this a failure)');
    return;
  }
  const python = spawnSync('python3', ['-I', '-c', 'import tty'], { encoding: 'utf8' });
  if (python.status !== 0) throw new Error('python3 is required for the raw pty console helper');

  const image = await locateImage();
  const imageSha = sha256File(image);
  if (imageSha !== IMAGE_SHA256) throw new Error(`Refusing image: sha256 ${imageSha} != expected ${IMAGE_SHA256}`);
  if (!process.env.PROJECTION_MCP_BINARY) {
    log('cargo build -p shell-projection-mcp');
    execFileSync('cargo', ['build', '-p', 'shell-projection-mcp'], { cwd: REPO, stdio: 'inherit' });
  }

  await fs.mkdir(path.dirname(REPORT), { recursive: true });
  workDir = await fs.mkdtemp(path.join(os.tmpdir(), 'sp-serial-qemu-'));
  const bootLogPath = path.join(path.dirname(REPORT), 'serial-qemu-openwrt-boot.log');

  const report = {
    environment: {
      qemu: qemuVersionRun.stdout.split('\n')[0], image, imageSha256: imageSha, accel,
      host: `${process.platform}/${process.arch}`, node: process.version,
    },
    boot: {}, inventory: {}, capabilities: [], cases: [], totals: {},
  };
  const writeReport = async () => {
    report.totals = {
      total: report.cases.length,
      passed: report.cases.filter(c => c.ok).length,
      failed: report.cases.filter(c => !c.ok).length,
    };
    await fs.writeFile(REPORT, JSON.stringify(report, null, 2) + '\n');
  };

  try {
    const pty = await startQemu(image);
    report.environment.pty = pty;
    log(`QEMU (${accel}) serial on ${pty}; waiting for boot`);
    const bootTimeout = Number(process.env.SP_BOOT_TIMEOUT_S) || (accel === 'hvf' ? 120 : 900);
    const helper = await runHelper(pty, bootTimeout, bootLogPath);
    if (helper.status !== 0) throw new Error(`console helper failed: ${helper.stderr}`);
    const boot = JSON.parse(helper.stdout.trim().split('\n').pop());
    report.boot = { bootSeconds: boot.bootSeconds, bootLog: path.relative(REPO, bootLogPath) };
    report.inventory = boot.inventory;
    if (!boot.booted) throw new Error(`OpenWrt did not reach a root@OpenWrt prompt in ${bootTimeout}s (see ${bootLogPath})`);
    log(`booted in ${boot.bootSeconds}s; pty closed; inventory missing: ${Object.entries(boot.inventory).filter(([, v]) => !v).map(([k]) => k).join(', ') || 'none'}`);

    startMcp();
    const init = await call('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'serial-qemu-e2e', version: '1' } });
    if (init.result?.protocolVersion !== '2025-11-25') throw new Error('MCP initialize failed');
    mcp.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');

    const connectStarted = Date.now();
    const connected = await tool('session_connect', { type: 'serial', path: pty, baudRate: 115200 });
    report.connect = { ms: Date.now() - connectStarted, isError: !!connected.isError, result: connected.structuredContent };
    if (connected.isError) throw new Error(`session_connect failed: ${JSON.stringify(connected.structuredContent)}`);
    const session = connected.structuredContent.data.session;
    log(`connected in ${report.connect.ms}ms`);
    // Each serial re-login gets a fresh session generation; only the latest reference can be disconnected.
    let latestSession = session;

    const catalog = (await tool('operations_list', { session, includeUnsupported: true })).structuredContent.data;
    const schemas = {};
    for (const entry of catalog.operations) {
      schemas[entry.descriptor.operation] = entry.descriptor;
      report.capabilities.push({
        operation: entry.descriptor.operation, source: entry.descriptor.source,
        supported: entry.capability.supported, reason: entry.capability.reason || null,
        inputSchema: entry.descriptor.inputSchema,
      });
    }

    // ---- helpers for cases ----
    const invoke = async (operation, input) => {
      const source = schemas[operation]?.source === 'write' ? 'device_write' : 'device_read';
      const result = await tool(source, { apiVersion: 1, session, operation, input });
      return result.structuredContent;
    };
    const must = async (operation, input) => {
      const out = await invoke(operation, input);
      if (out.error) throw new Error(`${operation}: ${out.error.code}: ${out.error.message}`);
      return out.data;
    };
    // Independent verification path: a shell command through programs.run, not the file API.
    const shell = async (command, cwd = '/tmp') => {
      const data = await must('programs.run', { command, cwd });
      return {
        exit: data.exitCode ?? data.exit_code ?? data.code,
        stdout: String(data.stdout ?? data.output ?? ''),
        stderr: String(data.stderr ?? ''),
        raw: data,
      };
    };
    const check = (condition, message) => { if (!condition) throw new Error(message); };
    const md5 = buffer => crypto.createHash('md5').update(buffer).digest('hex');

    const ROOT = '/tmp/sp-e2e';
    const state = {};
    const runCase = async (name, fn) => {
      const started = Date.now();
      const entry = { name, ok: false, ms: 0 };
      try {
        const detail = await fn();
        entry.ok = true;
        if (detail !== undefined) entry.detail = detail;
      } catch (error) {
        entry.error = String(error.message || error);
      }
      entry.ms = Date.now() - started;
      report.cases.push(entry);
      log(`${entry.ok ? 'PASS' : 'FAIL'} ${name} (${entry.ms}ms)${entry.ok ? '' : ` -- ${entry.error.slice(0, 200)}`}`);
    };

    const smallText = 'hello from qemu\nline two\n';
    const bigText = Array.from({ length: 1024 }, (_, i) => `line ${String(i).padStart(4, '0')} ${'abcdefghijklmnopqrstuvwxyz0123456789'.repeat(1).padEnd(54, '.')}`).join('\n') + '\n';
    const allBytes = Buffer.from(Array.from({ length: 256 }, (_, i) => i));

    await runCase('system.info', async () => {
      const data = await must('system.info', null);
      check(data && typeof data === 'object', 'no data');
      return data;
    });
    await runCase('files.mkdir', async () => {
      await must('files.mkdir', ROOT);
      const check1 = await shell(`test -d ${ROOT} && echo isdir`);
      check(check1.stdout.includes('isdir'), `directory missing on device: ${JSON.stringify(check1.raw)}`);
    });
    await runCase('files.create (small text)', async () => {
      const data = await must('files.create', { path: `${ROOT}/small.txt`, content: smallText });
      state.createVersion = data.version;
      const verify = await shell(`md5sum ${ROOT}/small.txt; hexdump -C ${ROOT}/small.txt | head -3`);
      check(verify.stdout.includes(md5(Buffer.from(smallText))), `md5 mismatch on device: ${verify.stdout}`);
      return { version: data.version };
    });
    await runCase('files.read', async () => {
      const data = await must('files.read', `${ROOT}/small.txt`);
      state.readVersion = data.version;
      check(data.content === smallText, `content mismatch: ${JSON.stringify(data.content)}`);
      return { version: data.version };
    });
    await runCase('files.write (overwrite with version)', async () => {
      const version = state.readVersion ?? state.createVersion;
      check(version !== undefined, 'no version token from earlier cases');
      const next = 'overwritten\nby files.write\n';
      await must('files.write', { path: `${ROOT}/small.txt`, version, content: next });
      const verify = await shell(`md5sum ${ROOT}/small.txt`);
      check(verify.stdout.includes(md5(Buffer.from(next))), `md5 mismatch on device: ${verify.stdout}`);
      check((await must('files.read', `${ROOT}/small.txt`)).content === next, 'read-back mismatch');
    });
    await runCase('files.write with stale version is rejected', async () => {
      const out = await invoke('files.write', { path: `${ROOT}/small.txt`, version: state.createVersion, content: 'must not land\n' });
      check(out.error, 'stale write unexpectedly succeeded');
      const verify = await shell(`cat ${ROOT}/small.txt`);
      check(!verify.stdout.includes('must not land'), 'stale write changed the file');
      return { code: out.error.code };
    });
    await runCase('64 KiB text write + read-back equality', async () => {
      check(bigText.length >= 64 * 1024, `fixture too small: ${bigText.length}`);
      await must('files.create', { path: `${ROOT}/big.txt`, content: bigText });
      const verify = await shell(`md5sum ${ROOT}/big.txt; wc -c < ${ROOT}/big.txt`);
      check(verify.stdout.includes(md5(Buffer.from(bigText))), `device md5 mismatch: ${verify.stdout}`);
      const data = await must('files.read', `${ROOT}/big.txt`);
      check(data.content === bigText, `read-back differs (len ${data.content?.length} vs ${bigText.length})`);
      return { bytes: bigText.length };
    });
    await runCase('all 256 byte values via files_transfer (local -> serial)', async () => {
      // files.append is not exposed through device_write; files_transfer is the adapter's binary path.
      const local = (await tool('session_connect', { type: 'local' })).structuredContent.data;
      state.local = local.session;
      const localDir = path.join(workDir, 'local');
      await fs.mkdir(localDir, { recursive: true });
      await fs.writeFile(path.join(localDir, 'all256.bin'), allBytes);
      await must('files.mkdir', `${ROOT}/xfer`);
      const out = await tool('files_transfer', {
        source: local.session, destination: session,
        input: { paths: [path.join(localDir, 'all256.bin')], directory: `${ROOT}/xfer`, conflict: 'error', cut: false },
      }, 300000);
      if (out.isError) throw new Error(`files_transfer: ${JSON.stringify(out.structuredContent?.error)}`);
      const verify = await shell(`md5sum ${ROOT}/xfer/all256.bin; wc -c < ${ROOT}/xfer/all256.bin`);
      check(verify.stdout.includes(md5(allBytes)), `device md5 mismatch: ${verify.stdout}`);
      const dump = await shell(`hexdump -v -e '1/1 "%02x"' ${ROOT}/xfer/all256.bin`);
      check(dump.stdout.replace(/\s/g, '').includes(allBytes.toString('hex')), 'hexdump of device file differs from source bytes');
    });
    await runCase('all 256 byte values via files_transfer (serial -> local round trip)', async () => {
      check(state.local, 'local session missing');
      const backDir = path.join(workDir, 'back');
      await fs.mkdir(backDir, { recursive: true });
      const out = await tool('files_transfer', {
        source: session, destination: state.local,
        input: { paths: [`${ROOT}/xfer/all256.bin`], directory: backDir, conflict: 'error', cut: false },
      }, 300000);
      if (out.isError) throw new Error(`files_transfer: ${JSON.stringify(out.structuredContent?.error)}`);
      const back = await fs.readFile(path.join(backDir, 'all256.bin'));
      check(back.equals(allBytes), `round-trip bytes differ (len ${back.length})`);
    });
    await runCase('all 256 byte values via files.append (base64 data, offsets)', async () => {
      const target = `${ROOT}/append256.bin`;
      await must('files.create', { path: target, content: '' });
      await must('files.append', { path: target, offset: 0, data: allBytes.subarray(0, 100).toString('base64') });
      await must('files.append', { path: target, offset: 100, data: allBytes.subarray(100).toString('base64') });
      const verify = await shell(`md5sum ${target}; wc -c < ${target}`);
      check(verify.stdout.includes(md5(allBytes)), `device md5 mismatch: ${verify.stdout}`);
      const dump = await shell(`hexdump -v -e '1/1 "%02x"' ${target}`);
      check(dump.stdout.replace(/\s/g, '').includes(allBytes.toString('hex')), 'hexdump of device file differs from source bytes');
    });
    await runCase('files.list', async () => {
      const data = await must('files.list', ROOT);
      const names = JSON.stringify(data);
      check(names.includes('small.txt') && names.includes('big.txt'), `listing lacks files: ${names.slice(0, 300)}`);
    });
    await runCase('files.stat', async () => {
      const data = await must('files.stat', `${ROOT}/small.txt`);
      check(data.exists !== false, `stat says missing: ${JSON.stringify(data)}`);
      return data;
    });
    await runCase('files.search by name', async () => {
      const data = await must('files.search', { root: ROOT, query: 'big.txt', mode: 'name' });
      check(JSON.stringify(data.entries).includes(`${ROOT}/big.txt`), `not found: ${JSON.stringify(data).slice(0, 300)}`);
    });
    await runCase('files.search by content', async () => {
      await must('files.create', { path: `${ROOT}/needle.txt`, content: 'a haystack with NEEDLE_42 inside\n' });
      const data = await must('files.search', { root: ROOT, query: 'NEEDLE_42', mode: 'content' });
      check(data.entries.length === 1 && data.entries[0].path === `${ROOT}/needle.txt`, `unexpected: ${JSON.stringify(data).slice(0, 300)}`);
    });
    await runCase('files.rename', async () => {
      await must('files.rename', { from: `${ROOT}/needle.txt`, to: `${ROOT}/renamed.txt` });
      const verify = await shell(`test ! -e ${ROOT}/needle.txt && test -f ${ROOT}/renamed.txt && echo moved`);
      check(verify.stdout.includes('moved'), `device state wrong: ${JSON.stringify(verify.raw)}`);
    });
    await runCase('files.chmod + ls -l', async () => {
      const before = await must('files.stat', `${ROOT}/renamed.txt`);
      await must('files.chmod', { path: `${ROOT}/renamed.txt`, mode: '640', signature: before.signature });
      const stale = await invoke('files.chmod', { path: `${ROOT}/renamed.txt`, mode: '600', signature: before.signature });
      check(stale.error, 'chmod with a stale signature unexpectedly succeeded');
      const verify = await shell(`ls -l ${ROOT}/renamed.txt`);
      check(verify.stdout.startsWith('-rw-r-----'), `mode not 640: ${verify.stdout}`);
    });
    await runCase('files.remove', async () => {
      await must('files.remove', { path: `${ROOT}/renamed.txt` });
      const verify = await shell(`test ! -e ${ROOT}/renamed.txt && echo gone`);
      check(verify.stdout.includes('gone'), 'file still exists');
      await must('files.mkdir', `${ROOT}/empty-dir`);
      await must('files.remove', { path: `${ROOT}/empty-dir`, directory: true });
      const dir = await shell(`test ! -e ${ROOT}/empty-dir && echo gone`);
      check(dir.stdout.includes('gone'), 'directory still exists');
    });
    await runCase('processes.list', async () => {
      const data = await must('processes.list', null);
      check(JSON.stringify(data).length > 20, 'empty process list');
      return { sample: JSON.stringify(data).slice(0, 200) };
    });
    await runCase('programs.run exit code and stdout', async () => {
      const result = await shell('echo to-stdout; exit 3', ROOT);
      check(result.exit === 3, `exit code ${result.exit}: ${JSON.stringify(result.raw)}`);
      check(result.stdout.includes('to-stdout'), `stdout: ${JSON.stringify(result.raw)}`);
    });
    await runCase('programs.run separates stderr from stdout', async () => {
      // A serial console is a single byte stream; this documents whether the transport can still split them.
      const result = await shell('echo to-stdout; echo to-stderr >&2', ROOT);
      check(result.stderr.includes('to-stderr'), `stderr empty: ${JSON.stringify(result.raw)}`);
      check(!result.stdout.includes('to-stderr'), `stderr leaked into stdout: ${JSON.stringify(result.raw)}`);
    });
    await runCase('programs.run with command > 3000 characters', async () => {
      const filler = 'x'.repeat(3200);
      const command = `: ${filler}; echo long-ok; echo ${md5(Buffer.from(filler))} >/dev/null`;
      check(command.length > 3000, 'command not long enough');
      const result = await shell(command, ROOT);
      check(result.exit === 0 && result.stdout.includes('long-ok'), `unexpected: ${JSON.stringify(result.raw).slice(0, 300)}`);
      return { commandLength: command.length };
    });
    await runCase('programs.run large output (20000 lines)', async () => {
      const result = await shell('i=0; while [ $i -lt 20000 ]; do echo $i; i=$((i+1)); done', ROOT);
      check(result.exit === 0, `exit ${result.exit}`);
      return { stdoutLength: result.stdout.length, truncated: result.raw.truncated ?? null };
    });
    // The shell reads no input while a foreground command runs, so it answers nothing until the
    // command ends; that must not pass for a target that stopped reading (GUI mode must stay).
    await runCase('programs.run silent 15 s command keeps GUI mode', async () => {
      const started = Date.now();
      const result = await shell('sleep 15; echo slept-15', ROOT);
      const ms = Date.now() - started;
      check(result.exit === 0 && result.stdout === 'slept-15\n', `unexpected after ${ms}ms: ${JSON.stringify(result.raw).slice(0, 300)}`);
      check(ms >= 15000 && ms < 35000, `took ${ms}ms`);
      const after = await shell('echo still-gui', ROOT);
      check(after.exit === 0 && after.stdout === 'still-gui\n', `next command: ${JSON.stringify(after.raw).slice(0, 300)}`);
      return { ms };
    });
    await runCase('20 consecutive small operations', async () => {
      for (let i = 0; i < 20; i += 1) {
        const target = `${ROOT}/loop-${i}.txt`;
        await must('files.create', { path: target, content: `n=${i}\n` });
        const data = await must('files.read', target);
        check(data.content === `n=${i}\n`, `iteration ${i} read-back mismatch`);
      }
      const verify = await shell(`ls ${ROOT} | grep -c '^loop-'`);
      check(verify.stdout.trim().endsWith('20'), `device has ${verify.stdout.trim()} loop files`);
    });
    // ---- PC-side file history over serial ----
    const hist = async (operation, input) => {
      const write = ['history.restore', 'history.snapshot.create', 'history.snapshot.delete'].includes(operation);
      const out = (await tool(write ? 'history_write' : 'history_read', { apiVersion: 1, operation, session, input }, 300000)).structuredContent;
      if (out.error) throw new Error(`${operation}: ${out.error.code}: ${out.error.message}`);
      return out.data;
    };
    const deviceMd5 = async file => {
      const result = await shell(`md5sum '${file}' 2>/dev/null || echo missing`);
      return result.stdout.includes('missing') ? null : result.stdout.trim().split(/\s+/)[0];
    };
    const save = async (file, content) => {
      const { version } = await must('files.read', file);
      await must('files.write', { path: file, version, content });
    };
    await runCase('history: two edits, list versions, restore the first edit', async () => {
      const file = `${ROOT}/hist/network`;
      await must('files.mkdir', `${ROOT}/hist`);
      await must('files.create', { path: file, content: 'v0\n' });
      await save(file, 'v1 first edit\n');
      await save(file, 'v2 second edit\n');
      const { versions } = await hist('history.versions', { path: file });
      const shape = versions.map(v => `${v.phase}:${v.state}:${v.operation}`).join(',');
      check(versions.length === 6, `expected 6 versions, got ${shape}`);
      const first = versions.filter(v => v.operation === 'files.write' && v.phase === 'after').pop();
      check(first && first.sha256 === crypto.createHash('sha256').update('v1 first edit\n').digest('hex'), `first edit not recorded: ${shape}`);
      const diff = await hist('history.diff', { from: { version: first.id }, to: { current: true } });
      const [result] = (await hist('history.restore', { version: first.id, expected: { [file]: diff.files[0].currentSha256 } })).results;
      check(result.outcome === 'restored', `restore: ${JSON.stringify(result)}`);
      const md5Now = await deviceMd5(file);
      check(md5Now === md5(Buffer.from('v1 first edit\n')), `device md5 ${md5Now}`);
      return { versions: versions.length, outcome: result.outcome };
    });
    await runCase('history: snapshot, change/add/delete, diff, restore selected', async () => {
      const dir = `${ROOT}/snap`;
      const original = { a: 'alpha=1\n', b: 'beta=1\n', c: 'gamma=1\n' };
      await must('files.mkdir', dir);
      for (const [name, content] of Object.entries(original)) await must('files.create', { path: `${dir}/${name}.conf`, content });
      const snapshot = await hist('history.snapshot.create', { roots: [dir], name: 'serial e2e' });
      check(snapshot.files === 3 && !snapshot.truncated, `snapshot: ${JSON.stringify(snapshot)}`);
      state.snapshot = snapshot.id;
      await save(`${dir}/a.conf`, 'alpha=2\n');
      await must('files.create', { path: `${dir}/d.conf`, content: 'delta=1\n' });
      await must('files.remove', { path: `${dir}/c.conf` });
      const diff = await hist('history.diff', { from: { snapshot: snapshot.id }, to: { current: true } });
      const names = key => diff[key].map(p => p.split('/').pop()).sort().join(',');
      check(names('changed') === 'a.conf' && names('added') === 'd.conf' && names('removed') === 'c.conf', `diff: changed=${names('changed')} added=${names('added')} removed=${names('removed')}`);
      const added = diff.files.find(f => f.path === `${dir}/d.conf`);
      check(added.currentSha256 === crypto.createHash('sha256').update('delta=1\n').digest('hex'), `added entry lacks its hash: ${JSON.stringify(added)}`);
      const paths = ['a', 'c', 'd'].map(n => `${dir}/${n}.conf`);
      const expected = {};
      for (const p of paths) { const f = diff.files.find(e => e.path === p); if (f && 'currentSha256' in f) expected[p] = f.currentSha256; }
      const { results } = await hist('history.restore', { snapshot: snapshot.id, paths, expected });
      const outcomes = results.map(r => `${r.path.split('/').pop()}:${r.outcome}`).join(',');
      check(outcomes === 'a.conf:restored,c.conf:restored,d.conf:deleted', `outcomes ${outcomes}: ${JSON.stringify(results)}`);
      check(await deviceMd5(`${dir}/a.conf`) === md5(Buffer.from(original.a)), 'a.conf not restored');
      check(await deviceMd5(`${dir}/c.conf`) === md5(Buffer.from(original.c)), 'c.conf not recreated');
      check(await deviceMd5(`${dir}/d.conf`) === null, 'd.conf not deleted');
      check(await deviceMd5(`${dir}/b.conf`) === md5(Buffer.from(original.b)), 'b.conf changed');
      return { outcomes };
    });
    await runCase('history: a file added then edited after the diff is not deleted', async () => {
      check(state.snapshot, 'snapshot from the previous case missing');
      const file = `${ROOT}/snap/e.conf`;
      await must('files.create', { path: file, content: 'epsilon=1\n' });
      const diff = await hist('history.diff', { from: { snapshot: state.snapshot }, to: { current: true } });
      const entry = diff.files.find(f => f.path === file);
      check(entry?.status === 'added' && entry.currentSha256, `diff entry: ${JSON.stringify(entry)}`);
      await save(file, 'epsilon=2 edited after the preview\n');
      const [result] = (await hist('history.restore', { snapshot: state.snapshot, paths: [file], expected: { [file]: entry.currentSha256 } })).results;
      check(result.outcome === 'failed' && result.error?.code === 'CONFLICT', `restore: ${JSON.stringify(result)}`);
      const [unguarded] = (await hist('history.restore', { snapshot: state.snapshot, paths: [file] })).results;
      check(unguarded.outcome === 'failed', `restore without a precondition: ${JSON.stringify(unguarded)}`);
      check(await deviceMd5(file) === md5(Buffer.from('epsilon=2 edited after the preview\n')), 'edited file was changed or deleted');
      return { code: result.error.code };
    });

    await runCase('cleanup device test directory', async () => {
      // files.remove(directory) is rmdir-only, so use the shell for the recursive cleanup.
      const result = await shell(`rm -rf ${ROOT}; test ! -e ${ROOT} && echo cleaned`);
      check(result.stdout.includes('cleaned'), `cleanup failed: ${JSON.stringify(result.raw)}`);
    });

    // Last, because it restarts the guest. OpenWrt's `reboot` returns at once and the old shell
    // lives on for a few seconds; the client sends nothing until the guest had time to restart
    // (see docs/drivers.md, Serial: a request in flight when the shell is killed can still cost
    // QEMU's console input), then reconnects until GUI mode works on the new boot.
    await runCase('reconnect after reboot', async () => {
      const bootId = async () => (await shell('cat /proc/sys/kernel/random/boot_id')).stdout.trim();
      const before = await bootId();
      check(/^[0-9a-f-]{36}$/.test(before), `boot id: ${before}`);
      const reboot = await invoke('programs.run', { command: 'reboot', cwd: '/tmp' });
      await sleep(12000);
      const started = Date.now();
      const errors = [];
      while (Date.now() - started < 120000) {
        const connected = await tool('session_connect', { type: 'serial', path: pty, baudRate: 115200 });
        const error = connected.structuredContent?.error;
        if (!error) {
          const id = connected.structuredContent.data.session;
          latestSession = id;
          const out = await tool('device_write', { apiVersion: 1, session: id, operation: 'programs.run', input: { command: 'cat /proc/sys/kernel/random/boot_id', cwd: '/tmp' } });
          const after = String(out.structuredContent?.data?.stdout ?? '').trim();
          if (/^[0-9a-f-]{36}$/.test(after) && after !== before) {
            return { rebootResult: reboot.error?.code ?? 'ok', attempts: errors.length + 1, secondsAfterWait: Math.round((Date.now() - started) / 1000), errors: [...new Set(errors)] };
          }
          errors.push(out.structuredContent?.error?.message ?? `same boot id ${after}`);
        } else {
          errors.push(error.message);
        }
        await sleep(2000);
      }
      throw new Error(`GUI mode did not come back on a new boot: ${[...new Set(errors)].join(' | ').slice(0, 400)}`);
    });

    const disconnected = await tool('session_disconnect', { session: latestSession });
    if (disconnected.isError || disconnected.structuredContent?.error) log(`session_disconnect failed: ${JSON.stringify(disconnected.structuredContent)}`);
    await writeReport();
    return report;
  } catch (error) {
    report.fatal = String(error.message || error);
    await writeReport();
    throw error;
  }
}

main().then(report => {
  if (!report) return;
  console.log('\nCase                                                         Result   ms');
  for (const c of report.cases) console.log(`${c.name.padEnd(62)} ${c.ok ? 'PASS' : 'FAIL'} ${String(c.ms).padStart(7)}`);
  console.log(`\n${report.totals.passed}/${report.totals.total} passed; report: ${path.relative(REPO, REPORT)}`);
  if (report.totals.failed && process.env.SP_ALLOW_KNOWN_FAILURES !== '1') process.exitCode = 1;
}).catch(error => {
  console.error(`serial-qemu failed: ${error.message}`);
  process.exitCode = 1;
}).finally(cleanup);

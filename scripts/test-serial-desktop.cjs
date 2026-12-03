// The native desktop (real WebView) driving a real serial console: stock OpenWrt booted in QEMU,
// console on a host pty. Scenario: src-tauri/src/smoke_serial_desktop.js. Boot and teardown follow
// scripts/test-serial-qemu.cjs (same console helper, image and pidfile handling).
//
// Env:
//   SP_OPENWRT_IMAGE   path to the OpenWrt armsr/armv8 initramfs kernel image (checked, never downloaded here)
//   SP_REQUIRE_QEMU=1  fail instead of skip when qemu-system-aarch64 is missing
//   SP_BOOT_TIMEOUT_S  override the boot wait (default 120 with hvf, 900 with tcg)
//
// The pty can be held by one process at a time (the app takes an exclusive lock), so the console
// helper closes it before the app starts, and the final check opens it only after the app exited.
const { execFileSync, spawn, spawnSync } = require('node:child_process');
const crypto = require('node:crypto');
const fsSync = require('node:fs');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const { printSmokeProgress, keepSmokeProgress, sampleHungApp } = require('./smoke-progress.cjs');

const REPO = path.resolve(__dirname, '..');
const IMAGE_NAME = 'openwrt-25.12.6-armsr-armv8-generic-initramfs-kernel.bin';
const IMAGE_SHA256 = '2b1f0796ec31201b609643beca48de20d75f2879104a20adba327cbaf64b5f2b';
const appleSilicon = process.platform === 'darwin' && process.arch === 'arm64';
const accel = appleSilicon ? 'hvf' : 'tcg';
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const begun = Date.now();
const stamp = () => `${((Date.now() - begun) / 1000).toFixed(1).padStart(6)}s`;
const log = message => console.log(`[serial-desktop ${stamp()}] ${message}`);

let qemu, root, cleaningUp = false;
function killQemu() {
  let pid;
  try { pid = Number(fsSync.readFileSync(path.join(root, 'qemu.pid'), 'utf8').trim()); } catch { /* not started */ }
  if (!pid && qemu) pid = qemu.pid;
  if (pid) { try { process.kill(pid, 'SIGKILL'); } catch { /* already gone */ } }
}
function cleanup() {
  if (cleaningUp) return;
  cleaningUp = true;
  killQemu();
  if (root) { try { fsSync.rmSync(root, { recursive: true, force: true }); } catch { /* ignore */ } }
}
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.on(signal, () => { cleanup(); process.exit(130); });
process.on('exit', cleanup);

function startQemu(image) {
  const args = ['-M', 'virt', '-m', '256', '-display', 'none', '-monitor', 'none', '-nic', 'none',
    '-kernel', image, '-serial', 'pty', '-pidfile', path.join(root, 'qemu.pid')];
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

// Async (not spawnSync) so QEMU's stdout/stderr pipes keep draining while the helper waits.
function runPython(args, timeoutMs) {
  return new Promise(resolve => {
    const child = spawn('python3', ['-I', ...args], { stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '', stderr = '';
    const timer = setTimeout(() => child.kill('SIGKILL'), timeoutMs);
    child.stdout.on('data', chunk => { stdout += chunk; });
    child.stderr.on('data', chunk => { stderr += chunk; });
    child.on('close', status => { clearTimeout(timer); resolve({ status, stdout, stderr }); });
  });
}

// After the app exited: open the pty again (raw), get a prompt, run one command line, print its output.
const CONSOLE_EXEC = `
import os, sys, termios, time, tty
path, script = sys.argv[1], sys.argv[2]
fd = os.open(path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
tty.setraw(fd, termios.TCSANOW)
buf = bytearray()
def pump(s):
    end = time.time() + s
    while time.time() < end:
        try:
            c = os.read(fd, 65536)
            if c: buf.extend(c); continue
        except (BlockingIOError, OSError):
            pass
        time.sleep(0.05)
deadline = time.time() + 40
while time.time() < deadline and b"root@OpenWrt" not in bytes(buf[-300:]):
    os.write(fd, b"\\r"); pump(1.0)
if b"root@OpenWrt" not in bytes(buf[-300:]):
    print("NO_PROMPT"); sys.exit(2)
del buf[:]
os.write(fd, script.encode() + b"\\r")
deadline = time.time() + 30
while time.time() < deadline and b"FINAL_DONE_22" not in bytes(buf):
    pump(0.3)
sys.stdout.write(bytes(buf).decode("utf-8", "replace"))
os.close(fd)
`;

async function main() {
  const qemuVersion = spawnSync('qemu-system-aarch64', ['--version'], { encoding: 'utf8' });
  if (qemuVersion.error || qemuVersion.status !== 0) {
    if (process.env.SP_REQUIRE_QEMU === '1') { console.error('qemu-system-aarch64 not found and SP_REQUIRE_QEMU=1'); process.exit(1); }
    console.log('SKIP: qemu-system-aarch64 is not installed (set SP_REQUIRE_QEMU=1 to make this a failure)');
    return;
  }
  if (spawnSync('python3', ['-I', '-c', 'import tty'], { encoding: 'utf8' }).status !== 0) throw new Error('python3 is required for the raw pty console helper');
  if (process.platform !== 'darwin') throw new Error('The desktop WebView smoke runs on macOS only');
  const image = process.env.SP_OPENWRT_IMAGE ? path.resolve(process.env.SP_OPENWRT_IMAGE) : path.join(REPO, 'target', 'qemu-images', IMAGE_NAME);
  if (!fsSync.existsSync(image)) throw new Error(`OpenWrt image not found (set SP_OPENWRT_IMAGE; nothing is downloaded here): ${image}`);
  const sha = crypto.createHash('sha256').update(fsSync.readFileSync(image)).digest('hex');
  if (sha !== IMAGE_SHA256) throw new Error(`Refusing image: sha256 ${sha} != expected ${IMAGE_SHA256}`);

  root = await fs.mkdtemp(path.join(os.tmpdir(), 'sp-serial-desktop-'));
  await fs.mkdir(path.join(root, 'profile'), { mode: 0o700 });
  await fs.mkdir('artifacts', { recursive: true });
  const bootLog = path.join(REPO, 'artifacts', 'serial-desktop-boot.log');

  log('building the frontend and the debug desktop');
  execFileSync(process.execPath, ['scripts/build-frontend.cjs'], { stdio: 'inherit', cwd: REPO });
  execFileSync('cargo', ['build', '--locked', '-p', 'shell-projection'], { stdio: 'inherit', cwd: REPO });

  const pty = await startQemu(image);
  log(`QEMU (${accel}) serial on ${pty}; waiting for boot`);
  const bootTimeout = Number(process.env.SP_BOOT_TIMEOUT_S) || (accel === 'hvf' ? 120 : 900);
  const helper = await runPython([path.join(__dirname, 'serial-qemu-console.py'), pty, String(bootTimeout), bootLog, 'sh,cat,ls,grep'], (bootTimeout + 60) * 1000);
  if (helper.status !== 0) throw new Error(`console helper failed: ${helper.stderr}`);
  const boot = JSON.parse(helper.stdout.trim().split('\n').pop());
  if (!boot.booted) throw new Error(`OpenWrt did not reach a root@OpenWrt prompt in ${bootTimeout}s (see ${bootLog})`);
  log(`OpenWrt booted in ${boot.bootSeconds}s and is logged in as root; pty released for the app`);

  await fs.writeFile(path.join(root, 'serial-desktop.json'), JSON.stringify({ path: pty, baudRate: 115200 }), { mode: 0o600 });

  // Run the desktop, printing each STEP the scenario logs as it happens.
  const progressFile = path.join(root, 'progress.log');
  let printed = 0, shown = new Set();
  const printProgress = () => {
    let text; try { text = fsSync.readFileSync(progressFile, 'utf8'); } catch { return; }
    const lines = text.split('\n');
    for (const line of lines.slice(printed, -1)) {
      const match = / step: (STEP .+|failed at .+)$/.exec(line);
      if (match && !shown.has(line)) { shown.add(line); log(`  ${match[1]}`); }
    }
    printed = Math.max(printed, lines.length - 1);
  };
  const ticker = setInterval(printProgress, 500);
  log('starting the desktop app');
  const exit = await new Promise((resolve, reject) => {
    const child = spawn(path.resolve(REPO, 'target/debug/shell-projection'), [], { cwd: REPO, env: { ...process.env, SHELL_PROJECTION_SMOKE: root }, stdio: 'inherit' });
    const timer = setTimeout(() => { sampleHungApp(child.pid, 'serial-desktop'); child.kill('SIGKILL'); reject(new Error('Desktop serial test timeout (300 s)')); }, 300000);
    child.on('error', error => { clearTimeout(timer); reject(error); });
    child.on('exit', code => { clearTimeout(timer); resolve(code); });
  }).catch(error => { clearInterval(ticker); printProgress(); printSmokeProgress(root); throw error; });
  clearInterval(ticker); printProgress(); keepSmokeProgress(root);

  let result;
  try { result = JSON.parse(await fs.readFile(path.join(root, 'result.json'), 'utf8')); } catch { printSmokeProgress(root); throw new Error(`Desktop exited with ${exit} without a result.json`); }
  await fs.writeFile(path.join(REPO, 'artifacts', 'serial-desktop-result.json'), JSON.stringify(result, null, 2) + '\n');
  if (!result.ok || exit !== 0) {
    printSmokeProgress(root);
    console.error(`FAILED at step ${result.failedAt || '(unknown)'}: ${result.error}\n--- terminal tail ---\n${result.terminalTail || ''}`);
    throw new Error('Desktop serial scenario failed');
  }
  log('scenario passed; the app has exited and released the port');

  // Independent verification: the console log on disk and the device state through the console.
  const failures = [];
  const logDir = path.join(root, 'profile', 'serial-logs');
  const logFiles = fsSync.existsSync(logDir) ? fsSync.readdirSync(logDir).filter(name => name.endsWith('.log')) : [];
  const logText = logFiles.length ? fsSync.readFileSync(path.join(logDir, logFiles[0]), 'utf8') : '';
  log(`console log file: ${logFiles[0] || '(none)'} (${logText.length} bytes)`);
  if (!/session start/.test(logText)) failures.push('console log has no session header');
  if (!/mark22er/.test(logText)) failures.push('console log did not record the echo marker output');
  if (!/\[\d{4}-\d\d-\d\dT[\d:.]+Z\]/.test(logText)) failures.push('console log lines carry no timestamp');
  const dir = result.dir, home = result.home;
  const script = `echo "FINAL_DIR:$([ -e ${dir} ] && echo present || echo gone)"; echo "FINAL_STG:$(for d in /tmp /var/tmp /run /dev/shm ${home} /; do ls -A $d 2>/dev/null; done | grep -c shell-projection-serial)"; echo "FINAL_MARK:$(echo alive)"; echo FINAL_DONE_$((20+2))`;
  log('reading the device state through the console after the app exited');
  const exec = await runPython(['-c', CONSOLE_EXEC, pty, script], 90000);
  const out = exec.stdout;
  if (exec.status !== 0) failures.push(`console check did not run: ${exec.stdout.trim() || exec.stderr.trim()}`);
  else {
    const value = key => (new RegExp(`^FINAL_${key}:(.*)$`, 'm').exec(out) || [])[1]?.trim();
    log(`device after the run: demo directory ${value('DIR')}, staging folders ${value('STG')}, shell ${value('MARK')}`);
    if (value('DIR') !== 'gone') failures.push(`device directory ${dir} is ${value('DIR')}`);
    if (value('STG') !== '0') failures.push(`staging folders left on the device: ${value('STG')}`);
    if (value('MARK') !== 'alive') failures.push('console is not a working shell after the run');
  }
  if (failures.length) throw new Error(`Independent verification failed:\n - ${failures.join('\n - ')}`);

  const stepLine = result.steps.map(item => `${item.step} (${(item.atMs / 1000).toFixed(1)}s)`).join('\n  ');
  log(`PASS: all scenario steps and the independent device check\n  ${stepLine}`);
}

main().then(() => { cleanup(); process.exit(0); }, error => { console.error(`[serial-desktop] ${error.stack || error.message}`); cleanup(); process.exit(1); });

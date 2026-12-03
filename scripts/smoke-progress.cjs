// Prints the tail of <smoke root>/progress.log written by debug builds (requests, steps, errors).
const fs = require('node:fs');
const path = require('node:path');
function printSmokeProgress(root, lines = 40) {
  let text;
  try { text = fs.readFileSync(path.join(root, 'progress.log'), 'utf8'); } catch { console.error(`No smoke progress log in ${root}`); return; }
  keepSmokeProgress(root);
  const all = text.trimEnd().split('\n');
  const lastStep = [...all].reverse().find(line => / step: /.test(line));
  // Requests that started but never finished are the usual cause of a silent hang.
  const open = new Map();
  for (const line of all) {
    const match = /^\d+ ([<>]) (.+?)(?: (?:ok|error) \d+ms)?$/.exec(line);
    if (!match) continue;
    const key = match[2];
    if (match[1] === '>') open.set(key, (open.get(key) || 0) + 1);
    else if (open.get(key) > 1) open.set(key, open.get(key) - 1); else open.delete(key);
  }
  console.error(`--- smoke progress (last ${Math.min(lines, all.length)} of ${all.length} lines) ---`);
  console.error(all.slice(-lines).join('\n'));
  console.error(`--- last step: ${lastStep ? lastStep.replace(/^\d+ step: /, '') : '(none)'}`);
  if (open.size) console.error(`--- unfinished requests: ${[...open.keys()].join(', ')}`);
}
// Keep the whole log in artifacts/: the temporary root is removed when the test finishes.
function keepSmokeProgress(root) {
  try { fs.mkdirSync('artifacts', { recursive: true }); fs.copyFileSync(path.join(root, 'progress.log'), path.join('artifacts', `${path.basename(root)}-progress.log`)); } catch {}
}
// On macOS, record where a hung app's threads are waiting before it is killed.
function sampleHungApp(pid, name) {
  if (process.platform !== 'darwin' || !pid) return;
  const file = path.join('artifacts', `${name}-hang-sample.txt`);
  try {
    fs.mkdirSync('artifacts', { recursive: true });
    require('node:child_process').execFileSync('/usr/bin/sample', [String(pid), '2', '-file', file], { stdio: 'ignore', timeout: 30000 });
    console.error(`Stack sample of the hung app: ${file}`);
  } catch (error) { console.error(`Could not sample the hung app: ${error.message}`); }
}
module.exports = { printSmokeProgress, keepSmokeProgress, sampleHungApp };

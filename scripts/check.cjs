const { readdirSync } = require('node:fs');
const { join } = require('node:path');
const { execFileSync } = require('node:child_process');
for (const dir of ['src/renderer', 'scripts']) {
  for (const file of readdirSync(dir).filter(f => /\.(cjs|js)$/.test(f))) execFileSync(process.execPath, ['--check', join(dir, file)], { stdio: 'inherit' });
}
execFileSync(process.execPath, ['--check', 'src-tauri/src/smoke.js'], { stdio: 'inherit' });
console.log('Frontend and test script syntax checks passed');

execFileSync(process.execPath, ['--check', 'src-tauri/src/smoke_restore.js'], { stdio: 'inherit' });

execFileSync(process.execPath, ['--check', 'src-tauri/src/smoke_devices.js'], { stdio: 'inherit' });

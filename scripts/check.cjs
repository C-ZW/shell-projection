const { readdirSync } = require('node:fs');
const { join } = require('node:path');
const { execFileSync } = require('node:child_process');
for (const dir of ['src/renderer', 'scripts', 'src-tauri/src']) {
  for (const file of readdirSync(dir).filter(f => /\.(cjs|js)$/.test(f))) execFileSync(process.execPath, ['--check', join(dir, file)], { stdio: 'inherit' });
}
console.log('Frontend and test script syntax checks passed');
// One definition per DeviceApp method, no saved-and-wrapped prototype methods.
execFileSync(process.execPath, [join(__dirname, 'check-device-methods.cjs')], { stdio: 'inherit' });

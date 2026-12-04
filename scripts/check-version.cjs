const fs = require('node:fs');
function checkVersion(tag) {
  const version = JSON.parse(fs.readFileSync('package.json', 'utf8')).version;
  const cargo = fs.readFileSync('Cargo.toml', 'utf8').match(/\[workspace\.package\][\s\S]*?\nversion\s*=\s*"([^"]+)"/)?.[1];
  const tauri = JSON.parse(fs.readFileSync('src-tauri/tauri.conf.json', 'utf8')).version;
  const lock = JSON.parse(fs.readFileSync('package-lock.json', 'utf8'));
  if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(version) || [cargo, tauri, lock.version, lock.packages[''].version].some(value => value !== version)) throw new Error('Versions differ across Cargo.toml, package.json, package-lock.json, and Tauri configuration');
  const packages = fs.readFileSync('Cargo.lock', 'utf8').split('[[package]]');
  for (const name of ['shell-projection', 'shell-projection-core', 'shell-projection-mcp', 'shell-projection-service', 'shell-projection-web']) {
    const entry = packages.find(block => block.match(/\nname = "([^"]+)"/)?.[1] === name);
    if (entry?.match(/\nversion = "([^"]+)"/)?.[1] !== version) throw new Error(`Cargo.lock version for ${name} differs from ${version}`);
  }
  if (tag && tag !== `v${version}`) throw new Error(`Release tag ${tag} must match v${version}`);
  return version;
}
if (require.main === module) console.log(checkVersion(process.argv[2]));
module.exports = { checkVersion };

// Package the tested host architecture without changing user settings or publishing.
const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const crypto = require('node:crypto');
const { execFileSync } = require('node:child_process');
const { checkVersion } = require('./check-version.cjs');
const run = (command, args, options = {}) => execFileSync(command, args, { stdio: 'inherit', ...options });
(async () => {
  if (process.platform !== 'darwin' || process.arch !== 'arm64') throw new Error('Release archives currently support macOS Apple Silicon only');
  const args = process.argv.slice(2);
  if (args.some(arg => arg !== '--skip-build')) throw new Error('Usage: node scripts/package-release.cjs [--skip-build]');
  const version = checkVersion(process.env.GITHUB_REF_TYPE === 'tag' ? process.env.GITHUB_REF_NAME : undefined);
  if (!args.includes('--skip-build')) {
    run('npm', ['run', 'package', '--', '--', '--locked']);
    run('cargo', ['build', '--locked', '--release', '-p', 'shell-projection-mcp'], { env: { ...process.env, MACOSX_DEPLOYMENT_TARGET: '10.13' } });
  }
  const binary = path.resolve('target/release/shell-projection-mcp');
  const app = path.resolve('target/release/bundle/macos/Shell Projection.app');
  await fs.access(binary); await fs.access(app);
  for (const executable of [binary, path.join(app, 'Contents/MacOS/shell-projection')]) {
    const architecture = execFileSync('lipo', ['-archs', executable], { encoding: 'utf8' }).trim();
    if (architecture !== 'arm64') throw new Error(`Expected arm64 executable: ${executable} (${architecture})`);
  }
  const bundleVersion = execFileSync('/usr/libexec/PlistBuddy', ['-c', 'Print :CFBundleShortVersionString', path.join(app, 'Contents/Info.plist')], { encoding: 'utf8' }).trim();
  if (bundleVersion !== version) throw new Error('Application bundle version does not match source; rebuild it first');
  const output = path.resolve('dist/releases'); await fs.mkdir(output, { recursive: true });
  const staging = await fs.mkdtemp(path.join(os.tmpdir(), 'projection-release-'));
  const names = [`shell-projection-${version}-macos-arm64`, `shell-projection-mcp-${version}-macos-arm64`];
  try {
    for (const name of names) {
      const folder = path.join(staging, name); await fs.mkdir(path.join(folder, 'docs'), { recursive: true });
      await fs.copyFile('README.md', path.join(folder, 'README.md'));
      await fs.cp('docs', path.join(folder, 'docs'), { recursive: true });
      await fs.cp('examples', path.join(folder, 'examples'), { recursive: true });
      await fs.writeFile(path.join(folder, 'LICENSE-NOTICE.txt'), 'No open-source license has been selected. Current source metadata is UNLICENSED / LicenseRef-Proprietary. Distribution of this archive does not grant an open-source license.\n');
    }
    run('ditto', [app, path.join(staging, names[0], 'Shell Projection.app')]);
    await fs.copyFile(binary, path.join(staging, names[1], 'shell-projection-mcp'));
    await fs.chmod(path.join(staging, names[1], 'shell-projection-mcp'), 0o755);
    const archives = [`${names[0]}.zip`, `${names[1]}.tar.gz`];
    run('ditto', ['-c', '-k', '--sequesterRsrc', '--keepParent', path.join(staging, names[0]), path.join(output, archives[0])]);
    run('tar', ['-czf', path.join(output, archives[1]), '-C', staging, names[1]], { env: { ...process.env, COPYFILE_DISABLE: '1' } });
    let commit = null;
    try { commit = execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim(); } catch { /* A local uncommitted project can still be packaged. */ }
    const manifest = `shell-projection-${version}-manifest.json`;
    await fs.writeFile(path.join(output, manifest), JSON.stringify({ version, platform: 'macos', architecture: 'arm64', commit, rebuilt: !args.includes('--skip-build'), developerIdSigned: false, notarized: false, archives }, null, 2) + '\n');
    const checksums = [];
    for (const file of [...archives, manifest]) checksums.push(`${crypto.createHash('sha256').update(await fs.readFile(path.join(output, file))).digest('hex')}  ${file}`);
    await fs.writeFile(path.join(output, `shell-projection-${version}-SHA256SUMS`), checksums.join('\n') + '\n');
    console.log(`Release archives and checksums: ${output}`);
  } finally { await fs.rm(staging, { recursive: true, force: true }); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });

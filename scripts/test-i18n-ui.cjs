'use strict';
// Actual WKWebView reloads and a process restart, using an isolated debug data store.
const {execFileSync} = require('node:child_process');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const { printSmokeProgress } = require('./smoke-progress.cjs');
const { frontendFromArgs, artifactName, buildTauri, buildWeb, launchTauri, launchWeb } = require('./gui-frontend.cjs');
const frontend = frontendFromArgs();
const web = frontend === 'web';
(async () => {
  if (process.platform !== 'darwin') throw new Error(web ? 'The web i18n test uses the local macOS device.' : 'Native i18n tests require macOS 14+ for isolated WKWebView storage.');
  execFileSync(process.execPath, ['scripts/build-frontend.cjs'], {stdio:'inherit'});
  if (web) buildWeb(); else buildTauri();
  // Each root keeps its port (the origin of its localStorage) and browser profile across restarts.
  const root = await fs.mkdtemp(path.join(os.tmpdir(), web ? 'web-i18n-' : 'projection-i18n-'));
  const content = '檔案 儲存 連接\n中文內容：mode=原始\n';
  const reports = [];
  const probeRoot = await fs.mkdtemp(path.join(os.tmpdir(), web ? 'web-i18n-probe-' : 'projection-i18n-probe-'));
  try {
    await fs.writeFile(path.join(root, 'i18n-mode'), '1');
    await fs.writeFile(path.join(root, '中文.txt'), content);
    await fs.writeFile(path.join(probeRoot, 'i18n-mode'), '1');
    await fs.writeFile(path.join(probeRoot, 'i18n-isolation-probe'), '1');
    const launch = testRoot => web ? launchWeb(testRoot, {timeoutMessage:'Web i18n test timed out.'}) : launchTauri(testRoot, {timeoutMessage:'Native i18n test timed out.'});
    // Leave the first root in English while a different root must start clean.
    for (const [testRoot,phase] of [[root,'english-before-restart'],[probeRoot,'distinct-root-isolated'],[root,'restored-traditional-chinese']]) {
      const code = await launch(testRoot);
      let result;
      try {result = JSON.parse(await fs.readFile(path.join(testRoot, 'result.json'), 'utf8'));}
      catch {throw new Error(web ? `Web server exited ${code} without a report; inspect its output above.` : `Native i18n app exited ${code} without a report; inspect native startup diagnostics.`);}
      reports.push(result);
      await fs.mkdir('artifacts', {recursive:true});
      await fs.writeFile(path.join('artifacts', artifactName(frontend, 'i18n-smoke.json')), JSON.stringify({ok:reports.every(report=>report.ok),reports},null,2));
      if (code !== 0 || !result.ok || result.phase !== phase) throw new Error(result.error || `Unexpected i18n test phase ${result.phase}; exit ${code}.`);
      if (await fs.readFile(path.join(root, '中文.txt'), 'utf8') !== content) throw new Error('Language switching changed the fixture file contents.');
      await fs.unlink(path.join(testRoot, 'result.json'));
    }
    console.log(web ? 'Web i18n (headless Chrome) passed:' : 'Native i18n passed:', reports.flatMap(report=>report.tests).join(', '));
  } catch (error) {printSmokeProgress(root);printSmokeProgress(probeRoot);throw error;
  } finally {await fs.rm(root,{recursive:true,force:true});await fs.rm(probeRoot,{recursive:true,force:true});}
})().catch(error => {console.error(error);process.exitCode=1;});

// File history and snapshots in the desktop (docs/history.md). Called from smoke_devices.js with
// the first SSH device's runtime; history lands under <smoke root>/profile/history.
window.historySmoke = async ({ runtime: ar, entry: a, local, rpc, wait, check, base }) => {
  const click = (node, text) => { const found = [...node.querySelectorAll('button')].find(item => item.textContent === text); check(found, `History smoke: button ${text}`); found.click(); };
  const confirmDialog = async label => { await wait(() => document.querySelector('#action-dialog').open, label); document.querySelector('#action-confirm').click(); };
  const idle = (tool, label) => wait(() => !ar.pending.has(tool), label);
  const path = `${base}/history-demo.txt`;
  // Two editor saves of one file, recorded without any extra command from the user.
  await rpc(a, 'create', { path, content: 'one\n' });
  await ar.loadFiles(base);
  await ar.openEntry({ path, name: 'history-demo.txt', type: 'file' }, 'editor');
  check(ar.editorText.value === 'one\n', 'History smoke: editor opened the file');
  for (const content of ['two\n', 'three\n']) {
    ar.editorText.value = content; ar.editorText.dispatchEvent(new Event('input'));
    ar.save.click(); await wait(() => !ar.pending.has('editor') && !ar.dirty(), `History smoke: save ${content.trim()}`);
  }
  check((await rpc(a, 'read', path)).content === 'three\n', 'History smoke: both saves reached the device');
  // History from the editor lists the versions, newest first.
  click(ar.tools.get('editor').body, '歷史版本');
  await wait(() => ar.historyUi?.path === path && ar.historyUi.versions.length >= 5, 'History smoke: versions listed');
  const versions = ar.historyUi.versions;
  check(versions.every((version, index) => index === 0 || versions[index - 1].timestamp >= version.timestamp), 'History smoke: newest first');
  check(versions.some(version => version.operation === 'files.write' && version.phase === 'after'), 'History smoke: editor saves are recorded');
  check(ar.historyUi.versionsBox.querySelectorAll('.history-item').length === versions.length, 'History smoke: version rows rendered');
  // The first content ('one') is the oldest present version.
  const first = [...versions].reverse().find(version => version.state === 'present');
  await ar.historySelectVersion(first);
  await wait(() => ar.historyUi.diffView.textContent.includes('+three'), 'History smoke: diff against the device');
  check(ar.historyUi.diffView.textContent.includes('-one'), 'History smoke: diff shows the version content');
  // Unsaved editor changes guard a restore exactly like other destructive editor actions.
  ar.editorText.value = 'unsaved\n'; ar.editorText.dispatchEvent(new Event('input'));
  click(ar.tools.get('history').body, '還原此版本');
  await wait(() => document.querySelector('#action-dialog').open && document.querySelector('#action-title').textContent === '放棄未儲存的變更？', 'History smoke: unsaved guard');
  document.querySelector('#action-cancel').click(); await idle('history', 'History smoke: guard cancelled');
  check((await rpc(a, 'read', path)).content === 'three\n' && ar.editorText.value === 'unsaved\n', 'History smoke: cancelling the guard changes nothing');
  ar.editorText.value = 'three\n'; ar.editorText.dispatchEvent(new Event('input'));
  // Restore the first version through the history restore operation; the editor reloads.
  click(ar.tools.get('history').body, '還原此版本');
  await confirmDialog('History smoke: restore confirmation');
  await idle('history', 'History smoke: restore finished');
  check((await rpc(a, 'read', path)).content === 'one\n', 'History smoke: device content restored');
  await wait(() => ar.editorText.value === 'one\n', 'History smoke: editor reloaded');
  check(!ar.dirty(), 'History smoke: editor is clean after restore');
  await wait(() => ar.historyUi.versions.some(version => version.cause?.startsWith('history.restore:')), 'History smoke: restore is itself recorded');
  // The file manager lists files with history, and a deleted file can be found and brought back.
  const removed = `${base}/history-removed.txt`;
  await rpc(a, 'create', { path: removed, content: 'bring me back\n' });
  await rpc(a, 'remove', { path: removed, directory: false });
  ar.open('files'); ar.historyUi.filter.value = 'deleted'; await ar.historyLoadFiles();
  check(ar.historyUi.filesBox.querySelector(`[data-path="${removed}"]`), 'History smoke: deleted file is listed');
  await ar.historySelectFile(removed);
  const lastContent = ar.historyUi.versions.find(version => version.state === 'present');
  await ar.historySelectVersion(lastContent);
  click(ar.tools.get('history').body, '還原此版本'); await confirmDialog('History smoke: undelete confirmation'); await idle('history', 'History smoke: undelete finished');
  check((await rpc(a, 'read', removed)).content === 'bring me back\n', 'History smoke: deleted file restored');
  ar.historyUi.filter.value = 'all';

  // Snapshots: create, change, diff, restore selected paths.
  const dir = `${base}/snap`;
  await rpc(a, 'run', { cwd: base, command: `mkdir -p '${dir}' && printf 'a1\\n' > '${dir}/a.txt' && printf 'b1\\n' > '${dir}/b.txt' && printf 'c1\\n' > '${dir}/c.txt'` });
  ar.open('snapshots');
  const ui = ar.snapshotsUi;
  ui.folder.value = dir; ui.name.value = 'smoke snapshot';
  click(ar.tools.get('snapshots').body, '建立快照');
  await wait(() => ar.pending.has('snapshots'), 'History smoke: snapshot busy state');
  check(!ui.progress.hidden, 'History smoke: progress shown while the snapshot is created');
  await idle('snapshots', 'History smoke: snapshot created');
  check(ui.list.length === 1 && ui.selected?.name === 'smoke snapshot' && ui.selected.files === 3, 'History smoke: snapshot listed');
  check(ui.progress.hidden, 'History smoke: progress hidden afterwards');
  await rpc(a, 'run', { cwd: base, command: `printf 'a2\\n' > '${dir}/a.txt' && rm '${dir}/b.txt' && printf 'd1\\n' > '${dir}/d.txt'` });
  click(ar.tools.get('snapshots').body, '與裝置目前狀態比較');
  await wait(() => ar.pending.has('snapshots'), 'History smoke: compare busy state');
  await idle('snapshots', 'History smoke: compare finished');
  const status = name => ui.diff.files.find(file => file.path === `${dir}/${name}`)?.status;
  check(status('a.txt') === 'changed' && status('b.txt') === 'removed' && status('c.txt') === 'unchanged' && status('d.txt') === 'added', `History smoke: snapshot diff statuses ${JSON.stringify(ui.diff.files.map(file => [file.path, file.status]))}`);
  ui.fileBox.querySelector(`[data-path="${dir}/a.txt"] button`).click();
  check(ui.diffView.textContent.includes('-a1') && ui.diffView.textContent.includes('+a2'), 'History smoke: changed text file shows its diff');
  for (const name of ['a.txt', 'b.txt']) ui.fileBox.querySelector(`[data-path="${dir}/${name}"] input`).click();
  check(ui.checked.size === 2, 'History smoke: paths selected');
  click(ar.tools.get('snapshots').body, '還原選取的檔案…');
  await confirmDialog('History smoke: snapshot restore confirmation');
  await idle('snapshots', 'History smoke: snapshot restored');
  check((await rpc(a, 'read', `${dir}/a.txt`)).content === 'a1\n' && (await rpc(a, 'read', `${dir}/b.txt`)).content === 'b1\n', 'History smoke: selected paths restored');
  check((await rpc(a, 'read', `${dir}/d.txt`)).content === 'd1\n', 'History smoke: unselected path untouched');
  check(!ui.results.hidden && ui.results.textContent.includes(`${dir}/a.txt`) && ui.results.textContent.includes('已還原'), 'History smoke: per-path outcome shown');
  // Deleting a snapshot needs a confirmation and removes only the PC record.
  click(ar.tools.get('snapshots').body, '刪除快照…');
  await confirmDialog('History smoke: snapshot delete confirmation'); await idle('snapshots', 'History smoke: snapshot deleted');
  check(ui.list.length === 0, 'History smoke: snapshot removed from the list');
  check((await rpc(a, 'read', `${dir}/a.txt`)).content === 'a1\n', 'History smoke: device untouched by snapshot deletion');
  // History is stored in the isolated smoke profile, never in the user's real directory.
  const stored = await rpc(local, 'list', `${window.__smokeRoot}/profile/history/${a.profile.id}/versions`);
  check(stored.entries.length >= 5, 'History smoke: history is stored under the smoke profile');
  return { path };
};
// Called once the device is offline: PC-side history needs no connection.
window.historyOfflineSmoke = async ({ runtime: ar, entry: a, check, path }) => {
  const result = await api['history-read']({ apiVersion: 1, operation: 'history.versions', device: a.profile.id, input: { path } });
  check(result.versions.length >= 5, 'History smoke: versions readable while the device is offline');
  await ar.historySelectFile(path);
  await ar.historySelectVersion(ar.historyUi.versions[0]);
  check(ar.historyUi.compare.value === 'previous', 'History smoke: offline default compares with the previous version');
  let refused = false;
  try { await api['history-read']({ apiVersion: 1, operation: 'history.diff', device: a.profile.id, input: { from: { version: ar.historyUi.versions[0].id }, to: { current: true } } }); } catch (error) { refused = true; }
  check(refused, 'History smoke: comparing with the device needs a session');
};

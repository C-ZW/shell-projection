// Desktop driving a real serial console (OpenWrt in QEMU, started by scripts/test-serial-desktop.cjs).
// Selected by <smoke root>/serial-desktop.json ({ "path": "<pty>", "baudRate": 115200 }).
// Every step goes through the real windows: the connection dialog, the terminal toolbar, the file
// manager, the editor, the snapshots window and the Back to Console action.
// Milestones are logged as "STEP n: ..." so the runner can print progress while the app runs.
(async () => {
  const started = Date.now(), steps = [];
  const wait = async (predicate, label, ms = 60000) => {
    window.__smokeStep?.(label); const end = Date.now() + ms;
    while (Date.now() < end) { if (await predicate()) return; await new Promise(resolve => setTimeout(resolve, 50)); }
    throw new Error(`Timed out after ${ms / 1000}s: ${label}`);
  };
  const check = (value, message) => { if (!value) throw new Error(message); };
  let current = 'start';
  const step = (number, name) => { current = `${number}. ${name}`; steps.push({ step: current, atMs: Date.now() - started }); window.__smokeStep?.(`STEP ${current}`); };
  // Button labels are matched in both interface languages.
  const find = (node, ...labels) => [...node.querySelectorAll('button')].find(item => labels.includes(item.textContent));
  const click = (node, ...labels) => { const found = find(node, ...labels); check(found, `Button not found: ${labels.join(' / ')}`); check(!found.disabled, `Button disabled: ${labels[0]}`); found.click(); };
  const confirmDialog = async label => { await wait(() => document.querySelector('#action-dialog').open, label); document.querySelector('#action-confirm').click(); await wait(() => !document.querySelector('#action-dialog').open, `${label} closed`); };
  const idle = (runtime, tool, label) => wait(() => !runtime.pending.has(tool), label);
  // The xterm buffer as logical lines (wrapped rows are joined).
  const terminalText = runtime => {
    const buffer = runtime.term.buffer.active, lines = [];
    for (let i = 0; i < buffer.length; i++) {
      const line = buffer.getLine(i); if (!line) continue;
      const text = line.translateToString(false);
      if (line.isWrapped && lines.length) lines[lines.length - 1] += text; else lines.push(text);
    }
    return lines.map(line => line.trimEnd()).join('\n');
  };
  const type = (runtime, text) => runtime.term.input(text, true);
  const bytesOf = text => new TextEncoder().encode(text).length;
  try {
    // ---- 1. open a serial profile; the terminal shows the console ----
    step(1, 'open a serial profile to the console port');
    const local = await api['device-connect']({ type: 'local' });
    const config = JSON.parse((await api['device-request']({ apiVersion: 1, session: { id: local.profile.id, generation: local.generation }, operation: 'files.read', input: `${window.__smokeRoot}/serial-desktop.json` })).content);
    openConnect();
    const form = document.querySelector('#connect-form');
    check(document.querySelector('#connection-dialog').open, 'Connection dialog did not open');
    form.querySelector('input[name="type"][value="serial"]').click();
    check(!document.querySelector('#serial-fields').hidden, 'Serial fields are not shown after choosing Serial');
    form.elements.path.value = config.path; form.elements.baudRate.value = String(config.baudRate);
    form.requestSubmit();
    await wait(() => [...deviceApps.runtimes.values()].some(runtime => runtime.entry.profile.type === 'serial'), 'serial device window created');
    const runtime = [...deviceApps.runtimes.values()].find(item => item.entry.profile.type === 'serial');
    await wait(() => !document.querySelector('#connection-dialog').open, 'connection dialog closed');
    check(runtime.entry.state === 'serial-login', `Serial profile state after connecting: ${runtime.entry.state}`);
    check(runtime.entry.profile.path === config.path, 'Serial profile keeps the console port path');
    const terminal = runtime.tools.get('terminal');
    check(terminal && !terminal.node.hidden, 'Terminal window is not open for a serial profile');
    // The console was activated before the app attached; show the prompt (one Enter, or the activation banner).
    await new Promise(resolve => setTimeout(resolve, 2000));
    if (!/root@OpenWrt/.test(terminalText(runtime))) type(runtime, '\r');
    await wait(() => /root@OpenWrt/.test(terminalText(runtime)), 'terminal shows the console prompt (root@OpenWrt)', 30000);
    check(!runtime.serialLoginHelp.hidden && !runtime.serialProbe.hidden, 'Login help and the Enable Serial GUI button are shown while waiting for login');
    check(runtime.serialConsole.hidden, 'Back to Console is hidden before GUI mode is enabled');

    // ---- 2. enable Serial GUI mode ----
    step(2, 'enable Serial GUI mode (serial-probe)');
    click(terminal.body, '已登入，啟用 Serial GUI', 'Logged In — Enable Serial GUI');
    await wait(() => runtime.online && runtime.entry.info, 'GUI mode enabled, device info present');
    await idle(runtime, 'terminal', 'enable GUI task finished');
    check(runtime.entry.info.home && runtime.entry.info.writable !== false, `Device info: ${JSON.stringify(runtime.entry.info)}`);
    await wait(() => runtime.listing, 'file manager lists the home folder');
    const home = runtime.entry.info.home.replace(/\/+$/, '') || '/', dir = `${home}/sp-desktop-demo`;
    check(runtime.serialProbe.hidden && !runtime.serialConsole.hidden, 'Back to Console is offered once GUI mode is on');
    const rpc = (command, payload) => runtime.rpc(command, payload);

    // ---- 3. files: a directory with three text files, then a snapshot ----
    step(3, 'create a directory with three text files and take a snapshot');
    runtime.open('files');
    await runtime.loadFiles(home);
    const newItem = async (directory, name) => {
      const done = runtime.newItem(directory);
      await wait(() => document.querySelector('#action-dialog').open && document.querySelector('#action-input').value === '', `new ${directory ? 'folder' : 'file'} dialog`);
      document.querySelector('#action-input').value = name; document.querySelector('#action-confirm').click();
      await done; await idle(runtime, 'files', `created ${name}`); await idle(runtime, 'editor', `${name} opened`);
    };
    const edit = async (path, content, label) => {
      await wait(() => runtime.file?.path === path, `editor shows ${path}`);
      runtime.editorText.value = content; runtime.editorText.dispatchEvent(new Event('input'));
      await wait(() => !runtime.save.disabled, `${label}: Save enabled`);
      runtime.save.click();
      await wait(() => !runtime.pending.has('editor') && !runtime.dirty(), `${label}: saved`);
      check(runtime.tools.get('editor').status.textContent.length > 0 && runtime.file.content === content, `${label}: editor holds the saved content`);
    };
    await newItem(true, 'sp-desktop-demo');
    await runtime.loadFiles(dir);
    check(runtime.listing.path === dir, `Listing path ${runtime.listing.path}`);
    const original = { 'a.txt': 'alpha one\n', 'b.txt': 'bravo one\n', 'c.txt': 'charlie one\n' };
    for (const [name, content] of Object.entries(original)) { await newItem(false, name); await edit(`${dir}/${name}`, content, `create ${name}`); }
    for (const [name, content] of Object.entries(original)) check((await rpc('read', `${dir}/${name}`)).content === content, `${name} content on the device`);
    runtime.open('snapshots');
    const ui = runtime.snapshotsUi;
    ui.folder.value = dir; ui.name.value = 'serial desktop snapshot';
    click(runtime.tools.get('snapshots').body, '建立快照', 'Create Snapshot');
    await wait(() => runtime.pending.has('snapshots') || ui.list.length === 1, 'snapshot started');
    await idle(runtime, 'snapshots', 'snapshot created');
    check(ui.list.length === 1 && ui.selected?.name === 'serial desktop snapshot' && ui.selected.files === 3, `Snapshot list: ${JSON.stringify(ui.list)}`);
    check(!ui.selected.skipped, `Snapshot skipped ${ui.selected.skipped} files`);

    // ---- 4. edit one file, add one, delete one ----
    step(4, 'edit a.txt, add d.txt, delete b.txt');
    runtime.open('files');
    await runtime.openEntry({ path: `${dir}/a.txt`, name: 'a.txt', type: 'file' });
    await edit(`${dir}/a.txt`, 'alpha TWO\nsecond line\n', 'edit a.txt');
    await newItem(false, 'd.txt'); await edit(`${dir}/d.txt`, 'delta one\n', 'create d.txt');
    runtime.open('files');
    await runtime.loadFiles(dir);
    const row = name => runtime.files.querySelector(`.device-file-row[data-path="${dir}/${name}"] .device-file-name`);
    check(row('b.txt'), 'b.txt is listed before deleting it');
    row('b.txt').dispatchEvent(new MouseEvent('click', { bubbles: true }));
    check(runtime.selection.size === 1 && runtime.selection.has(`${dir}/b.txt`), 'b.txt is selected');
    const deleting = runtime.deleteFiles(); await confirmDialog('delete b.txt confirmation'); await deleting;
    await idle(runtime, 'files', 'delete finished');
    await runtime.loadFiles(dir);
    check(runtime.listing.entries.map(entry => entry.name).sort().join(',') === 'a.txt,c.txt,d.txt', `Listing after the changes: ${runtime.listing.entries.map(entry => entry.name)}`);
    check((await rpc('read', `${dir}/a.txt`)).content === 'alpha TWO\nsecond line\n', 'a.txt edit reached the device');
    check(!(await rpc('stat', `${dir}/b.txt`)).exists, 'b.txt is gone from the device');

    // ---- 5. compare the snapshot with the current state ----
    step(5, 'compare the snapshot with the device');
    runtime.open('snapshots');
    click(runtime.tools.get('snapshots').body, '與裝置目前狀態比較', 'Compare with the Device');
    await wait(() => runtime.pending.has('snapshots') || ui.diff, 'compare started');
    await idle(runtime, 'snapshots', 'compare finished');
    check(ui.diff, 'No comparison result');
    const status = name => ui.diff.files.find(file => file.path === `${dir}/${name}`)?.status;
    const statuses = JSON.stringify(ui.diff.files.map(file => [file.path.split('/').pop(), file.status]));
    check(status('a.txt') === 'changed' && status('b.txt') === 'removed' && status('c.txt') === 'unchanged' && status('d.txt') === 'added' && ui.diff.files.length === 4, `Snapshot diff statuses: ${statuses}`);
    ui.fileBox.querySelector(`[data-path="${dir}/a.txt"] button.history-item`).click();
    check(ui.diffView.textContent.includes('-alpha one') && ui.diffView.textContent.includes('+alpha TWO') && ui.diffView.textContent.includes('+second line'), `Diff view for a.txt: ${ui.diffView.textContent}`);

    // ---- 6. restore the snapshot for the selected paths ----
    step(6, 'restore the selected paths from the snapshot');
    click(runtime.tools.get('snapshots').body, '全選可還原項目', 'Select All');
    check(ui.checked.size === 3 && ui.checked.has(`${dir}/a.txt`) && ui.checked.has(`${dir}/b.txt`) && ui.checked.has(`${dir}/d.txt`), `Selected for restore: ${[...ui.checked]}`);
    click(runtime.tools.get('snapshots').body, '還原選取的檔案…', 'Restore Selected…');
    await confirmDialog('snapshot restore confirmation');
    await idle(runtime, 'snapshots', 'restore finished');
    check(!ui.results.hidden && !ui.results.querySelector('.history-failed'), `Restore results: ${ui.results.textContent}`);
    for (const [name, content] of Object.entries(original)) { const read = await rpc('read', `${dir}/${name}`); check(read.content === content, `${name} after restore: ${JSON.stringify(read.content)}`); }
    check(!(await rpc('stat', `${dir}/d.txt`)).exists, 'd.txt (added since the snapshot) was removed by the restore');
    await wait(() => ui.diff && ui.diff.files.every(file => file.status === 'unchanged'), 'comparison after restore shows no differences');
    // The editor held a.txt open; it must show the restored content.
    await wait(() => runtime.file?.path !== `${dir}/a.txt` || runtime.editorText.value === 'alpha one\n', 'open editor reloaded with the restored a.txt');

    // ---- 7. Back to Console: live console, console log, device state read through the console ----
    step(7, 'Back to Console, live console, console log, state read through the console');
    runtime.open('terminal');
    click(terminal.body, '回到主控台', 'Back to Console');
    await wait(() => runtime.entry.state === 'serial-login' && !runtime.pending.has('terminal'), 'device is back in console mode');
    check(!runtime.online && !runtime.serialLoginHelp.hidden, 'Terminal shows the login help again after Back to Console');
    check(runtime.serialConsole.hidden && !runtime.serialProbe.hidden, 'Back to Console is hidden and Enable GUI offered again');
    type(runtime, 'echo mark$((20+2))er\r');
    await wait(() => /^mark22er$/m.test(terminalText(runtime)), 'terminal prints the echo marker output (mark22er)', 30000);
    // Contents read through the console, not through GUI mode.
    type(runtime, `for f in a b c d; do echo "F:$f:$(cat ${dir}/$f.txt 2>&1)"; done; echo LS:$(ls ${dir}); echo STG:$(for d in /tmp /var/tmp /run /dev/shm ${home} /; do ls -A $d 2>/dev/null; done | grep -c shell-projection-serial); echo CHECKED_$((20+2))\r`);
    await wait(() => /^CHECKED_22$/m.test(terminalText(runtime)), 'console check finished', 30000);
    const shown = terminalText(runtime), line = prefix => (new RegExp(`^${prefix}(.*)$`, 'm').exec(shown) || [])[1];
    const consoleState = { a: line('F:a:'), b: line('F:b:'), c: line('F:c:'), d: line('F:d:'), ls: line('LS:'), staging: line('STG:') };
    check(consoleState.a === 'alpha one' && consoleState.b === 'bravo one' && consoleState.c === 'charlie one', `Files read through the console: ${JSON.stringify(consoleState)}`);
    check(/No such file/.test(consoleState.d || ''), `d.txt must not exist on the device: ${JSON.stringify(consoleState)}`);
    check(consoleState.ls === 'a.txt b.txt c.txt', `Directory listing through the console: ${JSON.stringify(consoleState)}`);
    check(consoleState.staging === '0', `Staging folders left on the device after Back to Console: ${JSON.stringify(consoleState)}`);
    // Console log: the panel and the stored file.
    const info = await api['console-log-info']({ id: runtime.id });
    await wait(async () => (await api['console-log-tail']({ id: runtime.id })).text.includes('mark22er'), 'console log records the console output', 30000);
    const tail = (await api['console-log-tail']({ id: runtime.id })).text;
    check(info.enabled && /serial-logs\/profile-[0-9a-f]+\.log$/.test(info.path.replace(/\\/g, '/')), `Console log info: ${JSON.stringify(info)}`);
    check(/session start/.test(tail), 'Console log has a session header');
    click(terminal.body, '主控台紀錄', 'Console log');
    await wait(() => runtime.consoleLog.panel.hidden === false && runtime.consoleLog.panel.querySelector('.console-log-view').textContent.includes('mark22er'), 'console log panel shows the marker');
    click(terminal.body, '主控台紀錄', 'Console log');
    const logInfo = await api['console-log-info']({ id: runtime.id });
    check(logInfo.size > 0, 'Console log file is not empty');

    // ---- 8. GUI mode again: round trip, then clean up ----
    step(8, 'enable GUI mode again, list the directory, clean up');
    click(terminal.body, '已登入，啟用 Serial GUI', 'Logged In — Enable Serial GUI');
    await wait(() => runtime.online && runtime.entry.info, 'GUI mode enabled again');
    await idle(runtime, 'terminal', 'second enable finished');
    runtime.open('files');
    await runtime.loadFiles(dir);
    check(runtime.listing.entries.map(entry => entry.name).sort().join(',') === 'a.txt,b.txt,c.txt', `Second listing: ${runtime.listing.entries.map(entry => entry.name)}`);
    for (const entry of runtime.listing.entries) runtime.selection.add(entry.path);
    runtime.renderFiles();
    const deletingAll = runtime.deleteFiles(); await confirmDialog('clean up: delete files confirmation'); await deletingAll;
    await idle(runtime, 'files', 'files deleted');
    await runtime.loadFiles(home);
    runtime.files.querySelector(`.device-file-row[data-path="${dir}"] .device-file-name`)?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    check(runtime.selection.size === 1 && runtime.selection.has(dir), `Selection for removing the directory: ${[...runtime.selection]}`);
    const deletingDir = runtime.deleteFiles(); await confirmDialog('clean up: delete directory confirmation'); await deletingDir;
    await idle(runtime, 'files', 'directory deleted');
    check(!(await rpc('stat', dir)).exists, 'Demo directory is still on the device');
    // Leave the device on its console so the runner can inspect it afterwards.
    runtime.open('terminal');
    click(terminal.body, '回到主控台', 'Back to Console');
    await wait(() => runtime.entry.state === 'serial-login' && !runtime.pending.has('terminal'), 'device left on its console');
    steps.push({ step: 'done', atMs: Date.now() - started });
    window.__smokeStep?.('STEP done');

    await window.__TAURI__.core.invoke('smoke_report', { result: { ok: true, steps, profileId: runtime.id, home, dir, consoleState, consoleLog: { path: info.path, bytes: logInfo.size, tailBytes: bytesOf(tail) }, tests: ['serial profile opened through the connection dialog', 'console prompt in the terminal', 'Serial GUI mode enabled from the terminal', 'files and editor over serial', 'snapshot created', 'snapshot diff (changed/added/removed/unchanged)', 'snapshot restore of selected paths', 'Back to Console', 'live console echo', 'device state read through the console', 'console log recorded output', 'GUI mode re-enabled and directory listed', 'device directory cleaned up'] } });
  } catch (error) {
    let screen = '';
    try { const rt = [...deviceApps.runtimes.values()].find(item => item.entry.profile.type === 'serial'); if (rt?.term) screen = terminalText(rt).split('\n').slice(-25).join('\n'); } catch {}
    window.__smokeStep?.(`failed at ${current}: ${error.message || error}`);
    await window.__TAURI__.core.invoke('smoke_report', { result: { ok: false, failedAt: current, steps, error: `${error.message || error}\n${error.stack || ''}`, terminalTail: screen } });
  }
})();

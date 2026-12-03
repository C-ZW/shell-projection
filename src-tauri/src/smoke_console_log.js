// Serial console log panel without real serial hardware: a simulated serial-login entry
// whose log file the test script seeds in <smoke root>/profile/serial-logs. A real serial
// session (and the writer appending to the log) needs the QEMU-backed test instead.
window.smokeSerialId = 'profile-5e71a1';
window.openSmokeSerial = () => {
  const entry = { profile: { id: window.smokeSerialId, type: 'serial', label: 'Serial fixture', path: '/dev/test' }, state: 'serial-login', generation: 1, info: null };
  const runtime = new DeviceApp(entry); runtime.rpc = async () => {}; deviceApps.runtimes.set(runtime.id, runtime);
  openDevice(entry);
  return { entry, runtime };
};
window.closeSmokeSerial = async runtime => {
  runtime.observer.disconnect(); runtime.term.dispose(); await windows.close(runtime.tools.get('terminal').id); deviceApps.runtimes.delete(runtime.id);
};
// Opens the panel and checks its controls are in the current language. Returns helpers.
window.consoleLogPanelSmoke = async ({ runtime, wait, check, english }) => {
  const text = (zh, en) => english ? en : zh;
  const body = runtime.tools.get('terminal').body, panel = runtime.consoleLog.panel;
  const control = [...body.querySelectorAll('button')].find(node => node.textContent === text('主控台紀錄', 'Console log'));
  check(control, `Console log: control is labelled in ${english ? 'English' : 'Chinese'}`);
  check(panel.hidden, 'Console log: panel starts closed');
  control.click();
  check(!panel.hidden, 'Console log: control opens the panel');
  const view = panel.querySelector('.console-log-view'), path = panel.querySelector('.console-log-path');
  const logPath = `${window.__smokeRoot}/profile/serial-logs/${runtime.id}.log`;
  await wait(() => path.textContent.startsWith(`${logPath} · `), 'Console log: path and size shown');
  const labels = [...panel.querySelectorAll('button')].map(node => node.textContent);
  for (const label of [text('重新整理', 'Refresh'), text('清除', 'Clear'), text('在 Finder 顯示', 'Reveal in Finder')]) check(labels.includes(label), `Console log: ${label} action`);
  check(panel.querySelector('.console-log-keep').textContent.includes(text('保留主控台紀錄', 'Keep console log')), 'Console log: keep setting is localized');
  check(view.getAttribute('aria-label') === text('主控台紀錄（唯讀）', 'Console log (read-only)'), 'Console log: view accessible label is localized');
  check(panel.textContent.includes(text('僅涵蓋主控台／登入階段', 'Covers the console/login phase only')), 'Console log: scope note is localized');
  const action = label => [...panel.querySelectorAll('button')].find(node => node.textContent === label);
  return { control, panel, view, path, logPath, refresh: action(text('重新整理', 'Refresh')), clear: action(text('清除', 'Clear')), empty: text('（尚無紀錄）', '(No log yet)') };
};
// Full Refresh / Clear behavior against the seeded log (Traditional Chinese device smoke).
window.consoleLogSmoke = async ({ local, rpc, wait, check }) => {
  const { runtime } = window.openSmokeSerial();
  const ui = await window.consoleLogPanelSmoke({ runtime, wait, check, english: false });
  const seeded = await rpc(local, 'read', ui.logPath);
  check(seeded.content.includes('U-Boot smoke console line'), 'Console log: seeded log exists');
  await wait(() => ui.view.textContent.includes('U-Boot smoke console line'), 'Console log: seeded content shown');
  check(ui.path.textContent === `${ui.logPath} · ${bytes(new TextEncoder().encode(seeded.content).length)}`, `Console log: size shown ${ui.path.textContent}`);
  // Refresh shows content appended after the panel opened.
  const appended = `${seeded.content}[2026-01-01T00:00:01Z] login: smoke appended line\n`;
  await rpc(local, 'save', { path: ui.logPath, version: seeded.version, content: appended });
  check(!ui.view.textContent.includes('smoke appended line'), 'Console log: view is not live before Refresh');
  ui.refresh.click();
  await wait(() => ui.view.textContent.includes('smoke appended line') && ui.path.textContent.endsWith(bytes(new TextEncoder().encode(appended).length)), 'Console log: Refresh reads the file again');
  // Clear is confirmed; cancelling keeps the log, confirming removes it and the rotated file.
  ui.clear.click();
  await wait(() => document.querySelector('#action-dialog').open && document.querySelector('#action-title').textContent === '清除主控台紀錄？', 'Console log: clear confirmation');
  document.querySelector('#action-cancel').click();
  await new Promise(resolve => setTimeout(resolve, 100));
  check((await rpc(local, 'stat', ui.logPath)).exists && (await rpc(local, 'stat', `${ui.logPath}.1`)).exists && ui.view.textContent.includes('smoke appended line'), 'Console log: cancelled clear keeps the log');
  ui.clear.click();
  await wait(() => document.querySelector('#action-dialog').open, 'Console log: clear confirmation again');
  document.querySelector('#action-confirm').click();
  await wait(() => ui.view.textContent === ui.empty && ui.path.textContent === `${ui.logPath} · ${bytes(0)}`, 'Console log: cleared view');
  check(!(await rpc(local, 'stat', ui.logPath)).exists && !(await rpc(local, 'stat', `${ui.logPath}.1`)).exists, 'Console log: clear removes the log and its rotated file');
  ui.control.click(); check(ui.panel.hidden, 'Console log: control closes the panel');
  await window.closeSmokeSerial(runtime);
};

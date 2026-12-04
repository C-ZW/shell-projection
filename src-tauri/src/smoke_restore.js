(async () => {
  const wait = async (predicate, label) => { const end = Date.now() + 20000; while (Date.now() < end) { if (await predicate()) return; await new Promise(r => setTimeout(r, 40)); } throw new Error(`Timed out: ${label}`); };
  const check = (condition, message) => { if (!condition) throw new Error(message); };
  const shortcut = selector => document.querySelector(selector).dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
  try {
    const api = window.projection;
    await wait(() => typeof window.htmlSmoke === 'function', 'HTML runtime restoration');
    await window.htmlSmoke(true);
    await wait(() => document.querySelectorAll('#custom-shortcuts button').length === 2, 'persisted app entries after process restart');
    const entries = await api['custom-list'](), log = entries.find(app => app.definition.name === '原生日誌測試'), notes = entries.find(app => app.definition.name === '筆記測試');
    shortcut(`#custom-shortcuts [data-view="custom-${log.id}"]`);
    const selector = `#view-custom-${log.id}`;
    await wait(() => document.querySelector(`${selector} [data-field="path"]`)?.value === `${window.__smokeRoot}/persist.log`, 'form value restored');
    await wait(() => !document.querySelector(`${selector} [data-custom-read]`).disabled, 'restoration ready');
    check(document.querySelector(`${selector} [data-target="device"]`).value === 'local', 'local binding restored');
    check(document.querySelector(`${selector} [data-field="lines"]`).value === '17', 'number value restored');
    check(document.querySelector(`${selector} [data-field="access_token"]`).value === '', 'secret excluded');
    check(document.querySelector(`${selector} [data-custom-interval]`).value === '11', 'interval restored');
    check(document.querySelector(`${selector} [data-custom-auto]`).checked, 'auto preference restored');
    await wait(() => document.querySelector(`${selector} .custom-output`)?.textContent === 'fresh after restart\n', 'fresh state read after restart');
    shortcut(`#custom-shortcuts [data-view="custom-${notes.id}"]`);
    const ns = `#view-custom-${notes.id}`;
    await wait(() => { const node = document.querySelector(`${ns} [data-custom-read]`); return node && !node.disabled; }, 'offline app restoration');
    const before = await api['custom-state-load']({ id: notes.id, revision: notes.revision });
    const profile = before.preferences.bindings.reader;
    check(profile.startsWith('profile-'), 'stable connection ID persisted');
    check(document.querySelector(`${ns} [data-target="reader"]`).value === profile, 'offline binding retained');
    check(document.querySelector(`${ns} .custom-status`).textContent.includes('原裝置'), 'offline status visible');
    check(!document.querySelector(`${ns} .custom-output`), 'offline app did not run');
    // Reconnect this Mac the way a user does: Settings > Advanced > Open local Mac tools.
    document.querySelector('#system-menu-button').click(); document.querySelector('#system-menu [data-view="settings"]').click();
    document.querySelector('#advanced-settings').open = true; document.querySelector('#advanced-local-open').click();
    await wait(() => deviceApps.entries.some(entry => entry.profile.type === 'local' && entry.state === 'connected'), 'local device reconnected from Settings');
    const connected = deviceApps.entries.find(entry => entry.profile.type === 'local' && entry.state === 'connected');
    check(connected.profile.id === profile && deviceApps.runtimes.get(profile)?.tools.has('files'), 'reconnection kept identity');
    await wait(() => document.querySelector(`${ns} [data-source="notes"] .custom-output`)?.textContent === notes.definition.inputs[1].default, 'same target reconnect resumes reads');
    const context = await api['custom-context']();
    check(context.sessions[profile] === connected.generation, 'custom apps see the reconnected session');
    let denied = false;
    try { await api['custom-read']({ id: notes.id, revision: notes.revision, operation: 'notes', parameters: {}, generations: { ...context.sessions, [`profile-${'0'.repeat(64)}`]: connected.generation }, bindings: { reader: `profile-${'0'.repeat(64)}`, writer: 'local' } }); } catch { denied = true; }
    check(denied, 'different profile cannot use active session');
    const reset = [...document.querySelectorAll(`${selector} button`)].find(button => button.textContent === '恢復使用設定'); reset.click();
    await wait(() => document.querySelector(`${selector} [data-target="device"]`).value === '', 'reset clears remembered binding');
    check(document.querySelector(`${selector} [data-field="path"]`).value === log.definition.inputs[0].default, 'reset restores definition defaults');
    check(!document.querySelector(`${selector} [data-custom-auto]`).checked, 'reset stops auto refresh');
    await api['custom-remove']({ id: log.id, revision: log.revision }); await api['custom-remove']({ id: notes.id, revision: notes.revision });
    await wait(() => !document.querySelector('#custom-shortcuts button'), 'remove app and state');
    await window.__TAURI__.core.invoke('smoke_report', { result: { ok: true, tests: ['process restart restores preferences', 'sensitive values excluded', 'fresh read after restart', 'offline binding preserved', 'stable profile reconnect', 'wrong profile rejected', 'reset user preferences', 'exit flushes pending saves'] } });
  } catch (error) { await window.__TAURI__.core.invoke('smoke_report', { result: { ok: false, error: error.stack || String(error) } }); }
})();

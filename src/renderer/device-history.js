'use strict';
// PC-side file history and snapshots (docs/history.md). Everything goes through the
// history-read / history-write commands, which carry the core operation envelope.
// PC-only operations address the device by its stable id and work while it is offline;
// operations that touch the device carry the pinned session generation like other requests.
names.history = t("歷史版本","History");
names.snapshots = t("快照","Snapshots");

function historyOperationLabel(version) {
  if (version.cause?.startsWith('history.restore:')) return t("還原","Restore");
  return ({
    'files.write': t("儲存","Save"), 'files.create': t("建立","Create"), 'files.remove': t("刪除","Delete"),
    'files.rename': t("改名","Rename"), 'files.install': t("傳輸","Transfer"),
  })[version.operation] || version.operation;
}
function historyStateLabel(version) {
  if (version.state === 'absent') return t("檔案不存在","File absent");
  if (version.state === 'skipped') return t("未保存內容","Content not captured");
  return version.size === null || version.size === undefined ? '' : bytes(version.size);
}
function historyStamp(ms) { return new Date(ms).toLocaleString(uiLocale(), { hour12: false }); }
function historyDiffStatus(status) {
  return ({ changed: t("已變更","Changed"), added: t("新增（快照沒有）","Added since the snapshot"), removed: t("已刪除（快照有、現在沒有）","Removed since the snapshot"), unknown: t("無法比較","Cannot compare"), unchanged: t("未變更","Unchanged") })[status] || status;
}
// Reasons come from the core in English; keep the diagnostic, translate the stable prefix.
function historySkipReason(reason) {
  const known = [
    ['symbolic link (not followed)', t("符號連結（不跟隨）","Symbolic link (not followed)")],
    ['not a regular file', t("不是一般檔案","Not a regular file")],
    ['does not exist', t("不存在","Does not exist")],
  ];
  for (const [english, text] of known) if (reason === english) return text;
  const prefixes = [
    ['larger than maxFileBytes', t("超過單檔大小上限","Larger than the per-file size limit")],
    ['maxFiles reached', t("已達檔案數量上限","File count limit reached")],
    ['maxBytes reached', t("已達總大小上限","Total size limit reached")],
    ['entry limit reached', t("已達項目數量上限","Entry limit reached")],
    ['grew beyond maxFileBytes', t("讀取時超過單檔大小上限","Grew beyond the per-file size limit while reading")],
    ['not covered by', t("快照未涵蓋：","Not covered by the snapshot:")],
    ['read failed:', t("讀取失敗：","Read failed:")], ['stat failed:', t("無法取得檔案資訊：","Could not stat:")], ['list failed:', t("無法列出資料夾：","Could not list:")],
  ];
  for (const [english, text] of prefixes) if (reason.startsWith(english)) return `${text}${reason.slice(english.length)}`;
  return reason;
}
// Minimal line diff for comparing a version with unsaved editor text (the core only
// compares recorded content and the device's current content).
function historyLineDiff(oldText, newText, labels, context = 3) {
  const split = text => { const lines = text.split('\n'); if (lines.length && lines[lines.length - 1] === '') lines.pop(); return lines; };
  const a = split(oldText), b = split(newText), n = a.length, m = b.length, w = m + 1;
  if (n * m > 4000000) throw new Error(t("檔案太大，無法在此與編輯內容比較","Too large to compare with the editor text here"));
  const table = new Uint32Array((n + 1) * w);
  for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) table[i * w + j] = a[i] === b[j] ? table[(i + 1) * w + j + 1] + 1 : Math.max(table[(i + 1) * w + j], table[i * w + j + 1]);
  const ops = []; let i = 0, j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) { ops.push([' ', a[i]]); i++; j++; }
    else if (table[(i + 1) * w + j] >= table[i * w + j + 1]) ops.push(['-', a[i++]]);
    else ops.push(['+', b[j++]]);
  }
  while (i < n) ops.push(['-', a[i++]]);
  while (j < m) ops.push(['+', b[j++]]);
  const changes = ops.flatMap((op, index) => op[0] === ' ' ? [] : [index]);
  if (!changes.length) return '';
  const oldPos = [], newPos = []; let o = 0, p = 0;
  for (const [kind] of ops) { oldPos.push(o); newPos.push(p); if (kind !== '+') o++; if (kind !== '-') p++; }
  const hunks = []; let start = Math.max(0, changes[0] - context), end = Math.min(ops.length, changes[0] + context + 1);
  for (const change of changes.slice(1)) {
    if (change - context <= end) end = Math.min(ops.length, change + context + 1);
    else { hunks.push([start, end]); start = Math.max(0, change - context); end = Math.min(ops.length, change + context + 1); }
  }
  hunks.push([start, end]);
  const out = [`--- ${labels[0]}`, `+++ ${labels[1]}`];
  for (const [from, to] of hunks) {
    const slice = ops.slice(from, to), oldLen = slice.filter(op => op[0] !== '+').length, newLen = slice.filter(op => op[0] !== '-').length;
    out.push(`@@ -${oldLen ? oldPos[from] + 1 : oldPos[from]},${oldLen} +${newLen ? newPos[from] + 1 : newPos[from]},${newLen} @@`);
    for (const [kind, line] of slice) out.push(`${kind}${line}`);
  }
  return `${out.join('\n')}\n`;
}
// Read-only diff pane: every line is its own text node, so file content is never parsed as HTML.
function historyShowText(pre, text) {
  pre.replaceChildren();
  const lines = text.split('\n'); if (lines.length > 1 && lines[lines.length - 1] === '') lines.pop();
  for (const line of lines) {
    const kind = line.startsWith('+++') || line.startsWith('---') ? 'diff-head' : line.startsWith('@@') ? 'diff-hunk' : line.startsWith('+') ? 'diff-add' : line.startsWith('-') ? 'diff-del' : '';
    pre.append(element('span', line || ' ', `diff-line ${kind}`.trim()));
  }
}
function historyShowDiff(pre, file) {
  if (!file) return historyShowText(pre, t("沒有可顯示的差異。","Nothing to show."));
  if (file.status === 'unchanged') return historyShowText(pre, t("沒有差異：內容相同。","No differences: the content is identical."));
  if (file.status === 'unknown') return historyShowText(pre, t("無法比較：{reason}","Cannot compare: {reason}",{reason:historySkipReason(file.reason || '')}));
  if (file.diff === undefined) return historyShowText(pre, file.binary ? t("二進位檔案：{status}。不顯示文字差異。","Binary file: {status}. No text diff is shown.",{status:historyDiffStatus(file.status)}) : t("{status}。內容過大，不顯示文字差異。","{status}. Too large for a text diff.",{status:historyDiffStatus(file.status)}));
  historyShowText(pre, file.diff);
  if (file.truncated) pre.append(element('span', t("… 差異過長，已截斷 …","… diff truncated …"), 'diff-line diff-hunk'));
}
// A busy marker that stays visible until every overlapping operation has finished.
function historyBusy(progress, action) {
  progress.dataset.n = String(Number(progress.dataset.n || 0) + 1); progress.hidden = false;
  return action().finally(() => { const n = Number(progress.dataset.n) - 1; progress.dataset.n = String(n); progress.hidden = n > 0 ? false : true; });
}
function historyRecordingToggle() {
  const box = element('input'); box.type = 'checkbox'; box.checked = desktopPrefs.value.historyRecording !== false;
  box.onchange = () => { desktopPrefs.value.historyRecording = box.checked; storeDesktopSettings(); };
  const label = element('label', undefined, 'console-log-keep'); label.title = t("關閉後，之後的寫入不會記錄，也無法還原。","When off, later writes are not recorded and restores are unavailable.");
  label.append(box, ' ', t("記錄檔案歷史","Record file history"));
  return label;
}
function historyRecordingOn() { return desktopPrefs.value.historyRecording !== false; }

DeviceApp.prototype.hist = function(kind, operation, input = null, generation = null) {
  const envelope = { apiVersion: 1, operation, input };
  if (generation === null) envelope.device = this.id; else envelope.session = { id: this.id, generation };
  return api[`history-${kind}`](envelope);
};
DeviceApp.prototype.historyStatus = function(tool, text) { const status = this.tools.get(tool)?.status; if (status) status.textContent = text; };
// Fatal errors use the shared error display; status text keeps the last message visible.
DeviceApp.prototype.historyFail = function(tool, error) { this.historyStatus(tool, error.message); toast(`${this.entry.profile.label}: ${error.message}`, true); };

const historyBaseCreate = DeviceApp.prototype.create;
DeviceApp.prototype.create = function(view) {
  const tool = historyBaseCreate.call(this, view);
  if (view === 'history' || view === 'snapshots') tool.body.insertBefore(view === 'history' ? this.buildHistory() : this.buildSnapshots(), tool.status);
  return tool;
};
const historyBaseOpen = DeviceApp.prototype.open;
DeviceApp.prototype.open = function(view) {
  historyBaseOpen.call(this, view);
  if (view === 'history' && !this.historyUi.loaded) { this.historyUi.loaded = true; this.historyLoadFiles(); }
  if (view === 'snapshots') this.snapshotsOpened();
};
const historyBaseUpdate = DeviceApp.prototype.update;
DeviceApp.prototype.update = function(entry) {
  historyBaseUpdate.call(this, entry);
  // A comparison belongs to the connection it was made on (a serial profile can reach another
  // board after a reconnect or a return to the console); restoring needs a fresh one.
  const snapshots = this.snapshotsUi;
  if (snapshots?.diff && (snapshots.diff.generation !== entry.generation || !this.online)) { snapshots.diff = null; snapshots.checked.clear(); this.snapshotRenderDiff(); }
  this.historyUi?.refreshState(); this.snapshotsUi?.refreshState();
};

// ---------- file history window ----------
DeviceApp.prototype.openHistory = function(path) {
  this.open('history');
  if (path) this.historySelectFile(path);
};
DeviceApp.prototype.buildHistory = function() {
  const ui = this.historyUi = { path: null, files: [], versions: [], selected: null, lastDiff: null, seq: 0, loaded: false };
  const root = element('div', undefined, 'history-view');
  const bar = element('div', undefined, 'app-toolbar file-tools');
  ui.pathInput = element('input'); ui.pathInput.placeholder = t("裝置上的檔案路徑（絕對路徑）","File path on the device (absolute)"); ui.pathInput.setAttribute('aria-label', t("歷史版本的檔案路徑","File path for history"));
  ui.pathInput.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); this.historySelectFile(ui.pathInput.value.trim()); } });
  ui.filter = selectField([['all', t("全部有歷史的檔案","All files with history")], ['deleted', t("已刪除的檔案","Deleted files")], ['folder', t("目前資料夾","Current folder")]], t("檔案篩選","File filter"));
  ui.filter.onchange = () => this.historyRenderFiles();
  ui.progress = element('progress'); ui.progress.hidden = true; ui.progress.setAttribute('aria-label', t("處理中","Working"));
  bar.append(ui.pathInput, button(t("顯示歷史","Show History"), () => this.historySelectFile(ui.pathInput.value.trim())), button(t("重新整理","Refresh"), () => this.historyReload()), ui.filter, historyRecordingToggle(), ui.progress);
  const columns = element('div', undefined, 'history-columns');
  ui.filesBox = element('div', undefined, 'history-list'); ui.filesBox.setAttribute('aria-label', t("有歷史紀錄的檔案","Files with history"));
  ui.versionsBox = element('div', undefined, 'history-list'); ui.versionsBox.setAttribute('aria-label', t("檔案版本（新到舊）","File versions (newest first)"));
  const detail = element('div', undefined, 'history-detail');
  const compareRow = element('div', undefined, 'app-toolbar file-tools');
  ui.compare = selectField([['current', t("與裝置目前內容比較","Compare with the device's current content")]], t("比較對象","Compare against"));
  ui.compare.onchange = () => this.historyShowVersionDiff();
  ui.restore = button(t("還原此版本","Restore this version"), () => this.historyRestore(), 'primary');
  compareRow.append(ui.compare, ui.restore);
  ui.diffView = element('pre', '', 'output history-diff'); ui.diffView.tabIndex = 0; ui.diffView.setAttribute('aria-label', t("差異（唯讀）","Diff (read-only)"));
  historyShowText(ui.diffView, t("選擇一個版本以顯示差異。","Select a version to show its diff."));
  detail.append(compareRow, ui.diffView);
  columns.append(ui.filesBox, ui.versionsBox, detail); root.append(bar, columns);
  ui.refreshState = () => {
    ui.restore.disabled = !ui.selected || !this.online || this.pending.has('history') || this.pending.has('editor');
    const current = ui.compare.querySelector('option[value="current"]'); if (current) current.disabled = !this.online;
  };
  ui.refreshState();
  return root;
};
DeviceApp.prototype.historyReload = function() {
  const ui = this.historyUi;
  return Promise.all([this.historyLoadFiles(), ui.path ? this.historySelectFile(ui.path, ui.selected?.id) : undefined]);
};
DeviceApp.prototype.historyLoadFiles = async function() {
  const ui = this.historyUi;
  try {
    const result = await historyBusy(ui.progress, () => this.hist('read', 'history.files', {}));
    ui.files = result.files; this.historyRenderFiles();
    this.historyStatus('history', ui.files.length ? t("{count} 個檔案有歷史紀錄","{count} files have history",{count:ui.files.length}) : t("這台裝置尚無歷史紀錄。檔案寫入後才會開始記錄。","No history for this device yet. Writes are recorded from now on."));
  } catch (error) { this.historyFail('history', error); }
};
DeviceApp.prototype.historyRenderFiles = function() {
  const ui = this.historyUi; ui.filesBox.replaceChildren();
  const folder = this.listing?.path ? `${this.listing.path.replace(/\/+$/, '')}/` : null;
  const deleted = file => file.latest.state === 'absent' && file.latest.phase === 'after';
  const shown = ui.files.filter(file => ui.filter.value === 'deleted' ? deleted(file) : ui.filter.value === 'folder' ? Boolean(folder) && file.path.startsWith(folder) : true);
  for (const file of shown) {
    const row = button('', () => this.historySelectFile(file.path), `history-item${file.path === ui.path ? ' selected' : ''}`);
    row.dataset.path = file.path;
    row.append(element('span', file.path), element('small', `${t("{count} 個版本","{count} versions",{count:file.versions})}${deleted(file) ? ` · ${t("已刪除","Deleted")}` : ''} · ${historyStamp(file.latest.timestamp)}`));
    ui.filesBox.append(row);
  }
  if (!shown.length) ui.filesBox.append(element('p', ui.files.length ? t("沒有符合的檔案。","No matching files.") : t("沒有紀錄。","No records."), 'muted'));
};
DeviceApp.prototype.historySelectFile = async function(path, keepVersion) {
  const ui = this.historyUi;
  if (!path || !path.startsWith('/')) { toast(t("請輸入檔案的絕對路徑（以 / 開頭）","Enter an absolute file path starting with /."), true); return; }
  const seq = ++ui.seq;
  ui.path = path; ui.pathInput.value = path; ui.selected = null; ui.lastDiff = null;
  ui.versionsBox.replaceChildren(); historyShowText(ui.diffView, t("選擇一個版本以顯示差異。","Select a version to show its diff."));
  for (const row of ui.filesBox.children) row.classList?.toggle('selected', row.dataset?.path === path);
  try {
    const result = await historyBusy(ui.progress, () => this.hist('read', 'history.versions', { path }));
    if (seq !== ui.seq) return;
    ui.versions = result.versions; this.historyRenderVersions();
    this.historyStatus('history', ui.versions.length ? t("{count} 個版本 · {path}","{count} versions · {path}",{count:ui.versions.length,path}) : t("此檔案沒有歷史紀錄：{path}","No history for this file: {path}",{path}));
    const keep = keepVersion && ui.versions.find(version => version.id === keepVersion);
    if (keep) this.historySelectVersion(keep);
  } catch (error) { if (seq === ui.seq) this.historyFail('history', error); }
  ui.refreshState();
};
DeviceApp.prototype.historyRenderVersions = function() {
  const ui = this.historyUi; ui.versionsBox.replaceChildren();
  for (const version of ui.versions) {
    const row = button('', () => this.historySelectVersion(version), `history-item${version.id === ui.selected?.id ? ' selected' : ''}`);
    row.dataset.version = version.id;
    const detail = [historyOperationLabel(version), version.phase === 'before' ? t("變更前","Before") : t("變更後","After"), historyStateLabel(version)].filter(Boolean).join(' · ');
    row.append(element('span', historyStamp(version.timestamp)), element('small', detail));
    if (version.outcome === 'pending') row.append(element('small', t("結果未知（寫入中斷）","Result unknown (write interrupted)")));
    if (version.outcome === 'failed') row.append(element('small', t("寫入失敗","Write failed")));
    ui.versionsBox.append(row);
  }
  if (!ui.versions.length) ui.versionsBox.append(element('p', t("沒有版本。","No versions."), 'muted'));
};
DeviceApp.prototype.historyEditorDirtyText = function(path) {
  if (!this.documents?.has(path)) return null;
  const doc = this.documents.get(path), value = this.currentDocument === path ? this.editorText.value : doc.value;
  return value !== doc.file.content ? value : null;
};
DeviceApp.prototype.historySelectVersion = function(version) {
  const ui = this.historyUi; ui.selected = version; ui.lastDiff = null;
  for (const row of ui.versionsBox.children) row.classList?.toggle('selected', row.dataset?.version === version.id);
  const options = [['current', t("與裝置目前內容比較","Compare with the device's current content")]];
  if (this.historyEditorDirtyText(version.path) !== null) options.push(['editor', t("與編輯器內容比較（含未儲存）","Compare with the editor text (unsaved)")]);
  options.push(['previous', t("與前一個版本比較","Compare with the previous version")]);
  ui.compare.replaceChildren(...options.map(([value, text]) => new Option(text, value)));
  ui.compare.value = this.online ? 'current' : 'previous';
  ui.refreshState(); return this.historyShowVersionDiff();
};
DeviceApp.prototype.historyShowVersionDiff = async function() {
  const ui = this.historyUi, version = ui.selected; if (!version) return;
  const seq = ++ui.seq, mode = ui.compare.value, generation = this.entry.generation;
  ui.lastDiff = null; historyShowText(ui.diffView, t("讀取差異…","Loading diff…"));
  try {
    await historyBusy(ui.progress, async () => {
      if (mode === 'current') {
        if (!this.online) throw new Error(t("裝置離線；請改與前一個版本比較。","The device is offline. Compare with the previous version instead."));
        const result = await this.hist('read', 'history.diff', { from: { version: version.id }, to: { current: true } }, generation);
        if (seq !== ui.seq) return;
        const file = result.files[0]; ui.lastDiff = { version: version.id, sha: file.currentSha256 };
        historyShowDiff(ui.diffView, file);
      } else if (mode === 'editor') {
        const stored = await this.hist('read', 'history.get', { version: version.id });
        if (stored.encoding !== 'utf8' && stored.content !== null) throw new Error(t("此版本不是文字檔，無法與編輯器比較。","This version is not text and cannot be compared with the editor."));
        const text = this.historyEditorDirtyText(version.path); if (text === null) throw new Error(t("編輯器沒有未儲存的變更。","The editor has no unsaved changes."));
        const diff = historyLineDiff(stored.content || '', text, [`${version.path}@${version.id}`, `${version.path}@editor`]);
        if (seq === ui.seq) historyShowText(ui.diffView, diff || t("沒有差異：內容相同。","No differences: the content is identical."));
      } else {
        const index = ui.versions.findIndex(item => item.id === version.id), older = ui.versions[index + 1];
        if (!older) {
          const stored = await this.hist('read', 'history.get', { version: version.id });
          if (seq === ui.seq) historyShowText(ui.diffView, `${t("這是最早的紀錄，沒有前一個版本。內容：","This is the oldest record; there is no previous version. Content:")}\n\n${stored.encoding === 'utf8' ? stored.content ?? '' : t("（二進位內容）","(binary content)")}`);
          return;
        }
        const result = await this.hist('read', 'history.diff', { from: { version: older.id }, to: { version: version.id } });
        if (seq === ui.seq) historyShowDiff(ui.diffView, result.files[0]);
      }
    });
  } catch (error) {
    if (seq === ui.seq) { historyShowText(ui.diffView, error.message); this.historyFail('history', error); }
  }
};
// Restoring replaces the file on the device and in the editor, so it is guarded like Reload and Save As.
DeviceApp.prototype.historyRestore = function() {
  const ui = this.historyUi, version = ui.selected;
  if (!version) return toast(t("先選擇一個版本","Select a version first."));
  if (version.state === 'skipped') return toast(t("此版本未保存內容，無法還原。","This version did not capture the content and cannot be restored."), true);
  if (!this.online) return toast(t("裝置離線；還原需要連線。","The device is offline. Restoring needs a connection."), true);
  if (!historyRecordingOn()) return toast(t("檔案歷史記錄已關閉。請先開啟「記錄檔案歷史」，還原本身也會被記錄。","File history recording is off. Turn on “Record file history” first; restores are recorded too."), true);
  if (this.pending.has('editor')) return toast(t("正在處理編輯器操作","An editor operation is running."));
  const path = version.path;
  return this.task('history', async (_rpc, generation) => {
    // The unsaved text the user agrees to discard; anything typed after that cancels the restore.
    const discarded = this.historyEditorDirtyText(path);
    if (discarded !== null && !await ask(t("放棄未儲存的變更？","Discard unsaved changes?"), t("{path} 在編輯器中有尚未儲存的變更，還原後會被取代。","{path} has unsaved changes in the editor. Restoring replaces them.",{path}), { danger: true, confirm: t("放棄變更","Discard Changes") })) return false;
    const effect = version.state === 'absent' ? t("此版本代表檔案不存在；還原會刪除裝置上的這個檔案。","This version means the file did not exist. Restoring deletes it from the device.") : t("裝置上的檔案會換成這個版本的內容。還原本身也會被記錄，可以再還原回來。","The file on the device is replaced with this version. The restore is recorded too and can be undone.");
    if (!await ask(t("還原此版本？","Restore this version?"), t("{device}\n{path}\n版本：{time} · {operation} · {phase}\n{effect}","{device}\n{path}\nVersion: {time} · {operation} · {phase}\n{effect}",{device:this.entry.profile.label,path,time:historyStamp(version.timestamp),operation:historyOperationLabel(version),phase:version.phase === 'before' ? t("變更前","Before") : t("變更後","After"),effect}), { danger: true, confirm: t("還原","Restore"), scope: t("歷史版本","History") })) return false;
    if (this.pending.has('editor')) { toast(t("正在處理編輯器操作","An editor operation is running.")); return false; }
    if (this.historyEditorDirtyText(path) !== discarded) { toast(t("確認期間編輯器內容有變更，未還原。","The editor text changed while you were confirming, so nothing was restored."), true); return false; }
    const input = { version: version.id };
    // A diff against the device taken in this window guards against a concurrent change.
    if (ui.lastDiff?.version === version.id && ui.lastDiff.sha !== undefined) input.expected = { [path]: ui.lastDiff.sha };
    const editor = this.editorText, wasReadOnly = editor?.readOnly;
    this.pending.add('editor'); if (editor) editor.readOnly = true;
    let outcome, modeError = '', reloadError = null, warning = '';
    try {
      const result = await historyBusy(ui.progress, () => this.hist('write', 'history.restore', input, generation));
      const entry = result.results[0];
      if (entry.outcome === 'failed') throw Object.assign(new Error(localizeError(entry.error?.message || t("還原失敗","Restore failed"), entry.error?.code)), { code: entry.error?.code });
      outcome = entry.outcome; warning = entry.historyWarning || '';
      if (outcome === 'partial') modeError = localizeError(entry.error?.message || '', entry.error?.code);
      // Reread while the editor is still locked, so nothing typed meanwhile is replaced.
      // A failed reread (for example a binary file) does not undo the restore on the device.
      if (generation === this.entry.generation) await this.historyReloadDocument(path, outcome === 'partial' ? 'restored' : outcome, generation).catch(error => { reloadError = error; });
    } finally { this.pending.delete('editor'); if (editor) editor.readOnly = wasReadOnly; this.updateEditor(); }
    if (reloadError) this.historyStatus('editor', t("裝置上的檔案已還原，但無法重新讀取到編輯器：{error}","The file was restored on the device but could not be reloaded into the editor: {error}",{error:reloadError.message}));
    this.historyStatus('history', ({ restored: t("已還原","Restored"), deleted: t("已刪除裝置上的檔案","Deleted the file on the device"), unchanged: t("內容已相同，未變更","Already identical; nothing changed"), partial: t("內容已還原，但權限未還原：{error}","Content restored, but permissions were not restored: {error}",{error:modeError}) })[outcome] || outcome);
    const warned = warning ? t("歷史記錄警告：{warning}","History warning: {warning}",{warning}) : '';
    toast(warned ? `${this.tools.get('history').status.textContent} · ${warned}` : this.tools.get('history').status.textContent, outcome === 'partial' || !!warned);
    await this.historyLoadFiles(); await this.historySelectFile(path, version.id);
    if (warned) this.historyStatus('history', warned);
  }).finally(() => this.historyUi?.refreshState());
};
// Bring the editor in line with the device after a restore.
DeviceApp.prototype.historyReloadDocument = async function(path, outcome, generation) {
  if (!this.documents?.has(path)) return;
  if (outcome === 'deleted') {
    this.documents.delete(path);
    if (this.currentDocument === path) {
      this.currentDocument = null; this.file = null; this.editorText.value = ''; this.editorText.disabled = true;
      // The caller holds the editor lock, so switch tabs without switchDocument's guard.
      const next = this.documents.keys().next().value;
      if (next) { const doc = this.documents.get(next); this.currentDocument = next; this.file = doc.file; this.editorText.value = doc.value; this.editorText.disabled = false; }
    }
    this.renderTabs(); this.updateEditor(); return;
  }
  const file = await this.rpc('read', path, generation);
  if (generation !== this.entry.generation || !this.documents.has(path)) return;
  this.documents.set(path, { file, value: file.content, history: [file.content], index: 0 });
  // Decide after the read which tab is visible: the content only ever goes to its own tab.
  if (this.currentDocument === path) { this.file = file; this.editorText.value = file.content; }
  this.updateEditor();
  this.historyStatus('editor', t("已從歷史版本還原並重新讀取","Restored from history and reloaded"));
};

// Editor: a History control for the open file.
const historyBaseBuildEditor = DeviceApp.prototype.buildEditor;
DeviceApp.prototype.buildEditor = function(body) {
  historyBaseBuildEditor.call(this, body);
  this.historyButton = button(t("歷史版本","History"), () => {
    if (!this.file) return toast(t("先開啟檔案","Open a file first."));
    this.openHistory(this.file.path);
  });
  (body.querySelector('.file-tools') || body).append(this.historyButton);
};
// File manager: a History control for the selected file, or for every file with history.
const historyBaseBuildFiles = DeviceApp.prototype.buildFiles;
DeviceApp.prototype.buildFiles = function(body) {
  historyBaseBuildFiles.call(this, body);
  const open = () => {
    const selected = [...this.selection], entry = selected.length === 1 ? this.listing?.entries.find(item => item.path === selected[0]) : null;
    this.openHistory(entry?.type === 'file' ? entry.path : undefined);
  };
  (body.querySelector('.file-tools') || body).append(button(t("歷史版本","History"), open));
};

// ---------- snapshots window ----------
DeviceApp.prototype.buildSnapshots = function() {
  const ui = this.snapshotsUi = { list: [], selected: null, manifest: null, diff: null, checked: new Set(), seq: 0, opened: false, touched: false };
  const root = element('div', undefined, 'history-view');
  const bar = element('div', undefined, 'app-toolbar file-tools');
  ui.folder = element('input'); ui.folder.placeholder = t("要建立快照的資料夾","Folder to snapshot"); ui.folder.setAttribute('aria-label', t("快照資料夾","Snapshot folder"));
  ui.folder.addEventListener('input', () => { ui.touched = true; });
  ui.name = element('input'); ui.name.placeholder = t("名稱（選填）","Name (optional)"); ui.name.setAttribute('aria-label', t("快照名稱","Snapshot name")); ui.name.maxLength = 200;
  ui.create = button(t("建立快照","Create Snapshot"), () => this.snapshotCreate(), 'primary');
  ui.progress = element('progress'); ui.progress.hidden = true; ui.progress.setAttribute('aria-label', t("處理中","Working"));
  ui.note = element('small', '', 'muted'); ui.note.setAttribute('role', 'status');
  bar.append(ui.folder, ui.name, ui.create, button(t("重新整理","Refresh"), () => this.snapshotsReload()), historyRecordingToggle(), ui.progress, ui.note);
  const columns = element('div', undefined, 'history-columns snapshot-columns');
  ui.listBox = element('div', undefined, 'history-list'); ui.listBox.setAttribute('aria-label', t("快照（新到舊）","Snapshots (newest first)"));
  const detail = element('div', undefined, 'history-detail');
  ui.head = element('div', undefined, 'history-summary');
  const actions = element('div', undefined, 'app-toolbar file-tools');
  ui.compare = button(t("與裝置目前狀態比較","Compare with the Device"), () => this.snapshotCompare());
  ui.selectAll = button(t("全選可還原項目","Select All"), () => { for (const file of ui.diff?.files || []) if (file.status !== 'unknown' && file.status !== 'unchanged') ui.checked.add(file.path); this.snapshotRenderDiff(); });
  ui.selectNone = button(t("清除選取","Clear Selection"), () => { ui.checked.clear(); this.snapshotRenderDiff(); });
  ui.restore = button(t("還原選取的檔案…","Restore Selected…"), () => this.snapshotRestore(), 'primary');
  ui.remove = button(t("刪除快照…","Delete Snapshot…"), () => this.snapshotDelete());
  actions.append(ui.compare, ui.selectAll, ui.selectNone, ui.restore, ui.remove);
  ui.results = element('div', undefined, 'history-summary'); ui.results.hidden = true;
  ui.fileBox = element('div', undefined, 'history-list history-files-box'); ui.fileBox.setAttribute('aria-label', t("快照內容與差異","Snapshot contents and differences"));
  ui.diffView = element('pre', '', 'output history-diff'); ui.diffView.tabIndex = 0; ui.diffView.setAttribute('aria-label', t("差異（唯讀）","Diff (read-only)"));
  historyShowText(ui.diffView, t("選擇一個已變更的檔案以顯示差異。","Select a changed file to show its diff."));
  detail.append(ui.head, actions, ui.results, ui.fileBox, ui.diffView);
  columns.append(ui.listBox, detail); root.append(bar, columns);
  ui.refreshState = () => {
    const busy = this.pending.has('snapshots');
    ui.create.disabled = busy || !this.online;
    ui.compare.disabled = busy || !this.online || !ui.selected;
    ui.restore.disabled = busy || !this.online || !ui.checked.size;
    ui.remove.disabled = busy || !ui.selected;
    ui.selectAll.disabled = ui.selectNone.disabled = busy || !this.online || !ui.diff;
  };
  ui.refreshState();
  return root;
};
DeviceApp.prototype.snapshotsOpened = function() {
  const ui = this.snapshotsUi;
  if (!ui.touched) ui.folder.value = this.listing?.path || this.path?.value || this.entry.info?.home || '/';
  if (!ui.opened) { ui.opened = true; this.snapshotsReload(); }
};
// Long operations keep the window responsive: a busy marker, disabled actions, and the task
// guard that also blocks closing the window mid-operation.
DeviceApp.prototype.snapshotTask = function(label, action) {
  const ui = this.snapshotsUi;
  return this.task('snapshots', async (_rpc, generation) => {
    ui.note.textContent = label; ui.refreshState();
    try { return await historyBusy(ui.progress, () => action(generation)); }
    finally { ui.note.textContent = ''; }
  }).finally(() => { ui.refreshState(); this.snapshotRenderDiff(); });
};
DeviceApp.prototype.snapshotsReload = async function() {
  const ui = this.snapshotsUi;
  try {
    const result = await historyBusy(ui.progress, () => this.hist('read', 'history.snapshots', {}));
    ui.list = result.snapshots.slice().sort((a, b) => b.createdAt - a.createdAt);
    if (ui.selected && !ui.list.some(item => item.id === ui.selected.id)) { ui.selected = null; ui.manifest = null; ui.diff = null; ui.checked.clear(); }
    this.snapshotRenderList(); this.snapshotRenderHead(); this.snapshotRenderDiff();
    this.historyStatus('snapshots', t("{count} 個快照","{count} snapshots",{count:ui.list.length}));
  } catch (error) { this.historyFail('snapshots', error); }
  ui.refreshState();
};
DeviceApp.prototype.snapshotRenderList = function() {
  const ui = this.snapshotsUi; ui.listBox.replaceChildren();
  for (const item of ui.list) {
    const row = button('', () => this.snapshotSelect(item.id), `history-item${item.id === ui.selected?.id ? ' selected' : ''}`); row.dataset.snapshot = item.id;
    row.append(element('span', item.name || t("（未命名）","(unnamed)")), element('small', `${historyStamp(item.createdAt)} · ${t("{count} 個檔案","{count} files",{count:item.files})} · ${bytes(item.totalBytes)}${item.skipped ? ` · ${t("略過 {count}","{count} skipped",{count:item.skipped})}` : ''}${item.truncated ? ` · ${t("已截斷","truncated")}` : ''}`), element('small', item.roots.join(', ')));
    ui.listBox.append(row);
  }
  if (!ui.list.length) ui.listBox.append(element('p', t("尚無快照。在上方輸入資料夾後建立。","No snapshots yet. Enter a folder above and create one."), 'muted'));
};
DeviceApp.prototype.snapshotSelect = async function(id) {
  const ui = this.snapshotsUi, seq = ++ui.seq;
  ui.selected = ui.list.find(item => item.id === id) || null; ui.manifest = null; ui.diff = null; ui.checked.clear(); ui.results.hidden = true;
  this.snapshotRenderList(); this.snapshotRenderHead(); this.snapshotRenderDiff(); ui.refreshState();
  try {
    const manifest = await historyBusy(ui.progress, () => this.hist('read', 'history.snapshot.get', { snapshot: id }));
    if (seq !== ui.seq) return;
    ui.manifest = manifest; this.snapshotRenderHead(); this.snapshotRenderDiff();
  } catch (error) { if (seq === ui.seq) this.historyFail('snapshots', error); }
};
DeviceApp.prototype.snapshotRenderHead = function() {
  const ui = this.snapshotsUi; ui.head.replaceChildren();
  const m = ui.manifest, item = ui.selected;
  if (!item) { ui.head.append(element('p', t("選擇左側的快照，或建立新快照。","Select a snapshot on the left, or create one."), 'muted')); return; }
  ui.head.append(element('strong', item.name || t("（未命名）","(unnamed)")), element('small', `${historyStamp(item.createdAt)} · ${item.roots.join(', ')} · ${t("{count} 個檔案","{count} files",{count:item.files})} · ${bytes(item.totalBytes)}${item.truncated ? ` · ${t("已達上限，內容不完整","limit reached; incomplete")}` : ''}`));
  if (m?.skipped?.length) {
    const skipped = element('details'); skipped.append(element('summary', t("略過的檔案（{count}）","Skipped files ({count})",{count:m.skipped.length})));
    for (const entry of m.skipped) skipped.append(element('small', `${entry.path} — ${historySkipReason(entry.reason)}`, 'history-skip'));
    ui.head.append(skipped);
  }
};
DeviceApp.prototype.snapshotRenderDiff = function() {
  const ui = this.snapshotsUi; ui.fileBox.replaceChildren();
  if (!ui.diff) { ui.fileBox.append(element('p', ui.selected ? t("按「與裝置目前狀態比較」查看新增、刪除與變更的檔案。","Use “Compare with the Device” to list added, removed and changed files.") : '', 'muted')); ui.refreshState?.(); return; }
  const diff = ui.diff, counts = key => diff.files.filter(file => file.status === key).length;
  ui.fileBox.append(element('p', t("{changed} 已變更 · {removed} 已刪除 · {added} 新增 · {unknown} 無法比較 · {unchanged} 未變更","{changed} changed · {removed} removed · {added} added · {unknown} cannot compare · {unchanged} unchanged",{changed:counts('changed'),removed:counts('removed'),added:counts('added'),unknown:counts('unknown'),unchanged:counts('unchanged')}), 'muted'));
  for (const status of ['changed', 'removed', 'added', 'unknown']) for (const file of diff.files.filter(item => item.status === status)) {
    const row = element('div', undefined, 'history-file-row'); row.dataset.path = file.path;
    const box = element('input'); box.type = 'checkbox'; box.checked = ui.checked.has(file.path); box.disabled = status === 'unknown' || this.pending.has('snapshots') || !this.online;
    box.setAttribute('aria-label', t("還原 {path}","Restore {path}",{path:file.path}));
    box.onchange = () => { if (box.checked) ui.checked.add(file.path); else ui.checked.delete(file.path); ui.refreshState(); };
    const label = button('', () => { for (const item of ui.fileBox.children) item.classList?.toggle('selected', item === row); historyShowDiff(ui.diffView, file); }, 'history-item');
    label.append(element('span', file.path), element('small', `${historyDiffStatus(status)}${status === 'unknown' ? ` · ${historySkipReason(file.reason || '')}` : ''}`));
    row.append(box, label); ui.fileBox.append(row);
  }
  for (const entry of diff.skipped || []) ui.fileBox.append(element('small', `${entry.path} — ${t("略過","skipped")}: ${historySkipReason(entry.reason)}`, 'history-skip'));
  ui.refreshState?.();
};
DeviceApp.prototype.snapshotCreate = function() {
  const ui = this.snapshotsUi, root = ui.folder.value.trim(), name = ui.name.value.trim();
  if (!root.startsWith('/')) return toast(t("請輸入資料夾的絕對路徑（以 / 開頭）","Enter an absolute folder path starting with /."), true);
  return this.snapshotTask(t("正在讀取裝置並建立快照，檔案較多時需要一些時間…","Reading the device and creating the snapshot. This can take a while for many files…"), async generation => {
    const result = await this.hist('write', 'history.snapshot.create', { roots: [root], ...(name ? { name } : {}) }, generation);
    ui.name.value = '';
    await this.snapshotsReload(); await this.snapshotSelect(result.id);
    ui.results.hidden = false; ui.results.replaceChildren(element('strong', t("已建立快照：{files} 個檔案 · {size}{truncated}","Snapshot created: {files} files · {size}{truncated}",{files:result.files,size:bytes(result.totalBytes),truncated:result.truncated ? t(" · 已達上限，內容不完整"," · limit reached; incomplete") : ''})));
    if (result.skipped.length) {
      const skipped = element('details'); skipped.open = true; skipped.append(element('summary', t("略過的檔案（{count}）","Skipped files ({count})",{count:result.skipped.length})));
      for (const entry of result.skipped) skipped.append(element('small', `${entry.path} — ${historySkipReason(entry.reason)}`, 'history-skip'));
      ui.results.append(skipped);
    }
    this.historyStatus('snapshots', t("已建立快照 · {files} 個檔案，略過 {skipped}","Snapshot created · {files} files, {skipped} skipped",{files:result.files,skipped:result.skipped.length}));
  });
};
DeviceApp.prototype.snapshotCompare = function() {
  const ui = this.snapshotsUi, id = ui.selected?.id; if (!id) return;
  return this.snapshotTask(t("正在與裝置目前狀態比較，需要讀取每個檔案…","Comparing with the device. Each file is read from it…"), async generation => {
    const result = await this.hist('read', 'history.diff', { from: { snapshot: id }, to: { current: true } }, generation);
    if (ui.selected?.id !== id || generation !== this.entry.generation || !this.online) return;
    ui.diff = { snapshot: id, generation, files: result.files, skipped: result.skipped }; ui.checked.clear();
    this.snapshotRenderDiff(); historyShowText(ui.diffView, t("選擇一個已變更的檔案以顯示差異。","Select a changed file to show its diff."));
    this.historyStatus('snapshots', t("比較完成 · {changed} 已變更，{removed} 已刪除，{added} 新增","Comparison complete · {changed} changed, {removed} removed, {added} added",{changed:result.changed.length,removed:result.removed.length,added:result.added.length}));
  });
};
DeviceApp.prototype.snapshotRestore = function() {
  const ui = this.snapshotsUi, item = ui.selected;
  // A path the snapshot did not cover (status unknown) is never restorable.
  const paths = [...ui.checked].filter(path => ui.diff?.files.find(entry => entry.path === path)?.status !== 'unknown');
  if (!item || !paths.length || !ui.diff) return;
  const stale = t("比較結果來自先前的連線；請重新比較後再還原。","The comparison is from an earlier connection. Compare again before restoring.");
  if (ui.diff.generation !== this.entry.generation) return toast(stale, true);
  if (!historyRecordingOn()) return toast(t("檔案歷史記錄已關閉。請先開啟「記錄檔案歷史」，還原本身也會被記錄。","File history recording is off. Turn on “Record file history” first; restores are recorded too."), true);
  const dirty = t("編輯器中有這些檔案的未儲存變更；請先儲存或放棄後再還原。","The editor has unsaved changes to some of these files. Save or discard them before restoring.");
  if (this.editorDirtyUnder(paths)) return toast(dirty, true);
  return this.snapshotTask(t("正在還原…","Restoring…"), async generation => {
    const listed = paths.slice(0, 12).join('\n') + (paths.length > 12 ? `\n${t("…還有 {count} 個","… and {count} more",{count:paths.length - 12})}` : '');
    if (!await ask(t("還原 {count} 個檔案？","Restore {count} files?",{count:paths.length}), t("{device}\n快照：{name}\n已變更的檔案會換回快照內容，已刪除的會重新建立，新增的會被刪除。還原會被記錄，可以再還原回來。\n\n{paths}","{device}\nSnapshot: {name}\nChanged files return to the snapshot content, removed files are recreated and added files are deleted. The restore is recorded and can be undone.\n\n{paths}",{device:this.entry.profile.label,name:item.name || item.id,paths:listed}), { danger: true, confirm: t("還原","Restore"), scope: t("快照","Snapshots") })) return false;
    // Recheck after the dialog: the connection, the editor and the comparison may have changed.
    if (ui.diff?.generation !== generation) { toast(stale, true); return false; }
    if (this.pending.has('editor')) { toast(t("正在處理編輯器操作","An editor operation is running.")); return false; }
    if (this.editorDirtyUnder(paths)) { toast(dirty, true); return false; }
    // Open files are reloaded afterwards; the editor stays locked until then.
    const editor = this.editorText, wasReadOnly = editor?.readOnly;
    this.pending.add('editor'); if (editor) editor.readOnly = true;
    let result, failed = 0, warned = 0;
    try {
      // Each path is only written if it still matches what the comparison showed.
      // Added files are deleted only against the hash the comparison showed (the core refuses otherwise).
      const expected = {};
      for (const path of paths) { const file = ui.diff.files.find(entry => entry.path === path); if (file && 'currentSha256' in file) expected[path] = file.currentSha256; }
      const unguarded = paths.filter(path => ui.diff.files.find(entry => entry.path === path)?.status === 'added' && !(path in expected));
      if (unguarded.length) { toast(t("無法確認新增檔案的目前內容，請重新比較後再還原：{paths}","The current content of added files could not be confirmed. Compare again before restoring: {paths}",{paths:unguarded.join(', ')}), true); return false; }
      result = await this.hist('write', 'history.restore', { snapshot: item.id, paths, expected }, generation);
      ui.results.hidden = false; ui.results.replaceChildren(element('strong', t("還原結果","Restore results")));
      const outcomes = { restored: t("已還原","Restored"), deleted: t("已刪除","Deleted"), unchanged: t("未變更","Unchanged"), partial: t("內容已還原，權限未還原","Content restored; permissions not restored"), failed: t("失敗","Failed") };
      for (const entry of result.results) {
        if (entry.outcome === 'failed' || entry.outcome === 'partial') failed++;
        ui.results.append(element('small', `${entry.path} — ${outcomes[entry.outcome] || entry.outcome}${entry.error ? `: ${localizeError(entry.error.message, entry.error.code)}` : ''}`, `history-skip${entry.outcome === 'failed' || entry.outcome === 'partial' ? ' history-failed' : ''}`));
        if (entry.historyWarning) { warned++; ui.results.append(element('small', `${entry.path} — ${t("歷史記錄警告：{warning}","History warning: {warning}",{warning:entry.historyWarning})}`, 'history-skip history-failed')); }
      }
      // A path whose restore failed keeps its tab as it is.
      for (const path of paths) if (this.documents?.has(path)) { const outcome = result.results.find(entry => entry.path === path)?.outcome; if (!outcome || outcome === 'failed') continue; await this.historyReloadDocument(path, outcome === 'partial' ? 'restored' : outcome, generation).catch(() => {}); }
    } finally { this.pending.delete('editor'); if (editor) editor.readOnly = wasReadOnly; this.updateEditor(); }
    const message = t("還原完成：{ok} 成功，{failed} 失敗","Restore finished: {ok} succeeded, {failed} failed",{ok:result.results.length - failed,failed});
    const shown = warned ? `${message} · ${t("{count} 個項目有歷史記錄警告，詳見還原結果","{count} with history warnings; see the restore results",{count:warned})}` : message;
    this.historyStatus('snapshots', shown); toast(shown, failed > 0 || warned > 0);
    const again = await this.hist('read', 'history.diff', { from: { snapshot: item.id }, to: { current: true } }, generation);
    if (ui.selected?.id === item.id && generation === this.entry.generation && this.online) { ui.diff = { snapshot: item.id, generation, files: again.files, skipped: again.skipped }; ui.checked.clear(); this.snapshotRenderDiff(); }
  });
};
DeviceApp.prototype.editorDirtyUnder = function(paths) { return paths.some(path => this.historyEditorDirtyText(path) !== null); };
DeviceApp.prototype.snapshotDelete = function() {
  const ui = this.snapshotsUi, item = ui.selected; if (!item) return;
  return this.snapshotTask(t("正在刪除快照…","Deleting the snapshot…"), async () => {
    if (!await ask(t("刪除快照？","Delete this snapshot?"), t("{name}\n只會刪除 PC 上的快照紀錄；裝置上的檔案不受影響。","{name}\nThis removes the snapshot from this computer only. Files on the device are not changed.",{name:item.name || item.id}), { danger: true, confirm: t("刪除","Delete"), scope: t("快照","Snapshots") })) return false;
    await this.hist('write', 'history.snapshot.delete', { snapshot: item.id });
    ui.selected = null; ui.manifest = null; ui.diff = null; ui.checked.clear(); ui.results.hidden = true;
    await this.snapshotsReload(); this.historyStatus('snapshots', t("已刪除快照","Snapshot deleted"));
  });
};

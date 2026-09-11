'use strict';
const desktopIcons = {
  web: '<rect x="6" y="6" width="52" height="52" rx="13" fill="#7fd9cd"/><circle cx="32" cy="32" r="18" fill="none" stroke="#195d68" stroke-width="2.5"/><ellipse cx="32" cy="32" rx="8" ry="18" fill="none" stroke="#195d68" stroke-width="2"/><path d="M14 32h36M18 23h28M18 41h28" stroke="#195d68" stroke-width="2"/>',
  folder: '<path d="M6 15a4 4 0 0 1 4-4h13l6 6h25a4 4 0 0 1 4 4v29a5 5 0 0 1-5 5H11a5 5 0 0 1-5-5Z" fill="#74c9f1"/><path d="M6 26a4 4 0 0 1 4-4h44a4 4 0 0 1 4 4v25a4 4 0 0 1-4 4H10a4 4 0 0 1-4-4Z" fill="#a5e3ff"/><path d="M11 27h42" stroke="white" opacity=".5"/>',
  home: '<path d="M7 30 32 10l25 20" stroke="#f8e2be" stroke-width="6" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M14 29v26h36V29L32 15Z" fill="#e8c798"/><path d="M27 37h12v18H27Z" fill="#a47d53"/><path d="M18 31h8v9h-8Z" fill="#fff2d5"/>',
  computer: '<rect x="5" y="9" width="54" height="38" rx="4" fill="#d1dfe9"/><rect x="9" y="13" width="46" height="29" rx="1" fill="#326585"/><path d="M9 35 25 23l14 12 16-17v24H9Z" fill="#7cb5ce"/><path d="M27 47h10v8H27Z" fill="#aabac6"/><path d="M20 56h24" stroke="#d1dfe9" stroke-width="4" stroke-linecap="round"/>',
  editor: '<rect x="14" y="6" width="36" height="52" rx="4" fill="#f2eee0"/><path d="M22 19h20M22 27h20M22 35h14M22 43h12" stroke="#92a5b3" stroke-width="2"/><path d="m35 46 16-27 6 4-16 27-8 6Z" fill="#e5b667"/><path d="m33 56 2-10 6 4Z" fill="#657985"/>',
  terminal: '<rect x="5" y="9" width="54" height="46" rx="8" fill="#23343d" stroke="#aabec5" stroke-width="2"/><path d="m15 23 10 9-10 9m17 0h14" stroke="#c7f7df" stroke-width="3" fill="none" stroke-linecap="round" stroke-linejoin="round"/>',
  launcher: '<rect x="8" y="8" width="48" height="48" rx="12" fill="#c4b7f2"/><path d="m28 18 17 14-17 14Z" fill="#574b85"/>',
  processes: '<rect x="7" y="9" width="50" height="46" rx="8" fill="#243b41" stroke="#8bc4b1" stroke-width="2"/><path d="M13 23h38M13 33h38M13 43h38M23 16v32M33 16v32M43 16v32" stroke="#4c6c6b" stroke-width=".8"/><path d="m12 38 10-1 7-16 8 26 7-14h9" stroke="#a7e0a4" stroke-width="3" fill="none" stroke-linejoin="round"/>',
  settings: '<rect x="8" y="8" width="48" height="48" rx="12" fill="#b9c6d3"/><path d="M17 21h30M17 32h30M17 43h30" stroke="#536b80" stroke-width="3" stroke-linecap="round"/><circle cx="26" cy="21" r="5" fill="#edf5fa" stroke="#536b80" stroke-width="2"/><circle cx="40" cy="32" r="5" fill="#edf5fa" stroke="#536b80" stroke-width="2"/><circle cx="27" cy="43" r="5" fill="#edf5fa" stroke="#536b80" stroke-width="2"/>',
  desktop: '<rect x="7" y="10" width="50" height="39" rx="4" fill="#98bdd3"/><path d="M11 15h42v29H11Z" fill="#3f6d85"/><path d="m11 38 13-10 13 9 16-15v22H11Z" fill="#75abb8"/><path d="M24 56h16M32 49v7" stroke="#c4d7df" stroke-width="3" stroke-linecap="round"/>',
  drive: '<rect x="10" y="9" width="44" height="47" rx="6" fill="#b2c5cf"/><rect x="15" y="42" width="34" height="8" rx="3" fill="#6b818d"/><circle cx="44" cy="46" r="2" fill="#b0f5c2"/>',
  connection: '<rect x="8" y="8" width="48" height="48" rx="12" fill="#a7d5c4"/><path d="M22 30v-9a10 10 0 0 1 20 0v4M42 34v9a10 10 0 0 1-20 0v-4m-5-4 5-5 5 5m10-6 5 5 5-5" stroke="#376a5e" stroke-width="3" fill="none" stroke-linecap="round" stroke-linejoin="round"/>',
  projection: '<path d="m10 18 19-9 25 11-22 11Zm0 11 22 11 22-11M10 40l22 11 22-11" stroke="currentColor" stroke-width="4" fill="none" stroke-linecap="round" stroke-linejoin="round"/>',
  file: '<path d="M15 6h24l12 12v39H15Z" fill="#e3ebed"/><path d="M39 6v13h12" fill="#9db1c0"/><path d="M23 29h20M23 37h20M23 45h14" stroke="#91a6b7" stroke-width="2"/>',
};
function drawIcon(node, type) { node.innerHTML = `<svg viewBox="0 0 64 64" aria-hidden="true">${desktopIcons[type] || desktopIcons.file}</svg>`; }
// File artwork is local SVG; extensions are visual hints, never execution checks.
function drawFileIcon(node, entry) {
  const ext = (entry.name || '').split('.').pop().toLowerCase();
  const groups = {
    code: ['sh','bash','zsh','py','rs','js','ts','tsx','jsx','c','h','cpp','go','rb','lua','html','css'],
    config: ['json','yaml','yml','toml','ini','conf','xml','env'],
    archive: ['zip','tar','gz','xz','bz2','7z','tgz'],
    image: ['png','jpg','jpeg','gif','webp','svg','ico','bmp','heic'],
    audio: ['mp3','wav','flac','ogg','m4a'],
    video: ['mp4','mkv','mov','webm','avi'],
    text: ['txt','md','log','csv','rst'],
    pdf: ['pdf']
  };
  let kind = Object.keys(groups).find(key => groups[key].includes(ext)) || 'file';
  if (entry.type === 'directory') kind = 'folder';
  else if (entry.type === 'link') kind = 'link';
  else if (entry.type === 'special') kind = 'special';
  else if (entry.type === 'unknown') kind = 'file';
  const titles = {folder:t("資料夾","Folder"),file:t("檔案","File"),link:t("符號連結","Symbolic link"),special:t("特殊檔案","Special file"),code:t("程式碼／腳本","Code / script"),config:t("設定檔","Configuration"),archive:t("壓縮檔","Archive"),image:t("圖片","Image"),audio:t("音訊","Audio"),video:t("影片","Video"),text:t("文字檔","Text file"),pdf:t("PDF 文件","PDF document")};
  const colors = {file:'#7591a1',link:'#738ea5',special:'#8b839b',code:'#648e7a',config:'#8b7eb0',archive:'#b4925e',image:'#6999b4',audio:'#ae7e9c',video:'#7e8ec0',text:'#7295a8',pdf:'#b77772'};
  const symbols = {
    file:'<path d="M23 31h15M23 38h18M23 45h12"/>',
    text:'<path d="M23 29h13M23 36h18M23 43h18M23 50h10"/>',
    code:'<path d="m26 32-6 7 6 7m12-14 6 7-6 7m-4-17-4 21"/>',
    config:'<path d="M22 31h20M22 40h20M22 49h20"/><circle cx="28" cy="31" r="3" fill="white"/><circle cx="36" cy="40" r="3" fill="white"/><circle cx="29" cy="49" r="3" fill="white"/>',
    archive:'<path d="M30 25h4m-4 6h4m-4 6h4m-4 6h4"/><rect x="28" y="47" width="8" height="7" rx="2"/>',
    image:'<rect x="20" y="29" width="25" height="21" rx="3"/><circle cx="27" cy="35" r="2"/><path d="m21 47 8-8 6 6 5-5 5 7"/>',
    audio:'<path d="M29 45V30l13-3v15M29 35l13-3"/><ellipse cx="25" cy="47" rx="4" ry="3"/><ellipse cx="38" cy="44" rx="4" ry="3"/>',
    video:'<rect x="20" y="29" width="25" height="21" rx="3"/><path d="m29 35 9 5-9 5Z"/>',
    pdf:'<path d="M24 47V31h7a5 5 0 0 1 0 10h-7m12 6h6"/>',
    link:'<path d="m27 43 10-10m-11 4-3 3a6 6 0 0 0 8 8l4-4m-6-11 4-4a6 6 0 0 1 8 8l-3 3"/>',
    special:'<path d="m32 28 12 12-12 12-12-12Z"/><circle cx="32" cy="40" r="3"/>'
  };
  node.classList.add('file-art'); node.title = titles[kind]; node.dataset.kind = kind;
  node.setAttribute('aria-hidden','true');
  if (kind === 'folder') {
    node.innerHTML = '<svg viewBox="0 0 64 64"><path d="M6 17a5 5 0 0 1 5-5h13l6 6h23a5 5 0 0 1 5 5v26a6 6 0 0 1-6 6H12a6 6 0 0 1-6-6Z" fill="#5d9cbd"/><path d="M10 25h44v23H10Z" fill="#e8f6fc"/><path d="M5 31a5 5 0 0 1 5-5h44a5 5 0 0 1 5 5l-2 19a6 6 0 0 1-6 5H13a6 6 0 0 1-6-5Z" fill="#8ac5e2"/><path d="M11 30h42" stroke="#cdebf9" stroke-width="2" stroke-linecap="round"/></svg>';
  } else {
    node.innerHTML = `<svg viewBox="0 0 64 64"><path d="M16 6h23l13 13v35a5 5 0 0 1-5 5H16a5 5 0 0 1-5-5V11a5 5 0 0 1 5-5Z" fill="#f9fcfd" stroke="#bccdd5" stroke-width="1.5"/><path d="M39 6v10a3 3 0 0 0 3 3h10" fill="#e5edf1" stroke="#bccdd5" stroke-width="1.5"/><g fill="none" stroke="${colors[kind]}" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round">${symbols[kind]}</g></svg>`;
  }
}
document.querySelectorAll('[data-icon]').forEach(node => drawIcon(node, node.dataset.icon));

class DesktopWindowManager {
  constructor({ onFocus, beforeClose }) {
    this.windows = new Map(); this.active = null; this.order = 10; this.onFocus = onFocus; this.beforeClose = beforeClose;
    this.desktop = document.querySelector('#desktop');
    const labels = { files: t("檔案管理器","File Manager"), editor: t("文字編輯器","Text Editor"), launcher: t("執行命令","Run Command"), processes: t("工作管理員","Task Manager"), terminal: t("終端機","Terminal"), settings: t("系統設定","Settings"), webapps: t("網頁應用","Web Apps"), customapps: t("自訂 App","Custom Apps"), appbuilder: t("App 編輯器","App Builder") };
    const icons = { files: 'folder', editor: 'editor', launcher: 'launcher', processes: 'processes', terminal: 'terminal', settings: 'settings', webapps: 'web', customapps: 'launcher', appbuilder: 'editor' };
    for (const [id, label] of Object.entries(labels)) this.register(id, label, icons[id], document.querySelector(`#view-${id}`));
    window.addEventListener('resize', () => { for (const id of this.windows.keys()) this.applyRect(id); });
  }
  register(id, label, iconType, node) {
    if (this.windows.has(id)) return;
    const index = this.windows.size % 8;
      const header = document.createElement('header'); header.className = 'window-titlebar';
      const controls = document.createElement('div'); controls.className = 'window-controls';
      for (const [action, title, glyph] of [['close', t("關閉","Close"), '×'], ['minimize', t("最小化","Minimize"), '−'], ['maximize', t("最大化或還原","Maximize or Restore"), '+']]) {
        const control = document.createElement('button'); control.type = 'button'; control.className = `window-${action}`; control.dataset.action = action;
        control.setAttribute('aria-label', `${title} ${label}`); control.title = title; control.textContent = glyph;
        control.addEventListener('click', () => this[action](id)); controls.append(control);
      }
      const title = document.createElement('div'); title.className = 'window-title';
      const icon = document.createElement('i'); drawIcon(icon, iconType);
      const text = document.createElement('span'); text.textContent = label; title.append(icon, text);
      header.append(controls, title); node.prepend(header);
      const initial = { x: 135 + index * 30, y: 48 + index * 24, width: id === 'settings' ? 600 : id === 'launcher' ? 720 : 920, height: id === 'settings' ? 565 : 580 };
      this.windows.set(id, { node, label, title: text, icon: iconType, open: false, minimized: false, maximized: false, rect: initial });
      this.applyRect(id);
      node.addEventListener('pointerdown', () => this.focus(id));
      node.addEventListener('focusin', () => this.focus(id, false));
      header.addEventListener('pointerdown', event => { if (!event.target.closest('button')) this.drag(event, id); });
      header.addEventListener('dblclick', event => { if (!event.target.closest('button')) this.maximize(id); });
      for (const direction of ['n', 'e', 's', 'w', 'ne', 'se', 'sw', 'nw']) {
        const handle = document.createElement('div'); handle.className = `resize-handle resize-${direction}`; handle.dataset.resize = direction;
        handle.addEventListener('pointerdown', event => this.resize(event, id, direction)); node.append(handle);
      }
  }
  unregister(id) {
    const w = this.windows.get(id); if (!w) return;
    w.node.remove(); this.windows.delete(id); this.nextFocus(id); this.syncDock();
  }
  bounds() { return { width: this.desktop.clientWidth, height: this.desktop.clientHeight - 62 }; }
  applyRect(id) {
    const w = this.windows.get(id), area = this.bounds();
    if (w.maximized) Object.assign(w.node.style, { left: '8px', top: '8px', width: `${area.width - 16}px`, height: `${area.height - 16}px` });
    else {
      const r = w.rect; r.width = Math.min(Math.max(r.width, 480), area.width - 16); r.height = Math.min(Math.max(r.height, 280), area.height - 16);
      r.x = Math.max(8, Math.min(r.x, area.width - r.width - 8)); r.y = Math.max(8, Math.min(r.y, area.height - r.height - 8));
      Object.assign(w.node.style, { left: `${r.x}px`, top: `${r.y}px`, width: `${r.width}px`, height: `${r.height}px` });
    }
    w.node.classList.toggle('maximized', w.maximized);
  }
  open(id) { const w = this.windows.get(id); if (!w) return; w.open = true; w.minimized = false; w.node.hidden = false; this.applyRect(id); this.focus(id); this.syncDock(); }
  focus(id, raise = true) {
    const w = this.windows.get(id); if (!w?.open || w.minimized) return;
    this.active = id;
    if (raise) w.node.style.zIndex = String(++this.order);
    for (const [other, item] of this.windows) item.node.classList.toggle('focused', other === id);
    this.onFocus(id); this.syncDock();
  }
  async close(id) {
    const w = this.windows.get(id); if (w.closing) return;
    w.closing = true;
    try { if (w.beforeClose && !await w.beforeClose()) return; if (this.beforeClose && !await this.beforeClose(id)) return; w.open = false; w.minimized = false; w.node.hidden = true; w.onClose?.(); this.nextFocus(id); this.syncDock(); }
    finally { w.closing = false; }
  }
  minimize(id) { const w = this.windows.get(id); w.minimized = true; w.node.hidden = true; this.nextFocus(id); this.syncDock(); }
  maximize(id) { const w = this.windows.get(id); w.maximized = !w.maximized; this.applyRect(id); this.focus(id); }
  nextFocus(except) {
    const next = [...this.windows.entries()].filter(([id, w]) => id !== except && w.open && !w.minimized).sort((a, b) => Number(b[1].node.style.zIndex) - Number(a[1].node.style.zIndex))[0];
    if (next) this.focus(next[0]); else { this.active = null; for (const w of this.windows.values()) w.node.classList.remove('focused'); this.onFocus('desktop'); }
  }
  showDesktop() {
    const visible = [...this.windows.values()].some(w => w.open && !w.minimized);
    for (const w of this.windows.values()) if (w.open) { w.minimized = visible; w.node.hidden = visible; }
    if (visible) { this.active = null; this.onFocus('desktop'); } else this.nextFocus();
    this.syncDock();
  }
  cycle() { const ids = [...this.windows].filter(([, w]) => w.open).map(([id]) => id); if (ids.length) this.open(ids[(ids.indexOf(this.active) + 1) % ids.length]); }
  syncDock() {
    const dock = document.querySelector('.dock'), list = document.querySelector('#window-dock');
    if (!list) return;
    const entries = [...this.windows].filter(([,w]) => w.open).map(([id,w]) => ({id,label:w.dockLabel || w.title.textContent,title:w.dockTitle || w.title.textContent,icon:w.icon,active:this.active===id&&!w.minimized,open:()=>this.open(id)}));
    entries.push(...(this.externalWindows?.() || []));
    const existing = new Map([...list.children].map(control => [control.dataset.view, control]));
    const live = new Set(entries.map(entry => entry.id));
    for (const [id, control] of existing) if (!live.has(id)) control.remove();
    dock.hidden = entries.length === 0;
    for (const [index, entry] of entries.entries()) {
      let control = existing.get(entry.id);
      if (!control) {
        control = document.createElement('button'); control.type='button'; control.dataset.view=entry.id;
        control.append(document.createElement('i'), document.createElement('span'));
        control.addEventListener('click', () => control.dockAction());
      }
      control.dockAction=entry.open; control.title=entry.title || entry.label;
      control.setAttribute('aria-label',entry.title || entry.label); control.setAttribute('aria-pressed',String(Boolean(entry.active))); control.classList.toggle('active',Boolean(entry.active));
      if (control.dataset.icon !== entry.icon) { drawIcon(control.firstElementChild,entry.icon); control.dataset.icon=entry.icon; }
      control.lastElementChild.textContent=entry.label;
      // Retain existing nodes and their keyboard focus across state updates.
      if (list.children[index] !== control) list.insertBefore(control,list.children[index] || null);
    }
  }
  setTitle(id, title) { this.windows.get(id).title.textContent = title; this.syncDock(); }
  movePointer(event, update) {
    if (event.button !== 0) return;
    event.preventDefault(); const target = event.currentTarget; target.setPointerCapture(event.pointerId);
    const move = current => update(current.clientX - event.clientX, current.clientY - event.clientY);
    const end = () => { target.removeEventListener('pointermove', move); target.removeEventListener('pointerup', end); target.removeEventListener('pointercancel', end); document.body.classList.remove('window-dragging'); };
    target.addEventListener('pointermove', move); target.addEventListener('pointerup', end); target.addEventListener('pointercancel', end); document.body.classList.add('window-dragging');
  }
  drag(event, id) {
    const w = this.windows.get(id); if (w.maximized) return; const rect = { ...w.rect };
    this.movePointer(event, (dx, dy) => { w.rect.x = rect.x + dx; w.rect.y = rect.y + dy; this.applyRect(id); });
  }
  resize(event, id, direction) {
    const w = this.windows.get(id); if (w.maximized) return; const r = { ...w.rect }; event.stopPropagation(); this.focus(id);
    this.movePointer(event, (dx, dy) => {
      const area = this.bounds(); let left = r.x, top = r.y, right = r.x + r.width, bottom = r.y + r.height;
      if (direction.includes('e')) right = Math.max(left + 480, Math.min(area.width - 8, right + dx));
      if (direction.includes('s')) bottom = Math.max(top + 280, Math.min(area.height - 8, bottom + dy));
      if (direction.includes('w')) left = Math.min(right - 480, Math.max(8, left + dx));
      if (direction.includes('n')) top = Math.min(bottom - 280, Math.max(8, top + dy));
      w.rect = { x: left, y: top, width: right - left, height: bottom - top }; this.applyRect(id);
    });
  }
}

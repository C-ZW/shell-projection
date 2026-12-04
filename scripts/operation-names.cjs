'use strict';
// Reads the operation names from the three places that must agree, straight from their sources:
//   renderer  src/renderer/device-apps.js     deviceOperationNames: short name -> canonical name
//   core      crates/core/src/api.rs          command(): canonical name -> short command
//   service   crates/service/src/session.rs   dispatch_session(): the short commands it handles
// A renderer call rpc('save', ...) is sent as operation deviceOperationNames['save'] || 'save'
// (src/renderer/device-apps.js), api::command turns it back into a short command, and
// dispatch_session runs it. The parsers rely on the formatting `cargo fmt` enforces and fail
// loudly (see the sanity checks in check-operation-names.cjs) if a source is reshaped.
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = process.env.SP_SOURCE_ROOT || path.join(__dirname, '..'); // the override lets a test run the check on edited copies
const read = file => fs.readFileSync(path.join(root, file), 'utf8');

// The map literal evaluated as written in device-apps.js (it is a plain object literal on one line).
function rendererMap() {
  const match = /const deviceOperationNames = (\{[^;]*\});/.exec(read('src/renderer/device-apps.js'));
  if (!match) throw new Error('src/renderer/device-apps.js: `const deviceOperationNames = {...};` not found');
  const map = vm.runInNewContext(`(${match[1]})`, Object.create(null));
  for (const [name, value] of Object.entries(map)) if (typeof value !== 'string') throw new Error(`device-apps.js deviceOperationNames.${name} is not a string`);
  return Object.assign({}, map);
}

// Short command names the device windows send: rpc('x', ...) in a task callback, this.rpc('x', ...),
// and the `action` callback of the processes window. The first argument may be a conditional of
// string literals (rpc(directory ? 'mkdir' : 'create', ...)). An rpc call whose first argument holds
// no literal (other than the pass-through `command` in DeviceApp.task) is reported as unreadable,
// because the guard could not see what it sends.
function rendererCommands() {
  const sent = new Map(), unreadable = [];
  for (const file of fs.readdirSync(path.join(root, 'src/renderer')).filter(name => /^device-.*\.js$/.test(name))) {
    const source = read(`src/renderer/${file}`);
    for (const match of source.matchAll(/(?<![\w$.])(?:this\.)?(rpc|action)\(([^,)]*)/g)) {
      // `action` is also the context-menu helper of the file manager: only a bare literal counts there.
      if (match[1] === 'action' && !/^\s*'[a-z][a-z-]*'\s*$/.test(match[2])) continue;
      const names = [...match[2].matchAll(/'([a-z][a-z-]*)'/g)].map(literal => literal[1]);
      for (const name of names) { if (!sent.has(name)) sent.set(name, []); sent.get(name).push(file); }
      if (!names.length && match[1] === 'rpc' && match[2].trim() !== 'command') unreadable.push(`${file}: rpc(${match[2].trim()}`);
    }
  }
  return { sent, unreadable };
}

// canonical operation -> short command, from `pub fn command` in api.rs.
function coreCommands() {
  const source = read('crates/core/src/api.rs');
  const start = source.indexOf('pub fn command(operation: &str)');
  const end = source.indexOf('_ => return None', start);
  if (start < 0 || end < 0) throw new Error('crates/core/src/api.rs: `pub fn command(operation: &str)` with a `_ => return None` arm not found');
  const commands = new Map(), duplicates = [];
  for (const match of source.slice(start, end).matchAll(/"([^"]+)"\s*=>\s*"([^"]+)"/g)) {
    if (commands.has(match[1])) duplicates.push(match[1]);
    commands.set(match[1], match[2]);
  }
  return { commands, duplicates };
}

// Short commands matched by the arms of dispatch_session (indented eight spaces by rustfmt).
const sessionSource = 'crates/service/src/session.rs';
function desktopCommands() {
  const source = read(sessionSource);
  const start = source.indexOf('fn dispatch_session(');
  const end = source.indexOf('\n}\n', start);
  if (start < 0 || end < 0) throw new Error(`${sessionSource}: \`fn dispatch_session(\` not found`);
  return new Set([...source.slice(start, end).matchAll(/^ {8}"([a-z][a-z-]*)"(?: if [^\n]*?)? =>/gm)].map(match => match[1]));
}

module.exports = { rendererMap, rendererCommands, coreCommands, desktopCommands, sessionSource };

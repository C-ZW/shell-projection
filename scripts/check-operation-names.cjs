'use strict';
// Fails when the operation names the renderer sends drift from what Rust accepts. See
// operation-names.cjs for the three sources. Checks:
//   1. every alias in device-apps.js round-trips: command(deviceOperationNames[alias]) === alias;
//   2. every short name a device window sends resolves, through the alias map, to an operation
//      api.rs knows, and api.rs maps that operation back to the same short name (a lost alias
//      makes the renderer send the short name itself, which api.rs does not know);
//   3. every short command api.rs can produce has an arm in dispatch_session (see operation-names.cjs).
const { rendererMap, rendererCommands, coreCommands, desktopCommands, sessionSource } = require('./operation-names.cjs');

const errors = [];
const map = rendererMap(), { sent, unreadable } = rendererCommands(), { commands: core, duplicates } = coreCommands(), desktop = desktopCommands();

// A source that was reshaped must not turn into an empty (always passing) check.
for (const [label, size, least] of [['device-apps.js deviceOperationNames', Object.keys(map).length, 15], ['device-*.js rpc/action calls', sent.size, 10], ['api.rs command()', core.size, 15], [`${sessionSource} dispatch_session arms`, desktop.size, 15]]) {
  if (size < least) errors.push(`${label}: found ${size} entries, expected at least ${least}; the parser no longer matches the source`);
}
for (const call of unreadable) errors.push(`cannot tell which operation is sent by ${call}`);
for (const operation of duplicates) errors.push(`api.rs command() lists "${operation}" more than once`);

for (const [alias, canonical] of Object.entries(map)) {
  if (!core.has(canonical)) errors.push(`device-apps.js maps "${alias}" to "${canonical}", which api.rs command() does not know`);
  else if (core.get(canonical) !== alias) errors.push(`device-apps.js maps "${alias}" to "${canonical}", but api.rs maps "${canonical}" to "${core.get(canonical)}"`);
}
for (const [name, files] of sent) {
  const operation = map[name] || name;
  const where = `${name} (sent from ${[...new Set(files)].join(', ')})`;
  if (!core.has(operation)) errors.push(`the renderer sends ${where} as operation "${operation}", which api.rs command() does not know${map[name] ? '' : '; device-apps.js has no alias for it'}`);
  else if (core.get(operation) !== name) errors.push(`the renderer sends ${where} as "${operation}", but api.rs turns that into "${core.get(operation)}"`);
}
for (const [operation, command] of core) {
  if (!desktop.has(command)) errors.push(`api.rs maps "${operation}" to "${command}", which dispatch_session in ${sessionSource} has no arm for`);
}

if (errors.length) { console.error(`Operation name check failed:\n- ${errors.join('\n- ')}`); process.exit(1); }
console.log(`Operation names agree: ${Object.keys(map).length} aliases, ${sent.size} names sent by the renderer, ${core.size} core operations, ${desktop.size} desktop commands`);

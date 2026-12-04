'use strict';
// Fails when a command the renderer can send has nowhere to go in one of the two front ends. Sources:
//   renderer  src/renderer/bridge.js          exposeCommands([...]) lists, and the event topics subscribe() allows
//   service   crates/service/src/lib.rs       Service::dispatch (prefix -> module, plus exact arms) and Event::topic
//   desktop   src-tauri/src/main.rs           fn dispatch: the Tauri native router
//   web       crates/web/src/rpc.rs           fn dispatch: the web router
//   web page  src/renderer/transport-web.js   request('...') calls: commands the web transport itself sends
// Checks:
//   1. every command bridge.js exposes is handled by the service, or appears in BOTH routers (an arm that
//      implements it or one that refuses it explicitly; a `webapps-` prefix arm counts for every webapps-* command);
//   2. the event topics bridge.js allows equal the topics of Event::topic;
//   3. every command transport-web.js sends is handled by the web router or the service.
// "Handled by the service" means: the command starts with a prefix Service::dispatch routes to a module and the
// command's quoted name is a match-arm pattern ("name" followed by `=>` or `|`, or `command == "name"`) in that module's code outside
// comments and `#[cfg(test)]` items, or it is one of the exact arms of Service::dispatch. The parsers
// rely on the formatting `cargo fmt` enforces and fail loudly if a source is reshaped.
const fs = require('node:fs');
const path = require('node:path');

const root = process.env.SP_SOURCE_ROOT || path.join(__dirname, '..'); // the override lets a test run the check on edited copies
const read = file => fs.readFileSync(path.join(root, file), 'utf8');
const errors = [];

// Text of a function from its signature up to its closing brace, which rustfmt puts alone on a line at the
// signature's own indentation (a method in an impl block: four spaces).
function functionBody(file, signature, method = false) {
  const source = read(file), start = source.indexOf(signature);
  if (start < 0) throw new Error(`${file}: \`${signature}\` not found`);
  const end = source.indexOf(method ? '\n    }\n' : '\n}\n', start);
  if (end < 0) throw new Error(`${file}: end of \`${signature}\` not found`);
  return source.slice(start, end);
}

// Command names in the arrays passed to exposeCommands([...], ...).
function rendererCommands() {
  const commands = new Set();
  for (const list of read('src/renderer/bridge.js').matchAll(/exposeCommands\(\[([^\]]*)\]/g)) {
    for (const name of list[1].matchAll(/'([a-z][a-z-]*)'/g)) commands.add(name[1]);
  }
  return commands;
}

// The allowed topics: the array literal in `if (![...].includes(topic)) throw` of projection.subscribe.
function rendererTopics() {
  const match = /if \(!\[([^\]]*)\]\.includes\(topic\)\) throw/.exec(read('src/renderer/bridge.js'));
  if (!match) throw new Error('src/renderer/bridge.js: the topic allow-list in projection.subscribe not found');
  return new Set([...match[1].matchAll(/'([^']+)'/g)].map(literal => literal[1]));
}

// Event::topic: `Self::X { .. } => "topic",` arms.
function serviceTopics() {
  const body = functionBody('crates/service/src/lib.rs', 'pub fn topic(&self)', true);
  return new Set([...body.matchAll(/=>\s*"([^"]+)"/g)].map(match => match[1]));
}

// What Service::dispatch accepts: prefix routes `if command.starts_with("p") { return module::dispatch(` and exact
// arms of the final `match command`.
function serviceRoutes() {
  const body = functionBody('crates/service/src/lib.rs', 'pub fn dispatch(self: &Arc<Self>', true);
  const prefixes = [...body.matchAll(/command\.starts_with\("([a-z-]+)"\)\s*\{\s*return (\w+)::dispatch\(/g)]
    .map(match => ({ prefix: match[1], file: `crates/service/src/${match[2]}.rs` }));
  const tail = body.slice(body.indexOf('match command {'));
  const exact = new Set([...tail.matchAll(/^ {12}"([a-z][a-z-]*)"\s*=>/gm)].map(match => match[1]));
  return { prefixes, exact };
}
// Rust source with comments blanked and every `#[cfg(test)]` / `#[cfg(all(test, ..))]` item cut out (to the end of
// its braces, or of its line for an item without a body). String and char literals are skipped over, not altered.
function productionCode(source) {
  let out = '', i = 0;
  while (i < source.length) {
    const c = source[i], next = source[i + 1];
    if (c === '/' && next === '/') { while (i < source.length && source[i] !== '\n') i++; continue; }
    if (c === '/' && next === '*') {
      let depth = 1; i += 2;
      while (i < source.length && depth > 0) {
        if (source[i] === '/' && source[i + 1] === '*') { depth++; i += 2; }
        else if (source[i] === '*' && source[i + 1] === '/') { depth--; i += 2; }
        else i++;
      }
      continue;
    }
    if (c === '"') {
      let j = i + 1;
      while (j < source.length && source[j] !== '"') j += source[j] === '\\' ? 2 : 1;
      out += source.slice(i, j + 1); i = j + 1; continue;
    }
    if (c === "'") { // a char literal such as '"'; a lifetime has no closing quote and falls through
      const literal = /^'(?:\\.[^']*|[^\\'])'/.exec(source.slice(i, i + 12));
      if (literal) { out += literal[0]; i += literal[0].length; continue; }
    }
    out += c; i++;
  }
  for (;;) {
    const attribute = /#\[cfg\((?:all\()?test\b[^\]]*\]/.exec(out);
    if (!attribute) return out;
    let j = attribute.index + attribute[0].length, depth = 0, seen = false;
    for (; j < out.length; j++) {
      if (out[j] === '"') { j++; while (j < out.length && out[j] !== '"') j += out[j] === '\\' ? 2 : 1; continue; }
      if (out[j] === '{') { depth++; seen = true; }
      else if (out[j] === '}') { depth--; if (seen && depth === 0) { j++; break; } }
      else if (out[j] === ';' && !seen) { j++; break; }
    }
    out = out.slice(0, attribute.index) + out.slice(j);
  }
}
function handledByService(command, routes) {
  if (routes.exact.has(command)) return true;
  const route = routes.prefixes.find(entry => command.startsWith(entry.prefix)); // first match, as in the source
  if (!route) return false;
  return new RegExp(`"${command}"\\s*(?:=>|\\|)|command\\s*==\\s*"${command}"`).test(productionCode(read(route.file)));
}

// A router's `match command {` arms: exact names (the quoted names before `=>`, joined by `|`, possibly over
// several lines) and the `_ if command.starts_with("p")` prefix arms.
function router(file, signature) {
  const body = functionBody(file, signature);
  const exact = new Set(), prefixes = [];
  for (const head of body.matchAll(/(?:"[a-z][a-z-]*"\s*\|\s*)*"[a-z][a-z-]*"\s*=>/g)) {
    for (const name of head[0].matchAll(/"([a-z][a-z-]*)"/g)) exact.add(name[1]);
  }
  for (const match of body.matchAll(/_ if command\.starts_with\("([a-z-]+)"\)\s*=>/g)) prefixes.push(match[1]);
  return { exact, prefixes };
}
const inRouter = (command, routes) => routes.exact.has(command) || routes.prefixes.some(prefix => command.startsWith(prefix));

const commands = rendererCommands(), topics = rendererTopics(), service = serviceRoutes();
const desktop = router('src-tauri/src/main.rs', 'fn dispatch(app: &tauri::AppHandle'), web = router('crates/web/src/rpc.rs', 'pub(crate) fn dispatch(');
const eventTopics = serviceTopics();

// A source that was reshaped must not turn into an empty (always passing) check.
for (const [label, size, least] of [
  ['bridge.js exposeCommands', commands.size, 40], ['bridge.js event topics', topics.size, 5], ['Event::topic arms', eventTopics.size, 5],
  ['Service::dispatch prefix routes', service.prefixes.length, 6], ['Service::dispatch exact arms', service.exact.size, 2],
  ['main.rs dispatch arms', desktop.exact.size, 4], ['rpc.rs dispatch arms', web.exact.size, 8],
]) if (size < least) errors.push(`${label}: found ${size} entries, expected at least ${least}; the parser no longer matches the source`);

let viaService = 0;
for (const command of [...commands].sort()) {
  if (handledByService(command, service)) { viaService++; continue; }
  if (!inRouter(command, desktop)) errors.push(`the renderer can send "${command}", which neither crates/service dispatch nor the Tauri router (src-tauri/src/main.rs) handles`);
  if (!inRouter(command, web)) errors.push(`the renderer can send "${command}", which neither crates/service dispatch nor the web router (crates/web/src/rpc.rs) handles`);
}

for (const topic of topics) if (!eventTopics.has(topic)) errors.push(`bridge.js allows the event topic "${topic}", which Event::topic does not produce`);
for (const topic of eventTopics) if (!topics.has(topic)) errors.push(`Event::topic produces "${topic}", which bridge.js subscribe() does not allow`);

const webSent = new Set([...read('src/renderer/transport-web.js').matchAll(/\brequest\('([a-z][a-z-]*)'/g)].map(match => match[1]));
if (webSent.size < 5) errors.push(`transport-web.js request() calls: found ${webSent.size} entries, expected at least 5; the parser no longer matches the source`);
for (const command of [...webSent].sort()) {
  if (!inRouter(command, web) && !handledByService(command, service)) errors.push(`transport-web.js sends "${command}", which the web router (crates/web/src/rpc.rs) does not handle`);
}

if (errors.length) { console.error(`Front-end command check failed:\n- ${errors.join('\n- ')}`); process.exit(1); }
console.log(`Front-end commands agree: ${commands.size} renderer commands (${viaService} in the service, ${commands.size - viaService} in both routers), ${topics.size} event topics, ${webSent.size} web transport commands`);

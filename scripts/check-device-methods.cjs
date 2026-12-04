'use strict';
// Guard for the renderer classes that are spread over several script files (DeviceApp is defined
// in device-apps.js and extended in device-files.js and device-history.js).
//   1. A method name is defined once per class across src/renderer/*.js, whether in the class body
//      or by `Class.prototype.name = ...`. A second definition silently replaces the first, so an
//      edit to the wrong one changes nothing (or only one layer of a chain).
//   2. Nothing reads a prototype method (`Class.prototype.name` anywhere but the left side of a
//      plain `=`). Saving the previous method to wrap it is how a replaced definition stays live.
// No allowlist. Usage: node scripts/check-device-methods.cjs [renderer-directory]
const fs = require('node:fs');
const path = require('node:path');

const OPERATORS = ['>>>=', '...', '===', '!==', '**=', '<<=', '>>=', '>>>', '&&=', '||=', '??=', '=>', '==', '!=', '<=', '>=', '&&', '||', '??', '?.', '++', '--', '+=', '-=', '*=', '/=', '%=', '&=', '|=', '^=', '<<', '>>', '**'];
const KEYWORDS_BEFORE_REGEX = new Set(['return', 'typeof', 'case', 'in', 'of', 'instanceof', 'new', 'delete', 'void', 'throw', 'else', 'do', 'yield', 'await']);

// Minimal JavaScript scanner: comments, strings, template literals (with nested `${}`) and regular
// expression literals are skipped, so braces inside them never count. Returns tokens with their line.
function scan(source) {
  const tokens = [];
  let line = 1;
  function skipTemplate(start) { // start is just after the opening backtick; returns the index after the closing one
    let i = start;
    while (i < source.length) {
      const c = source[i];
      if (c === '\\') { i += 2; continue; }
      if (c === '\n') line++;
      if (c === '`') return i + 1;
      if (c === '$' && source[i + 1] === '{') { i = code(i + 2, true); continue; }
      i++;
    }
    throw new Error('unterminated template literal');
  }
  function code(start, inTemplate) { // in a template expression, returns the index after the `}` that closes it
    let i = start, depth = 0;
    while (i < source.length) {
      const c = source[i];
      if (c === '\n') { line++; i++; continue; }
      if (/\s/.test(c)) { i++; continue; }
      if (c === '/' && source[i + 1] === '/') { while (i < source.length && source[i] !== '\n') i++; continue; }
      if (c === '/' && source[i + 1] === '*') {
        const end = source.indexOf('*/', i + 2); if (end < 0) throw new Error('unterminated comment');
        for (const ch of source.slice(i, end)) if (ch === '\n') line++;
        i = end + 2; continue;
      }
      if (c === '"' || c === "'") {
        let j = i + 1;
        while (j < source.length && source[j] !== c) { if (source[j] === '\\') j++; else if (source[j] === '\n') throw new Error('unterminated string'); j++; }
        tokens.push({ type: 'string', text: source.slice(i, j + 1), line }); i = j + 1; continue;
      }
      if (c === '`') { const startLine = line; i = skipTemplate(i + 1); tokens.push({ type: 'string', text: '``', line: startLine }); continue; }
      if (c === '/') {
        const previous = tokens[tokens.length - 1];
        const divides = previous && (previous.type === 'number' || previous.type === 'string' || previous.type === 'regex'
          || (previous.type === 'id' && !KEYWORDS_BEFORE_REGEX.has(previous.text)) || [')', ']', '}'].includes(previous.text));
        if (!divides) {
          let j = i + 1, inClass = false;
          while (j < source.length) {
            const d = source[j];
            if (d === '\\') { j += 2; continue; }
            if (d === '\n') throw new Error('unterminated regular expression');
            if (d === '[') inClass = true; else if (d === ']') inClass = false; else if (d === '/' && !inClass) break;
            j++;
          }
          j++; while (/[a-z]/i.test(source[j] || '')) j++;
          tokens.push({ type: 'regex', text: source.slice(i, j), line }); i = j; continue;
        }
      }
      if (/[A-Za-z_$]/.test(c)) { let j = i + 1; while (/[\w$]/.test(source[j] || '')) j++; tokens.push({ type: 'id', text: source.slice(i, j), line }); i = j; continue; }
      if (/[0-9]/.test(c)) { let j = i + 1; while (/[\w.]/.test(source[j] || '')) j++; tokens.push({ type: 'number', text: source.slice(i, j), line }); i = j; continue; }
      if (inTemplate) {
        if (c === '{') depth++;
        if (c === '}') { if (depth === 0) return i + 1; depth--; }
      }
      const operator = OPERATORS.find(op => source.startsWith(op, i)) || c;
      tokens.push({ type: 'punct', text: operator, line }); i += operator.length;
    }
    if (inTemplate) throw new Error('unterminated template expression');
    return i;
  }
  code(0, false);
  return tokens;
}

function analyse(file, source, report) {
  let tokens;
  try { tokens = scan(source); } catch (error) { report.push(`${file}: cannot scan (${error.message}); the guard must be able to read every renderer file`); return { classes: [], definitions: [] }; }
  const classes = [], definitions = [];
  let depth = 0;
  for (const token of tokens) { if (token.type === 'punct' && token.text === '{') depth++; if (token.type === 'punct' && token.text === '}') depth--; }
  if (depth !== 0) report.push(`${file}: unbalanced braces after scanning; the guard cannot trust this file`);
  const match = (open, close, index) => { // index of the token that closes the bracket opened at `index`
    let level = 0;
    for (let i = index; i < tokens.length; i++) {
      if (tokens[i].type !== 'punct') continue;
      if (tokens[i].text === open) level++; else if (tokens[i].text === close && --level === 0) return i;
    }
    return -1;
  };
  for (let i = 0; i < tokens.length; i++) {
    const token = tokens[i];
    if (token.type === 'id' && token.text === 'class' && tokens[i + 1]?.type === 'id' && tokens[i + 1].text !== 'extends') {
      const name = tokens[i + 1].text; classes.push(name);
      let open = i + 2; while (open < tokens.length && tokens[open].text !== '{') open++;
      const close = match('{', '}', open);
      for (let j = open + 1; j < close;) {
        if (tokens[j].text === ';') { j++; continue; }
        const first = j, modifiers = [];
        while (['static', 'async', 'get', 'set', '*'].includes(tokens[j].text) && tokens[j + 1].text !== '(') { modifiers.push(tokens[j].text); j++; }
        const member = tokens[j];
        if (member.type !== 'id' && member.type !== 'string') { report.push(`${file}:${member.line}: class ${name} has a member the guard cannot read (${member.text})`); break; }
        if (tokens[j + 1].text !== '(') { report.push(`${file}:${member.line}: class ${name} member "${member.text}" is not a method; fields are not supported by the guard`); break; }
        const end = match('{', '}', match('(', ')', j + 1) + 1);
        const key = [...modifiers.filter(m => m !== 'async' && m !== '*'), member.text.replace(/^['"]|['"]$/g, '')].join(' ');
        definitions.push({ cls: name, key, file, line: tokens[first].line, form: 'class body' });
        j = end + 1;
      }
    }
    if (token.type === 'id' && token.text === 'prototype' && tokens[i - 1]?.text === '.') {
      const owner = tokens[i - 2]?.type === 'id' ? tokens[i - 2].text : '?';
      if (tokens[i + 1]?.text === '.' && tokens[i + 2]?.type === 'id' && tokens[i + 3]?.text === '=') {
        definitions.push({ cls: owner, key: tokens[i + 2].text, file, line: token.line, form: `${owner}.prototype.${tokens[i + 2].text} =` });
      } else {
        const used = tokens[i + 1]?.text === '.' && tokens[i + 2]?.type === 'id' ? `${owner}.prototype.${tokens[i + 2].text}` : `${owner}.prototype`;
        report.push(`${file}:${token.line}: ${used} is used other than as the left side of a plain assignment; saving, wrapping or bulk-assigning prototype methods is not allowed (write one definition that calls named helpers)`);
      }
    }
  }
  return { classes, definitions };
}

function check(directory) {
  const report = [], definitions = [];
  const files = fs.readdirSync(directory).filter(name => name.endsWith('.js')).sort();
  if (!files.length) report.push(`${directory}: no .js files found`);
  const classNames = new Set();
  for (const name of files) {
    const result = analyse(path.join(directory, name), fs.readFileSync(path.join(directory, name), 'utf8'), report);
    result.classes.forEach(cls => classNames.add(cls)); definitions.push(...result.definitions);
  }
  if (!classNames.has('DeviceApp')) report.push(`${directory}: class DeviceApp not found; the guard is not looking at the right files`);
  const groups = new Map();
  for (const d of definitions) { const key = `${d.cls}.${d.key}`; (groups.get(key) || groups.set(key, []).get(key)).push(d); }
  for (const [key, list] of groups) {
    if (list.length > 1) report.push(`${key} is defined ${list.length} times: ${list.map(d => `${path.basename(d.file)}:${d.line} (${d.form})`).join(', ')}`);
  }
  const count = definitions.filter(d => d.cls === 'DeviceApp').length;
  if (count < 20) report.push(`only ${count} DeviceApp methods were found; the guard cannot read the sources`);
  return { report, count };
}

if (require.main === module) {
  const directory = path.resolve(process.argv[2] || path.join(__dirname, '../src/renderer'));
  const { report, count } = check(directory);
  if (report.length) { console.error(`DeviceApp method guard failed:\n- ${report.join('\n- ')}`); process.exit(1); }
  console.log(`DeviceApp method guard passed: ${count} DeviceApp methods, each defined once; no prototype method is saved or wrapped`);
}
module.exports = { check, scan };

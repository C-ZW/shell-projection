'use strict';
// Idle-GPU timers in the renderer: the menubar clock (app.js) writes only when its text changes and wakes on
// the minute; the terminal cursor blink (idleCursorBlink in device-apps.js) stops after a quiet spell and
// restarts on activity. Both functions are cut out of the real sources and run on a fake clock.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const renderer = file => fs.readFileSync(path.join(__dirname, '../src/renderer', file), 'utf8');
function slice(source, start, end) {
  const from = source.indexOf(start), to = source.indexOf(end, from);
  assert.ok(from >= 0 && to > from, `cannot find ${start}`);
  return source.slice(from, to);
}
function fakeTime(start) {
  const time = { now: start, timers: new Map(), next: 1 };
  time.setTimeout = (fn, ms) => { const id = time.next++; time.timers.set(id, { fn, at: time.now + ms }); return id; };
  time.clearTimeout = id => { time.timers.delete(id); };
  time.advance = ms => {
    const end = time.now + ms;
    for (;;) {
      const due = [...time.timers].filter(([, t]) => t.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
      if (!due) break;
      time.timers.delete(due[0]); time.now = Math.max(time.now, due[1].at); due[1].fn();
    }
    time.now = end;
  };
  return time;
}

// Clock.
{
  const time = fakeTime(Date.UTC(2026, 11, 5, 10, 0, 50, 0));
  const FakeDate = class extends Date { constructor(...args) { super(...(args.length ? args : [time.now])); } static now() { return time.now; } };
  const clock = { writes: 0, text: '' };
  const node = { get textContent() { return clock.text; }, set textContent(value) { clock.writes++; clock.text = value; } };
  const context = vm.createContext({ Date: FakeDate, setTimeout: time.setTimeout, clearTimeout: time.clearTimeout, uiLocale: () => 'en', $: () => node });
  vm.runInContext(slice(renderer('app.js'), 'function tickClock()', 'function selectDesktop'), context);
  assert.equal(clock.writes, 1);
  assert.equal(time.timers.size, 1, 'one pending wake-up, not an interval');
  time.advance(9000);
  assert.equal(clock.writes, 1, 'nothing is written before the minute changes');
  time.advance(2000);
  assert.equal(clock.writes, 2, 'the minute boundary rewrites the text');
  const before = clock.text;
  time.advance(60000);
  assert.equal(clock.writes, 3);
  assert.notEqual(clock.text, before);
  // A sleep: the wake-up arrives an hour late; the next one is recomputed from the real time.
  time.now += 3600000; time.advance(0);
  const [next] = [...time.timers.values()];
  assert.ok(next.at - time.now <= 60050, 'the delay is recomputed on every wake-up');
  // An early wake-up that finds the same text writes nothing.
  const writes = clock.writes; time.timers.clear(); vm.runInContext('tickClock()', context);
  assert.equal(clock.writes, writes, 'unchanged text is not rewritten');
}

// Cursor blink.
{
  const time = fakeTime(0);
  const context = vm.createContext({ setTimeout: time.setTimeout, clearTimeout: time.clearTimeout });
  vm.runInContext(slice(renderer('device-apps.js'), '// xterm\'s DOM renderer blinks', 'class DeviceApp'), context);
  const term = { options: { cursorBlink: true } };
  const blink = vm.runInContext('idleCursorBlink', context)(term);
  assert.equal(term.options.cursorBlink, true);
  time.advance(4900);
  assert.equal(term.options.cursorBlink, true, 'still blinking during activity');
  blink.touch(); time.advance(4900);
  assert.equal(term.options.cursorBlink, true, 'activity restarts the idle period');
  time.advance(200);
  assert.equal(term.options.cursorBlink, false, 'blink stops after 5 s without input or output');
  assert.equal(time.timers.size, 0, 'no timer left once idle');
  blink.touch();
  assert.equal(term.options.cursorBlink, true, 'the next input or output turns blink back on');
  assert.equal(time.timers.size, 1);
  blink.stop();
  assert.equal(term.options.cursorBlink, false);
  assert.equal(time.timers.size, 0, 'closing the window clears the timer');
}
console.log('idle timers ok');

'use strict';

// Typing in the terminal: `typeEachLetterOnce` in static/mesa-bridge.js, on a stand-in for
// the part of xterm 5.5 it changes.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '../../static/mesa-bridge.js'), 'utf8');
const PART = SOURCE.split('/* typing:begin */')[1].split('/* typing:end */')[0];

/** `fixed: false` is xterm as it comes. */
function terminal(fixed) {
  const timers = [];
  const listeners = {};
  const field = {
    value: '',
    addEventListener(name, run) { listeners[name] = run; }
  };
  const seen = { sent: '' };
  const send = (data) => { seen.sent += data; };
  const later = (run) => { timers.push(run); };
  const helper = {
    _isComposing: false,
    _dataAlreadySent: '',
    keydown(event) {
      if (event.keyCode !== 229) return true;
      this._handleAnyTextareaChanges();
      return false;
    },
    _handleAnyTextareaChanges() {
      const old = field.value;
      later(() => {
        if (this._isComposing) return;
        const now = field.value;
        if (now.length > old.length) send(now.replace(old, ''));
        else if (now.length < old.length) send('\x7f');
        else if (now !== old) send(now);
      });
    }
  };
  const term = { _core: { _compositionHelper: helper }, textarea: field, input: send };
  if (fixed) {
    const context = vm.createContext({ window: { setTimeout: later } });
    vm.runInContext(PART, context);
    context.typeEachLetterOnce(term);
  }
  return {
    seen,
    helper,
    /** One key of the keyboard: the event, then the new text of the field. */
    key(text) {
      helper.keydown({ keyCode: 229 });
      field.value = text;
    },
    enter() {
      if (helper.keydown({ keyCode: 13 })) send('\r');
      field.value = '';
    },
    compose(text) {
      listeners.compositionstart();
      helper._isComposing = true;
      field.value = text;
    },
    settle() { while (timers.length) timers.shift()(); },
    one() { timers.shift()(); }
  };
}

test('letters that come at once are sent once', () => {
  const before = terminal(false);
  for (const text of ['u', 'un', 'una', 'unam', 'uname']) before.key(text);
  before.settle();
  assert.equal(before.seen.sent, 'uname' + 'name' + 'ame' + 'me' + 'e');

  const now = terminal(true);
  for (const text of ['u', 'un', 'una', 'unam', 'uname']) now.key(text);
  now.settle();
  assert.equal(now.seen.sent, 'uname');
});

test('slow typing is as it was', () => {
  const term = terminal(true);
  for (const text of ['l', 'ls', 'ls ', 'ls -', 'ls -a']) { term.key(text); term.settle(); }
  assert.equal(term.seen.sent, 'ls -a');
});

test('a letter whose text comes after the turn of the one before is not lost', () => {
  const term = terminal(true);
  term.key('l');
  term.helper.keydown({ keyCode: 229 });
  term.one();
  term.key('ls');
  term.settle();
  assert.equal(term.seen.sent, 'ls');
});

test('taken back and corrected letters', () => {
  const term = terminal(true);
  term.key('abc');
  term.settle();
  term.key('ab');
  term.key('a');
  term.settle();
  assert.equal(term.seen.sent, 'abc\x7f\x7f');
  const fixed = terminal(true);
  fixed.key('teh');
  fixed.settle();
  fixed.key('the ');
  fixed.settle();
  assert.equal(fixed.seen.sent, 'teh\x7f\x7fhe ');
});

test('letters go before Enter and before a composed word', () => {
  const term = terminal(true);
  term.key('l');
  term.key('ls');
  term.enter();
  term.settle();
  assert.equal(term.seen.sent, 'ls\r');
  const composed = terminal(true);
  composed.key('a');
  composed.compose('aに');
  composed.settle();
  assert.equal(composed.seen.sent, 'a');
});

test('another xterm without these parts is left alone', () => {
  const context = vm.createContext({ window: {} });
  vm.runInContext(PART, context);
  assert.doesNotThrow(() => context.typeEachLetterOnce({ textarea: {} }));
});

'use strict';

// "Select all" of Android: `selectAllOfBox` in static/mesa-bridge.js.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '../../static/mesa-bridge.js'), 'utf8');
const PART = SOURCE.split('/* select-all:begin */')[1].split('/* select-all:end */')[0];

function element(name, select, parent) {
  const el = {
    name,
    select,
    nodeType: 1,
    parentElement: parent || null,
    attributes: new Set(),
    setAttribute(key) { this.attributes.add(key); },
    removeAttribute(key) { this.attributes.delete(key); },
    contains(node) {
      for (let at = node; at; at = at.parentElement) if (at === this) return true;
      return false;
    },
    closest(list) {
      for (let at = this; at; at = at.parentElement) {
        if (list.split(', ').includes(at.name)) return at;
      }
      return null;
    }
  };
  return el;
}

function page() {
  const html = element('html', 'none');
  const body = element('body', 'none', html);
  const md = element('.md', 'text', element('.msg-assistant', 'none', body));
  const first = element('.said', 'text', md);
  const second = element('.said', 'text', md);
  const code = element('.code-view', 'text', body);
  const parts = {
    first: element('p', 'text', first),
    second: element('p', 'text', second),
    line: element('span', 'text', element('pre', 'text', code)),
    title: element('h1', 'none', body)
  };
  const seen = { marked: null, blurred: 0, stopped: 0 };
  const everything = [html, body, md, first, second, code];
  let run = null;
  let selection = { isCollapsed: true };
  const document = {
    body,
    documentElement: html,
    activeElement: body,
    addEventListener(name, listener) { assert.equal(name, 'selectstart'); run = listener; },
    execCommand(command) {
      assert.equal(command, 'selectAll');
      seen.marked = everything.filter((el) => el.attributes.has('data-select-all'));
      document.activeElement = { blur() { seen.blurred += 1; } };
      if (document.fails) throw new Error('blocked');
    }
  };
  const window = {
    getSelection: () => selection,
    getComputedStyle: (el) => ({ userSelect: el.select })
  };
  vm.runInContext(PART, vm.createContext({ window, document }));
  return {
    seen, parts, first, second, code, document, body, everything,
    select(from, to) {
      const text = (el) => ({ nodeType: 3, parentElement: el });
      selection = { isCollapsed: false, anchorNode: text(from), focusNode: text(to || from) };
    },
    start(target) { run({ target, preventDefault() { seen.stopped += 1; } }); }
  };
}

test('select all takes only the bubble the selection is in', () => {
  const at = page();
  at.select(at.parts.second);
  at.start(at.body);
  assert.deepEqual(at.seen.marked, [at.second]);
  assert.equal(at.seen.stopped, 1);
  // Nothing stays a text field, or Android offers Cut and Paste.
  assert.equal(at.seen.blurred, 1);
  assert.ok(at.everything.every((el) => el.attributes.size === 0));
});

test('outside of a chat it takes the whole text around the selection', () => {
  const at = page();
  at.select(at.parts.line);
  at.start(at.body);
  assert.deepEqual(at.seen.marked, [at.code]);
});

test('the start of a selection by hand is left alone', () => {
  const at = page();
  at.start(at.body);
  at.select(at.parts.first);
  at.start(at.parts.first);
  at.start(at.first);
  assert.equal(at.seen.marked, null);
  assert.equal(at.seen.stopped, 0);
});

test('a selection over several bubbles still grows to everything', () => {
  const at = page();
  at.select(at.parts.first, at.parts.second);
  at.start(at.body);
  assert.equal(at.seen.marked, null);
  assert.equal(at.seen.stopped, 0);
});

test('the mark goes away when the browser refuses', () => {
  const at = page();
  at.document.fails = true;
  at.select(at.parts.first);
  assert.throws(() => at.start(at.body));
  assert.ok(at.everything.every((el) => el.attributes.size === 0));
});

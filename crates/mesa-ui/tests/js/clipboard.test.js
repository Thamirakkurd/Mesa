'use strict';

// Regression tests for the clipboard bridge in static/mesa-bridge.js.
//
// The bridge is a browser IIFE, so the test cuts the clipboard section out
// between its marker comments and evaluates only that source against a
// mocked `navigator` and `document`. No browser, device or network is used.
// Run with: node --test crates/mesa-ui/tests/js/clipboard.test.js

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(
  path.join(__dirname, '..', '..', 'static', 'mesa-bridge.js'),
  'utf8'
);
const BEGIN = '/* clipboard:begin */';
const END = '/* clipboard:end */';

function clipboardSource() {
  const start = SOURCE.indexOf(BEGIN);
  const stop = SOURCE.indexOf(END);
  assert.ok(start >= 0 && stop > start, 'clipboard markers are present');
  return SOURCE.slice(start + BEGIN.length, stop);
}

function fakeDocument(options) {
  const opts = options || {};
  const doc = {
    activeElement: opts.activeElement || null,
    appended: [],
    removed: [],
    commands: [],
    selected: [],
    body: {
      appendChild(el) { doc.appended.push(el); },
      removeChild(el) { doc.removed.push(el); }
    },
    createElement(tag) {
      return {
        tag: tag,
        style: {},
        attrs: {},
        value: '',
        setAttribute(key, value) { this.attrs[key] = value; },
        select() { doc.selected.push(this.value); },
        setSelectionRange() {}
      };
    },
    execCommand(name) {
      doc.commands.push(name);
      if (opts.execThrows) throw new Error('blocked');
      return opts.execResult !== false;
    }
  };
  doc.body.nodeName = 'BODY';
  return doc;
}

function load(navigator, doc) {
  const sandbox = { navigator: navigator, document: doc };
  vm.createContext(sandbox);
  vm.runInContext(clipboardSource(), sandbox);
  return sandbox.copyText;
}

function workingClipboard(writes) {
  return {
    clipboard: {
      writeText(text) {
        writes.push(text);
        return Promise.resolve();
      }
    }
  };
}

const SAMPLE = '## عنوان\n\n    indented\n\n```rust\nfn main() {}\n```\nhttps://example.com 🙂 کوردی\n';

test('copyText writes exactly the given text once and reports success', async () => {
  const writes = [];
  const doc = fakeDocument();
  const copyText = load(workingClipboard(writes), doc);
  assert.equal(await copyText(SAMPLE), true);
  assert.deepEqual(writes, [SAMPLE]);
  assert.equal(doc.commands.length, 0, 'the fallback is not used');
});

test('a rejected clipboard write falls back and reports the fallback result', async () => {
  const rejecting = {
    clipboard: { writeText() { return Promise.reject(new Error('denied')); } }
  };
  const ok = fakeDocument({ execResult: true });
  assert.equal(await load(rejecting, ok)('hello'), true);
  assert.deepEqual(ok.commands, ['copy']);
  assert.deepEqual(ok.selected, ['hello']);

  const refused = fakeDocument({ execResult: false });
  assert.equal(await load(rejecting, refused)('hello'), false);
});

test('a synchronous throw from the clipboard API is handled', async () => {
  const throwing = {
    clipboard: { writeText() { throw new Error('not allowed'); } }
  };
  const doc = fakeDocument({ execResult: true });
  assert.equal(await load(throwing, doc)('text'), true);
  assert.deepEqual(doc.commands, ['copy']);
});

test('without the async clipboard API the textarea fallback decides', async () => {
  const doc = fakeDocument({ execResult: true });
  assert.equal(await load({}, doc)('text'), true);
  const failing = fakeDocument({ execResult: false });
  assert.equal(await load({}, failing)('text'), false);
});

test('a throwing execCommand reports failure and removes the temporary node', async () => {
  const doc = fakeDocument({ execThrows: true });
  assert.equal(await load({}, doc)('text'), false);
  assert.equal(doc.appended.length, 1);
  assert.equal(doc.removed.length, 1);
  assert.equal(doc.appended[0], doc.removed[0]);
});

test('empty and non-string input is never copied and never succeeds', async () => {
  const writes = [];
  const doc = fakeDocument();
  const copyText = load(workingClipboard(writes), doc);
  assert.equal(await copyText(''), false);
  assert.equal(await copyText(undefined), false);
  assert.equal(await copyText(null), false);
  assert.equal(await copyText({ toString() { return 'whole chat'; } }), false);
  assert.deepEqual(writes, []);
  assert.equal(doc.commands.length, 0);
});

test('focus returns to the previous element after the fallback', async () => {
  const calls = [];
  const composer = { focus(options) { calls.push(options); } };
  const doc = fakeDocument({ activeElement: composer });
  assert.equal(await load({}, doc)('text'), true);
  // Options objects are created inside the evaluated source (another realm).
  assert.equal(calls.length, 1);
  assert.equal(calls[0].preventScroll, true);

  // Nothing was focused (the body is active): no focus call, no keyboard.
  const idle = fakeDocument();
  idle.activeElement = idle.body;
  idle.body.focus = () => { throw new Error('must not focus the body'); };
  assert.equal(await load({}, idle)('text'), true);
});

test('rapid copies resolve independently with their own text', async () => {
  const writes = [];
  const copyText = load(workingClipboard(writes), fakeDocument());
  const results = await Promise.all([copyText('one'), copyText('two'), copyText('three')]);
  assert.deepEqual(results, [true, true, true]);
  assert.deepEqual(writes, ['one', 'two', 'three']);
});

'use strict';

// Exercise the actual gesture listeners against a persistent pane. All four
// views stay mounted in Mesa, including when a swipe is immediately reversed.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { css } = require('./page.js');

const script = fs.readFileSync(path.join(__dirname, '../../static/mesa-motion.js'), 'utf8');
const start = script.indexOf('(function tabSwipe()');
const end = script.indexOf('}());', start);
assert.ok(start >= 0 && end > start);

function setup({ motion = 'full', accepted = true, overlay = false, blocked = false, selected = false } = {}) {
  const handlers = {};
  const requests = [];
  const stage = { contains: () => true };
  const pane = {
    style: {
      setProperty(name, value) { this[name] = value; },
      removeProperty(name) { delete this[name]; }
    },
    parentElement: stage,
    closest: () => blocked
  };
  const document = {
    documentElement: { dataset: { motion } },
    addEventListener(name, handler) { handlers[name] = handler; },
    querySelector(selector) {
      if (selector === '.stage') return stage;
      if (selector.includes('.enter-left')) return pane;
      return overlay ? {} : null;
    }
  };
  const window = {
    innerWidth: 360,
    getSelection() { return { isCollapsed: !selected }; },
    onMesaSwipe(step) { requests.push(step); return accepted; }
  };
  vm.runInNewContext(script.slice(start, end + 5), { document, window });

  function touch(name, x, y = 120, timeStamp = 0) {
    handlers[name]({ target: pane, touches: [{ clientX: x, clientY: y }], timeStamp });
  }

  touch('touchstart', 180);
  return {
    style: pane.style,
    requests,
    move(x, y) { touch('touchmove', x, y, 80); },
    release(name = 'touchend') { touch(name, 0, 0, 150); },
    reenter() { handlers.animationstart({ target: pane, animationName: 'tab-out' }); }
  };
}

test('swiping either way hands off only the leaving offset, then clears it on return', () => {
  for (const sign of [-1, 1]) {
    const page = setup();
    page.move(180 + sign * 100);
    assert.equal(page.style.translate, (sign * 60) + 'px 0');
    page.release();
    assert.deepEqual(page.requests, [-sign]);
    assert.equal(page.style.translate, '');
    assert.equal(page.style['--swipe-origin'], (sign * 60) + 'px');
    page.reenter();
    assert.equal(page.style['--swipe-origin'], undefined);
    assert.equal(page.style.translate, '');
  }
});

test('cancelled and end-of-strip swipes spring back without carrying a drag into the next tab', () => {
  for (const cancel of [true, false]) {
    const page = setup({ accepted: false });
    page.move(320);
    page.release(cancel ? 'touchcancel' : 'touchend');
    assert.equal(page.style.translate, '');
    assert.equal(page.style['--swipe-origin'], undefined);
    assert.deepEqual(page.requests, cancel ? [] : [-1]);
  }
});

test('reduced motion keeps navigation working without the moving preview', () => {
  const page = setup({ motion: 'reduced' });
  page.move(80);
  assert.equal(page.style.translate, undefined);
  page.release();
  assert.deepEqual(page.requests, [1]);
  assert.equal(page.style['--swipe-origin'], '0px');
});

test('overlays, excluded targets, active selections and vertical scrolling never change tabs', () => {
  for (const options of [{ overlay: true }, { blocked: true }, { selected: true }, {}]) {
    const page = setup(options);
    if (!options.overlay && !options.blocked && !options.selected) page.move(182, 160);
    page.move(40);
    page.release();
    assert.deepEqual(page.requests, []);
  }
});

test('A finger on a wide block still moves the page up and down', () => {
  const rules = css.match(/[^{}]+\{[^{}]*\}/g);
  const holds = rules.filter((rule) => rule.includes('overscroll-behavior: contain')
    && /overflow: auto( hidden)?;/.test(rule));
  // The code of a whole page is its own page. Everything else holds only what goes sideways.
  assert.deepEqual(holds.map((rule) => rule.split('{')[0].trim()), ['.code-view,\n.code-edit']);
});

'use strict';

// Regression tests for the epoch guard in static/mesa-bridge.js.
//
// The whole production bridge is evaluated in a vm context against a fake
// browser: window, document, a MessagePort pair and an xterm stand-in. Frames
// are built with the 17-byte header from mesa-proto's codec and delivered to
// the bound port's onmessage, as the WebView would deliver them. Frame buffers
// are created in the vm realm so the bridge's `instanceof ArrayBuffer` check
// holds. No browser, device or network is used.
// Run with: node --test crates/mesa-ui/tests/js/transport.test.js

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(
  path.join(__dirname, '..', '..', 'static', 'mesa-bridge.js'),
  'utf8'
);

const HEADER_LEN = 17;
const LANE_CONTROL = 0;
const LANE_PTY = 1;
const STREAM_ID = 1;

// xterm.js stand-in: keeps each write's acknowledgement callback so a test can
// fire it late, the way a render-paced write callback arrives.
class FakeTerminal {
  constructor(options) {
    this.options = options;
    this.cols = 80;
    this.rows = 24;
    this.writes = [];
    this.resets = 0;
    FakeTerminal.instances.push(this);
  }
  open() {}
  loadAddon() {}
  onData() {}
  onResize() {}
  write(bytes, done) { this.writes.push({ bytes: bytes, done: done }); }
  reset() { this.resets += 1; }
  scrollToBottom() {}
}
FakeTerminal.instances = [];

class FakeWebgl {
  onContextLoss() {}
}

class FakeFit {
  fit() {}
}

class FakeObserver {
  observe() {}
}

// A fake browser. Listeners are recorded so the test can dispatch the same
// events the WebView would: the 'mesa-port' hand-off and port messages.
function makeEnvironment() {
  const windowListeners = {};
  const host = {};
  const doc = {
    hidden: false,
    documentElement: { dataset: {} },
    body: { appendChild() {}, removeChild() {} },
    addEventListener() {},
    getElementById(id) { return id === 'term' ? host : null; },
    querySelector() { return null; }
  };
  const win = {
    localStorage: { getItem() { return null; }, setItem() {} },
    addEventListener(type, fn) {
      (windowListeners[type] = windowListeners[type] || []).push(fn);
    },
    requestAnimationFrame() { return 0; }
  };
  const sandbox = {
    window: win,
    document: doc,
    performance: { now() { return 0; } },
    setTimeout() { return 0; },
    MutationObserver: FakeObserver,
    Terminal: FakeTerminal,
    FitAddon: { FitAddon: FakeFit },
    WebglAddon: { WebglAddon: FakeWebgl }
  };
  vm.createContext(sandbox);
  vm.runInContext(SOURCE, sandbox, { filename: 'mesa-bridge.js' });
  const realm = vm.runInContext('({ ArrayBuffer, DataView, Uint8Array })', sandbox);
  return { bridge: win.mesaBridge, windowListeners: windowListeners, realm: realm };
}

// Bind a port the way the WebView does: a 'mesa-port' message with one port.
function handOff(env, port) {
  (env.windowListeners.message || []).forEach(function (fn) {
    fn({ data: 'mesa-port', ports: [port] });
  });
}

function fakePort() {
  return {
    posted: [],
    closed: false,
    onmessage: null,
    postMessage(buffer) {
      if (this.closed) throw new Error('port is closed');
      this.posted.push(buffer);
    },
    close() { this.closed = true; }
  };
}

function setup() {
  const env = makeEnvironment();
  const port = fakePort();
  handOff(env, port);
  return { env: env, bridge: env.bridge, port: port };
}

// Header (17 bytes) plus `extra`, in the vm realm.
function makeFrame(env, lane, epoch, extra) {
  const buf = new env.realm.ArrayBuffer(HEADER_LEN + extra.length);
  const dv = new env.realm.DataView(buf);
  dv.setUint8(0, lane);
  dv.setBigUint64(1, BigInt(epoch), true);
  dv.setBigUint64(9, BigInt(1), true);
  new env.realm.Uint8Array(buf).set(extra, HEADER_LEN);
  return buf;
}

// A control frame whose body is a text label, so order can be asserted.
function controlFrame(env, epoch, label) {
  return makeFrame(env, LANE_CONTROL, epoch, Buffer.from(label, 'utf8'));
}

// A PTY frame: stream id (u32 LE) then the chunk bytes.
function ptyFrame(env, epoch, text) {
  const stream = Buffer.alloc(4);
  stream.writeUInt32LE(STREAM_ID, 0);
  return makeFrame(env, LANE_PTY, epoch, Buffer.concat([stream, Buffer.from(text, 'utf8')]));
}

function deliver(session, buffer) {
  session.port.onmessage({ data: buffer });
}

// The label of a control payload handed to a registered callback.
function labelOf(payload) {
  return Buffer.from(
    payload.buffer,
    payload.byteOffset + HEADER_LEN,
    payload.byteLength - HEADER_LEN
  ).toString('utf8');
}

function recorder(calls) {
  return function (payload) { calls.push(labelOf(payload)); };
}

// ACK frames the bridge posted, read back in the test's own realm.
function acks(session) {
  return session.port.posted.map(function (buffer) {
    const dv = new session.env.realm.DataView(buffer);
    return {
      epoch: Number(dv.getBigUint64(1, true)),
      streamId: dv.getUint32(HEADER_LEN, true),
      bytes: dv.getUint32(HEADER_LEN + 4, true)
    };
  });
}

test('only the current epoch replays after registration, once and in order', function () {
  const s = setup();
  deliver(s, controlFrame(s.env, 7, 'c7a'));
  deliver(s, controlFrame(s.env, 7, 'c7b'));
  deliver(s, controlFrame(s.env, 8, 'c8a'));
  deliver(s, controlFrame(s.env, 8, 'c8b'));
  assert.equal(s.bridge.epoch(), 8);

  const calls = [];
  const callback = recorder(calls);
  s.bridge.onControl(callback);
  assert.deepEqual(calls, ['c8a', 'c8b']);

  // Registering the same callback again redelivers nothing.
  s.bridge.onControl(callback);
  assert.deepEqual(calls, ['c8a', 'c8b']);

  // A current control after registration arrives directly, once.
  deliver(s, controlFrame(s.env, 8, 'c8c'));
  assert.deepEqual(calls, ['c8a', 'c8b', 'c8c']);
});

test('a PTY-first epoch advance discards buffered controls; stale frames stay dropped', function () {
  const s = setup();
  deliver(s, controlFrame(s.env, 7, 'c7a'));
  deliver(s, ptyFrame(s.env, 8, 'x'));
  deliver(s, controlFrame(s.env, 7, 'late'));
  deliver(s, controlFrame(s.env, 8, 'c8a'));
  assert.equal(s.bridge.droppedStale(), 1);

  const calls = [];
  s.bridge.onControl(recorder(calls));
  assert.deepEqual(calls, ['c8a']);
});

test('frames from a replaced port are ignored', function () {
  const s = setup();
  const oldPort = s.port;
  const newPort = fakePort();
  handOff(s.env, newPort);
  assert.equal(oldPort.closed, true);

  // A message still delivered by the replaced port would advance the epoch
  // and buffer a control if it were honoured.
  oldPort.onmessage({ data: controlFrame(s.env, 8, 'ghost') });
  newPort.onmessage({ data: controlFrame(s.env, 8, 'live') });

  const calls = [];
  s.bridge.onControl(recorder(calls));
  assert.deepEqual(calls, ['live']);
});

test('a PTY acknowledgement delayed past an epoch advance is never posted', function () {
  const s = setup();
  s.bridge.attachTerminal('term');
  const term = FakeTerminal.instances[FakeTerminal.instances.length - 1];

  deliver(s, ptyFrame(s.env, 7, 'a'));
  const resetsBefore = term.resets;
  deliver(s, ptyFrame(s.env, 8, 'b'));
  assert.equal(term.resets, resetsBefore + 1, 'the advance to 8 resets the terminal once');

  // The epoch-7 write completes late, after the advance: no credit for it.
  term.writes[0].done();
  assert.deepEqual(acks(s), []);

  // The epoch-8 write acknowledges against epoch 8, once.
  term.writes[1].done();
  assert.deepEqual(acks(s), [{ epoch: 8, streamId: STREAM_ID, bytes: 1 }]);
});

test('same-epoch replay keeps FIFO order and never redelivers', function () {
  const s = setup();
  deliver(s, controlFrame(s.env, 8, 'one'));
  deliver(s, controlFrame(s.env, 8, 'two'));
  deliver(s, controlFrame(s.env, 8, 'three'));

  const calls = [];
  const callback = recorder(calls);
  s.bridge.onControl(callback);
  s.bridge.onControl(callback);
  assert.deepEqual(calls, ['one', 'two', 'three']);
});

test('an epoch advance during replay stops delivery of the obsolete tail', function () {
  const s = setup();
  deliver(s, controlFrame(s.env, 8, 'c8a'));
  deliver(s, controlFrame(s.env, 8, 'c8b'));

  const calls = [];
  let advanced = false;
  s.bridge.onControl(function (payload) {
    const label = labelOf(payload);
    calls.push(label);
    if (!advanced) {
      advanced = true;
      // Advance the epoch from inside the replay: c8b is now obsolete.
      deliver(s, controlFrame(s.env, 9, 'c9'));
    }
  });

  assert.deepEqual(calls, ['c8a', 'c9']);
  assert.equal(s.bridge.epoch(), 9);
});

/*
 * Mesa transport bridge. Plain IIFE loaded synchronously in <head>.
 *
 * Wire layout mirrors crates/mesa-proto/src/codec.rs exactly:
 *   byte 0        lane (0 control, 1 PTY, 2 ACK)
 *   bytes 1..9    client_epoch, little-endian u64
 *   bytes 9..17   seq, little-endian u64
 *   bytes 17..21  stream_id, little-endian u32
 *   bytes 21..    PTY bytes / ACK byte count (u32 LE for ACK)
 */
(function () {
  'use strict';

  var HEADER_LEN = 17;
  var PTY_OFFSET = 21;
  var ACK_LEN = 25;
  var LANE_CONTROL = 0;
  var LANE_PTY = 1;
  var LANE_ACK = 2;

  var state = {
    port: null,
    epoch: 0,
    seq: 1,
    onControl: null,
    onTermInput: null,
    onTermResize: null,
    controlQueue: [],
    ptyQueue: [],
    term: null,
    fitAddon: null,
    webgl: null,
    resizeObserver: null,
    droppedStale: 0,
    frames: 0,
    ptyBytes: 0,
    fps: 0,
    msgPerSec: 0,
    ptyBytesPerSec: 0,
    pinned: {}
  };

  var framesAtSample = 0;
  var ptyBytesAtSample = 0;
  var rafCount = 0;
  var sampleAt = 0;

  /* ---- transport ------------------------------------------------------- */

  function bindPort(port) {
    if (state.port && state.port !== port) {
      try { state.port.close(); } catch (ignored) { /* already dead */ }
    }
    state.port = port;
    port.onmessage = function (event) { onFrame(event.data); };
  }

  window.addEventListener('message', function (event) {
    if (event.data === 'mesa-port' && event.ports && event.ports[0]) {
      bindPort(event.ports[0]);
    }
  });

  function onFrame(data) {
    if (!(data instanceof ArrayBuffer) || data.byteLength < HEADER_LEN) {
      return;
    }
    var dv = new DataView(data);
    var epoch = Number(dv.getBigUint64(1, true));
    if (epoch < state.epoch) {
      state.droppedStale += 1;
      return;
    }
    if (epoch > state.epoch) {
      state.epoch = epoch;
      // A new client epoch invalidates any replay buffered for the old one.
      state.ptyQueue.length = 0;
      if (state.term) {
        try {
          state.term.reset();
          state.term.scrollToBottom();
        } catch (ignored) { /* not open yet */ }
      }
    }
    state.frames += 1;
    var lane = dv.getUint8(0);
    if (lane === LANE_PTY) {
      onPty(data, dv, epoch);
    } else if (lane === LANE_CONTROL) {
      var payload = new Uint8Array(data);
      if (state.onControl) {
        state.onControl(payload);
      } else {
        state.controlQueue.push(payload);
      }
    }
  }

  function onPty(data, dv, epochAtWrite) {
    if (data.byteLength < PTY_OFFSET) {
      return;
    }
    var streamId = dv.getUint32(HEADER_LEN, true);
    var bytes = new Uint8Array(data, PTY_OFFSET);
    state.ptyBytes += bytes.length;
    if (state.term) {
      writeTerm(streamId, bytes, epochAtWrite);
    } else {
      // Renderer recovery can replay PTY bytes before TerminalView mounts.
      // Hold them until attachTerminal instead of dropping/ACKing them early.
      state.ptyQueue.push({ streamId: streamId, bytes: bytes, epoch: state.epoch });
      if (state.ptyQueue.length > 256) {
        var dropped = state.ptyQueue.shift();
        sendAck(dropped.streamId, dropped.bytes.length, dropped.epoch);
      }
    }
  }

  function writeTerm(streamId, bytes, epochAtWrite) {
    state.term.write(bytes, function () {
      sendAck(streamId, bytes.length, epochAtWrite);
    });
  }

  function flushPtyQueue() {
    var queued = state.ptyQueue;
    state.ptyQueue = [];
    for (var i = 0; i < queued.length; i++) {
      var chunk = queued[i];
      // ACK against the current epoch: the daemon re-arms credits on reattach.
      writeTerm(chunk.streamId, chunk.bytes, state.epoch);
    }
  }

  function sendAck(streamId, byteCount, epochAtWrite) {
    if (!state.port || state.epoch !== epochAtWrite) {
      return;
    }
    var buf = new ArrayBuffer(ACK_LEN);
    var dv = new DataView(buf);
    dv.setUint8(0, LANE_ACK);
    dv.setBigUint64(1, BigInt(epochAtWrite), true);
    dv.setBigUint64(9, BigInt(state.seq++), true);
    dv.setUint32(17, streamId >>> 0, true);
    dv.setUint32(21, byteCount >>> 0, true);
    state.port.postMessage(buf);
  }

  /* The Uint8Array points into WASM memory; copy before transferring. */
  function send(u8) {
    if (!state.port) {
      return;
    }
    state.port.postMessage(u8.slice().buffer);
  }

  function registerControl(callback) {
    state.onControl = callback;
    var queued = state.controlQueue;
    state.controlQueue = [];
    for (var i = 0; i < queued.length; i++) {
      callback(queued[i]);
    }
  }

  /* ---- terminal (lives entirely outside the Dioxus VDOM) --------------- */

  function attachTerminal(id) {
    if (state.term) {
      return;
    }
    var host = document.getElementById(id);
    if (!host) {
      return;
    }
    var term = new Terminal({
      scrollback: 5000,
      fontSize: 12,
      fontFamily: 'ui-monospace, Menlo, monospace',
      theme: {
        background: '#FFFFFF',
        foreground: '#1F1E1D',
        cursor: '#1F1E1D'
      }
    });
    state.term = term;
    state.term.onData(function (s) {
      if (state.onTermInput) state.onTermInput(new TextEncoder().encode(s));
    });
    state.term.onResize(function (sz) {
      if (state.onTermResize) state.onTermResize(sz.cols, sz.rows);
    });
    state.fitAddon = new FitAddon.FitAddon();
    term.loadAddon(state.fitAddon);
    term.open(host);
    try {
      state.webgl = new WebglAddon.WebglAddon();
      state.webgl.onContextLoss(function () {
        try { state.webgl.dispose(); } catch (ignored) { /* disposed */ }
        state.webgl = null;
      });
      term.loadAddon(state.webgl);
    } catch (ignored) {
      state.webgl = null;
    }
    if (typeof ResizeObserver !== 'undefined' && !state.resizeObserver) {
      state.resizeObserver = new ResizeObserver(function () {
        fitTerminal();
      });
      state.resizeObserver.observe(host);
    }
    fitTerminal();
    flushPtyQueue();
  }

  function isTermAtBottom() {
    if (!state.term || !state.term.buffer || !state.term.buffer.active) {
      return true;
    }
    var active = state.term.buffer.active;
    return active.viewportY >= active.baseY;
  }

  function fitTerminal() {
    if (!state.term || !state.fitAddon) {
      return;
    }
    var wasAtBottom = isTermAtBottom();
    try {
      state.fitAddon.fit();
      if (wasAtBottom) {
        state.term.scrollToBottom();
      }
    } catch (ignored) { /* host hidden */ }
  }

  function resetTerminal() {
    state.ptyQueue.length = 0;
    if (!state.term) {
      return;
    }
    try {
      state.term.reset();
      state.term.scrollToBottom();
    } catch (ignored) { /* not open yet */ }
    if (state.fitAddon) {
      try {
        state.fitAddon.fit();
        state.term.scrollToBottom();
      } catch (ignored) { /* host hidden */ }
    }
  }

  function scheduleFit() {
    fitTerminal();
    window.requestAnimationFrame(fitTerminal);
  }

  // Device rotation changes the WebView viewport but not xterm's own layout;
  // refitting emits PtyResize -> TIOCSWINSZ -> SIGWINCH to the shell while
  // preserving bottom-stick scrolling when the user was at the bottom.
  window.addEventListener('resize', scheduleFit);
  window.addEventListener('orientationchange', scheduleFit);
  if (window.visualViewport) {
    window.visualViewport.addEventListener('resize', scheduleFit);
  }

  /* ---- insets and chat scroll pinning ---------------------------------- */

  function stickChatBottom(id) {
    var el = document.getElementById(id);
    if (!el) {
      return;
    }
    if (!el.dataset.mesaTracked) {
      el.dataset.mesaTracked = '1';
      el.addEventListener('scroll', function () { stickChatBottom(id); });
    }
    state.pinned[id] = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
  }

  function repinChat() {
    var el = document.getElementById('chat-viewport');
    if (el && state.pinned['chat-viewport']) {
      el.scrollTop = el.scrollHeight;
    }
  }

  /* ---- view preference (survives a renderer crash/reload) -------------- */

  function loadPref(key) {
    try {
      return window.localStorage.getItem(key);
    } catch (ignored) {
      return null;
    }
  }

  function savePref(key, value) {
    try {
      window.localStorage.setItem(key, value);
    } catch (ignored) { /* storage unavailable: preference is best-effort */ }
  }

  function setInsets(sat, sab, ime, phase) {
    var root = document.documentElement;
    root.style.setProperty('--sat', sat + 'px');
    root.style.setProperty('--sab', sab + 'px');
    if (phase === 'bars') {
      // System bars changed mid-IME-animation: never touch --ime here.
      return;
    }
    if (phase === 'progress') {
      root.style.setProperty('--ime', ime + 'px');
    } else {
      root.style.setProperty('--ime', ime + 'px');
      root.style.setProperty('--ime-committed', ime + 'px');
      repinChat();
    }
  }

  /* ---- frame-rate and throughput sampling ------------------------------ */

  function sampleFrame(now) {
    rafCount += 1;
    if (now - sampleAt >= 1000) {
      var seconds = (now - sampleAt) / 1000;
      state.fps = rafCount / seconds;
      state.msgPerSec = (state.frames - framesAtSample) / seconds;
      state.ptyBytesPerSec = (state.ptyBytes - ptyBytesAtSample) / seconds;
      framesAtSample = state.frames;
      ptyBytesAtSample = state.ptyBytes;
      rafCount = 0;
      sampleAt = now;
    }
    window.requestAnimationFrame(sampleFrame);
  }

  window.requestAnimationFrame(function (now) {
    sampleAt = now;
    window.requestAnimationFrame(sampleFrame);
  });

  /* ---- public API (called from wasm-bindgen and Kotlin) ---------------- */

  window.mesaBridge = {
    send: send,
    onControl: registerControl,
    epoch: function () { return state.epoch; },
    nextSeq: function () { return state.seq++; },
    attachTerminal: attachTerminal,
    fitTerminal: fitTerminal,
    resetTerminal: resetTerminal,
    stickChatBottom: stickChatBottom,
    setInsets: setInsets,
    loadPref: loadPref,
    savePref: savePref,
    fps: function () { return state.fps; },
    msgPerSec: function () { return state.msgPerSec; },
    ptyBytesPerSec: function () { return state.ptyBytesPerSec; },
    droppedStale: function () { return state.droppedStale; },
    onTermInput: function (cb) { state.onTermInput = cb; },
    onTermResize: function (cb) { state.onTermResize = cb; },
    termCols: function () { return state.term ? state.term.cols : 80; },
    termRows: function () { return state.term ? state.term.rows : 24; }
  };
}());

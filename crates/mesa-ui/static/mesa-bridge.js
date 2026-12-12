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

  var KEY_ESC = String.fromCharCode(27);
  var KEY_TAB = String.fromCharCode(9);
  var KEY_NUL = String.fromCharCode(0);
  // Control punctuation in char-code form so this file stays free of escapes.
  var CTRL_PUNCT = String.fromCharCode(64, 91, 92, 93, 94, 95);
  var CHAT_SCROLLERS = ['chat-scroller', 'stress-scroller', 'chat-viewport'];

  var state = {
    port: null,
    epoch: 0,
    seq: 1,
    onControl: null,
    onTermInput: null,
    onTermResize: null,
    onDockGesture: null,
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
    pinned: {},
    ctrlArmed: false,
    imeAnimating: false,
    appearance: 'dark'
  };

  var framesAtSample = 0;
  var ptyBytesAtSample = 0;
  var rafCount = 0;
  var sampleAt = 0;

  /* ---- frame-pacing perf capture (Full Device Self-Test) --------------- */
  // Armed by the daemon's FramePacingProbe(Begin) for exactly one flood
  // window; samples are raw microsecond durations read back by Rust.
  var PERF_CAP = 4096;
  var perf = { armed: false, handler: [], commit: [], raf: [], commitAt: 0, lastRaf: 0 };
  var framePromise = null;
  var frameTimer = null;

  function perfPush(list, ms) {
    if (list.length < PERF_CAP) {
      list.push(Math.round(ms * 1000));
    }
  }

  function commitBegin() {
    perf.commitAt = performance.now();
  }

  function commitEnd() {
    if (perf.commitAt > 0) {
      if (perf.armed) {
        perfPush(perf.commit, performance.now() - perf.commitAt);
      }
      perf.commitAt = 0;
    }
  }

  function perfBegin() {
    perf.handler.length = 0;
    perf.commit.length = 0;
    perf.raf.length = 0;
    perf.commitAt = 0;
    perf.lastRaf = 0;
    perf.armed = true;
  }

  function perfTake(kind) {
    return new Uint32Array(perf[kind] || []);
  }

  function perfEnd() {
    perf.armed = false;
  }

  // One shared promise resolving on the next animation frame, or after
  // 250ms when the document is hidden and rAF is paused (the Rust drain
  // loop must keep running either way).
  function nextFrame() {
    if (framePromise) {
      return framePromise;
    }
    framePromise = new Promise(function (resolve) {
      var done = false;
      function finish() {
        if (done) {
          return;
        }
        done = true;
        framePromise = null;
        if (frameTimer) {
          window.clearTimeout(frameTimer);
          frameTimer = null;
        }
        resolve();
      }
      window.requestAnimationFrame(finish);
      frameTimer = window.setTimeout(finish, 250);
    });
    return framePromise;
  }

  /* ---- appearance ------------------------------------------------------ */
  // Runs synchronously while <head> is parsed, so frame 0 is already dark (or
  // light, once chosen) and the WebView never flashes the wrong palette.
  var APPEARANCE_KEY = 'mesa.appearance';
  var appearanceMedia = window.matchMedia
    ? window.matchMedia('(prefers-color-scheme: light)') : null;

  function readAppearance() {
    try {
      var value = window.localStorage.getItem(APPEARANCE_KEY);
      if (value === 'light' || value === 'system' || value === 'dark') {
        return value;
      }
    } catch (ignored) { /* storage can be unavailable */ }
    return 'dark';
  }

  function resolvedTheme(mode) {
    if (mode === 'system') {
      return appearanceMedia && appearanceMedia.matches ? 'light' : 'dark';
    }
    return mode === 'light' ? 'light' : 'dark';
  }

  function applyAppearance(mode) {
    var next = mode === 'light' || mode === 'system' ? mode : 'dark';
    state.appearance = next;
    document.documentElement.dataset.theme = resolvedTheme(next);
    document.documentElement.dataset.appearance = next;
  }

  function setAppearance(mode) {
    applyAppearance(mode);
    try {
      window.localStorage.setItem(APPEARANCE_KEY, state.appearance);
    } catch (ignored) { /* storage can be unavailable */ }
  }

  applyAppearance(readAppearance());

  if (appearanceMedia && appearanceMedia.addEventListener) {
    appearanceMedia.addEventListener('change', function () {
      if (state.appearance === 'system') applyAppearance('system');
    });
  }

  /* ---- horizontal code-block touch scrolling -------------------------- */
  // Android WebView and the drawer edge-swipe handler both watch touchmove at
  // document level. Claim horizontal gestures that begin inside a scrollable
  // <pre> during the capture phase, without preventDefault: native scrolling
  // and vertical panning still work, and no other handler sees the gesture.
  var codeSwipe = { pre: null, x: 0, y: 0 };

  document.addEventListener('touchstart', function (event) {
    codeSwipe.pre = null;
    if (!event.touches || event.touches.length !== 1) return;
    var target = event.target && event.target.closest
      ? event.target.closest('pre') : null;
    if (!target) return;
    codeSwipe.pre = target;
    codeSwipe.x = event.touches[0].clientX;
    codeSwipe.y = event.touches[0].clientY;
  }, { capture: true, passive: true });

  document.addEventListener('touchmove', function (event) {
    if (!codeSwipe.pre || !event.touches || event.touches.length !== 1) return;
    var dx = event.touches[0].clientX - codeSwipe.x;
    var dy = event.touches[0].clientY - codeSwipe.y;
    if (Math.abs(dx) <= Math.abs(dy)) return;
    var pre = codeSwipe.pre;
    var max = pre.scrollWidth - pre.clientWidth;
    if (max <= 0) return;
    if ((dx < 0 && pre.scrollLeft >= max - 1) ||
        (dx > 0 && pre.scrollLeft <= 0)) return;
    event.stopPropagation();
  }, { capture: true, passive: false });

  function clearCodeSwipe() { codeSwipe.pre = null; }
  document.addEventListener('touchend', clearCodeSwipe,
    { capture: true, passive: true });
  document.addEventListener('touchcancel', clearCodeSwipe,
    { capture: true, passive: true });

  /* ---- transport ------------------------------------------------------- */

  function bindPort(port) {
    if (state.port && state.port !== port) {
      try { state.port.close(); } catch (ignored) { /* already dead */ }
    }
    state.port = port;
    port.onmessage = function (event) {
      var t0 = perf.armed ? performance.now() : 0;
      onFrame(event.data);
      if (perf.armed) {
        perfPush(perf.handler, performance.now() - t0);
      }
    };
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
      fontSize: 13,
      fontFamily: 'ui-monospace, Menlo, monospace',
      theme: {
        background: '#0D0F10',
        foreground: '#E6E8EA',
        cursor: '#22C55E',
        selection: 'rgba(34,197,94,0.30)'
      }
    });
    state.term = term;
    state.term.onData(function (s) {
      var mapped = ctrlMapped(s);
      if (mapped !== null) {
        s = mapped;
        disarmCtrl();
      }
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
    // During an IME transition the WebView resizes every frame; fitting there
    // would emit a TIOCSWINSZ storm. The 'end' phase fits exactly once.
    if (state.imeAnimating || !state.term || !state.fitAddon) {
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

  /* ---- mobile accessory keys (Ctrl + arrow keys) ----------------------- */

  function ctrlMapped(s) {
    if (!state.ctrlArmed || typeof s !== 'string' || s.length !== 1) {
      return null;
    }
    var code = s.charCodeAt(0);
    var isLetter = (code >= 65 && code <= 90) || (code >= 97 && code <= 122);
    if (isLetter || CTRL_PUNCT.indexOf(s) >= 0) {
      return String.fromCharCode(code & 31);
    }
    if (s === ' ') {
      return KEY_NUL;
    }
    return null;
  }

  function disarmCtrl() {
    state.ctrlArmed = false;
    var key = document.getElementById('key-ctrl');
    if (key) key.classList.remove('armed');
  }

  function termKey(name) {
    var data = '';
    var modes = state.term && state.term.modes;
    var appCursor = !!(modes && modes.applicationCursorKeysMode);
    if (name === 'esc') {
      data = KEY_ESC;
    } else if (name === 'tab') {
      data = KEY_TAB;
    } else if (name === 'up') {
      data = appCursor ? KEY_ESC + 'OA' : KEY_ESC + '[A';
    } else if (name === 'down') {
      data = appCursor ? KEY_ESC + 'OB' : KEY_ESC + '[B';
    } else if (name === 'left') {
      data = appCursor ? KEY_ESC + 'OD' : KEY_ESC + '[D';
    } else if (name === 'right') {
      data = appCursor ? KEY_ESC + 'OC' : KEY_ESC + '[C';
    }
    if (data && state.onTermInput) {
      state.onTermInput(new TextEncoder().encode(data));
    }
    disarmCtrl();
  }

  function toggleCtrl() {
    state.ctrlArmed = !state.ctrlArmed;
    var key = document.getElementById('key-ctrl');
    if (key) {
      if (state.ctrlArmed) key.classList.add('armed');
      else key.classList.remove('armed');
    }
    return state.ctrlArmed;
  }

  function focusTerminal() {
    if (state.term) {
      try { state.term.focus(); } catch (ignored) { /* not open yet */ }
    }
  }

  /* ---- clipboard and fenced-code copy button --------------------------- */

  function legacyCopy(text) {
    var area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.top = '-1000px';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    if (area.setSelectionRange) area.setSelectionRange(0, area.value.length);
    try { document.execCommand('copy'); } catch (ignored) { /* best effort */ }
    document.body.removeChild(area);
  }

  function copyText(text) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      try {
        navigator.clipboard.writeText(text).catch(function () { legacyCopy(text); });
        return;
      } catch (ignored) { /* fall through to the textarea fallback */ }
    }
    legacyCopy(text);
  }

  document.addEventListener('click', function (event) {
    var target = event.target;
    var button = target && target.closest ? target.closest('.code-copy') : null;
    if (!button) return;
    event.preventDefault();
    var block = button.closest('.code-block');
    var code = block ? block.querySelector('pre code') : null;
    copyText(code ? code.textContent : '');
    var original = button.textContent;
    button.textContent = 'Copied';
    window.setTimeout(function () { button.textContent = original; }, 1200);
  });

  // Prevent mousedown from stealing xterm/IME focus on the accessory key bar
  // and on any element explicitly marked no-blur.
  document.addEventListener('mousedown', function (event) {
    var target = event.target;
    if (target && target.closest && target.closest('.keybar, .no-blur')) {
      event.preventDefault();
    }
  }, true);

  /* ---- chat scroll pinning --------------------------------------------- */

  function installChatScroll(id) {
    var el = document.getElementById(id);
    if (!el) return null;
    if (state.pinned[id] === undefined) state.pinned[id] = true;
    if (!el.dataset.mesaScrollTracked) {
      el.dataset.mesaScrollTracked = '1';
      el.addEventListener('scroll', function () {
        state.pinned[id] = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
        if (el.parentElement) {
          el.parentElement.dataset.scrolledUp = state.pinned[id] ? '0' : '1';
        }
      });
    }
    return el;
  }

  // Scroll pinning is deferred to one rAF pass: reading scrollHeight
  // synchronously right after a DOM mutation forces a layout in the
  // middle of the commit. Listener setup stays synchronous.
  var pinQueue = {};
  var pinScheduled = false;

  function flushPins() {
    pinScheduled = false;
    for (var id in pinQueue) {
      if (!Object.prototype.hasOwnProperty.call(pinQueue, id)) {
        continue;
      }
      var el = document.getElementById(id);
      if (el && state.pinned[id] !== false) {
        el.scrollTop = el.scrollHeight;
      }
    }
    pinQueue = {};
  }

  function chatAfterRender(id) {
    installChatScroll(id);
    pinQueue[id] = true;
    if (!pinScheduled) {
      pinScheduled = true;
      window.requestAnimationFrame(flushPins);
    }
  }

  function scrollChatToBottom(id) {
    var el = installChatScroll(id);
    state.pinned[id] = true;
    if (!el) return;
    if (el.parentElement) el.parentElement.dataset.scrolledUp = '0';
    el.scrollTop = el.scrollHeight;
  }

  function scrollToMessage(id) {
    var el = document.getElementById(id);
    if (!el) return false;
    if (state.pinned[CHAT_SCROLLERS[0]] !== undefined) {
      state.pinned[CHAT_SCROLLERS[0]] = false;
    }
    el.scrollIntoView({ block: 'center' });
    return true;
  }

  function repinChat() {
    var ids = CHAT_SCROLLERS.slice();
    for (var key in state.pinned) {
      if (Object.prototype.hasOwnProperty.call(state.pinned, key) && ids.indexOf(key) < 0) {
        ids.push(key);
      }
    }
    for (var i = 0; i < ids.length; i++) {
      if (state.pinned[ids[i]] === false) continue;
      var el = document.getElementById(ids[i]);
      if (el) el.scrollTop = el.scrollHeight;
    }
  }

  function autosizeTextarea(id) {
    var el = document.getElementById(id);
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = Math.min(el.scrollHeight, 160) + 'px';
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
      state.imeAnimating = true;
      root.style.setProperty('--ime', ime + 'px');
      repinChat();
      return;
    }
    state.imeAnimating = false;
    root.style.setProperty('--ime', ime + 'px');
    root.style.setProperty('--ime-committed', ime + 'px');
    repinChat();
    scheduleFit();
  }

  /* ---- frame-rate and throughput sampling ------------------------------ */

  function sampleFrame(now) {
    if (perf.armed && perf.lastRaf > 0) {
      perfPush(perf.raf, now - perf.lastRaf);
    }
    perf.lastRaf = now;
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


  /* ---- Phase 5 gesture suite (s2 chrome): all 1:1 pointer-tracked on
     transform/opacity only. Rust owns every state decision; this layer
     only detects gestures and commits via hidden Rust-rendered buttons.
     (a) left-edge drag pulls the drawer, scrim opacity tracks progress.
     (b) horizontal swipe pages tabs, yielding inside native scrollers.
     (c) sheet-handle drag dismisses past 30% or on flick > 0.5 px/ms.
     (d) right swipe inside [data-swipe-back] clicks [data-back].
     Dock long-press / scrub detection lives here too (report to Rust). */

  var reducedMotion = window.matchMedia &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  function gestureEl(selector) {
    return document.querySelector(selector);
  }

  function clickHidden(selector) {
    var el = gestureEl(selector);
    if (el) el.click();
  }

  function velocity(samples, now) {
    if (samples.length < 2) return 0;
    var last = samples[samples.length - 1];
    var first = samples[0];
    for (var i = samples.length - 1; i >= 0; i--) {
      if (now - samples[i].t >= 30) { first = samples[i]; break; }
    }
    var dt = last.t - first.t;
    if (dt <= 0) return 0;
    return (last.v - first.v) / dt; /* px per ms */
  }

  var activeGesture = null;
  var gestureRaf = 0;
  var gesturePending = null;

  function scheduleGestureFrame() {
    if (gestureRaf) return;
    gestureRaf = window.requestAnimationFrame(function () {
      gestureRaf = 0;
      if (!gesturePending || !activeGesture) return;
      var g = activeGesture;
      var p = gesturePending;
      gesturePending = null;
      if (g.kind === 'drawer') {
        var w = g.width || window.innerWidth;
        var prog = Math.max(0, Math.min(1, p.x / w));
        if (g.panel) g.panel.style.transform = 'translate3d(' + (p.x - w) + 'px,0,0)';
        if (g.scrim) g.scrim.style.opacity = String(0.55 * prog);
      } else if (g.kind === 'sheet') {
        var dy = Math.max(0, p.y - g.startY);
        if (g.sheet) g.sheet.style.transform = 'translate3d(0,' + dy + 'px,0)';
      } else if (g.kind === 'dock') {
        /* Scrub position is a Rust-owned label; JS only reports x. */
      }
    });
  }

  function startDrawerGesture(x, y, target) {
    var panel = document.querySelector('.drawer-panel');
    var scrim = document.querySelector('[data-drawer-scrim]');
    return {
      kind: 'drawer', startX: x, startY: y,
      width: panel ? panel.offsetWidth : Math.round(window.innerWidth * 0.84),
      panel: panel, scrim: scrim, samples: [{ v: x, t: performance.now() }], locked: false
    };
  }

  function startSheetGesture(sheet, x, y) {
    return {
      kind: 'sheet', startX: x, startY: y, sheet: sheet,
      height: sheet.offsetHeight || window.innerHeight,
      samples: [{ v: y, t: performance.now() }], locked: false
    };
  }

  function closestYield(target, selector) {
    var el = target;
    while (el && el !== document.documentElement) {
      if (el.matches && el.matches(selector)) return true;
      el = el.parentElement;
    }
    return false;
  }

  var YIELD_SELECTOR = 'pre, code, .diff-scroll, .xterm, .hscroll, ' +
    'input[type="range"], [data-no-swipe], textarea, input, select';

  function onGesturePointerDown(event) {
    if (event.pointerType && event.pointerType === 'mouse' && event.button !== 0) return;
    var target = event.target;
    var x = event.clientX;
    var y = event.clientY;
    /* Dock: long-press / scrub detection reported to Rust. */
    var dockBtn = closestYield(target, '[data-dock] [data-tab]');
    if (dockBtn) {
      var tab = dockBtn.getAttribute('data-tab');
      var pressTimer = window.setTimeout(function () {
        if (state.onDockGesture) {
          state.onDockGesture({ kind: 'longpress', tab: tab, x: x });
        }
      }, 420);
      activeGesture = {
        kind: 'dock', startX: x, startY: y, tab: tab, timer: pressTimer,
        samples: [{ v: x, t: performance.now() }]
      };
      return;
    }
    /* (c) Sheet handle / top bar drag. */
    var handle = closestYield(target, '[data-sheet-handle]');
    var sheet = handle ? handle.closest('.sheet') : null;
    if (handle && sheet) {
      activeGesture = startSheetGesture(sheet, x, y);
      return;
    }
    /* (a) Left-edge drawer pull (< 28px). */
    if (x < 28 && !document.querySelector('.drawer-panel')) {
      activeGesture = startDrawerGesture(x, y, target);
      return;
    }
    activeGesture = {
      kind: 'page', startX: x, startY: y, target: target,
      samples: [{ v: x, t: performance.now() }], locked: false,
      yielded: closestYield(target, YIELD_SELECTOR)
    };
  }

  function onGesturePointerMove(event) {
    if (!activeGesture) return;
    var g = activeGesture;
    var x = event.clientX;
    var y = event.clientY;
    var now = performance.now();
    if (g.kind === 'dock') {
      g.samples.push({ v: x, t: now });
      if (g.samples.length > 12) g.samples.shift();
      if (state.onDockGesture) {
        state.onDockGesture({ kind: 'scrub', tab: g.tab, x: x });
      }
      scheduleGestureFrame();
      gesturePending = { x: x, y: y };
      return;
    }
    if (g.kind === 'page' && g.yielded) return;
    if (!g.locked) {
      var dx = x - g.startX;
      var dy = y - g.startY;
      if (Math.abs(dx) < 10 && Math.abs(dy) < 10) return;
      /* Vertical intent dominates: yield the swipe (native scroll). */
      if (g.kind === 'page' && Math.abs(dy) > Math.abs(dx)) {
        g.yielded = true;
        return;
      }
      if (g.kind === 'drawer' && dx < 0) return; /* drawer opens rightwards */
      if (g.kind === 'sheet' && dy < 0) return; /* sheets dismiss downwards */
      g.locked = true;
    }
    var axis = (g.kind === 'sheet') ? y : x;
    g.samples.push({ v: axis, t: now });
    if (g.samples.length > 12) g.samples.shift();
    gesturePending = { x: x, y: y };
    scheduleGestureFrame();
  }

  function endGestureVelocity(g) {
    var axisSamples = g.samples;
    var last = axisSamples[axisSamples.length - 1];
    var first = axisSamples[0];
    for (var i = axisSamples.length - 1; i >= 0; i--) {
      if (last.t - axisSamples[i].t >= 40) { first = axisSamples[i]; break; }
    }
    var dt = last.t - first.t;
    return dt > 0 ? (last.v - first.v) / dt : 0;
  }

  function finishGesture(event) {
    if (!activeGesture) return;
    var g = activeGesture;
    activeGesture = null;
    var xEnded = event.clientX;
    if (g.kind === 'dock') {
      if (g.timer) window.clearTimeout(g.timer);
      if (state.onDockGesture) {
        state.onDockGesture({ kind: 'release', tab: g.tab, x: xEnded });
      }
      return;
    }
    var vel = endGestureVelocity(g);
    if (g.kind === 'drawer') {
      var progress = (xEnded - g.startX) / (g.width || 1);
      var commit = progress > 0.28 || vel > 0.45;
      if (g.panel) g.panel.style.transform = '';
      if (g.scrim) g.scrim.style.opacity = '';
      if (commit) clickHidden('[data-open-drawer]');
      return;
    }
    if (g.kind === 'sheet') {
      var dy = Math.max(0, (event.clientY || g.startY) - g.startY);
      var past = dy > g.height * 0.3 || Math.abs(vel) > 0.5;
      if (g.sheet) g.sheet.style.transform = '';
      if (past) {
        var close = g.sheet.querySelector('[data-sheet-close]');
        if (close) close.click();
      }
      return;
    }
    if (g.kind === 'page' && !g.yielded && g.locked) {
      var dx = xEnded - g.startX;
      /* (d) Right swipe inside a swipe-back container. */
      if (dx > 60) {
        var backHost = closestYield(g.target, '[data-swipe-back]');
        if (backHost) {
          var back = backHost.querySelector('[data-back]');
          if (back) { back.click(); return; }
        }
      }
      /* (b) Page between tabs. */
      if (dx < -60) clickHidden('[data-tab-next]');
      else if (dx > 60) clickHidden('[data-tab-prev]');
    }
  }

  function installGestures() {
    document.addEventListener('pointerdown', onGesturePointerDown, { passive: true });
    document.addEventListener('pointermove', onGesturePointerMove, { passive: true });
    document.addEventListener('pointerup', finishGesture, { passive: true });
    document.addEventListener('pointercancel', finishGesture, { passive: true });
  }
  if (reducedMotion) {
    /* Still functional, just without animated tracking below (CSS handles). */
  }
  installGestures();

  /* ---- public API (called from wasm-bindgen and Kotlin) ---------------- */

  // Android Back callback asks Dioxus to close the topmost sheet first.
  // Rust installs `onMesaBack`; the return value is a plain boolean string.
  window.mesaBack = function () {
    return typeof window.onMesaBack === 'function' && window.onMesaBack()
      ? 'true'
      : 'false';
  };

  window.mesaBridge = {
    send: send,
    onControl: registerControl,
    epoch: function () { return state.epoch; },
    nextSeq: function () { return state.seq++; },
    attachTerminal: attachTerminal,
    fitTerminal: fitTerminal,
    resetTerminal: resetTerminal,
    chatAfterRender: chatAfterRender,
    scrollChatToBottom: scrollChatToBottom,
    scrollToMessage: scrollToMessage,
    copyText: copyText,
    termKey: termKey,
    toggleCtrl: toggleCtrl,
    focusTerminal: focusTerminal,
    autosizeTextarea: autosizeTextarea,
    setInsets: setInsets,
    loadPref: loadPref,
    savePref: savePref,
    setAppearance: setAppearance,
    fps: function () { return state.fps; },
    msgPerSec: function () { return state.msgPerSec; },
    ptyBytesPerSec: function () { return state.ptyBytesPerSec; },
    droppedStale: function () { return state.droppedStale; },
    onTermInput: function (cb) { state.onTermInput = cb; },
    onTermResize: function (cb) { state.onTermResize = cb; },
    onDockGesture: function (cb) { state.onDockGesture = cb; },
    nextFrame: nextFrame,
    commitBegin: commitBegin,
    commitEnd: commitEnd,
    perfBegin: perfBegin,
    perfTake: perfTake,
    perfEnd: perfEnd,
    termCols: function () { return state.term ? state.term.cols : 80; },
    termRows: function () { return state.term ? state.term.rows : 24; }
  };
}());

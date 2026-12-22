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
    demandSampling();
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
  // Runs synchronously while <head> is parsed, so frame 0 is already Paper (or
  // Ink, once chosen) and the WebView never flashes the wrong palette.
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
    return 'light';
  }

  function resolvedTheme(mode) {
    if (mode === 'system') {
      return appearanceMedia && appearanceMedia.matches ? 'light' : 'dark';
    }
    return mode === 'dark' ? 'dark' : 'light';
  }

  function applyAppearance(mode) {
    var next = mode === 'dark' || mode === 'system' ? mode : 'light';
    state.appearance = next;
    document.documentElement.dataset.theme = resolvedTheme(next);
    document.documentElement.dataset.appearance = next;
    refreshTermTheme();
  }

  function setAppearance(mode) {
    applyAppearance(mode);
    try {
      window.localStorage.setItem(APPEARANCE_KEY, state.appearance);
    } catch (ignored) { /* storage can be unavailable */ }
  }

  applyAppearance(readAppearance());

  // Mesa's own "Reduce motion" switch. The phone's reduced-motion request is
  // deliberately ignored: Paper motion is part of the app's look.
  function applyMotion(mode) {
    document.documentElement.dataset.motion = mode === 'reduced' ? 'reduced' : 'full';
  }

  function setMotion(mode) {
    applyMotion(mode);
    try {
      window.localStorage.setItem('mesa.motion', mode === 'reduced' ? 'reduced' : 'full');
    } catch (ignored) { /* storage can be unavailable */ }
  }

  (function initMotion() {
    var stored = 'full';
    try { stored = window.localStorage.getItem('mesa.motion') || 'full'; } catch (ignored) { /* none */ }
    applyMotion(stored);
  }());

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
      ? event.target.closest('pre, .table-wrap, .code-view') : null;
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
  }, { capture: true, passive: true });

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
    // Never roll the epoch backwards: older frames are dropped, a fresh
    // higher epoch is accepted below.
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
    var acked = false;
    function ack() {
      if (acked) return;
      acked = true;
      sendAck(streamId, bytes.length, epochAtWrite);
    }
    state.term.write(bytes, ack);
    // While backgrounded xterm's render-paced write callback can be delayed
    // for a long time; return credit now so the daemon is never starved.
    if (document.hidden) {
      ack();
    }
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
    postSafe(buf);
  }

  // A closed or replaced port throws on postMessage; never let that escape
  // into the xterm write callback or the Rust sender.
  function postSafe(buffer) {
    var port = state.port;
    if (!port) {
      return false;
    }
    try {
      port.postMessage(buffer);
      return true;
    } catch (ignored) {
      if (state.port === port) {
        state.port = null;
      }
      return false;
    }
  }

  /* The Uint8Array points into WASM memory; copy before transferring. */
  function send(u8) {
    if (!state.port) {
      return;
    }
    postSafe(u8.slice().buffer);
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
      theme: termTheme()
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

  /* ---- clipboard, isolated selection and fenced-code copy button ------- */

  /* clipboard:begin */
  // Last-resort copy through a hidden read-only textarea. Returns whether
  // the browser reported success, and puts focus back where it was so a
  // copy never closes the keyboard or moves the caret of the composer.
  function legacyCopy(text) {
    var previous = document.activeElement;
    var area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.setAttribute('aria-hidden', 'true');
    area.style.position = 'fixed';
    area.style.top = '-1000px';
    area.style.opacity = '0';
    document.body.appendChild(area);
    var ok = false;
    try {
      area.select();
      if (area.setSelectionRange) area.setSelectionRange(0, area.value.length);
      ok = document.execCommand('copy') === true;
    } catch (ignored) {
      ok = false;
    }
    document.body.removeChild(area);
    if (previous && previous !== document.body && previous.focus) {
      try { previous.focus({ preventScroll: true }); } catch (ignored) { /* best effort */ }
    }
    return ok;
  }

  // One clipboard write per call. Resolves to true only when the text really
  // reached the clipboard; permission denial, rejection and a failed
  // fallback all resolve to false. Never throws and never copies anything
  // but the text it was given.
  function copyText(text) {
    var value = typeof text === 'string' ? text : '';
    return new Promise(function (resolve) {
      if (value.length === 0) {
        resolve(false);
        return;
      }
      if (navigator.clipboard && navigator.clipboard.writeText) {
        try {
          navigator.clipboard.writeText(value).then(
            function () { resolve(true); },
            function () { resolve(legacyCopy(value)); }
          );
          return;
        } catch (ignored) { /* fall through to the textarea fallback */ }
      }
      resolve(legacyCopy(value));
    });
  }
  /* clipboard:end */

  // Native Android selection lives inside the isolated Select text control:
  // focus it (read-only, so no keyboard opens) and select within it only.
  function focusSelectable(id) {
    var el = document.getElementById(id);
    if (!el || !el.focus) return false;
    try { el.focus({ preventScroll: true }); } catch (ignored) { return false; }
    return document.activeElement === el;
  }

  function selectAllIn(id) {
    var el = document.getElementById(id);
    if (!el || !el.select || !el.focus) return false;
    try {
      el.focus({ preventScroll: true });
      el.select();
      if (el.setSelectionRange) el.setSelectionRange(0, el.value.length);
    } catch (ignored) {
      return false;
    }
    return true;
  }

  // Capture phase: the tap belongs to the code block's own Copy button, so
  // it must not reach the message's click handler (no second action).
  document.addEventListener('click', function (event) {
    var target = event.target;
    var button = target && target.closest ? target.closest('.code-copy') : null;
    if (!button) return;
    event.preventDefault();
    event.stopPropagation();
    var block = button.closest('.code-block');
    var code = block ? block.querySelector('pre code') : null;
    var turn = String((Number(button.dataset.copyTurn) || 0) + 1);
    button.dataset.copyTurn = turn;
    copyText(code ? code.textContent : '').then(function (ok) {
      // A newer tap on the same button owns the feedback now.
      if (button.dataset.copyTurn !== turn) return;
      button.classList.remove('done', 'failed');
      button.classList.add(ok ? 'done' : 'failed');
      window.setTimeout(function () {
        if (button.dataset.copyTurn === turn) button.classList.remove('done', 'failed');
      }, 1200);
    });
  }, true);

  /* ---- bottom sheets: drag the grabber down to dismiss ------------------ */
  // Generic for every sheet: clicks the sheet's own close button so every
  // dismissal path runs the same Rust on_close.
  (function installSheetDrag() {
    var drag = null;
    document.addEventListener('pointerdown', function (event) {
      var grab = event.target && event.target.closest ? event.target.closest('.sheet-grab') : null;
      if (!grab) return;
      var sheet = grab.closest('.sheet');
      if (!sheet) return;
      drag = { sheet: sheet, id: event.pointerId, y0: event.clientY, t0: event.timeStamp, dy: 0 };
      sheet.style.animation = 'none';
      sheet.style.transition = 'none';
      try { grab.setPointerCapture(event.pointerId); } catch (ignored) { /* best effort */ }
    });
    document.addEventListener('pointermove', function (event) {
      if (!drag || event.pointerId !== drag.id) return;
      drag.dy = Math.max(0, event.clientY - drag.y0);
      drag.sheet.style.transform = 'translateY(' + drag.dy + 'px)';
    });
    function finish(event, cancelled) {
      if (!drag || event.pointerId !== drag.id) return;
      var sheet = drag.sheet;
      var dy = drag.dy;
      var speed = dy / Math.max(1, event.timeStamp - drag.t0);
      drag = null;
      if (!cancelled && (dy > 120 || (dy > 40 && speed > 0.6))) {
        var close = sheet.querySelector('.sheet-close');
        if (close) {
          // Continue from the release position. A Back action leaves the
          // frame mounted so the sheet itself must return to rest.
          if (!close.classList.contains('sheet-back')) {
            sheet.style.setProperty('--release-y', dy + 'px');
          }
          sheet.style.transition = 'transform 0.24s var(--travel)';
          sheet.style.transform = '';
          window.setTimeout(function () {
            sheet.style.transition = '';
            sheet.style.removeProperty('--release-y');
          }, 280);
          close.click();
          return;
        }
      }
      sheet.style.transition = 'transform 0.18s ease-out';
      sheet.style.transform = '';
      window.setTimeout(function () { sheet.style.transition = ''; }, 220);
    }
    document.addEventListener('pointerup', function (event) { finish(event, false); });
    document.addEventListener('pointercancel', function (event) { finish(event, true); });
  })();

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
      // A freshly mounted scroller is a new session view: start pinned to the
      // bottom with the down-arrow pill hidden, whatever the old one did.
      state.pinned[id] = true;
      if (el.parentElement) el.parentElement.dataset.scrolledUp = '0';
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
  var lastHeights = {};

  function flushPins() {
    pinScheduled = false;
    for (var id in pinQueue) {
      if (!Object.prototype.hasOwnProperty.call(pinQueue, id)) {
        continue;
      }
      var el = document.getElementById(id);
      if (el) {
        var height = el.scrollHeight;
        // Content shrank sharply while unpinned: the session was swapped in
        // place, so re-pin instead of stranding the view mid-history.
        if (state.pinned[id] === false && lastHeights[id] - height > 400) {
          state.pinned[id] = true;
          if (el.parentElement) el.parentElement.dataset.scrolledUp = '0';
        }
        lastHeights[id] = height;
        if (state.pinned[id] !== false) {
          el.scrollTop = height;
        }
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
    // A fling still in flight can overwrite the first write: set it again on
    // the next frame, which cancels the momentum.
    window.requestAnimationFrame(function () {
      var again = document.getElementById(id);
      if (again && state.pinned[id] !== false) {
        again.scrollTop = again.scrollHeight;
      }
    });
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

  var repinScheduled = false;

  function repinChat() {
    if (repinScheduled) return;
    repinScheduled = true;
    window.requestAnimationFrame(function () {
      repinScheduled = false;
      repinChatNow();
    });
  }

  function repinChatNow() {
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

  // Must equal .composer-input max-height in mesa.css.
  var COMPOSER_MAX_PX = 160;

  function autosizeTextarea(id) {
    var el = document.getElementById(id);
    if (!el) return;
    el.style.height = 'auto';
    var h = Math.min(el.scrollHeight, COMPOSER_MAX_PX);
    el.style.height = h + 'px';
    el.style.overflowY = el.scrollHeight > COMPOSER_MAX_PX ? 'auto' : 'hidden';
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

  // The terminal follows the resolved app theme: Paper for Light, an Ink
  // palette for Dark/Ink (and System when it resolves dark).
  function termTheme() {
    if (document.documentElement.dataset.theme !== 'light') {
      return {
        background: '#1E1F1D',
        foreground: '#ECE6DA',
        cursor: '#8AA27F',
        cursorAccent: '#1E1F1D',
        selectionBackground: 'rgba(138,162,127,0.35)',
        black: '#34352F',
        brightBlack: '#7A7468',
        red: '#E0836C',
        brightRed: '#EE9A84',
        green: '#8AA27F',
        brightGreen: '#A8BF9A',
        yellow: '#E0B84E',
        brightYellow: '#F2D98B',
        blue: '#7FA5C8',
        brightBlue: '#A9C7D9',
        magenta: '#B29DD6',
        brightMagenta: '#C9B8DD',
        cyan: '#7DBDB6',
        brightCyan: '#9BD3CC',
        white: '#C9C3B6',
        brightWhite: '#F1ECE2'
      };
    }
    return {
      background: '#FFFFFF',
      foreground: '#1E1F1D',
      cursor: '#4E7A43',
      cursorAccent: '#FFFFFF',
      selectionBackground: 'rgba(168,191,154,0.40)',
      black: '#1E1F1D',
      brightBlack: '#8C867A',
      red: '#B2705A',
      brightRed: '#C8806A',
      green: '#4E7A43',
      brightGreen: '#5E8E52',
      yellow: '#A87A12',
      brightYellow: '#C08A1E',
      blue: '#2F6E96',
      brightBlue: '#3F80AA',
      magenta: '#6E58A0',
      brightMagenta: '#8069B4',
      cyan: '#3F7F7A',
      brightCyan: '#4E918B',
      white: '#C9C3B6',
      brightWhite: '#F1ECE2'
    };
  }

  function refreshTermTheme() {
    if (!state.term) return;
    try {
      state.term.options.theme = termTheme();
    } catch (ignored) { /* term not ready */ }
  }

  function setInsets(sat, sab, ime, phase) {
    var root = document.documentElement;
    root.style.setProperty('--sat', sat + 'px');
    root.style.setProperty('--sab', sab + 'px');
    if (phase === 'bars') {
      // System bars changed mid-IME-animation: never touch --ime or
      // data-ime here, or the tab bar flickers during the animation.
      return;
    }
    root.dataset.ime = ime > 0 ? 'open' : 'closed';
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
    if (!perf.armed && now - lastDemand > SAMPLE_IDLE_MS) {
      // Nobody (Diagnostics/HUD) asked for a measurement lately: stop the loop.
      sampling = false;
      state.fps = 0;
      return;
    }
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

  // The measurement loop runs only while Diagnostics/HUD polls fps() and
  // friends (or a perf capture is armed); it idles out after a few seconds.
  var SAMPLE_IDLE_MS = 3000;
  var sampling = false;
  var lastDemand = 0;

  function demandSampling() {
    lastDemand = performance.now();
    if (sampling) return;
    sampling = true;
    rafCount = 0;
    framesAtSample = state.frames;
    ptyBytesAtSample = state.ptyBytes;
    window.requestAnimationFrame(function (now) {
      sampleAt = now;
      window.requestAnimationFrame(sampleFrame);
    });
  }

  /* ---- public API (called from wasm-bindgen and Kotlin) ---------------- */

  // Android Back callback asks Dioxus to close the topmost sheet first.
  // Rust installs `onMesaBack`; the return value is a plain boolean string.
  window.mesaBack = function () {
    return typeof window.onMesaBack === 'function' && window.onMesaBack()
      ? 'true'
      : 'false';
  };

  // The quick settings tile opens the assistant. False until the page is ready.
  window.mesaAssistant = function () {
    return typeof window.onMesaAssistant === 'function' && window.onMesaAssistant()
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
    focusSelectable: focusSelectable,
    selectAllIn: selectAllIn,
    termKey: termKey,
    toggleCtrl: toggleCtrl,
    focusTerminal: focusTerminal,
    autosizeTextarea: autosizeTextarea,
    setInsets: setInsets,
    loadPref: loadPref,
    savePref: savePref,
    setAppearance: setAppearance,
    setMotion: setMotion,
    fps: function () { demandSampling(); return state.fps; },
    msgPerSec: function () { demandSampling(); return state.msgPerSec; },
    ptyBytesPerSec: function () { demandSampling(); return state.ptyBytesPerSec; },
    droppedStale: function () { return state.droppedStale; },
    onTermInput: function (cb) { state.onTermInput = cb; },
    onTermResize: function (cb) { state.onTermResize = cb; },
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

// Paper exit motion. Dioxus removes a closed sheet, pop-up or action sheet
// at once; a short-lived copy keeps playing the "slide away" half of the
// paper motion so closing reads like a sheet leaving, not vanishing.
(function paperExit() {
  'use strict';
  var SEL = '.sheet, .scrim, .popover, .pop-scrim, .action-sheet';
  // A detached scroller reports zero. Remember its position until exit.
  var offsets = new WeakMap();
  var scrollers = '.sheet-body, .skill-pane, .pop-body';
  document.addEventListener('scroll', function (event) {
    var node = event.target;
    if (node instanceof Element && node.matches(scrollers)) {
      offsets.set(node, node.scrollTop);
    }
  }, true);
  function ghost(node) {
    if (!(node instanceof Element) || node.classList.contains('leaving')) { return; }
    var copy = node.cloneNode(true);
    copy.style.animation = '';
    copy.style.transition = '';
    copy.style.transform = '';
    copy.classList.add('leaving');
    copy.setAttribute('aria-hidden', 'true');
    copy.setAttribute('inert', '');
    copy.querySelectorAll('input[type=password]').forEach(function (input) {
      input.value = '';
      input.removeAttribute('value');
    });
    copy.querySelectorAll('[id]').forEach(function (child) { child.removeAttribute('id'); });
    copy.style.pointerEvents = 'none';
    var original = node.querySelectorAll(scrollers);
    document.body.appendChild(copy);
    copy.querySelectorAll(scrollers).forEach(function (child, index) {
      var offset = offsets.get(original[index]);
      if (offset) { child.scrollTop = offset; }
    });
    var fallback = window.setTimeout(function () { copy.remove(); }, 450);
    copy.addEventListener('animationend', function (event) {
      if (event.target !== copy) { return; }
      window.clearTimeout(fallback);
      copy.remove();
    });
  }
  function start() {
    new MutationObserver(function (records) {
      // Re-evaluate on dismissal so changing the preference takes effect now.
      if (document.documentElement.dataset.motion === 'reduced') { return; }
      records.forEach(function (record) {
        record.removedNodes.forEach(function (node) {
          if (!(node instanceof Element) || node.isConnected || node.classList.contains('leaving')) { return; }
          if (node.matches(SEL)) { ghost(node); return; }
          node.querySelectorAll(SEL).forEach(ghost);
        });
      });
    }).observe(document.body, { childList: true, subtree: true });
  }
  if (document.body) { start(); } else { document.addEventListener('DOMContentLoaded', start); }
}());

// Views with a single scroll host animate only when their depth changes.
// Streaming messages and edits to a filter leave the screen still.
(function detailMotion() {
  'use strict';
  var attribute = 'data-nav-depth';
  var moving = new Map();
  new MutationObserver(function (records) {
    if (document.documentElement.dataset.motion === 'reduced') {
      moving.forEach(function (animation) { animation.cancel(); });
      moving.clear();
      return;
    }
    records.forEach(function (record) {
      var node = record.target;
      if (record.attributeName !== attribute || record.oldValue === null ||
          !node.isConnected || !node.animate || node.closest('.hidden, .leaving')) { return; }
      var before = Number(record.oldValue);
      var after = Number(node.getAttribute(attribute));
      if (before === after) { return; }
      var previous = moving.get(node);
      if (previous) { previous.cancel(); }
      var startPose = after > before
        ? 'perspective(950px) translate3d(36%,0,-42px) rotateY(-12deg)'
        : 'perspective(950px) translate3d(-22%,0,-105px) rotateY(9deg)';
      var animation = node.animate([
        { opacity: 0.45, transform: startPose },
        { opacity: 1, transform: 'perspective(950px) translate3d(0,0,0) rotateY(0)' }
      ], { duration: 380, easing: 'cubic-bezier(.25,.62,.24,1)' });
      moving.set(node, animation);
      animation.onfinish = animation.oncancel = function () {
        if (moving.get(node) === animation) { moving.delete(node); }
      };
    });
  }).observe(document.documentElement, {
    subtree: true, attributes: true, attributeOldValue: true,
    attributeFilter: [attribute, 'data-motion']
  });
}());

// Touch haptics helper (avoid appending/removing DOM wash spans on every tap,
// which triggers MutationObserver and style recalculations during scrolling).
(function paperTouch() {
  'use strict';
  function haptic(kind) {
    try {
      if (window.MesaHaptics) { window.MesaHaptics.tick(kind || 'tap'); }
    } catch (ignored) { /* the host may not expose haptics */ }
  }
  if (window.mesaBridge) { window.mesaBridge.haptic = haptic; }
}());

/* ---- Phase 53: swipe the page sideways to switch tabs ------------------------ */
(function tabSwipe() {
  'use strict';
  var BLOCK = 'pre, input, textarea, select, .term-host, .keybar, .projects-row, .media-row, ' +
    '.attachment-strip, .files-crumbs, .table-wrap, .code-view, .table-content, ' +
    '.perm-command, .diff-pre, .git-output, .draft-log';
  // Leave the screen edges to the Android back gesture.
  var EDGE_DEAD_PX = 24;
  var swipe = null;

  function overlayOpen() {
    return !!document.querySelector(':is(.scrim, .pop-scrim, .action-scrim, .sheet, .action-sheet):not(.leaving)');
  }

  function scrollsSideways(node, stop) {
    for (var el = node; el && el !== stop; el = el.parentElement) {
      if (el.scrollWidth > el.clientWidth + 1) {
        var overflow = getComputedStyle(el).overflowX;
        if (overflow === 'auto' || overflow === 'scroll') { return true; }
      }
    }
    return false;
  }

  function pane() {
    return document.querySelector('.stage > .enter-left, .stage > .enter-right');
  }

  function reset(el, animate) {
    if (!el) { return; }
    el.style.transition = animate ? 'translate 180ms var(--paper-ease)' : '';
    el.style.translate = '';
  }

  document.addEventListener('touchstart', function (event) {
    if (event.touches.length > 1) {
      // A second finger mid-swipe: settle the pane before dropping the swipe.
      if (swipe && swipe.pane) { reset(swipe.pane, true); }
      swipe = null;
      return;
    }
    swipe = null;
    if (event.touches.length !== 1) { return; }
    var target = event.target;
    var stage = document.querySelector('.stage');
    if (!stage || !target || !target.closest || !stage.contains(target)) { return; }
    if (target.closest(BLOCK) || scrollsSideways(target, stage) || overlayOpen()) { return; }
    var touch = event.touches[0];
    var width = window.innerWidth || document.documentElement.clientWidth;
    if (touch.clientX < EDGE_DEAD_PX || touch.clientX > width - EDGE_DEAD_PX) { return; }
    swipe = { x0: touch.clientX, y0: touch.clientY, t0: event.timeStamp, dx: 0, live: false, pane: null };
  }, { passive: true });

  document.addEventListener('touchmove', function (event) {
    if (!swipe) { return; }
    if (event.touches.length !== 1) {
      if (swipe.pane) { reset(swipe.pane, true); }
      swipe = null;
      return;
    }
    var touch = event.touches[0];
    var dx = touch.clientX - swipe.x0;
    var dy = touch.clientY - swipe.y0;
    if (!swipe.live) {
      if (Math.abs(dy) > 12 && Math.abs(dy) >= Math.abs(dx)) { swipe = null; return; }
      if (Math.abs(dx) <= 12 || Math.abs(dx) <= 1.5 * Math.abs(dy)) { return; }
      swipe.live = true;
      swipe.pane = pane();
      if (!swipe.pane) { swipe = null; return; }
    }
    swipe.dx = dx;
    // The only non-passive document touchmove listener, and it only claims
    // the gesture once a horizontal swipe is confirmed (swipe.live).
    if (event.cancelable) { event.preventDefault(); }
    if (document.documentElement.dataset.motion !== 'reduced') {
      swipe.pane.style.transition = '';
      swipe.pane.style.translate = (dx * 0.6) + 'px 0';
    }
  }, { passive: false });

  function finish(event, cancelled) {
    if (!swipe) { return; }
    var state = swipe;
    swipe = null;
    if (!state.live) { return; }
    var speed = Math.abs(state.dx) / Math.max(1, event.timeStamp - state.t0);
    var go = !cancelled && (Math.abs(state.dx) > 80 || speed > 0.5);
    if (go && typeof window.onMesaSwipe === 'function') {
      // All panes stay mounted. Hand the drag offset to the outgoing keyframe
      // only, so a fast return to this tab cannot inherit a stale translation.
      var moved = window.onMesaSwipe(state.dx < 0 ? 1 : -1);
      if (moved) {
        var el = state.pane;
        el.style.setProperty('--swipe-origin', (el.style.translate ? state.dx * 0.6 : 0) + 'px');
        reset(el, false);
      } else {
        reset(state.pane, true);
      }
    } else {
      reset(state.pane, true);
    }
  }
  document.addEventListener('animationstart', function (event) {
    if (event.animationName === 'paper-tab-left' || event.animationName === 'paper-tab-right') {
      event.target.style.removeProperty('--swipe-origin');
    }
  });
  document.addEventListener('touchend', function (event) { finish(event, false); }, { passive: true });
  document.addEventListener('touchcancel', function (event) { finish(event, true); }, { passive: true });
}());

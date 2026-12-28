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
  var CHAT_SCROLLERS = ['chat-scroller', 'chat-viewport'];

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
    pinned: {},
    gliding: null,
    ctrlArmed: false,
    imeAnimating: false,
    appearance: 'light'
  };

  var framePromise = null;
  var frameTimer = null;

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
  // Runs synchronously while <head> is parsed, so the first frame already has the right
  // colours and the WebView never flashes the others.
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
  // deliberately ignored: movement is part of the app's look.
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
      onFrame(event.data);
    };
  }

  window.addEventListener('message', function (event) {
    // Android itself has no window. A frame in an answer must never pass for it.
    if (event.source && event.source !== window) return;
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

  /* typing:begin */
  // The keyboard of a phone writes into the hidden field of xterm. After each
  // key xterm sends what is new there since that key. When several keys come
  // at once, each of them sends the rest again: "ls" becomes "lss". Here only
  // what was not sent yet is sent.
  function typeEachLetterOnce(term) {
    var helper = term._core && term._core._compositionHelper;
    var field = term.textarea;
    if (!helper || !field || !helper._handleAnyTextareaChanges || !helper.keydown) return;
    var DEL = '\x7f';
    var sent = null;
    var waiting = 0;

    function sendNew() {
      if (sent === null) return;
      var before = Array.from(sent);
      var now = Array.from(field.value);
      sent = field.value;
      var same = 0;
      while (same < before.length && same < now.length && before[same] === now[same]) same += 1;
      var text = now.slice(same).join('');
      helper._dataAlreadySent = text;
      var data = DEL.repeat(before.length - same) + text;
      if (data) term.input(data, true);
    }

    helper._handleAnyTextareaChanges = function () {
      if (sent === null) sent = field.value;
      waiting += 1;
      window.setTimeout(function () {
        waiting -= 1;
        // A word that is being composed is sent when it is done.
        if (!helper._isComposing) sendNew();
        if (waiting === 0) sent = null;
      }, 0);
    };

    // What comes next is sent by xterm itself, so the letters before it go first.
    function sendWaiting() {
      sendNew();
      sent = null;
    }
    field.addEventListener('compositionstart', sendWaiting);
    var keydown = helper.keydown;
    helper.keydown = function (event) {
      if (event.keyCode !== 229 && !helper._isComposing) sendWaiting();
      return keydown.call(helper, event);
    };
  }
  /* typing:end */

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
    typeEachLetterOnce(term);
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

  function hasTextSelection() {
    var sel = window.getSelection && window.getSelection();
    return !!(sel && !sel.isCollapsed);
  }

  /* select-all:begin */
  // The parts of a chat that are read as one box each.
  var BOXES = '.said, .msg-user-text, .orch-merged, .orch-step-body, .table-content, ' +
    '.reply-problem, .error-text';

  // The box a selection is in: a bubble of the chat, or elsewhere the
  // outermost part around it whose text can be selected at all.
  function boxOf(node) {
    var el = node && (node.nodeType === 1 ? node : node.parentElement);
    if (!el) return null;
    var box = el.closest(BOXES);
    for (; !box && el && el !== document.body; el = el.parentElement) {
      var outside = el.parentElement;
      var ends = !outside || window.getComputedStyle(outside).userSelect !== 'text';
      if (ends && window.getComputedStyle(el).userSelect === 'text') box = el;
    }
    return box;
  }

  // "Select all" of Android takes the whole page. The browser tells the body
  // before it does. In a part that can be edited it would take only that part,
  // so the box is one for this moment. Setting the selection from here instead
  // would take away the handles and the menu with Copy.
  function selectAllOfBox(event) {
    if (event.target !== document.body && event.target !== document.documentElement) return;
    var sel = window.getSelection();
    if (!sel || sel.isCollapsed) return;
    var box = boxOf(sel.anchorNode);
    if (!box || !box.contains(sel.focusNode)) return;
    event.preventDefault();
    box.setAttribute('data-select-all', '');
    try {
      document.execCommand('selectAll');
    } finally {
      box.removeAttribute('data-select-all');
      // It got the focus as a text field does, and with it Cut and Paste.
      if (document.activeElement && document.activeElement !== document.body) {
        document.activeElement.blur();
      }
    }
  }
  document.addEventListener('selectstart', selectAllOfBox);
  /* select-all:end */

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
      // Pulled up it gives a little, like something on a spring.
      var pull = event.clientY - drag.y0;
      drag.dy = pull > 0 ? pull : pull * 0.16;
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
          sheet.style.transition = 'transform 0.3s var(--glide)';
          sheet.style.transform = '';
          window.setTimeout(function () {
            sheet.style.transition = '';
            sheet.style.removeProperty('--release-y');
          }, 280);
          close.click();
          return;
        }
      }
      sheet.style.transition = 'transform 0.55s var(--spring)';
      sheet.style.transform = '';
      window.setTimeout(function () { sheet.style.transition = ''; }, 570);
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

  function showArrow(el, away) {
    if (!el.parentElement) return;
    var now = away ? '1' : '0';
    // Scrolling asks for this on every frame. Writing the same again would style the chat anew.
    if (el.parentElement.dataset.scrolledUp === now) return;
    el.parentElement.dataset.scrolledUp = now;
    var pill = el.parentElement.querySelector
      ? el.parentElement.querySelector('.scroll-pill') : null;
    if (pill) {
      pill.setAttribute('aria-hidden', away ? 'false' : 'true');
      pill.tabIndex = away ? 0 : -1;
    }
  }

  // A chat behind another tab is not scrolled. It is brought to its end when it is seen again.
  function isBehind(el) {
    return !!el.closest('.hidden') || !el.clientHeight;
  }

  // Where each chat was scrolled to when that was looked at last.
  var lastTops = {};

  function installChatScroll(id) {
    var el = document.getElementById(id);
    if (!el) return null;
    if (state.pinned[id] === undefined) state.pinned[id] = true;
    if (!el.dataset.mesaScrollTracked) {
      el.dataset.mesaScrollTracked = '1';
      // A freshly mounted scroller is a new session view: start pinned to the
      // bottom with the down-arrow pill hidden, whatever the old one did.
      state.pinned[id] = true;
      lastTops[id] = el.scrollTop;
      showArrow(el, false);
      el.addEventListener('scroll', function () {
        if (isBehind(el)) return;
        var top = el.scrollTop;
        // An answer can grow by a lot before this is told. Only a way up leaves the end.
        if (el.scrollHeight - top - el.clientHeight < 48) state.pinned[id] = true;
        else if (top < lastTops[id]) state.pinned[id] = false;
        lastTops[id] = top;
        showArrow(el, !state.pinned[id] && !state.gliding);
      });
      ['pointerdown', 'wheel'].forEach(function (kind) {
        el.addEventListener(kind, function () {
          if (!state.gliding) return;
          state.gliding = null;
          // It stays where the finger stopped it.
          state.pinned[id] = endOf(el) - el.scrollTop < 48;
          showArrow(el, !state.pinned[id]);
        }, { passive: true });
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
      if (el && !isBehind(el)) {
        var height = el.scrollHeight;
        // Content shrank sharply while unpinned: the session was swapped in
        // place, so re-pin instead of stranding the view mid-history.
        if (state.pinned[id] === false && lastHeights[id] - height > 400) {
          state.pinned[id] = true;
          showArrow(el, false);
        }
        lastHeights[id] = height;
        if (state.pinned[id] !== false && !state.gliding && !hasTextSelection()) {
          el.scrollTop = height;
          lastTops[id] = el.scrollTop;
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

  // Glide to the newest message. A long way is cut to its last part, so that it always takes
  // about the same time. A finger on the chat stops it.
  var GLIDE_SCREENS = 3;
  var GLIDE_MS = 520;

  function endOf(el) { return el.scrollHeight - el.clientHeight; }

  function scrollChatToBottom(id) {
    var el = installChatScroll(id);
    state.pinned[id] = true;
    if (!el) return;
    showArrow(el, false);
    var still = document.documentElement.dataset.motion === 'reduced';
    var from = Math.max(el.scrollTop, endOf(el) - GLIDE_SCREENS * el.clientHeight);
    var begin = 0;
    // Written on every frame, which also ends a fling that is still going.
    function step(now) {
      if (state.gliding !== step) return;
      begin = begin || now;
      var share = still ? 1 : Math.min(1, (now - begin) / GLIDE_MS);
      var end = endOf(el);
      el.scrollTop = from + (end - from) * (1 - Math.pow(1 - share, 4));
      if (share < 1 && el.isConnected) {
        window.requestAnimationFrame(step);
        return;
      }
      state.gliding = null;
      state.pinned[id] = true;
    }
    state.gliding = step;
    window.requestAnimationFrame(step);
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

  function showStart(id) {
    window.requestAnimationFrame(function () {
      var el = document.getElementById(id);
      if (!el || el.getBoundingClientRect().top >= 0) return;
      for (var key in state.pinned) state.pinned[key] = false;
      el.scrollIntoView({ block: 'start' });
    });
  }

  /* A list that grows at its end: go along, unless the user has scrolled away from it. */
  function followEnd(id, always) {
    window.requestAnimationFrame(function () {
      var el = document.getElementById(id);
      if (!el) return;
      var below = el.scrollHeight - el.clientHeight - el.scrollTop;
      if (always) el.scrollTop = el.scrollHeight;
      else if (below < 180) el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
    });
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
      if (el && !isBehind(el)) el.scrollTop = el.scrollHeight;
    }
  }

  // Must equal .composer-input max-height in mesa.css.
  var COMPOSER_MAX_PX = 160;
  // Tabs, paddings and margin below the composer: the keyboard may cover them. Must equal
  // the 62px in mesa.css.
  var DOCK_BELOW_COMPOSER = 62;

  function autosizeTextarea(id) {
    var el = document.getElementById(id);
    if (!el) return;
    // The page itself keeps it as tall as its text, whoever changes that and when.
    if (window.CSS && CSS.supports('field-sizing', 'content')) {
      el.style.height = '';
      el.style.overflowY = 'auto';
      return;
    }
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

  // xterm paints on a canvas and needs plain colours, so the page's tokens are measured.
  function termTheme() {
    var probe = document.createElement('i');
    probe.hidden = true;
    document.documentElement.appendChild(probe);
    var canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    var pen = canvas.getContext('2d', { willReadFrequently: true });
    function token(value, alpha) {
      probe.style.color = value;
      pen.clearRect(0, 0, 1, 1);
      pen.fillStyle = getComputedStyle(probe).color;
      pen.fillRect(0, 0, 1, 1);
      var c = pen.getImageData(0, 0, 1, 1).data;
      return 'rgba(' + c[0] + ',' + c[1] + ',' + c[2] + ',' + (alpha === undefined ? 1 : alpha) + ')';
    }
    var light = document.documentElement.dataset.theme === 'light';
    function ansi(hue, colour, bright) {
      var level = light ? (bright ? 0.55 : 0.47) : (bright ? 0.86 : 0.78);
      return token('oklch(' + level + ' ' + colour + ' ' + hue + ')');
    }
    var theme = {
      background: token('var(--s1)'),
      foreground: token('var(--on)'),
      cursor: token('var(--p)'),
      cursorAccent: token('var(--on-p)'),
      selectionBackground: token('var(--p)', 0.32),
      black: token('var(--s3)'),
      brightBlack: token('var(--faint)'),
      white: token('var(--soft)'),
      brightWhite: token('var(--on)')
    };
    [['red', 25, 0.15], ['green', 150, 0.14], ['yellow', 85, 0.12],
      ['blue', 250, 0.12], ['magenta', 320, 0.13], ['cyan', 200, 0.1]].forEach(function (c) {
      theme[c[0]] = ansi(c[1], c[2], false);
      theme['bright' + c[0].charAt(0).toUpperCase() + c[0].slice(1)] = ansi(c[1], c[2], true);
    });
    probe.remove();
    return theme;
  }

  function refreshTermTheme() {
    if (!state.term) return;
    try {
      state.term.options.theme = termTheme();
    } catch (ignored) { /* term not ready */ }
  }

  // While the keyboard slides, only the panels that ride on it move, and an answer that is
  // read at its end moves with them. The page is laid out once, when the keyboard has
  // arrived: laying it out on every frame made it stutter.
  var RIDERS = '.dock, .sheet, .live-dock';
  var riding = [];
  var slide = null;

  function ride(ime) {
    var nodes = document.querySelectorAll(RIDERS);
    for (var i = 0; i < nodes.length; i++) {
      nodes[i].style.setProperty('--ime', ime + 'px');
      if (riding.indexOf(nodes[i]) < 0) riding.push(nodes[i]);
    }
    if (!slide) slide = chatSlide();
    if (slide.column) {
      var lift = Math.max(0, ime - slide.under) - slide.from;
      var room = lift > 0 ? Math.max(0, lift - slide.gap) : lift;
      slide.column.style.translate = '0 ' + -room + 'px';
    }
  }

  // How far the open chat may move: nothing unless its end is on the screen.
  function chatSlide() {
    var none = { column: null };
    var el = document.getElementById(CHAT_SCROLLERS[0]);
    if (!el || state.pinned[el.id] === false || isBehind(el)) return none;
    var column = el.querySelector('.chat-column');
    if (!column || column.querySelector('.empty-state')) return none;
    var css = getComputedStyle(el);
    var under = (parseFloat(css.getPropertyValue('--sab')) || 0) + DOCK_BELOW_COMPOSER;
    var from = Math.max(0, (parseFloat(css.getPropertyValue('--ime-committed')) || 0) - under);
    var pad = getComputedStyle(el);
    var used = column.offsetHeight + parseFloat(pad.paddingTop) + parseFloat(pad.paddingBottom);
    return { column: column, under: under, from: from, gap: Math.max(0, el.clientHeight - used) };
  }

  function dismount() {
    for (var i = 0; i < riding.length; i++) riding[i].style.removeProperty('--ime');
    riding = [];
    if (slide && slide.column) slide.column.style.translate = '';
    slide = null;
  }

  // Every element inherits what the outermost one says, so a new height there styles a long
  // chat anew: a letter that begins a new line made the page stand still. These heights are
  // told to the app, and end at the column of the chat (40-chat.css).
  function tellApp(name, px) {
    var app = document.querySelector('.app') || document.documentElement;
    var value = px + 'px';
    if (app.style.getPropertyValue(name) !== value) app.style.setProperty(name, value);
  }

  function setInsets(sat, sab, ime, phase) {
    var root = document.documentElement;
    [['--sat', sat], ['--sab', sab]].forEach(function (inset) {
      var value = inset[1] + 'px';
      if (root.style.getPropertyValue(inset[0]) !== value) root.style.setProperty(inset[0], value);
    });
    if (phase === 'bars') {
      // System bars changed mid-IME-animation: never touch --ime or
      // data-ime here, or the dock jumps during the animation.
      return;
    }
    root.dataset.ime = ime > 0 ? 'open' : 'closed';
    if (phase === 'progress') {
      state.imeAnimating = true;
      ride(ime);
      return;
    }
    state.imeAnimating = false;
    tellApp('--ime', ime);
    tellApp('--ime-committed', ime);
    dismount();
    repinChatNow();
    scheduleFit();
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
    showStart: showStart,
    followEnd: followEnd,
    copyText: copyText,
    focusSelectable: focusSelectable,
    selectAllIn: selectAllIn,
    hasTextSelection: hasTextSelection,
    termKey: termKey,
    toggleCtrl: toggleCtrl,
    focusTerminal: focusTerminal,
    autosizeTextarea: autosizeTextarea,
    setInsets: setInsets,
    loadPref: loadPref,
    savePref: savePref,
    setAppearance: setAppearance,
    setMotion: setMotion,
    refreshColours: refreshTermTheme,
    repinChat: repinChat,
    tellApp: tellApp,
    onTermInput: function (cb) { state.onTermInput = cb; },
    onTermResize: function (cb) { state.onTermResize = cb; },
    nextFrame: nextFrame,
    termCols: function () { return state.term ? state.term.cols : 80; },
    termRows: function () { return state.term ? state.term.rows : 24; }
  };
}());

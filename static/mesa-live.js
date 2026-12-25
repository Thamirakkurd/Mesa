/*
 * Live blocks: a screen, a chart or a small tool that a model builds inside its answer.
 *
 * The renderer writes `.live-block[data-title]` with the code in it. This script puts a card
 * there and runs the code in a frame. The frame is locked: it has an origin of its own, no
 * network, and no way to Mesa's page. All it can do is say how tall it is, that it runs, and
 * that something in it failed. While the model still writes, the frame shows what is there
 * so far, without its scripts.
 */
(function live() {
  'use strict';

  /* ---- inside the frame ------------------------------------------------- */

  // This function is not called here. Its text is the first script of every frame.
  function inside() {
    var body = null;
    function post(message) { window.parent.postMessage(message, '*'); }

    // Android gives these to every frame. A live block has no use for them.
    ['MesaLook', 'MesaHaptics'].forEach(function (name) {
      try { Object.defineProperty(window, name, { value: undefined }); } catch (ignored) { /* not there */ }
    });

    lock();
    // The rules of the page do not cover WebRTC, and a frame in this frame would bring a new
    // one. So there is none, and frames are taken out before anything in them can run. What is
    // used later is kept here, because the code of the block can change it for the page.
    function lock() {
      ['RTCPeerConnection', 'webkitRTCPeerConnection'].forEach(function (name) {
        Object.defineProperty(window, name, { value: undefined });
      });
      var apply = Reflect.apply;
      var all = Document.prototype.querySelectorAll;
      var allInShadow = DocumentFragment.prototype.querySelectorAll;
      var drop = Element.prototype.remove;
      var watch = MutationObserver.prototype.observe;
      var shadow = Element.prototype.attachShadow;
      function guard(root, find) {
        var eyes = new MutationObserver(function () {
          var found = apply(find, root, ['iframe,frame,object,embed']);
          for (var i = 0; i < found.length; i += 1) { apply(drop, found[i], []); }
        });
        apply(watch, eyes, [root, { childList: true, subtree: true }]);
      }
      guard(document, all);
      Element.prototype.attachShadow = function (options) {
        var root = apply(shadow, this, [options]);
        guard(root, allInShadow);
        return root;
      };
      [Element, ShadowRoot].forEach(function (type) {
        Object.defineProperty(type.prototype, 'setHTMLUnsafe', { value: undefined });
      });
    }

    // A frame without an origin has no storage, and asking for it is an error.
    function box() {
      var kept = new Map();
      return {
        getItem: function (key) { return kept.has(String(key)) ? kept.get(String(key)) : null; },
        setItem: function (key, value) { kept.set(String(key), String(value)); },
        removeItem: function (key) { kept.delete(String(key)); },
        clear: function () { kept.clear(); },
        key: function (at) { return Array.from(kept.keys())[at] || null; },
        get length() { return kept.size; }
      };
    }
    ['localStorage', 'sessionStorage'].forEach(function (name) {
      Object.defineProperty(window, name, { value: box() });
    });

    window.addEventListener('error', function (event) {
      if (event.message) { post({ live: 'fault', text: event.message }); }
    });
    window.addEventListener('unhandledrejection', function (event) {
      post({ live: 'fault', text: String((event.reason && event.reason.message) || event.reason) });
    });

    // The page is long loaded when the scripts run, so tell those who wait for that.
    var waiting = [];
    [window, document].forEach(function (target) {
      var add = target.addEventListener.bind(target);
      target.addEventListener = function (type, listener, options) {
        if (type === 'load' || type === 'DOMContentLoaded') { waiting.push([target, type, listener]); return; }
        add(type, listener, options);
      };
    });
    function tellLoaded() {
      if (typeof window.onload === 'function') { waiting.push([window, 'load', window.onload]); }
      waiting.splice(0).forEach(function (one) {
        var event = new Event(one[1]);
        if (typeof one[2] === 'function') { one[2].call(one[0], event); } else { one[2].handleEvent(event); }
      });
    }

    // Change `now` into `next` and keep what is equal, so that nothing blinks and
    // animations go on.
    function morph(now, next) {
      var old = Array.from(now.childNodes);
      Array.from(next.childNodes).forEach(function (wanted, at) {
        var here = old[at];
        if (!here) { now.appendChild(wanted.cloneNode(true)); return; }
        if (here.nodeType !== wanted.nodeType || here.nodeName !== wanted.nodeName) {
          now.replaceChild(wanted.cloneNode(true), here);
          return;
        }
        if (here.nodeType !== 1) {
          if (here.nodeValue !== wanted.nodeValue) { here.nodeValue = wanted.nodeValue; }
          return;
        }
        sameAttributes(here, wanted);
        morph(here, wanted);
      });
      old.slice(next.childNodes.length).forEach(function (rest) { rest.remove(); });
    }
    function sameAttributes(here, wanted) {
      Array.from(here.attributes).forEach(function (one) {
        if (!wanted.hasAttribute(one.name)) { here.removeAttribute(one.name); }
      });
      Array.from(wanted.attributes).forEach(function (one) {
        if (here.getAttribute(one.name) !== one.value) { here.setAttribute(one.name, one.value); }
      });
    }

    // A whole document or a piece of one: styles first, then the body, without scripts.
    function read(html) {
      var parsed = new DOMParser().parseFromString(html, 'text/html');
      var scripts = Array.from(parsed.querySelectorAll('script'));
      scripts.forEach(function (one) { one.remove(); });
      parsed.head.querySelectorAll('style').forEach(function (one) {
        parsed.body.insertBefore(one, parsed.body.firstChild);
      });
      return { body: parsed.body, scripts: scripts };
    }
    function show(html) {
      var next = read(html);
      sameAttributes(body, next.body);
      morph(body, next.body);
      size();
      return next.scripts;
    }
    function run(html) {
      show(html).forEach(function (script) {
        var type = script.getAttribute('type') || '';
        var real = document.createElement('script');
        if (type) { real.setAttribute('type', type); }
        real.textContent = script.textContent;
        body.appendChild(real);
      });
      tellLoaded();
      requestAnimationFrame(function () {
        requestAnimationFrame(function () { post({ live: 'runs' }); size(); });
      });
    }

    var told = 0;
    function size() {
      var tall = Math.ceil(Math.max(body.getBoundingClientRect().height, body.scrollHeight));
      if (tall !== told) { told = tall; post({ live: 'size', height: tall }); }
    }

    window.addEventListener('message', function (event) {
      if (event.source !== window.parent) { return; }
      var message = event.data || {};
      if (message.look) {
        var root = document.documentElement;
        Object.keys(message.look).forEach(function (name) { root.style.setProperty(name, message.look[name]); });
        root.style.colorScheme = message.scheme;
        root.classList.toggle('still', !!message.still);
        root.classList.toggle('stage', !!message.stage);
      }
      if (typeof message.draft === 'string') { show(message.draft); }
      if (typeof message.run === 'string') { run(message.run); }
    });
    document.addEventListener('readystatechange', function start() {
      if (body || !document.body) { return; }
      body = document.body;
      new ResizeObserver(size).observe(body);
      post({ live: 'ready' });
    });
  }

  // Nothing may be loaded and nothing sent. What the code brings itself is all there is.
  var RULES = "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' blob:; " +
    "style-src 'unsafe-inline'; img-src data: blob:; media-src data: blob:; font-src data:; " +
    "worker-src blob:; form-action 'none'; base-uri 'none'";
  var BASE = ':root{background:var(--bg)}*,::before,::after{box-sizing:border-box}' +
    'body{margin:0;padding:18px;color:var(--text);font:400 16px/1.5 Roboto,system-ui,sans-serif;' +
    'overflow-wrap:anywhere;-webkit-tap-highlight-color:transparent}' +
    'button,input,select,textarea{font:inherit;color:inherit}' +
    // Who holds a button feels how it presses, and does not mark its words.
    'button,summary,label,[role=button]{-webkit-user-select:none;user-select:none}' +
    'svg,img,canvas,video{max-width:100%}' +
    '.stage{display:grid;align-content:safe center;min-height:100vh}' +
    '.still *,.still ::before,.still ::after{animation-duration:1ms!important;' +
    'animation-iteration-count:1!important;transition-duration:1ms!important}';
  function shell(base, more) {
    return '<!doctype html><html><head><meta charset="utf-8">' +
      '<meta http-equiv="Content-Security-Policy" content="' + RULES + '">' +
      '<meta name="viewport" content="width=device-width,initial-scale=1">' +
      '<style>' + (base || BASE) + '</style><script>(' + inside.toString() + ')();' +
      (more ? '(' + more.toString() + ')();' : '') + '</' + 'script></head><body></body></html>';
  }

  /* ---- Mesa's side ------------------------------------------------------ */

  // The colours a live block may use, and what they are here.
  var LOOK = {
    '--bg': '--bg', '--surface': '--s1', '--text': '--on', '--soft': '--soft', '--line': '--line',
    '--accent': '--p', '--on-accent': '--on-p', '--good': '--good', '--bad': '--bad'
  };
  var DRAFT_MS = 160;
  var LOWEST = 72;
  // The code that runs now. It is still there after a restart if it stopped the whole page.
  var RUNNING = 'mesa.live.running';

  var rooms = new Set();
  var stuck = take(RUNNING);
  // How tall a drawing was when its last line came: the finished one takes its place.
  var left = null;

  function take(key) {
    try {
      var value = localStorage.getItem(key);
      localStorage.removeItem(key);
      return value;
    } catch (ignored) { return null; }
  }
  function mark(code) {
    try { localStorage.setItem(RUNNING, sum(code)); } catch (ignored) { /* no storage */ }
  }
  function sum(code) {
    var all = 5381;
    for (var i = 0; i < code.length; i += 1) { all = ((all * 33) ^ code.charCodeAt(i)) >>> 0; }
    return all + ':' + code.length;
  }

  function look(stage) {
    var root = document.documentElement;
    var style = getComputedStyle(root);
    var colours = {};
    Object.keys(LOOK).forEach(function (name) { colours[name] = style.getPropertyValue(LOOK[name]).trim(); });
    return {
      look: colours,
      scheme: root.dataset.theme === 'light' ? 'light' : 'dark',
      still: root.dataset.motion === 'reduced',
      stage: stage
    };
  }

  /* One frame. `host` is where it lives, `code()` what it shows, `draft()` whether that is
     still being written. `events` can bring styles of its own (`base`), a second script for
     the frame (`more`), someone who hears what that one says (`hears`), and colours of its own
     (`plain`). */
  function Room(host, code, draft, events) {
    this.host = host;
    this.code = code;
    this.draft = draft;
    this.events = events;
    this.frame = null;
    this.ready = false;
  }
  Room.prototype.open = function () {
    if (this.frame) { return; }
    var frame = document.createElement('iframe');
    frame.setAttribute('sandbox', 'allow-scripts allow-forms');
    frame.setAttribute('title', this.events.title);
    frame.srcdoc = shell(this.events.base, this.events.more);
    this.frame = frame;
    this.ready = false;
    rooms.add(this);
    this.host.appendChild(frame);
    count();
  };
  Room.prototype.close = function () {
    if (!this.frame) { return; }
    this.frame.remove();
    this.frame = null;
    this.ready = false;
    rooms.delete(this);
    count();
  };
  Room.prototype.say = function (message) {
    if (this.frame && this.frame.contentWindow) { this.frame.contentWindow.postMessage(message, '*'); }
  };
  Room.prototype.fill = function () {
    if (!this.ready || !this.code) { return; }
    var code = this.code();
    if (this.draft()) { this.say({ draft: code }); return; }
    mark(code);
    this.say({ run: code });
  };
  Room.prototype.hear = function (message) {
    if (message.live === 'ready') {
      this.ready = true;
      if (!this.events.plain) { this.say(look(this.events.stage)); }
      this.fill();
      if (this.events.ready) { this.events.ready(); }
    } else if (message.live === 'runs') {
      take(RUNNING);
      this.events.runs();
    } else if (message.live === 'size' && this.events.size) {
      this.events.size(Number(message.height) || 0);
    } else if (message.live === 'fault') {
      this.events.fault(String(message.text || '').slice(0, 300));
    } else if (message.live === 'more' && this.events.hears) {
      this.events.hears(message);
    }
  };

  // Android looks after a page that no longer answers, but only while something runs here.
  function count() {
    var host = window.MesaHaptics;
    if (host && host.live) { try { host.live(rooms.size); } catch (ignored) { /* older shell */ } }
  }

  window.addEventListener('message', function (event) {
    if (!event.data || typeof event.data.live !== 'string') { return; }
    rooms.forEach(function (room) {
      if (room.frame && room.frame.contentWindow === event.source) { room.hear(event.data); }
    });
  });

  var looking = 0;
  new MutationObserver(function () {
    window.clearTimeout(looking);
    looking = window.setTimeout(function () {
      rooms.forEach(function (room) {
        if (!room.events.plain) { room.say(look(room.events.stage)); }
      });
    }, 60);
  }).observe(document.documentElement, {
    attributes: true, attributeFilter: ['data-theme', 'data-motion', 'style']
  });

  /* ---- the card in the answer ------------------------------------------- */

  function icon(path) {
    return '<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" ' +
      'stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + path + '</svg>';
  }
  var ICONS = {
    large: '<path d="M14 4h6v6M20 4l-7 7M10 20H4v-6M4 20l7-7"/>',
    code: '<path d="M8.500 8l-4 4 4 4M15.500 8l4 4-4 4M13.500 6l-3 12"/>',
    save: '<path d="M12 4v11M7.500 10.500L12 15l4.500-4.500M5 19h14"/>'
  };
  function button(name, label) {
    return '<button type="button" class="live-btn" data-live="' + name + '" aria-label="' + label + '">' +
      icon(ICONS[name]) + '</button>';
  }

  function tell(what, title, text) {
    if (typeof window.onMesaLive === 'function') { window.onMesaLive(what, title, text); }
  }

  function Card(block) {
    var card = this;
    this.block = block;
    this.title = block.dataset.title || 'Live';
    this.writing = block.classList.contains('writing');
    var body = document.createElement('div');
    body.className = 'live-body';
    body.innerHTML = '<div class="live-room"></div>' +
      '<div class="live-note" hidden><span></span><button type="button" class="live-help"></button></div>' +
      '<div class="live-bar"><span class="live-name"></span>' +
      button('large', 'Open large') + button('code', 'Show the code') + button('save', 'Save') + '</div>';
    body.querySelector('.live-name').textContent = this.title;
    block.appendChild(body);
    this.body = body;
    this.room = body.querySelector('.live-room');
    this.note = body.querySelector('.live-note');
    this.inner = new Room(this.room, function () { return card.code(); }, function () { return card.writing; }, {
      title: this.title,
      stage: false,
      size: function (tall) {
        card.told = tall;
        if (!card.holds) { card.size(tall); }
      },
      runs: function () {
        card.holds = false;
        if (card.told) { card.size(card.told); }
        card.block.classList.add('runs');
      },
      fault: function (text) { card.fault(text); }
    });
    if (!this.writing && left && left.title === this.title && Date.now() - left.at < 4000) {
      this.size(left.tall);
      left = null;
    }
    if (this.writing) {
      this.watch = new MutationObserver(function () { card.later(); });
      this.watch.observe(block.querySelector('code'), { childList: true, characterData: true, subtree: true });
      this.watch.observe(block, { attributes: true, attributeFilter: ['data-title'] });
    }
    if (!this.writing && stuck && stuck === sum(this.code())) {
      stuck = null;
      this.say('This one stopped Mesa from answering, so it does not start by itself.', 'Run it again', 'again');
    } else {
      sight.observe(block);
    }
  }
  Card.prototype.code = function () { return this.block.querySelector('code').textContent; };
  Card.prototype.later = function () {
    var card = this;
    if (this.timer) { return; }
    this.timer = window.setTimeout(function () {
      card.timer = 0;
      card.title = card.block.dataset.title;
      card.body.querySelector('.live-name').textContent = card.title;
      card.inner.fill();
    }, DRAFT_MS);
  };
  Card.prototype.size = function (tall) {
    var most = Math.round(Math.min(560, window.innerHeight * 0.62));
    // What wants the height of the screen gets a good part of it.
    if (/\b100d?vh\b/.test(this.code())) { tall = most; }
    this.tall = Math.max(LOWEST, Math.min(most, tall));
    this.room.style.height = this.tall + 'px';
    // Who reads the end of the chat stays there while the block grows.
    if (window.mesaBridge) { window.mesaBridge.repinChat(); }
  };
  Card.prototype.fault = function (text) {
    if (this.writing || !this.note.hidden) { return; }
    this.broken = text;
    this.say('Something in it does not work: ' + text.replace(/^Uncaught /, ''), 'Ask to fix it', 'fix');
  };
  Card.prototype.say = function (text, label, what) {
    this.note.firstChild.textContent = text;
    this.note.lastChild.textContent = label;
    this.note.lastChild.dataset.live = what;
    this.note.hidden = false;
  };
  Card.prototype.press = function (what) {
    if (what === 'code') {
      var open = this.block.classList.toggle('shows-code');
      this.body.querySelector('[data-live="code"]').setAttribute('aria-pressed', String(open));
    } else if (what === 'again') {
      this.note.hidden = true;
      sight.observe(this.block);
    } else if (what === 'fix') {
      tell('fix', this.title, this.broken);
    } else {
      tell(what, this.title, this.code());
    }
  };
  Card.prototype.gone = function () {
    if (this.writing) { left = { title: this.title, tall: this.tall || LOWEST, at: Date.now() }; }
    if (this.watch) { this.watch.disconnect(); }
    window.clearTimeout(this.timer);
    sight.unobserve(this.block);
    this.inner.close();
  };

  var cards = new Map();
  // A frame far away from what is seen costs memory and power for nothing.
  var sight = new IntersectionObserver(function (entries) {
    entries.forEach(function (entry) {
      var card = cards.get(entry.target);
      if (!card) { return; }
      if (!entry.isIntersecting) { card.inner.close(); return; }
      // A new frame is empty at first. Until it runs, the card keeps the height it had.
      card.holds = Boolean(card.tall) && !card.writing;
      card.inner.open();
    });
  }, { rootMargin: '900px 0px' });

  function find(node) {
    if (!(node instanceof Element)) { return; }
    if (node.matches('.live-block')) { add(node); }
    node.querySelectorAll('.live-block').forEach(add);
  }
  function add(block) {
    if (!cards.has(block) && block.querySelector('code')) { cards.set(block, new Card(block)); }
  }
  function start() {
    find(document.body);
    new MutationObserver(function (records) {
      cards.forEach(function (card, block) {
        if (!block.isConnected) { cards.delete(block); card.gone(); }
      });
      records.forEach(function (record) { record.addedNodes.forEach(find); });
    }).observe(document.body, { childList: true, subtree: true });
  }
  if (document.body) { start(); } else { document.addEventListener('DOMContentLoaded', start); }

  // Taps on a card belong to it, and not to the message around it.
  document.addEventListener('click', function (event) {
    var target = event.target instanceof Element ? event.target : null;
    var run = target && target.closest('.code-run');
    var block = target && target.closest('.live-block');
    if (!run && !block) { return; }
    event.preventDefault();
    event.stopPropagation();
    if (run) {
      runCode(run.closest('.code-block'));
      return;
    }
    var pressed = target.closest('[data-live]');
    if (pressed && cards.has(block)) { cards.get(block).press(pressed.dataset.live); }
  }, true);
  document.addEventListener('contextmenu', function (event) {
    if (event.target instanceof Element && event.target.closest('.live-body')) {
      event.preventDefault();
      event.stopPropagation();
    }
  }, true);

  // A block of ordinary HTML or SVG code becomes a live one.
  function runCode(from) {
    var code = from.querySelector('pre code').textContent;
    var named = /<title>([^<]{1,60})<\/title>/i.exec(code);
    var block = document.createElement('div');
    block.className = 'live-block';
    block.dataset.title = named ? named[1].trim() : 'Preview';
    var pre = document.createElement('pre');
    pre.className = 'live-code';
    pre.appendChild(document.createElement('code')).textContent = code;
    block.appendChild(pre);
    from.replaceWith(block);
  }

  /* ---- the large view --------------------------------------------------- */

  var staged = null;
  function stage(id, code) {
    var host = document.getElementById(id);
    if (!host) { return; }
    if (staged && staged.host === host && staged.shows === code) { return; }
    var before = staged && staged.host === host ? staged : null;
    if (staged && !before) { staged.close(); }
    var room = new Room(host, function () { return code; }, function () { return false; }, {
      title: 'Live',
      stage: true,
      runs: function () {
        room.frame.classList.add('runs');
        // The one before it stays until this one can be seen.
        if (before) { window.setTimeout(function () { before.close(); }, 220); }
      },
      // The card in the chat tells it.
      fault: function () {}
    });
    room.shows = code;
    staged = room;
    room.open();
  }
  function unstage() {
    if (staged) { staged.close(); }
    staged = null;
  }

  window.mesaLive = { stage: stage, unstage: unstage, Room: Room };
}());

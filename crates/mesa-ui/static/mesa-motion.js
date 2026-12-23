/*
 * Movement that needs more than a style rule: things that leave, cards that open into a
 * page, sideways swipes, and the height of the floating dock.
 */

// A closed sheet or menu is removed at once. A short-lived copy finishes the way out.
(function leaving() {
  'use strict';
  var SEL = '.sheet, .scrim, .popover, .pop-scrim, .action-sheet';
  // A detached scroller reports zero. Remember its position until exit.
  var offsets = new WeakMap();
  var scrollers = '.sheet-body, .pop-body';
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
    // Beside the page, where the same colours apply.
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

// Views with a single scroll host move only when their depth changes. Streaming answers and
// edits to a filter leave the screen still.
(function detailMotion() {
  'use strict';
  var attribute = 'data-nav-depth';
  var moving = new Map();
  function token(name) {
    return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || 'ease-out';
  }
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
      var animation = node.animate([
        { opacity: 0, translate: (after > before ? 48 : -28) + 'px 0' },
        { opacity: 1, offset: 0.45 },
        { opacity: 1, translate: '0 0' }
      ], { duration: 440, easing: token('--glide') });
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

// Haptics go to the phone itself.
(function touch() {
  'use strict';
  function haptic(kind) {
    try {
      if (window.MesaHaptics) { window.MesaHaptics.tick(kind || 'tap'); }
    } catch (ignored) { /* the host may not expose haptics */ }
  }
  if (window.mesaBridge) { window.mesaBridge.haptic = haptic; }
}());

/* ---- swipe the page sideways to switch tabs ---- */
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
    el.style.transition = animate ? 'translate 0.45s var(--spring)' : '';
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
    if (event.animationName === 'tab-out') {
      event.target.style.removeProperty('--swipe-origin');
    }
  });
  document.addEventListener('touchend', function (event) { finish(event, false); }, { passive: true });
  document.addEventListener('touchcancel', function (event) { finish(event, true); }, { passive: true });
}());

// What scrolls ends above the dock, however tall the composer has grown.
(function dockHeight() {
  'use strict';
  var root = document.documentElement;
  var watched = null;
  var known = 0;
  var observer = new ResizeObserver(function () {
    if (!watched || !watched.isConnected) { return; }
    var height = Math.ceil(watched.offsetHeight + 10 + parseFloat(
      getComputedStyle(root).getPropertyValue('--sab')) || 0);
    if (height === known) { return; }
    known = height;
    root.style.setProperty('--dock', height + 'px');
    if (window.mesaBridge) { window.mesaBridge.repinChat(); }
  });
  function look() {
    var bar = document.querySelector('.dock-bar');
    if (bar === watched) { return; }
    if (watched) { observer.unobserve(watched); }
    watched = bar;
    if (bar) { observer.observe(bar); }
  }

  // The landscape stands still behind the home page and moves back behind the others.
  function home() {
    var app = document.querySelector('.app');
    var at = !app || app.classList.contains('home') ? '1' : '0';
    if (root.dataset.home !== at) { root.dataset.home = at; }
  }
  function start() {
    var main = document.getElementById('main') || document.body;
    new MutationObserver(function (records) {
      for (var i = 0; i < records.length; i++) {
        var node = records[i].target;
        if (records[i].type === 'childList' ||
            (node.classList && node.classList.contains('app'))) { look(); home(); return; }
      }
    }).observe(main, { childList: true, attributes: true, attributeFilter: ['class'], subtree: true });
    look();
  }
  if (document.body) { start(); } else { document.addEventListener('DOMContentLoaded', start); }
}());

// A sheet is as tall as its page. When another page makes it taller or shorter, its upper
// edge glides there and its lower edge stays where it is.
(function sheetHeights() {
  'use strict';
  var known = new Map();
  var moving = new WeakSet();
  var glide = new ResizeObserver(function (entries) {
    entries.forEach(function (entry) {
      var sheet = entry.target;
      if (!sheet.isConnected) { glide.unobserve(sheet); known.delete(sheet); return; }
      // These sizes come from the movement itself.
      if (moving.has(sheet)) { return; }
      var now = sheet.offsetHeight;
      var before = known.get(sheet);
      known.set(sheet, now);
      var typing = document.documentElement.dataset.ime === 'open';
      if (before === undefined || Math.abs(now - before) < 24 || typing ||
          document.documentElement.dataset.motion === 'reduced') { return; }
      var easing = getComputedStyle(document.documentElement).getPropertyValue('--glide').trim();
      moving.add(sheet);
      var way = sheet.animate([{ height: before + 'px' }, { height: now + 'px' }],
        { duration: 380, easing: easing || 'ease-out' });
      way.onfinish = way.oncancel = function () {
        moving.delete(sheet);
        known.set(sheet, sheet.offsetHeight);
      };
    });
  });
  new MutationObserver(function (records) {
    for (var i = 0; i < records.length; i++) {
      var added = records[i].addedNodes;
      for (var j = 0; j < added.length; j++) {
        var node = added[j];
        if (node instanceof Element && node.matches('.sheet:not(.leaving)')) { glide.observe(node); }
      }
    }
  }).observe(document.documentElement, { childList: true, subtree: true });
}());

// A tapped chat opens out of its own card. Only a plain panel grows, on the graphics chip,
// so it stays smooth while the page behind it is still being built.
(function cardOpens() {
  'use strict';
  var FRESH_MS = 700;
  var tapped = null;
  document.addEventListener('click', function (event) {
    var card = event.target && event.target.closest
      ? event.target.closest('.home-card .list-row, .recents-paper .list-row, .search-hit') : null;
    if (!card) { return; }
    tapped = { box: card.getBoundingClientRect(), at: event.timeStamp };
  }, true);

  function open() {
    var from = tapped;
    tapped = null;
    if (!from || performance.now() - from.at > FRESH_MS ||
        document.documentElement.dataset.motion === 'reduced') { return; }
    var app = document.querySelector('.app');
    var stage = document.querySelector('.stage');
    if (!app || !stage) { return; }
    var full = app.getBoundingClientRect();
    var panel = document.createElement('div');
    panel.className = 'opening-card';
    app.insertBefore(panel, stage);
    var easing = getComputedStyle(document.documentElement).getPropertyValue('--glide').trim() || 'ease-out';
    var animation = panel.animate([
      {
        opacity: 0,
        transform: 'translate(' + (from.box.left - full.left) + 'px,' + (from.box.top - full.top) + 'px) ' +
          'scale(' + from.box.width / full.width + ',' + from.box.height / full.height + ')'
      },
      { opacity: 1, offset: 0.18 },
      { opacity: 1, transform: 'none' }
    ], { duration: 480, easing: easing });
    animation.onfinish = animation.oncancel = function () { panel.remove(); };
  }
  new MutationObserver(function (records) {
    for (var i = 0; i < records.length; i++) {
      // The chat pane came to the front, or its home page made room for a chat.
      if (records[i].attributeName === 'data-chat') { open(); return; }
    }
  }).observe(document.documentElement, { attributes: true, attributeFilter: ['data-chat'], subtree: true });
}());

// The app calls this when the user comes back to it. Android may have thrown the drawn page away
// meanwhile, and a page that changes nothing sends no new one: so change what nobody can see.
(function drawAgain() {
  'use strict';
  var dot = null;
  window.mesaDrawAgain = function () {
    if (!dot || !dot.isConnected) {
      dot = document.createElement('i');
      dot.setAttribute('aria-hidden', 'true');
      dot.style.cssText = 'position:fixed;left:0;top:0;width:1px;height:1px;pointer-events:none;background:currentColor;opacity:0.01';
      document.body.append(dot);
    }
    var left = 4;
    (function step() {
      dot.style.opacity = left % 2 ? '0.02' : '0.01';
      left -= 1;
      if (left > 0) { window.requestAnimationFrame(step); }
    }());
  };
}());

// A picture over the whole screen: two fingers zoom it, two taps too, one finger moves it, and
// a pull down closes it.
(function pictures() {
  'use strict';
  var MOST = 6;
  var CLOSE_PX = 110;
  var TWICE_MS = 280;

  window.mesaPicture = function (id) {
    var view = document.getElementById(id);
    var picture = view && view.querySelector('.picture');
    if (!picture || view.dataset.ready) { return; }
    view.dataset.ready = '1';
    var fingers = new Map();
    var at = { x: 0, y: 0, zoom: 1 };
    var before = null;
    var tapped = 0;
    var moved = false;

    function show(springs) {
      picture.style.transition = springs ? 'translate .35s var(--spring), scale .35s var(--spring)' : 'none';
      picture.style.translate = at.x + 'px ' + at.y + 'px';
      picture.style.scale = String(at.zoom);
      view.style.setProperty('--gone', at.zoom === 1 ? Math.min(1, Math.max(0, at.y) / 400) : 0);
    }
    // The picture never leaves an empty edge when it is larger than the screen.
    function hold() {
      var x = Math.max(0, (picture.offsetWidth * at.zoom - view.clientWidth) / 2);
      var y = Math.max(0, (picture.offsetHeight * at.zoom - view.clientHeight) / 2);
      at.x = Math.max(-x, Math.min(x, at.x));
      at.y = Math.max(-y, Math.min(y, at.y));
    }
    function middle() {
      var all = Array.from(fingers.values());
      var one = all[0];
      var two = all[1] || one;
      return {
        x: (one.x + two.x) / 2 - view.clientWidth / 2,
        y: (one.y + two.y) / 2 - view.clientHeight / 2,
        wide: Math.hypot(one.x - two.x, one.y - two.y), count: all.length
      };
    }
    function zoomAt(point, zoom) {
      zoom = Math.max(1, Math.min(MOST, zoom));
      at.x = point.x - (point.x - at.x) * zoom / at.zoom;
      at.y = point.y - (point.y - at.y) * zoom / at.zoom;
      at.zoom = zoom;
    }

    view.addEventListener('pointerdown', function (event) {
      if (event.target.closest('button')) { return; }
      fingers.set(event.pointerId, { x: event.clientX, y: event.clientY });
      if (fingers.size === 1) { moved = false; }
      before = middle();
    });
    view.addEventListener('pointermove', function (event) {
      var finger = fingers.get(event.pointerId);
      if (!finger) { return; }
      moved = moved || Math.hypot(event.clientX - finger.x, event.clientY - finger.y) > 6;
      finger.x = event.clientX;
      finger.y = event.clientY;
      if (!moved) { return; }
      var now = middle();
      if (now.count > 1 && before.wide > 0) { zoomAt(before, at.zoom * now.wide / before.wide); }
      at.x += now.x - before.x;
      at.y += now.y - before.y;
      if (at.zoom === 1) { at.x = 0; }
      before = now;
      show(false);
    });
    function up(event) {
      if (!fingers.delete(event.pointerId)) { return; }
      if (fingers.size) { before = middle(); return; }
      if (at.zoom === 1 && at.y > CLOSE_PX && event.type === 'pointerup') {
        view.querySelector('.away').click();
        return;
      }
      if (!moved && event.type === 'pointerup') {
        var twice = event.timeStamp - tapped < TWICE_MS;
        tapped = twice ? 0 : event.timeStamp;
        if (twice) { zoomAt(before, at.zoom > 1 ? 1 : 2.5); }
      }
      hold();
      show(true);
    }
    view.addEventListener('pointerup', up);
    view.addEventListener('pointercancel', up);
  };
}());

// The list of the work: a step that changes its place slides there, and the user can drag it.
(function workRows() {
  'use strict';
  // How long a dropped step waits for the model to change the list.
  var WAITS_MS = 30000;
  var places = new WeakMap();
  var drag = null;
  var waiting = 0;

  function moves() { return document.documentElement.dataset.motion !== 'reduced'; }
  function easing() {
    return getComputedStyle(document.documentElement).getPropertyValue('--spring').trim() || 'ease-out';
  }
  function settle(box) {
    window.clearTimeout(waiting);
    Array.from(box.children).forEach(function (row) {
      var was = places.get(row);
      row.style.translate = '';
      var is = row.offsetTop;
      places.set(row, is);
      if (was === undefined || was === is || !moves()) { return; }
      row.animate([{ translate: '0 ' + (was - is) + 'px' }, { translate: '0 0' }],
        { duration: 480, easing: easing() });
    });
  }
  new MutationObserver(function (records) {
    var boxes = new Set();
    records.forEach(function (record) {
      if (record.target instanceof Element && record.target.classList.contains('work-rows')) {
        boxes.add(record.target);
      }
      record.addedNodes.forEach(function (node) {
        if (!(node instanceof Element) || !/work-/.test(node.className)) { return; }
        var box = node.matches('.work-rows') ? node : node.querySelector('.work-rows');
        if (box) { boxes.add(box); }
      });
    });
    if (!drag) { boxes.forEach(settle); }
  }).observe(document.documentElement, { childList: true, subtree: true });

  // The first place that is free: below what is done and what runs now.
  function first(rows) {
    return rows.reduce(function (free, row, at) {
      return row.classList.contains('later') ? free : at + 1;
    }, 0);
  }

  document.addEventListener('pointerdown', function (event) {
    var grip = event.target instanceof Element ? event.target.closest('.work-grip') : null;
    if (!grip || drag) { return; }
    event.preventDefault();
    settle(grip.closest('.work-rows'));
    var row = grip.closest('.work-row');
    var rows = Array.from(row.parentElement.children);
    drag = {
      id: event.pointerId, row: row, rows: rows, from: rows.indexOf(row), to: rows.indexOf(row),
      y0: event.clientY, tops: rows.map(function (one) { return one.offsetTop; }), tall: row.offsetHeight
    };
    grip.setPointerCapture(event.pointerId);
    row.classList.add('dragged');
  }, true);

  document.addEventListener('pointermove', function (event) {
    if (!drag || event.pointerId !== drag.id) { return; }
    var last = drag.tops[drag.tops.length - 1];
    var free = drag.tops[Math.min(first(drag.rows), drag.from)];
    var top = Math.max(free, Math.min(last, drag.tops[drag.from] + event.clientY - drag.y0));
    drag.row.style.translate = '0 ' + (top - drag.tops[drag.from]) + 'px';
    var to = 0;
    drag.tops.forEach(function (other, at) {
      if (at !== drag.from && other + (at > drag.from ? -1 : 1) * drag.tall / 2 < top) { to += 1; }
    });
    drag.to = to;
    drag.rows.forEach(function (row, at) {
      if (at === drag.from) { return; }
      var shift = at > drag.from && at <= to ? -drag.tall : at < drag.from && at >= to ? drag.tall : 0;
      row.style.translate = shift ? '0 ' + shift + 'px' : '';
    });
  }, true);

  function drop(event) {
    if (!drag || event.pointerId !== drag.id) { return; }
    var done = drag;
    drag = null;
    done.row.classList.remove('dragged');
    // The step may have begun while it was held.
    if (event.type === 'pointercancel' || done.to < first(done.rows)) { done.to = done.from; }
    var box = done.row.parentElement;
    if (done.to === done.from || !box) {
      done.rows.forEach(function (row) { row.style.translate = ''; });
      return;
    }
    // It stays where it was dropped until the model has changed its list.
    done.row.style.translate = '0 ' + (done.tops[done.to] - done.tops[done.from]) + 'px';
    done.rows.forEach(function (row) {
      places.set(row, row.offsetTop + (parseFloat(row.style.translate.split(' ')[1]) || 0));
    });
    waiting = window.setTimeout(function () { if (box.isConnected) { settle(box); } }, WAITS_MS);
    if (typeof window.onMesaWorkMoved === 'function') { window.onMesaWorkMoved(done.from, done.to); }
  }
  document.addEventListener('pointerup', drop, true);
  document.addEventListener('pointercancel', drop, true);
}());

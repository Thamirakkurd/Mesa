/*
 * Draft UI: the gap in the page behind which an app or a website is live.
 *
 * Android draws both below this page (`LiveStage.kt`). It has to know where the gap is, and what
 * of the page lies above it, so that each touch goes to the right one.
 */
(function stage() {
  'use strict';

  var LOOK_MS = 150;
  var host = null;
  var timer = 0;
  var sent = '';
  var watcher = null;

  function edges(box) {
    return [box.left, box.top, box.right, box.bottom].map(function (edge) { return edge.toFixed(1); }).join(',');
  }

  // Everything in Draft UI but the gap itself, and what the rest of Mesa has put above Draft UI.
  function above(gap) {
    var view = host.parentElement;
    var parts = Array.from(view.children).filter(function (part) { return part !== host; });
    for (var next = view.nextElementSibling; next; next = next.nextElementSibling) { parts.push(next); }
    return parts.map(function (part) { return part.getBoundingClientRect(); }).filter(function (box) {
      return box.width > 0 && box.height > 0 && box.right > gap.left && box.left < gap.right &&
        box.bottom > gap.top && box.top < gap.bottom;
    });
  }

  function look() {
    if (!host || !host.isConnected) { return; }
    // The keyboard is there for the app or website, not for this page. Then the gap ends above it.
    var root = document.documentElement;
    var types = root.dataset.ime === 'open' && root.dataset.gap === 'open' && !document.hasFocus();
    if (types !== (root.dataset.gapTypes === 'on')) { root.dataset.gapTypes = types ? 'on' : 'off'; }
    var gap = host.getBoundingClientRect();
    var covers = above(gap).map(edges).join(';');
    var place = edges(gap) + ' ' + covers;
    if (place === sent || !window.MesaStage) { return; }
    sent = place;
    window.MesaStage.place(gap.left, gap.top, gap.right, gap.bottom, covers);
  }

  function open(id) {
    close();
    host = document.getElementById(id);
    if (!host) { return; }
    watcher = new MutationObserver(look);
    watcher.observe(host.parentElement, { childList: true });
    timer = window.setInterval(look, LOOK_MS);
    look();
  }

  // Whether one can see through the gap. Before that, the page shows how far things are.
  function show(isOpen) {
    document.documentElement.dataset.gap = isOpen ? 'open' : 'closed';
    look();
  }

  function close() {
    if (watcher) { watcher.disconnect(); }
    window.clearInterval(timer);
    watcher = null;
    host = null;
    sent = '';
    show(false);
  }

  window.mesaStage = {
    open: open,
    show: show,
    close: close,
    // Android says that the user has touched what is live.
    touched: function () {
      if (window.onMesaDraft) { window.onMesaDraft('away', '', ''); }
    }
  };
}());

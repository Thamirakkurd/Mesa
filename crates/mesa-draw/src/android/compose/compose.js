/*
 * What a Compose app needs besides its styles: pages that are swiped, menus beside what they
 * belong to, the wave of a touch. It runs in the closed frame of `mesa-draft.js`.
 */
(function compose() {
  'use strict';

  /* ---- pages to swipe ---- */

  function sizeOf(pages) {
    var first = pages.firstElementChild;
    var down = pages.classList.contains('down');
    if (!first) { return 1; }
    var next = first.nextElementSibling;
    if (next) { return down ? next.offsetTop - first.offsetTop : next.offsetLeft - first.offsetLeft; }
    return (down ? pages.clientHeight : pages.clientWidth) || 1;
  }
  function pageOf(pages) {
    var at = pages.classList.contains('down') ? pages.scrollTop : pages.scrollLeft;
    return Math.round(Math.abs(at) / sizeOf(pages));
  }
  // The app can choose a page itself, for example with a tab.
  function follow(pages, soft) {
    var wanted = Number(pages.getAttribute('data-page')) || 0;
    pages.shown = wanted;
    if (pageOf(pages) === wanted) { return; }
    var to = wanted * sizeOf(pages);
    var down = pages.classList.contains('down');
    pages.moving = Date.now() + (soft ? 700 : 60);
    pages.scrollTo({ left: down ? 0 : to, top: down ? to : 0, behavior: soft ? 'smooth' : 'instant' });
  }
  function told(pages) {
    var page = pageOf(pages);
    if (page === pages.shown || Date.now() < pages.moving) { return; }
    pages.shown = page;
    // An event like that of a field, so that the frame sends it on.
    pages.value = String(page);
    pages.dispatchEvent(new Event('change', { bubbles: false }));
  }
  document.addEventListener('scroll', function (event) {
    var pages = event.target;
    if (!pages.classList || !pages.classList.contains('pages')) { return; }
    window.clearTimeout(pages.rests);
    pages.rests = window.setTimeout(function () { told(pages); }, 90);
  }, { capture: true, passive: true });

  /* ---- a finger that pulls: bars that hide and come back ---- */

  var last = 0;
  var sum = 0;
  var sent = 0;
  function pull(target, by) {
    sum += by;
    var on = target && target.closest && target.closest('[data-pull]');
    if (!on || Math.abs(sum) < 9 || Date.now() - sent < 110) { return; }
    sent = Date.now();
    on.value = String(Math.round(sum));
    sum = 0;
    on.dispatchEvent(new Event('change', { bubbles: false }));
  }
  document.addEventListener('touchstart', function (event) {
    last = event.touches[0].clientY;
    sum = 0;
  }, { passive: true });
  document.addEventListener('touchmove', function (event) {
    var y = event.touches[0].clientY;
    pull(event.target, y - last);
    last = y;
  }, { passive: true });
  document.addEventListener('wheel', function (event) { pull(event.target, -event.deltaY); }, { passive: true });

  /* ---- menus beside what they belong to ---- */

  function put(above) {
    var mark = document.querySelector('[data-mark="' + above.getAttribute('data-at') + '"]');
    var on = above.querySelector(':scope > .on');
    if (!mark || !on) { return; }
    var from = mark.parentElement.getBoundingClientRect();
    var size = on.getBoundingClientRect();
    var left = Math.min(from.left, window.innerWidth - size.width - 8);
    var top = from.bottom + size.height > window.innerHeight - 8 ? from.top - size.height : from.bottom;
    if (above.classList.contains('popup')) { top = from.top; }
    on.style.left = Math.max(8, left) + 'px';
    on.style.top = Math.max(8, Math.min(top, window.innerHeight - size.height - 8)) + 'px';
  }

  /* ---- after each drawing ---- */

  function look(changes) {
    var seen = new Set();
    changes.forEach(function (change) {
      if (change.type === 'attributes') { seen.add(change.target); return; }
      change.addedNodes.forEach(function (node) {
        if (node.nodeType !== 1) { return; }
        if (node.matches('.pages')) { follow(node, false); }
        node.querySelectorAll('.pages').forEach(function (one) { follow(one, false); });
      });
    });
    seen.forEach(function (pages) {
      if (Number(pages.getAttribute('data-page')) !== pages.shown) { follow(pages, true); }
    });
    document.querySelectorAll('.above[data-at]').forEach(put);
  }
  new MutationObserver(look).observe(document.documentElement, {
    childList: true, subtree: true, attributes: true, attributeFilter: ['data-page']
  });

  /* ---- touches ---- */

  document.addEventListener('pointerdown', function (event) {
    var on = event.target.closest && event.target.closest('.tap');
    if (!on) { return; }
    var box = on.getBoundingClientRect();
    var size = 2 * Math.max(box.width, box.height);
    var waves = document.createElement('div');
    var wave = document.createElement('div');
    waves.className = 'waves';
    wave.className = 'wave';
    wave.style.cssText = 'width:' + size + 'px;height:' + size + 'px;left:' + (event.clientX - box.left - size / 2) +
      'px;top:' + (event.clientY - box.top - size / 2) + 'px';
    waves.appendChild(wave);
    on.appendChild(waves);
    window.setTimeout(function () { waves.remove(); }, 520);
  }, { passive: true });
  // Only the button that ends typing counts, and it takes the keyboard away.
  document.addEventListener('keydown', function (event) {
    if (event.key === 'Enter' && event.target.dataset && event.target.dataset.done) { event.target.blur(); }
  });
}());

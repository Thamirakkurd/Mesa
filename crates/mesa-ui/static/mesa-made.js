/*
 * Pictures, short videos and 3D models that a model made and names in its answer, and all of them
 * that a project has.
 *
 * The renderer writes `.made[data-file]`. When one comes near the screen, this script asks the
 * engine for the file, piece by piece, and puts it there. A tap opens it large; a tap on a
 * `.file-link` opens that file. Nothing here comes from the network.
 */
(function made() {
  'use strict';

  var NEAR = '700px 0px';
  // A file can come a moment after its name.
  var TRIES_MS = [1500, 6000];
  // Look again whether a file has changed, but not for each word that is written.
  var FRESH_MS = 4000;
  var MOST_FILES = 40;
  var MOST_BYTES = 160 * 1024 * 1024;
  // Longer ones wait for a tap.
  var SHORT_S = 25;

  // By path: { url, mime, size, stamp, parts, got, asked, tries, waits: [what to do then] }
  var files = new Map();

  // Use the same scoped key on the wire and in the blob cache. A late
  // piece or retry must never resolve relative to whichever chat is now open.
  function key(card) {
    var owner = card.closest('[data-made-scope]');
    var path = card.dataset.file;
    if (!owner || path.startsWith('sent:')) { return path; }
    return owner.dataset.madeScope + path;
  }

  function ask(what, path, extra) {
    if (window.onMesaMade) { window.onMesaMade(what, path, String(extra || '')); }
  }
  function read(path, file) {
    ask('read', path, file.got + ' ' + (file.got ? 0 : file.stamp || 0));
  }

  /* Have the file at `path`, and then call `done` with it, or with nothing. */
  function have(path, done, tapped) {
    var file = files.get(path);
    if (!file) {
      file = { got: 0, parts: [], tries: 0, waits: [] };
      files.set(path, file);
    } else {
      // The last used one is the last to go.
      files.delete(path);
      files.set(path, file);
    }
    if (tapped) { file.tapped = true; }
    if (file.url && Date.now() - file.asked < FRESH_MS) { done(file); return; }
    if (file.url) { done(file); }
    file.waits.push(done);
    if (file.waits.length > 1) { return; }
    file.asked = Date.now();
    file.got = 0;
    file.parts = [];
    read(path, file);
  }

  function finish(file, there) {
    var waits = file.waits;
    file.waits = [];
    waits.forEach(function (done) { done(there ? file : null); });
  }

  /* A piece of a file, from the engine. */
  window.mesaMade = {
    take: function (path, mime, size, stamp, at, bytes) {
      var file = files.get(path);
      if (!file || !file.waits.length) { return; }
      if (!size) {
        // A deliberate tap needs immediate feedback. Only auto-previews retry.
        var wait = file.tapped ? 0 : TRIES_MS[file.tries];
        file.tries += 1;
        if (wait && !file.url) {
          window.setTimeout(function () { read(path, file); }, wait);
        } else {
          files.delete(path);
          finish(file, false);
        }
        return;
      }
      if (file.url && file.stamp === stamp && !bytes.length) { finish(file, true); return; }
      // It was changed while it came: begin again.
      if (at !== file.got || (file.got && file.stamp !== stamp)) {
        file.got = 0;
        file.parts = [];
        file.stamp = 0;
        read(path, file);
        return;
      }
      file.stamp = stamp;
      file.parts.push(bytes);
      file.got += bytes.length;
      if (file.got < size && bytes.length) { read(path, file); return; }
      var old = file.url;
      file.url = URL.createObjectURL(new Blob(file.parts, { type: mime }));
      file.mime = mime;
      file.size = size;
      file.parts = [];
      file.got = 0;
      file.tries = 0;
      finish(file, true);
      if (old) {
        document.querySelectorAll('.made').forEach(function (card) {
          if (key(card) === path) { fill(card, file); }
        });
        URL.revokeObjectURL(old);
      }
      tidy(path);
    },
    url: function (path) { return (files.get(path) || {}).url || ''; },
    // A 3D model that is on the page already, large.
    turn: function (id, path) {
      var host = document.getElementById(id);
      var file = files.get(path);
      if (host && file && file.url) { window.mesaModel.open(host, file.url, path.split('/').pop()); }
    }
  };

  // Those that nobody sees make room.
  function tidy(latest) {
    var bytes = 0;
    files.forEach(function (file) { bytes += file.size || 0; });
    files.forEach(function (file, path) {
      if (files.size <= MOST_FILES && bytes <= MOST_BYTES) { return; }
      // The viewer mounts on the next render, after the file arrives.
      if (path === latest) { return; }
      // Idle sound rows can fetch their bytes again on tap.
      var used = '[src="' + file.url + '"], .playing[data-sound="' + file.url + '"]';
      if (!file.url || file.waits.length || document.querySelector(used)) { return; }
      URL.revokeObjectURL(file.url);
      files.delete(path);
      bytes -= file.size;
    });
  }

  /* ---- in the answer ---------------------------------------------------- */

  function calm() { return document.documentElement.dataset.motion === 'reduced'; }

  // For the small picture of a 3D model, in the points of a sharp screen.
  var STILL = { width: 1040, height: 860 };

  /* `mesa-model.js` draws a picture of it. The same bytes are drawn once. */
  function still(file) {
    if (file.drawn !== file.stamp) {
      file.drawn = file.stamp;
      file.still = window.mesaModel.still(file.url, STILL.width, STILL.height);
    }
    return file.still;
  }

  function fill(card, file) {
    if (card.dataset.kind === 'sound') { window.mesaSound.show(card, file); return; }
    if (card.dataset.kind !== 'model') { place(card, file.url); return; }
    still(file).then(function (picture) {
      if (!card.isConnected) { return; }
      place(card, picture.url);
      // Among all files of a project there is a line for it.
      var about = card.parentElement.querySelector('.asset-facts');
      if (about) { about.textContent = window.mesaModel.counted(picture.triangles); }
    }).catch(function (error) {
      console.warn('model:', error);
      // Its name stays. A tap opens it in another app.
      card.classList.add('plain');
    });
  }

  function place(card, url) {
    var video = card.dataset.kind === 'video';
    var shown = card.querySelector('img, video');
    if (shown && shown.src === url) { return; }
    if (shown) { shown.remove(); }
    var piece = document.createElement(video ? 'video' : 'img');
    if (video) {
      piece.muted = true;
      piece.loop = true;
      piece.playsInline = true;
      piece.preload = 'metadata';
      // The card says what it is.
      piece.setAttribute('aria-hidden', 'true');
      piece.addEventListener('loadedmetadata', function () {
        var short = piece.duration <= SHORT_S && !calm();
        card.classList.toggle('long', !short);
        if (short) { playing.observe(piece); } else { piece.currentTime = Math.min(0.1, piece.duration / 2); }
      });
    } else {
      piece.alt = card.getAttribute('aria-label') || '';
      piece.draggable = false;
      piece.decoding = 'async';
    }
    piece.addEventListener('error', function () { gone(card); });
    piece.src = url;
    card.insertBefore(piece, card.firstChild);
    card.classList.add('there');
  }

  function gone(card) {
    card.classList.remove('there');
    if (card.dataset.sure) { card.classList.add('gone'); } else { card.remove(); }
  }

  // An answer often shows a picture and names its file once more.
  function isAgain(card) {
    if (card.dataset.sure) { return false; }
    var answer = card.closest('.msg-assistant') || document.body;
    var same = Array.from(answer.querySelectorAll('.made')).filter(function (one) {
      return one.dataset.file === card.dataset.file;
    });
    return same[0] !== card || same.some(function (one) { return one.dataset.sure; });
  }

  var near = new IntersectionObserver(function (entries) {
    entries.forEach(function (entry) {
      if (!entry.isIntersecting) { return; }
      var card = entry.target;
      near.unobserve(card);
      if (isAgain(card)) { card.remove(); return; }
      var path = key(card);
      have(path, function (file) {
        if (!card.isConnected || key(card) !== path) { return; }
        if (file) { fill(card, file); } else if (!card.classList.contains('there')) { gone(card); }
      });
    });
  }, { rootMargin: NEAR });

  // Only what is seen moves.
  var playing = new IntersectionObserver(function (entries) {
    entries.forEach(function (entry) {
      var video = entry.target;
      if (!video.isConnected) { playing.unobserve(video); return; }
      if (entry.isIntersecting) { video.play().catch(function () {}); } else { video.pause(); }
    });
  }, { threshold: 0.4 });

  function find(node) {
    if (!(node instanceof Element)) { return; }
    var all = Array.from(node.querySelectorAll('.made'));
    if (node.matches('.made')) { all.push(node); }
    all.forEach(function (card) {
      var file = files.get(key(card));
      // While the answer grows it is written again and again: what is there stays there.
      if (file && file.url && !isAgain(card)) { fill(card, file); }
      near.observe(card);
    });
  }
  function start() {
    find(document.body);
    new MutationObserver(function (records) {
      records.forEach(function (record) { record.addedNodes.forEach(find); });
    }).observe(document.body, { childList: true, subtree: true });
  }
  if (document.body) { start(); } else { document.addEventListener('DOMContentLoaded', start); }

  /* ---- a tap ------------------------------------------------------------ */

  function kindOf(path) {
    if (/\.(jpe?g|png|gif|webp|avif|svg|bmp)$/i.test(path)) { return 'picture'; }
    if (/\.glb$/i.test(path)) { return 'model'; }
    return /\.(mp4|m4v|webm|mov)$/i.test(path) ? 'video' : '';
  }
  // Once, although a file that is there already is looked at again.
  function haveOnce(path, done) {
    var called = false;
    have(path, function (file) {
      if (called) { return; }
      called = true;
      done(file);
    }, true);
  }
  // Also for the list of files.
  window.mesaMade.open = function (path, card) {
    var kind = kindOf(path);
    if (!kind) { ask('open', path); return; }
    haveOnce(path, function (file) {
      if (card && (!card.isConnected || key(card) !== path)) { return; }
      ask(file ? 'large' : 'open', path, kind);
    });
  };
  // A video that was sent. It can be long, so one sees that it comes.
  function openSent(card) {
    var path = card.dataset.file;
    if (card.classList.contains('comes')) { return; }
    card.classList.add('comes');
    haveOnce(path, function (file) {
      card.classList.remove('comes');
      if (card.isConnected) { ask(file ? 'large' : 'open', path, 'video'); }
    });
  }
  var soundRequest = 0;
  function play(card) {
    var path = key(card);
    var turn = ++soundRequest;
    if (card.dataset.sound && card.dataset.sound === window.mesaMade.url(path)) {
      window.mesaSound.toggle(card, path);
      return;
    }
    card.setAttribute('aria-busy', 'true');
    haveOnce(path, function (file) {
      card.removeAttribute('aria-busy');
      if (turn !== soundRequest || !card.isConnected || key(card) !== path) { return; }
      if (!file) { ask('open', path, 'sound'); return; }
      fill(card, file);
      window.mesaSound.toggle(card, path);
    });
  }

  // These taps belong to the file, and not to the message around it.
  document.addEventListener('click', function (event) {
    var target = event.target instanceof Element ? event.target : null;
    var file = target && target.closest('.made, .file-link, .sent-video[data-file]');
    var link = target && target.closest('a[href^="http://localhost"], a[href^="http://127.0.0.1"]');
    if (!file && !link) { return; }
    event.preventDefault();
    event.stopPropagation();
    if (file && file.dataset.action === 'save') {
      ask('save', key(file));
    } else if (file && file.dataset.kind === 'sound') {
      play(file);
    } else if (file && file.classList.contains('sent-video')) {
      openSent(file);
    } else if (file) {
      window.mesaMade.open(key(file), file);
    } else {
      ask('server', link.getAttribute('href'));
    }
  }, true);
})();

/*
 * The landscape behind Mesa, and the colours that the whole app takes from it.
 *
 * Runs in <head>, before the app loads, so the first frame already has both. Every shape is
 * written as lightness, colourfulness and a turn of the hue, never as a fixed colour: the
 * same drawing works in the colour of any wallpaper.
 */
(function () {
  'use strict';

  var SCENES = {
    plum: {
      hue: 345,
      sky: [[0.278, 0.084, -22, 0], [0.554, 0.157, 8, 36], [0.79, 0.126, 56, 62], [0.899, 0.083, 89, 75]],
      shapes: [
        [[0.927, 0.068, 96], 'M230 392a62 62 0 1 0 124 0a62 62 0 1 0-124 0'],
        [[0.455, 0.136, 4], 'M0 520L40 520 62 428H176L204 520H400V860H0z'],
        [[0.385, 0.119, -2], 'M170 560L196 480H318L350 560H400V860H140z'],
        [[0.308, 0.092, -11], 'M0 610C90 560 180 596 270 622S360 600 400 586V860H0z'],
        [[0.231, 0.068, -24], 'M0 716C110 660 220 700 400 672V860H0z']
      ]
    },
    desert: {
      hue: 48,
      sky: [[0.62, 0.09, -173, 0], [0.84, 0.045, 150, 42], [0.908, 0.06, 32, 62]],
      shapes: [
        [[0.969, 0.038, 41], 'M174 300a40 40 0 1 0 80 0a40 40 0 1 0-80 0'],
        [[0.612, 0.141, -7], 'M210 470L236 330H372L400 420V600H180z'],
        [[0.704, 0.13, 1], 'M236 330H372L378 362H230z'],
        [[0.527, 0.133, -10], 'M0 520L30 410H140L176 520 210 600H0z'],
        [[0.637, 0.138, -6], 'M30 410H140L146 436H24z'],
        [[0.756, 0.116, 17], 'M0 590C120 540 240 610 400 560V860H0z'],
        [[0.613, 0.114, 7], 'M0 700C140 640 260 720 400 668V860H0z']
      ]
    },
    river: {
      hue: 165,
      sky: [[0.325, 0.047, 41, 0], [0.549, 0.079, 21, 35], [0.834, 0.068, -12, 60], [0.948, 0.048, -46, 72]],
      shapes: [
        [[0.977, 0.04, -50], 'M170 360a40 40 0 1 0 80 0a40 40 0 1 0-80 0'],
        [[0.593, 0.087, 7], 'M0 500C70 420 120 400 190 470S330 440 400 380V860H0z'],
        [[0.473, 0.073, 14], 'M0 580C100 500 180 560 260 540S360 500 400 520V860H0z'],
        [[0.912, 0.045, -5], 'M160 860C230 760 120 700 220 620S250 560 236 540H262C300 570 280 620 250 660S330 760 300 860z'],
        [[0.371, 0.058, 18], 'M0 690C70 640 120 690 170 760S180 830 176 860H0z'],
        [[0.328, 0.05, 22], 'M400 660C330 690 330 760 306 860H400z']
      ]
    },
    night: {
      hue: 268,
      lights: 2,
      sky: [[0.167, 0.05, 5, 0], [0.312, 0.107, 1, 40], [0.527, 0.128, 5, 68], [0.721, 0.085, 25, 82]],
      shapes: [
        [[0.958, 0.02, 12], 'M300 132a38 38 0 1 0 38 38a30 30 0 0 1-38-38'],
        [[0.92, 0.039, 8], 'M60 88h4v4h-4zM120 208h4v4h-4zM200 118h4v4h-4zM340 298h4v4h-4zM90 328h4v4h-4zM250 258h4v4h-4zM30 198h4v4h-4zM160 38h4v4h-4zM370 88h4v4h-4z'],
        [[0.382, 0.127, 3], 'M0 600L60 480 110 560 180 420 250 540 310 470 400 590V860H0z'],
        [[0.279, 0.092, 2], 'M0 680C90 610 200 690 290 640S370 640 400 620V860H0z'],
        [[0.2, 0.065, 3], 'M0 770C120 710 260 780 400 730V860H0z']
      ]
    }
  };

  // The part of each landscape that suits a wide card.
  var CARD = {
    plum: '0 318 400 170', desert: '0 248 400 170', river: '0 310 400 170', night: '0 420 400 170'
  };

  var state = { choice: 'wallpaper', wallpaper: null };
  var root = document.documentElement;

  function colour(c) {
    return 'oklch(' + c[0] + ' calc(' + c[1] + ' * var(--c)) calc(var(--h) + ' + c[2] + '))';
  }

  function art(name, box) {
    var scene = SCENES[name] || SCENES.plum;
    var sky = scene.sky.map(function (stop) { return colour(stop) + ' ' + stop[3] + '%'; });
    var shapes = scene.shapes.map(function (shape, i) {
      var light = i < (scene.lights || 1) ? ' class="light"' : '';
      return '<path' + light + ' d="' + shape[1] + '" style="fill:' + colour(shape[0]) + '"/>';
    });
    return '<svg viewBox="' + (box || '0 0 400 860') + '" preserveAspectRatio="xMidYMid slice" ' +
      'aria-hidden="true" style="background:linear-gradient(' + sky.join(',') + ')">' +
      shapes.join('') + '</svg>';
  }

  // The drawing whose own colours come closest to the wallpaper's.
  function nearest(hue) {
    var best = 'plum';
    var least = 999;
    Object.keys(SCENES).forEach(function (name) {
      var turn = Math.abs(((hue - SCENES[name].hue + 540) % 360) - 180);
      if (turn < least) { least = turn; best = name; }
    });
    return best;
  }

  function current() {
    if (SCENES[state.choice]) {
      return { name: state.choice, hue: SCENES[state.choice].hue, colour: 1 };
    }
    if (state.wallpaper) {
      return { name: nearest(state.wallpaper.hue), hue: state.wallpaper.hue, colour: state.wallpaper.colour };
    }
    return { name: 'plum', hue: SCENES.plum.hue, colour: 1 };
  }

  function apply() {
    var now = current();
    root.style.setProperty('--h', String(now.hue));
    root.style.setProperty('--c', String(now.colour));
    var host = document.getElementById('scene');
    if (host && host.dataset.scene !== now.name) {
      host.dataset.scene = now.name;
      host.innerHTML = art(now.name);
    }
    // The assistant's card in the menu shows the same landscape.
    document.querySelectorAll('.shortcut-art').forEach(function (card) {
      if (card.dataset.scene === now.name) { return; }
      card.dataset.scene = now.name;
      card.innerHTML = art(now.name, CARD[now.name]);
    });
    if (window.mesaBridge && window.mesaBridge.refreshColours) {
      window.mesaBridge.refreshColours();
    }
  }

  function read(key) {
    try { return window.localStorage.getItem(key); } catch (ignored) { return null; }
  }

  function write(key, value) {
    try { window.localStorage.setItem(key, value); } catch (ignored) { /* only a preference */ }
  }

  // The phone reports its wallpaper as a hue and how colourful it is (0 to 1).
  function setWallpaper(hue, colourful) {
    var h = Number(hue);
    var c = Number(colourful);
    if (!isFinite(h) || !isFinite(c)) { return; }
    state.wallpaper = { hue: ((h % 360) + 360) % 360, colour: Math.min(1.15, Math.max(0, c)) };
    write('mesa.wallpaper', state.wallpaper.hue + ' ' + state.wallpaper.colour);
    apply();
  }

  function setScene(name) {
    state.choice = SCENES[name] ? name : 'wallpaper';
    write('mesa.scene', state.choice);
    apply();
  }

  function setBlur(on) {
    root.dataset.blur = on ? 'on' : 'off';
    write('mesa.blur', on ? 'on' : 'off');
  }

  // The clock, the first frame and the assistant over other apps take their look from here.
  var told = '';
  function tell() {
    if (!window.MesaLook) { return; }
    var now = current();
    var look = root.dataset;
    var size = function (name) { return parseFloat(root.style.getPropertyValue(name)) || 0; };
    var bar = Math.max(0, (parseFloat(look.dock) || 0) - size('--sab'));
    var line = [
      now.hue, now.colour, look.appearance || 'light', state.choice, look.blur === 'off' ? 0 : 1,
      look.motion === 'reduced' ? 1 : 0, look.home === '1' ? 1 : 0, bar
    ].join(' ');
    if (line === told) { return; }
    told = line;
    try { window.MesaLook.set(line); } catch (ignored) { /* only the look of the frame */ }
  }
  new MutationObserver(tell).observe(root, {
    attributes: true,
    attributeFilter: ['style', 'data-appearance', 'data-blur', 'data-motion', 'data-home', 'data-dock']
  });

  state.choice = read('mesa.scene') || 'wallpaper';
  var known = (read('mesa.wallpaper') || '').split(' ').map(Number);
  if (known.length === 2 && isFinite(known[0]) && isFinite(known[1])) {
    state.wallpaper = { hue: known[0], colour: known[1] };
  }
  root.dataset.blur = read('mesa.blur') === 'off' ? 'off' : 'on';
  root.dataset.home = '1';
  apply();

  function mount() {
    var host = document.createElement('div');
    host.id = 'scene';
    host.setAttribute('aria-hidden', 'true');
    document.body.insertBefore(host, document.body.firstChild);
    apply();
  }
  if (document.body) { mount(); } else { document.addEventListener('DOMContentLoaded', mount); }

  window.mesaScene = {
    setWallpaper: setWallpaper,
    setScene: setScene,
    setBlur: setBlur,
    choice: function () { return state.choice; },
    blur: function () { return root.dataset.blur !== 'off'; },
    // `name` may be '' for the landscape in use.
    art: function (name, box) {
      var scene = SCENES[name] ? name : current().name;
      return art(scene, box === 'card' ? CARD[scene] : box || '');
    },
    // The hue and colourfulness of one landscape, for its small picture in Appearance.
    tint: function (name) {
      if (SCENES[name]) { return '--h:' + SCENES[name].hue + ';--c:1'; }
      var w = state.wallpaper || { hue: SCENES.plum.hue, colour: 1 };
      return '--h:' + w.hue + ';--c:' + w.colour;
    },
    nearest: function () { return nearest((state.wallpaper || { hue: 345 }).hue); }
  };
}());

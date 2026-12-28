/*
 * 3D models: the picture of one in an answer, and the large view in which fingers turn it.
 *
 * three.js draws them. It comes with the app and is only read once there is a model.
 */
(function model() {
  'use strict';

  var LIBRARY = '/assets/static/three.js';
  // Half the height that the eye sees, in radians.
  var EYE = 16 * Math.PI / 180;
  // From a little to the side and above, as one looks at a thing on a table.
  var FROM = { turn: 0.45, up: 0.16 };
  var DOUBLE_TAP_MS = 280;
  // How fast a turn dies away once the finger has gone.
  var SLOWING = 0.92;
  // A phone draws the large view with so many points for each one of the page: this many while it
  // stands still, and fewer, but never less than the last, while it moves and cannot keep up.
  var SHARP = 2.5;
  var MOVING = 2;
  var COARSE = 1.1;
  // The renderer of the small pictures goes away when nobody has needed it for so long.
  var STILL_IDLE_MS = 8000;

  var library = null;
  function three() {
    library = library || import(LIBRARY).catch(function (error) { library = null; throw error; });
    return library;
  }

  function calm() { return document.documentElement.dataset.motion === 'reduced'; }
  function isDark() { return document.documentElement.dataset.theme !== 'light'; }

  /* ---- a model on its floor --------------------------------------------- */

  function painter(T, canvas) {
    var painter = new T.WebGLRenderer({ canvas: canvas, alpha: true, antialias: true });
    // The colours stay those that were chosen in Blender.
    painter.toneMapping = T.NeutralToneMapping;
    painter.shadowMap.enabled = true;
    painter.shadowMap.type = T.PCFShadowMap;
    return painter;
  }

  /* glass:begin */
  function materialsOf(part) {
    if (!part || !part.material) { return []; }
    return Array.isArray(part.material) ? part.material : [part.material];
  }

  function isClear(paint) {
    return Boolean(paint && (paint.transmission > 0 || (paint.transparent && paint.opacity < 0.9)));
  }

  function token(name, fallback) {
    try {
      var value = window.getComputedStyle(document.documentElement).getPropertyValue(name).trim();
      return value || fallback;
    } catch (ignored) {
      return fallback;
    }
  }

  /* Resolve any CSS colour (including oklch with wallpaper tokens) to 0xRRGGBB for WebGL clear. */
  function colourHex(cssColour, fallbackHex) {
    try {
      var probe = document.createElement('canvas');
      probe.width = probe.height = 1;
      var pen = probe.getContext('2d');
      pen.fillStyle = cssColour;
      pen.fillRect(0, 0, 1, 1);
      var data = pen.getImageData(0, 0, 1, 1).data;
      if (data && data[3] > 0) {
        return (data[0] << 16) | (data[1] << 8) | data[2];
      }
    } catch (ignored) { /* headless or mock canvas */ }
    return fallbackHex;
  }

  /* Match the CSS radial backdrop so Three.js's transmission pass refracts the stage, not 0xffffff. */
  function backdrop(T) {
    var dark = isDark();
    var s1 = token('--s1', dark ? '#26242b' : '#e6ebf0');
    var s2 = token('--s2', dark ? '#36323e' : '#d8e0e8');
    var inner = dark ? s2 : s1;
    var outer = dark ? s1 : s2;
    var side = 512;
    var canvas = document.createElement('canvas');
    canvas.width = canvas.height = side;
    var pen = canvas.getContext('2d');
    var glow = pen.createRadialGradient(side * 0.5, side * 0.28, 0, side * 0.5, side * 0.28, side * 0.72);
    glow.addColorStop(0, inner);
    glow.addColorStop(1, outer);
    pen.fillStyle = glow;
    pen.fillRect(0, 0, side, side);
    var picture = new T.CanvasTexture(canvas);
    picture.colorSpace = T.SRGBColorSpace;
    return { texture: picture, edge: colourHex(outer, dark ? 0x26242b : 0xd8e0e8) };
  }

  /* RoomEnvironment plus two dark negative-fill flags so clear glass shows crisp edges. */
  function studio(T, painter) {
    var room = new T.RoomEnvironment();
    var flagShape = new T.PlaneGeometry(7, 18);
    var flagPaint = new T.MeshBasicMaterial({ color: 0x0e131b });
    var left = new T.Mesh(flagShape, flagPaint);
    left.position.set(-14, 3.5, 4);
    left.rotation.y = Math.PI / 2;
    var right = new T.Mesh(flagShape, flagPaint);
    right.position.set(14, 3.5, 4);
    right.rotation.y = -Math.PI / 2;
    room.add(left, right);
    var maker = new T.PMREMGenerator(painter);
    var env = maker.fromScene(room, 0.04).texture;
    maker.dispose();
    room.dispose();
    flagShape.dispose();
    flagPaint.dispose();
    return env;
  }

  /* Give thin glTF transmission materials real refraction depth when KHR_materials_volume is absent. */
  function tuneGlass(scene, most) {
    scene.traverse(function (part) {
      if (!part.isMesh) { return; }
      materialsOf(part).forEach(function (paint) {
        if (!(paint && paint.transmission > 0)) { return; }
        if (!paint.thickness) {
          paint.thickness = most * 0.08;
        }
        if (
          paint.attenuationDistance === Infinity &&
          paint.attenuationColor &&
          paint.color &&
          paint.color.r > 0.85 && paint.color.g > 0.85 && paint.color.b > 0.85
        ) {
          paint.attenuationDistance = most * 1.8;
          paint.attenuationColor.setHex(0xd0e2ee);
        }
      });
    });
  }

  function parse(T, url) {
    return new T.GLTFLoader().loadAsync(url).then(function (file) {
      var triangles = 0;
      var hasGlass = false;
      file.scene.traverse(function (part) {
        if (!part.isMesh) { return; }
        var paints = materialsOf(part);
        var clear = paints.some(isClear);
        if (paints.some(function (paint) { return Boolean(paint && paint.transmission > 0); })) {
          hasGlass = true;
        }
        part.castShadow = true;
        part.receiveShadow = !clear;
        // Its box stands still while its bones move.
        part.frustumCulled = false;
        var shape = part.geometry;
        triangles += (shape.index ? shape.index.count : shape.attributes.position.count) / 3;
      });
      return { scene: file.scene, moves: file.animations, triangles: Math.round(triangles), glass: hasGlass };
    });
  }

  /* Lines one step apart, which fade away from the middle. */
  function grid(T, step, size) {
    var side = 1024;
    var lines = Math.max(8, 2 * Math.ceil(size * 2 / step));
    var canvas = document.createElement('canvas');
    canvas.width = canvas.height = side;
    var pen = canvas.getContext('2d');
    pen.strokeStyle = isDark() ? 'rgb(255 255 255 / 0.24)' : 'rgb(40 30 45 / 0.2)';
    pen.lineWidth = 2.5;
    for (var line = 0; line <= lines; line += 1) {
      var at = line * side / lines;
      pen.moveTo(at, 0);
      pen.lineTo(at, side);
      pen.moveTo(0, at);
      pen.lineTo(side, at);
    }
    pen.stroke();
    var fade = pen.createRadialGradient(side / 2, side / 2, side * 0.1, side / 2, side / 2, side / 2);
    fade.addColorStop(0, '#000');
    fade.addColorStop(1, 'transparent');
    pen.globalCompositeOperation = 'destination-in';
    pen.fillStyle = fade;
    pen.fillRect(0, 0, side, side);
    var picture = new T.CanvasTexture(canvas);
    picture.colorSpace = T.SRGBColorSpace;
    picture.anisotropy = 4;
    var paint = new T.MeshBasicMaterial({ map: picture, transparent: true, depthWrite: false, toneMapped: false });
    return new T.Mesh(new T.PlaneGeometry(step * lines, step * lines), paint);
  }

  /* Everything that is drawn: the thing itself, light, its shadow, and the lines if wanted. */
  function stage(T, painter, thing, hasLines) {
    var scene = new T.Scene();
    scene.environment = studio(T, painter);
    scene.environmentIntensity = 0.65;
    scene.add(thing.scene);
    thing.scene.updateMatrixWorld(true);

    var box = new T.Box3().setFromObject(thing.scene, true);
    if (box.isEmpty()) { throw new Error('nothing in it'); }
    var size = box.getSize(new T.Vector3());
    var middle = box.getCenter(new T.Vector3());
    var most = Math.max(size.x, size.y, size.z);

    if (thing.glass) {
      tuneGlass(thing.scene, most);
      var bg = backdrop(T);
      scene.background = bg.texture;
      painter.setClearColor(bg.edge, 1);
    } else {
      painter.setClearColor(0x000000, 0);
    }

    var sun = new T.DirectionalLight(0xfff4e6, 2);
    sun.position.set(middle.x + most * 1.2, box.min.y + most * 2.4, middle.z + most * 1.6);
    sun.target.position.copy(middle);
    sun.castShadow = true;
    var fine = hasLines ? 1024 : 2048;
    sun.shadow.mapSize.set(fine, fine);
    sun.shadow.radius = 5 * fine / 2048;
    sun.shadow.bias = -0.0004;
    sun.shadow.normalBias = most * 0.004;
    var reach = most * 1.3;
    Object.assign(sun.shadow.camera, {
      left: -reach, right: reach, top: reach, bottom: -reach, near: most * 0.1, far: most * 8,
    });
    scene.add(sun, sun.target);

    var shade = new T.ShadowMaterial({ opacity: isDark() ? 0.5 : 0.22 });
    // No shadow falls farther than that, and each point of the floor costs as much as one of the thing.
    var floor = new T.Mesh(new T.CircleGeometry(most * 2.6, 48), shade);
    floor.rotation.x = -Math.PI / 2;
    floor.position.set(middle.x, box.min.y, middle.z);
    floor.receiveShadow = true;
    scene.add(floor);
    if (hasLines) {
      var step = Math.pow(10, Math.round(Math.log10(most / 2)));
      var lines = grid(T, step, most);
      lines.rotation.x = -Math.PI / 2;
      lines.position.set(middle.x, box.min.y - most * 0.001, middle.z);
      scene.add(lines);
    }
    return { scene: scene, size: size, middle: middle, most: most };
  }

  /* So far away that all of it is seen from every side. */
  function distance(size, aspect) {
    var around = Math.hypot(size.x, size.z);
    var half = Math.max(size.y, around / aspect) / 2;
    return half / Math.tan(EYE) + around / 2;
  }

  function look(camera, target, turn, up, far) {
    var level = Math.cos(up) * far;
    camera.position.set(
      target.x + Math.sin(turn) * level,
      target.y + Math.sin(up) * far,
      target.z + Math.cos(turn) * level
    );
    camera.near = far / 60;
    camera.far = far * 30;
    camera.updateProjectionMatrix();
    camera.lookAt(target);
  }

  function clear(root) {
    root.traverse(function (part) {
      if (part.geometry) { part.geometry.dispose(); }
      [].concat(part.material || []).forEach(function (paint) {
        Object.keys(paint).forEach(function (name) {
          if (paint[name] && paint[name].isTexture) { paint[name].dispose(); }
        });
        paint.dispose();
      });
    });
    if (root.background && root.background.isTexture) { root.background.dispose(); }
    if (root.environment) { root.environment.dispose(); }
  }
  /* glass:end */

  /* ---- the movements ---------------------------------------------------- */

  /* "Jump_Start" and "walkLoop" are "Jump start" and "Walk" for people. */
  function called(name) {
    var words = name.replace(/([a-z])([A-Z])/g, '$1 $2').replace(/[_\-.|]+/g, ' ')
      .replace(/\s*\bloop\b\s*/i, ' ').trim().toLowerCase();
    return words ? words[0].toUpperCase() + words.slice(1) : name;
  }

  /* Standing comes first: it is how one wants to see somebody. */
  function sorted(moves) {
    return moves.slice().sort(function (a, b) {
      return /idle/i.test(b.name) - /idle/i.test(a.name);
    });
  }

  /* Let it take its first movement: without one it stretches its arms out. */
  function stand(T, thing) {
    var mixer = new T.AnimationMixer(thing.scene);
    var first = sorted(thing.moves)[0];
    if (first) {
      mixer.clipAction(first).play();
      mixer.setTime(Math.min(0.6, first.duration / 2));
    }
    return mixer;
  }

  /* ---- the small picture in an answer ----------------------------------- */

  var small = null;
  var smallEnds = 0;
  var line = Promise.resolve();

  function dropSmall() {
    if (!small) { return; }
    small.dispose();
    small.forceContextLoss();
    small = null;
  }

  function drawStill(T, url, width, height) {
    return parse(T, url).then(function (thing) {
      small = small || painter(T, document.createElement('canvas'));
      window.clearTimeout(smallEnds);
      small.setSize(width, height, false);
      stand(T, thing);
      var set = stage(T, small, thing, false);
      var camera = new T.PerspectiveCamera(EYE * 360 / Math.PI, width / height);
      look(camera, set.middle, FROM.turn, FROM.up, distance(set.size, width / height) * 1.08);
      small.render(set.scene, camera);
      return new Promise(function (done, failed) {
        small.domElement.toBlob(function (blob) {
          clear(set.scene);
          smallEnds = window.setTimeout(dropSmall, STILL_IDLE_MS);
          if (blob) {
            done({ url: URL.createObjectURL(blob), triangles: thing.triangles });
          } else {
            failed(new Error('no picture'));
          }
        }, 'image/webp', 0.9);
      });
    });
  }

  /* A picture of the model at `url`, and its triangles. One after the other: each takes memory. */
  function still(url, width, height) {
    var next = line.then(three).then(function (T) { return drawStill(T, url, width, height); });
    line = next.catch(function () {});
    return next;
  }

  /* ---- the large view --------------------------------------------------- */

  function counted(triangles) { return triangles.toLocaleString('en-US') + ' triangles'; }

  function facts(set, thing) {
    var tall = set.size.y;
    var told = [
      (tall >= 1 ? tall.toFixed(2) + ' m' : Math.max(1, Math.round(tall * 100)) + ' cm') + ' tall',
      counted(thing.triangles),
    ];
    if (thing.moves.length) {
      told.push(thing.moves.length + (thing.moves.length === 1 ? ' movement' : ' movements'));
    }
    return told.join(' · ');
  }

  function element(kind, name, words) {
    var made = document.createElement(kind);
    made.className = name;
    if (words) { made.textContent = words; }
    return made;
  }

  /* Show the model at `url` in `host`, which belongs to the page and goes away with it. */
  function open(host, url, name) {
    var canvas = element('canvas', 'model-canvas');
    var dock = element('div', 'model-dock');
    var about = element('small', '', 'Opening…');
    dock.append(element('b', '', name), about);
    host.replaceChildren(canvas, dock);
    // Once it has faded in, nobody sees the page behind: see `data-covers` in 45-live.css.
    window.setTimeout(function () {
      if (host.isConnected) { host.parentElement.dataset.covers = '1'; }
    }, 480);
    three().then(function (T) {
      return parse(T, url).then(function (thing) {
        if (host.isConnected) { run(T, host, canvas, dock, about, thing); }
      });
    }).catch(function (error) {
      console.warn('model:', error);
      about.textContent = 'This model cannot be shown here. Open it in another app.';
    });
  }

  /* pace:begin */
  /* How many points the moving picture may have, so that it stays smooth. `took(ms)` hears how
     long each frame took. It only ever goes down: going up and down again would flicker. What does
     not help is taken back, because then something else is slow. */
  function pace(most, least) {
    var FRAMES = 24;
    var ratio = most;
    var sum = 0;
    var count = 0;
    var before = null;
    var done = false;
    return {
      ratio: function () { return ratio; },
      took: function (ms) {
        // The app was away, or the phone did something else.
        if (done || ms > 500) { return; }
        sum += ms;
        count += 1;
        if (count < FRAMES) { return; }
        var mean = sum / count;
        sum = count = 0;
        if (before && mean > before.mean * 0.93) {
          ratio = before.ratio;
          done = true;
          return;
        }
        before = null;
        // 60 a second are smooth enough to keep it sharp.
        if (mean < 18 || ratio <= least) { return; }
        before = { mean: mean, ratio: ratio };
        ratio = Math.max(least, ratio * Math.max(0.7, Math.sqrt(16 / mean)));
      }
    };
  }
  /* pace:end */

  function run(T, host, canvas, dock, about, thing) {
    var paint = painter(T, canvas);
    var sharp = Math.min(window.devicePixelRatio, SHARP);
    var speed = pace(Math.min(sharp, MOVING), Math.min(sharp, COARSE));
    var points = sharp;
    var goes = false;
    paint.setPixelRatio(points);
    // The shadow only changes when the thing itself moves, and not when one walks around it.
    paint.shadowMap.autoUpdate = false;
    paint.shadowMap.needsUpdate = true;
    var mixer = stand(T, thing);
    var set = stage(T, paint, thing, true);
    about.textContent = facts(set, thing);
    var camera = new T.PerspectiveCamera(EYE * 360 / Math.PI, 1);
    var eye = { turn: FROM.turn, up: FROM.up, far: 1, target: set.middle.clone() };
    var whole = 1;
    var spin = { turn: 0, up: 0 };
    var isAsked = true;

    /* -- movements -- */
    var playing = null;
    var isPaused = false;
    var last = 0;
    function play(move, chip) {
      if (playing && playing.move === move) {
        isPaused = !isPaused;
      } else {
        var next = mixer.clipAction(move);
        next.play();
        if (playing) { next.reset().crossFadeFrom(playing.action, 0.25, false); }
        playing = { move: move, action: next };
        isPaused = false;
      }
      dock.querySelectorAll('.model-move').forEach(function (one) {
        one.setAttribute('aria-pressed', String(one === chip && !isPaused));
        one.classList.toggle('on', one === chip);
      });
      ask();
    }
    if (thing.moves.length) {
      var row = element('div', 'model-moves');
      sorted(thing.moves).forEach(function (move, at) {
        var chip = element('button', 'model-move', called(move.name));
        chip.type = 'button';
        chip.addEventListener('click', function () { play(move, chip); });
        row.append(chip);
        if (at === 0) { play(move, chip); chip.classList.add('on'); }
      });
      dock.append(row);
      // It stands still until a finger asks for more.
      isPaused = calm();
    }

    /* -- drawing: only while something changes -- */
    function ask() {
      if (!isAsked) {
        isAsked = true;
        window.requestAnimationFrame(draw);
      }
    }
    function draw(now) {
      isAsked = false;
      if (!host.isConnected) { end(); return; }
      var took = now - last;
      var passed = Math.min(0.1, took / 1000);
      last = now;
      if (Math.abs(spin.turn) + Math.abs(spin.up) > 0.0004 && !fingers.size) {
        turn(spin.turn, spin.up);
        spin.turn *= SLOWING;
        spin.up *= SLOWING;
        ask();
      }
      if (playing && !isPaused) {
        mixer.update(passed);
        paint.shadowMap.needsUpdate = true;
        ask();
      }
      // Only frames that follow each other tell how fast this phone is: a finger may rest.
      if (goes && isAsked) { speed.took(took); }
      goes = isAsked;
      // The last frame of a movement is the one that stays, and it is sharp.
      var wanted = isAsked || fingers.size ? speed.ratio() : sharp;
      if (wanted !== points) {
        points = wanted;
        paint.setPixelRatio(points);
      }
      look(camera, eye.target, eye.turn, eye.up, eye.far);
      paint.render(set.scene, camera);
    }
    function fit() {
      var width = canvas.clientWidth;
      var height = canvas.clientHeight;
      if (!width || !height) { return; }
      // What the dock covers does not count.
      var free = dock.offsetTop || height;
      var share = free / height;
      paint.setSize(width, height, false);
      camera.aspect = width / height;
      camera.setViewOffset(width, height, 0, (height - free) / 2, width, height);
      var before = whole;
      whole = distance(set.size, width / free) / share * 1.04;
      eye.far *= whole / before;
      ask();
    }
    eye.far = whole = 1;
    var sizes = new ResizeObserver(fit);
    sizes.observe(canvas);
    sizes.observe(dock);

    /* -- fingers: one turns it, two move it and come closer -- */
    var fingers = new Map();
    var tapped = 0;
    var pulled = 0;
    function turn(sideways, upwards) {
      eye.turn += sideways;
      eye.up = Math.min(1.5, Math.max(-0.25, eye.up + upwards));
    }
    function pair() {
      var two = Array.from(fingers.values());
      return {
        x: (two[0].x + two[1].x) / 2,
        y: (two[0].y + two[1].y) / 2,
        wide: Math.max(1, Math.hypot(two[0].x - two[1].x, two[0].y - two[1].y)),
      };
    }
    canvas.addEventListener('pointerdown', function (event) {
      canvas.setPointerCapture(event.pointerId);
      fingers.set(event.pointerId, { x: event.clientX, y: event.clientY });
      spin.turn = spin.up = pulled = 0;
    });
    canvas.addEventListener('pointermove', function (event) {
      var finger = fingers.get(event.pointerId);
      if (!finger) { return; }
      var old = fingers.size === 2 ? pair() : null;
      var across = event.clientX - finger.x;
      var down = event.clientY - finger.y;
      finger.x = event.clientX;
      finger.y = event.clientY;
      pulled += Math.abs(across) + Math.abs(down);
      if (old) {
        var now = pair();
        eye.far = Math.min(whole * 5, Math.max(whole * 0.12, eye.far * old.wide / now.wide));
        // So far does a point move that stays below the fingers.
        var scale = 2 * eye.far * Math.tan(EYE) / canvas.clientHeight;
        var right = new T.Vector3().setFromMatrixColumn(camera.matrixWorld, 0);
        var up = new T.Vector3().setFromMatrixColumn(camera.matrixWorld, 1);
        eye.target.addScaledVector(right, (old.x - now.x) * scale);
        eye.target.addScaledVector(up, (now.y - old.y) * scale);
      } else if (fingers.size === 1) {
        spin.turn = -across * 0.0085;
        spin.up = down * 0.0065;
        turn(spin.turn, spin.up);
      }
      ask();
    });
    function lift(event) {
      if (!fingers.delete(event.pointerId)) { return; }
      if (event.type === 'pointerup' && pulled < 10) {
        // Twice: back to how it was.
        if (event.timeStamp - tapped < DOUBLE_TAP_MS) {
          eye.turn = FROM.turn;
          eye.up = FROM.up;
          eye.far = whole;
          eye.target.copy(set.middle);
          tapped = 0;
        } else {
          tapped = event.timeStamp;
        }
      }
      ask();
    }
    canvas.addEventListener('pointerup', lift);
    canvas.addEventListener('pointercancel', lift);
    document.addEventListener('visibilitychange', ask);

    function end() {
      sizes.disconnect();
      document.removeEventListener('visibilitychange', ask);
      mixer.stopAllAction();
      clear(set.scene);
      paint.dispose();
      paint.forceContextLoss();
    }
    // The page may take it away while nothing moves.
    new MutationObserver(function (_, watcher) {
      if (!host.isConnected) { watcher.disconnect(); ask(); }
    }).observe(document.body, { childList: true, subtree: true });

    window.requestAnimationFrame(function (now) { last = now; draw(now); });
  }

  window.mesaModel = { still: still, open: open, counted: counted };
})();

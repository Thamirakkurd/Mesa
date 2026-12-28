'use strict';

// Unit tests for transmissive/glass 3D material staging in static/mesa-model.js.
//
// Evaluates the `glass` helper block in a mocked Three.js / DOM sandbox so
// regressions in KHR_materials_transmission backdrop/clear-alpha handling are
// caught without needing a GPU or browser.
// Run with: node --test crates/mesa-ui/tests/js/model.test.js

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(
  path.join(__dirname, '..', '..', 'static', 'mesa-model.js'),
  'utf8'
);
const BEGIN = '/* glass:begin */';
const END = '/* glass:end */';

function glassSource() {
  const start = SOURCE.indexOf(BEGIN);
  const stop = SOURCE.indexOf(END);
  assert.ok(start >= 0 && stop > start, 'glass markers are present');
  return SOURCE.slice(start + BEGIN.length, stop);
}

function fakeCanvas(pixel) {
  const fills = [];
  return {
    width: 0,
    height: 0,
    fills,
    getContext() {
      return {
        set fillStyle(v) { fills.push(v); },
        set strokeStyle(_) {},
        set lineWidth(_) {},
        set globalCompositeOperation(_) {},
        createRadialGradient() {
          return { addColorStop() {} };
        },
        fillRect() {},
        moveTo() {},
        lineTo() {},
        stroke() {},
        getImageData() {
          return { data: pixel || [216, 224, 232, 255] };
        },
      };
    },
  };
}

function makeThree(gltfScene, disposed) {
  class Vec3 {
    constructor(x = 0, y = 0, z = 0) { this.x = x; this.y = y; this.z = z; }
    set(x, y, z) { this.x = x; this.y = y; this.z = z; return this; }
    copy(o) { this.x = o.x; this.y = o.y; this.z = o.z; return this; }
  }
  class Disposable {
    constructor(kind) { this.kind = kind; this.disposed = false; }
    dispose() { this.disposed = true; disposed.push(this.kind); }
  }
  class CanvasTexture extends Disposable {
    constructor(canvas) { super('CanvasTexture'); this.isTexture = true; this.canvas = canvas; }
  }
  class PlaneGeometry extends Disposable {
    constructor(w, h) { super('PlaneGeometry'); this.w = w; this.h = h; }
  }
  class CircleGeometry extends Disposable {
    constructor() { super('CircleGeometry'); }
  }
  class MeshBasicMaterial extends Disposable {
    constructor(opts) { super('MeshBasicMaterial'); Object.assign(this, opts); }
  }
  class ShadowMaterial extends Disposable {
    constructor(opts) { super('ShadowMaterial'); Object.assign(this, opts); }
  }
  class Mesh {
    constructor(geometry, material) {
      this.isMesh = true;
      this.geometry = geometry;
      this.material = material;
      this.position = new Vec3();
      this.rotation = new Vec3();
    }
    traverse(fn) { fn(this); }
  }
  class Scene {
    constructor() { this.children = []; this.background = null; this.environment = null; }
    add(...items) { this.children.push(...items); }
    traverse(fn) {
      fn(this);
      this.children.forEach((c) => { if (c && c.traverse) c.traverse(fn); });
    }
  }
  class RoomEnvironment extends Scene {
    dispose() { disposed.push('RoomEnvironment'); }
  }
  class PMREMGenerator {
    fromScene(room) {
      this.lastRoom = room;
      const tex = new Disposable('PMREMTexture');
      tex.isTexture = true;
      return { texture: tex };
    }
    dispose() { disposed.push('PMREMGenerator'); }
  }
  class Box3 {
    constructor() { this.min = new Vec3(-0.032, 0, -0.032); this.max = new Vec3(0.032, 0.212, 0.032); }
    setFromObject() { return this; }
    isEmpty() { return false; }
    getSize(out) { return out.set(0.064, 0.212, 0.064); }
    getCenter(out) { return out.set(0, 0.106, 0); }
  }
  class DirectionalLight {
    constructor() {
      this.position = new Vec3();
      this.target = { position: new Vec3() };
      this.shadow = { mapSize: { set() {} }, camera: {} };
    }
  }
  class GLTFLoader {
    loadAsync() { return Promise.resolve({ scene: gltfScene, animations: [] }); }
  }
  return {
    SRGBColorSpace: 'srgb',
    Vector3: Vec3,
    CanvasTexture,
    PlaneGeometry,
    CircleGeometry,
    MeshBasicMaterial,
    ShadowMaterial,
    Mesh,
    Scene,
    RoomEnvironment,
    PMREMGenerator,
    Box3,
    DirectionalLight,
    GLTFLoader,
  };
}

function loadGlassHelpers({ theme = 'light', pixel } = {}) {
  const sandbox = {
    Math,
    Array,
    Boolean,
    Object,
    Infinity,
    isDark: () => theme !== 'light',
    document: {
      documentElement: { dataset: { theme } },
      createElement() { return fakeCanvas(pixel); },
    },
    window: {
      getComputedStyle() {
        return {
          getPropertyValue(name) {
            if (name === '--s1') return theme === 'light' ? 'oklch(0.932 0.024 220)' : 'oklch(0.24 0.03 220)';
            if (name === '--s2') return theme === 'light' ? 'oklch(0.888 0.034 220)' : 'oklch(0.31 0.04 220)';
            return '';
          },
        };
      },
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(
    glassSource() + '\nthis.__exports = { parse, stage, clear, tuneGlass, backdrop };',
    sandbox
  );
  return sandbox.__exports;
}

function makeMesh(material) {
  return {
    isMesh: true,
    material,
    geometry: { index: { count: 300 }, dispose() {} },
    traverse(fn) { fn(this); },
    updateMatrixWorld() {},
  };
}

test('transmissive glass sets opaque backdrop and clearAlpha=1, avoiding white blowout', async () => {
  const disposed = [];
  const clearCalls = [];
  let attenHex = null;
  const glassMat = {
    transmission: 0.96,
    thickness: 0,
    attenuationDistance: Infinity,
    attenuationColor: { setHex(h) { attenHex = h; } },
    color: { r: 0.96, g: 0.98, b: 1.0 },
    dispose() {},
  };
  const mesh = makeMesh(glassMat);
  const T = makeThree(mesh, disposed);
  const painter = { setClearColor(c, a) { clearCalls.push([c, a]); } };
  const { parse, stage, clear } = loadGlassHelpers({ theme: 'light', pixel: [216, 224, 232, 255] });

  const thing = await parse(T, 'bottle.glb');
  assert.equal(thing.glass, true);
  assert.equal(thing.triangles, 100);
  assert.equal(mesh.castShadow, true);
  assert.equal(mesh.receiveShadow, false, 'clear glass skips self-shadowing');

  const staged = stage(T, painter, thing, false);
  assert.ok(staged.scene.background && staged.scene.background.isTexture, 'backdrop texture set');
  assert.equal(staged.scene.background.colorSpace, 'srgb');
  assert.deepEqual(clearCalls, [[(216 << 16) | (224 << 8) | 232, 1]]);
  assert.ok(glassMat.thickness > 0.01 && glassMat.thickness < 0.03, 'default refraction thickness scaled to model');
  assert.equal(attenHex, 0xd0e2ee);
  assert.ok(disposed.includes('RoomEnvironment'), 'temporary RoomEnvironment disposed');
  assert.ok(disposed.includes('PMREMGenerator'), 'PMREMGenerator disposed');

  clear(staged.scene);
  assert.equal(staged.scene.background.disposed, true, 'backdrop texture disposed on clear');
  assert.equal(staged.scene.environment.disposed, true, 'environment texture disposed on clear');
});

test('opaque models keep transparent canvas clearAlpha=0 and preserve shadow reception', async () => {
  const disposed = [];
  const clearCalls = [];
  const opaqueMat = { transmission: 0, transparent: false, opacity: 1, dispose() {} };
  const mesh = makeMesh(opaqueMat);
  const T = makeThree(mesh, disposed);
  const painter = { setClearColor(c, a) { clearCalls.push([c, a]); } };
  const { parse, stage } = loadGlassHelpers({ theme: 'dark' });

  const thing = await parse(T, 'cube.glb');
  assert.equal(thing.glass, false);
  assert.equal(mesh.receiveShadow, true);

  const staged = stage(T, painter, thing, false);
  assert.equal(staged.scene.background, null);
  assert.deepEqual(clearCalls, [[0x000000, 0]]);
});

test('authored thickness and colored glass are preserved by tuneGlass', () => {
  let attenTouched = false;
  const rubyGlass = {
    transmission: 0.9,
    thickness: 0.05,
    attenuationDistance: Infinity,
    attenuationColor: { setHex() { attenTouched = true; } },
    color: { r: 0.8, g: 0.1, b: 0.1 },
  };
  const mesh = makeMesh(rubyGlass);
  const { tuneGlass } = loadGlassHelpers();
  tuneGlass(mesh, 0.25);
  assert.equal(rubyGlass.thickness, 0.05, 'explicit thickness preserved');
  assert.equal(attenTouched, false, 'colored glass not re-tinted');
});

const pace = (() => {
  const start = SOURCE.indexOf('/* pace:begin */');
  const stop = SOURCE.indexOf('/* pace:end */');
  assert.ok(start >= 0 && stop > start, 'pace markers are present');
  return vm.runInNewContext(`(() => { ${SOURCE.slice(start, stop)}; return pace; })()`);
})();

// Plays `frames` frames; `cost(ratio)` tells how long one of them takes.
function play(speed, frames, cost) {
  for (let i = 0; i < frames; i += 1) speed.took(cost(speed.ratio()));
}

test('a smooth model stays as sharp as it was', () => {
  for (const ms of [7, 8.3, 11.1, 16.7]) {
    const speed = pace(2, 1.1);
    play(speed, 600, () => ms);
    assert.equal(speed.ratio(), 2, ms + ' ms');
  }
});

test('a slow model gets fewer points until it is smooth, and never too few', () => {
  const speed = pace(2, 1.1);
  let last = speed.ratio();
  play(speed, 600, (ratio) => {
    assert.ok(ratio <= last, 'it went up again');
    last = ratio;
    return 9 * ratio * ratio;
  });
  assert.ok(9 * last * last < 20, 'still slow: ' + last);

  const slow = pace(2, 1.1);
  play(slow, 900, (ratio) => 40 * ratio * ratio);
  assert.equal(slow.ratio(), 1.1);
});

test('fewer points that do not help are taken back, and a pause counts for nothing', () => {
  const speed = pace(2, 1.1);
  play(speed, 900, () => 40);
  assert.equal(speed.ratio(), 2);
  const paused = pace(2, 1.1);
  play(paused, 100, () => 4000);
  assert.equal(paused.ratio(), 2);
});

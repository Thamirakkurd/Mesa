'use strict';

// The real style sheets and the real motion script, in the Chrome that GitHub's image ships.
const test = require('node:test');
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const styles = path.resolve(__dirname, '../../styles');
const css = fs.readdirSync(styles).filter((name) => name.endsWith('.css')).sort()
  .map((name) => fs.readFileSync(path.join(styles, name), 'utf8')).join('\n');
const motion = fs.readFileSync(path.resolve(__dirname, '../../static/mesa-motion.js'), 'utf8');

function inChrome(body, check) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'mesa-motion-'));
  try {
    const page = path.join(dir, 'page.html');
    fs.writeFileSync(page, `<!doctype html><html data-theme="dark" data-motion="full">
      <style>${css}</style><body>${body}<script>${motion}</script><script>
        const check = (ok, reason) => { if (!ok) throw new Error(reason); };
        (${check.toString()})().then(
          () => { document.body.textContent = 'verified'; },
          (error) => { document.body.textContent = String(error); });
      </script></body></html>`);
    const run = spawnSync('google-chrome', [
      '--headless', '--no-sandbox', '--disable-background-networking', '--no-first-run',
      '--user-data-dir=' + path.join(dir, 'profile'), '--dump-dom', pathToFileURL(page).href
    ], { encoding: 'utf8', timeout: 45000 });
    if (run.error) throw run.error;
    assert.equal(run.status, 0, run.stderr.slice(-700));
    assert.match(run.stdout, /<body>verified\s*<\/body>/, run.stdout.slice(-500));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

test('Styles only move what the graphics chip can move', () => {
  const allowed = new Set(['opacity', 'translate', 'scale', 'rotate', 'transform', 'offset-distance']);
  const keyframes = css.replace(/\/\*[^]*?\*\//g, '').matchAll(/@keyframes ([\w-]+) \{([^]*?)\n\}/g);
  let seen = 0;
  for (const [, name, body] of keyframes) {
    seen += 1;
    for (const [, property] of body.matchAll(/^\s*([a-z-]+):/gm)) {
      assert.ok(allowed.has(property), `@keyframes ${name} moves "${property}"`);
    }
  }
  assert.ok(seen > 10, 'keyframes were not read');
});

test('Pages, sheets and details move, and stop moving when asked', () => {
  inChrome(`
    <div class="menu-pane" style="width:360px;height:680px">
      <div class="stack-page stack-recede" aria-hidden="true"></div>
      <div class="stack-page stack-open"></div>
    </div>
    <section class="sheet"><div class="sheet-body"><input type="password" value="sample"></div></section>
    <div id="detail" data-nav-depth="0" style="width:360px"></div>`,
  async function () {
    const home = new Map();
    // The element's place after this part of its movement.
    function at(element, progress) {
      const animation = element.getAnimations()[0];
      check(animation, 'No animation on ' + element.className);
      animation.pause();
      animation.currentTime = animation.effect.getTiming().duration * progress;
      const box = element.getBoundingClientRect();
      return { x: box.left - (home.get(element) || 0), y: box.top };
    }
    const [under, top] = document.querySelectorAll('.stack-page');
    const detail = document.querySelector('#detail');
    for (const node of [under, top, detail]) home.set(node, node.offsetParent.getBoundingClientRect().left + node.offsetLeft);
    check(at(top, 0.05).x > at(top, 0.4).x && at(top, 0.05).x > 20, 'A page comes in from the right');
    check(at(under, 0.9).x < 0 && getComputedStyle(under).pointerEvents === 'none',
      'The page below moves back and takes no touches');
    top.className = 'stack-page stack-exit';
    check(at(top, 0.9).x > at(top, 0.2).x, 'Back takes the page out again');
    under.className = 'stack-page stack-return';
    check(at(under, 0.05).x < 0, 'Back brings the first page forward');

    const sheet = document.querySelector('.sheet');
    check(at(sheet, 0.05).y > at(sheet, 0.3).y, 'A sheet rises');
    sheet.remove();
    await Promise.resolve();
    const copy = document.querySelector('.sheet.leaving');
    check(copy && copy.inert && !copy.querySelector('input').value, 'The leaving copy is unsafe');
    check(at(copy, 0.9).y > at(copy, 0.2).y, 'A closed sheet sinks');

    detail.dataset.navDepth = '1';
    await Promise.resolve();
    check(at(detail, 0.05).x > 0, 'A detail comes in from the right');
    detail.dataset.navDepth = '0';
    await Promise.resolve();
    check(detail.getAnimations().length === 1 && at(detail, 0.05).x < 0,
      'A quick Back replaces the movement');

    document.documentElement.dataset.motion = 'reduced';
    await Promise.resolve();
    check(!detail.getAnimations().length, 'Less movement stops details');
    const slow = document.getAnimations().filter((a) => a.effect.getTiming().duration > 20);
    check(!slow.length, 'Less movement stops everything');
  });
});

test('Two fingers zoom a picture, one moves it, and a pull down closes it', () => {
  inChrome(`<style>.picture-view, .picture { width: 300px !important; height: 400px !important }</style>
    <section id="view" class="picture-view"><div class="picture"></div>
    <button class="picture-btn away"></button></section>`,
    async () => {
      const view = document.getElementById('view');
      const picture = view.querySelector('.picture');
      let closed = 0;
      view.querySelector('.away').onclick = () => { closed += 1; };
      window.mesaPicture('view');
      const send = (type, id, x, y) => view.dispatchEvent(
        new PointerEvent(type, { bubbles: true, pointerId: id, clientX: x, clientY: y }));
      const zoom = () => parseFloat(picture.style.scale) || 1;
      const place = () => [0, 1].map((at) => parseFloat(picture.style.translate.split(' ')[at]) || 0);

      send('pointerdown', 1, 100, 200); send('pointerdown', 2, 200, 200);
      send('pointermove', 1, 50, 200); send('pointermove', 2, 250, 200);
      check(Math.abs(zoom() - 2) < 0.01, 'zoom ' + zoom());
      send('pointerup', 2, 250, 200); send('pointerup', 1, 50, 200);

      send('pointerdown', 3, 150, 200); send('pointermove', 3, 180, 200); send('pointermove', 3, 900, 200);
      send('pointerup', 3, 900, 200);
      check(place()[0] === 150, 'it left an empty edge: ' + place());
      check(closed === 0, 'it closed while it was large');

      send('pointerdown', 4, 100, 200); send('pointerdown', 5, 200, 200);
      send('pointermove', 4, 149, 200); send('pointermove', 5, 151, 200);
      send('pointerup', 5, 151, 200); send('pointerup', 4, 149, 200);
      check(zoom() === 1, 'it can be smaller than the screen: ' + zoom());

      send('pointerdown', 6, 150, 100); send('pointermove', 6, 150, 160); send('pointerup', 6, 150, 160);
      check(closed === 0 && place()[1] === 0, 'a short pull must spring back');
      send('pointerdown', 7, 150, 100); send('pointermove', 7, 150, 300); send('pointerup', 7, 150, 300);
      check(closed === 1, 'a pull down did not close it');
    });
});

test('A task can be dragged to any place below the running one', () => {
  const row = (kind) => `<div class="work-row ${kind}"><span class="work-mark"></span><span class="work-text">A step</span><span class="work-grip">=</span></div>`;
  inChrome(`<div class="work-list open"><div class="work-rows">${['done', 'now', 'later', 'later', 'later'].map(row).join('')}</div></div>`,
    async () => {
      Element.prototype.setPointerCapture = () => {};
      const rows = [...document.querySelectorAll('.work-row')];
      let moved = '';
      window.onMesaWorkMoved = (from, to) => { moved = `${from} to ${to}`; };
      const send = (type, y) => rows[4].querySelector('.work-grip').dispatchEvent(
        new PointerEvent(type, { bubbles: true, cancelable: true, pointerId: 7, clientY: y }));
      const drag = (by) => { send('pointerdown', 500); send('pointermove', 500 + by); };
      const down = (at) => parseFloat(rows[at].style.translate.split(' ')[1]) || 0;

      drag(-900);
      check(down(4) === rows[2].offsetTop - rows[4].offsetTop, 'it did not stop below the running step');
      check(down(2) > 0 && down(3) > 0 && down(1) === 0, 'the others did not make room');
      send('pointerup', 0);
      check(moved === '4 to 2', moved);

      moved = '';
      drag(-900);
      rows[2].className = 'work-row now';
      send('pointerup', 0);
      check(moved === '' && down(4) === 0, 'it went above a step that had begun');
    });
});

test('Words stay readable in every wallpaper colour', () => {
  inChrome('<canvas width="1" height="1"></canvas>', async function () {
    const root = document.documentElement;
    const pen = document.querySelector('canvas').getContext('2d', { willReadFrequently: true });
    const probe = document.body.appendChild(document.createElement('i'));
    // Glass is measured over the page and over the brightest and darkest things behind it.
    function light(token, behind) {
      pen.globalCompositeOperation = 'copy';
      pen.fillStyle = behind || '#000';
      pen.fillRect(0, 0, 1, 1);
      pen.globalCompositeOperation = 'source-over';
      probe.style.color = 'var(' + token + ')';
      pen.fillStyle = getComputedStyle(probe).color;
      pen.fillRect(0, 0, 1, 1);
      const [r, g, b] = [...pen.getImageData(0, 0, 1, 1).data].map((v) => v / 255)
        .map((v) => v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    }
    const pairs = [
      ['--on', '--bg', 7], ['--on', '--s1', 7], ['--on', '--s2', 7], ['--on', '--s3', 4.5],
      ['--soft', '--bg', 4.5], ['--soft', '--s1', 4.5], ['--soft', '--s2', 4.5],
      ['--p', '--bg', 4.5], ['--p', '--s1', 4.5], ['--on-p', '--p', 4.5], ['--on-pc', '--pc', 4.5],
      ['--on-tc', '--tc', 4.5], ['--t', '--bg', 4.5], ['--on', '--solid', 7], ['--soft', '--solid', 4.5],
      ['--bad', '--bg', 4.5], ['--on-bad-c', '--bad-c', 4.5], ['--good', '--bg', 4.5],
      ['--code-key', '--s1', 4.5], ['--code-str', '--s1', 4.5], ['--code-num', '--s1', 4.5]
    ];
    const wrong = [];
    for (const theme of ['light', 'dark']) {
      root.dataset.theme = theme;
      for (const colour of ['0.1', '0.6', '1', '1.25']) {
        root.style.setProperty('--c', colour);
        for (let hue = 0; hue < 360; hue += 30) {
          root.style.setProperty('--h', hue);
          for (const [ink, paper, least] of pairs) {
            const a = light(ink);
            const b = light(paper);
            const ratio = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
            if (ratio < least) wrong.push([theme, 'h' + hue, 'c' + colour, ink, paper, ratio.toFixed(2)].join(' '));
          }
        }
      }
    }
    check(!wrong.length, wrong.length + ' unreadable: ' + wrong.slice(0, 12).join(' | '));
  });
});

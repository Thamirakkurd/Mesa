'use strict';

// Sample actual frames, independent of runner speed. GitHub's Ubuntu image
// ships Chrome. The fixture uses the production stylesheet and exit listeners.
const test = require('node:test');
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

async function checkMotion() {
  const check = (ok, reason) => { if (!ok) throw new Error(reason); };
  function sample(element, progress) {
    const animation = element.getAnimations()[0];
    check(animation, 'No animation on ' + element.className);
    const duration = animation.effect.getTiming().duration;
    check(duration >= 300, 'Motion too short on ' + element.className);
    animation.pause();
    animation.currentTime = duration * progress;
    const matrix = new DOMMatrixReadOnly(getComputedStyle(element).transform);
    check(!matrix.is2D, 'Flat transform on ' + element.className);
    return matrix;
  }

  const under = document.querySelector('.stack-recede');
  const top = document.querySelector('.stack-open');
  const open = sample(top, 0.25);
  check(open.m41 > 60 && open.m41 > sample(top, 0.75).m41 && Math.abs(open.m13) > 0.01,
    'New page should turn in from the right');
  check(sample(under, 0.5).m43 < -25 && getComputedStyle(under).pointerEvents === 'none',
    'Covered page should recede and ignore touches');
  under.className = 'menu-page stack-page stack-return';
  under.removeAttribute('aria-hidden');
  top.className = 'menu-page stack-page stack-exit';
  top.setAttribute('aria-hidden', 'true');
  check(sample(top, 0.75).m41 - sample(top, 0.25).m41 > 100, 'Back should slide the top page out');
  check(sample(under, 0.75).m43 > sample(under, 0.25).m43, 'Back should bring the parent forward');

  // Projects lift out of the card rail. Tools swing from the top edge.
  top.className = 'menu-page stack-page stack-open';
  top.dataset.destination = 'projects';
  const projects = sample(top, 0.18);
  check(projects.m42 > 50 && projects.m43 < -40, 'Project shelf should lift in depth');
  top.dataset.destination = 'tools';
  const tools = sample(top, 0.18);
  check(tools.m42 < 0 && Math.abs(tools.m23) > 0.1, 'Tools should unfold from above');
  top.className = 'menu-page stack-page stack-exit';
  check(sample(top, 0.82).m42 < sample(top, 0.18).m42, 'Tools should fold away on Back');

  const sheet = document.querySelector('.assistant-sheet');
  check(sheet.querySelector('.sheet-stack').clientHeight > 100, 'Assistant body collapsed');
  check(sample(sheet, 0.2).m42 > sample(sheet, 0.7).m42, 'Assistant should rise');
  check(sample(sheet, 0.2).m43 < -80, 'Assistant should come forward from the stack');
  sheet.remove();
  await Promise.resolve();
  const copy = document.querySelector('.assistant-sheet.leaving');
  check(copy && copy.inert && !copy.querySelector('input').value, 'Unsafe dismissal copy');
  check(sample(copy, 0.7).m42 > sample(copy, 0.2).m42, 'Assistant should slide down');

  const detail = document.querySelector('[data-nav-depth]');
  detail.dataset.navDepth = '1';
  await Promise.resolve();
  check(sample(detail, 0.2).m41 > 0, 'Detail should enter from the right');
  detail.dataset.navDepth = '0';
  await Promise.resolve();
  check(detail.getAnimations().length === 1 && sample(detail, 0.2).m41 < 0,
    'Rapid Back should replace the interrupted animation');

  document.documentElement.dataset.motion = 'reduced';
  await Promise.resolve();
  check(!under.getAnimations().length, 'Reduce motion should stop page return');
  check(!detail.getAnimations().length, 'Reduce motion should cancel detail motion');
  check(getComputedStyle(top).visibility === 'hidden', 'Outgoing page is still visible');
  check(getComputedStyle(copy).visibility === 'hidden', 'Sheet copy is still visible');

  function luminance(rgb) {
    const [r, g, b] = rgb.match(/\d+/g).map(x => Number(x) / 255)
      .map(x => x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4);
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  }
  const phone = document.querySelector('#narrow');
  const log = phone.querySelector('pre');
  log.textContent = 'signal 4 ' + 'x'.repeat(2000);
  for (const theme of ['light', 'dark']) {
    document.documentElement.dataset.theme = theme;
    const paper = luminance(getComputedStyle(phone).backgroundColor);
    for (const node of phone.querySelectorAll('.md strong, .md a, .md h2, .list-sub')) {
      const ink = luminance(getComputedStyle(node).color);
      const ratio = (Math.max(paper, ink) + 0.05) / (Math.min(paper, ink) + 0.05);
      check(ratio >= 4.5, theme + ' contrast too low on ' + node.tagName);
    }
    check(+getComputedStyle(phone.querySelector('strong')).fontWeight >= 600, 'Weak emphasis');
    check(phone.scrollWidth <= phone.clientWidth, theme + ' content overflows at 288px');
    check(log.scrollHeight > log.clientHeight && log.clientHeight <= 220, 'Unbounded error log');
    check([...phone.querySelectorAll('.assistant-quick button')].every(b => b.offsetHeight >= 48),
      'Quick commands need finger-sized targets');
  }
}

test('Chrome renders 3D navigation, Back and Assistant dismissal and respects reduced motion', () => {
  const assets = path.resolve(__dirname, '../../static');
  const css = pathToFileURL(path.join(assets, 'mesa.css')).href;
  const bridge = fs.readFileSync(path.join(assets, 'mesa-bridge.js'), 'utf8');
  const start = bridge.indexOf('(function paperExit()');
  const end = bridge.indexOf('}());', bridge.indexOf('(function detailMotion()'));
  assert.ok(start >= 0 && end > start);
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'mesa-motion-'));
  try {
    const fixture = path.join(dir, 'motion.html');
    fs.writeFileSync(fixture, `<!doctype html><html data-theme="light" data-motion="full">
      <link rel="stylesheet" href="${css}">
      <body><div class="menu-pane" style="width:360px;height:680px">
        <div class="menu-page stack-page stack-recede" aria-hidden="true"></div>
        <div class="menu-page stack-page stack-open"></div>
      </div>
      <section class="sheet assistant-sheet">
        <div class="sheet-stack"><div class="stack-page stack-front">
          <input type="password" value="sample">
        </div></div>
      </section>
      <div data-nav-depth="0" style="width:360px"></div>
      <div id="narrow" style="width:288px;background:var(--paper)">
        <div class="msg-assistant"><div class="md">
          <h2>Heading</h2><strong>Important</strong> <a href="#">Details</a>
        </div></div>
        <div class="recents-paper"><span class="list-sub">2h</span></div>
        <div class="assistant-quick"><button>Back</button><button>Scroll down</button><button>Scroll up</button></div>
        <div class="local-engine"><div class="engine-info"><strong>NPU with booster</strong>
          <span>Llama-3.2-1B-Instruct-Q4_K_M-LongModelName.gguf</span></div><button class="btn">Stop</button></div>
        <div class="error-card"><div class="reply-problem"><strong>Local model stopped</strong>
          <details open class="diagnostic-details"><summary>Technical details</summary><pre></pre></details>
        </div></div>
      </div>
      <script>
        ${bridge.slice(start, end + 5)}
        (${checkMotion.toString()})().then(
          () => { document.body.textContent = 'verified'; },
          error => { document.body.textContent = String(error); }
        );
      </script></body></html>`);
    const run = spawnSync('google-chrome', [
      '--headless', '--disable-background-networking', '--no-first-run',
      '--user-data-dir=' + path.join(dir, 'profile'), '--dump-dom', pathToFileURL(fixture).href
    ], { encoding: 'utf8', timeout: 45000 });
    if (run.error) throw run.error;
    assert.equal(run.status, 0, run.stderr.slice(-700));
    assert.match(run.stdout, /<body>verified\s*<\/body>/, run.stdout.slice(-500));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

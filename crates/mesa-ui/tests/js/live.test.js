'use strict';

// Live blocks with the real style sheets, in the Chrome that GitHub's image ships.
const test = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');

const styles = path.resolve(__dirname, '../../styles');
const css = fs.readdirSync(styles).filter((name) => name.endsWith('.css')).sort()
  .map((name) => fs.readFileSync(path.join(styles, name), 'utf8')).join('\n');
const script = (name) => fs.readFileSync(path.resolve(__dirname, '../../static', name), 'utf8');

// Runs in the page, before the check.
function tools() {
  window.said = [];
  window.onMesaLive = (...what) => window.said.push(what);
  window.check = (ok, reason) => { if (!ok) throw new Error(reason); };
  window.until = async (ready, reason) => {
    for (let i = 0; i < 300; i += 1) {
      const value = ready();
      if (value) return value;
      await new Promise((next) => setTimeout(next, 50));
    }
    throw new Error('Never happened: ' + reason);
  };
  window.block = (title, code, writing) => {
    const made = document.createElement('div');
    made.className = 'live-block' + (writing ? ' writing' : '');
    made.dataset.title = title;
    const pre = made.appendChild(document.createElement('pre'));
    pre.className = 'live-code';
    pre.appendChild(document.createElement('code')).textContent = code;
    document.querySelector('.md').appendChild(made);
    return made;
  };
  window.sum = (code) => {
    let all = 5381;
    for (let i = 0; i < code.length; i += 1) all = ((all * 33) ^ code.charCodeAt(i)) >>> 0;
    return all + ':' + code.length;
  };
}

/* The frames need real time, so the page tells this little server when it is done. */
async function inChrome(check, before = '') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'mesa-live-'));
  const page = `<!doctype html><html data-theme="dark" data-motion="full">
    <style>${css}</style><body><div class="md" style="width:360px"></div>
    <script>(${tools.toString()})();${before}</script>
    <script>${script('mesa-live.js')}</script><script>
      (${check.toString()})().then(() => 'verified', (error) => String(error))
        .then((body) => fetch('/result', { method: 'POST', body }));
    </script></body></html>`;
  let chrome;
  const server = http.createServer();
  try {
    const result = await new Promise((resolve, reject) => {
      server.on('request', (request, response) => {
        if (request.url !== '/result') {
          response.writeHead(request.url === '/' ? 200 : 404, { 'content-type': 'text/html; charset=utf-8' });
          response.end(request.url === '/' ? page : '');
          return;
        }
        let body = '';
        request.on('data', (part) => { body += part; });
        request.on('end', () => { response.end(); resolve(body); });
      });
      server.listen(0, '127.0.0.1', () => {
        chrome = spawn('google-chrome', [
          '--headless', '--no-sandbox', '--disable-background-networking', '--no-first-run',
          '--no-proxy-server', '--window-size=400,800', '--remote-debugging-port=0',
          '--user-data-dir=' + path.join(dir, 'profile'), `http://127.0.0.1:${server.address().port}/`
        ], { stdio: 'ignore', detached: true });
        chrome.on('error', reject);
      });
      setTimeout(() => reject(new Error('Chrome did not answer')), 45000).unref();
    });
    assert.equal(result, 'verified');
  } finally {
    if (chrome) {
      const gone = new Promise((next) => chrome.on('exit', next));
      // Its helpers write into the folder too.
      process.kill(-chrome.pid, 'SIGKILL');
      await gone;
    }
    server.close();
    server.closeAllConnections();
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }
}

test('A live block runs, grows to its height, and is offered for more', async () => {
  await inChrome(async function () {
    const code = '<div style="height:200px" id="a">x</div><script>' +
      'document.addEventListener("DOMContentLoaded",()=>{document.getElementById("a").style.height="240px"});<\/script>';
    const made = block('Start button', code);
    await until(() => made.classList.contains('runs'), 'it runs');
    const room = made.querySelector('.live-room');
    await until(() => room.style.height === '276px', 'the height is ' + room.style.height);
    check(made.querySelector('.live-name').textContent === 'Start button', 'The name is missing');
    made.querySelector('[data-live="large"]').click();
    made.querySelector('[data-live="save"]').click();
    check(JSON.stringify(said) === JSON.stringify([['large', 'Start button', code], ['save', 'Start button', code]]),
      'The buttons say ' + JSON.stringify(said));
    made.querySelector('[data-live="code"]').click();
    check(getComputedStyle(made.querySelector('.live-code')).display === 'block', 'The code stays hidden');
  });
});

test('The frame has no way to Mesa, to storage or to the network', async () => {
  await inChrome(async function () {
    localStorage.setItem('secret', 'x');
    window.addEventListener('message', (event) => { if (event.data.child) window.child = true; });
    const made = block('Locked', `<script>
      const found = [];
      try { if (parent.document.body) found.push('page'); } catch (e) {}
      try { if (parent.onMesaLive) found.push('function'); } catch (e) {}
      if (localStorage.getItem('secret')) found.push('storage');
      if (origin !== 'null') found.push('origin ' + origin);
      (async () => {
        try { await fetch('data:text/plain,x'); found.push('fetch'); } catch (e) {}
        try { new WebSocket('wss://example.com').onerror = () => {}; } catch (e) {}
        const picture = new Image();
        picture.onload = () => found.push('picture');
        picture.src = 'https://example.com/x.png';
        if (typeof RTCPeerConnection !== 'undefined') found.push('webrtc');
        const child = '<script>top.postMessage({ child: 1 }, "*")</scr' + 'ipt>';
        for (const host of [document.body, document.body.appendChild(document.createElement('div')).attachShadow({ mode: 'closed' })]) {
          const frame = document.createElement('iframe');
          frame.srcdoc = child;
          host.append(frame);
        }
        document.body.insertAdjacentHTML('beforeend', '<object data="data:text/html,x"></object>');
        await new Promise((next) => setTimeout(next, 400));
        if (window.length) found.push('frames ' + window.length);
        throw new Error('found:' + found.join());
      })();
    <\/script>`);
    const note = await until(() => {
      const shown = made.querySelector('.live-note');
      return shown && !shown.hidden && shown.textContent;
    }, 'the result');
    check(/found:(?![a-z])/.test(note) && !window.child, note);
  });
});

test('What is still written is shown without its scripts, and then runs', async () => {
  await inChrome(async function () {
    const made = block('Dr', '<p>one</p><script>throw new Error("too early")<\/script>', true);
    made.dataset.title = 'Draft';
    const room = await until(() => made.querySelector('.live-room'), 'the card');
    await until(() => parseFloat(room.style.height) >= 72, 'the first height');
    made.querySelector('code').textContent += '<div style="height:200px"></div>';
    await until(() => parseFloat(room.style.height) > 200, 'it grows while it is written');
    check(made.querySelector('.live-note').hidden && !made.classList.contains('runs'), 'A draft ran its script');
    check(made.querySelector('.live-name').textContent === 'Draft', 'The name stays unfinished');
    const tall = room.style.height;
    made.remove();
    const done = block('Draft', '<p>one</p><div style="height:200px"></div>');
    const next = await until(() => done.querySelector('.live-room'), 'the finished card');
    check(next.style.height === tall, 'The chat jumps from ' + tall + ' to ' + next.style.height);
    await until(() => done.classList.contains('runs'), 'it runs');
  });
});

test('A fault is told and can be sent back; a block that froze the page waits', async () => {
  const frozen = '<p>frozen</p>';
  await inChrome(async function () {
    const bad = block('Broken', '<script>nothing.here()<\/script>');
    await until(() => !(bad.querySelector('.live-note') || { hidden: true }).hidden, 'the fault');
    bad.querySelector('.live-help').click();
    check(said.length === 1 && said[0][0] === 'fix' && /nothing/.test(said[0][2]), JSON.stringify(said));
    const waits = block('Frozen', '<p>frozen</p>');
    await until(() => !(waits.querySelector('.live-note') || { hidden: true }).hidden, 'the question');
    check(!waits.querySelector('iframe'), 'It ran again by itself');
    waits.querySelector('.live-help').click();
    await until(() => waits.classList.contains('runs'), 'it runs when asked');
    check(!localStorage.getItem('mesa.live.running'), 'The mark stays');
  }, `localStorage.setItem('mesa.live.running', sum(${JSON.stringify(frozen)}));`);
});

test('A frame cannot pass for Android', () => {
  const bridge = script('mesa-bridge.js');
  assert.match(bridge, /if \(event\.source && event\.source !== window\) return;\s+if \(event\.data === 'mesa-port'/);
});

'use strict';

// Runs a check in a page with the real style sheets, in the Chrome that GitHub's image ships.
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
  window.check = (ok, reason) => { if (!ok) throw new Error(reason); };
  window.until = async (ready, reason) => {
    for (let i = 0; i < 300; i += 1) {
      const value = ready();
      if (value) return value;
      await new Promise((next) => setTimeout(next, 50));
    }
    throw new Error('Never happened: ' + reason);
  };
}

/* The frames need real time, so the page tells this little server when it is done. */
async function inChrome({ body, scripts, before = '' }, check) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'mesa-page-'));
  const page = `<!doctype html><html data-theme="dark" data-motion="full">
    <style>${css}</style><body>${body}
    <script>(${tools.toString()})();${before}</script>
    ${scripts.map((name) => `<script>${script(name)}</script>`).join('')}<script>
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

module.exports = { css, inChrome, script };

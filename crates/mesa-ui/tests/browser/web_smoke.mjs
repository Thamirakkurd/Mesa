#!/usr/bin/env node
// Headless browser smoke test for the staged Mesa web bundle.
//
// Serves android/app/src/main/assets (produced by scripts/stage-web-assets.sh)
// on 127.0.0.1 under /assets/, the prefix the WebView asset loader uses, and
// drives it in a headless Chrome supplied by CI. It checks that the WASM app
// starts, the composer renders, "Choose model and run mode" opens the picker
// with "Manage providers", the sheet closes and the composer returns.
//
// No provider traffic is possible: every request that leaves the smoke server
// is aborted and fails the run. No test hooks are injected into the bundle.
//
// Usage:
//   node web_smoke.mjs --assets <staged assets dir> --deps <dir containing
//     node_modules/playwright-core> --chrome <chrome executable>

import { readdir, readFile, stat } from 'node:fs/promises';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import path from 'node:path';
import process from 'node:process';

const PREFIX = '/assets/';
const COMPOSER = '#composer-input';
const CHOOSER = 'button[title="Choose model and run mode"]';
const PROVIDERS_TEXT = 'Manage providers';
const SHEET_CLOSE = '.sheet-close:visible';
const START_TIMEOUT_MS = 90_000;
const STEP_TIMEOUT_MS = 20_000;
const POLL_MS = 200;
const WASM_ERROR = /wasm|webassembly|panick|RuntimeError|LinkError|CompileError|unreachable/i;

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.wasm': 'application/wasm',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.ico': 'image/x-icon',
  '.woff2': 'font/woff2',
  '.txt': 'text/plain; charset=utf-8',
};

class SmokeFailure extends Error {
  constructor(stage, message) {
    super(message);
    this.stage = stage;
  }
}

// First failure wins. Set by page, route and server listeners, read between steps.
const state = { fatal: null, external: new Set() };

function fail(stage, message) {
  state.fatal ??= { stage, message };
}

function clip(text) {
  return String(text).replace(/\s+/g, ' ').slice(0, 300);
}

function log(line) {
  console.log(line);
}

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i];
    if (!key?.startsWith('--') || i + 1 >= argv.length) {
      throw new Error(`bad argument: ${key}`);
    }
    out[key.slice(2)] = argv[i + 1];
  }
  for (const required of ['assets', 'deps', 'chrome']) {
    if (!out[required]) {
      throw new Error(`missing --${required}`);
    }
  }
  return out;
}

async function assertStaged(dir) {
  try {
    await stat(path.join(dir, 'index.html'));
  } catch {
    throw new SmokeFailure(
      'missing-assets',
      `no index.html in ${dir}; run scripts/stage-web-assets.sh first`,
    );
  }
  const files = await readdir(dir, { recursive: true });
  if (!files.some((name) => name.endsWith('.wasm'))) {
    throw new SmokeFailure('missing-assets', `no .wasm bundle under ${dir}`);
  }
}

function mimeFor(file) {
  return MIME[path.extname(file).toLowerCase()] ?? 'application/octet-stream';
}

// Serves only files under `root`, and only under /assets/. A miss is recorded
// as a failure: the WebView would fail the same request on device.
function serveAssets(root) {
  const base = path.resolve(root);
  return createServer(async (req, res) => {
    if (req.method !== 'GET' && req.method !== 'HEAD') {
      res.writeHead(405).end();
      return;
    }
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    if (!url.pathname.startsWith(PREFIX)) {
      res.writeHead(404).end();
      return;
    }
    let rel;
    try {
      rel = decodeURIComponent(url.pathname.slice(PREFIX.length));
    } catch {
      res.writeHead(400).end();
      return;
    }
    const file = path.resolve(base, rel);
    if (file !== base && !file.startsWith(base + path.sep)) {
      res.writeHead(403).end();
      return;
    }
    try {
      const info = await stat(file);
      if (!info.isFile()) {
        throw new Error('not a file');
      }
      const body = await readFile(file);
      res.writeHead(200, {
        'content-type': mimeFor(file),
        'content-length': body.length,
        'cache-control': 'no-store',
      });
      res.end(req.method === 'HEAD' ? undefined : body);
    } catch {
      fail('missing-asset', `${url.pathname} is not in the staged assets`);
      res.writeHead(404).end();
    }
  });
}

// Runs one step; converts failures into a SmokeFailure tagged with the step,
// unless a fatal page, route or server event happened first.
async function run(stage, action) {
  try {
    return await action();
  } catch (err) {
    if (state.fatal) {
      throw new SmokeFailure(state.fatal.stage, state.fatal.message);
    }
    if (err instanceof SmokeFailure) {
      throw err;
    }
    throw new SmokeFailure(stage, clip(err?.message ?? err));
  }
}

function throwIfFatal() {
  if (state.fatal) {
    throw new SmokeFailure(state.fatal.stage, state.fatal.message);
  }
}

async function waitFor(stage, timeoutMs, probe, describe) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    throwIfFatal();
    if (await probe()) {
      return;
    }
    if (Date.now() >= deadline) {
      const detail = describe ? `: ${await describe()}` : '';
      throw new SmokeFailure(stage, `timed out after ${timeoutMs / 1000} s${detail}`);
    }
    await new Promise((resolve) => setTimeout(resolve, POLL_MS));
  }
}

const visible = (locator) => locator.first().isVisible();

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const assetsDir = path.resolve(args.assets);
  await assertStaged(assetsDir);

  let chromium;
  try {
    const requireDeps = createRequire(path.join(path.resolve(args.deps), 'package.json'));
    ({ chromium } = requireDeps('playwright-core'));
  } catch (err) {
    throw new SmokeFailure(
      'setup',
      `cannot load playwright-core from ${args.deps}: ${clip(err.message)}`,
    );
  }

  const server = serveAssets(assetsDir);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;

  let browser;
  let context;
  try {
    browser = await run('browser-launch', () =>
      chromium.launch({ executablePath: args.chrome, headless: true }),
    );
    context = await run('browser-launch', () =>
      browser.newContext({ viewport: { width: 412, height: 915 }, colorScheme: 'dark' }),
    );

    // Only the smoke server may answer. Anything else is a provider or
    // third-party request, so it is refused and the run fails.
    await context.route('**/*', (route) => {
      const url = new URL(route.request().url());
      if (url.origin === origin) {
        return route.continue();
      }
      const host = url.host || url.protocol;
      state.external.add(host);
      const hosts = [...state.external].join(', ');
      fail('network-isolation', `blocked a request outside the smoke server: ${hosts}`);
      return route.abort();
    });

    const page = await context.newPage();
    page.on('pageerror', (err) => {
      fail('wasm-startup', `uncaught page error: ${clip(err.message)}`);
    });
    page.on('console', (msg) => {
      if (msg.type() === 'error' && WASM_ERROR.test(msg.text())) {
        fail('wasm-startup', `console error: ${clip(msg.text())}`);
      }
    });

    const providers = () => page.getByText(PROVIDERS_TEXT, { exact: true });
    const describeBody = () =>
      page
        .evaluate(() => document.body?.innerText ?? '')
        .then((text) => `body text was "${clip(text)}"`)
        .catch(() => 'page is not readable');

    await run('page-load', () =>
      page.goto(`${origin}/assets/index.html`, {
        waitUntil: 'domcontentloaded',
        timeout: START_TIMEOUT_MS,
      }),
    );
    log('ok   page loaded from the staged assets');

    await run('composer', () =>
      waitFor('composer', START_TIMEOUT_MS, () => visible(page.locator(COMPOSER)), describeBody),
    );
    log('ok   composer rendered');

    await run('picker-open', async () => {
      await page.locator(CHOOSER).click({ timeout: STEP_TIMEOUT_MS });
      await waitFor('picker-open', STEP_TIMEOUT_MS, () => visible(providers()));
    });
    log('ok   model picker opened with "Manage providers"');

    await run('sheet-close', async () => {
      await page.locator(SHEET_CLOSE).first().click({ timeout: STEP_TIMEOUT_MS });
      await waitFor('sheet-close', STEP_TIMEOUT_MS, async () => !(await visible(providers())));
    });
    log('ok   picker sheet closed');

    await run('composer-return', () =>
      waitFor('composer-return', STEP_TIMEOUT_MS, async () =>
        (await visible(page.locator(COMPOSER))) && (await visible(page.locator(CHOOSER))),
      ),
    );
    log('ok   composer returned');

    // Pilot Live Try demo: local and offline by construction (no permission,
    // microphone, shell, model or connection). Reached through Menu > Settings
    // > Assistant, then one press of "Find in demo" must outline the synthetic
    // Search button.
    await run('pilot-live-demo', async () => {
      // Tab bar item (Press: role=button, aria-label=Menu), then the header
      // Settings icon (title=Settings), then the Assistant row (aria-label).
      await page
        .locator('nav.tabbar')
        .getByRole('button', { name: 'Menu', exact: true })
        .click({ timeout: STEP_TIMEOUT_MS });
      await page.locator('button[title="Settings"]').click({ timeout: STEP_TIMEOUT_MS });
      await page
        .getByRole('button', { name: 'Assistant', exact: true })
        .click({ timeout: STEP_TIMEOUT_MS });
      // The demo now lives two disclosures down: Assistant > Advanced · Shizuku
      // and phone tools > Advanced · Pilot and Preview.
      await page
        .getByText('Advanced · Shizuku and phone tools')
        .click({ timeout: STEP_TIMEOUT_MS });
      await page
        .getByText('Advanced · Pilot and Preview')
        .click({ timeout: STEP_TIMEOUT_MS });
      await page.getByRole('button', { name: 'Find in demo' }).click({ timeout: STEP_TIMEOUT_MS });
      await waitFor('pilot-live-demo', STEP_TIMEOUT_MS, () =>
        visible(page.getByText('Found one', { exact: false })),
      );
      await waitFor('pilot-live-outline', STEP_TIMEOUT_MS, () =>
        visible(page.locator('.pilot-demo-outline')),
      );
    });
    log('ok   Pilot Live Try demo outlined the synthetic control offline');

    // Live session panel (Settings > Assistant > Advanced, below the Try demo). Nothing
    // is read, sent or tapped here: with an empty task Start stays disabled, and
    // no request can leave the smoke server.
    await run('pilot-session-panel', async () => {
      const task = page.locator('.pilot-session textarea');
      const start = page.getByRole('button', { name: 'Start typed task' });
      await waitFor('pilot-session-panel', STEP_TIMEOUT_MS, () => visible(task));
      await task.fill('');
      await waitFor('pilot-session-panel', STEP_TIMEOUT_MS, () => start.isDisabled());
    });
    log('ok   Live session panel is visible and Start waits for a task');

    // Readiness rows, Hands-free state and Recheck. Recheck only asks the daemon
    // for the current rows; nothing is read, sent or tapped.
    await run('pilot-session-readiness', async () => {
      const readiness = page.locator('.pilot-live-readiness');
      await waitFor('pilot-session-readiness', STEP_TIMEOUT_MS, () => visible(readiness));
      await waitFor('pilot-session-readiness', STEP_TIMEOUT_MS, () =>
        visible(readiness.getByText('Hands-free: off')),
      );
      await waitFor('pilot-session-readiness', STEP_TIMEOUT_MS, () =>
        visible(page.getByRole('button', { name: 'Recheck' })),
      );
      // Hands-free starts only when every readiness row it needs is ready, so
      // with the Shizuku row not ready the button is shown and disabled.
      const handsFree = page.getByRole('button', { name: 'Start Hands-free' });
      await waitFor('pilot-session-readiness', STEP_TIMEOUT_MS, () => visible(handsFree));
      await waitFor('pilot-session-readiness', STEP_TIMEOUT_MS, () => handsFree.isDisabled());
    });
    log('ok   Live session shows readiness, Hands-free off, Recheck and a disabled Start Hands-free');

    // Speech card on a clean phone. No daemon answers in this smoke, so the card
    // shows the checking stage: no install button, the microphone as checking,
    // and the Start reason. Frame-fed stages are covered by the Rust tests.
    await run('pilot-session-speech', async () => {
      const card = page.locator('.pilot-speech');
      await waitFor('pilot-session-speech', STEP_TIMEOUT_MS, () => visible(card));
      await waitFor('pilot-session-speech', STEP_TIMEOUT_MS, () =>
        visible(card.getByText('Checking speech setup')),
      );
      await waitFor('pilot-session-speech', STEP_TIMEOUT_MS, () =>
        visible(card.getByText('Microphone: checking')),
      );
      const install = await page.getByRole('button', { name: 'Install Whisper' }).count();
      if (install !== 0) {
        throw new Error('a clean phone must not offer an install before the probe answers');
      }
    });
    log('ok   Clean phone speech card shows checking, no install action, and the Start reason');

    throwIfFatal();
    log('web smoke passed');
  } finally {
    await context?.close().catch(() => {});
    await browser?.close().catch(() => {});
    server.close();
  }
}

main().catch((err) => {
  const stage = err instanceof SmokeFailure ? err.stage : 'unexpected';
  console.error(`::error::web smoke failed at ${stage}: ${clip(err?.message ?? err)}`);
  process.exitCode = 1;
});

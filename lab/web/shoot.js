// Pictures at the size of a phone, and how long a change takes to be seen.
const { chromium } = require('playwright'), fs = require('fs'), path = require('path');
const [, , url, name, root] = process.argv;
(async () => {
  const b = await chromium.launch(), c = await b.newContext({ viewport: { width: 365, height: 660 }, deviceScaleFactor: 2.6, isMobile: true, hasTouch: true });
  const p = await c.newPage(), wrong = []; p.on('pageerror', e => wrong.push(String(e).slice(0, 200)));
  const t = Date.now(); await p.goto(url, { waitUntil: 'load', timeout: 120000 }).catch(e => console.log('goto', String(e).slice(0, 200)));
  await p.waitForTimeout(12000); console.log('@@@ page', p.url(), 'title', await p.title(), 'after', Date.now() - t - 12000, 'ms; errors', wrong.length, wrong[0] || '');
  await p.screenshot({ path: `out/${name}.png` });
  const links = await p.evaluate(() => [...new Set([...document.querySelectorAll('a[href]')].map(a => a.href.split('#')[0]))].filter(h => h.startsWith(location.origin)));
  console.log('@@@ links to own pages:', links.length, links.slice(0, 12).join(' '));
  // A word of the page that stands in exactly one file of the project.
  const words = await p.evaluate(() => { const w = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT), all = []; while (w.nextNode()) { const s = w.currentNode.textContent.trim(), e = w.currentNode.parentElement; if (s.length > 5 && s.length < 40 && /^[\w ,.!'-]+$/.test(s) && e.offsetWidth && !['SCRIPT', 'STYLE'].includes(e.tagName)) all.push(s); } return [...new Set(all)].slice(0, 40); });
  const files = []; (function walk(d, deep) { for (const e of fs.readdirSync(d, { withFileTypes: true })) { if (/^(node_modules|\.|dist|build|vendor|public$|target|test|i18n|locales?$)/.test(e.name)) continue; const f = path.join(d, e.name); if (e.isDirectory()) deep < 9 && walk(f, deep + 1); else if (/\.(tsx?|jsx?|vue|svelte|astro|html|php|md|mdx|rs|py|erb|json5?)$/.test(e.name) && fs.statSync(f).size < 200000 && !/lock|test|spec|stories/.test(e.name)) files.push(f); } })(root, 0);
  const texts = files.map(f => [f, fs.readFileSync(f, 'utf8')]);
  for (const word of words) {
    const at = texts.filter(([, t]) => t.includes(word)); if (at.length !== 1 || at[0][1].split(word).length !== 2) continue;
    const [file, text] = at[0], other = word.slice(0, -4) + 'MESA'; const s = Date.now(); fs.writeFileSync(file, text.replace(word, other));
    const seen = await p.waitForFunction(w => document.body.innerText.toLowerCase().includes(w.toLowerCase()), other, { timeout: 15000 }).then(() => true, () => false);
    console.log('@@@ change of', JSON.stringify(word), 'in', path.relative(root, file), seen ? `seen by itself after ${Date.now() - s} ms` : 'not seen by itself');
    if (!seen) { await p.reload(); await p.waitForTimeout(3000); console.log('@@@ after loading again:', await p.evaluate(w => document.body.innerText.toLowerCase().includes(w.toLowerCase()), other)); }
    fs.writeFileSync(file, text); break;
  }
  await b.close(); process.exit(0);
})().catch(e => { console.log('shoot', e); process.exit(0); });

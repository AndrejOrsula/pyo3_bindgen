// Drives the built playground in a real browser: Pyodide and the WebAssembly
// build of pyo3_bindgen, served under the same path as on GitHub Pages.
//
//   PLAYGROUND_SITE      built site (default: ../target/site)
//   PLAYGROUND_ENGINE    chromium (default), firefox, or webkit, as installed by
//                        `npx playwright-core install`
//   PLAYGROUND_BROWSER   a Chrome or Chromium executable to use instead of Playwright's
//   PLAYGROUND_EVIDENCE  directory for screenshots (default: a system temporary directory)
//   PLAYGROUND_OFFLINE=1 skips the case that installs from PyPI
//
// Needs network access for Pyodide from jsDelivr.

import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize, resolve, sep } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { chromium, firefox, webkit } from 'playwright-core';

const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(process.env.PLAYGROUND_SITE ?? join(here, '..', 'target', 'site'));
const evidence = resolve(process.env.PLAYGROUND_EVIDENCE ?? mkdtempSync(join(tmpdir(), 'pyo3-bindgen-playground-ui-')));
const scratch = mkdtempSync(join(tmpdir(), 'pyo3-bindgen-playground-dl-'));
const ENGINE = process.env.PLAYGROUND_ENGINE || 'chromium';
const ROUTE = '/pyo3_bindgen/playground/';
const READY_TIMEOUT = 120_000;
const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json',
  '.py': 'text/x-python; charset=utf-8',
  '.whl': 'application/zip',
};

// A same-origin parent page, like the portfolio, that records the embedding messages.
const EMBED = `<!doctype html><meta charset="utf-8"><title>host</title><link rel="icon" href="data:,">
<iframe id="demo" src="${ROUTE}" style="width:1100px;height:760px;border:0"></iframe>
<script>
  window.messages = [];
  addEventListener('message', (event) => {
    if (event.source === document.getElementById('demo').contentWindow && event.origin === location.origin) {
      window.messages.push(event.data);
    }
  });
</script>`;

let server;
let origin;
let browser;

// Firefox deprecates the legacy WebAssembly exception handling that Pyodide's own
// build still uses; the warning names no defect of this page.
const UPSTREAM_WARNINGS = [/The WebAssembly exception handling 'try' instruction is deprecated/];

function recordProblems(page) {
  const problems = [];
  page.on('console', (message) => {
    const text = message.text();
    if (message.type() === 'error' || (message.type() === 'warning' && !UPSTREAM_WARNINGS.some((known) => known.test(text)))) {
      problems.push(`${message.type()}: ${text}`);
    }
  });
  page.on('pageerror', (error) => problems.push(`pageerror: ${error.message}`));
  return problems;
}

function serve(request, response) {
  const path = decodeURIComponent(new URL(request.url, 'http://localhost').pathname);
  if (path === '/embed.html') {
    response.writeHead(200, { 'content-type': TYPES['.html'] });
    response.end(EMBED);
    return;
  }
  if (!path.startsWith(ROUTE)) {
    response.writeHead(404).end();
    return;
  }
  let file = normalize(join(site, path.slice(ROUTE.length)));
  if (file !== site && !file.startsWith(site + sep)) {
    response.writeHead(403).end();
    return;
  }
  try {
    if (statSync(file).isDirectory()) file = join(file, 'index.html');
    const body = readFileSync(file);
    response.writeHead(200, { 'content-type': TYPES[extname(file)] ?? 'application/octet-stream' });
    response.end(body);
  } catch {
    response.writeHead(404).end();
  }
}

async function openPlayground({ viewport = { width: 1280, height: 800 }, colorScheme = 'light', hash = '' } = {}) {
  const context = await browser.newContext({ viewport, colorScheme, acceptDownloads: true });
  const page = await context.newPage();
  const problems = recordProblems(page);
  await page.goto(`${origin}${ROUTE}${hash}`);
  return { context, page, problems };
}

const waitForReady = (page) =>
  page.waitForFunction(() => document.getElementById('status').dataset.state === 'ready', null, { timeout: READY_TIMEOUT });

// The first generation runs by itself once Python is ready.
async function waitForOutput(page) {
  await waitForReady(page);
  await page.waitForFunction(
    () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stats').textContent !== '',
    null,
    { timeout: READY_TIMEOUT },
  );
}

const shot = (page, name, fullPage = false) =>
  page.screenshot({ path: join(evidence, `${ENGINE}-${name}.png`), fullPage });

// The entry names of a ZIP archive, from its central directory.
function zipEntries(bytes) {
  const end = bytes.lastIndexOf(Buffer.from('PK\x05\x06', 'latin1'));
  assert.ok(end >= 0, 'not a ZIP archive');
  const names = [];
  let offset = bytes.readUInt32LE(end + 16);
  for (let index = bytes.readUInt16LE(end + 10); index > 0; index--) {
    assert.equal(bytes.readUInt32LE(offset), 0x02014b50);
    const [name, extra, comment] = [28, 30, 32].map((field) => bytes.readUInt16LE(offset + field));
    names.push(bytes.toString('utf8', offset + 46, offset + 46 + name));
    offset += 46 + name + extra + comment;
  }
  return names;
}

before(async () => {
  mkdirSync(evidence, { recursive: true });
  server = createServer(serve);
  await new Promise((done) => server.listen(0, '127.0.0.1', done));
  origin = `http://127.0.0.1:${server.address().port}`;
  const engine = { chromium, firefox, webkit }[ENGINE];
  assert.ok(engine, `unknown PLAYGROUND_ENGINE: ${ENGINE}`);
  const executablePath = ENGINE === 'chromium' ? process.env.PLAYGROUND_BROWSER || undefined : undefined;
  browser = await engine.launch({ executablePath, headless: true });
});

after(async () => {
  await browser?.close();
  server?.close();
  rmSync(scratch, { recursive: true, force: true });
  console.log(`screenshots: ${evidence}`);
});

describe('playground', () => {
  for (const [name, viewport, colorScheme] of [
    ['desktop-light', { width: 1280, height: 800 }, 'light'],
    ['desktop-dark', { width: 1280, height: 800 }, 'dark'],
    ['mobile', { width: 390, height: 844 }, 'light'],
  ]) {
    it(`generates the example on load (${name})`, async () => {
      const { context, page, problems } = await openPlayground({ viewport, colorScheme });
      await waitForOutput(page);
      // The page opens on the overview, after the steps of getting ready.
      assert.deepEqual(await page.$$eval('#steps li', (items) => items.map((item) => item.dataset.state)), ['done', 'done', 'active']);
      assert.equal(await page.getAttribute('#view-overview', 'aria-selected'), 'true');
      assert.match(await page.textContent('#view'), /mod orbit/);
      assert.match(await page.textContent('#stats'), /\d+ functions? · \d+ class(es)? · .* lines of Rust · \d+ ms/);
      assert.equal(await page.isVisible('#view-types'), true, 'the type map offers itself');
      const overflow = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
      assert.ok(overflow <= 0, `page overflows by ${overflow}px`);
      await shot(page, name, name === 'mobile');
      await page.click('#view-crate');
      assert.match(await page.textContent('#code-text'), /pub mod orbit \{/);
      assert.equal(await page.locator('#files [role="tab"]').count(), 6);
      assert.equal(await page.getAttribute('#files [role="tab"][aria-selected="true"]', 'data-path'), 'src/bindings.rs');
      assert.deepEqual(problems, []);
      await context.close();
    });
  }

  // A short window, or the frame of an embedding page, scrolls rather than overlapping controls.
  for (const viewport of [{ width: 760, height: 600 }, { width: 1280, height: 600 }]) {
    it(`keeps controls apart in a ${viewport.width}x${viewport.height} window`, async () => {
      const { context, page, problems } = await openPlayground({ viewport });
      await waitForOutput(page);
      const layout = await page.evaluate(() => {
        const box = (selector) => document.querySelector(selector).getBoundingClientRect();
        const fits = (selector) => {
          const element = document.querySelector(selector);
          return element.scrollWidth <= element.clientWidth;
        };
        return {
          columns: box('#editor').top < box('#code-wrap').bottom && box('#editor').right <= box('#code-wrap').left,
          source: box('#editor').bottom <= box('.options').top,
          run: box('.run').bottom <= box('.foot').top,
          code: box('#code-wrap').bottom <= box('#stats').top,
          tabs: fits('.tabs') && fits('#views'),
        };
      });
      assert.deepEqual(layout, { columns: true, source: true, run: true, code: true, tabs: true });
      await shot(page, `short-${viewport.width}`, true);
      // Open options leave the source its height; the input pane scrolls instead,
      // with the run controls kept in view.
      await page.click('#options summary');
      const open = await page.evaluate(() => {
        const box = (selector) => document.querySelector(selector).getBoundingClientRect();
        const pane = box('.pane.input');
        return {
          source: box('#editor').height >= 150 && box('#editor').bottom <= box('.option-groups').top,
          run: box('.run').bottom <= pane.bottom + 1 && box('.run').top >= pane.top,
        };
      });
      assert.deepEqual(open, { source: true, run: true });
      await shot(page, `short-${viewport.width}-options`);
      assert.deepEqual(problems, []);
      await context.close();
    });
  }

  it('works from the keyboard and reports errors', async () => {
    const { context, page, problems } = await openPlayground();
    await waitForOutput(page);
    await page.click('#view-crate');
    // Arrow keys move between the input tabs.
    await page.focus('#tab-source');
    await page.keyboard.press('ArrowRight');
    assert.equal(await page.isVisible('#panel-package'), true);
    await page.keyboard.press('ArrowRight');
    assert.equal(await page.isVisible('#panel-module'), true);
    await page.keyboard.press('Home');
    assert.equal(await page.isVisible('#panel-source'), true);

    await page.fill('#source', 'def broken(:\n    pass\n');
    await page.focus('#source');
    await page.keyboard.press('Control+Enter');
    await page.waitForSelector('#message:not([hidden])');
    assert.match(await page.textContent('#message'), /^SyntaxError: invalid syntax \(line 1\) Show line 1$/);
    assert.equal(await page.isVisible('#source-error'), true, 'the editor marks the line');
    assert.equal(await page.isVisible('#empty'), true, 'a failed run clears the old output');
    assert.equal(await page.isDisabled('#copy'), true);
    // The message points at the line in the pasted code.
    await page.click('#message button');
    assert.equal(
      await page.evaluate(() => {
        const source = document.getElementById('source');
        return source.value.slice(source.selectionStart, source.selectionEnd);
      }),
      'def broken(:',
    );

    await page.fill('#source', '"""<img src=x onerror="window.injected = 1">"""\ndef ok() -> int:\n    """<b>bold</b>"""\n    return 1\n');
    await page.keyboard.press('Control+Enter');
    await page.waitForFunction(() => document.getElementById('code-text').textContent.includes('pub fn ok'));
    assert.equal(await page.locator('#code-text img, #code-text b, #source-colors img, #source-colors b').count(), 0, 'docstrings render as text');
    assert.equal(await page.evaluate(() => window.injected), undefined);
    // A module name that Rust cannot use is reported before Python runs.
    await page.fill('#source-module', 'type');
    await page.click('#generate');
    await page.waitForSelector('#message:not([hidden])');
    assert.match(await page.textContent('#message'), /uses the keyword 'type', which Rust cannot name$/);
    await page.fill('#source-module', 'orbit');

    await page.click('#tab-module');
    await page.fill('#modules', 'does_not_exist');
    await page.keyboard.press('Control+Enter');
    await page.waitForSelector('#message:not([hidden])');
    assert.equal(await page.textContent('#message'), "ModuleNotFoundError: No module named 'does_not_exist'");
    await page.fill('#modules', 'xml');
    await page.keyboard.press('Control+Enter');
    await page.waitForSelector('#warnings:not([hidden])', { timeout: READY_TIMEOUT });
    assert.match(await page.textContent('#warnings'), /^\d+ warnings?( · incomplete)?$/);
    // Large outputs skip highlighting and say so, as a note rather than an error.
    assert.match(await page.textContent('#note'), /^This output has \d+\.\d MB, so it is shown without colours\.$/);
    assert.equal(await page.isHidden('#message'), true);
    // The warnings link opens the report at its warnings.
    await page.click('#warnings');
    assert.equal(await page.getAttribute('#view-report', 'aria-selected'), 'true');
    assert.match(await page.textContent('#view .warnings-title'), /^\d+ warnings?$/);
    await shot(page, 'keyboard-after-errors');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('generates a module, shares it in the link and restores it', async () => {
    const { context, page, problems } = await openPlayground();
    await waitForOutput(page);
    await page.click('#view-crate');
    await page.click('#tab-module');
    await page.click('.chip[data-modules="json"]');
    await page.waitForFunction(() => document.getElementById('code-text').textContent.includes('pub mod json'));
    assert.match(page.url(), /#modules=json$/);
    await page.reload();
    await waitForOutput(page);
    await page.click('#view-crate');
    assert.equal(await page.getAttribute('#tab-module', 'aria-selected'), 'true');
    assert.match(await page.textContent('#code-text'), /pub mod json \{/);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('restores pasted Unicode code from a link', async () => {
    const source = '"""Ångström → ∞."""\ndef wavelength() -> float:\n    """Returns 1 Å."""\n    return 1e-10\n';
    const { context, page, problems } = await openPlayground();
    await waitForOutput(page);
    await page.click('#view-crate');
    await page.fill('#source', source);
    await page.fill('#source-module', 'optics');
    await page.click('#generate');
    await page.waitForFunction(() => document.getElementById('code-text').textContent.includes('pub mod optics'));
    await page.waitForURL(/#name=optics&z=[\w-]+$/);
    const link = page.url();
    await page.goto('about:blank');
    await page.goto(link);
    await waitForOutput(page);
    await page.click('#view-crate');
    assert.equal(await page.inputValue('#source'), source);
    assert.match(await page.textContent('#code-text'), /Returns 1 Å\./);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('copies the file and downloads a crate that unpacks', async () => {
    const { context, page, problems } = await openPlayground();
    // Only Chromium lets a test grant clipboard access; elsewhere the page falls
    // back to selecting the text, which the button says.
    if (ENGINE === 'chromium') await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
    await waitForOutput(page);
    // The overview copies as tab-separated Python and Rust; a file copies as itself.
    if (ENGINE === 'chromium') {
      await page.click('#copy');
      assert.match(await page.evaluate(() => navigator.clipboard.readText()), /^mod orbit\nclass Orbit\tstruct Orbit\n/);
    }
    await page.click('#view-crate');
    await page.click('#copy');
    if (ENGINE === 'chromium') {
      assert.equal(await page.evaluate(() => navigator.clipboard.readText()), await page.textContent('#code-text'));
      assert.equal(await page.textContent('#copy'), 'Copied');
    } else {
      assert.match(await page.textContent('#copy'), /^(Copied|Press Ctrl\+C)$/);
    }

    const [download] = await Promise.all([page.waitForEvent('download'), page.click('#download')]);
    assert.equal(download.suggestedFilename(), 'orbit_bindings.zip');
    const zip = join(scratch, 'orbit_bindings.zip');
    await download.saveAs(zip);
    assert.deepEqual(
      zipEntries(readFileSync(zip)),
      ['.gitignore', 'Cargo.toml', 'README.md', 'orbit.py', 'src/bindings.rs', 'src/main.rs'].map((path) => `orbit_bindings/${path}`),
    );
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('cancels a long generation and recovers', async () => {
    const { context, page, problems } = await openPlayground();
    await waitForOutput(page);
    await page.click('#view-crate');
    // Importing this module keeps Python busy far longer than the test waits.
    await page.fill('#source', 'import time\ntime.sleep(600)\n');
    await page.fill('#source-module', 'sleepy');
    await page.click('#generate');
    await page.waitForSelector('#cancel:not([hidden])');
    assert.equal(await page.isDisabled('#generate'), true);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => document.getElementById('note').textContent.startsWith('Cancelled'));
    await waitForReady(page);
    await page.fill('#source', 'def awake() -> bool:\n    return True\n');
    await page.click('#generate');
    await page.waitForFunction(() => document.getElementById('code-text').textContent.includes('pub fn awake'));
    assert.equal(await page.isHidden('#message'), true);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('tells its parent page that it is ready', async () => {
    const context = await browser.newContext();
    const page = await context.newPage();
    const problems = recordProblems(page);
    await page.goto(`${origin}/embed.html`);
    await page.waitForFunction(() => window.messages.length > 0, null, { timeout: READY_TIMEOUT });
    const [message] = await page.evaluate(() => window.messages);
    const config = JSON.parse(readFileSync(join(site, 'playground.json'), 'utf8'));
    assert.deepEqual(message, { type: 'wasm-demo-ready', protocol: 1, id: 'pyo3_bindgen', build: config.build });
    const frame = page.frame({ url: new RegExp(ROUTE) });
    await frame.waitForFunction(() => document.getElementById('stats').textContent !== '', null, { timeout: READY_TIMEOUT });
    await page.screenshot({ path: join(evidence, 'embedded.png') });
    assert.equal(await page.evaluate(() => window.messages.length), 1, 'no error follows the ready message');
    // Embedded, the page drops what the host page already says, and follows the host's theme.
    assert.equal(await frame.evaluate(() => document.documentElement.classList.contains('embedded')), true);
    assert.equal(await frame.isHidden('.foot .about'), true);
    assert.equal(await frame.evaluate(() => document.documentElement.dataset.theme), 'light');
    await page.evaluate(() => document.documentElement.setAttribute('data-theme', 'dark'));
    await frame.waitForFunction(() => document.documentElement.dataset.theme === 'dark');
    await page.screenshot({ path: join(evidence, 'embedded-dark.png') });
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('offers the generator options and keeps them in the link', async () => {
    const { context, page, problems } = await openPlayground();
    await waitForOutput(page);
    await page.click('#view-crate');
    const checked = (key) => page.isChecked(`[data-option="${key}"]`);
    assert.equal(await checked('generate_docs'), true);
    assert.equal(await checked('include_private'), false);
    assert.equal(await checked('call_builders'), false);
    assert.equal(await page.textContent('#options-changed'), '');
    // A changed option generates again by itself.
    await page.click('#options summary');
    await page.uncheck('[data-option="generate_docs"]');
    await page.waitForFunction(() => !document.getElementById('code-text').textContent.includes('/// Two-body orbits'));
    assert.equal(await page.textContent('#options-changed'), '1 changed');
    await page.waitForURL(/#example=orbit&opt=no-generate_docs$/);
    await page.reload();
    await waitForOutput(page);
    await page.click('#view-crate');
    assert.equal(await checked('generate_docs'), false);
    assert.doesNotMatch(await page.textContent('#code-text'), /\/\/\/ Two-body orbits/);
    // The README of the crate says how to generate the same bindings again.
    await page.click('#files [data-path="README.md"]');
    assert.match(await page.textContent('#code-text'), /generate_docs\(false\)/);
    await page.click('#files [data-path="src/bindings.rs"]');
    await page.click('#options summary');
    await page.click('#options-reset');
    await page.waitForFunction(() => document.getElementById('code-text').textContent.includes('/// Two-body orbits'));
    assert.equal(await page.textContent('#options-changed'), '');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('maps Python types to Rust types and reports the run', async () => {
    const { context, page, problems } = await openPlayground({ hash: '#example=inventory' });
    await waitForOutput(page);
    await page.click('#view-types');
    const types = await page.textContent('#view');
    assert.match(types, /inventory\.total/);
    assert.match(types, /\d+ of \d+ falls? back to a more general type/);
    assert.ok((await page.locator('#view .rust-type', { hasText: '&[Item]' }).count()) > 0, 'list[Item] maps to &[Item]');
    assert.ok((await page.locator('#view .reason.fallback').count()) > 0);
    await shot(page, 'types');
    // A Rust type leads to its member in the bindings.
    await page.evaluate(() => {
      const header = [...document.querySelectorAll('#view tr.symbol')].find((row) => row.textContent.startsWith('inventory.total '));
      header.nextElementSibling.querySelector('.rust-type').click();
    });
    assert.equal(await page.getAttribute('#view-crate', 'aria-selected'), 'true');
    assert.equal(await page.getAttribute('#files [aria-selected="true"]', 'data-path'), 'src/bindings.rs');
    assert.equal(await page.textContent('#toolbar-note'), 'Back to type map');
    assert.match(await page.getAttribute('#toolbar-note button', 'title'), /^total, line \d+$/);
    await page.click('#view-report');
    const report = await page.textContent('#view');
    assert.match(report, /Generatorpyo3_bindgen \d+\.\d+\.\d+/);
    assert.match(report, /No warnings/);
    await shot(page, 'report');
    // The view stays when the code generates again.
    await page.selectOption('#example', 'palette');
    await page.waitForFunction(() => document.getElementById('view').textContent.includes('palette'));
    assert.equal(await page.getAttribute('#view-report', 'aria-selected'), 'true');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('generates while the code is edited and keeps the last good output', async () => {
    const { context, page, problems } = await openPlayground();
    await waitForOutput(page);
    await page.click('#view-crate');
    const source = await page.inputValue('#source');
    await page.fill('#source', `${source}\n\ndef extra(n: int) -> list[int]:\n    return list(range(n))\n`);
    await page.waitForFunction(() => document.getElementById('code-text').textContent.includes('pub fn extra'));
    await page.waitForURL(/#name=orbit&z=[\w-]+$/);
    assert.equal(await page.inputValue('#example'), '', 'edited code is no longer the example');
    await page.fill('#source', `${await page.inputValue('#source')}def broken(:\n`);
    await page.waitForSelector('#stale:not([hidden])');
    assert.match(await page.textContent('#code-text'), /pub fn extra/);
    assert.match(await page.textContent('#message'), /^SyntaxError/);
    await shot(page, 'stale');
    // Without live generation, edits wait for the button.
    await page.uncheck('#live');
    await page.fill('#source', 'def later() -> int:\n    return 1\n');
    await page.waitForTimeout(1500);
    assert.equal(await page.isVisible('#stale'), true);
    await page.click('#generate');
    await page.waitForFunction(() => document.getElementById('code-text').textContent.includes('pub fn later'));
    assert.equal(await page.isHidden('#stale'), true);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('switches between the examples', async () => {
    const { context, page, problems } = await openPlayground();
    await waitForOutput(page);
    await page.click('#view-crate');
    for (const [name, expected] of [
      ['shapes', /pub trait ShapeMethods/],
      ['palette', /pub enum Colour \{/],
      ['inventory', /pub struct Item\b/],
      ['greeting', /fn greet_builder/],
    ]) {
      await page.selectOption('#example', name);
      await page.waitForFunction((module) => document.getElementById('code-text').textContent.includes(`pub mod ${module} {`), name);
      assert.match(await page.textContent('#code-text'), expected, name);
      assert.equal(await page.inputValue('#source-module'), name);
    }
    // The greeting example turns call builders on, and says so.
    assert.equal(await page.isChecked('[data-option="call_builders"]'), true);
    assert.match(await page.textContent('#note'), /call builders/);
    await page.waitForURL(/#example=greeting&opt=call_builders$/);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('pairs each Python item with its Rust in the overview', async () => {
    const { context, page, problems } = await openPlayground();
    await waitForOutput(page);
    const rows = page.locator('#view .api-row');
    const row = (text) => rows.filter({ hasText: text }).first();
    assert.match(await row('def period(semi_major_axis: float) -> float').textContent(), /fn period\(py: Python<'_>, p_semi_major_axis: f64\) -> PyResult<f64>/);
    assert.match(await row('apoapsis: float').textContent(), /^property/i);
    assert.match(await row('MU_EARTH: float').textContent(), /fn set_MU_EARTH\(py: Python<'_>, p_value: f64\) -> PyResult<\(\)>/);
    // Pointing at a row marks its Python in the editor.
    await row('apoapsis: float').hover();
    const marked = await page.evaluate(() => {
      const mark = document.getElementById('source-focus');
      const source = document.getElementById('source');
      const line = Math.round((parseFloat(mark.style.top) - parseFloat(getComputedStyle(source).paddingTop)) / parseFloat(getComputedStyle(source).lineHeight)) + 1;
      return { hidden: mark.hidden, text: source.value.split('\n')[line - 1].trim() };
    });
    assert.deepEqual(marked, { hidden: false, text: 'def apoapsis(self) -> float:' });
    await shot(page, 'overview-hover');
    // Selecting a row shows its Rust, with a way back.
    await row('apoapsis: float').click();
    assert.equal(await page.getAttribute('#view-crate', 'aria-selected'), 'true');
    assert.equal(await page.isVisible('#line-mark'), true);
    assert.equal(await page.isHidden('#source-focus'), true);
    await page.click('#toolbar-note button');
    assert.equal(await page.getAttribute('#view-overview', 'aria-selected'), 'true');
    for (const [name, expected] of [
      ['shapes', [/class Circle\(Shape\)/, /Circle::new\(py: Python<'_>, p_radius: f64\)/]],
      ['palette', [/RED = 1\s*Colour::Red/, /class Finish\(StrEnum\)/]],
      ['inventory', [/name: str/, /fn set_name\(&self, py: Python<'_>, p_value: &str\)/]],
      ['greeting', [/fn greet_builder/, /\.with_greeting\(…\)/, /\.call\(\)/]],
    ]) {
      await page.selectOption('#example', name);
      await page.waitForFunction((module) => document.getElementById('view').textContent.includes(`mod ${module}`), name);
      const text = await page.textContent('#view');
      for (const pattern of expected) assert.match(text, pattern, name);
    }
    await shot(page, 'overview-greeting');
    // The editor colours the code and numbers its lines.
    assert.ok((await page.locator('#source-colors .tok-keyword').count()) > 0);
    const lines = (await page.inputValue('#source')).split('\n').length;
    assert.equal((await page.textContent('#source-gutter')).split('\n').length, lines);
    // Typing past the bottom scrolls the editor, not the textarea over the
    // colours, so both stay aligned and the caret stays in view.
    await page.focus('#source');
    await page.keyboard.press('ControlOrMeta+End');
    for (let index = 0; index < 20; index += 1) await page.keyboard.type(`\nvalue_${index} = ${index}`);
    const editor = await page.evaluate(() => {
      const box = document.getElementById('editor');
      const source = document.getElementById('source');
      const height = parseFloat(getComputedStyle(source).lineHeight);
      const caret = parseFloat(getComputedStyle(source).paddingTop) + (source.value.split('\n').length - 1) * height;
      return { textarea: source.scrollTop + source.scrollLeft, visible: caret >= box.scrollTop && caret + height <= box.scrollTop + box.clientHeight + 1 };
    });
    assert.deepEqual(editor, { textarea: 0, visible: true });
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('installs a package from PyPI', { skip: process.env.PLAYGROUND_OFFLINE === '1' }, async () => {
    const { context, page, problems } = await openPlayground();
    await waitForOutput(page);
    await page.click('#view-crate');
    await page.click('#tab-package');
    await page.click('.chip[data-requirement="attrs"]');
    await page.waitForFunction(() => document.getElementById('code-text').textContent.includes('pub mod attr'), null, {
      timeout: READY_TIMEOUT,
    });
    assert.match(await page.textContent('#installed-title'), /^attrs \d+\.\d+\.\d+: modules to bind$/);
    assert.match(page.url(), /#package=attrs&modules=attr$/);
    await shot(page, 'pypi');

    await page.fill('#requirement', 'pyyaml-include==0.0.0');
    await page.click('#install');
    await page.waitForSelector('#message:not([hidden])', { timeout: READY_TIMEOUT });
    assert.match(await page.textContent('#message'), /Can't find a pure Python 3 wheel/);
    assert.equal(await page.isHidden('#installed'), true);
    assert.deepEqual(problems, []);
    await context.close();
  });
});

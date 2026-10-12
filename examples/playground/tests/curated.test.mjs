// Drives the static curated examples from the built site with a real browser.
// PLAYGROUND_SITE, PLAYGROUND_BROWSER, PLAYGROUND_ENGINE, and PLAYGROUND_EVIDENCE
// follow the existing playground UI harness conventions.

import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize, resolve, sep } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { deflateRawSync } from 'node:zlib';

import { chromium, firefox, webkit } from 'playwright-core';

const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(process.env.PLAYGROUND_SITE ?? join(here, '..', 'target', 'site'));
const pagesRoot = process.env.PLAYGROUND_PAGES_ROOT ? resolve(process.env.PLAYGROUND_PAGES_ROOT) : null;
const evidence = resolve(process.env.PLAYGROUND_EVIDENCE ?? mkdtempSync(join(tmpdir(), 'pyo3-bindgen-curated-')));
const ENGINE = process.env.PLAYGROUND_ENGINE || 'chromium';
const ROUTE = '/pyo3_bindgen/playground/';
const CURATED_ROUTE = `${ROUTE}curated/`;
const EXAMPLES = ['greeting', 'shapes', 'palette'];
const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json',
  '.zip': 'application/zip',
};

let server;
let origin;
let browser;

function serve(request, response) {
  const path = decodeURIComponent(new URL(request.url, 'http://localhost').pathname);
  if (path === '/pyo3_bindgen/' && pagesRoot) {
    try {
      const body = readFileSync(join(pagesRoot, 'index.html'));
      response.writeHead(200, { 'content-type': TYPES['.html'] });
      response.end(body);
    } catch {
      response.writeHead(404).end();
    }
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
  page.on('requestfailed', (request) => problems.push(`requestfailed: ${request.url()} (${request.failure()?.errorText})`));
  return problems;
}

function zipEntries(bytes) {
  const end = bytes.lastIndexOf(Buffer.from('PK\x05\x06', 'latin1'));
  assert.ok(end >= 0, 'download is a ZIP archive');
  const names = [];
  let offset = bytes.readUInt32LE(end + 16);
  for (let index = bytes.readUInt16LE(end + 10); index > 0; index--) {
    assert.equal(bytes.readUInt32LE(offset), 0x02014b50, 'ZIP central directory entry');
    const [name, extra, comment] = [28, 30, 32].map((field) => bytes.readUInt16LE(offset + field));
    names.push(bytes.toString('utf8', offset + 46, offset + 46 + name));
    offset += 46 + name + extra + comment;
  }
  return names;
}

async function openPage({ viewport = { width: 1280, height: 850 }, colorScheme = 'light', initialPath = CURATED_ROUTE } = {}) {
  const context = await browser.newContext({ viewport, colorScheme, acceptDownloads: true });
  const page = await context.newPage();
  const problems = recordProblems(page);
  await page.goto(`${origin}${initialPath}`);
  return { context, page, problems };
}

const shot = (page, name, fullPage = false) => page.screenshot({
  path: join(evidence, `${ENGINE}-curated-${name}.png`),
  fullPage,
});

before(async () => {
  assert.ok(statSync(join(site, 'curated', 'index.html')).isFile(), `curated built site missing under ${site}`);
  assert.ok(statSync(join(site, 'curated', 'examples.json')).isFile(), `curated manifest missing under ${site}`);
  mkdirSync(evidence, { recursive: true });
  server = createServer(serve);
  await new Promise((done) => server.listen(0, '127.0.0.1', done));
  origin = `http://127.0.0.1:${server.address().port}`;
  const engine = { chromium, firefox, webkit }[ENGINE];
  assert.ok(engine, `unknown PLAYGROUND_ENGINE: ${ENGINE}`);
  browser = await engine.launch({ executablePath: ENGINE === 'chromium' ? process.env.PLAYGROUND_BROWSER || undefined : undefined, headless: true });
});

after(async () => {
  await browser?.close();
  server?.close();
  console.log(`screenshots: ${evidence}`);
});

describe('curated examples page', () => {
  it('renders the real built examples and pinned starter downloads', async () => {
    const { context, page, problems } = await openPage();
    const manifest = JSON.parse(readFileSync(join(site, 'curated', 'examples.json'), 'utf8'));
    await page.waitForSelector('#examples:not([hidden])');
    assert.equal(await page.getByText('Precomputed output · no visitor code runs here').count(), 1);
    assert.equal(await page.locator('.eyebrow').textContent(), 'Precomputed reference');
    assert.equal(await page.getByRole('link', { name: 'Open interactive editor' }).count(), 1);
    assert.equal(await page.locator('#example-tabs [role="tab"]').count(), 3);
    assert.equal(await page.getAttribute('#tab-greeting', 'aria-selected'), 'true');
    assert.equal(await page.locator('#tab-greeting').textContent(), 'Greeting');
    assert.equal(await page.locator('#tab-shapes').textContent(), 'Shapes');
    assert.equal(await page.locator('#tab-palette').textContent(), 'Palette');
    assert.equal(await page.getAttribute('#example-content', 'role'), 'tabpanel');
    assert.equal(await page.getAttribute('#example-content', 'aria-labelledby'), 'tab-greeting');
    assert.equal(await page.locator('.curated-live-link').getAttribute('href'), '../#example=greeting');
    assert.equal(await page.locator('.curated-live-link').textContent(), 'Try Greeting live');
    await shot(page, 'desktop-light');

    for (const [index, id] of EXAMPLES.entries()) {
      if (index > 0) await page.click(`#tab-${id}`);
      const item = manifest.examples[index];
      assert.equal(await page.locator('#example-content').getAttribute('aria-labelledby'), `tab-${id}`);
      assert.equal(new URL(page.url()).hash, `#example=${id}`);
      assert.equal(await page.locator('.curated-live-link').getAttribute('href'), `../#example=${id}`);
      assert.equal(await page.locator('.curated-live-link').textContent(), `Try ${item.title} live`);
      assert.equal(await page.locator('#example-content h2').textContent(), item.title);
      assert.equal(await page.locator('.code code').nth(0).textContent(), item.python);
      assert.equal(await page.locator('.generated-rust code').textContent(), item.rust);
      assert.equal(await page.locator('.call-code code').textContent(), item.call);
      assert.equal(await page.locator('.result pre').textContent(), item.expected_output);
      assert.equal(await page.locator('.limitations li').count(), item.limitations.length);
      assert.equal(await page.locator('.option-list li').count(), item.options.length);
      assert.match(await page.locator('.metadata').first().textContent(), /Generator source tree SHA-256:/);
      assert.equal(await page.locator('.download').getAttribute('href'), `archives/${id}.zip`);
    }
    await page.goBack();
    await page.waitForFunction(() => location.hash === '#example=shapes');
    assert.equal(await page.getAttribute('#tab-shapes', 'aria-selected'), 'true');
    await page.goBack();
    await page.waitForFunction(() => location.hash === '#example=greeting');
    assert.equal(await page.getAttribute('#tab-greeting', 'aria-selected'), 'true');
    await page.goForward();
    await page.waitForFunction(() => location.hash === '#example=shapes');
    assert.equal(await page.getAttribute('#tab-shapes', 'aria-selected'), 'true');
    await page.goForward();
    await page.waitForFunction(() => location.hash === '#example=palette');
    assert.equal(await page.getAttribute('#tab-palette', 'aria-selected'), 'true');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0, 'desktop page fits the viewport');

    const [download] = await Promise.all([page.waitForEvent('download'), page.click('.download')]);
    assert.equal(download.suggestedFilename(), 'palette.zip');
    const scratch = mkdtempSync(join(tmpdir(), 'pyo3-bindgen-curated-zip-'));
    try {
      const zipPath = join(scratch, download.suggestedFilename());
      await download.saveAs(zipPath);
      const names = zipEntries(readFileSync(zipPath));
      assert.deepEqual(names, ['Cargo.lock', 'Cargo.toml', 'README.md', 'palette.py', 'src/bindings.rs', 'src/main.rs']);
      for (const name of names) {
        assert.ok(!name.startsWith('/') && !name.split('/').includes('..'), `safe archive entry: ${name}`);
      }
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('supports keyboard tabs and fixed mobile layout', async () => {
    const manifest = JSON.parse(readFileSync(join(site, 'curated', 'examples.json'), 'utf8'));
    const { context, page, problems } = await openPage({ viewport: { width: 320, height: 844 } });
    await page.waitForSelector('#examples:not([hidden])');
    await page.focus('#tab-greeting');
    await page.keyboard.press('ArrowRight');
    assert.equal(await page.locator('#tab-shapes').evaluate((element) => element === document.activeElement), true);
    assert.equal(await page.getAttribute('#tab-shapes', 'aria-selected'), 'true');
    assert.equal(await page.locator('#example-content h2').textContent(), manifest.examples[1].title);
    await page.keyboard.press('End');
    assert.equal(await page.locator('#tab-palette').evaluate((element) => element === document.activeElement), true);
    await page.keyboard.press('Home');
    assert.equal(await page.getAttribute('#tab-greeting', 'aria-selected'), 'true');
    const layout = await page.evaluate(() => ({
      overflow: document.documentElement.scrollWidth - innerWidth,
      columns: getComputedStyle(document.querySelector('.columns')).gridTemplateColumns,
      rust: document.querySelector('.columns .column:last-child').getBoundingClientRect().left,
      python: document.querySelector('.columns .column:first-child').getBoundingClientRect().left,
    }));
    assert.equal(layout.overflow, 0, 'mobile page has no horizontal overflow');
    assert.ok(layout.rust >= layout.python, 'code columns stack in reading order');
    await shot(page, 'mobile-320', true);
    assert.deepEqual(problems, []);
    await context.close();

    const dark = await openPage({ viewport: { width: 1280, height: 850 }, colorScheme: 'dark' });
    await dark.page.waitForSelector('#examples:not([hidden])');
    assert.equal(await dark.page.locator('html').getAttribute('data-theme'), 'dark');
    await shot(dark.page, 'desktop-dark');
    assert.deepEqual(dark.problems, []);
    await dark.context.close();
  });

  it('opens the live playground with default Greeting from the staged root and generates Rust', { skip: !pagesRoot }, async () => {
    assert.ok(statSync(join(pagesRoot, 'index.html')).isFile(), 'staged root index.html exists');
    const { context, page, problems } = await openPage({ initialPath: '/pyo3_bindgen/?from=default' });
    await page.waitForFunction((expectedPath) => location.pathname === expectedPath && location.search === '?from=default', ROUTE);
    await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready' && document.getElementById('stats')?.textContent !== '', null, { timeout: 120_000 });
    assert.equal(new URL(page.url()).pathname, ROUTE);
    assert.equal(new URL(page.url()).search, '?from=default');
    assert.equal(await page.inputValue('#example'), 'greeting');
    await page.click('#view-crate');
    assert.match(await page.textContent('#code-text'), /greet_builder/);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('preserves a built-in example and its generation options through the staged root', { skip: !pagesRoot }, async () => {
    const { context, page, problems } = await openPage({ initialPath: '/pyo3_bindgen/?from=reference#example=shapes&opt=no-traverse_submodules' });
    await page.waitForFunction((expectedPath) => location.pathname === expectedPath && location.search === '?from=reference', ROUTE);
    await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready' && document.getElementById('stats')?.textContent !== '', null, { timeout: 120_000 });
    assert.equal(new URL(page.url()).pathname, ROUTE);
    assert.equal(new URL(page.url()).search, '?from=reference');
    assert.equal(await page.inputValue('#example'), 'shapes');
    assert.equal(await page.isChecked('[data-option="traverse_submodules"]'), false);
    assert.match(new URL(page.url()).hash, /example=shapes/);
    assert.match(new URL(page.url()).hash, /no-traverse_submodules/);
    await page.click('#view-crate');
    assert.match(await page.textContent('#code-text'), /ShapeMethods/);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('preserves compressed custom source through the staged root', { skip: !pagesRoot }, async () => {
    const source = 'def routed_custom(value: int) -> int:\n    """Proves root URL source forwarding."""\n    return value + 7\n';
    const compressed = deflateRawSync(Buffer.from(source)).toString('base64url');
    const fragment = `name=routed_custom&z=${compressed}&opt=call_builders`;
    const { context, page, problems } = await openPage({ initialPath: `/pyo3_bindgen/?from=custom#${fragment}` });
    await page.waitForFunction((expectedPath) => location.pathname === expectedPath && location.search === '?from=custom', ROUTE);
    await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready' && document.getElementById('stats')?.textContent !== '', null, { timeout: 120_000 });
    assert.equal(new URL(page.url()).search, '?from=custom');
    assert.equal(await page.inputValue('#source-module'), 'routed_custom');
    assert.equal(await page.inputValue('#source'), source);
    assert.equal(await page.isChecked('[data-option="call_builders"]'), true);
    await page.click('#view-crate');
    assert.match(await page.textContent('#code-text'), /pub fn routed_custom/);
    assert.deepEqual(problems, []);
    await context.close();
  });

  for (const fragment of ['#example=unknown', '#example=%E0%A4%A']) {
    it(`falls back to Greeting for ${fragment}`, async () => {
      const { context, page, problems } = await openPage({ initialPath: `${CURATED_ROUTE}${fragment}` });
      await page.waitForSelector('#examples:not([hidden])');
      assert.equal(await page.locator('#example-content h2').textContent(), 'Greeting');
      assert.equal(await page.getAttribute('#tab-greeting', 'aria-selected'), 'true');
      assert.equal(new URL(page.url()).hash, '#example=greeting');
      assert.deepEqual(problems, []);
      await context.close();
    });
  }

  for (const [name, mutate, message] of [
    ['invalid format', () => [], /unsupported format/],
    ['incomplete examples', (manifest) => ({ ...manifest, examples: manifest.examples.slice(0, 2) }), /incomplete/],
    ['unlisted archive path', (manifest) => ({ ...manifest, examples: manifest.examples.map((item, index) => index ? item : { ...item, archive: 'https://example.invalid/starter.zip' }) }), /unlisted starter archive/],
  ]) {
    it(`shows an accessible error for ${name}`, async () => {
      const manifest = JSON.parse(readFileSync(join(site, 'curated', 'examples.json'), 'utf8'));
      const { context, page, problems } = await openPage();
      await page.waitForSelector('#examples:not([hidden])');
      await page.route('**/curated/examples.json', (route) => route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(mutate(manifest)),
      }));
      await page.reload();
      await page.waitForSelector('#load-error:not([hidden])');
      assert.match(await page.locator('#load-error').textContent(), message);
      assert.equal(await page.isHidden('#examples'), true);
      assert.deepEqual(problems, []);
      await context.close();
    });
  }

  it('rejects an oversized manifest without rendering partial data', async () => {
    const { context, page, problems } = await openPage();
    await page.waitForSelector('#examples:not([hidden])');
    await page.route('**/curated/examples.json', (route) => route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: `${' '.repeat(1024 * 1024 + 1)}{}`,
    }));
    await page.reload();
    await page.waitForSelector('#load-error:not([hidden])');
    assert.match(await page.locator('#load-error').textContent(), /exceeds the 1 MiB size limit/);
    assert.equal(await page.isHidden('#examples'), true);
    assert.deepEqual(problems, []);
    await context.close();
  });
});

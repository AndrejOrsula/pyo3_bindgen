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

import { CONTENT_SECURITY_REFUSAL, newPageContext, probeContentSecurityPolicy } from './portfolio.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(process.env.PLAYGROUND_SITE ?? join(here, '..', 'target', 'site'));
const pagesRoot = process.env.PLAYGROUND_PAGES_ROOT ? resolve(process.env.PLAYGROUND_PAGES_ROOT) : null;
const evidence = resolve(process.env.PLAYGROUND_EVIDENCE ?? mkdtempSync(join(tmpdir(), 'pyo3-bindgen-curated-')));
const ENGINE = process.env.PLAYGROUND_ENGINE || 'chromium';
const ROUTE = '/pyo3_bindgen/playground/';
const CURATED_ROUTE = `${ROUTE}curated/`;
const EXAMPLES = ['greeting', 'shapes', 'palette'];
const CURATED_EMBED = `<!doctype html><html data-theme="dark"><head><meta charset="utf-8"><title>host</title><link rel="icon" href="data:,"></head>
<iframe id="demo" src="${CURATED_ROUTE}#light" style="width:1100px;height:760px;border:0"></iframe>`;
const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.wasm': 'application/wasm',
  '.json': 'application/json',
  '.zip': 'application/zip',
};

let server;
let origin;
let browser;

function serve(request, response) {
  const path = decodeURIComponent(new URL(request.url, 'http://localhost').pathname);
  if (path === '/fonts/Inter4.woff2') {
    const file = resolve(site, 'fonts', 'Inter4.woff2');
    if (!file.startsWith(`${site}${sep}`)) {
      response.writeHead(403).end();
      return;
    }
    try {
      response.writeHead(200, { 'content-type': 'font/woff2' });
      response.end(readFileSync(file));
    } catch {
      response.writeHead(404).end();
    }
    return;
  }
  if (path === '/embed-curated.html') {
    response.writeHead(200, { 'content-type': TYPES['.html'] });
    response.end(CURATED_EMBED);
    return;
  }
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

// `theme` is a scheme the visitor chose earlier, saved as the demo kit saves it.
async function openPage({
  viewport = { width: 1280, height: 850 },
  colorScheme = 'light',
  initialPath = CURATED_ROUTE,
  theme = null,
  manifestBody,
} = {}) {
  const context = await newPageContext(browser, { viewport, colorScheme, acceptDownloads: true });
  if (theme) await context.addInitScript(saveThemeOnce, theme);
  const page = await context.newPage();
  const problems = recordProblems(page);
  if (manifestBody !== undefined) {
    await page.route('**/curated/examples.json', (route) => route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: manifestBody,
    }));
  }
  await page.goto(`${origin}${initialPath}`);
  return { context, page, problems };
}

// Saves a scheme choice before the first page script runs, unless one is saved already.
function saveThemeOnce(scheme) {
  try {
    if (localStorage.getItem('theme') === null) localStorage.setItem('theme', scheme);
  } catch {
    // An opaque frame has no storage.
  }
}

// Loading the live page runs no Python until the visitor chooses Generate Rust.
async function generateLive(page) {
  await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready', null, { timeout: 120_000 });
  await page.click('#generate');
  await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready' && document.getElementById('stats')?.textContent !== '', null, { timeout: 120_000 });
}

async function waitForKitFont(page) {
  const font = await page.evaluate(async () => {
    const faces = await document.fonts.load('400 16px "Inter Demo"');
    await document.fonts.ready;
    return { count: faces.length, loaded: document.fonts.check('400 16px "Inter Demo"') };
  });
  assert.ok(font.count > 0 && font.loaded, 'the demo kit font loaded before capture');
}

const shot = async (page, name, fullPage = false) => {
  await waitForKitFont(page);
  await page.screenshot({
    path: join(evidence, `${ENGINE}-curated-${name}.png`),
    fullPage,
  });
};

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
  it('refuses injected inline script and other-origin fetches through its content security policy', async () => {
    const { context, page, problems } = await openPage();
    assert.deepEqual(await probeContentSecurityPolicy(page), { inlineScriptRan: false, violations: ['connect-src', 'script-src-elem'] });
    assert.deepEqual(problems.filter((problem) => !CONTENT_SECURITY_REFUSAL.test(problem)), []);
    await context.close();
  });

  it('loads the demo kit before page styles and links back to the portfolio', async () => {
    const { context, page, problems } = await openPage();
    const assets = await page.evaluate(() => [...document.head.querySelectorAll('script[src], link[rel="stylesheet"]')]
      .map((element) => new URL(element.getAttribute('src') ?? element.getAttribute('href'), location.href).pathname));
    const positions = ['/pyo3_bindgen/playground/theme.js', '/pyo3_bindgen/playground/tokens.css', '/pyo3_bindgen/playground/curated/style.css', '/pyo3_bindgen/playground/curated/app.js']
      .map((asset) => assets.indexOf(asset));
    assert.ok(positions.every((position) => position >= 0), `demo kit and runtime assets are present: ${assets.join(', ')}`);
    assert.deepEqual(positions, [...positions].sort((a, b) => a - b), 'theme and tokens load before page styling and runtime');
    assert.deepEqual(await page.locator('a.demo-home').evaluateAll((links) => links.map((link) => link.href)), [
      'https://andrejorsula.github.io/',
      'https://andrejorsula.github.io/demos/',
    ]);
    await waitForKitFont(page);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('closes the header with the scheme toggle and shares the portfolio social card', async () => {
    const { context, page, problems } = await openPage();
    assert.deepEqual(await page.evaluate(() => {
      const bar = document.querySelector('header.bar');
      const toggle = bar.querySelector('.demo-theme-toggle');
      const inner = bar.getBoundingClientRect().right - parseFloat(getComputedStyle(bar).paddingRight);
      return { last: bar.lastElementChild === toggle, flush: Math.abs(inner - toggle.getBoundingClientRect().right) <= 1 };
    }), { last: true, flush: true }, 'the toggle closes the header at its right edge, as in the other demos');
    assert.deepEqual(await page.evaluate(() => Object.fromEntries([...document.head.querySelectorAll('meta[property^="og:"], meta[name^="twitter:"], link[rel="canonical"]')]
      .map((element) => [element.getAttribute('property') ?? element.getAttribute('name') ?? 'canonical', element.getAttribute('content') ?? element.getAttribute('href')]))), {
      'og:type': 'website',
      'og:site_name': 'pyo3_bindgen',
      'og:url': 'https://andrejorsula.github.io/pyo3_bindgen/playground/curated/',
      'og:title': 'Curated examples · pyo3_bindgen',
      'og:description': 'Generated Rust examples with pinned starter crates.',
      'og:image': 'https://andrejorsula.github.io/img/social-cards/pyo3_bindgen.webp',
      'og:image:type': 'image/webp',
      'og:image:width': '1200',
      'og:image:height': '630',
      'og:image:alt': 'A Python orbit module beside the Rust bindings that pyo3_bindgen generates for it',
      'twitter:card': 'summary_large_image',
      canonical: 'https://andrejorsula.github.io/pyo3_bindgen/playground/curated/',
    }, 'link previews use the portfolio social card and the public page URL');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('hides portfolio navigation in an embedded curated page and follows its host theme', async () => {
    const { context, page, problems } = await openPage({ initialPath: '/embed-curated.html', theme: 'light' });
    const frame = page.frame({ url: new RegExp(CURATED_ROUTE) });
    await frame.waitForSelector('#examples:not([hidden])');
    assert.equal(await frame.evaluate(() => document.documentElement.hasAttribute('data-embedded')), true);
    assert.equal(await frame.evaluate(() => document.documentElement.dataset.theme), 'dark', 'the same-origin host theme overrides the #light fragment and the saved light choice');
    assert.deepEqual(await frame.locator('a.demo-home').evaluateAll((links) => links.map((link) => getComputedStyle(link).display === 'none')), [true, true]);
    assert.equal(await frame.locator('.demo-theme-toggle').isHidden(), true, 'an embedded page hides the scheme toggle');
    await waitForKitFont(frame);
    await page.evaluate(() => document.documentElement.setAttribute('data-theme', 'light'));
    await frame.waitForFunction(() => document.documentElement.dataset.theme === 'light');
    // A dark choice saved elsewhere on the same origin reaches the frame as a storage event.
    await frame.evaluate(() => {
      window.stored = new Promise((resolve) => addEventListener('storage', () => requestAnimationFrame(resolve), { once: true }));
    });
    await page.evaluate(() => localStorage.setItem('theme', 'dark'));
    await frame.evaluate(() => window.stored);
    assert.equal(await frame.evaluate(() => document.documentElement.dataset.theme), 'light', 'the host theme overrides a saved dark choice');
    assert.deepEqual(problems, []);
    await context.close();
  });

  for (const [fragment, saved, expected] of [
    ['#light', 'dark', 'light'],
    ['#dark', 'light', 'dark'],
  ]) {
    it(`uses standalone ${expected} theme fragment over the saved choice and system preference`, async () => {
      const { context, page, problems } = await openPage({ initialPath: `${CURATED_ROUTE}${fragment}`, colorScheme: saved, theme: saved });
      await page.waitForSelector('#examples:not([hidden])');
      assert.equal(await page.locator('html').getAttribute('data-theme'), expected);
      assert.equal(await page.evaluate(() => window.demoTheme()), expected);
      await page.click('#tab-shapes');
      await page.waitForFunction(() => location.hash === '#example=shapes');
      assert.equal(await page.evaluate(() => window.demoTheme()), expected, 'the example fragment keeps the open scheme');
      // The example link carries no scheme, so opening it again follows the saved choice.
      const reopened = await context.newPage();
      const reopenedProblems = recordProblems(reopened);
      await reopened.goto(page.url());
      await reopened.waitForSelector('#examples:not([hidden])');
      assert.equal(await reopened.locator('html').getAttribute('data-theme'), saved);
      assert.equal(await reopened.getAttribute('#tab-shapes', 'aria-selected'), 'true');
      assert.deepEqual(problems, []);
      assert.deepEqual(reopenedProblems, []);
      await context.close();
    });
  }

  it('renders the real built examples and pinned starter downloads', async () => {
    const { context, page, problems } = await openPage({ theme: 'light' });
    const manifest = JSON.parse(readFileSync(join(site, 'curated', 'examples.json'), 'utf8'));
    await page.waitForSelector('#examples:not([hidden])');
    const pageHeading = page.getByRole('heading', { level: 1, name: 'Generated examples', exact: true });
    assert.equal(await pageHeading.count(), 1, 'one accessible page heading');
    assert.ok(await pageHeading.isVisible());
    const precomputedNotice = page.locator('.precomputed');
    assert.equal(await precomputedNotice.innerText(), '● Precomputed examples. Your code does not run here.');
    assert.ok(await precomputedNotice.isVisible());
    assert.equal(await page.getByRole('link', { name: 'Open interactive editor' }).count(), 1);
    assert.equal(await page.locator('#example-tabs [role="tab"]').count(), 3);
    assert.equal(await page.getAttribute('#tab-greeting', 'aria-selected'), 'true');
    assert.equal(await page.locator('#tab-greeting').textContent(), 'Greeting');
    assert.equal(await page.locator('#tab-shapes').textContent(), 'Shapes');
    assert.equal(await page.locator('#tab-palette').textContent(), 'Palette');
    assert.equal(await page.getAttribute('#example-content', 'role'), 'tabpanel');
    assert.equal(await page.getAttribute('#example-content', 'aria-labelledby'), 'tab-greeting');
    assert.equal(await page.locator('.curated-live-link').getAttribute('href'), '../#example=greeting');
    assert.equal(await page.locator('.curated-live-link').textContent(), 'Open Greeting in the editor');
    assert.equal(await page.locator('.download').textContent(), 'Download crate');
    await shot(page, 'desktop-light');

    for (const [index, id] of EXAMPLES.entries()) {
      if (index > 0) await page.click(`#tab-${id}`);
      const item = manifest.examples[index];
      assert.equal(await page.locator('#example-content').getAttribute('aria-labelledby'), `tab-${id}`);
      assert.equal(new URL(page.url()).hash, `#example=${id}`);
      assert.equal(await page.locator('.curated-live-link').getAttribute('href'), `../#example=${id}`);
      assert.equal(await page.locator('.curated-live-link').textContent(), `Open ${item.title} in the editor`);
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
    const { context, page, problems } = await openPage({ viewport: { width: 320, height: 844 }, theme: 'light' });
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

    const dark = await openPage({ viewport: { width: 1280, height: 850 }, colorScheme: 'light' });
    await dark.page.waitForSelector('#examples:not([hidden])');
    assert.equal(await dark.page.locator('html').getAttribute('data-theme'), 'dark', 'without a fragment or saved choice, the page opens dark over a light system preference');
    assert.equal(await dark.page.evaluate(() => window.demoTheme()), 'dark');
    assert.equal(await dark.page.evaluate(() => getComputedStyle(document.documentElement).backgroundColor), 'rgb(31, 31, 31)');
    await shot(dark.page, 'desktop-dark');
    assert.deepEqual(dark.problems, []);
    await dark.context.close();
  });

  it('opens the live playground with default Greeting from the staged root and generates Rust', { skip: !pagesRoot }, async () => {
    assert.ok(statSync(join(pagesRoot, 'index.html')).isFile(), 'staged root index.html exists');
    const { context, page, problems } = await openPage({ initialPath: '/pyo3_bindgen/?from=default' });
    await page.waitForFunction((expectedPath) => location.pathname === expectedPath && location.search === '?from=default', ROUTE);
    await generateLive(page);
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
    await generateLive(page);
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
    await generateLive(page);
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
      const { context, page, problems } = await openPage({ manifestBody: JSON.stringify(mutate(manifest)) });
      await page.waitForSelector('#load-error:not([hidden])');
      assert.match(await page.locator('#load-error').textContent(), message);
      assert.equal(await page.isHidden('#examples'), true);
      assert.deepEqual(problems, []);
      await context.close();
    });
  }

  it('rejects an oversized manifest without rendering partial data', async () => {
    const manifestBody = `${' '.repeat(1024 * 1024 + 1)}{}`;
    const { context, page, problems } = await openPage({ manifestBody });
    await page.waitForSelector('#load-error:not([hidden])');
    assert.match(await page.locator('#load-error').textContent(), /exceeds the 1 MiB size limit/);
    assert.equal(await page.isHidden('#examples'), true);
    assert.deepEqual(problems, []);
    await context.close();
  });
});

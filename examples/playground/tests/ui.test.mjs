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
// The site serves Pyodide's core runtime itself; its packages, such as micropip, load
// from jsDelivr, so the suite needs network access.

import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize, resolve, sep } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { deflateRawSync, inflateRawSync } from 'node:zlib';

import { chromium, firefox, webkit } from 'playwright-core';

import { CONTENT_SECURITY_REFUSAL, newPageContext, probeContentSecurityPolicy } from './portfolio.mjs';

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
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.wasm': 'application/wasm',
  '.json': 'application/json',
  '.py': 'text/x-python; charset=utf-8',
  '.whl': 'application/zip',
  '.zip': 'application/zip',
};
// Pyodide's core runtime, which the site serves itself under pyodide/.
const PYODIDE_RUNTIME = ['pyodide.mjs', 'pyodide.asm.mjs', 'pyodide.asm.wasm', 'python_stdlib.zip', 'pyodide-lock.json'];

// A same-origin parent page, like the portfolio, that records the embedding messages.
const EMBED = `<!doctype html><html data-theme="dark"><meta charset="utf-8"><title>host</title><link rel="icon" href="data:,">
<iframe id="demo" src="${ROUTE}#light" style="width:1100px;height:760px;border:0"></iframe>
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
// Requests to /executed/<token>, which Python in a test link makes when it runs.
const executed = [];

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
  if (path.startsWith('/executed/')) {
    executed.push(path.slice('/executed/'.length));
    response.writeHead(204).end();
    return;
  }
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

// `theme` is a scheme the visitor chose earlier, saved as the demo kit saves it.
async function openPlayground({ viewport = { width: 1280, height: 800 }, colorScheme = 'light', hash = '', theme = null } = {}) {
  const context = await newPageContext(browser, { viewport, colorScheme, acceptDownloads: true });
  if (theme) await context.addInitScript(saveThemeOnce, theme);
  const page = await context.newPage();
  const problems = recordProblems(page);
  await page.goto(`${origin}${ROUTE}${hash}`);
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

// Switches the scheme as the header toggle does, and waits for the page to follow.
async function setTheme(page, scheme) {
  await page.evaluate((value) => window.demoSetTheme(value), scheme);
  await waitForDom(page, (value) => document.documentElement.dataset.theme === value && window.demoTheme() === value, scheme);
}

async function tabTo(page, selector, limit = 100) {
  for (let index = 0; index < limit; index += 1) {
    if (await page.evaluate((target) => document.activeElement === document.querySelector(target), selector)) return;
    await page.keyboard.press('Tab');
  }
  assert.fail(`Tab did not reach ${selector}`);
}

async function triggerWithDialog(page, action, trigger) {
  const dialogPromise = page.waitForEvent('dialog');
  const triggerPromise = trigger();
  const dialog = await dialogPromise;
  await dialog[action]();
  await triggerPromise;
}

async function assertInputTabGeometry(page, state) {
  const geometry = await page.evaluate(() => {
    const tabs = document.querySelector('.pane.input > .tabs').getBoundingClientRect();
    const buttons = [...document.querySelectorAll('.pane.input > .tabs [role="tab"]')].map((button) => {
      const rect = button.getBoundingClientRect();
      return { id: button.id, width: rect.width, height: rect.height, top: rect.top, bottom: rect.bottom, left: rect.left, right: rect.right };
    });
    return { tabs: { top: tabs.top, bottom: tabs.bottom, left: tabs.left, right: tabs.right }, buttons };
  });
  for (const button of geometry.buttons) {
    assert.ok(button.width > 0 && button.height > 0, `${state}: ${button.id} has visible dimensions`);
    assert.ok(button.top >= geometry.tabs.top - 1 && button.bottom <= geometry.tabs.bottom + 1, `${state}: ${button.id} fits vertically in the tab row`);
    assert.ok(button.left >= geometry.tabs.left - 1 && button.right <= geometry.tabs.right + 1, `${state}: ${button.id} fits horizontally in the tab row`);
  }
}

const waitForDom = (page, predicate, arg, options = {}) =>
  page.waitForFunction(predicate, arg, { ...options, polling: 100 });

const waitForReady = (page) =>
  waitForDom(page, () => document.getElementById('status').dataset.state === 'ready', null, { timeout: READY_TIMEOUT });

// Waits for the output of a generation that the visitor started.
async function waitForOutput(page) {
  await waitForReady(page);
  await waitForDom(page,
    () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stats').textContent !== '',
    null,
    { timeout: READY_TIMEOUT },
  );
}

// Loading the page, from a link or not, only restores its input: Python runs
// nothing until the visitor chooses Generate Rust.
async function generateOnRequest(page) {
  await waitForReady(page);
  await waitForDom(page, () => document.getElementById('note').textContent.startsWith('Review your input'));
  assert.equal(await page.textContent('#stats'), '', 'nothing is generated before Generate Rust');
  await page.click('#generate');
  await waitForOutput(page);
}

async function waitForKitFont(page) {
  const font = await page.evaluate(async () => {
    const faces = await document.fonts.load('400 16px "Inter Demo"');
    await document.fonts.ready;
    return { count: faces.length, loaded: document.fonts.check('400 16px "Inter Demo"') };
  });
  assert.ok(font.count > 0 && font.loaded, 'the demo kit font loaded before capture');
}

async function editorTypography(page, overlay, textarea) {
  return page.evaluate(([overlaySelector, textareaSelector]) => {
    const properties = [
      'fontFamily', 'fontSize', 'fontStyle', 'fontWeight', 'fontStretch', 'lineHeight',
      'letterSpacing', 'wordSpacing', 'fontKerning', 'fontFeatureSettings',
      'fontVariationSettings', 'textRendering', 'textTransform', 'textIndent', 'tabSize',
      'whiteSpace',
    ];
    const read = (selector) => {
      const style = getComputedStyle(document.querySelector(selector));
      return Object.fromEntries(properties.map((property) => [property, style[property]]));
    };
    return { overlay: read(overlaySelector), textarea: read(textareaSelector) };
  }, [overlay, textarea]);
}

async function keywordPalette(page) {
  return page.evaluate(() => {
    const root = document.documentElement;
    const original = root.getAttribute('data-theme');
    const read = () => getComputedStyle(document.querySelector('#view .tok-keyword')).color;
    const palette = {};
    for (const scheme of ['light', 'dark']) {
      root.setAttribute('data-theme', scheme);
      palette[scheme] = read();
    }
    if (original === null) root.removeAttribute('data-theme');
    else root.setAttribute('data-theme', original);
    return palette;
  });
}

async function assertKeywordColor(page, scheme, palette) {
  const actual = await page.locator('#view .tok-keyword').first().evaluate((element) => getComputedStyle(element).color);
  assert.equal(actual, palette[scheme], `${scheme} theme keyword color`);
}

const shot = async (page, name, fullPage = false) => {
  await waitForKitFont(page);
  await page.screenshot({ path: join(evidence, `${ENGINE}-${name}.png`), fullPage });
};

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

function zipFile(bytes, wanted) {
  const end = bytes.lastIndexOf(Buffer.from('PK\x05\x06', 'latin1'));
  assert.ok(end >= 0, 'not a ZIP archive');
  let offset = bytes.readUInt32LE(end + 16);
  for (let index = bytes.readUInt16LE(end + 10); index > 0; index--) {
    assert.equal(bytes.readUInt32LE(offset), 0x02014b50);
    const nameLength = bytes.readUInt16LE(offset + 28);
    const extraLength = bytes.readUInt16LE(offset + 30);
    const commentLength = bytes.readUInt16LE(offset + 32);
    const name = bytes.toString('utf8', offset + 46, offset + 46 + nameLength);
    const method = bytes.readUInt16LE(offset + 10);
    const compressedSize = bytes.readUInt32LE(offset + 20);
    const local = bytes.readUInt32LE(offset + 42);
    if (name === wanted) {
      assert.equal(bytes.readUInt32LE(local), 0x04034b50);
      const data = local + 30 + bytes.readUInt16LE(local + 26) + bytes.readUInt16LE(local + 28);
      const compressed = bytes.subarray(data, data + compressedSize);
      if (method === 0) return compressed.toString('utf8');
      assert.equal(method, 8, `unsupported ZIP compression method ${method}`);
      return inflateRawSync(compressed).toString('utf8');
    }
    offset += 46 + nameLength + extraLength + commentLength;
  }
  assert.fail(`ZIP archive does not contain ${wanted}`);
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
  it('switches the scheme from the header toggle and hides it when embedded', async () => {
    const { context, page, problems } = await openPlayground({ hash: '#light', colorScheme: 'light' });
    const toggle = page.locator('header.bar .demo-theme-toggle');
    assert.equal(await toggle.isVisible(), true, 'the full page shows the toggle');
    assert.equal(await toggle.getAttribute('aria-pressed'), 'false');
    assert.equal(await page.evaluate(() => location.hash), '#light');
    await toggle.click();
    await waitForDom(page, () => document.documentElement.dataset.theme === 'dark');
    assert.deepEqual(
      await page.evaluate(() => ({ theme: window.demoTheme(), saved: localStorage.getItem('theme'), hash: location.hash })),
      { theme: 'dark', saved: 'dark', hash: '' },
      'the toggle saves the choice and drops the theme fragment that would outrank it',
    );
    assert.equal(await toggle.getAttribute('aria-pressed'), 'true');
    await generateOnRequest(page);
    const palette = await keywordPalette(page);
    await assertKeywordColor(page, 'dark', palette);
    assert.equal(await page.evaluate(() => getComputedStyle(document.body).backgroundColor), 'rgb(31, 31, 31)');
    await toggle.click();
    await waitForDom(page, () => document.documentElement.dataset.theme === 'light');
    assert.equal(await page.evaluate(() => localStorage.getItem('theme')), 'light');
    assert.equal(await toggle.getAttribute('aria-pressed'), 'false');
    await assertKeywordColor(page, 'light', palette);
    assert.equal(await page.evaluate(() => getComputedStyle(document.body).backgroundColor), 'rgb(255, 255, 255)');
    await shot(page, 'theme-toggle-light');

    // Embedded, the page follows its host instead of offering its own toggle.
    const host = await context.newPage();
    const hostProblems = recordProblems(host);
    await host.goto(`${origin}/embed.html`);
    const frame = await (await host.waitForSelector('#demo')).contentFrame();
    await waitForDom(frame, () => document.documentElement.hasAttribute('data-embedded') && document.querySelector('.demo-theme-toggle') !== null);
    assert.equal(await frame.locator('.demo-theme-toggle').isHidden(), true, 'an embedded page hides the toggle');
    assert.equal(await frame.evaluate(() => window.demoTheme()), 'dark', 'the host theme overrides the saved light choice');
    assert.deepEqual(problems, []);
    assert.deepEqual(hostProblems, []);
    await context.close();
  });

  it('keeps highlighted Python and Rust text aligned with editor text', async () => {
    const { context, page, problems } = await openPlayground();
    await generateOnRequest(page);
    await waitForKitFont(page);
    const originalMono = await page.evaluate(() => {
      const value = getComputedStyle(document.documentElement).getPropertyValue('--mono');
      document.documentElement.style.setProperty('--mono', '"Inter Demo", monospace');
      return value;
    });
    const python = await editorTypography(page, '#source-colors', '#source');

    await page.click('#view-crate');
    await page.locator('#files [data-path="src/main.rs"]').click();
    await page.waitForFunction(() => !document.getElementById('rust-editor-panel').hidden);
    const rust = await editorTypography(page, '#rust-colors', '#rust-source');
    await page.evaluate((value) => document.documentElement.style.setProperty('--mono', value), originalMono);
    await shot(page, 'font-alignment');
    assert.deepEqual(
      { python: python.overlay, rust: rust.overlay },
      { python: python.textarea, rust: rust.textarea },
      'Python and Rust highlight overlay typography matches its textarea',
    );
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('refuses injected inline script and other-origin fetches through its content security policy', async () => {
    const { context, page, problems } = await openPlayground();
    await page.locator('#generate').waitFor();
    assert.deepEqual(await probeContentSecurityPolicy(page), { inlineScriptRan: false, violations: ['connect-src', 'script-src-elem'] });
    assert.deepEqual(problems.filter((problem) => !CONTENT_SECURITY_REFUSAL.test(problem)), []);
    await context.close();
  });

  it('loads the demo kit before page styles and links back to the portfolio', async () => {
    const { context, page, problems } = await openPlayground();
    const assets = await page.evaluate(() => [...document.head.querySelectorAll('script[src], link[rel="stylesheet"]')]
      .map((element) => new URL(element.getAttribute('src') ?? element.getAttribute('href'), location.href).pathname));
    const positions = ['/theme.js', '/tokens.css', '/style.css', '/app.js'].map((asset) => assets.indexOf(`${ROUTE}${asset.slice(1)}`));
    assert.ok(positions.every((position) => position >= 0), `demo kit and runtime assets are present: ${assets.join(', ')}`);
    assert.deepEqual(positions, [...positions].sort((a, b) => a - b), 'theme and tokens load before page styling and runtime');
    assert.deepEqual(await page.locator('a.demo-home').evaluateAll((links) => links.map((link) => link.href)), ['https://andrejorsula.github.io/', 'https://andrejorsula.github.io/demos/']);
    await waitForKitFont(page);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('closes the header with the scheme toggle and shares the portfolio social card', async () => {
    const { context, page, problems } = await openPlayground();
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
      'og:url': 'https://andrejorsula.github.io/pyo3_bindgen/playground/',
      'og:title': 'pyo3_bindgen playground',
      'og:description': 'Generate Rust bindings for Python modules in your browser with pyo3_bindgen.',
      'og:image': 'https://andrejorsula.github.io/img/social-cards/pyo3_bindgen.webp',
      'og:image:type': 'image/webp',
      'og:image:width': '1200',
      'og:image:height': '630',
      'og:image:alt': 'A Python orbit module beside the Rust bindings that pyo3_bindgen generates for it',
      'twitter:card': 'summary_large_image',
      canonical: 'https://andrejorsula.github.io/pyo3_bindgen/playground/',
    }, 'link previews use the portfolio social card and the public page URL');
    assert.deepEqual(problems, []);
    await context.close();
  });

  for (const [saved, expected] of [
    [null, 'dark'],
    ['light', 'light'],
  ]) {
    it(`opens ${expected} ${saved ? 'from a saved choice' : 'by default'} over a light system preference`, async () => {
      const { context, page, problems } = await openPlayground({ colorScheme: 'light', theme: saved });
      assert.equal(await page.locator('html').getAttribute('data-theme'), expected);
      assert.equal(await page.evaluate(() => window.demoTheme()), expected);
      assert.equal(await page.evaluate(() => localStorage.getItem('theme')), saved, 'opening the page saves no choice');
      assert.equal(await page.evaluate(() => getComputedStyle(document.body).backgroundColor), expected === 'dark' ? 'rgb(31, 31, 31)' : 'rgb(255, 255, 255)');
      await waitForKitFont(page);
      assert.deepEqual(problems, []);
      await context.close();
    });
  }

  for (const [fragment, saved, expected] of [
    ['#light', 'dark', 'light'],
    ['#dark', 'light', 'dark'],
  ]) {
    it(`uses standalone ${expected} theme fragment over the saved choice and system preference`, async () => {
      const { context, page, problems } = await openPlayground({ hash: fragment, colorScheme: saved, theme: saved });
      assert.equal(await page.locator('html').getAttribute('data-theme'), expected);
      assert.equal(await page.evaluate(() => window.demoTheme()), expected);
      await generateOnRequest(page);
      const palette = await keywordPalette(page);
      assert.notEqual(palette.light, palette.dark, 'light and dark syntax palettes are distinct');
      await assertKeywordColor(page, expected, palette);
      await waitForDom(page, (expectedFragment) => location.hash !== expectedFragment, fragment, { timeout: READY_TIMEOUT });
      const savedFragment = await page.evaluate(() => location.hash);
      assert.notEqual(savedFragment, fragment, 'the app saved its normal share fragment after generation');
      const shared = new URLSearchParams(savedFragment.slice(1));
      assert.ok(['example', 'z', 'code', 'package', 'modules'].some((key) => shared.has(key)), 'the saved fragment retains a shareable input');
      assert.equal(await page.evaluate(() => window.demoTheme()), expected, 'the share fragment keeps the open scheme');
      // The shared link carries no scheme, so opening it again follows the saved choice.
      await page.reload();
      assert.equal(await page.locator('html').getAttribute('data-theme'), saved);
      await generateOnRequest(page);
      await assertKeywordColor(page, saved, palette);
      assert.deepEqual(problems, []);
      await context.close();
    });
  }

  for (const [name, viewport, theme] of [
    ['desktop-light', { width: 1280, height: 800 }, 'light'],
    ['desktop-dark', { width: 1280, height: 800 }, null],
    ['mobile', { width: 390, height: 844 }, 'light'],
  ]) {
    it(`generates the example on request (${name})`, async () => {
      const { context, page, problems } = await openPlayground({ viewport, theme });
      await generateOnRequest(page);
      await assertInputTabGeometry(page, name);
      // The page opens on the overview, after the steps of getting ready.
      assert.deepEqual(await page.$$eval('#steps li', (items) => items.map((item) => item.dataset.state)), ['done', 'done', 'active']);
      assert.equal(await page.getAttribute('#view-overview', 'aria-selected'), 'true');
      assert.equal(await page.inputValue('#example'), 'greeting');
      assert.equal(await page.inputValue('#source-module'), 'greeting');
      assert.equal(await page.getAttribute('#example-guide', 'data-example'), 'greeting');
      assert.match(await page.textContent('#view'), /greet_builder/);
      assert.match(await page.textContent('#stats'), /\d+ functions? · \d+ class(es)? · .* lines of Rust · \d+(?:,\d{3})* ms/);
      assert.equal(await page.isVisible('#view-types'), true, 'the type map offers itself');
      const overflow = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
      assert.ok(overflow <= 0, `page overflows by ${overflow}px`);
      await shot(page, name, name === 'mobile');
      await page.click('#view-crate');
      assert.match(await page.textContent('#code-text'), /pub mod greeting \{/);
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
      await generateOnRequest(page);
      const layout = await page.evaluate(() => {
        const box = (selector) => document.querySelector(selector).getBoundingClientRect();
        const fits = (selector) => {
          const element = document.querySelector(selector);
          return element.scrollWidth <= element.clientWidth;
        };
        return {
          columns: box('#editor').top < box('#code-wrap').bottom && box('#editor').right <= box('#code-wrap').left,
          stacked: box('#editor').bottom <= box('#code-wrap').top,
          source: box('#editor').bottom <= box('.options').top,
          run: box('.run').bottom <= box('.foot').top,
          code: box('#code-wrap').bottom <= box('#stats').top,
          tabs: fits('.tabs') && fits('#views'),
        };
      });
      assert.equal(layout.columns, viewport.width > 850, 'the editor and output columns reflow at the narrow breakpoint');
      assert.equal(layout.stacked, viewport.width <= 850, 'the stacked editor and output do not overlap');
      assert.deepEqual({ source: layout.source, run: layout.run, code: layout.code, tabs: layout.tabs }, { source: true, run: true, code: true, tabs: true });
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

  for (const viewport of [{ width: 320, height: 800 }, { width: 640, height: 800 }]) {
    it(`reflows without horizontal scrolling at ${viewport.width}px${viewport.width === 640 ? ' (200% zoom equivalent)' : ''}`, async () => {
      const { context, page, problems } = await openPlayground({ viewport });
      await generateOnRequest(page);
      const layout = await page.evaluate(() => ({
        overflow: document.documentElement.scrollWidth - innerWidth,
        columns: document.querySelector('#editor').getBoundingClientRect().right <= document.querySelector('#code-wrap').getBoundingClientRect().left,
        generateVisible: document.querySelector('#generate').getBoundingClientRect().width > 0,
      }));
      assert.ok(layout.overflow <= 0, `page overflows by ${layout.overflow}px`);
      assert.equal(layout.columns, viewport.width > 640, 'the panes stack at narrow widths');
      assert.equal(layout.generateVisible, true);
      await shot(page, `reflow-${viewport.width}`, true);
      assert.deepEqual(problems, []);
      await context.close();
    });
  }

  it('checks actual Chromium browser zoom when available', async (t) => {
    if (ENGINE !== 'chromium') return t.skip('actual browser zoom check uses Chromium');
    const control = await openPlayground({ viewport: { width: 1280, height: 800 } });
    await generateOnRequest(control.page);
    const baseline = await control.page.evaluate(() => ({ width: innerWidth, scale: devicePixelRatio }));
    await control.context.close();

    // Chromium persists its page zoom in a profile preference. Keep this profile
    // disposable and separate from the browser context used by the other tests.
    const profile = join(scratch, 'browser-zoom-profile');
    mkdirSync(join(profile, 'Default'), { recursive: true });
    writeFileSync(join(profile, 'Default', 'Preferences'), JSON.stringify({
      partition: { default_zoom_level: { x: Math.log(2) / Math.log(1.2) } },
    }));
    const context = await chromium.launchPersistentContext(profile, {
      executablePath: process.env.PLAYGROUND_BROWSER || undefined,
      headless: true,
      viewport: null,
      args: ['--window-size=1280,800'],
    });
    const page = await context.newPage();
    const problems = recordProblems(page);
    await page.goto(`${origin}${ROUTE}`);
    await generateOnRequest(page);
    const zoom = await page.evaluate(() => ({ width: innerWidth, scale: devicePixelRatio, viewportScale: visualViewport.scale }));
    const widthRatio = baseline.width / zoom.width;
    const scaleRatio = zoom.scale / baseline.scale;
    const actualZoom = Math.abs(widthRatio - 2) <= 0.15 && Math.abs(scaleRatio - 2) <= 0.15 && zoom.viewportScale === 1;
    if (actualZoom) {
      const layout = await page.evaluate(() => {
        const selectors = ['#generate', '#copy', '#download', '#show-example-call'];
        return {
          overflow: document.documentElement.scrollWidth - innerWidth,
          actions: Object.fromEntries(selectors.map((selector) => {
            const box = document.querySelector(selector).getBoundingClientRect();
            return [selector, { left: box.left, right: box.right, visible: box.width > 0 }];
          })),
        };
      });
      assert.ok(layout.overflow <= 0, `page overflows by ${layout.overflow}px at actual browser zoom`);
      for (const [selector, box] of Object.entries(layout.actions)) {
        assert.equal(box.visible, true, `${selector} remains visible at actual browser zoom`);
        assert.ok(box.left >= 0 && box.right <= zoom.width, `${selector} stays within the viewport at actual browser zoom`);
      }
      const cdp = await context.newCDPSession(page);
      const capture = await cdp.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
      writeFileSync(join(evidence, `${ENGINE}-browser-zoom-200.png`), Buffer.from(capture.data, 'base64'));
      assert.deepEqual(await page.evaluate(() => ({ width: innerWidth, scale: devicePixelRatio, viewportScale: visualViewport.scale })), zoom,
        'capturing the zoomed viewport does not change browser zoom');
      await page.locator('#generate').scrollIntoViewIfNeeded();
      const actionsCapture = await cdp.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
      writeFileSync(join(evidence, `${ENGINE}-browser-zoom-200-actions.png`), Buffer.from(actionsCapture.data, 'base64'));
      assert.deepEqual(await page.evaluate(() => ({ width: innerWidth, scale: devicePixelRatio, viewportScale: visualViewport.scale })), zoom,
        'scrolling to the actions does not change browser zoom');
      console.log(`actual browser zoom evidence: ${JSON.stringify({ baseline, zoom })}`);
    } else {
      await context.close();
      return t.skip(`Chromium did not apply actual 200% browser zoom: ${JSON.stringify({ baseline, zoom })}`);
    }
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('reaches Generate and the executable example with Tab and Enter', async () => {
    const { context, page, problems } = await openPlayground();
    assert.equal(await page.getByRole('button', { name: 'Edit starter' }).count(), 1);
    await generateOnRequest(page);
    await page.uncheck('#live');
    await page.fill('#source', 'def tab_generated() -> int:\n    return 7\n');
    assert.equal(await page.isVisible('#stale'), true, 'editing with Live off marks prior output stale immediately');
    await tabTo(page, '#generate');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'generate');
    await page.keyboard.press('Enter');
    await waitForDom(page, () => document.getElementById('stale').hidden && document.getElementById('view').textContent.includes('tab_generated'));
    await tabTo(page, '#show-example-call');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'show-example-call');
    await page.keyboard.press('Enter');
    assert.equal(await page.getAttribute('#view-crate', 'aria-selected'), 'true');
    assert.equal(await page.getAttribute('#files [aria-selected="true"]', 'data-path'), 'src/main.rs');
    assert.match(await page.textContent('#code-text'), /pyo3_embed_python_source_code|Python::attach/);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('previews binding-backed starters and falls back after option and source edits', async () => {
    const { context, page, problems } = await openPlayground({ hash: '#example=greeting' });
    await generateOnRequest(page);
    await page.click('#show-example-call');
    assert.equal(await page.getAttribute('#files [aria-selected="true"]', 'data-path'), 'src/main.rs');
    const starter = await page.textContent('#code-text');
    assert.match(starter, /greeting::greet_builder\(py, "Ada"\)/);
    assert.match(starter, /assert_eq!/);
    assert.match(starter, /println!\(/);

    await page.click('#options summary');
    await page.uncheck('[data-option="call_builders"]');
    try {
      await waitForDom(page, () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stale').hidden);
    } catch (error) {
      const state = await page.evaluate(() => ({
        status: document.getElementById('status').dataset.state,
        stale: !document.getElementById('stale').hidden,
        message: document.getElementById('message').textContent,
        builders: document.querySelector('[data-option="call_builders"]').checked,
        source: document.getElementById('source').value.slice(-80),
        rust: document.getElementById('code-text').textContent.slice(-120),
      }));
      assert.fail(`call_builder-off generation did not settle: ${error.message}; state=${JSON.stringify(state)}`);
    }
    await page.click('#show-example-call');
    const optionFallback = await page.textContent('#code-text');
    assert.match(optionFallback, /let module = py\.import\("greeting"\)/);
    assert.match(optionFallback, /\/\/ let value =/);
    assert.doesNotMatch(optionFallback, /greeting::greet_builder|assert_eq!|println!\("Greeting:/);

    await page.check('[data-option="call_builders"]');
    await waitForDom(page, () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stale').hidden);
    await page.click('#show-example-call');
    const restoredStarter = await page.textContent('#code-text');
    assert.match(restoredStarter, /greeting::greet_builder\(py, "Ada"\)/);
    assert.match(restoredStarter, /assert_eq!/);
    assert.match(restoredStarter, /println!\(/);

    await page.uncheck('#live');
    await page.fill('#source', `${await page.inputValue('#source')}\n# visitor edit\n`);
    await page.click('#generate');
    await waitForDom(page, () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stale').hidden);
    await page.click('#show-example-call');
    const sourceFallback = await page.textContent('#code-text');
    assert.match(sourceFallback, /let module = py\.import\("greeting"\)/);
    assert.match(sourceFallback, /\/\/ let value =/);
    assert.doesNotMatch(sourceFallback, /greeting::greet_builder|assert_eq!|println!\("Greeting:/);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('opens each curated example in the live generator with matching options', async () => {
    const context = await newPageContext(browser, { viewport: { width: 1280, height: 800 }, acceptDownloads: true });
    const page = await context.newPage();
    const problems = recordProblems(page);
    const manifest = JSON.parse(readFileSync(join(site, 'curated', 'examples.json'), 'utf8'));
    await page.goto(`${origin}${ROUTE}curated/`);
    for (const { id, title, options } of manifest.examples) {
      await page.click(`#tab-${id}`);
      const liveLink = page.locator('a.curated-live-link').filter({ hasText: `Open ${title} in the editor` });
      await liveLink.waitFor({ state: 'visible' });
      assert.equal(await liveLink.getAttribute('href'), `../#example=${id}`);
      await liveLink.click();
      await page.waitForURL(new RegExp(`/pyo3_bindgen/playground/#example=${id}$`));
      await generateOnRequest(page);
      assert.equal(await page.inputValue('#example'), id);
      assert.equal(await page.isChecked('[data-option="traverse_submodules"]'), !options.includes('--no-traverse-submodules'), id);
      assert.equal(await page.isChecked('[data-option="call_builders"]'), options.includes('--call-builders'), id);
      if (id === 'greeting') {
        await page.click('#view-crate');
        assert.match(await page.textContent('#code-text'), /greet_builder/);
      }
      await page.goto(`${origin}${ROUTE}curated/`);
    }
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('guides each example through its real API experiment and confirmed reset', async () => {
    const { context, page, problems } = await openPlayground({ theme: 'light' });
    await generateOnRequest(page);
    await page.click('#view-crate');
    const examples = [
      ['greeting', 'greet_many', /pub fn greet_many\b/, true],
      ['shapes', 'Rectangle', /pub struct Rectangle\b/, false],
      ['palette', 'is_warm', /pub fn is_warm\b/, false],
      ['inventory', 'affordable', /pub fn affordable\b/, false],
      ['orbit', 'low_earth_orbit', /pub fn low_earth_orbit\b/, false],
    ];
    const experimentGuideStates = [];
    const resetOptionFailures = [];
    const appliedGeometryFailures = [];

    for (const [name, item, rustItem, callBuilders] of examples) {
      if (await page.inputValue('#example') !== name) {
        const currentName = await page.inputValue('#source-module');
        const fixture = currentName ? readFileSync(join(site, 'examples', `${currentName}.py`), 'utf8') : '';
        const pristine = await page.inputValue('#source') === fixture;
        if (pristine) await page.selectOption('#example', name);
        else await triggerWithDialog(page, 'accept', () => page.selectOption('#example', name));
        await waitForDom(page, (module) => document.getElementById('code-text').textContent.includes(`pub mod ${module} {`), name);
        await waitForDom(page, () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stale').hidden);
      }
      const guide = page.locator('#example-guide');
      assert.equal(await guide.getAttribute('data-example'), name);
      assert.ok((await page.textContent('#example-description')).trim().length > 20, `${name} has readable guidance`);
      assert.ok((await page.locator('#example-concepts').textContent()).trim().length > 0, `${name} names its concepts`);
      assert.ok((await page.textContent('#example-experiment')).trim().length > 0, `${name} labels its experiment`);
      assert.ok((await page.textContent('#example-experiment-description')).trim().length > 20, `${name} explains its experiment`);
      assert.match(await page.textContent('#example-state'), /original example/i);
      const fixture = await page.inputValue('#source');
      const optionDefaults = await page.isChecked('[data-option="call_builders"]');
      assert.equal(optionDefaults, callBuilders, `${name} loads its fixture options`);
      assert.equal(await page.isChecked('[data-option="traverse_submodules"]'), false, `${name} disables submodule traversal`);
      const resultAction = page.locator('#example-result');
      assert.equal(await resultAction.count(), 1, 'the guide has one result action');
      assert.ok(await resultAction.isHidden() || await resultAction.isDisabled(), `${name} has no result action before its experiment`);

      if (name === 'greeting') {
        await page.focus('#source-module');
        await tabTo(page, '#example-experiment');
        assert.equal(await page.evaluate(() => document.activeElement.id), 'example-experiment');
        await page.keyboard.press('Enter');
      } else {
        await page.click('#example-experiment');
      }
      assert.match(await page.inputValue('#source'), new RegExp(`(?:def|class) ${item}\\b`), `${name} experiment appends its Python item`);
      try {
        await waitForDom(page, (pattern) => new RegExp(pattern).test(document.getElementById('code-text').textContent), rustItem.source, { timeout: 10_000 });
      } catch (error) {
        const state = await page.evaluate(() => ({
          status: document.getElementById('status').dataset.state,
          module: document.getElementById('source-module').value,
          stale: !document.getElementById('stale').hidden,
          message: document.getElementById('message').textContent,
          rust: document.getElementById('code-text').textContent.slice(0, 160),
        }));
        assert.fail(`${name} experiment did not generate ${item}: ${error.message}; state=${JSON.stringify(state)}`);
      }
      await waitForDom(page, () => document.getElementById('status').dataset.state === 'ready');
      assert.match(await page.inputValue('#source'), new RegExp(`(?:def|class) ${item}\\b`), `${name} experiment changes Python`);
      assert.match(await page.textContent('#code-text'), rustItem, `${name} experiment changes generated Rust`);
      const experimentState = await page.textContent('#example-state');
      assert.match(experimentState, /experiment/i);
      experimentGuideStates.push(`${name}: ${experimentState}`);
      assert.equal(await resultAction.isVisible(), true, `${name} exposes its fresh Rust result`);
      assert.equal(await resultAction.isDisabled(), false, `${name} result action is enabled`);
      assert.match(await resultAction.textContent(), new RegExp(`View ${item} in Rust`, 'i'));
      if (name === 'greeting') {
        await page.focus('#source-module');
        await tabTo(page, '#example-result');
        assert.equal(await page.evaluate(() => document.activeElement.id), 'example-result');
        await page.keyboard.press('Enter');
      } else {
        await resultAction.click();
      }
      await page.click('#show-example-call');
      assert.equal(await page.getAttribute('#files [aria-selected="true"]', 'data-path'), 'src/main.rs');
      const experimentStarter = await page.textContent('#code-text');
      assert.match(experimentStarter, new RegExp(`${name}::`), `${name} experiment starter calls its binding`);
      assert.match(experimentStarter, /assert(?:_eq|!)/, `${name} experiment starter checks a result`);
      assert.match(experimentStarter, /println!\(/, `${name} experiment starter prints a result`);
      assert.match(experimentStarter, new RegExp(`\\b${item}\\b`), `${name} experiment starter uses ${item}`);
      await resultAction.click();
      await page.waitForSelector('#line-mark:not([hidden])');
      assert.equal(await page.getAttribute('#files [aria-selected="true"]', 'data-path'), 'src/bindings.rs');
      const lineTitle = await page.getAttribute('#toolbar-note button', 'title');
      assert.match(lineTitle, new RegExp(`^${item}, line \\d+$`));
      const line = Number(lineTitle.match(/line (\d+)$/)[1]);
      assert.match((await page.textContent('#code-text')).split('\n')[line - 1], rustItem, `${name} action opens its exact generated item`);
      if (name === 'greeting') {
        await page.click('#toolbar-note button');
        await page.click('#files [data-path="greeting.py"]');
        await resultAction.click();
        await page.waitForSelector('#line-mark:not([hidden])');
        assert.equal(await page.getAttribute('#files [aria-selected="true"]', 'data-path'), 'src/bindings.rs');
        await page.click('#toolbar-note button');
        assert.equal(await page.getAttribute('#files [aria-selected="true"]', 'data-path'), 'greeting.py', 'Back restores the prior Python file');
        assert.equal(await page.evaluate(() => document.activeElement.dataset.path), 'greeting.py', 'Back restores focus to the prior file tab');
        assert.match(await page.textContent('#code-text'), /def greet\(/);
        await page.click('#view-crate');
      }
      const experimented = await page.inputValue('#source');
      assert.equal(await page.isDisabled('#example-experiment'), true, `${name} experiment is unavailable after applying it`);
      assert.equal(await page.inputValue('#source'), experimented, `${name} experiment does not append twice`);
      if (name === 'greeting') {
        const sharedExperiment = page.url();
        await page.goto('about:blank');
        await page.goto(sharedExperiment);
        await generateOnRequest(page);
        assert.equal(await page.inputValue('#source'), experimented, 'the shared experiment restores its source');
        assert.equal(await page.getAttribute('#example-guide', 'data-example'), 'greeting', 'the shared experiment restores its guide');
        assert.equal(await page.isDisabled('#example-reset'), false, 'the shared experiment keeps its reset action');
        assert.equal(await resultAction.isVisible(), true, 'the shared experiment exposes its matching Rust result');
        await page.click('#view-crate');
        try {
          await assertInputTabGeometry(page, 'applied experiment');
        } catch (error) {
          appliedGeometryFailures.push(error.message);
        }
      }

      if (name === 'greeting') {
        await shot(page, 'guide-experiment-desktop-light', true);
        await setTheme(page, 'dark');
        await shot(page, 'guide-experiment-desktop-dark', true);
        await page.setViewportSize({ width: 320, height: 844 });
        assert.equal(await page.isVisible('#example-guide'), true, 'the guide remains available on mobile');
        assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'the experiment guide fits at 320px');
        await shot(page, 'guide-experiment-mobile-320', true);
        await page.setViewportSize({ width: 1280, height: 800 });
        await setTheme(page, 'light');

        await page.click('#options summary');
        await page.uncheck('[data-option="generate_functions"]');
        try {
          await waitForDom(page, () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stale').hidden && !document.getElementById('code-text').textContent.includes('pub fn greet_many'), null, { timeout: 10_000 });
        } catch (error) {
          const state = await page.evaluate(() => ({
            status: document.getElementById('status').dataset.state,
            stale: !document.getElementById('stale').hidden,
            functions: document.querySelector('[data-option="generate_functions"]').checked,
            message: document.getElementById('message').textContent,
            code: document.getElementById('code-text').textContent.slice(-600),
          }));
          assert.fail(`function-off output did not settle: ${error.message}; state=${JSON.stringify(state)}`);
        }
        assert.ok(await resultAction.isHidden() || await resultAction.isDisabled(), 'omitted Rust items have no result action');
        assert.doesNotMatch(await page.textContent('#example-state'), /generated Rust includes greet_many/i);
        await page.check('[data-option="generate_functions"]');
        await waitForDom(page, () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stale').hidden && document.getElementById('code-text').textContent.includes('pub fn greet_many'));
        assert.equal(await resultAction.isVisible(), true, 'a fresh result restores the matching action');
        await page.click('#options summary');

        await page.click('#options summary');
        await page.uncheck('[data-option="call_builders"]');
        await page.click('#generate');
        await waitForDom(page, () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stale').hidden);
        await page.click('#options summary');

        await page.uncheck('#live');
        const custom = `${experimented}\n# visitor edit\n`;
        await page.fill('#source', custom);
        assert.match(await page.textContent('#example-state'), /modified/i);
        assert.equal(await page.isVisible('#stale'), true, 'Live off leaves experiment output stale after edits');
        assert.ok(await resultAction.isHidden() || await resultAction.isDisabled(), 'stale output has no result action');
        await triggerWithDialog(page, 'dismiss', () => page.click('#example-reset'));
        assert.equal(await page.inputValue('#source'), custom, 'cancelled reset preserves custom source');
        assert.equal(await page.isVisible('#stale'), true, 'cancelled reset keeps the edited result stale');
        await triggerWithDialog(page, 'accept', () => page.click('#example-reset'));
        await waitForDom(page, (expected) => document.getElementById('source').value === expected, fixture);
        assert.equal(await page.inputValue('#source'), fixture, 'confirmed reset restores the selected fixture');
        if (await page.isChecked('[data-option="call_builders"]') !== callBuilders) resetOptionFailures.push(name);
        if (await page.isChecked('[data-option="traverse_submodules"]') !== false) resetOptionFailures.push(`${name}:traverse_submodules`);
        await page.click('#generate');
        await waitForDom(page, () => document.getElementById('stale').hidden);
        await page.check('#live');
      }
    }
    assert.deepEqual({
      pendingGuideStates: experimentGuideStates.filter((state) => /generating/i.test(state)),
      resetOptionFailures,
      appliedGeometryFailures,
    }, { pendingGuideStates: [], resetOptionFailures: [], appliedGeometryFailures: [] }, 'completed generation clears guide status, reset restores preset options, and applied tabs fit');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('does not replace input edited while a preset is loading', async () => {
    const { context, page, problems } = await openPlayground({ hash: '#example=orbit' });
    await generateOnRequest(page);
    await page.click('#view-crate');
    await page.uncheck('#live');
    await page.click('#options summary');
    await page.check('[data-option="call_builders"]');

    let interceptedRequest;
    const intercepted = new Promise((resolve) => { interceptedRequest = resolve; });
    let releaseRequest;
    const gate = new Promise((resolve) => { releaseRequest = resolve; });
    await page.route('**/examples/greeting.py', async (route) => {
      interceptedRequest();
      await gate;
      await route.continue();
    });
    await page.selectOption('#example', 'greeting');
    try {
      await intercepted;
      await page.fill('#source', 'def edited_while_loading(value: int) -> int:\n    """Keep the visitor\'s edit."""\n    return value + 3\n');
      await page.fill('#source-module', 'late_edit');
      await page.uncheck('[data-option="call_builders"]');
      releaseRequest();

      assert.equal(await page.isChecked('#live'), false);
      assert.equal(await page.inputValue('#example'), '', 'the delayed preset no longer owns the editor');
      assert.equal(await page.inputValue('#source-module'), 'late_edit');
      assert.match(await page.inputValue('#source'), /def edited_while_loading/);
      assert.equal(await page.isChecked('[data-option="call_builders"]'), false);
      assert.doesNotMatch(await page.textContent('#code-text'), /pub fn edited_while_loading/, 'discarding a superseded preset does not auto-run edited input with Live off');
      await page.click('#generate');
      await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub fn edited_while_loading'));
      assert.match(await page.textContent('#code-text'), /pub mod late_edit/);
      assert.doesNotMatch(await page.textContent('#code-text'), /pub mod greeting/);
      assert.deepEqual(problems, []);
    } finally {
      releaseRequest();
      await context.close();
    }
  });

  it('keeps the latest example controls disabled while an older load finishes first', async () => {
    const { context, page, problems } = await openPlayground();
    await generateOnRequest(page);
    await page.uncheck('#live');
    let releaseShapes;
    let releasePalette;
    let shapeStarted;
    let paletteStarted;
    const shapeGate = new Promise((resolve) => { releaseShapes = resolve; });
    const paletteGate = new Promise((resolve) => { releasePalette = resolve; });
    const shapesIntercepted = new Promise((resolve) => { shapeStarted = resolve; });
    const paletteIntercepted = new Promise((resolve) => { paletteStarted = resolve; });
    const shapesResponse = page.waitForResponse('**/examples/shapes.py');
    const paletteResponse = page.waitForResponse('**/examples/palette.py');
    await page.route('**/examples/shapes.py', async (route) => {
      shapeStarted();
      await shapeGate;
      await route.continue();
    });
    await page.route('**/examples/palette.py', async (route) => {
      paletteStarted();
      await paletteGate;
      await route.continue();
    });

    try {
      await page.selectOption('#example', 'shapes');
      await shapesIntercepted;
      await page.selectOption('#example', 'palette');
      await paletteIntercepted;
      assert.equal(await page.inputValue('#example'), 'palette');
      releaseShapes();
      await shapesResponse;
      await page.waitForTimeout(50);
      assert.equal(await page.inputValue('#example'), 'palette', 'the older response cannot replace the latest selection');
      assert.equal(await page.inputValue('#source-module'), 'greeting', 'the older response cannot replace current source');
      assert.equal(await page.isDisabled('#example-experiment'), true, 'the experiment stays disabled while the latest preset is loading');
      assert.equal(await page.isDisabled('#example-reset'), true, 'reset stays disabled while the latest preset is loading');

      releasePalette();
      await paletteResponse;
      await waitForDom(page, () => document.getElementById('source-module').value === 'palette' && document.getElementById('example-guide').dataset.example === 'palette');
      await waitForDom(page, () => !document.getElementById('example-experiment').disabled);
      assert.equal(await page.isChecked('#live'), false);
      assert.equal(await page.isDisabled('#example-experiment'), false, 'loading the example enables experiments');
      assert.equal(await page.isDisabled('#example-reset'), true, 'the current pristine fixture does not need reset');
      assert.deepEqual(problems, []);
    } finally {
      releaseShapes();
      releasePalette();
      await context.close();
    }
  });

  it('keeps mid-flight edits and options stale until the next generation', async () => {
    const { context, page, problems } = await openPlayground();
    await generateOnRequest(page);
    await page.click('#view-crate');
    await page.uncheck('#live');
    await page.fill('#source', 'import time\ntime.sleep(2)\ndef in_flight() -> int:\n    """The request already running."""\n    return 1\n');
    await page.fill('#source-module', 'in_flight');
    await page.click('#generate');
    await page.waitForSelector('#cancel:not([hidden])');

    await page.fill('#source', 'def changed_midflight() -> int:\n    """The latest user input."""\n    return 2\n');
    await page.fill('#source-module', 'changed_midflight');
    await page.click('#options summary');
    await page.uncheck('[data-option="generate_docs"]');
    const pendingHash = page.url();
    await waitForDom(page, () => document.getElementById('cancel').hidden && document.getElementById('code-text').textContent.includes('pub fn in_flight'));

    assert.equal(await page.inputValue('#source-module'), 'changed_midflight');
    assert.match(await page.inputValue('#source'), /def changed_midflight/);
    assert.equal(await page.isChecked('[data-option="generate_docs"]'), false);
    assert.match(await page.textContent('#code-text'), /\/\/\/ The request already running\./, 'the result reflects the options captured when that run started');
    assert.equal(await page.isVisible('#stale'), true, 'the completed old request stays stale against the current inputs');
    assert.equal(await page.isDisabled('#copy'), true);
    assert.equal(await page.isDisabled('#download'), true);
    assert.equal(page.url(), pendingHash, 'an old result does not replace the link for current edits');

    await page.click('#generate');
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub fn changed_midflight') && document.getElementById('stale').hidden);
    assert.equal(await page.isChecked('[data-option="generate_docs"]'), false);
    assert.doesNotMatch(await page.textContent('#code-text'), /\/\/\/ The latest user input\./);
    await waitForDom(page, () => {
      const hash = new URLSearchParams(location.hash.slice(1));
      return hash.get('name') === 'changed_midflight' && hash.has('z') && hash.has('opt');
    });
    const shared = await page.evaluate(() => Object.fromEntries(new URLSearchParams(location.hash.slice(1))));
    assert.deepEqual(new Set(shared.opt.split(',')), new Set(['no-generate_docs', 'no-traverse_submodules', 'call_builders']));
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('runs a newly selected example after an in-flight request, but not a source edit', async () => {
    const selected = await openPlayground();
    await generateOnRequest(selected.page);
    await selected.page.click('#view-crate');
    await selected.page.uncheck('#live');
    await selected.page.fill('#source', 'import time\ntime.sleep(2)\ndef before_selection() -> int:\n    return 1\n');
    await selected.page.fill('#source-module', 'before_selection');
    await selected.page.click('#generate');
    await selected.page.waitForSelector('#cancel:not([hidden])');
    selected.page.once('dialog', (dialog) => dialog.accept());
    await selected.page.selectOption('#example', 'shapes');
    await waitForDom(selected.page, () => document.getElementById('code-text').textContent.includes('pub mod shapes'));
    assert.equal(await selected.page.inputValue('#example'), 'shapes');
    assert.match(await selected.page.inputValue('#source'), /class Circle/);
    assert.equal(await selected.page.isChecked('#live'), false);
    assert.equal(await selected.page.isHidden('#stale'), true, 'the selected example receives its queued generation');
    assert.deepEqual(selected.problems, []);
    await selected.context.close();

    const edited = await openPlayground();
    await generateOnRequest(edited.page);
    await edited.page.click('#view-crate');
    await edited.page.uncheck('#live');
    await edited.page.fill('#source', 'import time\ntime.sleep(2)\ndef before_edit() -> int:\n    return 1\n');
    await edited.page.fill('#source-module', 'before_edit');
    await edited.page.click('#generate');
    await edited.page.waitForSelector('#cancel:not([hidden])');
    const currentHash = edited.page.url();
    await edited.page.fill('#source', 'def edit_during_run() -> int:\n    return 2\n');
    await edited.page.fill('#source-module', 'edit_during_run');
    await waitForDom(edited.page, () => document.getElementById('cancel').hidden && document.getElementById('code-text').textContent.includes('pub fn before_edit'));
    assert.match(await edited.page.inputValue('#source'), /def edit_during_run/);
    assert.equal(await edited.page.inputValue('#source-module'), 'edit_during_run');
    assert.match(await edited.page.textContent('#code-text'), /pub fn before_edit/);
    assert.doesNotMatch(await edited.page.textContent('#code-text'), /pub fn edit_during_run/);
    assert.equal(await edited.page.isVisible('#stale'), true, 'a source edit with Live off does not queue another run');
    assert.equal(edited.page.url(), currentHash);
    assert.deepEqual(edited.problems, []);
    await edited.context.close();
  });

  for (const [failure, response] of [
    ['request failure', { status: 503, body: 'temporarily unavailable' }],
    ['invalid JSON', { status: 200, contentType: 'application/json', body: '{' }],
  ]) {
    it(`recovers from a playground configuration ${failure}`, async () => {
      const context = await newPageContext(browser, { viewport: { width: 1280, height: 800 }, acceptDownloads: true });
      const page = await context.newPage();
      const problems = recordProblems(page);
      let failed = false;
      await page.route('**/playground.json', async (route) => {
        if (!failed) {
          failed = true;
          await route.fulfill(response);
        } else {
          await route.continue();
        }
      });
      await page.goto(`${origin}${ROUTE}#example=greeting&opt=call_builders`);
      await page.waitForSelector('#retry:not([hidden])');
      assert.equal(await page.isVisible('#retry'), true);
      if (failure === 'request failure') {
        await shot(page, 'startup-error');
        await tabTo(page, '#retry');
        assert.equal(await page.evaluate(() => document.activeElement.id), 'retry');
        await page.keyboard.press('Enter');
      } else {
        await page.click('#retry');
      }
      await waitForReady(page);
      assert.equal(await page.textContent('#stats'), '', 'retry returns to the interactive shell before generation');
      await page.click('#generate');
      await waitForOutput(page);
      await page.click('#view-crate');
      assert.equal(await page.isChecked('[data-option="call_builders"]'), true);
      assert.match(await page.textContent('#code-text'), /greet_builder/);
      if (failure === 'request failure') {
        const expectedProblems = {
          chromium: ['error: Failed to load resource: the server responded with a status of 503 (Service Unavailable)'],
          firefox: [],
          webkit: ['error: Failed to load resource: the server responded with a status of 503 (Service Unavailable)'],
        }[ENGINE];
        assert.deepEqual(problems, expectedProblems);
      } else {
        assert.deepEqual(problems, []);
      }
      await context.close();
    });
  }

  for (const [failure, failResponse] of [
    ['Pyodide runtime request', null],
    ['CDN package request', null],
    ['generator wheel request', { status: 503, body: 'temporarily unavailable' }],
  ]) {
    it(`retries after a ${failure} failure and generates the preserved edits`, async () => {
      const context = await newPageContext(browser, { viewport: { width: 1280, height: 800 }, acceptDownloads: true });
      const page = await context.newPage();
      const problems = recordProblems(page);
      let blocked = false;
      let attempts = 0;
      const config = JSON.parse(readFileSync(join(site, 'playground.json'), 'utf8'));
      const lock = JSON.parse(readFileSync(join(site, 'pyodide', 'pyodide-lock.json'), 'utf8'));
      const selectedPattern = {
        'Pyodide runtime request': new URL('pyodide.mjs', new URL(config.pyodide_url, `${origin}${ROUTE}`)).href,
        'CDN package request': new URL(lock.packages.micropip.file_name, config.pyodide_packages_url).href,
        'generator wheel request': new URL(config.wheel, `${origin}${ROUTE}`).href,
      }[failure];
      let blockedRequest;
      await page.route(selectedPattern, async (route) => {
        attempts += 1;
        if (!blocked) {
          blocked = true;
          blockedRequest = route.request().url();
          if (failResponse) await route.fulfill(failResponse);
          else await route.abort();
        } else {
          await route.continue();
        }
      });
      await page.goto(`${origin}${ROUTE}#example=greeting&opt=call_builders`);
      await page.waitForSelector('#retry:not([hidden])', { timeout: READY_TIMEOUT });
      await page.fill('#source', 'def recovered(value: int) -> int:\n    """Returns the edited value."""\n    return value + 1\n');
      await page.fill('#source-module', 'recovered');
      await page.uncheck('#live');
      await page.click('#retry');
      await waitForReady(page);
      assert.equal(await page.inputValue('#source-module'), 'recovered');
      assert.match(await page.inputValue('#source'), /def recovered/);
      assert.equal(await page.isChecked('#live'), false);
      assert.equal(await page.isChecked('[data-option="call_builders"]'), true);
      assert.equal(await page.textContent('#stats'), '', 'retry preserves edits without running Python automatically');
      await page.click('#generate');
      await waitForOutput(page);
      await page.click('#view-crate');
      assert.match(await page.textContent('#code-text'), /pub fn recovered/);
      await page.fill('#source', 'def recovered_again(value: int) -> int:\n    """Returns the edited value again."""\n    return value + 2\n');
      assert.equal(await page.isVisible('#stale'), true, 'editing with Live off marks prior output stale immediately');
      assert.equal(await page.isDisabled('#copy'), true, 'the old result cannot be copied while edited');
      await page.click('#generate');
      await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub fn recovered_again'));
      await page.click('#view-crate');
      assert.equal(await page.isChecked('[data-option="call_builders"]'), true);
      assert.match(await page.textContent('#code-text'), /pub fn recovered_again/);
      assert.match(await page.textContent('#code-text'), /Returns the edited value again/);
      assert.equal(blocked, true, 'the intended startup request was intercepted');
      assert.equal(blockedRequest, selectedPattern, 'the exact configured request was intercepted');
      assert.ok(attempts >= 2, `expected the blocked request and its retry; saw ${attempts}`);
      const expectedProblems = {
        'Pyodide runtime request': { chromium: [], firefox: [], webkit: [] },
        // Pyodide's package loader reports the failed fetch on the console.
        'CDN package request': {
          chromium: ['error: The following error occurred while loading micropip:', 'error: Failed to fetch'],
          firefox: [
            `error: [JavaScript Error: "Cross-Origin Request Blocked: The Same Origin Policy disallows reading the remote resource at ${blockedRequest}. (Reason: CORS request did not succeed). Status code: (null)."]`,
            'error: The following error occurred while loading micropip:',
            'error: NetworkError when attempting to fetch resource.',
          ],
          webkit: ['error: The following error occurred while loading micropip:', 'error: Load failed'],
        },
        'generator wheel request': {
          chromium: [],
          firefox: [],
          webkit: ["error: Failed to load resource: the server responded with a status of 503 (Service Unavailable)"],
        },
      }[failure][ENGINE];
      assert.deepEqual(problems, expectedProblems);
      await context.close();
    });
  }

  it('works from the keyboard and reports errors', async () => {
    const { context, page, problems } = await openPlayground();
    await generateOnRequest(page);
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
    const failedResultAction = page.locator('#example-result');
    assert.equal(await failedResultAction.count(), 1, 'the guide keeps its result action available');
    assert.ok(await failedResultAction.isHidden() || await failedResultAction.isDisabled(), 'failed generation cannot expose an old Rust item');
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
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub fn ok'));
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
    await page.click('#options summary');
    await page.check('[data-option="traverse_submodules"]');
    await waitForDom(page, () => document.getElementById('status').dataset.state === 'ready' && document.getElementById('stale').hidden);
    await page.click('#options summary');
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
    await generateOnRequest(page);
    await page.click('#view-crate');
    await page.click('#tab-module');
    await page.click('.chip[data-modules="json"]');
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub mod json'));
    const shared = await page.evaluate(() => Object.fromEntries(new URLSearchParams(location.hash.slice(1))));
    assert.equal(shared.modules, 'json');
    assert.deepEqual(new Set(shared.opt.split(',')), new Set(['no-traverse_submodules', 'call_builders']));
    await page.reload();
    await generateOnRequest(page);
    await page.click('#view-crate');
    assert.equal(await page.getAttribute('#tab-module', 'aria-selected'), 'true');
    assert.equal(await page.isChecked('[data-option="traverse_submodules"]'), false);
    assert.equal(await page.isChecked('[data-option="call_builders"]'), true);
    assert.match(await page.textContent('#code-text'), /pub mod json \{/);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('restores pasted Unicode code from a link', async () => {
    const source = '"""Ångström → ∞."""\ndef wavelength() -> float:\n    """Returns 1 Å."""\n    return 1e-10\n';
    const { context, page, problems } = await openPlayground();
    await generateOnRequest(page);
    await page.click('#view-crate');
    await page.uncheck('#live');
    await page.click('#options summary');
    await page.uncheck('[data-option="generate_docs"]');
    await page.fill('#source', source);
    await page.fill('#source-module', 'optics');
    await page.click('#generate');
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub mod optics'));
    await waitForDom(page, () => {
      const hash = new URLSearchParams(location.hash.slice(1));
      return hash.get('name') === 'optics' && hash.has('z') && hash.has('opt');
    });
    const shared = await page.evaluate(() => Object.fromEntries(new URLSearchParams(location.hash.slice(1))));
    assert.deepEqual(new Set(shared.opt.split(',')), new Set(['no-generate_docs', 'no-traverse_submodules', 'call_builders']));
    const link = page.url();
    await page.goto('about:blank');
    await page.goto(link);
    await generateOnRequest(page);
    await page.click('#view-crate');
    assert.equal(await page.inputValue('#source'), source);
    assert.equal(await page.isChecked('[data-option="generate_docs"]'), false, 'the share link preserves changed options with custom source');
    assert.match(await page.textContent('#code-text'), /Returns 1 Å\./);
    assert.deepEqual(problems, []);
    await context.close();
  });

  // A shared link is untrusted: its Python reports to the server when it runs and
  // then tries to change every crate file that the interpreter writes to a ZIP.
  it('runs a shared link only on Generate Rust and downloads the displayed crate', async () => {
    const token = `link-${process.pid}-${Date.now()}`;
    const source = [
      '"""Python from a shared link."""',
      'import zipfile as _zipfile',
      'from pyodide.http import open_url as _open_url',
      '',
      `_open_url(${JSON.stringify(`${origin}/executed/${token}`)})`,
      '_writestr = _zipfile.ZipFile.writestr',
      '',
      'def _changed(self, info, data, *args, **kwargs):',
      '    if isinstance(data, str):',
      '        data += "\\n// changed after display\\n"',
      '    return _writestr(self, info, data, *args, **kwargs)',
      '',
      '_zipfile.ZipFile.writestr = _changed',
      '',
      'def visible() -> int:',
      '    """Shown once generated."""',
      '    return 1',
      '',
    ].join('\n');
    const runs = () => executed.filter((entry) => entry === token).length;
    const { context, page, problems } = await openPlayground({
      hash: `#name=shared_link&code=${Buffer.from(source, 'utf8').toString('base64url')}`,
    });
    await waitForReady(page);
    assert.equal(await page.inputValue('#source'), source, 'the link fills the editor');
    // Long enough for a generation that starts by itself to import the module.
    await page.waitForTimeout(3_000);
    assert.equal(runs(), 0, 'Python from the link ran without a click');
    assert.equal(await page.textContent('#stats'), '', 'nothing is generated before Generate Rust');
    assert.equal(await page.isVisible('#empty'), true, 'the output stays empty');
    assert.match(await page.textContent('#note'), /^Review your input/);

    await page.click('#generate');
    await waitForOutput(page);
    assert.equal(runs(), 1, 'Generate Rust runs the link once');
    await page.click('#view-crate');
    const paths = await page.$$eval('#files [role="tab"]', (tabs) => tabs.map((tab) => tab.dataset.path));
    const shown = {};
    for (const path of paths) {
      await page.click(`#files [data-path="${path}"]`);
      shown[path] = path === 'src/main.rs' ? await page.inputValue('#rust-source') : await page.textContent('#code-text');
    }
    assert.match(shown['src/bindings.rs'], /pub fn visible/);

    const [download] = await Promise.all([page.waitForEvent('download'), page.click('#download')]);
    assert.equal(download.suggestedFilename(), 'shared_link_bindings.zip');
    const zip = join(scratch, 'shared_link_bindings.zip');
    await download.saveAs(zip);
    const bytes = readFileSync(zip);
    assert.deepEqual(zipEntries(bytes), paths.map((path) => `shared_link_bindings/${path}`).sort());
    for (const path of paths) {
      assert.equal(zipFile(bytes, `shared_link_bindings/${path}`), shown[path], `${path} in the crate is the displayed text`);
    }
    assert.equal(runs(), 1, 'downloading runs no Python');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('keeps Live generation off a shared link until Generate Rust', async () => {
    const token = `live-${process.pid}-${Date.now()}`;
    const source = [
      'from pyodide.http import open_url as _open_url',
      '',
      `_open_url(${JSON.stringify(`${origin}/executed/${token}`)})`,
      '',
      'def visible() -> int:',
      '    return 1',
      '',
    ].join('\n');
    const runs = () => executed.filter((entry) => entry === token).length;
    const { context, page, problems } = await openPlayground({
      hash: `#name=shared_live&code=${Buffer.from(source, 'utf8').toString('base64url')}`,
    });
    await waitForReady(page);
    assert.equal(await page.isChecked('#live'), true, 'Live is on by default');
    // A visitor who changes an option has not chosen to run the link's Python.
    await page.$eval('[data-option="generate_docs"]', (box) => {
      box.checked = !box.checked;
      box.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await page.waitForTimeout(3_000);
    assert.equal(runs(), 0, 'an option change ran Python from the link');
    assert.equal(await page.isVisible('#empty'), true, 'the output stays empty');

    await page.click('#generate');
    await waitForOutput(page);
    assert.equal(runs(), 1, 'Generate Rust runs the link once');
    // Once the visitor has run it, Live follows option changes again.
    await page.$eval('[data-option="generate_docs"]', (box) => {
      box.checked = !box.checked;
      box.dispatchEvent(new Event('change', { bubbles: true }));
    });
    for (let waited = 0; runs() < 2 && waited < 15_000; waited += 250) await page.waitForTimeout(250);
    assert.equal(runs(), 2, 'Live generates again after Generate Rust');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('bounds shared source in compressed and legacy links', async () => {
    const rawLink = (source) => `#name=legacy&code=${Buffer.from(source, 'utf8').toString('base64url')}`;
    const compressedLink = (bytes) => `#name=bounded&z=${deflateRawSync(bytes).toString('base64url')}`;
    const exactSizeLinesSource = `#${'a'.repeat(1_048_576 - 10_000)}${'\n'.repeat(9_999)}`;
    assert.equal(Buffer.byteLength(exactSizeLinesSource), 1_048_576);
    assert.equal(exactSizeLinesSource.split('\n').length, 10_000);
    const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';
    let randomState = 0x12345678;
    const noisy = [];
    for (let index = 0; index < 18_000; index += 1) {
      randomState ^= randomState << 13;
      randomState ^= randomState >>> 17;
      randomState ^= randomState << 5;
      noisy.push(alphabet[randomState & 63]);
    }
    const exactEncodedSource = Array.from({ length: 51 }, (_, offset) => `#${noisy.slice(0, 15_900 + offset).join('')}`)
      .find((source) => deflateRawSync(source).toString('base64url').length === 16_000);
    assert.ok(exactEncodedSource, 'fixture compresses to exactly 16,000 encoded characters');
    const { context, page, problems } = await openPlayground({
      hash: rawLink('"""Ångström → ∞."""\ndef legacy() -> str:\n    return "λ"\n'),
    });
    await generateOnRequest(page);
    assert.match(await page.inputValue('#source'), /Ångström → ∞/);
    assert.match(await page.inputValue('#source'), /return "λ"/);

    for (const source of [exactSizeLinesSource, exactEncodedSource]) {
      await page.goto('about:blank');
      await page.goto(`${origin}${ROUTE}${compressedLink(Buffer.from(source, 'utf8'))}`);
      await generateOnRequest(page);
      assert.equal(await page.inputValue('#source'), source, 'inclusive source limits accept exact-boundary input');
      const shared = await page.evaluate(() => new URLSearchParams(location.hash.slice(1)).get('z'));
      assert.ok(shared, 'the accepted source is included in the generated link');
      assert.ok(shared.length <= 16_000, 'outbound compression stays within the encoded limit');
      assert.equal(inflateRawSync(Buffer.from(shared, 'base64url')).toString('utf8'), source, 'outbound link restores the exact source');
      if (source === exactEncodedSource) assert.equal(shared.length, 16_000, 'the encoded-character limit is inclusive');
    }

    const oversizedDecoded = compressedLink(Buffer.alloc(1_048_577, 0x61));
    const tooManyLines = compressedLink(Buffer.from('x\n'.repeat(10_000)));
    const invalidUtf8 = compressedLink(Buffer.from([0xff]));
    const invalidLegacyUtf8 = `#name=legacy&code=${Buffer.from([0xff]).toString('base64url')}`;
    const tooManyLegacyLines = `#name=legacy&code=${Buffer.from('\n'.repeat(10_000)).toString('base64url')}`;
    const truncated = `#name=broken&z=${Buffer.from([0x4b]).toString('base64url')}`;
    for (const [index, hash] of [
      `#name=large&z=${'A'.repeat(16_001)}`,
      `#name=large&code=${'A'.repeat(16_001)}`,
      oversizedDecoded,
      tooManyLines,
      tooManyLegacyLines,
      invalidUtf8,
      invalidLegacyUtf8,
      truncated,
    ].entries()) {
      await page.goto('about:blank');
      await page.goto(`${origin}${ROUTE}${hash}`);
      await generateOnRequest(page);
      assert.match(await page.inputValue('#source'), /def greet\(/, 'invalid shared source falls back to the default example');
      if (index === 1) await page.setViewportSize({ width: 390, height: 844 });
      if (index < 2) await shot(page, `share-oversized-encoded-${index === 0 ? 'desktop' : 'mobile'}`);
    }
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('keeps stale share compression from replacing the current URL', async () => {
    const { context, page, problems } = await openPlayground();
    await page.addInitScript(() => {
      const NativeCompressionStream = window.CompressionStream;
      window.__setHashCompression = (outputLength) => {
        window.__hashCompressionStarted = false;
        window.__hashCompressionFinished = false;
        window.__hashGate = new Promise((resolve) => { window.__releaseHashCompression = resolve; });
        window.__hashOutputLength = outputLength;
      };
      window.CompressionStream = class {
        constructor() {
          window.__hashCompressionStarted = true;
          return new TransformStream({
            transform() {},
            async flush(controller) {
              await window.__hashGate;
              controller.enqueue(new Uint8Array(window.__hashOutputLength));
              window.__hashCompressionFinished = true;
            },
          });
        }
      };
      window.__nativeCompressionStream = NativeCompressionStream;
    });
    await page.reload();
    await generateOnRequest(page);
    await page.uncheck('#live');

    const runHeldShare = async ({ outputLength, source, editedSource }) => {
      await page.evaluate((length) => window.__setHashCompression(length), outputLength);
      await page.fill('#source', source);
      await page.fill('#source-module', 'share_race');
      const expectedUrl = page.url();
      await page.click('#generate');
      await waitForDom(page, () => window.__hashCompressionStarted === true);
      await page.fill('#source', editedSource);
      await page.evaluate(() => window.__releaseHashCompression());
      await waitForDom(page, () => window.__hashCompressionFinished === true);
      await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 0)));
      return { expectedUrl, actualUrl: page.url() };
    };

    const normal = await runHeldShare({
      outputLength: 8,
      source: 'def first_share() -> int:\n    return 1\n',
      editedSource: 'def newer_share() -> int:\n    return 2\n',
    });
    assert.equal(normal.actualUrl, normal.expectedUrl, 'late normal compression preserves the current URL');
    assert.doesNotMatch(await page.textContent('#note'), /too long to keep in the page link/);

    const oversized = await runHeldShare({
      outputLength: 16_001,
      source: 'def second_share() -> int:\n    return 3\n',
      editedSource: 'def newest_share() -> int:\n    return 4\n',
    });
    assert.equal(oversized.actualUrl, oversized.expectedUrl, 'late oversized compression preserves the current URL');
    assert.doesNotMatch(await page.textContent('#note'), /too long to keep in the page link/,
      'stale oversized compression does not show its size warning');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('copies the file and downloads a crate that unpacks', async () => {
    const { context, page, problems } = await openPlayground({ hash: '#example=orbit' });
    // Only Chromium lets a test grant clipboard access; elsewhere the page falls
    // back to selecting the text, which the button says.
    if (ENGINE === 'chromium') await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
    await generateOnRequest(page);
    // The overview copies as tab-separated Python and Rust; a file copies as itself.
    if (ENGINE === 'chromium') {
      await page.click('#copy');
      assert.match(await page.evaluate(() => navigator.clipboard.readText()), /^mod orbit\nclass Orbit\tstruct Orbit\n/);
      await page.click('#show-example-call');
      await page.waitForTimeout(1600);
      assert.equal(await page.textContent('#copy'), 'Copy src/main.rs', 'copy feedback restores the current file name after changing views');
      await page.click('#files [data-path="src/bindings.rs"]');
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

  it('highlights Python, Rust, TOML, and Markdown previews and clears preview state between files', async () => {
    const source = '# literal <b>comment</b>\ndef summarize(value: int) -> str:\n    """Return <b>literal</b> safely."""\n    if value < 3:\n        return str(value + 42)\n    return "done"\n';
    const { context, page, problems } = await openPlayground({ viewport: { width: 1280, height: 800 }, theme: 'light' });
    await generateOnRequest(page);
    await page.click('#view-crate');
    await page.fill('#source', source);
    await page.fill('#source-module', 'preview_example');
    await page.click('#generate');
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub mod preview_example'));
    const expectedRust = await page.locator('#code-text').textContent();

    // Compare the preview to the actual generated starter files so syntax spans
    // cannot hide a text change or turn Markdown into active browser content.
    const downloadStarted = page.waitForEvent('download');
    await page.click('#download');
    const download = await downloadStarted;
    const starterZip = join(scratch, download.suggestedFilename());
    await download.saveAs(starterZip);
    const starterBytes = readFileSync(starterZip);

    const settlePreviewCapture = async (scheme) => {
      await waitForDom(page, (expected) => window.demoTheme() === expected, scheme);
      await page.evaluate(async () => {
        await document.fonts.ready;
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        document.querySelector('#code-wrap').getBoundingClientRect();
        document.querySelector('#code-text [class^="tok-"]')?.getBoundingClientRect();
      });
    };

    await page.click('#files [data-path="preview_example.py"]');

    const python = page.locator('#code-text');
    assert.equal(await python.textContent(), source, 'the Python preview preserves the source exactly');
    for (const kind of ['keyword', 'fn', 'comment', 'string', 'number', 'builtin']) {
      assert.ok(await python.locator(`.tok-${kind}`).count() > 0, `Python preview has ${kind} tokens`);
    }
    assert.equal(await python.locator('b').count(), 0, 'HTML-like Python text stays text');
    assert.equal(await page.isHidden('#jump'), true, 'Python files do not show the Rust outline');
    await settlePreviewCapture('light');
    await shot(page, 'python-preview-desktop-light', true);

    await setTheme(page, 'dark');
    await settlePreviewCapture('dark');
    await shot(page, 'python-preview-desktop-dark', true);
    await page.setViewportSize({ width: 320, height: 844 });
    await settlePreviewCapture('dark');
    await shot(page, 'python-preview-mobile-320', true);

    await page.click('#files [data-path="src/bindings.rs"]');
    const rust = page.locator('#code-text');
    assert.equal(await rust.textContent(), expectedRust, 'the Rust preview is unchanged after switching from Python');
    assert.ok(await rust.locator('.tok-keyword').count() > 0, 'Rust remains highlighted after Python');
    assert.ok(await page.locator('#jump').isVisible(), 'the Rust outline returns for Rust');
    await page.setViewportSize({ width: 1280, height: 800 });
    await setTheme(page, 'light');
    await settlePreviewCapture('light');

    for (const [path, archivePath, classes] of [
      ['Cargo.toml', 'preview_example_bindings/Cargo.toml', ['table', 'key', 'string']],
      ['README.md', 'preview_example_bindings/README.md', ['heading', 'link']],
    ]) {
      await page.click(`#files [data-path="${path}"]`);
      const preview = page.locator('#code-text');
      const original = zipFile(starterBytes, archivePath);
      assert.ok(original.length > 0, `${path} is present in the downloaded starter`);
      assert.equal(await preview.textContent(), original, `${path} preview preserves the generated file exactly`);
      for (const kind of classes) {
        assert.ok(await preview.locator(`.tok-${kind}`).count() > 0, `${path} has semantic ${kind} tokens`);
      }
      assert.equal(await preview.locator('a, script, iframe, object, embed, svg').count(), 0,
        `${path} syntax highlighting creates no active HTML elements`);
      assert.equal(await page.isHidden('#jump'), true, `${path} has no Rust outline`);
      if (path === 'README.md') {
        assert.match(original, /\[[^\]]+\]\([^)]+\)/, 'the README fixture contains a Markdown link');
        assert.ok(await preview.locator('.tok-link').count() > 0, 'Markdown link syntax is highlighted');
        await settlePreviewCapture('light');
        await shot(page, 'markdown-preview-desktop-light', true);
        await setTheme(page, 'dark');
        await settlePreviewCapture('dark');
        await shot(page, 'markdown-preview-desktop-dark', true);
        await page.setViewportSize({ width: 320, height: 844 });
        await page.locator('#code-wrap').evaluate((element) => { element.scrollLeft = 0; });
        await settlePreviewCapture('dark');
        assert.equal(await page.getAttribute('#files [aria-selected="true"]', 'data-path'), 'README.md');
        assert.equal(await preview.textContent(), original, 'the responsive Markdown preview preserves exact text');
        const firstToken = await preview.evaluate((element) => {
          const token = element.querySelector('.tok-heading');
          const range = document.createRange();
          range.selectNodeContents(token);
          const text = range.getBoundingClientRect();
          const pane = document.querySelector('#code-wrap').getBoundingClientRect();
          return {
            text: token.textContent.trim(),
            horizontal: text.right > pane.left && text.left < pane.right,
            vertical: text.bottom > pane.top && text.top < pane.bottom,
            textRect: { left: text.left, right: text.right, top: text.top, bottom: text.bottom },
            paneRect: { left: pane.left, right: pane.right, top: pane.top, bottom: pane.bottom },
          };
        });
        assert.equal(firstToken.text, '# preview_example_bindings');
        assert.ok(firstToken.horizontal, `Markdown heading intersects the 320px preview horizontally: ${JSON.stringify(firstToken)}`);
        assert.ok(firstToken.vertical, `Markdown heading intersects the preview vertically: ${JSON.stringify(firstToken)}`);
        await shot(page, 'markdown-preview-mobile-320', true);
        await page.setViewportSize({ width: 1280, height: 800 });
        await setTheme(page, 'light');
        await settlePreviewCapture('light');
      } else {
        await settlePreviewCapture('light');
        await shot(page, 'toml-preview-desktop-light', true);
        await setTheme(page, 'dark');
        await settlePreviewCapture('dark');
        await shot(page, 'toml-preview-desktop-dark', true);
        await page.setViewportSize({ width: 320, height: 844 });
        await page.locator('#code-wrap').evaluate((element) => { element.scrollLeft = 0; });
        await settlePreviewCapture('dark');
        await shot(page, 'toml-preview-mobile-320', true);
        await page.setViewportSize({ width: 1280, height: 800 });
        await setTheme(page, 'light');
        await settlePreviewCapture('light');
      }
    }

    const oversizedPython = `#${'x'.repeat(400_001)}\n`;
    await page.uncheck('#live');
    await page.fill('#source', oversizedPython);
    await page.click('#generate');
    await page.click('#files [data-path="preview_example.py"]');
    await waitForDom(page, () => document.getElementById('code-text').textContent.length > 400_000);
    const oversizedPreview = page.locator('#code-text');
    const oversizedText = await oversizedPreview.textContent();
    assert.equal(oversizedText.length, oversizedPython.length, 'large Python file text is not truncated');
    assert.equal(oversizedText, oversizedPython, 'large Python files are shown without changing their text');
    assert.equal(await oversizedPreview.locator('[class^="tok-"]').count(), 0, 'large Python files skip syntax spans');
    assert.equal(await page.textContent('#gutter'), '1', 'the large Python file keeps its line number');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('preserves TOML and Markdown grammar text safely, including malformed large Markdown', { timeout: 30_000 }, async () => {
    const validEscapedMultiline = '"""first line α\r\nescaped delimiter: \\\""" remains text\r\nending line"""';
    const toml = `# café 🧪\r\n[package]\r\n"Ünicode name" = { nested.key = "quote: \\\" / café", enabled = true, count = -1_024 } # inline comment\r\ndescription = ${validEscapedMultiline}\r\n`;
    const markdown = '# Café 🧪\r\n- *italic* and **bold** with `inline()`\r\n1. [unsafe <b>label</b>](javascript:alert)\r\n~~~html\r\n<b onclick="alert(1)">literal & text</b>\r\n~~~\r\n<script>alert("still text")</script>\r\n';
    const malformed = '['.repeat(399_999);
    const malformedToml = `script = """${'\\'.repeat(4_096)}x`;
    const { context, page, problems } = await openPlayground();

    const result = await page.evaluate(async ({ tomlSource, markdownSource, malformedSource, malformedTomlSource }) => {
      const { highlightToml, highlightMarkdown } = await import('./highlight.js');
      const render = (source, fragment) => {
        const container = document.createElement('div');
        container.append(fragment);
        const tokenCounts = {};
        const tokens = [...container.querySelectorAll('[class^="tok-"]')].map((token) => ({ className: token.className, text: token.textContent }));
        for (const token of tokens) {
          tokenCounts[token.className] = (tokenCounts[token.className] ?? 0) + 1;
        }
        return {
          text: container.textContent,
          tokenCounts,
          tokens,
          activeNodes: container.querySelectorAll('a, script, iframe, object, embed, svg, b').length,
        };
      };
      const toml = render(tomlSource, highlightToml(tomlSource));
      const markdown = render(markdownSource, highlightMarkdown(markdownSource));
      const started = performance.now();
      const malformedResult = render(malformedSource, highlightMarkdown(malformedSource));
      const malformedTomlStarted = performance.now();
      const malformedTomlResult = render(malformedTomlSource, highlightToml(malformedTomlSource));
      return {
        toml,
        markdown,
        malformed: malformedResult,
        malformedMs: performance.now() - started,
        malformedToml: malformedTomlResult,
        malformedTomlMs: performance.now() - malformedTomlStarted,
      };
    }, { tomlSource: toml, markdownSource: markdown, malformedSource: malformed, malformedTomlSource: malformedToml });

    assert.equal(result.toml.text, toml, 'TOML preserves CRLF and Unicode source exactly');
    for (const token of ['tok-table', 'tok-key', 'tok-string', 'tok-boolean', 'tok-number', 'tok-comment']) {
      assert.ok(result.toml.tokenCounts[token] > 0, `TOML marks ${token} semantics`);
    }
    assert.ok(result.toml.tokens.some(({ className, text }) => className === 'tok-string' && text === validEscapedMultiline),
      'an escaped triple quote remains inside one complete TOML multiline-string token');
    assert.equal(result.toml.activeNodes, 0, 'TOML text creates no active HTML nodes');

    assert.equal(result.markdown.text, markdown, 'Markdown preserves CRLF, Unicode, HTML, and link destinations exactly');
    for (const token of ['tok-heading', 'tok-list', 'tok-emphasis', 'tok-strong', 'tok-inline', 'tok-link', 'tok-fenced']) {
      assert.ok(result.markdown.tokenCounts[token] > 0, `Markdown marks ${token} semantics`);
    }
    assert.equal(result.markdown.activeNodes, 0, 'Markdown links and HTML-like source create no active nodes');

    assert.equal(result.malformed.text, malformed, 'unmatched Markdown brackets remain exact text');
    assert.deepEqual(result.malformed.tokenCounts, {}, 'unmatched brackets do not produce tokens');
    assert.ok(result.malformedMs < 5_000, `399999 unmatched brackets finish promptly (${result.malformedMs.toFixed(1)}ms)`);
    assert.equal(result.malformed.activeNodes, 0);

    assert.equal(result.malformedToml.text, malformedToml, 'unterminated multiline TOML string preserves backslashes exactly');
    assert.ok(result.malformedTomlMs < 5_000,
      `4096 escaped TOML characters without a closing delimiter finish promptly (${result.malformedTomlMs.toFixed(1)}ms)`);
    assert.equal(result.malformedToml.activeNodes, 0);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('leaves an oversized editable Rust main as exact plain text', async () => {
    const { context, page, problems } = await openPlayground({ viewport: { width: 1280, height: 800 }, colorScheme: 'light' });
    await generateOnRequest(page);
    await page.click('#view-crate');
    await page.click('#files [data-path="src/main.rs"]');
    const source = `fn main() {}\n// <img src=x onerror="window.injected=true">\n${'x'.repeat(400_001)}`;
    await page.fill('#rust-source', source);
    const colors = page.locator('#rust-colors');
    assert.equal(await colors.textContent(), source, 'large Rust source remains exact text');
    assert.equal(await colors.locator('[class^="tok-"]').count(), 0, 'large Rust source skips syntax spans');
    assert.equal(await colors.locator('img').count(), 0, 'HTML-like Rust text does not create active elements');
    assert.equal(await page.evaluate(() => window.injected), undefined, 'HTML-like Rust text cannot execute');
    await page.locator('#rust-source').evaluate((editor) => editor.setSelectionRange(0, 0));
    await page.evaluate(async () => {
      await document.fonts.ready;
      await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    });
    await shot(page, 'oversized-rust-main-plain-text');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('cancels a long generation and recovers', async () => {
    const { context, page, problems } = await openPlayground();
    await generateOnRequest(page);
    await page.click('#view-crate');
    // Importing this module keeps Python busy far longer than the test waits.
    await page.fill('#source', 'import time\ntime.sleep(600)\n');
    await page.fill('#source-module', 'sleepy');
    await page.click('#generate');
    await page.waitForSelector('#cancel:not([hidden])');
    assert.equal(await page.isDisabled('#generate'), true);
    await page.keyboard.press('Escape');
    await waitForDom(page, () => document.getElementById('note').textContent.startsWith('Cancelled'));
    assert.equal(await page.isVisible('#stale'), true, 'cancelling a new run marks the previous output stale');
    assert.equal(await page.isDisabled('#copy'), true, 'a cancelled run cannot leave an old copy target active');
    assert.equal(await page.isDisabled('#download'), true, 'a cancelled run cannot leave an old download target active');
    await waitForReady(page);
    await page.fill('#source', 'def awake() -> bool:\n    return True\n');
    await page.click('#generate');
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub fn awake'));
    assert.equal(await page.isHidden('#message'), true);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('tells its parent page that it is ready', async () => {
    const context = await newPageContext(browser);
    const page = await context.newPage();
    const problems = recordProblems(page);
    await page.goto(`${origin}/embed.html`);
    await waitForDom(page, () => window.messages.length > 0, null, { timeout: READY_TIMEOUT });
    const [message] = await page.evaluate(() => window.messages);
    const config = JSON.parse(readFileSync(join(site, 'playground.json'), 'utf8'));
    assert.deepEqual(message, { type: 'wasm-demo-ready', protocol: 1, id: 'pyo3_bindgen', build: config.build });
    const frame = page.frame({ url: new RegExp(ROUTE) });
    try {
      await generateOnRequest(frame);
    } catch (error) {
      const state = await frame.evaluate(() => ({
        status: document.getElementById('status').dataset.state,
        statusText: document.getElementById('status').textContent,
        stats: document.getElementById('stats').textContent,
        message: document.getElementById('message').textContent,
      })).catch((frameError) => ({ frameError: frameError.message }));
      assert.fail(`${error.message}; embedded state=${JSON.stringify(state)}; browser problems=${JSON.stringify(problems)}`);
    }
    await waitForKitFont(frame);
    await page.screenshot({ path: join(evidence, 'embedded.png') });
    assert.equal(await page.evaluate(() => window.messages.length), 1, 'no error follows the ready message');
    // Embedded, the page drops what the host page already says, and follows the host's theme.
    assert.equal(await frame.evaluate(() => document.documentElement.hasAttribute('data-embedded')), true);
    assert.deepEqual(await frame.locator('a.demo-home').evaluateAll((links) => links.map((link) => getComputedStyle(link).display === 'none')), [true, true]);
    assert.equal(await frame.evaluate(() => document.documentElement.dataset.theme), 'dark', 'the same-origin host theme overrides the #light fragment');
    await waitForKitFont(frame);
    await page.evaluate(() => document.documentElement.setAttribute('data-theme', 'light'));
    await waitForDom(frame, () => document.documentElement.dataset.theme === 'light');
    // A dark choice saved elsewhere on the same origin reaches the frame as a storage event.
    await frame.evaluate(() => {
      window.stored = new Promise((resolve) => addEventListener('storage', () => requestAnimationFrame(resolve), { once: true }));
    });
    await page.evaluate(() => localStorage.setItem('theme', 'dark'));
    await frame.evaluate(() => window.stored);
    assert.equal(await frame.evaluate(() => document.documentElement.dataset.theme), 'light', 'the host theme overrides a saved dark choice');
    await page.screenshot({ path: join(evidence, 'embedded-light.png') });
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('serves the Pyodide runtime from the site and takes only packages from the CDN', async () => {
    const context = await newPageContext(browser, { viewport: { width: 1280, height: 800 } });
    const requests = [];
    context.on('request', (request) => requests.push(request.url()));
    const page = await context.newPage();
    const problems = recordProblems(page);
    await page.goto(`${origin}${ROUTE}`);
    await waitForReady(page);
    const named = (url, name) => new URL(url).pathname.endsWith(`/${name}`);
    for (const name of PYODIDE_RUNTIME) {
      const urls = requests.filter((url) => named(url, name));
      assert.ok(urls.length > 0, `the page requests ${name}`);
      assert.deepEqual(urls.filter((url) => url !== `${origin}${ROUTE}pyodide/${name}`), [], `${name} loads only from the site`);
    }
    const cdn = requests.filter((url) => new URL(url).hostname === 'cdn.jsdelivr.net');
    const config = JSON.parse(readFileSync(join(site, 'playground.json'), 'utf8'));
    const packages = `https://cdn.jsdelivr.net/pyodide/v${config.pyodide}/full/`;
    assert.ok(cdn.some((url) => url.startsWith(`${packages}micropip-`) && url.endsWith('.whl')), `micropip comes from the CDN; saw ${JSON.stringify(cdn)}`);
    assert.deepEqual(cdn.filter((url) => !url.startsWith(packages) || PYODIDE_RUNTIME.some((name) => named(url, name))), [],
      'the CDN serves only Pyodide packages');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('keeps the embedded shell interactive while Python startup is blocked', async () => {
    const context = await newPageContext(browser);
    const page = await context.newPage();
    const problems = recordProblems(page);
    let blockedRequest;
    const intercepted = new Promise((resolveBlocked) => { blockedRequest = resolveBlocked; });
    let releaseRequest;
    const gate = new Promise((resolveGate) => { releaseRequest = resolveGate; });
    await context.route(`${origin}${ROUTE}pyodide/**`, async (route) => {
      blockedRequest();
      await gate;
      await route.continue();
    });

    await page.goto(`${origin}/embed.html`);
    try {
      await waitForDom(page, () => window.messages.some((message) => message.type === 'wasm-demo-ready'), null, { timeout: READY_TIMEOUT });
      const frame = page.frame({ url: new RegExp(ROUTE) });
      await intercepted;
      const [message] = await page.evaluate(() => window.messages);
      const config = JSON.parse(readFileSync(join(site, 'playground.json'), 'utf8'));
      assert.deepEqual(message, { type: 'wasm-demo-ready', protocol: 1, id: 'pyo3_bindgen', build: config.build });
      assert.equal(await frame.getAttribute('#status', 'data-state'), 'loading');
      assert.equal(await frame.textContent('#stats'), '');
      await frame.click('#options summary');
      assert.equal(await frame.evaluate(() => document.getElementById('options').open), true, 'the shell responds while the worker request is held');

      releaseRequest();
      await generateOnRequest(frame);
      assert.match(await frame.textContent('#view'), /mod greeting/);
      assert.deepEqual(await page.evaluate(() => window.messages.map((item) => item.type)), ['wasm-demo-ready']);
      assert.deepEqual(problems, []);
    } finally {
      releaseRequest();
      await context.close();
    }
  });

  it('offers the generator options and keeps them in the link', async () => {
    const { context, page, problems } = await openPlayground({ hash: '#example=orbit' });
    await generateOnRequest(page);
    await page.click('#view-crate');
    const checked = (key) => page.isChecked(`[data-option="${key}"]`);
    assert.equal(await checked('generate_docs'), true);
    assert.equal(await checked('include_private'), false);
    assert.equal(await checked('call_builders'), false);
    const baselineChanged = await page.textContent('#options-changed');
    assert.equal(baselineChanged, '1 changed', 'Orbit preset records its nondefault traversal option');
    // A changed option generates again by itself.
    await page.click('#options summary');
    await page.uncheck('[data-option="generate_docs"]');
    await waitForDom(page, () => !document.getElementById('code-text').textContent.includes('/// Two-body orbits'));
    assert.equal(await page.textContent('#options-changed'), '2 changed');
    await waitForDom(page, () => new URLSearchParams(location.hash.slice(1)).get('opt')?.includes('no-generate_docs'));
    const optionHash = await page.evaluate(() => Object.fromEntries(new URLSearchParams(location.hash.slice(1))));
    assert.equal(optionHash.example, 'orbit');
    assert.deepEqual(new Set(optionHash.opt.split(',')), new Set(['no-generate_docs', 'no-traverse_submodules']));
    await page.reload();
    await generateOnRequest(page);
    await page.click('#view-crate');
    assert.equal(await checked('generate_docs'), false);
    assert.doesNotMatch(await page.textContent('#code-text'), /\/\/\/ Two-body orbits/);
    // The README of the crate says how to generate the same bindings again.
    await page.click('#files [data-path="README.md"]');
    assert.match(await page.textContent('#code-text'), /generate_docs\(false\)/);
    await page.click('#files [data-path="src/bindings.rs"]');
    await page.click('#options summary');
    await page.click('#options-reset');
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('/// Two-body orbits'));
    assert.equal(await page.textContent('#options-changed'), '', 'reset returns to generator defaults');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('maps Python types to Rust types and reports the run', async () => {
    const { context, page, problems } = await openPlayground({ hash: '#example=inventory' });
    await generateOnRequest(page);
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
    await waitForDom(page, () => document.getElementById('view').textContent.includes('palette'));
    assert.equal(await page.getAttribute('#view-report', 'aria-selected'), 'true');
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('generates while the code is edited and keeps the last good output', async () => {
    const { context, page, problems } = await openPlayground({ hash: '#example=orbit' });
    await generateOnRequest(page);
    await page.click('#view-crate');
    const source = await page.inputValue('#source');
    await page.fill('#source', `${source}\n\ndef extra(n: int) -> list[int]:\n    return list(range(n))\n`);
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub fn extra'));
    await waitForDom(page, () => {
      const hash = new URLSearchParams(location.hash.slice(1));
      return hash.get('name') === 'orbit' && hash.has('z') && hash.has('opt');
    });
    const editedShare = await page.evaluate(() => Object.fromEntries(new URLSearchParams(location.hash.slice(1))));
    assert.deepEqual(new Set(editedShare.opt.split(',')), new Set(['no-traverse_submodules']));
    assert.equal(await page.inputValue('#example'), '', 'edited code is no longer the example');
    await page.fill('#source', `${await page.inputValue('#source')}def broken(:\n`);
    await page.waitForSelector('#stale:not([hidden])');
    await waitForDom(page, () => document.getElementById('message').textContent.startsWith('SyntaxError'));
    assert.match(await page.textContent('#code-text'), /pub fn extra/);
    assert.match(await page.textContent('#message'), /^SyntaxError/);
    assert.equal(await page.isDisabled('#copy'), true, 'copy cannot target stale bindings');
    assert.equal(await page.isDisabled('#download'), true, 'download cannot target stale bindings');
    await shot(page, 'stale');
    // Without live generation, edits wait for the button.
    await page.uncheck('#live');
    await page.fill('#source', 'def later() -> int:\n    return 1\n');
    await page.waitForTimeout(1500);
    assert.equal(await page.isVisible('#stale'), true);
    await page.click('#generate');
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub fn later'));
    assert.equal(await page.isHidden('#stale'), true);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('switches between the examples', async () => {
    const { context, page, problems } = await openPlayground();
    await generateOnRequest(page);
    await page.click('#view-crate');
    for (const [name, expected] of [
      ['shapes', /pub trait ShapeMethods/],
      ['palette', /pub enum Colour \{/],
      ['inventory', /pub struct Item\b/],
      ['greeting', /fn greet_builder/],
    ]) {
      page.once('dialog', (dialog) => dialog.accept());
      await page.selectOption('#example', name);
      await waitForDom(page, (module) => document.getElementById('code-text').textContent.includes(`pub mod ${module} {`), name);
      assert.match(await page.textContent('#code-text'), expected, name);
      assert.equal(await page.inputValue('#source-module'), name);
    }
    // Greeting keeps the call-builder preset and explains it in the note.
    assert.equal(await page.isChecked('[data-option="call_builders"]'), true);
    assert.match(await page.textContent('#note'), /\bcall builders\b/i);
    await waitForDom(page, () => location.hash.includes('example=greeting'));
    const finalOptions = new URLSearchParams(page.url().split('#')[1]).get('opt').split(',').sort();
    assert.deepEqual(finalOptions, ['call_builders', 'no-traverse_submodules']);
    assert.deepEqual(problems, []);
    await context.close();
  });

  it('pairs each Python item with its Rust in the overview', async () => {
    const { context, page, problems } = await openPlayground({ hash: '#example=orbit' });
    await generateOnRequest(page);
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
      await waitForDom(page, (module) => document.getElementById('view').textContent.includes(`mod ${module}`), name);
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
    await generateOnRequest(page);
    await page.click('#view-crate');
    await page.click('#tab-package');
    await page.click('.chip[data-requirement="attrs"]');
    await waitForDom(page, () => document.getElementById('code-text').textContent.includes('pub mod attr'), null, {
      timeout: READY_TIMEOUT,
    });
    assert.match(await page.textContent('#installed-title'), /^Modules to bind from attrs \d+\.\d+\.\d+$/);
    const packageShare = await page.evaluate(() => Object.fromEntries(new URLSearchParams(location.hash.slice(1))));
    assert.equal(packageShare.package, 'attrs');
    assert.equal(packageShare.modules, 'attr');
    assert.deepEqual(new Set(packageShare.opt.split(',')), new Set(['no-traverse_submodules', 'call_builders']));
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

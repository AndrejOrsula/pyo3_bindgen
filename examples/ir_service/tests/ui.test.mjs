import assert from 'node:assert/strict';
import { mkdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { test, before, after } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const siblingPlaywright = pathToFileURL(resolve(here, '../../playground/node_modules/playwright-core/index.mjs')).href;
const { chromium } = await import(siblingPlaywright);
const serviceUrl = process.env.IR_SERVICE_URL;
if (!serviceUrl) throw new Error('Set IR_SERVICE_URL to a running local native IR service; these tests do not use a fixture server.');
const origin = new URL(serviceUrl).origin;
const evidence = resolve(process.env.PLAYGROUND_EVIDENCE ?? join(tmpdir(), 'pyo3-bindgen-ir-service-ui'));
const executablePath = process.env.PLAYGROUND_BROWSER || undefined;
let browser;

const validEnvelope = {
  schema: {
    modules: [{
      name: 'sample',
      is_package: false,
      functions: [{ name: 'sample.answer', kind: 'Function', params: [], return_type: 'int' }],
    }],
  },
  extensions: {},
};

async function pageAt(viewport = { width: 1280, height: 800 }) {
  const context = await browser.newContext({ viewport, colorScheme: 'light', acceptDownloads: true });
  const page = await context.newPage();
  await page.route('**/favicon.ico', (route) => route.fulfill({ status: 204, body: '' }));
  const problems = [];
  page.on('console', (message) => {
    const text = message.text();
    const expectedApiStatus = /^Failed to load resource: the server responded with a status of (400|408|413|422|429|499|502|503|504) \(/.test(text);
    if ((message.type() === 'error' && !expectedApiStatus) || message.type() === 'warning') problems.push(`${message.type()}: ${text}`);
  });
  page.on('pageerror', (error) => problems.push(`pageerror: ${error.message}`));
  await page.goto(origin, { waitUntil: 'networkidle' });
  return { context, page, problems };
}

async function submitKnownValid(page) {
  await page.fill('#ir-input', JSON.stringify(validEnvelope, null, 2));
  await page.focus('#ir-input');
  await page.keyboard.press('ControlOrMeta+Enter');
  await page.waitForFunction(() => document.querySelector('#status').dataset.state === 'success', null, { timeout: 30_000 });
  assert.equal(await page.getByRole('button', { name: 'Download Rust' }).count(), 1);
  assert.equal(await page.getByRole('button', { name: 'Download analysis' }).count(), 1);
  assert.equal(await page.getByRole('button', { name: 'Download report' }).count(), 1);
  assert.match(await page.textContent('#rust-output'), /pub mod sample/);
  assert.equal(await page.locator('#analysis-output').textContent().then((text) => JSON.parse(text) !== null), true);
  assert.equal(await page.locator('#report-output').textContent().then((text) => JSON.parse(text) !== null), true);
  const [download] = await Promise.all([
    page.waitForEvent('download'),
    page.click('[data-download="rust"]'),
  ]);
  assert.equal(download.suggestedFilename(), 'generated-rust.rs');
}

before(async () => {
  mkdirSync(evidence, { recursive: true });
  const health = await fetch(origin);
  assert.equal(health.status, 200, `local service UI returned ${health.status}`);
  assert.match(health.headers.get('content-type') || '', /text\/html/i);
  browser = await chromium.launch({ executablePath, headless: true });
});

after(async () => {
  await browser?.close();
  console.log(`PLAYGROUND_EVIDENCE=${evidence}`);
});

test('generates with the native local service, stays readable on desktop and mobile', async () => {
  const { context, page, problems } = await pageAt();
  assert.equal(await page.locator('.lede').textContent(), 'Python and the generated Rust code never run.');
  assert.equal(await page.locator('#empty').textContent().then((text) => text.replace(/\s+/g, ' ').trim()), '{ } Generate to see the results.');
  assert.match(await page.textContent('#byte-count'), /\d+ bytes \/ 1 MiB/);
  assert.equal(await page.inputValue('#ir-input').then((value) => Array.isArray(JSON.parse(value).schema?.modules)), true);
  await submitKnownValid(page);
  const desktopOverflow = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
  assert.ok(desktopOverflow <= 0, `desktop horizontal overflow: ${desktopOverflow}px`);
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.screenshot({ path: join(evidence, 'ir-service-desktop.png') });

  await page.setViewportSize({ width: 390, height: 844 });
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.waitForTimeout(100);
  const mobileOverflow = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
  assert.ok(mobileOverflow <= 0, `mobile horizontal overflow: ${mobileOverflow}px`);
  await page.screenshot({ path: join(evidence, 'ir-service-mobile.png'), fullPage: true });
  assert.deepEqual(problems, []);
  await context.close();
});

test('classifies incomplete, invalid and over-limit input before posting', async () => {
  const { context, page, problems } = await pageAt();
  let posts = 0;
  page.on('request', (request) => { if (request.url().endsWith('/generate')) posts += 1; });

  await page.fill('#ir-input', '{');
  await page.click('#generate');
  assert.equal(await page.getAttribute('#status', 'data-state'), 'invalid');
  assert.match(await page.textContent('#message'), /Invalid JSON/);

  await page.fill('#ir-input', JSON.stringify({ schema: {} }));
  await page.click('#generate');
  assert.equal(await page.getAttribute('#status', 'data-state'), 'incomplete');

  await page.locator('#ir-input').evaluate((element) => {
    element.value = ' '.repeat(1024 * 1024 + 1);
    element.dispatchEvent(new Event('input', { bubbles: true }));
  });
  assert.equal(await page.getAttribute('#status', 'data-state'), 'overlimit');
  assert.equal(await page.isDisabled('#generate'), true);
  assert.equal(posts, 0, 'invalid and oversized documents do not reach the service');

  await page.fill('#ir-input', JSON.stringify({ ...validEnvelope, unrecognized: true }));
  await page.click('#generate');
  await page.waitForFunction(() => document.querySelector('#status').dataset.state === 'invalid');
  assert.match(await page.textContent('#message'), /valid external IR envelope/i);
  assert.equal(posts, 1, 'strict envelope errors are rejected by the native service');
  assert.deepEqual(problems, []);
  await context.close();
});

test('cancels an in-flight native request', async () => {
  const { context, page, problems } = await pageAt();
  const manyFunctions = Array.from({ length: 1800 }, (_, index) => ({
    name: `sample.value_${index}`,
    kind: 'Function',
    params: [],
    return_type: 'int',
  }));
  const envelope = { ...validEnvelope, schema: { modules: [{ ...validEnvelope.schema.modules[0], functions: manyFunctions }] } };
  await page.fill('#ir-input', JSON.stringify(envelope));
  const submitted = page.waitForRequest((request) => request.url().endsWith('/generate'));
  await page.click('#generate');
  await submitted;
  await page.waitForFunction(() => !document.querySelector('#cancel').hidden);
  await page.click('#cancel');
  await page.waitForFunction(() => document.querySelector('#status').textContent === 'Cancelled', null, { timeout: 10_000 });
  assert.match(await page.textContent('#message'), /Generation cancelled/);
  assert.deepEqual(problems, []);
  await context.close();
});

test('client defense: caps hostile responses and fixes downloaded artifact names', async () => {
  const unavailable = await pageAt();
  await unavailable.page.route('**/generate', (route) => route.fulfill({
    status: 503,
    contentType: 'application/json',
    body: JSON.stringify({ error: { code: 'backend_unavailable', message: 'The isolated generator is unavailable.' } }),
  }));
  await unavailable.page.click('#generate');
  await unavailable.page.waitForFunction(() => document.querySelector('#status').dataset.state === 'unavailable');
  assert.match(await unavailable.page.textContent('#message'), /isolated generator is unavailable/i);
  assert.deepEqual(unavailable.problems, []);
  await unavailable.context.close();

  const { context, page, problems } = await pageAt();
  await page.evaluate(() => {
    const nativeFetch = window.fetch.bind(window);
    window.fetch = (url, options) => url === '/generate'
      ? Promise.resolve(new Response('{}', { headers: { 'content-type': 'application/json', 'content-length': String(16 * 1024 * 1024 + 1) } }))
      : nativeFetch(url, options);
  });
  await page.fill('#ir-input', JSON.stringify(validEnvelope));
  await page.click('#generate');
  await page.waitForFunction(() => document.querySelector('#status').dataset.state === 'overlimit');
  assert.match(await page.textContent('#message'), /16 MiB/);
  await context.close();

  const fixture = await pageAt();
  await fixture.page.route('**/generate', (route) => route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify({
      rust: '<img src=x onerror="window.injected=1">',
      analysis: { filename: '../../escape.html', html: '<script>window.injected=1</script>' },
      report: { path: '..\\..\\escape.json' },
      rust_path: '../../escape.rs',
    }),
  }));
  await fixture.page.fill('#ir-input', JSON.stringify(validEnvelope));
  await fixture.page.click('#generate');
  await fixture.page.waitForFunction(() => document.querySelector('#status').dataset.state === 'success');
  assert.equal(await fixture.page.locator('#rust-output img').count(), 0);
  assert.equal(await fixture.page.evaluate(() => window.injected), undefined);
  const [download] = await Promise.all([
    fixture.page.waitForEvent('download'),
    fixture.page.click('[data-download="rust"]'),
  ]);
  assert.equal(download.suggestedFilename(), 'generated-rust.rs');
  const [analysisDownload] = await Promise.all([
    fixture.page.waitForEvent('download'),
    fixture.page.click('[data-download="analysis"]'),
  ]);
  assert.equal(analysisDownload.suggestedFilename(), 'generated-analysis.json');
  const [reportDownload] = await Promise.all([
    fixture.page.waitForEvent('download'),
    fixture.page.click('[data-download="report"]'),
  ]);
  assert.equal(reportDownload.suggestedFilename(), 'generated-report.json');
  assert.deepEqual(fixture.problems, []);
  await fixture.context.close();
  // This case tests only browser response handling. The preceding test is the native service proof.
});

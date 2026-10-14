// Browser state-ordering regressions for editable Rust, archive snapshots, and
// cancellation. These tests use real Pyodide generation. The compiler-delay
// case holds the real compiler manifest request; it does not claim a compile.
//
//   PLAYGROUND_SITE=/path/to/built/site node --test tests/runner-state.test.mjs
//   PLAYGROUND_SITE=/path/to/built/site PLAYGROUND_REQUIRE_COMPILER=1 node --test tests/runner-state.test.mjs

import assert from 'node:assert/strict';
import { existsSync, mkdirSync, readFileSync, statSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, extname, join, normalize, resolve, sep } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { inflateRawSync } from 'node:zlib';

import { chromium } from 'playwright-core';

const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(process.env.PLAYGROUND_SITE ?? join(here, '..', 'target', 'site'));
const evidence = resolve(process.env.PLAYGROUND_EVIDENCE ?? '/tmp/pyo3-bindgen-playground-runner-state');
const requiredCompiler = process.env.PLAYGROUND_REQUIRE_COMPILER === '1';
const route = '/pyo3_bindgen/playground/';
const readyTimeout = 180_000;
const types = {
  '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8', '.json': 'application/json',
  '.py': 'text/x-python; charset=utf-8', '.whl': 'application/zip',
};

let server;
let origin;
let browser;
let runtimeWorkerOrdinal = 0;

function serve(request, response) {
  const pathname = decodeURIComponent(new URL(request.url, 'http://localhost').pathname);
  if (pathname === '/fonts/Inter4.woff2') {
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
  if (!pathname.startsWith(route)) return response.writeHead(404).end();
  let file = normalize(join(site, pathname.slice(route.length)));
  if (file !== site && !file.startsWith(`${site}${sep}`)) return response.writeHead(403).end();
  try {
    if (statSync(file).isDirectory()) file = join(file, 'index.html');
    response.writeHead(200, { 'content-type': types[extname(file)] ?? 'application/octet-stream' });
    response.end(readFileSync(file));
  } catch { response.writeHead(404).end(); }
}

async function openPage({ manifestGate = false, archiveDelay = false, runtimeFixture = false, compileTimeoutFixture = false } = {}) {
  const context = await browser.newContext({
    viewport: { width: 1280, height: 900 }, colorScheme: 'light', acceptDownloads: true,
  });
  let manifestStarted;
  const manifestStartedPromise = manifestGate
    ? new Promise((resolveManifestStarted) => { manifestStarted = resolveManifestStarted; })
    : null;
  if (manifestGate) {
    await context.route('**/compiler/manifest.json', async (requestRoute) => {
      manifestStarted?.();
      manifestStarted = undefined;
      await new Promise((resolveGate) => { releaseManifest = resolveGate; });
      await requestRoute.continue();
    });
  }
  if (compileTimeoutFixture) {
    await context.addInitScript(() => {
      const originalSetTimeout = window.setTimeout.bind(window);
      window.setTimeout = (callback, delay, ...args) => {
        if (delay === 5 * 60_000) {
          window.__compileTimeoutFixtureScheduled = true;
          return originalSetTimeout((...callbackArgs) => {
            window.__compileTimeoutFixtureFired = true;
            callback(...callbackArgs);
          }, 150, ...args);
        }
        return originalSetTimeout(callback, delay, ...args);
      };
    });
  }
  if (archiveDelay) {
    await context.route('**/worker.js', async (requestRoute) => {
      const response = await requestRoute.fetch();
      const source = await response.text();
      const needle = 'crateZip({ files, name }) {';
      assert.ok(source.includes(needle), 'archive-order fixture found the existing worker command seam');
      await requestRoute.fulfill({ response, body: source.replace(needle,
        'async crateZip({ files, name }) { await new Promise((resolveDelay) => setTimeout(resolveDelay, 1200));') });
    });
  }
  if (runtimeFixture) {
    runtimeWorkerOrdinal = 0;
    await context.route('**/playground.json', async (requestRoute) => {
      const response = await requestRoute.fetch();
      const config = await response.json();
      config.compiler = 'compiler/manifest.json';
      await requestRoute.fulfill({ response, body: JSON.stringify(config) });
    });
    await context.route('**/compiler.js', async (requestRoute) => {
      const response = await requestRoute.fetch();
      await requestRoute.fulfill({ response, body: `export class BrowserCompiler {
        constructor() {}
        async compile(_files, onProgress) {
          onProgress({ phase: 'compiling', text: 'State fixture: synthetic module; no Rust compilation.' });
          return { wasm: new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]), moduleName: 'runner_state_fixture', diagnostics: '' };
        }
        cancel() {}
        dispose() {}
      }` });
    });
    await context.route('**/worker.js', async (requestRoute) => {
      const workerOrdinal = ++runtimeWorkerOrdinal;
      const response = await requestRoute.fetch();
      const source = await response.text();
      const needle = 'runRust({ moduleName, wasm }, id) {';
      assert.ok(source.includes(needle), 'runtime protocol fixture found the existing worker command seam');
      const fixture = `runRust({ moduleName, wasm }, id) {
        runnerStateFixtureRuns += 1;
        if (${workerOrdinal} === 1 && runnerStateFixtureRuns === 1) {
          return { success: true, stdout: 'fixture success', stderr: '', truncated: false };
        }
        // Deliberately occupy only the disposable worker. The UI timeout or
        // cancel terminates it; this is a lifecycle fixture, not Rust execution.
        const until = Date.now() + 60_000;
        while (Date.now() < until) { /* bounded worker-only wait */ }
        return { success: true, stdout: 'fixture', stderr: '', truncated: false };
      `;
      await requestRoute.fulfill({ response, body: `let runnerStateFixtureRuns = 0;\n${source.replace(needle, fixture)}` });
    });
  }
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('console', (message) => { if (message.type() === 'error') errors.push(message.text()); });
  await page.goto(`${origin}${route}`);
  await page.waitForFunction(() => {
    const status = document.getElementById('status');
    return (status?.dataset.state === 'ready' && document.getElementById('stats')?.textContent !== '')
      || status?.dataset.state === 'error';
  }, null, { timeout: runtimeFixture ? 60_000 : readyTimeout });
  assert.equal(await page.getAttribute('#status', 'data-state'), 'ready',
    `Python startup failed: ${await page.textContent('#status-text')}; ${await page.textContent('#message')}; ${errors.join('; ')}`);
  return { context, page, errors, manifestStartedPromise };
}

let releaseManifest;

async function openRustMain(page) {
  await page.locator('#show-example-call').click();
  await page.waitForFunction(() => !document.getElementById('rust-editor-panel')?.hidden);
  return page.inputValue('#rust-source');
}

async function waitForStale(page) {
  await page.waitForFunction(() => !document.getElementById('stale')?.hidden, null, { timeout: 15_000 });
}

function zipFile(bytes, wanted) {
  const end = bytes.lastIndexOf(Buffer.from('PK\x05\x06', 'latin1'));
  assert.ok(end >= 0, 'download is a ZIP archive');
  let offset = bytes.readUInt32LE(end + 16);
  for (let index = bytes.readUInt16LE(end + 10); index > 0; index -= 1) {
    assert.equal(bytes.readUInt32LE(offset), 0x02014b50);
    const nameLength = bytes.readUInt16LE(offset + 28);
    const extraLength = bytes.readUInt16LE(offset + 30);
    const commentLength = bytes.readUInt16LE(offset + 32);
    const name = bytes.toString('utf8', offset + 46, offset + 46 + nameLength);
    if (name === wanted || name.endsWith(`/${wanted}`)) {
      const method = bytes.readUInt16LE(offset + 10);
      const compressedSize = bytes.readUInt32LE(offset + 20);
      const local = bytes.readUInt32LE(offset + 42);
      const data = local + 30 + bytes.readUInt16LE(local + 26) + bytes.readUInt16LE(local + 28);
      const compressed = bytes.subarray(data, data + compressedSize);
      if (method === 0) return compressed.toString('utf8');
      assert.equal(method, 8);
      return inflateRawSync(compressed).toString('utf8');
    }
    offset += 46 + nameLength + extraLength + commentLength;
  }
  assert.fail(`ZIP lacks ${wanted}`);
}

async function downloadMain(page) {
  const downloadPromise = page.waitForEvent('download');
  await page.locator('#download').click();
  return downloadPromise;
}

async function installAttrs(page) {
  await page.locator('#tab-package').click();
  await page.locator('#requirement').fill('attrs');
  await page.locator('#install').click();
  await page.waitForFunction(() => !document.getElementById('installed')?.hidden
    || !document.getElementById('message')?.hidden, null, { timeout: 60_000 });
  assert.equal(await page.isHidden('#installed'), false, `attrs install completed: ${await page.textContent('#message')}`);
  await page.locator('#generate').click();
  await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'busy');
  await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready'
    && document.getElementById('stale')?.hidden, null, { timeout: readyTimeout });
}

before(async () => {
  mkdirSync(evidence, { recursive: true });
  const env = { ...process.env };
  delete env.DISPLAY;
  delete env.LD_PRELOAD;
  server = createServer(serve);
  await new Promise((done) => server.listen(0, '127.0.0.1', done));
  origin = `http://127.0.0.1:${server.address().port}`;
  browser = await chromium.launch({ headless: true, env, executablePath: process.env.PLAYGROUND_BROWSER || undefined });
});

after(async () => {
  await browser?.close();
  server?.close();
});

describe('browser runner draft and snapshot states', () => {
  it('keeps Rust edits separate from Python sharing and checks stale/reset UI', async () => {
    const { context, page, errors } = await openPage();
    try {
      await page.locator('#view-crate').click();
      await page.locator('#example').selectOption('shapes');
      await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready'
        && document.getElementById('code-text')?.textContent.includes('pub mod shapes {')
        && document.getElementById('stale')?.hidden, null, { timeout: 45_000 });
      assert.equal(await page.isHidden('#stale'), true, `shapes generation completed: ${await page.textContent('#message')}`);
      assert.match(await page.textContent('#code-text'), /pub mod shapes \{/);
      const shapesMain = await openRustMain(page);
      assert.match(shapesMain, /shapes::|Circle/, 'untouched starter follows the newly selected Python example');
      await page.locator('#files [data-path="src/bindings.rs"]').click();
      await page.locator('#example').selectOption('greeting');
      await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready'
        && document.getElementById('code-text')?.textContent.includes('pub mod greeting {')
        && document.getElementById('stale')?.hidden, null, { timeout: 45_000 });
      assert.equal(await page.isHidden('#stale'), true, `greeting generation completed: ${await page.textContent('#message')}`);
      assert.match(await page.textContent('#code-text'), /pub mod greeting \{/);
      assert.match(await openRustMain(page), /greeting::/, 'untouched starter follows the restored Python example');

      await page.locator('#live').uncheck();
      const main = await openRustMain(page);
      const hashBeforeRustEdit = await page.evaluate(() => location.hash);
      const edited = `${main}\n// Rust-only draft marker\n`;
      await page.locator('#rust-source').fill(edited);
      assert.equal(await page.evaluate(() => location.hash), hashBeforeRustEdit, 'editing Rust does not change the share URL');
      await page.locator('#source').fill(`${await page.inputValue('#source')}\n\ndef local_example() -> int:\n    return 27\n`);
      await waitForStale(page);
      assert.equal(await page.isDisabled('#compile-run'), true, 'stale generated bindings cannot run');
      assert.equal(await page.isDisabled('#copy'), true, 'stale bindings cannot be copied');
      assert.equal(await page.isDisabled('#download'), true, 'stale crate cannot be downloaded');
      await page.locator('#generate').click();
      await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready'
        && (document.getElementById('stale')?.hidden || !document.getElementById('message')?.hidden), null,
      { timeout: 45_000 });
      assert.equal(await page.isHidden('#stale'), true, `regeneration completed with fresh bindings: ${await page.textContent('#message')}`);
      await page.locator('#files [data-path="src/bindings.rs"]').click();
      assert.match(await page.textContent('#code-text'), /pub fn local_example/);
      assert.equal(await page.inputValue('#rust-source'), edited, 'regeneration preserves the Rust draft');
      assert.notEqual(await page.evaluate(() => location.hash), hashBeforeRustEdit, 'the share URL tracks Python source');
      const sharedKeys = await page.evaluate(() => [...new URLSearchParams(location.hash.slice(1)).keys()]);
      assert.equal(sharedKeys.some((key) => /rust|main|ui.?text/i.test(key)), false, 'Rust draft and UI text are absent from shared state');
      assert.equal(await page.evaluate((value) => location.hash.includes(encodeURIComponent(value)), 'Rust-only draft marker'), false);

      await page.locator('#options summary').click();
      const docsOption = page.locator('[data-option="generate_docs"]');
      if (await docsOption.isChecked()) await docsOption.uncheck();
      else await docsOption.check();
      await waitForStale(page);
      assert.equal(await page.isDisabled('#compile-run'), true, 'changed options invalidate generated bindings');
      await page.locator('#generate').click();
      await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready'
        && document.getElementById('stale')?.hidden, null, { timeout: readyTimeout });
      assert.equal(await page.inputValue('#rust-source'), edited, 'option regeneration preserves the Rust draft');

      await openRustMain(page);
      const resetPrompt = page.waitForEvent('dialog');
      const resetClick = page.locator('#rust-reset').click();
      const dialog = await resetPrompt;
      assert.equal(dialog.message(), 'Discard your edits to src/main.rs and restore the generated starter?');
      await dialog.dismiss();
      await resetClick;
      assert.equal(await page.inputValue('#rust-source'), edited, 'dismissing Rust reset keeps the draft');
      await page.screenshot({ path: join(evidence, 'chromium-runner-draft-stale-recovered.png') });
      assert.deepEqual(errors, []);
    } finally { await context.close(); }
  });

  it('downloads the exact Rust draft bytes, including an intentionally empty main', async () => {
    const { context, page, errors } = await openPage();
    try {
      await openRustMain(page);
      const exact = '// archive snapshot: λ\nfn main() { println!("draft"); }\n';
      await page.locator('#rust-source').fill(exact);
      let download = await downloadMain(page);
      let bytes = await download.createReadStream();
      const chunks = [];
      for await (const chunk of bytes) chunks.push(chunk);
      assert.equal(zipFile(Buffer.concat(chunks), 'src/main.rs'), exact);

      await page.locator('#rust-source').fill('');
      download = await downloadMain(page);
      bytes = await download.createReadStream();
      const emptyChunks = [];
      for await (const chunk of bytes) emptyChunks.push(chunk);
      assert.equal(zipFile(Buffer.concat(emptyChunks), 'src/main.rs'), '', 'ZIP preserves an empty Rust draft byte-for-byte');
      assert.deepEqual(errors, []);
    } finally { await context.close(); }
  });

  it('discards an archive snapshot when Rust changes while packing', async () => {
    const { context, page, errors } = await openPage({ archiveDelay: true });
    try {
      await openRustMain(page);
      await page.locator('#rust-source').fill('// snapshot A\nfn main() {}\n');
      const download = page.waitForEvent('download', { timeout: 5_000 }).then(() => true, () => false);
      await page.locator('#download').click();
      await page.waitForFunction(() => document.getElementById('status-text')?.textContent === 'Packing the crate…');
      await page.locator('#rust-source').fill('// snapshot B\nfn main() {}\n');
      assert.equal(await download, false, 'the archive built from snapshot A was discarded');
      await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready');
      assert.match(await page.locator('#note').textContent(), /changed while the crate was being packed/i);
      assert.equal(await page.inputValue('#rust-source'), '// snapshot B\nfn main() {}\n');
      assert.deepEqual(errors, []);
    } finally { await context.close(); }
  });

  it('cancels compiler download without resetting Python and rejects an edited snapshot', {
    skip: !requiredCompiler && 'set PLAYGROUND_REQUIRE_COMPILER=1 to require compiler assets and state proof',
  }, async () => {
    assert.ok(existsSync(join(site, 'playground.json')), `built site missing: ${site}`);
    assert.ok(existsSync(join(site, 'compiler', 'manifest.json')), `required compiler assets missing: ${site}`);
    const { context, page, errors } = await openPage({ manifestGate: true });
    try {
      const source = await page.inputValue('#source');
      const main = await openRustMain(page);
      const draft = `${main}\n// persists through compiler cancellation\n`;
      await page.locator('#rust-source').fill(draft);
      await page.waitForFunction(() => !document.getElementById('compile-run')?.disabled);
      await page.locator('#compile-run').click();
      await page.waitForFunction(() => document.getElementById('run-progress')?.textContent === 'Loading compiler manifest…');
      await page.locator('#cancel-run').click();
      await page.waitForFunction(() => document.getElementById('run-progress')?.textContent
        === 'Compilation cancelled. Python and installed packages are unchanged.');
      assert.equal(await page.inputValue('#source'), source);
      assert.equal(await page.inputValue('#rust-source'), draft);
      assert.equal(await page.getAttribute('#status', 'data-state'), 'ready');

      await page.waitForFunction(() => !document.getElementById('compile-run')?.disabled);
      await page.locator('#compile-run').click();
      await page.waitForFunction(() => document.getElementById('run-progress')?.textContent === 'Loading compiler manifest…');
      await page.locator('#rust-source').fill(`${draft}\n// changed while compiler download is held\n`);
      releaseManifest?.();
      releaseManifest = undefined;
      await page.waitForFunction(() => !document.getElementById('run-progress')?.textContent?.startsWith('Loading compiler manifest…'));
      assert.notEqual(await page.locator('#run-progress').textContent(), 'Program finished successfully.', 'edited snapshot cannot execute the earlier compile');
      assert.match(await page.locator('#run-error').textContent(), /changed|out of date|cancelled/i);
      assert.equal(await page.inputValue('#rust-source'), `${draft}\n// changed while compiler download is held\n`);
      assert.deepEqual(errors, []);
    } finally {
      releaseManifest?.();
      await context.close();
    }
  });

  it('shows the total-compile timeout diagnostic while preserving the Python session', {
    skip: !requiredCompiler && 'set PLAYGROUND_REQUIRE_COMPILER=1 to require compiler assets and timeout state proof',
    timeout: 120_000,
  }, async () => {
    assert.ok(existsSync(join(site, 'compiler', 'manifest.json')), `required compiler assets missing: ${site}`);
    const { context, page, errors, manifestStartedPromise } = await openPage({ manifestGate: true, compileTimeoutFixture: true });
    try {
      await installAttrs(page);
      const source = await page.inputValue('#source');
      const main = await openRustMain(page);
      const draft = `${main}\n// preserve on compiler timeout\n`;
      await page.locator('#rust-source').fill(draft);
      await page.locator('#compile-run').click();
      await page.waitForFunction(() => document.getElementById('run-progress')?.textContent === 'Loading compiler manifest…');
      await manifestStartedPromise;
      assert.equal(await page.evaluate(() => window.__compileTimeoutFixtureScheduled), true,
        'the fixture accelerates only the application total-compile deadline');
      await page.waitForFunction(() => window.__compileTimeoutFixtureFired === true);
      await page.waitForFunction(() => document.getElementById('cancel-run')?.hidden, null, { timeout: 15_000 });

      assert.match(await page.locator('#compile-output').textContent(), /Compilation timed out\. Retry after checking your connection and available memory\./,
        'the total compiler deadline is shown as a timeout diagnostic');
      assert.equal(await page.locator('#run-progress').textContent(), 'Compilation failed. Edit the source and retry.');
      assert.equal(await page.isHidden('#installed'), false, 'compiler timeout preserves installed Python packages');
      assert.equal(await page.getAttribute('#status', 'data-state'), 'ready', 'compiler timeout leaves Python running');
      assert.equal(await page.inputValue('#source'), source, 'compiler timeout preserves Python source');
      assert.equal(await page.inputValue('#rust-source'), draft, 'compiler timeout preserves the Rust draft');
      assert.equal(await page.isDisabled('#compile-run'), false, 'compile retry is available after timeout');
      assert.deepEqual(errors, []);
    } finally {
      releaseManifest?.();
      releaseManifest = undefined;
      await context.close();
    }
  });

  it('restarts Python after execution cancel and timeout while preserving inputs and Rust edits', {
    timeout: 240_000,
  }, async () => {
    const { context, page, errors } = await openPage({ runtimeFixture: true });
    try {
      await installAttrs(page);
      const source = await page.inputValue('#source');
      await openRustMain(page);
      const draft = '// preserved across runtime worker restarts\nfn main() {}\n';
      await page.locator('#rust-source').fill(draft);

      await page.locator('#compile-run').click();
      await page.waitForFunction(() => document.getElementById('run-progress')?.textContent === 'Program finished successfully.');
      assert.equal((await page.locator('#run-stdout').textContent()).trim(), 'fixture success');
      const changedDraft = `${draft}// Rust-only output invalidation\n`;
      await page.locator('#rust-source').fill(changedDraft);
      assert.equal(await page.isHidden('#stale'), true, 'a Rust edit does not stale generated bindings');
      assert.equal((await page.locator('#run-stdout').textContent()).trim(), '', 'a Rust edit clears previous program output');
      assert.match(await page.locator('#run-error').textContent(), /src\/main.rs changed/);

      await page.locator('#compile-run').click();
      await page.waitForFunction(() => document.getElementById('run-progress')?.textContent
        === 'Running the compiled Rust program in the current Python session…');
      await page.locator('#cancel-run').click();
      await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready'
        && document.getElementById('note')?.textContent.includes('Installed packages were cleared'), null,
      { timeout: readyTimeout });
      assert.equal(await page.isHidden('#installed'), true, 'execution cancellation clears installed packages');
      assert.equal(await page.inputValue('#source'), source, 'execution cancellation keeps Python source');
      assert.equal(await page.inputValue('#rust-source'), changedDraft, 'execution cancellation keeps the Rust draft');
      assert.equal(await page.isDisabled('#generate'), false, 'generation can be retried after Python restarts');

      await installAttrs(page);
      await openRustMain(page);
      await page.locator('#compile-run').click();
      await page.waitForFunction(() => document.getElementById('run-progress')?.textContent
        === 'Running the compiled Rust program in the current Python session…');
      await page.waitForFunction(() => document.getElementById('run-progress')?.textContent === 'Execution failed.', null,
        { timeout: 45_000 });
      await page.waitForFunction(() => document.getElementById('status')?.dataset.state === 'ready'
        && document.getElementById('note')?.textContent.includes('Installed packages were cleared'), null,
      { timeout: readyTimeout });
      assert.match(await page.locator('#run-error').textContent(), /30 second execution limit/);
      assert.equal(await page.isHidden('#installed'), true, 'execution timeout clears installed packages');
      assert.equal(await page.inputValue('#source'), source, 'execution timeout keeps Python source');
      assert.equal(await page.inputValue('#rust-source'), changedDraft, 'execution timeout keeps the Rust draft');
      assert.equal(await page.isDisabled('#generate'), false, 'generation can be retried after timeout recovery');
      await page.screenshot({ path: join(evidence, 'chromium-runner-timeout-recovered.png') });
      assert.deepEqual(errors, []);
    } finally { await context.close(); }
  });
});

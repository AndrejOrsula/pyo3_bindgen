// Opt-in qualification for the real browser Rust compiler and Pyodide runner.
// Run with PLAYGROUND_REQUIRE_COMPILER=1; absent assets fail the suite.
//
//   PLAYGROUND_SITE=/path/to/built/site PLAYGROUND_REQUIRE_COMPILER=1 \
//     node --test tests/runner.test.mjs

import assert from 'node:assert/strict';
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, statSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize, resolve, sep } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { chromium } from 'playwright-core';

import { newPageContext } from './portfolio.mjs';

const enabled = process.env.PLAYGROUND_REQUIRE_COMPILER === '1' || process.env.PLAYGROUND_RUNNER_REQUIRED === '1';
const smokeOnly = process.env.PLAYGROUND_RUNNER_SMOKE === '1';
const errorOnly = process.env.PLAYGROUND_RUNNER_ERROR_SMOKE === '1';
const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(process.env.PLAYGROUND_SITE ?? join(here, '..', 'target', 'site'));
const evidence = resolve(process.env.PLAYGROUND_EVIDENCE ?? mkdtempSync(join(tmpdir(), 'pyo3-bindgen-browser-runner-')));
const ROUTE = '/pyo3_bindgen/playground/';
const READY_TIMEOUT = 180_000;
const waitForDom = (page, predicate, arg, options = {}) =>
  page.waitForFunction(predicate, arg, { ...options, polling: 100 });
const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.wasm': 'application/wasm',
  '.json': 'application/json',
  '.py': 'text/x-python; charset=utf-8',
  '.whl': 'application/zip',
};

const fixtures = [
  { name: 'greeting', defaultOutput: 'greeting: Hello, Ada!\n', experimentOutput: 'greeting: Hello, Ada! | Hello, Grace!\n' },
  { name: 'shapes', defaultOutput: 'shapes: Circle with area 12.57\n', experimentOutput: 'shapes: Rectangle with area 12.00\n' },
  { name: 'palette', defaultOutput: 'palette: yellow\n', experimentOutput: 'palette: warm\n' },
  { name: 'inventory', defaultOutput: 'inventory: 6.50 total\n', experimentOutput: 'inventory: apple, tea (total 24.50)\n' },
  { name: 'orbit', defaultOutput: 'orbit: apoapsis 7448100 m; period 5545 s\n', experimentOutput: 'orbit: LEO apoapsis 6771000 m; period 5545 s\n' },
];

let server;
let origin;
let browser;
let runner;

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
    response.writeHead(200, { 'content-type': TYPES[extname(file)] ?? 'application/octet-stream' });
    response.end(readFileSync(file));
  } catch {
    response.writeHead(404).end();
  }
}

function recordRunnerResult(record) {
  mkdirSync(evidence, { recursive: true });
  appendFileSync(join(evidence, 'runner-results.jsonl'), `${JSON.stringify({ at: new Date().toISOString(), ...record })}\n`);
}

async function openPage() {
  const context = await newPageContext(browser, { viewport: { width: 1280, height: 900 }, colorScheme: 'light' });
  const page = await context.newPage();
  const errors = [];
  const requestFailures = [];
  await page.addInitScript(() => {
    window.__runnerRafTicks = 0;
    window.__runnerWorkers = [];
    window.__compilerEvents = [];
    const workerIds = new WeakMap();
    const observedWorkers = new WeakSet();
    let nextWorkerId = 1;
    const NativeWorker = window.Worker;
    window.Worker = new Proxy(NativeWorker, {
      construct(target, args) {
        const worker = Reflect.construct(target, args);
        const id = nextWorkerId++;
        workerIds.set(worker, id);
        window.__runnerWorkers.push({ id, url: new URL(String(args[0]), location.href).pathname });
        return worker;
      },
    });
    const addEventListener = NativeWorker.prototype.addEventListener;
    NativeWorker.prototype.addEventListener = function (type, listener, options) {
      if (type === 'message' && !observedWorkers.has(this)) {
        observedWorkers.add(this);
        addEventListener.call(this, 'message', ({ data }) => {
          if (data?.type === 'progress') {
            window.__compilerEvents.push({ workerId: workerIds.get(this), type: data.type, phase: data.phase, text: data.text });
          } else if (data?.type === 'result') {
            window.__compilerEvents.push({ workerId: workerIds.get(this), type: data.type, moduleName: data.moduleName });
          } else if (data?.type === 'error') {
            window.__compilerEvents.push({ workerId: workerIds.get(this), type: data.type, message: data.message });
          }
        });
      }
      return addEventListener.call(this, type, listener, options);
    };
    const tick = () => {
      window.__runnerRafTicks += 1;
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(message.text());
  });
  page.on('requestfailed', (request) => requestFailures.push({ url: request.url(), error: request.failure()?.errorText }));
  await page.goto(`${origin}${ROUTE}`);
  try {
    await waitForDom(page, () => document.getElementById('status')?.dataset.state === 'ready', null, { timeout: READY_TIMEOUT });
    // Loading the page runs no Python; the visitor generates.
    await page.locator('#generate').click();
    await waitForDom(page, () => document.getElementById('stats')?.textContent !== '', null, { timeout: READY_TIMEOUT });
  } catch (error) {
    const state = await page.evaluate(() => ({
      status: document.getElementById('status')?.textContent,
      error: document.getElementById('message')?.textContent,
      retry: document.getElementById('retry')?.textContent,
      rafTicks: window.__runnerRafTicks,
    }));
    throw new Error(`playground did not become ready: ${JSON.stringify({ ...state, errors, requestFailures })}`, { cause: error });
  }
  return { context, page, errors, requestFailures };
}

async function selectExample(page, name) {
  const alreadyCurrent = await page.evaluate((selected) =>
    document.getElementById('example')?.value === selected
    && document.getElementById('source-module')?.value === selected
    && document.getElementById('status')?.dataset.state === 'ready'
    && document.getElementById('stale')?.hidden
    && document.getElementById('stats')?.textContent !== '', name);
  if (!alreadyCurrent) {
    const currentModule = await page.inputValue('#source-module');
    const currentSource = await page.inputValue('#source');
    const fixturePath = join(site, 'examples', `${currentModule}.py`);
    const pristine = existsSync(fixturePath) && currentSource === readFileSync(fixturePath, 'utf8');
    if (pristine) {
      await page.locator('#example').selectOption(name);
    } else {
      const dialogPromise = page.waitForEvent('dialog', { timeout: READY_TIMEOUT });
      const selection = page.locator('#example').selectOption(name);
      const dialog = await dialogPromise;
      recordRunnerResult({ kind: 'confirmation', message: dialog.message(), from: currentModule, to: name });
      assert.match(dialog.message(), /Replace your code with the .* example/);
      await dialog.accept();
      await selection;
    }
  }
  try {
    await waitForDom(page, (selected) => document.getElementById('example')?.value === selected
      && document.getElementById('source-module')?.value === selected
      && document.getElementById('status')?.dataset.state === 'ready'
      && document.getElementById('stale')?.hidden
      && document.getElementById('stats')?.textContent !== '', name, { timeout: READY_TIMEOUT });
  } catch (error) {
    const diagnostic = await page.evaluate(() => ({
      status: document.getElementById('status')?.textContent,
      state: document.getElementById('status')?.dataset.state,
      selected: document.getElementById('example')?.value,
      sourceModule: document.getElementById('source-module')?.value,
      source: document.getElementById('source')?.value.slice(0, 300),
      stale: document.getElementById('stale')?.hidden,
      message: document.getElementById('message')?.textContent,
      note: document.getElementById('note')?.textContent,
      code: document.getElementById('code-text')?.textContent.slice(0, 500),
      rafTicks: window.__runnerRafTicks,
    }));
    throw new Error(`example ${name} did not become current: ${JSON.stringify({ ...diagnostic, errors: runner.errors, requestFailures: runner.requestFailures })}`, { cause: error });
  }
  await page.locator('#view-crate').click();
  await waitForDom(page, () => [...document.querySelectorAll('#files [data-path]')].some((tab) => tab.dataset.path === 'src/bindings.rs'), null, { timeout: READY_TIMEOUT });
  await page.locator('#files [data-path="src/bindings.rs"]').click();
  await waitForDom(page, (selected) => document.getElementById('code-text')?.textContent.includes(`pub mod ${selected} {`), name, { timeout: READY_TIMEOUT });
}

async function compileAndRun(page, expectedOutput, { mustRestart = false } = {}) {
  await waitForDom(page, () => !document.getElementById('compile-run')?.disabled);
  await page.locator('#compile-run').click();
  await waitForDom(page, () => {
    const progress = document.getElementById('run-progress')?.textContent ?? '';
    return progress.startsWith('Program finished successfully.') || progress.startsWith('Compilation failed.')
      || progress === 'Program failed.' || progress === 'Execution failed.';
  }, null, { timeout: 600_000 });
  const progress = await page.locator('#run-progress').textContent();
  if (!progress.startsWith('Program finished successfully.')) {
    const failure = await page.evaluate(() => ({
      diagnostics: document.getElementById('compile-output')?.textContent,
      runError: document.getElementById('run-error')?.textContent,
      stderr: document.getElementById('run-stderr')?.textContent,
      stdout: document.getElementById('run-stdout')?.textContent,
    }));
    const details = { label: expectedOutput.trimEnd(), expectedOutput, progress, ...failure, errors: runner.errors, requestFailures: runner.requestFailures };
    recordRunnerResult({ kind: 'run-failure', ...details });
    assert.fail(`real compiler/runtime did not succeed: ${JSON.stringify(details)}`);
  }
  assert.equal(progress, mustRestart
    ? 'Program finished successfully. Restart Python before the next run.'
    : 'Program finished successfully.', `real compiler/runtime completed: ${progress}`);
  const stdout = await page.locator('#run-stdout').textContent();
  recordRunnerResult({ kind: 'run', expectedOutput, stdout, progress, errors: runner.errors, requestFailures: runner.requestFailures });
  assert.equal(stdout, expectedOutput);
  assert.equal(await page.locator('#run-error').isVisible(), false);
  return stdout;
}

async function openRustMain(page) {
  await page.locator('#show-example-call').click();
  await waitForDom(page, () => !document.getElementById('rust-editor-panel')?.hidden);
  return page.inputValue('#rust-source');
}

async function runToTerminal(page, label) {
  await waitForDom(page, () => !document.getElementById('compile-run')?.disabled);
  await page.locator('#compile-run').click();
  await waitForDom(page, () => {
    const progress = document.getElementById('run-progress')?.textContent ?? '';
    return progress.startsWith('Program finished successfully.') || progress.startsWith('Compilation failed.')
      || progress === 'Program failed.' || progress === 'Execution failed.';
  }, null, { timeout: 600_000 });
  const progress = await page.locator('#run-progress').textContent();
  recordRunnerResult({ kind: 'terminal', label, progress, diagnostics: await page.locator('#compile-output').textContent(), runError: await page.locator('#run-error').textContent(), stderr: await page.locator('#run-stderr').textContent(), stdout: await page.locator('#run-stdout').textContent() });
  return progress;
}

async function restartAtLimit(page, inputBefore, rustBefore) {
  if (await page.locator('#restart-python').isHidden()) return;
  await page.locator('#restart-python').click();
  await waitForDom(page, () => document.getElementById('status')?.dataset.state === 'ready', null, { timeout: READY_TIMEOUT });
  assert.equal(await page.inputValue('#source'), inputBefore, 'Python source survives the required worker restart');
  assert.equal(await page.inputValue('#rust-source'), rustBefore, 'Rust draft survives the required worker restart');
  await page.locator('#generate').click();
  await waitForDom(page, () => document.getElementById('status')?.dataset.state === 'ready'
    && document.getElementById('stale')?.hidden, null, { timeout: READY_TIMEOUT });
  await page.locator('#view-crate').click();
  await page.locator('#files [data-path="src/bindings.rs"]').click();
  await waitForDom(page, () => document.getElementById('code-text')?.textContent.includes('pub mod inventory {'), null, { timeout: READY_TIMEOUT });
}

// Switches the scheme as the header toggle does, and waits for the page to follow.
async function setTheme(page, scheme) {
  await page.evaluate((value) => window.demoSetTheme(value), scheme);
  await waitForDom(page, (value) => document.documentElement.dataset.theme === value, scheme);
}

async function captureRunnerViews(page) {
  mkdirSync(evidence, { recursive: true });
  await setTheme(page, 'light');
  await page.screenshot({ path: join(evidence, 'chromium-runner-desktop-light.png') });
  await setTheme(page, 'dark');
  await page.screenshot({ path: join(evidence, 'chromium-runner-desktop-dark.png') });
  await setTheme(page, 'light');
  await page.setViewportSize({ width: 320, height: 844 });
  await page.locator('#rust-editor-panel').scrollIntoViewIfNeeded();
  await page.evaluate(() => {
    const outputBottom = document.getElementById('stdout-section').getBoundingClientRect().bottom;
    if (outputBottom > innerHeight) scrollBy(0, outputBottom - innerHeight + 8);
  });
  const visible = await page.evaluate(() => {
    const editor = document.getElementById('rust-editor-panel').getBoundingClientRect();
    const output = document.getElementById('stdout-section').getBoundingClientRect();
    return { editorTop: editor.top, editorBottom: editor.bottom, outputTop: output.top, outputBottom: output.bottom, height: innerHeight };
  });
  assert.ok(visible.editorTop >= 0 && visible.outputBottom <= visible.height,
    `mobile capture contains the Rust editor and run stdout: ${JSON.stringify(visible)}`);
  await page.screenshot({ path: join(evidence, 'chromium-runner-mobile-320.png') });
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.evaluate(() => scrollTo(0, 0));
}

before(async () => {
  if (!enabled) return;
  const env = { ...process.env };
  delete env.DISPLAY;
  delete env.LD_PRELOAD;
  server = createServer(serve);
  await new Promise((done) => server.listen(0, '127.0.0.1', done));
  origin = `http://127.0.0.1:${server.address().port}`;
  browser = await chromium.launch({ headless: true, env, executablePath: process.env.PLAYGROUND_BROWSER || undefined });
});

after(async () => {
  await runner?.context.close();
  await browser?.close();
  server?.close();
});

describe('real browser Rust runner', () => {
  const skip = !enabled && 'set PLAYGROUND_REQUIRE_COMPILER=1 to require compiler qualification';
  const catalogSkip = skip || (errorOnly && 'error smoke runs only the PyResult error and recovery case');
  const smokeSkip = skip || (smokeOnly && 'smoke mode selects only the first real compile');

  it(smokeOnly
    ? 'smoke-compiles the Greeting default starter against generated bindings'
    : 'compiles and executes all ten default and experiment starters against generated bindings', {
    timeout: 3_600_000,
    skip: catalogSkip,
  }, async () => {
    const configPath = join(site, 'playground.json');
    assert.ok(existsSync(configPath), `built site is missing: ${site}`);
    assert.ok(existsSync(join(site, 'compiler.js')), `built site is missing compiler.js: ${site}`);
    assert.ok(existsSync(join(site, 'compiler-worker.js')), `built site is missing compiler-worker.js: ${site}`);
    const config = JSON.parse(readFileSync(configPath, 'utf8'));
    assert.equal(typeof config.compiler, 'string', 'built site config names the browser compiler manifest');
    const manifestPath = new URL(config.compiler, 'http://127.0.0.1/').pathname.slice(1);
    assert.ok(existsSync(join(site, manifestPath)), `built compiler manifest is missing: ${manifestPath}`);
    runner = await openPage();
    const { page } = runner;
    const cases = smokeOnly ? fixtures.slice(0, 1) : fixtures;
    for (let index = 0; index < cases.length; index += 1) {
      const fixture = cases[index];
      await selectExample(page, fixture.name);
      await compileAndRun(page, fixture.defaultOutput);
      await openRustMain(page);
      if (index === 0) await captureRunnerViews(page);
      if (smokeOnly) continue;
      await page.locator('#example-experiment').click();
      const experimentItems = { greeting: 'greet_many', shapes: 'Rectangle', palette: 'is_warm', inventory: 'affordable', orbit: 'low_earth_orbit' };
      await waitForDom(page, () => document.getElementById('example-state')?.textContent.startsWith('Experiment applied')
        && document.getElementById('status')?.dataset.state === 'ready'
        && document.getElementById('stale')?.hidden, null, { timeout: READY_TIMEOUT });
      await page.locator('#view-crate').click();
      await waitForDom(page, () => [...document.querySelectorAll('#files [data-path]')].some((tab) => tab.dataset.path === 'src/bindings.rs'), null, { timeout: READY_TIMEOUT });
      await page.locator('#files [data-path="src/bindings.rs"]').click();
      await waitForDom(page, (item) => document.getElementById('code-text')?.textContent.includes(item)
          && document.getElementById('status')?.dataset.state === 'ready'
          && document.getElementById('stale')?.hidden, experimentItems[fixture.name], { timeout: READY_TIMEOUT });
      await compileAndRun(page, fixture.experimentOutput, { mustRestart: index === 3 });
      if (index === 3) {
        // The eight-load budget is reached here. Restart explicitly before the
        // next module load, then regenerate the same live bindings.
        const currentSource = await page.inputValue('#source');
        const currentRust = await page.inputValue('#rust-source');
        await restartAtLimit(page, currentSource, currentRust);
      }
    }
    assert.deepEqual(runner.errors, [], 'browser had no page or console errors');
    console.log(`runner screenshots: ${evidence}`);
    console.log(`runner request failures: ${JSON.stringify(runner.requestFailures)}`);
  });

  it('compiles edited main output and a plain unit-returning Rust main', { timeout: 1_800_000, skip: smokeSkip || (errorOnly && 'error smoke runs only the PyResult error and recovery case') }, async () => {
    assert.ok(runner, 'catalog runner test opened the real page first');
    const { page } = runner;
    await selectExample(page, 'greeting');
    const starter = await openRustMain(page);
    const edited = starter.replace('println!("greeting: {greeting}");', 'println!("edited-run: {greeting}");');
    assert.notEqual(edited, starter, 'the greeting starter contains the expected binding-backed output line');
    await page.locator('#rust-source').fill(edited);
    await compileAndRun(page, 'edited-run: Hello, Ada!\n');

    const plainMain = 'fn main() {\n    println!("plain-main");\n    println!("second-line");\n}\n';
    await page.locator('#rust-source').fill(plainMain);
    await compileAndRun(page, 'plain-main\nsecond-line\n');
    assert.deepEqual(runner.errors, [], 'browser had no page or console errors');
  });

  it('shows invalid Rust diagnostics and clears prior executable output', { timeout: 900_000, skip: smokeSkip || (errorOnly && 'error smoke runs only the PyResult error and recovery case') }, async () => {
    assert.ok(runner, 'catalog runner test opened the real page first');
    const { page } = runner;
    assert.equal(await page.locator('#stdout-section').isVisible(), true, 'a previous successful run produced visible output');
    const plainMain = await page.inputValue('#rust-source');
    const invalid = `${plainMain}\nthis is not valid Rust;\n`;
    await page.locator('#rust-source').fill(invalid);
    const compileFailure = await runToTerminal(page, 'invalid Rust diagnostics');
    assert.match(compileFailure, /^Compilation failed\./);
    assert.equal(await page.locator('#compile-output-section').isVisible(), true, 'compiler diagnostics are visible');
    assert.match(await page.locator('#compile-output').textContent(), /error/i);
    assert.equal(await page.locator('#stdout-section').isVisible(), false, 'failed compilation cannot expose earlier stdout');
    assert.equal(await page.locator('#run-stdout').textContent(), '', 'failed compilation cannot retain earlier output');
    assert.equal(await page.locator('#run-error').isVisible(), false, 'compile errors stay in diagnostics');
    assert.deepEqual(runner.errors, [], 'browser had no page or console errors');
  });

  it('recovers after PyResult error and Rust panic, then executes again', { timeout: 1_800_000, skip: smokeSkip }, async () => {
    if (!runner) runner = await openPage();
    const { page } = runner;
    await selectExample(page, 'greeting');
    await openRustMain(page);
    if (await page.locator('#rust-reset').isVisible()) {
      page.once('dialog', (dialog) => dialog.accept());
      await page.locator('#rust-reset').click();
      await waitForDom(page, () => document.getElementById('rust-reset')?.hidden);
      await waitForDom(page, () => document.getElementById('rust-source')?.value.includes('println!("greeting: {greeting}");'));
    }
    const starter = await page.inputValue('#rust-source');
    const edited = starter.replace('println!("greeting: {greeting}");', 'println!("edited-run: {greeting}");');
    assert.notEqual(edited, starter);
    const resultError = edited.replace(
      'println!("edited-run: {greeting}");',
      'return Err(pyo3::exceptions::PyValueError::new_err("intentional browser runner Result error"));',
    );
    assert.notEqual(resultError, edited);
    await page.locator('#rust-source').fill(resultError);
    const errorOutcome = await runToTerminal(page, 'returned PyResult error');
    assert.equal(errorOutcome, 'Program failed.');
    assert.equal(await page.locator('#run-error').textContent(), 'RuntimeError: Rust main returned a failure exit code');
    assert.match(await page.locator('#run-stderr').textContent(), /intentional browser runner Result error/);
    assert.equal(await page.locator('#run-stdout').textContent(), '', 'a returned Rust error produces no stale stdout');
    await waitForDom(page, () => document.getElementById('status')?.dataset.state === 'ready', null, { timeout: READY_TIMEOUT });
    assert.equal(await page.locator('#restart-python').isHidden(), true, 'a returned Rust error does not require a Python restart');

    const panicking = edited.replace('println!("edited-run: {greeting}");', 'panic!("intentional browser runner panic");');
    assert.notEqual(panicking, edited);
    await page.locator('#rust-source').fill(panicking);
    const panicOutcome = await runToTerminal(page, 'caught Rust panic');
    assert.equal(panicOutcome, 'Program failed.');
    assert.match(await page.locator('#run-error').textContent(), /intentional browser runner panic|main panicked/i);
    await waitForDom(page, () => document.getElementById('status')?.dataset.state === 'ready', null, { timeout: READY_TIMEOUT });
    assert.equal(await page.locator('#restart-python').isHidden(), true, 'a caught Rust panic does not require a Python restart');
    await page.locator('#rust-source').fill(edited);
    await compileAndRun(page, 'edited-run: Hello, Ada!\n');
    assert.deepEqual(runner.errors, [], 'browser had no page or console errors');
  });

  it('reuses cached compiled Rust with fresh module state and current source', {
    timeout: 1_800_000,
    skip: smokeSkip || (errorOnly && 'error smoke runs only the PyResult error and recovery case'),
  }, async () => {
    await runner?.context.close();
    runner = await openPage();
    const { page } = runner;
    await selectExample(page, 'greeting');
    await openRustMain(page);
    const counterMain = [
      'use std::sync::atomic::{AtomicUsize, Ordering};',
      'static RUNS: AtomicUsize = AtomicUsize::new(0);',
      'fn main() { println!("fresh counter: {}", RUNS.fetch_add(1, Ordering::SeqCst) + 1); }',
    ].join('\n');
    await page.locator('#rust-source').fill(counterMain);
    const eventIndex = await page.evaluate(() => window.__compilerEvents.length);
    await compileAndRun(page, 'fresh counter: 1\n');
    const firstEvents = await page.evaluate((index) => window.__compilerEvents.slice(index), eventIndex);
    assert.ok(firstEvents.some((event) => event.phase === 'compiling'),
      `first run compiles the Rust source: ${JSON.stringify(firstEvents)}`);
    assert.ok(firstEvents.some((event) => event.phase === 'linking'),
      `first run links the Python extension: ${JSON.stringify(firstEvents)}`);
    const firstResult = firstEvents.find((event) => event.type === 'result');
    assert.ok(firstResult?.moduleName, `compiler returned its Python extension name: ${JSON.stringify(firstEvents)}`);

    const repeatIndex = await page.evaluate(() => window.__compilerEvents.length);
    const pythonWorkersBefore = await page.evaluate(() => window.__runnerWorkers.filter((worker) => worker.url.endsWith('/worker.js')).length);
    await compileAndRun(page, 'fresh counter: 1\n');
    const repeatEvents = await page.evaluate((index) => window.__compilerEvents.slice(index), repeatIndex);
    assert.ok(repeatEvents.some((event) => event.phase === 'cached' && event.text === 'Reusing the compiled Rust program…'),
      `unchanged source reports the compiled cache hit: ${JSON.stringify(repeatEvents)}`);
    assert.deepEqual(repeatEvents.filter((event) => event.phase).map((event) => event.phase), ['cached'],
      `cache hit skips compiler boot, chunks, compilation, and linking: ${JSON.stringify(repeatEvents)}`);
    assert.equal(repeatEvents.find((event) => event.type === 'result')?.moduleName, firstResult.moduleName,
      'cache hit returns the same compiled extension identity');
    assert.equal(await page.evaluate(() => window.__runnerWorkers.filter((worker) => worker.url.endsWith('/worker.js')).length),
      pythonWorkersBefore, 'a cache hit keeps the same Python worker alive');
    assert.equal(await page.locator('#status').getAttribute('data-state'), 'ready');
    assert.equal(await page.locator('#restart-python').isHidden(), true, 'cache reuse needs no Python restart');

    const changedMain = counterMain.replace('fresh counter:', 'changed counter:');
    await page.locator('#rust-source').fill(changedMain);
    const changedIndex = await page.evaluate(() => window.__compilerEvents.length);
    await compileAndRun(page, 'changed counter: 1\n');
    const changedEvents = await page.evaluate((index) => window.__compilerEvents.slice(index), changedIndex);
    assert.ok(changedEvents.some((event) => event.phase === 'compiling'),
      `changed main misses the compiled cache: ${JSON.stringify(changedEvents)}`);
    const assertWarmCompile = (events, label) => {
      assert.ok(events.some((event) => event.text === 'Resuming Linux compiler…'),
        `${label} resumes the warm compiler: ${JSON.stringify(events)}`);
      assert.ok(!events.some((event) => event.text === 'Starting Linux compiler…'),
        `${label} does not cold-boot Linux: ${JSON.stringify(events)}`);
      assert.ok(!events.some((event) => event.phase === 'downloading'),
        `${label} does not download compiler/runtime chunks: ${JSON.stringify(events)}`);
      assert.ok(!events.some((event) => /(?:runtime part|Unpacking|Loading .*support|Loading Linux compiler assets|Loading browser linker)/i.test(event.text ?? '')),
        `${label} does not unpack runtime or reload compiler support: ${JSON.stringify(events)}`);
    };
    assertWarmCompile(changedEvents, 'changed main');

    await page.locator('#rust-source').fill(`${changedMain}\nthis is not valid Rust;\n`);
    const failure = await runToTerminal(page, 'failed changed source after cache hit');
    assert.match(failure, /^Compilation failed\./);
    assert.equal(await page.locator('#run-stdout').textContent(), '', 'failed source cannot execute prior cached bytes');
    assert.equal(await page.locator('#restart-python').isHidden(), true, 'compiler failure preserves Python');

    const recoveredMain = changedMain.replace('changed counter:', 'recovered counter:');
    await page.locator('#rust-source').fill(recoveredMain);
    const recoveryIndex = await page.evaluate(() => window.__compilerEvents.length);
    const recoveryStdout = await compileAndRun(page, 'recovered counter: 1\n');
    assert.equal(recoveryStdout, 'recovered counter: 1\n');
    const recoveryEvents = await page.evaluate((index) => window.__compilerEvents.slice(index), recoveryIndex);
    assert.ok(recoveryEvents.some((event) => event.phase === 'compiling'),
      `valid source after failure is compiled: ${JSON.stringify(recoveryEvents)}`);
    assertWarmCompile(recoveryEvents, 'recovery compile');
    assert.deepEqual(runner.errors, [], 'browser had no page or console errors');
  });
});

import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

const source = await readFile(new URL('../site/compiler.js', import.meta.url), 'utf8');

function loadClient() {
  const workers = [];
  const timers = new Map();
  let nextTimer = 1;
  class MockWorker {
    constructor(url, options) {
      this.url = url;
      this.options = options;
      this.listeners = new Map();
      this.terminated = false;
      this.messages = [];
      workers.push(this);
    }
    addEventListener(type, listener) {
      const list = this.listeners.get(type) ?? new Set();
      list.add(listener);
      this.listeners.set(type, list);
    }
    removeEventListener(type, listener) { this.listeners.get(type)?.delete(listener); }
    postMessage(message) { this.messages.push(message); }
    terminate() { this.terminated = true; }
    emit(type, data) {
      for (const listener of this.listeners.get(type) ?? []) listener({ data });
    }
  }
  const context = {
    ArrayBuffer,
    TextEncoder,
    URL,
    Worker: MockWorker,
    setTimeout(callback, delay) {
      const id = nextTimer++;
      timers.set(id, { callback, delay, cleared: false });
      return id;
    },
    clearTimeout(id) {
      const timer = timers.get(id);
      if (timer) timer.cleared = true;
    },
  };
  const executable = source.replaceAll('export class ', 'class ').replaceAll('import.meta.url', "'https://playground.example/site/compiler.js'");
  vm.runInNewContext(`${executable}\nglobalThis.api = { BrowserCompiler, BrowserCompilerError };`, context);
  const { BrowserCompiler, BrowserCompilerError } = context.api;
  return {
    api: new BrowserCompiler('compiler/manifest.json'),
    BrowserCompilerError,
    workers,
    timers,
    runTimer(id) { timers.get(id)?.callback(); },
    timerIds() { return [...timers.keys()]; },
    idleTimerId() { return [...timers].findLast(([, timer]) => timer.delay === 300_000)?.[0]; },
  };
}

const files = { 'src/main.rs': 'fn main() {}' };

function complete(worker, type = 'result', extra = {}) {
  const { id } = worker.messages.at(-1);
  worker.emit('message', {
    type,
    id,
    wasm: new ArrayBuffer(0),
    moduleName: 'playground',
    ...extra,
  });
}

test('reuses a completed worker before the five-minute idle deadline', async () => {
  const harness = loadClient();
  const first = harness.api.compile(files);
  const worker = harness.workers[0];
  complete(worker);
  await first;
  const idleId = harness.idleTimerId();
  assert.equal(harness.timers.get(idleId).delay, 300_000);

  const second = harness.api.compile(files);
  assert.equal(harness.workers.length, 1);
  assert.equal(harness.timers.get(idleId).cleared, true);
  complete(worker);
  await second;
  assert.equal(harness.workers.length, 1);
  harness.api.dispose();
});

test('terminates the retained worker at exact idle expiry', async () => {
  const harness = loadClient();
  const pending = harness.api.compile(files);
  const worker = harness.workers[0];
  complete(worker);
  await pending;
  const idleId = harness.idleTimerId();

  harness.runTimer(idleId);

  assert.equal(worker.terminated, true);
  assert.equal(harness.api.worker, null);
});

test('new compile replaces the deadline and stale callbacks cannot stop its worker', async () => {
  const harness = loadClient();
  const first = harness.api.compile(files);
  const originalWorker = harness.workers[0];
  complete(originalWorker);
  await first;
  const staleId = harness.idleTimerId();

  const second = harness.api.compile(files);
  assert.equal(harness.workers.length, 1);
  harness.runTimer(staleId);
  assert.equal(originalWorker.terminated, false);
  assert.equal(harness.api.active.worker, originalWorker);
  complete(originalWorker);
  await second;
  const currentId = harness.idleTimerId();
  assert.notEqual(currentId, staleId);

  harness.runTimer(staleId);
  assert.equal(originalWorker.terminated, false);
  harness.runTimer(currentId);
  assert.equal(originalWorker.terminated, true);

  const third = harness.api.compile(files);
  const replacementWorker = harness.workers[1];
  harness.runTimer(staleId);
  assert.equal(replacementWorker.terminated, false);
  assert.equal(harness.api.active.worker, replacementWorker);
  complete(replacementWorker);
  await third;
  harness.api.dispose();
});

test('cancel, disposal, and fatal timeout clear idle expiry', async () => {
  const cancelled = loadClient();
  const completed = cancelled.api.compile(files);
  const worker = cancelled.workers[0];
  complete(worker);
  await completed;
  const idleId = cancelled.idleTimerId();
  cancelled.api.cancel();
  assert.equal(cancelled.timers.get(idleId).cleared, true);
  assert.equal(worker.terminated, true);

  const disposed = loadClient();
  const done = disposed.api.compile(files);
  const disposedWorker = disposed.workers[0];
  complete(disposedWorker);
  await done;
  const disposeTimer = disposed.idleTimerId();
  disposed.api.dispose();
  assert.equal(disposed.timers.get(disposeTimer).cleared, true);
  assert.equal(disposedWorker.terminated, true);

  const timedOut = loadClient();
  const timeoutJob = timedOut.api.compile(files);
  const timeoutWorker = timedOut.workers[0];
  const timeoutId = timedOut.timerIds()[0];
  timedOut.runTimer(timeoutId);
  await assert.rejects(timeoutJob, /timed out/);
  assert.equal(timeoutWorker.terminated, true);
  assert.equal(timedOut.timerIds().some((id) => !timedOut.timers.get(id).cleared && timedOut.timers.get(id).delay === 300_000), false);
});

test('nonfatal Rust errors retain the worker and start idle expiry', async () => {
  const harness = loadClient();
  const pending = harness.api.compile(files);
  const worker = harness.workers[0];
  complete(worker, 'error', { message: 'Rust compilation failed', fatal: false });
  await assert.rejects(pending, /Rust compilation failed/);
  const idleId = harness.idleTimerId();
  assert.equal(harness.timers.get(idleId).delay, 300_000);
  assert.equal(worker.terminated, false);
  harness.api.dispose();
});

test('invalid input leaves the idle worker intact and busy compiles stay rejected', async () => {
  const harness = loadClient();
  const first = harness.api.compile(files);
  const worker = harness.workers[0];
  await assert.rejects(harness.api.compile({}), /already running/);
  assert.equal(harness.api.active.worker, worker);
  complete(worker);
  await first;
  const idleId = harness.idleTimerId();

  await assert.rejects(harness.api.compile({ 'src/main.rs': 42 }), /no src\/main\.rs/);
  assert.equal(harness.timers.get(idleId).cleared, false);
  assert.equal(worker.terminated, false);
  harness.api.dispose();
});

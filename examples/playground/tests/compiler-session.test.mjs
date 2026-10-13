import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';
import { webcrypto } from 'node:crypto';

const source = await readFile(new URL('../site/compiler-worker.js', import.meta.url), 'utf8');
const manifestUrl = 'https://playground.example/compiler/manifest.json';

function createHarness({ outputBytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]) } = {}) {
  const messages = [];
  const counts = { setup: 0, compile: 0, link: 0 };
  let compileFailure = false;
  const context = {
    Blob,
    DecompressionStream,
    ReadableStream,
    Response,
    TextDecoder,
    TextEncoder,
    URL,
    crypto: webcrypto,
    fetch: async () => { throw new Error('unexpected asset fetch'); },
    performance,
    postMessage: (message, transfer = []) => messages.push(structuredClone(message, { transfer })),
    self: { addEventListener() {}, location: { origin: 'https://playground.example' } },
    setTimeout,
    clearTimeout,
  };
  vm.runInNewContext(`${source}\nglobalThis.__test = {
    setBackends(backends) {
      if (backends.getManifest) getManifest = backends.getManifest;
      if (backends.startEmulator) startEmulator = backends.startEmulator;
      if (backends.pauseEmulator) pauseEmulator = backends.pauseEmulator;
      if (backends.guestCompile) guestCompile = backends.guestCompile;
      if (backends.linkArchive) linkArchive = backends.linkArchive;
    },
    async run(request) {
      job = { id: request.id, readyMarker: '~% ' };
      try { await compile(request); } finally { job = null; }
    },
  };`, context, { filename: 'compiler-worker.js' });
  context.__test.setBackends({
    getManifest: async () => ({ value: {}, base: new URL(manifestUrl) }),
    startEmulator: async () => { counts.setup++; },
    pauseEmulator: async () => {},
    guestCompile: async (files, _manifest, _base, _id, moduleName) => {
      counts.compile++;
      return compileFailure
        ? { ok: false, diagnostics: 'deliberate compiler error' }
        : { ok: true, archive: new Uint8Array([1, 2, 3]), diagnostics: `built ${moduleName}` };
    },
    linkArchive: async () => {
      counts.link++;
      return outputBytes.slice();
    },
  });
  return {
    messages,
    counts,
    setOutputBytes(bytes) { outputBytes = bytes; },
    setCompileFailure(value) { compileFailure = value; },
    async run(id, files, url = manifestUrl) {
      const start = messages.length;
      await context.__test.run({ type: 'compile', id, files, manifestUrl: url });
      return messages.slice(start);
    },
  };
}

function createGuestCleanupHarness({ failShimWrite = false, failCleanup = false } = {}) {
  const messages = [];
  const guestFiles = new Set();
  const guestDirectories = new Set();
  const commandFiles = [];
  const counters = { pause: 0 };
  let shimWriteFailed = false;
  const emulator = {
    async create_file(path) {
      if (failShimWrite && !shimWriteFailed && path.endsWith('-shim.rs')) {
        shimWriteFailed = true;
        throw new Error('simulated partial guest write');
      }
      guestFiles.add(path);
    },
    async read_file() { throw new Error('unexpected guest archive read'); },
  };
  const context = {
    Blob,
    DecompressionStream,
    ReadableStream,
    Response,
    TextDecoder,
    TextEncoder,
    URL,
    crypto: webcrypto,
    fetch: async () => { throw new Error('unexpected asset fetch'); },
    performance,
    postMessage: (message) => messages.push(structuredClone(message)),
    self: { addEventListener() {}, location: { origin: 'https://playground.example' } },
    setTimeout,
    clearTimeout,
  };
  vm.runInNewContext(`${source}\nglobalThis.__test = {
    setDependencies({ sourceArchive: archive, runCommand: command }) {
      sourceArchive = archive;
      runCommand = command;
    },
    setEmulator(value) { emulator = value; emulatorReady = true; emulatorRunning = true; },
    setBackends(backends) {
      if (backends.getManifest) getManifest = backends.getManifest;
      if (backends.startEmulator) startEmulator = backends.startEmulator;
      if (backends.pauseEmulator) pauseEmulator = backends.pauseEmulator;
    },
    async guest(files, manifest, base, id, moduleName) {
      return guestCompile(files, manifest, base, id, moduleName);
    },
    async run(request) {
      job = { id: request.id, readyMarker: '~% ' };
      try { await compile(request); } finally { job = null; }
    },
  };`, context, { filename: 'compiler-worker.js' });
  context.__test.setEmulator(emulator);
  context.__test.setDependencies({
    sourceArchive: async () => new Uint8Array([1, 2, 3]),
    runCommand: async (script, fileName, _timeout, protocolMarkers = []) => {
      commandFiles.push(fileName);
      await emulator.create_file(`/${fileName}`);
      const moduleName = fileName.replace(/-(?:compile|cleanup)\.sh$/, '');
      if (fileName.endsWith('-compile.sh')) {
        guestDirectories.add(`/tmp/jobs/${moduleName}`);
        guestFiles.add(`/tmp/jobs/${moduleName}/src/main.rs`);
        guestFiles.add(`/${moduleName}.a`);
        return { exitCode: 1, output: 'Rust compilation failed' };
      }
      if (failCleanup) return { exitCode: 1, output: 'cleanup command failed' };
      guestFiles.clear();
      guestDirectories.clear();
      return { exitCode: 0, output: protocolMarkers[0] ?? '' };
    },
  });
  return {
    messages,
    guestFiles,
    guestDirectories,
    commandFiles,
    counters,
    hooks: context.__test,
    setBackends(backends) {
      context.__test.setBackends({
        getManifest: async () => ({ value: { dependencies: { pyo3_rlib: 'libpyo3-test.rlib' } }, base: new URL(manifestUrl) }),
        startEmulator: async () => {},
        pauseEmulator: async () => { counters.pause++; },
        ...backends,
      });
    },
  };
}

const crate = {
  'src/main.rs': 'fn main() {}\n',
  'Cargo.toml': '[package]\nname="sample"\n',
  'README.md': 'notes\n',
};

function resultOf(messages) {
  return messages.find((message) => message.type === 'result');
}

function errorOf(messages) {
  return messages.find((message) => message.type === 'error');
}

test('exact complete crate maps reuse one successful result independent of key order', async () => {
  const harness = createHarness();
  const first = await harness.run(1, crate);
  const reordered = await harness.run(2, {
    'README.md': crate['README.md'],
    'src/main.rs': crate['src/main.rs'],
    'Cargo.toml': crate['Cargo.toml'],
  });

  assert.ok(resultOf(first));
  assert.ok(resultOf(reordered));
  assert.deepEqual(harness.counts, { setup: 1, compile: 1, link: 1 });
  assert.ok(reordered.some((message) => message.type === 'progress' && message.phase === 'cached'
    && message.text === 'Reusing the compiled Rust program…'));
  assert.equal(reordered.some((message) => message.phase === 'downloading'), false);

  await harness.run(3, { ...crate, 'README.md': 'changed non-Rust input\n' });
  assert.deepEqual(harness.counts, { setup: 2, compile: 2, link: 2 });
});

test('invalid crate inputs fail before cache lookup, guest setup, or compilation', async () => {
  for (const [id, files, expected] of [
    [1, { 'src/main.rs': '', '../escape.rs': 'bad' }, /Invalid crate file/],
    [2, { 'Cargo.toml': '' }, /has no src\/main.rs/],
    [3, { 'src/main.rs': 'x'.repeat(16 * 1024 * 1024 + 1) }, /exceeds .* UTF-8 bytes/],
  ]) {
    const harness = createHarness();
    const messages = await harness.run(id, files);
    assert.match(errorOf(messages)?.message ?? '', expected);
    assert.deepEqual(harness.counts, { setup: 0, compile: 0, link: 0 });
  }
});

test('empty main source remains a valid empty source', async () => {
  const harness = createHarness();
  const messages = await harness.run(1, { 'src/main.rs': '' });

  assert.ok(resultOf(messages));
  assert.equal(errorOf(messages), undefined);
  assert.deepEqual(harness.counts, { setup: 1, compile: 1, link: 1 });
});

test('invalid changed inputs cannot fall through to a prior cache entry', async () => {
  const harness = createHarness();
  await harness.run(1, crate);
  const invalid = await harness.run(2, { ...crate, '../Cargo.toml': 'bad' });

  assert.equal(resultOf(invalid), undefined);
  assert.match(errorOf(invalid)?.message ?? '', /Invalid crate file/);
  assert.deepEqual(harness.counts, { setup: 1, compile: 1, link: 1 });
});

test('compiler failure never returns the earlier successful artifact', async () => {
  const harness = createHarness();
  await harness.run(1, crate);
  harness.setCompileFailure(true);
  const failed = await harness.run(2, { ...crate, 'src/main.rs': 'fn main() { panic!() }' });

  assert.equal(resultOf(failed), undefined);
  assert.equal(errorOf(failed)?.message, 'Rust compilation failed');
  assert.equal(errorOf(failed)?.fatal, false);
  assert.deepEqual(harness.counts, { setup: 2, compile: 2, link: 1 });
});

test('transferred result ownership cannot detach or mutate the cached module', async () => {
  const harness = createHarness();
  const first = resultOf(await harness.run(1, crate));
  assert.ok(first);
  const originalName = first.moduleName;
  const originalBytes = new Uint8Array(first.wasm).slice();
  new Uint8Array(first.wasm).fill(255);

  const reusedMessages = await harness.run(2, crate);
  const reused = resultOf(reusedMessages);
  assert.ok(reused);
  assert.equal(reused.moduleName, originalName);
  assert.deepEqual(new Uint8Array(reused.wasm), originalBytes);
  assert.notEqual(reused.wasm, first.wasm);
  assert.ok(reusedMessages.some((message) => message.type === 'progress' && message.phase === 'cached'));
  assert.deepEqual(harness.counts, { setup: 1, compile: 1, link: 1 });
});

test('oversized linked modules evict the previous entry and are not retained', async () => {
  const harness = createHarness();
  await harness.run(1, crate);
  harness.setOutputBytes(new Uint8Array(16 * 1024 * 1024));
  const changedCrate = { ...crate, 'src/main.rs': 'fn main() { 2; }\n' };
  await harness.run(2, changedCrate);
  const exactFit = await harness.run(3, changedCrate);
  assert.ok(resultOf(exactFit));
  assert.ok(exactFit.some((message) => message.type === 'progress' && message.phase === 'cached'));
  assert.deepEqual(harness.counts, { setup: 2, compile: 2, link: 2 });

  harness.setOutputBytes(new Uint8Array(16 * 1024 * 1024 + 1));
  const oversizedCrate = { ...crate, 'src/main.rs': 'fn main() { 3; }\n' };
  const oversized = await harness.run(4, oversizedCrate);
  const second = await harness.run(5, oversizedCrate);

  assert.ok(resultOf(oversized));
  assert.ok(resultOf(second));
  assert.equal(second.some((message) => message.type === 'progress' && message.phase === 'cached'), false);
  assert.deepEqual(harness.counts, { setup: 4, compile: 4, link: 4 });
});

test('worker stays bound to the first manifest URL', async () => {
  const harness = createHarness();
  await harness.run(1, crate);
  const changedManifest = await harness.run(2, crate, 'https://playground.example/other/manifest.json');

  assert.equal(resultOf(changedManifest), undefined);
  assert.match(errorOf(changedManifest)?.message ?? '', /bound to a different manifest/);
  assert.equal(errorOf(changedManifest)?.fatal, true);
  assert.deepEqual(harness.counts, { setup: 1, compile: 1, link: 1 });
});

test('ordinary Rust failure still removes per-job guest files and directory', async () => {
  const harness = createGuestCleanupHarness();
  const built = await harness.hooks.guest(crate, {
    dependencies: { pyo3_rlib: 'libpyo3-test.rlib' },
  }, new URL(manifestUrl), 1, 'pyo3_bindgen_run_test_1');

  assert.equal(built.ok, false);
  assert.match(built.diagnostics, /Rust compilation failed/);
  assert.deepEqual(harness.commandFiles, [
    'pyo3_bindgen_run_test_1-compile.sh',
    'pyo3_bindgen_run_test_1-cleanup.sh',
  ]);
  assert.deepEqual([...harness.guestFiles], []);
  assert.deepEqual([...harness.guestDirectories], []);
});

test('partial source or shim write failure still invokes guest cleanup', async () => {
  const harness = createGuestCleanupHarness({ failShimWrite: true });

  await assert.rejects(harness.hooks.guest(crate, {
    dependencies: { pyo3_rlib: 'libpyo3-test.rlib' },
  }, new URL(manifestUrl), 1, 'pyo3_bindgen_run_test_2'), /simulated partial guest write/);

  assert.deepEqual(harness.commandFiles, ['pyo3_bindgen_run_test_2-cleanup.sh']);
  assert.deepEqual([...harness.guestFiles], []);
  assert.deepEqual([...harness.guestDirectories], []);
});

test('unverified guest cleanup makes outer compilation fatal without a stale result', async () => {
  const harness = createGuestCleanupHarness({ failCleanup: true });
  harness.setBackends();
  await harness.hooks.run({ id: 1, files: crate, manifestUrl });

  const error = errorOf(harness.messages);
  assert.equal(resultOf(harness.messages), undefined);
  assert.equal(error?.fatal, true);
  assert.match(error?.message ?? '', /Could not verify guest compiler job cleanup/);
  assert.equal(harness.counters.pause, 1);
  assert.equal(harness.commandFiles.length, 2);
  assert.match(harness.commandFiles[0], /-compile\.sh$/);
  assert.match(harness.commandFiles[1], /-cleanup\.sh$/);
});

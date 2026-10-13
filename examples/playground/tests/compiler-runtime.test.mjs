import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';
import { gzipSync } from 'node:zlib';
import { webcrypto } from 'node:crypto';

const workerSource = await readFile(new URL('../site/compiler-worker.js', import.meta.url), 'utf8');
const base = new URL('https://playground.example/compiler/manifest.json');

function loadWorker(fetchAsset, { failReaderCancel = false } = {}) {
  const messages = [];
  const runtimeReadableStream = failReaderCancel
    ? class extends ReadableStream {
      pipeThrough(...args) {
        const output = super.pipeThrough(...args);
        const getReader = output.getReader.bind(output);
        output.getReader = (...readerArgs) => {
          const reader = getReader(...readerArgs);
          const cancel = reader.cancel.bind(reader);
          reader.cancel = async (reason) => {
            await cancel(reason);
            throw new Error('reader cancellation failed');
          };
          return reader;
        };
        return output;
      }
    }
    : ReadableStream;
  const context = {
    Blob,
    DecompressionStream,
    ReadableStream: runtimeReadableStream,
    Response,
    TextDecoder,
    URL,
    crypto: webcrypto,
    fetch: fetchAsset,
    performance,
    postMessage: (message) => messages.push(message),
    self: { addEventListener() {}, location: { origin: base.origin } },
    setTimeout,
    clearTimeout,
  };
  vm.runInNewContext(`${workerSource}\nglobalThis.__runtimeTest = {
    stageRuntimeTar,
    setEmulator(value) { emulator = value; },
    getEmulator() { return emulator; },
  };`, context, { filename: 'compiler-worker.js' });
  return { api: context.__runtimeTest, messages };
}

function descriptors(parts, { hashes = parts.map(sha256) } = {}) {
  return parts.map((bytes, index) => ({
    path: `assets/runtime-${index}.gz`,
    bytes: bytes.byteLength,
    sha256: hashes[index],
  }));
}

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

function assetFetcher(parts) {
  const requested = [];
  return {
    requested,
    fetch: async (input) => {
      const url = new URL(input);
      const index = Number(url.pathname.match(/runtime-(\d+)\.gz$/)?.[1]);
      requested.push(index);
      return new Response(parts[index]);
    },
  };
}

function guest({ failWrite = false, failDestroy = false } = {}) {
  const files = [];
  let destroyed = 0;
  return {
    files,
    get destroyed() { return destroyed; },
    async create_file(path, bytes) {
      if (failWrite) throw new Error('guest write failed');
      files.push([path, Buffer.from(bytes)]);
    },
    async destroy() {
      destroyed++;
      if (failDestroy) throw new Error('guest cleanup failed');
    },
  };
}

function inflated(files) {
  return Buffer.concat(files.map(([, bytes]) => bytes));
}

test('hash-verified compressed chunks inflate in order into bounded guest parts', async () => {
  const raw = Buffer.from('the complete runtime tar, with several bytes');
  const compressed = gzipSync(raw);
  const parts = [compressed.subarray(0, 7), compressed.subarray(7, 19), compressed.subarray(19)];
  const source = assetFetcher(parts);
  const { api } = loadWorker(source.fetch);
  const vmGuest = guest();
  api.setEmulator(vmGuest);

  const result = await api.stageRuntimeTar(descriptors(parts), base, 1, { maxBytes: raw.length, partBytes: 9 });

  assert.deepEqual(source.requested, [0, 1, 2]);
  assert.deepEqual(vmGuest.files.map(([path]) => path), [
    '/runtime-tar-0000.tar', '/runtime-tar-0001.tar', '/runtime-tar-0002.tar',
    '/runtime-tar-0003.tar', '/runtime-tar-0004.tar',
  ]);
  assert.deepEqual(inflated(vmGuest.files), raw);
  assert.equal(result.bytes, raw.length);
  assert.equal(result.parts, 5);
});

test('the runtime cap accepts an exact fit and rejects one byte over', async () => {
  const exact = Buffer.from('12345678');
  for (const raw of [exact, Buffer.concat([exact, Buffer.from('9')])]) {
    const compressed = gzipSync(raw);
    const source = assetFetcher([compressed]);
    const { api } = loadWorker(source.fetch);
    const vmGuest = guest();
    api.setEmulator(vmGuest);

    if (raw.length === exact.length) {
      const result = await api.stageRuntimeTar(descriptors([compressed]), base, 2, { maxBytes: exact.length, partBytes: 4 });
      assert.equal(result.bytes, exact.length);
      assert.deepEqual(inflated(vmGuest.files), exact);
    } else {
      await assert.rejects(api.stageRuntimeTar(descriptors([compressed]), base, 3, { maxBytes: exact.length, partBytes: 4 }), /exceeds 8 decompressed bytes/);
      assert.equal(vmGuest.destroyed, 1);
      assert.equal(api.getEmulator(), null);
    }
  }
});

test('bad chunk hashes fail before guest writes and destroy the partial VM', async () => {
  const compressed = gzipSync(Buffer.from('verified first'));
  const source = assetFetcher([compressed]);
  const { api } = loadWorker(source.fetch);
  const vmGuest = guest();
  api.setEmulator(vmGuest);
  const bad = descriptors([compressed], { hashes: ['0'.repeat(64)] });

  await assert.rejects(api.stageRuntimeTar(bad, base, 4), /SHA-256 mismatch/);

  assert.deepEqual(vmGuest.files, []);
  assert.equal(vmGuest.destroyed, 1);
});

test('a reader cancellation error does not mask the decompressed-size limit', async () => {
  const compressed = gzipSync(Buffer.alloc(32, 3));
  const source = assetFetcher([compressed]);
  const { api } = loadWorker(source.fetch, { failReaderCancel: true });
  const vmGuest = guest();
  api.setEmulator(vmGuest);

  await assert.rejects(api.stageRuntimeTar(descriptors([compressed]), base, 8, { maxBytes: 8, partBytes: 4 }), /exceeds 8 decompressed bytes/);

  assert.equal(vmGuest.destroyed, 1);
  assert.equal(api.getEmulator(), null);
});

test('corrupt and truncated gzip streams fail and tear down partial guest state', async () => {
  const raw = Buffer.alloc(128, 42);
  const valid = gzipSync(raw);
  const corrupt = Buffer.from(valid);
  corrupt[corrupt.length - 8] ^= 0xff;
  const truncated = valid.subarray(0, valid.length - 5);

  for (const compressed of [corrupt, truncated]) {
    const source = assetFetcher([compressed]);
    const { api } = loadWorker(source.fetch);
    const vmGuest = guest();
    api.setEmulator(vmGuest);
    await assert.rejects(api.stageRuntimeTar(descriptors([compressed]), base, 5, { partBytes: 16 }));
    assert.equal(vmGuest.destroyed, 1);
    assert.equal(api.getEmulator(), null);
  }
});

test('empty expanded archives fail before staging or bootstrap can continue', async () => {
  const compressed = gzipSync(Buffer.alloc(0));
  const source = assetFetcher([compressed]);
  const { api } = loadWorker(source.fetch);
  const vmGuest = guest();
  api.setEmulator(vmGuest);
  let bootstrapStarted = false;

  await assert.rejects((async () => {
    await api.stageRuntimeTar(descriptors([compressed]), base, 6);
    bootstrapStarted = true;
  })(), /archive is empty/);

  assert.equal(bootstrapStarted, false);
  assert.deepEqual(vmGuest.files, []);
  assert.equal(vmGuest.destroyed, 1);
});

test('guest write failure remains primary when cleanup fails', async () => {
  const compressed = gzipSync(Buffer.alloc(64, 7));
  const source = assetFetcher([compressed]);
  const { api } = loadWorker(source.fetch);
  const vmGuest = guest({ failWrite: true, failDestroy: true });
  api.setEmulator(vmGuest);

  await assert.rejects(api.stageRuntimeTar(descriptors([compressed]), base, 7, { partBytes: 16 }), /guest write failed/);

  assert.equal(vmGuest.destroyed, 1);
  assert.equal(api.getEmulator(), null);
});

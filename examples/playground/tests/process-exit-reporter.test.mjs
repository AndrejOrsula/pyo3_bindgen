import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const reporter = new URL('./process-exit-reporter.mjs', import.meta.url).href;

// Runs one test file under the reporter alone and returns what the reporter printed.
function report(source) {
  const directory = mkdtempSync(join(tmpdir(), 'process-exit-reporter-'));
  try {
    const file = join(directory, 'case.test.mjs');
    writeFileSync(file, source);
    // A nested runner that inherits the outer runner's context ignores --test-reporter.
    const env = { ...process.env };
    delete env.NODE_TEST_CONTEXT;
    const result = spawnSync(process.execPath, ['--test', `--test-reporter=${reporter}`, file], {
      encoding: 'utf8',
      env,
      timeout: 30_000,
    });
    assert.equal(result.error, undefined);
    return { file, output: result.stdout };
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

test('names the signal that killed a test file', () => {
  // SIGKILL, unlike SIGSEGV, leaves no core dump for the host's crash handler.
  const { file, output } = report("process.kill(process.pid, 'SIGKILL');\n");
  assert.equal(output, `${file}: test process ended with signal SIGKILL\n`);
});

test('names the exit code of a test file that exited early', () => {
  const { file, output } = report('process.exit(3);\n');
  assert.equal(output, `${file}: test process ended with exit code 3\n`);
});

test('stays silent for failing and passing tests', () => {
  const failing = report("import { test } from 'node:test';\ntest('fails', () => { throw new Error('boom'); });\n");
  assert.equal(failing.output, '');
  const passing = report("import { test } from 'node:test';\ntest('passes', () => {});\n");
  assert.equal(passing.output, '');
});

test('every suite script keeps the spec output and adds the process exit report', () => {
  const { scripts } = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
  const suites = Object.entries(scripts).filter(([, command]) => command.startsWith('node --test '));
  assert.ok(suites.length >= 6, 'the playground suites should be node --test scripts');
  for (const [name, command] of suites) {
    assert.ok(
      command.includes(
        '--test-reporter=spec --test-reporter-destination=stdout '
          + '--test-reporter=./tests/process-exit-reporter.mjs --test-reporter-destination=stderr ',
      ),
      `${name} should report how its test process ended`,
    );
  }
});

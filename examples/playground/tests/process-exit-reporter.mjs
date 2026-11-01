// Node's spec reporter shows a test file whose process died, by a signal or an early
// `process.exit`, only as 'test failed'. This reporter names how that process ended, so
// such a death in CI can be diagnosed from the log.
export default async function* processExitReporter(source) {
  for await (const event of source) {
    const error = event.type === 'test:fail' ? event.data.details?.error : undefined;
    // Only failures of a whole test file's process carry these two fields.
    if (!error || !('signal' in error || 'exitCode' in error)) continue;
    const ending = error.signal ? `signal ${error.signal}` : `exit code ${error.exitCode}`;
    yield `${event.data.file ?? event.data.name}: test process ended with ${ending}\n`;
  }
}

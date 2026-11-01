#!/usr/bin/env python3
"""Run a test binary's libtest JSON events through a readable log.

`executable PACKAGE` reads Cargo's `--message-format=json` build messages on stdin
and prints the path of PACKAGE's library test binary; exactly one must exist.

`report` reads a libtest `--format json` event stream on stdin, which may interleave
plain lines that child processes wrote to the inherited stdout, and prints a
libtest-style log. When the binary dies mid-suite, by a signal for example, the stream
ends without the suite's summary event, and the report names the tests that were still
running. It exits 1 unless every suite finished, none failed, and a test passed.
"""

import json
import sys


def json_object(line):
    """Return the JSON object on a line, or None for any other line."""
    try:
        value = json.loads(line)
    except ValueError:
        return None
    return value if isinstance(value, dict) else None


def is_library_test(message, package):
    return (
        message.get("reason") == "compiler-artifact"
        and message["target"]["name"] == package
        and message["target"]["kind"] == ["lib"]
        and message["profile"]["test"]
    )


def library_test_executables(lines, package):
    messages = filter(None, map(json_object, lines))
    return [m["executable"] for m in messages if is_library_test(m, package)]


def suite_result(event):
    outcome = "ok" if event["event"] == "ok" else "FAILED"
    return (
        f"test result: {outcome}. {event['passed']} passed; {event['failed']} failed; "
        f"{event['ignored']} ignored; {event['measured']} measured; "
        f"{event['filtered_out']} filtered out; finished in {event['exec_time']:.2f}s\n"
    )


class Log:
    """The libtest-style log of one event stream, and whether it shows a passing run."""

    def __init__(self, write):
        self.write = write
        self.running = None  # Started, unfinished tests of the current suite.
        self.failures = []
        self.suites = 0
        self.passed = 0
        self.healthy = True

    def plain(self, line):
        self.write(line if line.endswith("\n") else line + "\n")

    def suite(self, event):
        if event["event"] == "started":
            self.running, self.failures = set(), []
            self.write(f"running {event['test_count']} tests\n")
            return
        self.running = None
        self.suites += 1
        self.passed += event["passed"]
        self.healthy = self.healthy and event["event"] == "ok"
        if self.failures:
            self.write("\nfailures:\n\n")
        for name, output in self.failures:
            self.write(f"---- {name} stdout ----\n{output}\n")
        self.write(suite_result(event))

    def test(self, event):
        kind, name = event["event"], event["name"]
        if kind == "started":
            self.running.add(name)
        elif kind == "timeout":
            self.write(f"test {name} has been running for over 60 seconds\n")
        else:
            self.running.discard(name)
            if kind == "failed":
                self.failures.append((name, event.get("stdout", "")))
            outcome = "FAILED" if kind == "failed" else kind
            self.write(f"test {name} ... {outcome}\n")

    def finish(self):
        if self.running is not None:
            self.write(
                "test binary ended before its suite finished; "
                f"{len(self.running)} tests were still running:\n"
            )
            self.write("".join(f"    {name}\n" for name in sorted(self.running)))
            return False
        if self.suites == 0:
            self.write("no test suite ran\n")
            return False
        if self.healthy and self.passed == 0:
            self.write("no test passed\n")
            return False
        return self.healthy


def report(lines, write):
    """Write the log for an event stream and return whether it shows a passing run."""
    log = Log(write)
    for line in lines:
        event = json_object(line)
        if event is None or event.get("type") not in ("suite", "test"):
            log.plain(line)
        elif event["type"] == "suite":
            log.suite(event)
        else:
            log.test(event)
    return log.finish()


def main(arguments):
    if arguments[:1] == ["executable"] and len(arguments) == 2:
        executables = library_test_executables(sys.stdin, arguments[1])
        if len(executables) != 1:
            package = arguments[1]
            sys.exit(f"expected one library test binary of {package}: {executables}")
        print(executables[0])
    elif arguments == ["report"]:

        def write(text):
            sys.stdout.write(text)
            sys.stdout.flush()

        if not report(sys.stdin, write):
            sys.exit(1)
    else:
        sys.exit("usage: test-events.py executable PACKAGE | test-events.py report")


if __name__ == "__main__":
    main(sys.argv[1:])

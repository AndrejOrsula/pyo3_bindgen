# Local external-IR generation service

The service generates Rust bindings from external-IR JSON in one isolated worker per request.

## Requirements

Use a non-root Linux account with Rust 1.85 or newer and a shared CPython
development library supported by the pinned PyO3 version. Building the service
uses Python's build configuration and linker library; generation requests do
not start Python. The worker seccomp filter is implemented for Linux
`x86_64` and `aarch64`; other architectures fail closed when the worker cannot
install the filter. The host must provide systemd user services with delegated
cgroup v2 controls, plus the executables at `/usr/bin/systemd-run`,
`/usr/bin/systemctl`, `/usr/bin/bwrap`,
`/usr/bin/unshare`, `/usr/bin/mount`, `/usr/sbin/chroot`, `/usr/sbin/capsh`, and
`/usr/bin/ldd`. The service checks that its resource limits and sandbox are
effective before it opens the listener. It exits if the user manager,
delegation, or any required enforcement is unavailable; do not treat that
failure as a usable service.

## Run locally

From the repository root, start the service:

```sh
cargo run --locked --manifest-path examples/ir_service/Cargo.toml
```

Open `http://127.0.0.1:8787` in a browser. The listener is fixed to loopback;
the example does not configure authentication, TLS, or remote access. Stop it
with Ctrl-C.

For a direct worker smoke test, send a strict minimal IR document to the fixed
worker mode:

```sh
cargo run --quiet --locked --manifest-path examples/ir_service/Cargo.toml -- --worker <<'JSON'
{"schema":{"modules":[{"name":"example","is_package":false}]}}
JSON
```

The direct worker command checks the protocol and generator. It does not prove
the HTTP service's OS sandbox limits. Only the complete service backend tests
exercise that enforcement.

## Input and limits

Submit an external IR JSON envelope, for example:

```json
{
  "schema": {
    "modules": [{ "name": "example", "is_package": false }]
  }
}
```

Unknown fields and duplicate object keys are rejected. The service has fixed
limits: 1 MiB per request, 5,000 definitions, 100,000 model nodes, depth 32,
8 MiB generated Rust, and 16 MiB encoded response. A job has a 10-second
deadline, 512 MiB cgroup memory with swap disabled, a 64 MiB writable tmpfs,
128 KiB diagnostics per stream, and a 16-task limit. At most two jobs run and
sixteen wait in the queue; request bodies and queue residence also have
deadlines. The listener holds at most 64 HTTP/1.1 connections and closes one
whose request headers take more than 10 seconds; further clients wait to be
accepted. Cancellation and shutdown terminate and reap the complete job
control group before its slot can be reused.

The fixed worker and needed runtime libraries are mounted read-only inside a
rootless Bubblewrap namespace. The job has no network or host home directory.
Downloads use fixed artifact names, and generated Rust, analysis, and report
content is displayed as text.

These controls support a local demonstration with bounded external IR. They do
not turn the example into a production hosting configuration or authorize
deploying it on a network-facing service.

## Checks

Run formatting and static checks from the repository root:

```sh
cargo fmt --manifest-path examples/ir_service/Cargo.toml -- --check
cargo clippy --locked --manifest-path examples/ir_service/Cargo.toml --all-targets -- -D warnings
```

Run the portable protocol and service unit tests with:

```sh
cargo test --locked --manifest-path examples/ir_service/Cargo.toml --lib --test worker_protocol
```

The full backend integration tests prove real cgroup memory enforcement,
deadline handling, output limits, and descendant cleanup. They require the host
facilities listed above and fail when those facilities are missing:

```sh
cargo test --locked --manifest-path examples/ir_service/Cargo.toml --test backend -- --test-threads=1
```

The browser tests also use the real local service for generation, cancellation,
and input validation. With the service running in another terminal, install the
playground's pinned browser test dependency and run:

```sh
npm --prefix examples/playground ci --ignore-scripts --no-audit --no-fund
IR_SERVICE_URL=http://127.0.0.1:8787 node --test examples/ir_service/tests/ui.test.mjs
```

If no Chromium executable is available, install the pinned Playwright headless
browser from `examples/playground` with:

```sh
cd examples/playground
npx --no-install playwright-core install --no-progress chromium-headless-shell
```

Set `PLAYGROUND_BROWSER` to an existing Chromium executable when needed. The
tests write desktop and mobile screenshots to `PLAYGROUND_EVIDENCE` or a system
temporary directory.

# Local external-IR generation service

The service generates Rust bindings from external-IR JSON in one isolated worker per request.

## Requirements

Build with Rust 1.85+ and the shared CPython development library required by PyO3. Run as a
non-root Linux user. Generation never runs Python; the seccomp filter supports `x86_64` and
`aarch64`. The host needs delegated cgroup v2 systemd user services and these tools:
`/usr/bin/systemd-run`, `/usr/bin/systemctl`, `/usr/bin/bwrap`, `/usr/bin/unshare`,
`/usr/bin/mount`, `/usr/sbin/chroot`, `/usr/sbin/capsh`, and `/usr/bin/ldd`. The service starts
only when sandbox checks pass.

## Run locally

From the repository root, run

```sh
cargo run --locked --manifest-path examples/ir_service/Cargo.toml
```

Open `http://127.0.0.1:8787`. This loopback service has no authentication or TLS; keep it local.
Press Ctrl-C to stop it.

To run the worker directly without HTTP or the OS sandbox, use

```sh
cargo run --quiet --locked --manifest-path examples/ir_service/Cargo.toml -- --worker <<'JSON'
{"schema":{"modules":[{"name":"example","is_package":false}]}}
JSON
```

## Input and limits

The worker rejects unknown fields and duplicate keys.

- **Input and output.** Requests allow up to 1 MiB, 5,000 definitions, 100,000 model nodes,
  and a maximum depth of 32. Generated Rust is limited to 8 MiB and the response to 16 MiB.
- **Per job.** Each worker gets 10 seconds, 512 MiB of memory with swap disabled, 64 MiB of
  writable tmpfs, 128 KiB of diagnostics per stream, and 16 tasks in its cgroup.
- **Concurrency.** Two jobs run at once and 16 can queue for up to 30 seconds. The listener
  accepts 64 HTTP/1.1 connections. Reading headers and reading the body each have a 10-second deadline.

Cancellation and shutdown reap each job cgroup before reusing its slot.

The worker runs in a rootless Bubblewrap namespace with fixed, read-only runtime libraries. Jobs
have no network or home-directory access and never execute submitted Python or Rust. Downloads
use fixed names; the UI renders generated Rust, analysis, and reports as text.

## HTTP behavior

`GET /` serves the UI, with assets at `GET /assets/app.js` and `GET /assets/style.css`.
`POST /generate` accepts JSON and returns `rust`, `analysis`, and `report`. Browser requests
must be same-origin and send `Content-Type: application/json`.

Errors return `{"error":{"code":"…","message":"…"}}` with a fixed message. Worker diagnostics
stay private. Status codes include 400 for invalid envelopes, 403 for rejected origins,
413 for oversized requests, 415 for media type, 422 for generation errors or limits,
429 for a full queue, 408/503/504 for timeouts, and 502/503 for backend failures.

The [external-IR contract](../../docs/EXTERNAL_IR_LOWERING_CONTRACT.md#wire-document-limits-and-identity)
defines the envelope, schema, field grammar, exact JSON integers, identities, and metadata.

## Checks

From the repository root, format and lint:

```sh
cargo fmt --manifest-path examples/ir_service/Cargo.toml -- --check
cargo clippy --locked --manifest-path examples/ir_service/Cargo.toml --all-targets -- -D warnings
```

Unit and protocol tests bypass the host sandbox:

```sh
cargo test --locked --manifest-path examples/ir_service/Cargo.toml --lib --test worker_protocol
```

Backend tests need the host sandbox. They check memory, deadlines, output limits, and child cleanup:

```sh
cargo test --locked --manifest-path examples/ir_service/Cargo.toml --test backend -- --test-threads=1
```

Against the running service, test generation, cancellation, and invalid input:

```sh
npm --prefix examples/playground ci --ignore-scripts --no-audit --no-fund
IR_SERVICE_URL=http://127.0.0.1:8787 node --test examples/ir_service/tests/ui.test.mjs
```

Install pinned headless Chromium from `examples/playground`.

```sh
cd examples/playground
npx --no-install playwright-core install --no-progress chromium-headless-shell
```

Set `PLAYGROUND_BROWSER` to an installed Chromium. Screenshots go to `PLAYGROUND_EVIDENCE` or a
temporary directory.

# pyo3_bindgen playground

## Try it

[Open the playground](https://andrejorsula.github.io/pyo3_bindgen/playground/).

- Select an example. Paste Python and name its importable module, or install a PyPI package.
- **Generate Rust** runs Python. **Live** reruns after edits. Shared links restore input and
  options on first click. **Reset to defaults** restores generator defaults.
- Python runs in [Pyodide](https://pyodide.org). Browser workers compile and run Rust.
- **Overview** maps Python items to Rust calls. **Crate** lists starter files. **Type map** explains
  types and fallbacks. **Report** lists items and warnings. The editor shows line numbers and errors.
- Preview highlights `.py`, `.rs`, `.toml`, and `.md` files up to 400,000 characters. Markdown
  stays literal. Other formats and larger files are unhighlighted.

<a id="interactive-examples-and-reference-contract"></a>

Try `greeting` (functions and optional arguments), `shapes` (inheritance), `palette` (enums),
`inventory` (dataclasses and containers), or `orbit` (properties and constants). Experiments open
Rust only after successful generation for matching source and options. For an example, Reset restores
its Call builders and traversal settings, asks before replacing custom code, and keeps other options.
Loading preserves edits. Catalog links restore their guide and leave other source custom. Startup,
**Retry**, and recovery preserve input and options.

### Shared links and safety

Links store example names, compressed pasted source in the URL fragment, and non-default
options. Legacy and compressed links allow 16,000 encoded characters, 1 MiB decoded UTF-8, and
10,000 lines. Sharing explains when oversized source is omitted. Invalid or oversized links open
the default example. Decompression stops before retaining excess bytes. Local edits have no size
limit. Fragments stay in the browser and exclude Rust edits.

`micropip` installs pure-Python and Pyodide wheels such as NumPy; native wheels for other
platforms fail. Source stays in the browser. Python and installed packages can make network
requests, so review shared code before running it. Emscripten does not report peak memory.
Incomplete inspection sets `complete: false` and reports warnings. The `<meta>` content security
policy limits scripts, styles, and fetches to the same origin. Images may use `data:` URLs and the
portfolio favicon. GitHub Pages has no policy header limiting worker requests to jsDelivr and PyPI.
Meta policy cannot set `frame-ancestors`.

### Compile and run Rust

**Compile and run** shows the download size first. Allow desktop-class memory for the 1 GiB guest,
browser, linker, compiler, and Python. It streams verified 16 MiB parts with a 512 MiB
decompression limit. In v86 Linux, i386 Rust 1.100.0 builds a
`wasm32-unknown-emscripten` static library. Browser-hosted LLD links it for Pyodide. Programs
support the standard library and PyO3 0.30.1, but not procedural macros or arbitrary Cargo
dependencies. Compilation allows 300 seconds. Execution allows 30.

The guest pauses between runs and closes after five idle minutes. It reuses a compile only when
its manifest identity and files match and the WebAssembly result is at most 16 MiB. Each execution
starts with fresh module state. Reloading clears the cache; canceling compilation frees the VM but
keeps Python packages.

Each run snapshots `src/main.rs`, bindings, and Python input; edits during compilation invalidate
the run. Diagnostics, stdout, and stderr appear separately. A Python worker allows eight
side-module load attempts before requiring a restart; unloading is not guaranteed. Restarting
preserves inputs and Rust edits but clears packages. Canceling or timing out execution restarts
Python. Output streams allow 65,536 UTF-16 code units without splitting surrogate pairs.

<a id="starter-crate"></a>

### Download a crate

**Download crate** saves a deterministic `<module>_bindings.zip` of displayed files and the Rust
draft, with fixed paths, timestamps, and permissions. Python execution does not create the archive.
Submitted or generated code and docstrings render as text.
`src/bindings.rs` matches native CLI output for the same module and Python version. For unchanged
fixtures and exact experiments with preset options, `src/main.rs` tests the example function;
otherwise it uses a generic entry point and may include a call hint. Output and analysis limits do
not affect this choice. **Show starter src/main.rs** opens the draft. Generation replaces an
untouched starter and keeps Rust edits until reset.

`Cargo.toml` pins PyO3. The generated README gives the install command
(`pip install <name>==<version>`) and regeneration steps. Regenerate with `pyo3_bindgen_cli` when
every changed option has a CLI flag, otherwise with `build.rs`. A clean public commit is pinned by
revision. Otherwise the README points to the matching release and browser regeneration. Bindings
build without the generator. Pasted code is included as `<module>.py` and embedded with
`pyo3_embed_python_source_code`.

## Build

### Browser build

From the repository root, build with CPython 3.14.2, rustup, and network access. The
[VM recipe](compiler/VM_BUILD.md) lists host requirements, architecture limits, tools, and pins.
CI uses GitHub-hosted `ubuntu-24.04`. `uv` is optional.

```bash
examples/playground/build.sh
```

Output defaults to `examples/playground/target/site`. Set Python and the output directory with

```bash
PYTHON=/path/to/python3.14.2 examples/playground/build.sh /tmp/site
```

Set `PLAYGROUND_NATIVE_CLI` to reuse a CLI built for CPython 3.14.2.

### Rebuild the site safely

The builder accepts an empty directory or validated previous build, and rejects unrelated files,
malformed metadata, and symlinks. The native CLI builds curated bindings and starter archives.
Pinned assets in
[compiler/assets.json](compiler/assets.json) include Pyodide 314.0.8,
`pyodide-build` 0.39.4, Emscripten SDK 5.0.3, Rust 1.100.0, PyO3 0.30.1, v86,
the WASI shim, linker, and VM inputs. The build verifies downloads by size and
SHA-256 and uses temporary directories. The compiler cache defaults to
`${TMPDIR:-/tmp}/pyo3-bindgen-compiler-cache`. Override it with
`PLAYGROUND_COMPILER_CACHE`. License notices come from pinned URLs or verified inputs.

### Rebuild compiler and VM assets

With Pyodide 314.0.8 and the Emscripten SDK and its Node.js on `PATH`, run

```bash
python3 examples/playground/build-compiler.py --output /tmp/pyo3-playground-compiler \
  --cache-dir /tmp/pyo3-playground-compiler-cache
```

To rebuild only the guest on a supported Linux host, choose an empty output directory.

```bash
python3 examples/playground/compiler/prepare-vm.py --cache-dir /tmp/pyo3-playground-vm-cache \
  --output-dir /tmp/pyo3-playground-vm
```

The [VM recipe](compiler/VM_BUILD.md) lists versions, licenses, and host requirements.
`compiler/provenance/vm-build.json` records versions, configuration, and hashes. LLD records its
LLVM version. Its upstream wrapper revision is unverified.

With clean `crates/`, `Cargo.toml`, and `Cargo.lock`, the build pins the current public-branch
commit in the starter. Lookup failure stops the build unless
`PLAYGROUND_ALLOW_UNPINNED_GENERATOR=1` permits a warning and unpinned starter. The site records
its Git revision (`-dirty` for local edits), generator and Pyodide versions, and public revision.
It checks
`pyodide.mjs`, `pyodide.asm.mjs`, `pyodide.asm.wasm`,
`python_stdlib.zip`, and `pyodide-lock.json` against
`pyodide-314.0.8.sha256`. It checks jsDelivr packages such as micropip against lock-file hashes.
Bump `PYODIDE_VERSION` and its pins together.

### Preview

Serve the redirect, site, and font under their Pages paths from a fresh directory.

```bash
PREVIEW="$(mktemp -d /tmp/pyo3-bindgen-preview.XXXXXX)"
printf 'Preview root: %s\n' "$PREVIEW"
mkdir -p "$PREVIEW/pyo3_bindgen"
cp examples/playground/site/root.html "$PREVIEW/pyo3_bindgen/index.html"
cp -a examples/playground/target/site "$PREVIEW/pyo3_bindgen/playground"
# The demo-kit font URL is rooted at /fonts, outside the playground directory.
cp -a examples/playground/target/site/fonts "$PREVIEW/fonts"
python3 -m http.server 8000 --bind 127.0.0.1 --directory "$PREVIEW"
# root:    http://127.0.0.1:8000/pyo3_bindgen/
# curated: http://127.0.0.1:8000/pyo3_bindgen/playground/curated/
# live:    http://127.0.0.1:8000/pyo3_bindgen/playground/
```

For redirect tests, set `PLAYGROUND_SITE` to `$PREVIEW/pyo3_bindgen/playground` and
`PLAYGROUND_PAGES_ROOT` to `$PREVIEW/pyo3_bindgen`. See [Tests](#tests).

## How it works

[`src/lib.rs`](src/lib.rs) uses the running interpreter once per request for bindings, a report,
and optional type analysis. Defaults cap output at 16 MiB, analysis at 8 MiB, and runtime at 60
seconds. Hitting the analysis limit preserves Rust output and report identity. The Python layer
uses `micropip` and `inspect`; pasted modules cannot shadow importable modules. Cancellation
restarts the worker, and stale output disables copying, downloading, and compilation.

The static [curated reference](https://andrejorsula.github.io/pyo3_bindgen/playground/curated/)
precomputes `greeting`, `shapes`, and `palette` with the native generator. Pages show source,
Rust, options, provenance, and limits; their starter checks calls without running the generator,
and pages never execute visitor input. Regenerate with the matching release or source. The live
action sends source and options to the interactive page. The root redirect preserves query strings
and fragments. Curated pages and downloads work without the Pyodide CDN.

<a id="test"></a>

## Tests

Run these in `examples/playground`. The first two need only Node.js.

```bash
npm run test:compiler-runtime
npm run test:reporter
npm ci
npm run test:corpus
npm run test:curated
npm run test:ui
PLAYGROUND_REQUIRE_COMPILER=1 npm run test:runner
PLAYGROUND_REQUIRE_COMPILER=1 npm run test:runner-state
```

- **Corpus** loads the wheel in Pyodide. Set `PLAYGROUND_OFFLINE=1` to
  skip PyPI installs, `PLAYGROUND_NATIVE_CLI` to compare native Python 3.14
  output, or `PLAYGROUND_CARGO=1` to build and run starter crates. Select
  Python 3.14 with `PYO3_PYTHON`. Relocatable installs also need
  `LD_LIBRARY_PATH` or `PYTHONHOME`.
- **Browser** checks curated and live pages, downloads, keyboard navigation,
  errors, responsive layouts, and 200% Chromium zoom where available. Install
  Chromium with `npx playwright-core install chromium-headless-shell`, set
  `PLAYGROUND_BROWSER` to an executable, or choose Firefox/WebKit with
  `PLAYGROUND_ENGINE`. Set `PLAYGROUND_EVIDENCE` for screenshots and
  `PLAYGROUND_PAGES_ROOT` for the [staged redirect](#preview).
- **Rust runner** compiles, links, and runs programs. The state suite
  covers drafts, downloads, stale results, and cancellation. Its Python-restart
  timeout is simulated. Compiler cancellation stops before linking.
  `PLAYGROUND_REQUIRE_COMPILER=1` makes missing assets fail the test. Add
  `PLAYGROUND_RUNNER_SMOKE=1` to run the Greeting example.

For headless browser tests, prefix the command with `env -u DISPLAY -u LD_PRELOAD`.
Corpus and live-page tests fetch Pyodide packages from jsDelivr. CI serves the favicon locally,
rejects inline scripts and cross-origin fetches, runs each starter with `--locked`, and compares
independently generated archives and manifests. Without Chrome, Playwright 1.65.1's Chromium
installer tries IPv4 before IPv6.

## Embedding

The standalone and portfolio pages share demo-kit v1 theme and token assets.
[`theme.js`](site/theme.js) and [`tokens.css`](site/tokens.css) match the
[portfolio kit](https://github.com/AndrejOrsula/AndrejOrsula.github.io/tree/main/static/demo-kit/v1/).
When that checkout exists, [`tests/test_build_output.py`](tests/test_build_output.py) checks
`MANIFEST.json`, asset sizes, and SHA-256. The theme supplies `Inter4.woff2`; its SIL Open Font
License 1.1 notice is in [`site/fonts/OFL.txt`](site/fonts/OFL.txt), copied from the
[Inter license](https://github.com/rsms/inter/blob/3ac1bd32a473ea60d40d8f444820247e96dd7e70/LICENSE.txt).
The portfolio host serves the font at `/fonts/Inter4.woff2`; the local copy supports previews.
Embeds follow the host's `data-theme`. Other pages choose an initial `#light` or `#dark`
fragment, saved same-origin choice, then dark; they ignore system preference. The toggle saves
`theme` in localStorage and removes theme fragments. Full-page headers show the portfolio link
and toggle; embeds hide both. Sharing replaces a theme fragment with the share format without
saving the theme. Deployment checks the host-root font response against its expected hash.

A same-origin parent receives `postMessage` events on startup.

- `{type: 'wasm-demo-ready', protocol: 1, id: 'pyo3_bindgen', build}` means the
  page shell is interactive; Python may still be loading.
- `{type: 'wasm-demo-error', protocol: 1, id: 'pyo3_bindgen', ...}` includes
  `message` and `phase: 'startup'` for configuration failure. A later Python
  startup error may include `build` without changing the ready protocol.

`build` is the revision in `playground.json`. Embeds also hide the tagline and introductory
text.

## Deploy

The [Playground workflow](../../.github/workflows/playground.yml) builds and tests crate and
playground changes. On manual runs, `upload_artifacts` saves screenshots and the site (default
`false`). Screenshot upload may fail. Deployment requires the site upload.

The public demo is served from `gh-pages:/`. The Playground workflow builds and tests changes;
its manual deployment uploads the site artifact to GitHub Pages.

If Pages switches to GitHub Actions, dispatch the workflow on public `main`
with `deploy=true`.

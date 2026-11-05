# pyo3_bindgen playground

A static web page that runs `pyo3_bindgen` in the browser. Visitors paste Python
source, install a package from PyPI, or name an importable module, and get the
generated Rust bindings to read, copy, or download as a starter crate. Visitors
can edit the generated `src/main.rs`, compile it, and run it in the browser.
The application does not upload source for generation or compilation: Python
and the real `pyo3_bindgen` generator run locally in [Pyodide](https://pyodide.org),
and a browser worker runs the Rust compiler and linker. Pasted Python and imported packages execute in
the browser and may make network requests themselves. Shared links include the
Python source when it fits in the URL fragment. Rust edits are included in crate
downloads, but not shared links.

This directory is unpublished and is not a workspace member. It has its own Cargo
workspace and lock file, so that the root workspace, its packaging, and its
release checks stay unchanged.

## How it works

| Part | Role |
| --- | --- |
| [`src/lib.rs`](src/lib.rs) | A PyO3 extension module, `pyo3_bindgen_playground`, that calls `pyo3_bindgen::Codegen` in the running interpreter and returns the bindings, the generation report as JSON, and on request the type-mapping analysis as JSON. It reports the generator's defaults for the options that the page offers, and applies the playground's limits: 16 MiB of output, 8 MiB of analysis (beyond which the page shows the bindings without it), and 60 s of wall time. Analysis overflow retains the completed Rust artifact and its analyzed report identity; pasted source executes once per request. |
| [`site/playground.py`](site/playground.py) | Python glue: validates module and skipped names, keeps pasted code from taking the name of a module Python can already import, installs packages with `micropip`, imports pasted code as a module, describes the public Python items of the generated modules with `inspect` (signatures, docstring summaries, enum members, and annotations as written when Python cannot evaluate them), and assembles the starter crate, with a README that says how to regenerate the bindings with the chosen options. A repeated paste may replace its exact cached module object only while no other module is independently importable under that name. Other cache entries, including `None`, and later importable modules remain collisions. |
| [`site/worker.js`](site/worker.js) | A module worker that loads Pyodide, the wheel, and the glue, so that the page stays responsive. It also loads compiled Rust side modules and calls their entry points in the same interpreter. Cancelling generation or execution terminates this worker and starts a new one. |
| `site/compiler.js`, `site/compiler-worker.js` | A lazy compiler client and dedicated worker. The browser streams and decompresses the verified Rust runtime archive before guest extraction, with a 512 MiB decompressed limit and 16 MiB staging parts. Official Rust 1.93.0 runs in a v86 Linux VM and emits an Emscripten static library; browser-hosted LLD links it for Pyodide. The prepared 1 GiB guest pauses between runs and is released after five idle minutes. The worker caches only the most recent successful compile, keyed by compiler manifest identity and the exact input file map, and only when the compiled WebAssembly is at most 16 MiB. Every execution loads a fresh module with fresh static state; the existing eight-load limit still applies. The cache is in memory for this page session and does not persist across reloads. Compiler cancellation terminates this worker and frees its VM without clearing Python's installed packages. |
| [`site/app.js`](site/app.js), [`site/index.html`](site/index.html), [`site/style.css`](site/style.css), [`site/highlight.js`](site/highlight.js), [`site/overview.js`](site/overview.js), [`site/zip.js`](site/zip.js) | The page: plain HTML, CSS, and modules without a framework or bundler. `overview.js` reads the items of the generated `bindings.rs` and pairs them with the Python descriptions; `highlight.js` colours Rust, Python, TOML, and Markdown source; `zip.js` packs the displayed starter crate into a deterministic ZIP archive (stored entries in path order, with fixed timestamps and permissions) on the page, so Python that ran pasted or linked code never handles the download. All submitted, generated, and docstring text is rendered as text, never as HTML. |
| [`site/theme.js`](site/theme.js), [`site/tokens.css`](site/tokens.css) | The versioned demo kit theme selector and shared light/dark design tokens. The kit files are copied byte for byte from `AndrejOrsula.github.io/static/demo-kit/v1/`; keep `theme.js` and `tokens.css` identical to that reviewed kit release. [`tests/test_build_output.py`](tests/test_build_output.py) pins the sizes and SHA-256 digests of both files and the font, and compares the pins with the kit's `MANIFEST.json` when a sibling `AndrejOrsula.github.io` checkout exists. |
| [`site/fonts/`](site/fonts) | `Inter4.woff2`, copied byte for byte from `AndrejOrsula.github.io/themes/tabi/static/fonts/Inter4.woff2`, plus the Inter Project Authors' SIL Open Font License 1.1 copied from [`rsms/inter/LICENSE.txt`](https://github.com/rsms/inter/blob/3ac1bd32a473ea60d40d8f444820247e96dd7e70/LICENSE.txt) into [`site/fonts/OFL.txt`](site/fonts/OFL.txt). The font is served at `/fonts/Inter4.woff2`, as required by `tokens.css`. |
| [`site/examples.js`](site/examples.js) | The ordered live-example catalog: instructional labels, option presets, executable Rust starter bodies, and Python experiments. The starter body applies only to the exact fixture or its exact experiment with the expected module and generator options. |
| [`site/examples/`](site/examples) | The live examples: `greeting` (shown on first load, functions and optional arguments), `shapes` (inheritance), `palette` (enums), `inventory` (dataclasses and containers), and `orbit` (properties and constants). |

The page offers the generator's options (what to generate, the scope, and the
shape of the Rust API) with their defaults from the generator itself, and
generates again shortly after an edit or an option change unless **Live** is
off; for input from a link, Live waits until the visitor has chosen
**Generate Rust** once. The editor colours pasted code, numbers its lines, and marks the line of a
syntax error. While Python loads, the output lists the steps of getting ready.

The output opens on an **Overview** that puts each Python item (class,
constructor, method, property, dataclass field, function, module attribute, enum
member) beside the Rust that calls it, with setters and call builders next to
their items. Pointing at a row of pasted code marks its definition in the
editor; selecting a row opens its line in `bindings.rs`, with a way back. The
other views show the starter crate's files, a **Type map** of how each Python
type became a Rust type (with the reason wherever the generator fell back to a
more general type), and a **Report** of what was generated and any warnings.
The crate preview colours `.py`, `.rs`, `.toml`, and `.md` files with Python,
Rust, TOML, and Markdown syntax. Markdown stays source text, including HTML and
link destinations; the preview does not render a document or activate its links.
Files over 400,000 characters and other file types stay plain text.

The page keeps its input in the URL fragment, so a link reproduces a result:
unmodified examples by name, pasted code compressed, and options that differ
from the defaults. Loading the page, from a link or not, only restores its input
and options: no Python from the link or the example runs until the visitor
chooses **Generate Rust**, because linked code is untrusted and Python can make
network requests. Both pages carry a content security policy in a `<meta>` tag:
the page itself runs only its own scripts and styles, fetches only from its own
origin, and loads images only from itself, `data:` URLs, and the portfolio (for
the favicon). GitHub Pages sends no policy header, so the workers, which load
Pyodide's packages from jsDelivr and wheels from PyPI, stay unrestricted, and a
`<meta>` policy cannot set `frame-ancestors`. Shared source is limited to 16,000 encoded characters,
1 MiB of decoded UTF-8, and 10,000 lines; each limit is inclusive. Source above
any limit is left out of the link, and the page says so. Incoming compressed and
legacy links use the same limits, with decompression stopped before retaining
excess bytes. Invalid or oversized links show the default example. These limits
apply to links; local paste and editing keep their existing behavior. The fragment
is never sent to the server.

What the browser cannot do, and how the page reports it:

- `micropip` installs pure-Python wheels and the packages that Pyodide builds, such
  as NumPy. Packages that ship only native wheels for other platforms fail to
  install with micropip's message.
- Peak memory cannot be measured under Emscripten, so the report omits it rather
  than showing a figure.
- A module that cannot be fully inspected produces a report with
  `complete: false` and warnings, which the page lists under the output.

## Starter crate

The live page downloads only a fresh result, and packs it on the page from the
files that it displays, including the current Rust draft. The Python
interpreter, which may have run pasted or linked code, takes no part in the
download.

**Download crate** produces `<module>_bindings.zip` with:

- `src/bindings.rs`: the generated bindings, byte for byte what the native CLI
  produces for the same module and Python version.
- `src/main.rs`: imports the module and provides the starter entry point. For an
  unchanged built-in fixture or its exact built-in experiment, the starter calls
  the matching example function and checks its result. Custom source and any
  generator options outside that example's preset get a compilable generic
  entry point with a commented binding-call hint when a suitable function exists.
  Page-only analysis and output limits do not change which starter body applies.
  The live page's **Show starter src/main.rs** action opens this file for editing.
  Subsequent generation replaces an untouched starter, while preserving visitor
  Rust edits until they explicitly reset the draft.
- `Cargo.toml`: pins PyO3 to the version the bindings were generated for.
- `README.md`: how to install the Python package at the version used
  (`pip install <name>==<version>`), and how to regenerate the bindings with the
  options changed in the page: with `pyo3_bindgen_cli` when every changed option
  has a flag, and with a `build.rs` in every case. When the site was built from
  an unmodified commit that a branch of the public repository contains, it also
  gives that commit as a Git dependency, for a generator version that is not on
  crates.io yet. Without a public revision, it explains that those steps need
  the matching release and offers regeneration in the browser meanwhile. The
  included bindings build without installing the generator.
- `<module>.py` for pasted code, which `main.rs` embeds with
  `pyo3_embed_python_source_code`.

## Build

### Interactive examples and reference contract

The interactive playground is the main experience and first visit. Each of its
five examples pairs a short explanation with a concrete experiment that edits
Python and changes the generated API. Experiments apply to unchanged matching
fixtures only; edited input stays under the visitor's control. An explicit
reset restores the example, with confirmation before replacing custom code.
Each example selects its own Call builders setting and disables submodule
traversal; reset restores those preset keys without overwriting option changes
made while an example is loading. Other generator options stay under the
visitor's control.
With Live off, edits and experiments mark previous output stale until the
visitor chooses Generate Rust. Startup, retry, and asynchronous example loads
preserve intervening edits and option changes. Example guidance is not another
generation backend: all live output still comes from the real browser worker.
After an experiment generates fresh output, its result action opens the new
item in the Rust bindings. Stale or failed output cannot enable that action.
Shared links to an exact catalog experiment recover its guide and reset action;
other custom source stays unclassified and is never replaced to match an example.

The static curated page is a secondary precomputed reference and optional
fallback. It bundles the `greeting`, `shapes`, and `palette` Python fixtures, generated
bindings, and runnable starters built with the real native generator and pinned
Python 3.14.2/PyO3 0.30.1 toolchain. Each starter executes and asserts its example
call without needing the generator. The page shows each example's source,
complete generated Rust, generation options, provenance, and limitations. Output
is labeled precomputed; static examples do not execute visitor input. Exact
regeneration requires the matching generator release or its source to be
available. The selected example's prominent live action carries its source and
generation options into the live playground, including Greeting's call-builder
option.

The site-root page redirects to `/pyo3_bindgen/playground/`, preserving its
query and URL fragment. The live route remains valid for shared links and
same-origin embeds. The browser tests check the root redirect and state
restoration when `PLAYGROUND_PAGES_ROOT` points to a staged Pages directory.
The workflow copies `site/root.html` to `pages/index.html` and sets this variable
before running that test. Curated examples and downloads remain usable when the
Pyodide package CDN is unavailable. Both pages share a type scale, controls, focus
treatment, and theme; the browser suites save fixed desktop light/dark and mobile
captures.

The live page generates, compiles, and executes Rust in the browser. Compilation
loads its compiler assets only when requested; ordinary binding generation and
downloads do not need them. The page shows the first-download size before this
action. The compiler requires a desktop-class memory budget: its guest is
configured with 1 GiB in addition to the browser's compiler, linker, and Python
overhead, and the paused guest remains resident between runs. Download and startup
progress stay visible, and compilation can be cancelled. A later compile may
reuse the most recent successful program only when the compiler manifest identity
and exact submitted file map match and the compiled WebAssembly is at most 16 MiB.
Changed files compile in the retained VM while it is available. A cache hit still
loads a fresh module for each execution, so module and static state start fresh.
Each run also uses a fresh module path and counts toward the existing eight-load
limit. The VM is released after five idle minutes, and the in-memory compile
cache does not persist across page reloads. Cancellation frees compiler resources
while preserving the Python worker and its installed packages. A compile has a total 300-second limit;
execution has a separate 30-second limit. The shipped compiler supports the
standard library and PyO3 0.30.1 without procedural macros; it does not fetch
arbitrary Cargo dependencies.

The editable main, generated bindings, and Python input belong to one captured
run. Stale bindings cannot run; edits made during compilation invalidate that run
before execution. Compiler diagnostics, standard output, and standard error are
separate text displays. A Rust error never runs an earlier compiled module.
Execution uses the current Python interpreter and its installed packages. Each
Python worker permits eight side-module load attempts, then requires an explicit
restart; safe unloading has not been qualified. Restart keeps inputs and Rust
edits, including an intentionally empty `src/main.rs`, but clears installed
packages. Cancelling or timing out execution also restarts Python. Each captured
output stream is limited to 65,536 UTF-16 code units without cutting a surrogate
pair. Crate downloads include the exact current Rust draft; shared links keep
Python input and options, not Rust edits.

A useful next action stays available while Python loads, after generation, and
after edits. A failed startup offers retry, and after connectivity returns,
Generate Rust shows fresh output without replacing custom code with an example.
Edits mark previous output stale; copying and downloading stay
disabled until it matches the current input and options. Shared links and
curated-to-live navigation retain the selected example, source, and options. The
live page's **Show starter src/main.rs** action opens that generated file for
editing; a custom-input starter's example call may be commented out. Curated starters
execute and assert their example calls natively. The UI browser suite exercises
failed Pyodide runtime, CDN package, or wheel startup and retry after
connectivity returns, then generates and checks fresh output and preserved user
input/options. It also checks that the Pyodide runtime loads only from the site
and that the CDN serves only Pyodide packages.

A repeatable build produces each starter archive with fixed entry order, paths,
permissions, and timestamps. Starters include the original Python, generated
bindings, an executable consumer, exact runtime dependencies and a Cargo lockfile.
Fresh builds must reproduce the same files and archive bytes. CI compiles and runs
every consumer with `--locked` and asserts a binding-call result, then the existing
headless harness checks the static page, keyboard access, downloads, console
errors, and fixed desktop/mobile captures. Build output stays under the existing
site target or a caller-selected system temporary directory. Deployment is
separate from the build and qualification checks.

### Browser build

Requirements: CPython 3.14.2, [rustup](https://rustup.rs), and network access
for the Pyodide cross-build environment and pinned compiler inputs. The VM
builder's clean-build baseline is Ubuntu 22.04 x86_64 with GCC 11 or newer and freestanding
32-bit support, GNU binutils `ld` 2.38 or newer, GNU `make` 4.3 or newer,
Python 3, and the listed build tools:
`as`, `ar`, `nm`, `objcopy`, `objdump`, `strip`, `cpp`, `perl`, `bc`,
`dpkg-deb`, `tar`, `xz`, `bzip2`, `gzip`, and `readelf`. The build checks these
host tools, fetches its pinned build-only helpers into a cache, and does not
install system packages.
The workflow selects `ubuntu-24.04` for hosted builds; output can vary across host versions;
see the [VM recipe](compiler/VM_BUILD.md) for host assumptions and per-build provenance.
[uv](https://docs.astral.sh/uv/) is used when present. The build compiles the
native CLI against this interpreter before creating the Pyodide environment;
set `PLAYGROUND_NATIVE_CLI` to reuse a matching native executable.

```bash
examples/playground/build.sh                 # writes examples/playground/target/site
PYTHON=/path/to/python3.14.2 examples/playground/build.sh /tmp/site
```

The site builder may replace an empty output directory or a validated earlier
playground build containing only recognized generated entries. It refuses
unrelated files, malformed build metadata, and symlinked output entries before
starting the build. A few familiar filenames do not establish ownership of an
existing directory. Recognized generated files are disposable and may be
replaced; keep user edits in source files.

The browser compiler is assembled from hash-pinned Rust 1.93.0, standard
library, PyO3 0.30.1, v86, WASI shim, linker, and VM inputs. Its source pins
and VM rebuild recipe are in [`compiler/assets.json`](compiler/assets.json)
and [`compiler/VM_BUILD.md`](compiler/VM_BUILD.md). The generated VM receipt
is copied to `compiler/provenance/vm-build.json` in the built site.
License notices are fetched from hash-pinned upstream URLs or extracted from
verified source inputs. No preseeded cache is required; the cache only reuses
inputs that pass their pinned size and checksum checks.
`build.sh` prepares Pyodide 314.0.7 and its Emscripten 5.0.3 SDK, then builds
the VM, compiler runtime, and linker assets. Downloads and source archives use
a local cache at `${TMPDIR:-/tmp}/pyo3-bindgen-compiler-cache` by default;
choose a dedicated cache with `PLAYGROUND_COMPILER_CACHE` to reuse verified
inputs across builds. Temporary environments and output stay in system
temporary directories or the selected site target. The standalone compiler
builder can be run inside the prepared Emscripten environment:

```bash
python3 examples/playground/build-compiler.py --output /tmp/pyo3-playground-compiler \
  --cache-dir /tmp/pyo3-playground-compiler-cache
```

That command also rebuilds the VM. To build only its guest assets, use this
command on the supported Linux host; its output directory must be empty:

```bash
python3 examples/playground/compiler/prepare-vm.py --cache-dir /tmp/pyo3-playground-vm-cache \
  --output-dir /tmp/pyo3-playground-vm
```

The standalone compiler command needs the Pyodide 314.0.7 build environment,
its Emscripten SDK activated, and the SDK's Node.js on `PATH`. The VM-only
command needs the supported Linux host tools above. For a local browser preview,
use the complete `build.sh` recipe. The pinned LLD payload carries the exact LLVM
core version recorded by the asset pin; its upstream wrapper revision is not
attested, so the build does not claim a fully reproducible upstream LLD build.

The script generates curated bindings and starter archives with the native CLI
in a temporary directory, then pins Pyodide `314.0.7` (CPython 3.14.2) and
`pyodide-build` `0.39.1`, installs the Rust toolchain and Emscripten SDK that
this Pyodide release requires, builds the wheel with `pyodide build`, and writes the site with a
`playground.json` that records the Git revision (suffixed `-dirty` for
uncommitted trees), the generator version, the Pyodide version, and, when the
generator's sources (`crates/`, `Cargo.toml`, `Cargo.lock`) are unmodified, the
commit that the starter crate's README pins. The site serves Pyodide's core
runtime itself from `pyodide/`: `pyodide.mjs`, `pyodide.asm.mjs`,
`pyodide.asm.wasm`, `python_stdlib.zip`, and `pyodide-lock.json`, copied from the
cross-build environment and checked against the SHA-256 pins in
`pyodide-314.0.7.sha256`; a mismatch or missing file stops the build. Pyodide
packages, such as micropip, load from jsDelivr at that version
(`pyodide_packages_url`), and Pyodide checks each against the SHA-256 that the
self-hosted lock file names. A Pyodide version bump updates `PYODIDE_VERSION`
and replaces the pins file with one for the new version.

When the generator sources are clean, the build queries the public repository's
branches and pins the current commit in the starter crate only when one of them
contains it; a private or unpublished commit leaves the starter without a
revision pin. A failed query stops the build, so a network or authentication
failure cannot silently drop the pin. Set `PLAYGROUND_ALLOW_UNPINNED_GENERATOR=1`
to continue past a failed query with a warning and no revision pin.

To try it locally, serve the output under the same paths as on GitHub Pages. This
uses a fresh system temporary directory, copies the root redirect template and
built site into it, and leaves existing preview files alone:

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

## Test

```bash
cd examples/playground
npm run test:compiler-runtime  # Node built-ins only; no npm install needed
npm run test:reporter  # Node built-ins only; checks the process exit reporter
npm ci
npm run test:corpus   # Pyodide in Node.js with the built wheel
npm run test:curated   # static examples and downloads in headless Chrome
npm run test:ui       # the page in headless Chrome
PLAYGROUND_REQUIRE_COMPILER=1 npm run test:runner
PLAYGROUND_REQUIRE_COMPILER=1 npm run test:runner-state
```

The Rust-runner suites use the built compiler assets only when
`PLAYGROUND_REQUIRE_COMPILER=1` is set; this makes missing assets fail the
qualification instead of silently skipping it. They require a desktop-class
browser process with memory for the 1 GiB guest plus browser, compiler, linker,
and Python overhead. The compiler qualification builds and executes all ten
default and experiment starters, edited Rust, a plain Rust `main`, and compile
errors. It also checks unchanged-file cache hits, fresh Rust static state,
changed-file compilation in the prepared VM, and recovery after invalid Rust.
Every suite also runs `tests/process-exit-reporter.mjs` beside Node's spec
reporter. When a test file's process dies by a signal or an early exit, spec
shows only `'test failed'`; this reporter adds a stderr line naming the signal
or exit code.

The Node-only `test:compiler-runtime` command covers runtime integrity and size
limits, complete-input cache identity and byte ownership, and compiler idle expiry.
Add `PLAYGROUND_RUNNER_SMOKE=1` alongside
`PLAYGROUND_REQUIRE_COMPILER=1` to select the single Greeting compile smoke
case.

`test:runner-state` also checks share, empty and edited Rust drafts, downloads,
stale snapshots, and cancellation. Its Python-restart timeout case uses an
explicit synthetic compiler/runtime fixture and does not count as compiler
qualification. The compiler-cancel case gates the real asset manifest, then
checks cancellation and stale-result handling before linking. Only
`test:runner` demonstrates real Rust compilation, linking, and execution.
For headless local runs, clear inherited display and preload settings:

```bash
cd examples/playground
env -u DISPLAY -u LD_PRELOAD PLAYGROUND_REQUIRE_COMPILER=1 npm run test:runner
env -u DISPLAY -u LD_PRELOAD PLAYGROUND_REQUIRE_COMPILER=1 npm run test:runner-state
```

The browser suites read the built site from `target/site`, or from
`PLAYGROUND_SITE`; the corpus and the live-page suites need network access for
Pyodide's packages, which load from jsDelivr. The
browser suites serve the portfolio favicon themselves (`tests/portfolio.mjs`), so
a brief network loss on the runner fails no page check. Both page suites also
check that the policy refuses an injected inline script and a fetch from another
origin. Set
`PLAYGROUND_PAGES_ROOT` to the staged Pages directory (the `pyo3_bindgen`
directory under the preview root printed by the preview recipe) to enable the
curated test of the root redirect. In another terminal, set `PREVIEW` to the
printed path, then run this from `examples/playground`:

```bash
PLAYGROUND_SITE="$PREVIEW/pyo3_bindgen/playground" PLAYGROUND_PAGES_ROOT="$PREVIEW/pyo3_bindgen" npm run test:curated
```

CI copies the root template to `pages/index.html` and sets this variable before
the browser suite. It also runs the curated builder twice, compiles and executes
each starter with `--locked`, and compares both manifests and archive bytes.

- **Corpus** (`tests/corpus.test.mjs`) runs the glue and wheel on real Pyodide.
  `PLAYGROUND_OFFLINE=1` skips PyPI installs. `PLAYGROUND_NATIVE_CLI` (a native
  `pyo3_bindgen` built against Python 3.14) checks byte equality with native
  output for `tests/fixtures`. `PLAYGROUND_CARGO=1` builds and runs the downloaded
  starter crates; it needs Python 3.14 for PyO3 (`PYO3_PYTHON`, plus
  `LD_LIBRARY_PATH` or `PYTHONHOME` for a relocatable interpreter).
- **Curated** (`tests/curated.test.mjs`) checks the static page, keyboard tabs,
  starter downloads, console errors, desktop/mobile screenshots, and, when
  `PLAYGROUND_PAGES_ROOT` is set, the staged root redirect.
- **UI** (`tests/ui.test.mjs`) serves the live page under `/pyo3_bindgen/playground/`
  and drives it with `playwright-core`: the Chromium build from
  `npx playwright-core install chromium-headless-shell`, the Chrome executable in
  `PLAYGROUND_BROWSER`, or Firefox/WebKit via `PLAYGROUND_ENGINE`. It fails on
  unexpected console errors, warnings, and page errors, except Firefox's upstream
  deprecation warning for Pyodide's WebAssembly exception handling. Intentional
  failure and recovery cases assert their expected browser diagnostics:
  for example, Firefox can report CORS for an
  aborted CDN request, while WebKit reports the deliberate wheel 503. These
  expectations are scoped to those cases; they do not suppress other failures.
  The suite saves screenshots in `PLAYGROUND_EVIDENCE` (default: a temporary
  directory). Responsive reflow tests use narrower viewport widths. A separate
  Chromium check measures actual 200% browser zoom when the browser exposes it;
  it reports zoom as unavailable otherwise.

In CI, when `google-chrome` is absent, the pinned Playwright browser installer
runs with `scripts/playwright-install-ipv4.cjs` preloaded for that Node process
and its downloader subprocesses. The preload suppresses only IPv6 DNS lookup
results, for every hostname, so installer endpoints must have working IPv4
responses; IPv6-only endpoints are unavailable during installation. Browser
runtime and application requests do not use this preload. Recheck the workaround
when updating Playwright.

## Embedding

Both pages use byte-identical portfolio demo-kit v1 theme and token assets. The
deployed page loads the kit font from the portfolio host's `/fonts/Inter4.woff2`;
the project copy supplies the same bytes for standalone previews and test servers.
Deployment acceptance checks the actual host-root font response and its hash.
The embedding page's `data-theme` takes precedence, followed by an initial `#light`
or `#dark` fragment, then the scheme last chosen with a demo's toggle or the
portfolio's switcher (localStorage `theme` on the same origin), then dark; the
system preference is not consulted. Full-page headers carry the kit's scheme
toggle beside the portfolio link; it saves the choice and drops a theme fragment.
Normal input/example sharing replaces a standalone theme fragment with its
existing share format, so a later visit to the shared link follows the saved
choice. Shared inputs do not store a theme choice. Portfolio navigation and the
toggle are shown in full-page views and hidden in embeds.

The page announces itself to a same-origin parent page, such as the author's
portfolio, with `postMessage`:

- `{type: 'wasm-demo-ready', protocol: 1, id: 'pyo3_bindgen', build}` once the
  page shell is interactive. Python may still be loading; progress remains in
  the page. Preserve this existing protocol-1 meaning.
- `{type: 'wasm-demo-error', protocol: 1, id: 'pyo3_bindgen', ...}` with `message`,
  and `phase: 'startup'` when the configuration cannot load. A later Python
  startup failure can include `build` without changing the ready message or
  protocol.

`build` is the revision recorded in `playground.json`. Embedded, the page hides
its tagline and the paragraph about how it works, which the host page presents,
and follows the host's `data-theme` attribute instead of offering its own toggle.

## Deploy

[`.github/workflows/playground.yml`](../../.github/workflows/playground.yml) builds
the site and runs the corpus, live UI, and curated suites, with native comparison
and starter crates, whenever the playground or crates change. Its guarded
`deploy` path deploys from a manual run with `deploy=true` on public `main`,
with Pages configured to use GitHub Actions.

Manual runs also accept the boolean `upload_artifacts` input, default `false`.
Push, pull-request, and default manual runs upload no review artifacts. Set the
input to `true` to request screenshot and site review artifacts. Screenshot
upload runs only when this input is `true` and is best-effort, including during
deployment. The site review artifact is uploaded only after functional steps
succeed; its upload is best-effort
when `deploy` is unchecked, so storage exhaustion does not fail the required
checks. With `deploy` checked, the site artifact is required and a failed upload
blocks the guarded Pages deployment.

# pyo3_bindgen playground

A static web page that runs `pyo3_bindgen` in the browser. Visitors paste Python
source, install a package from PyPI, or name an importable module, and get the
generated Rust bindings to read, copy, or download as a starter crate. The
application does not upload source for generation: Python and the real
`pyo3_bindgen` generator compiled to WebAssembly run locally in
[Pyodide](https://pyodide.org). Pasted Python and imported packages execute in
the browser and may make network requests themselves. Shared links include the
source when it fits in the URL fragment.

This directory is unpublished and is not a workspace member. It has its own Cargo
workspace and lock file, so that the root workspace, its packaging, and its
release checks stay unchanged.

## How it works

| Part | Role |
| --- | --- |
| [`src/lib.rs`](src/lib.rs) | A PyO3 extension module, `pyo3_bindgen_playground`, that calls `pyo3_bindgen::Codegen` in the running interpreter and returns the bindings, the generation report as JSON, and on request the type-mapping analysis as JSON. It reports the generator's defaults for the options that the page offers, and applies the playground's limits: 16 MiB of output, 8 MiB of analysis (beyond which the page shows the bindings without it), and 60 s of wall time. Analysis overflow reuses the already acquired Python observations; pasted source executes once per request. |
| [`site/playground.py`](site/playground.py) | Python glue: validates module and skipped names, keeps pasted code from taking the name of a module Python can already import, installs packages with `micropip`, imports pasted code as a module, describes the public Python items of the generated modules with `inspect` (signatures, docstring summaries, enum members, and annotations as written when Python cannot evaluate them), and assembles the starter crate, with a README that says how to regenerate the bindings with the chosen options, and its deterministic ZIP archive. A repeated paste may replace its exact cached module object only while no other module is independently importable under that name. Other cache entries, including `None`, and later importable modules remain collisions. |
| [`site/worker.js`](site/worker.js) | A module worker that loads Pyodide, the wheel, and the glue, so that the page stays responsive. Cancelling terminates the worker and starts a new one; Python cannot be interrupted otherwise without cross-origin isolation, which a static host cannot provide. |
| [`site/app.js`](site/app.js), [`site/index.html`](site/index.html), [`site/style.css`](site/style.css), [`site/highlight.js`](site/highlight.js), [`site/overview.js`](site/overview.js) | The page: plain HTML, CSS, and modules without a framework or bundler. `overview.js` reads the items of the generated `bindings.rs` and pairs them with the Python descriptions; `highlight.js` colours Rust, Python, TOML, and Markdown source. All submitted, generated, and docstring text is rendered as text, never as HTML. |
| [`site/theme.js`](site/theme.js) | Picks the light or dark theme before the page paints: the theme of a same-origin embedding page when it sets `data-theme`, otherwise the system's. |
| [`site/examples.js`](site/examples.js) | The ordered live-example catalog: instructional labels, option presets, and Python experiments. Each experiment extends its unchanged fixture and generates a new API through the same worker as visitor edits. |
| [`site/examples/`](site/examples) | The live examples: `greeting` (shown on first load, functions and optional arguments), `shapes` (inheritance), `palette` (enums), `inventory` (dataclasses and containers), and `orbit` (properties and constants). |

The page offers the generator's options (what to generate, the scope, and the
shape of the Rust API) with their defaults from the generator itself, and
generates again shortly after an edit or an option change unless **Live** is
off. The editor colours pasted code, numbers its lines, and marks the line of a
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
from the defaults. Code that compresses to more than 16,000 characters is left
out of the link, and the page says so. The fragment is never sent to the server.

What the browser cannot do, and how the page reports it:

- `micropip` installs pure-Python wheels and the packages that Pyodide builds, such
  as NumPy. Packages that ship only native wheels for other platforms fail to
  install with micropip's message.
- Peak memory cannot be measured under Emscripten, so the report omits it rather
  than showing a figure.
- A module that cannot be fully inspected produces a report with
  `complete: false` and warnings, which the page lists under the output.

## Starter crate

The live page downloads only the fresh result that was current when packing
started. If the input or options change while the archive is being packed, the
archive is discarded and the page asks you to generate the current bindings
before downloading.

**Download crate** produces `<module>_bindings.zip` with:

- `src/bindings.rs`: the generated bindings, byte for byte what the native CLI
  produces for the same module and Python version.
- `src/main.rs`: imports the module and provides the starter entry point. A
  generic first-function call may be commented out when it cannot be generated
  safely. The live page's **Show starter src/main.rs** action opens this file;
  curated starters separately execute and assert their example calls.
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
Python 3.14.2/PyO3 0.29.2 toolchain. Each starter executes and asserts its example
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
Pyodide CDN is unavailable. Both pages share a type scale, controls, focus
treatment, and theme; the browser suites save fixed desktop light/dark and mobile
captures.

The live page generates Rust in the browser; it does not compile or execute that
Rust there. A useful next action stays available while Python loads, after
generation, and after edits. A failed startup offers retry, and recovery shows
fresh generated output after connectivity returns without replacing custom code
with an example. Edits mark previous output stale; copying and downloading stay
disabled until it matches the current input and options. Shared links and
curated-to-live navigation retain the selected example, source, and options. The
live page's **Show starter src/main.rs** action opens that generated file for
inspection; its generic example call may be commented out. Curated starters
execute and assert their example calls natively. The UI browser suite exercises
failed CDN or wheel startup and retry after connectivity returns, then checks
fresh output and preserved user input/options.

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
for the Pyodide cross-build environment. [uv](https://docs.astral.sh/uv/) is
used when present. The build compiles the native CLI against this interpreter
before creating the Pyodide environment; set `PLAYGROUND_NATIVE_CLI` to reuse a
matching native executable.

```bash
examples/playground/build.sh                 # writes examples/playground/target/site
PYTHON=/path/to/python3.14.2 examples/playground/build.sh /tmp/site
```

The script generates curated bindings and starter archives with the native CLI
in a temporary directory, then pins Pyodide `314.0.7` (CPython 3.14.2) and
`pyodide-build` `0.39.1`, installs the Rust toolchain and Emscripten SDK that
this Pyodide release requires, builds the wheel with `pyodide build`, and writes the site with a
`playground.json` that records the Git revision (suffixed `-dirty` for
uncommitted trees), the generator version, the Pyodide version, and, when the
generator's sources (`crates/`, `Cargo.toml`, `Cargo.lock`) are unmodified, the
commit that the starter crate's README pins. Pyodide itself
loads from jsDelivr at that version.

To try it locally, serve the output under the same paths as on GitHub Pages. This
uses a fresh system temporary directory, copies the root redirect template and
built site into it, and leaves existing preview files alone:

```bash
PREVIEW="$(mktemp -d /tmp/pyo3-bindgen-preview.XXXXXX)"
printf 'Preview root: %s\n' "$PREVIEW"
mkdir -p "$PREVIEW/pyo3_bindgen"
cp examples/playground/site/root.html "$PREVIEW/pyo3_bindgen/index.html"
cp -a examples/playground/target/site "$PREVIEW/pyo3_bindgen/playground"
python3 -m http.server 8000 --bind 127.0.0.1 --directory "$PREVIEW"
# root:    http://127.0.0.1:8000/pyo3_bindgen/
# curated: http://127.0.0.1:8000/pyo3_bindgen/playground/curated/
# live:    http://127.0.0.1:8000/pyo3_bindgen/playground/
```

## Test

```bash
cd examples/playground
npm ci
npm run test:corpus   # Pyodide in Node.js with the built wheel
npm run test:curated   # static examples and downloads in headless Chrome
npm run test:ui       # the page in headless Chrome
```

The browser suites read the built site from `target/site`, or from
`PLAYGROUND_SITE`; the corpus needs network access for Pyodide's packages. Set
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
and follows the host's `data-theme` attribute.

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

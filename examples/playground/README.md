# pyo3_bindgen playground

A static web page that runs `pyo3_bindgen` entirely in the browser. Visitors paste
Python source, install a package from PyPI, or name an importable module, and get
the generated Rust bindings to read, copy, or download as a starter crate. Nothing
is sent to a server: Python runs in [Pyodide](https://pyodide.org), and the
generator is the real `pyo3_bindgen` compiled to WebAssembly.

This directory is unpublished and is not a workspace member. It has its own Cargo
workspace and lock file, so that the root workspace, its packaging, and its
release checks stay unchanged.

## How it works

| Part | Role |
| --- | --- |
| [`src/lib.rs`](src/lib.rs) | A PyO3 extension module, `pyo3_bindgen_playground`, that calls `pyo3_bindgen::Codegen` in the running interpreter and returns the bindings, the generation report as JSON, and on request the type-mapping analysis as JSON. It reports the generator's defaults for the options that the page offers, and applies the playground's limits: 16 MiB of output, 8 MiB of analysis (beyond which the page shows the bindings without it), and 60 s of wall time. |
| [`site/playground.py`](site/playground.py) | Python glue: validates module and skipped names, keeps pasted code from taking the name of a module Python can already import, installs packages with `micropip`, imports pasted code as a module, describes the public Python items of the generated modules with `inspect` (signatures, docstring summaries, enum members, and annotations as written when Python cannot evaluate them), and assembles the starter crate, with a README that says how to regenerate the bindings with the chosen options, and its deterministic ZIP archive. |
| [`site/worker.js`](site/worker.js) | A module worker that loads Pyodide, the wheel, and the glue, so that the page stays responsive. Cancelling terminates the worker and starts a new one; Python cannot be interrupted otherwise without cross-origin isolation, which a static host cannot provide. |
| [`site/app.js`](site/app.js), [`site/index.html`](site/index.html), [`site/style.css`](site/style.css), [`site/highlight.js`](site/highlight.js), [`site/overview.js`](site/overview.js) | The page: plain HTML, CSS, and modules without a framework or bundler. `overview.js` reads the items of the generated `bindings.rs` and pairs them with the Python descriptions; `highlight.js` colours Rust and Python. All submitted, generated, and docstring text is rendered as text, never as HTML. |
| [`site/theme.js`](site/theme.js) | Picks the light or dark theme before the page paints: the theme of a same-origin embedding page when it sets `data-theme`, otherwise the system's. |
| [`site/examples/`](site/examples) | The examples: `orbit` (shown on first load), `shapes` (inheritance), `palette` (enums), `inventory` (dataclasses and containers), and `greeting` (optional arguments, with call builders). |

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

**Download crate** produces `<module>_bindings.zip` with:

- `src/bindings.rs`: the generated bindings, byte for byte what the native CLI
  produces for the same module and Python version.
- `src/main.rs`: imports the module and shows how to call the first function.
- `Cargo.toml`: pins PyO3 to the version the bindings were generated for.
- `README.md`: how to install the Python package at the version used
  (`pip install <name>==<version>`), and how to regenerate the bindings with the
  options changed in the page: with `pyo3_bindgen_cli` when every changed option
  has a flag, and with a `build.rs` in every case. When the site was built from
  an unmodified commit that a branch of the public repository contains, it also
  gives that commit as a Git dependency, for a generator version that is not on
  crates.io yet; otherwise it notes that these steps wait for the release.
- `<module>.py` for pasted code, which `main.rs` embeds with
  `pyo3_embed_python_source_code`.

## Build

### Curated examples contract

A static examples page sits beside the live playground. It uses the
existing `greeting`, `shapes`, and `palette` Python fixtures and the real native
generator, with the same pinned Python 3.14.2/PyO3 toolchain as the browser corpus.
Each example shows its source, complete generated Rust, an executable Rust call,
the asserted result, generation options, provenance, and limitations. Output is
labeled precomputed; static examples do not execute visitor input.

A repeatable build produces each starter archive with fixed entry order, paths,
permissions, and timestamps. Starters include the original Python, generated
bindings, an executable consumer, exact runtime dependencies and a Cargo lockfile.
Fresh builds must reproduce the same files and archive bytes. CI compiles and runs
every consumer with `--locked` and asserts a binding-call result, then the existing
headless harness checks the static page, keyboard access, downloads, console
errors, and fixed desktop/mobile captures. Build output stays under the existing
site target or a caller-selected system temporary directory. Deployment uses
the Pages workflow.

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

To try it locally, serve the output under the same path as on GitHub Pages:

```bash
mkdir -p /tmp/serve/pyo3_bindgen && ln -sfn "$PWD/examples/playground/target/site" /tmp/serve/pyo3_bindgen/playground
python3 -m http.server 8000 --bind 127.0.0.1 --directory /tmp/serve
# open http://127.0.0.1:8000/pyo3_bindgen/playground/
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
`PLAYGROUND_SITE`; the corpus needs network access for Pyodide's packages. CI
also runs the curated builder twice, compiles and executes each starter with
`--locked`, and compares both manifests and archive bytes.

- **Corpus** (`tests/corpus.test.mjs`) runs the glue and wheel on real Pyodide.
  `PLAYGROUND_OFFLINE=1` skips PyPI installs. `PLAYGROUND_NATIVE_CLI` (a native
  `pyo3_bindgen` built against Python 3.14) checks byte equality with native
  output for `tests/fixtures`. `PLAYGROUND_CARGO=1` builds and runs the downloaded
  starter crates; it needs Python 3.14 for PyO3 (`PYO3_PYTHON`, plus
  `LD_LIBRARY_PATH` or `PYTHONHOME` for a relocatable interpreter).
- **Curated** (`tests/curated.test.mjs`) checks the static page, keyboard tabs,
  starter downloads, console errors, and desktop/mobile screenshots.
- **UI** (`tests/ui.test.mjs`) serves the live page under `/pyo3_bindgen/playground/`
  and drives it with `playwright-core`: the Chromium build from
  `npx playwright-core install chromium-headless-shell`, the Chrome executable in
  `PLAYGROUND_BROWSER`, or Firefox/WebKit via `PLAYGROUND_ENGINE`. It fails on
  console errors and warnings (except Firefox's deprecation warning for Pyodide's
  WebAssembly exception handling) and saves screenshots in `PLAYGROUND_EVIDENCE`
  (default: a temporary directory).

## Embedding

The page announces itself to a same-origin parent page, such as the author's
portfolio, with `postMessage`:

- `{type: 'wasm-demo-ready', protocol: 1, id: 'pyo3_bindgen', build}` once the page
  is interactive. Python continues to load afterwards, with progress in the page.
- `{type: 'wasm-demo-error', protocol: 1, id: 'pyo3_bindgen', ...}` with `message`,
  and `phase: 'startup'` when the configuration cannot load.

`build` is the revision recorded in `playground.json`. Embedded, the page hides
its tagline and the paragraph about how it works, which the host page presents,
and follows the host's `data-theme` attribute.

## Deploy

[`.github/workflows/playground.yml`](../../.github/workflows/playground.yml) builds
the site and runs both suites, with the native comparison and the starter crates,
whenever the playground or the crates change. When run manually with `deploy`
checked on `main` of `AndrejOrsula/pyo3_bindgen`, it also publishes the site to
GitHub Pages at `https://andrejorsula.github.io/pyo3_bindgen/playground/`, with a
redirect from the site root. Publishing needs the repository's Pages source set to
GitHub Actions.

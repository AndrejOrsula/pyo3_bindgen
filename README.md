# pyo3_bindgen

<p align="left">
  <a href="https://crates.io/crates/pyo3_bindgen">                                   <img alt="crates.io"  src="https://img.shields.io/crates/v/pyo3_bindgen.svg"></a>
  <a href="https://docs.rs/pyo3_bindgen">                                            <img alt="docs.rs"    src="https://docs.rs/pyo3_bindgen/badge.svg"></a>
  <a href="https://github.com/AndrejOrsula/pyo3_bindgen/actions/workflows/rust.yml"> <img alt="Rust"       src="https://github.com/AndrejOrsula/pyo3_bindgen/actions/workflows/rust.yml/badge.svg"></a>
  <a href="https://deps.rs/repo/github/AndrejOrsula/pyo3_bindgen">                   <img alt="deps.rs"    src="https://deps.rs/repo/github/AndrejOrsula/pyo3_bindgen/status.svg"></a>
  <a href="https://codecov.io/gh/AndrejOrsula/pyo3_bindgen">                         <img alt="codecov.io" src="https://codecov.io/gh/AndrejOrsula/pyo3_bindgen/branch/main/graph/badge.svg"></a>
</p>

Automatic generation of Rust FFI bindings to Python modules via [PyO3](https://pyo3.rs). Python modules are analyzed recursively to generate Rust bindings for supported public members in the selected surface. Generation options and live-introspection filters can omit members, and member-level selection can further restrict emitted bindings. Available docstrings and type annotations are also preserved in their Rust equivalents.

An example of a generated Rust function signature and its intended usage is shown below. Of course, manually wrapping parts of the generated bindings in a more idiomatic Rust API might be beneficial in most cases.

<table>
<tr><th><img src="https://www.svgrepo.com/show/354238/python.svg" width="12" height="12"> Source code (Python) <img src="https://www.svgrepo.com/show/354238/python.svg" width="12" height="12"></th><th><img src="https://rustacean.net/assets/rustacean-flat-noshadow.svg" width="12" height="12"> Generated code (Rust) <img src="https://rustacean.net/assets/rustacean-flat-noshadow.svg" width="12" height="12"></th></tr>
<tr>
<td>

```py
 
def answer_to(question: str) -> int:
  """Returns answer to a question."""

  return 42

 
```

______________________________________________________________________

```py
 
def main():
  assert answer_to("life") == 42


if __name__ == "__main__":
  main()
 
```

</td>
<td>

```rs
/// Returns answer to a question.
pub fn answer_to(
  py: ::pyo3::Python<'_>,
  question: &str,
) -> ::pyo3::PyResult<i64> {
  ... // Calls function via `pyo3`
}
```

______________________________________________________________________

```rs
pub fn main() -> pyo3::PyResult<()> {
  pyo3::Python::attach(|py| {
    assert_eq!(
      answer_to(py, "universe")?, 42
    );
    Ok(())
  })
}
```

</td>
</tr>
</table>

This project is intended to simplify the integration or transition of existing Python codebases into Rust. You, as a developer, gain immediate access to the Rust type system and countless other benefits of modern compiled languages with the generated bindings. Furthermore, the entire stock of high-quality crates from [crates.io](https://crates.io) becomes at your disposal.

On its own, the generated Rust code does not provide any performance benefits over using the Python code. However, it can be used as a starting point for further optimization if you decide to rewrite performance-critical parts of your codebase in pure Rust.

> [!NOTE]
> Version `0.6` of `pyo3_bindgen` targets the `pyo3` `0.30` API, including `pyo3::Bound<'py, T>`, `IntoPyObject`, and `Python::attach`. Use version `0.4` of `pyo3_bindgen` if you require the old "GIL Refs" API.

## Overview

Publishable packages live under [`crates/`](crates/); runnable,
non-publishable usage examples live under [`examples/`](examples/):

- **[pyo3_bindgen](https://github.com/AndrejOrsula/pyo3_bindgen/tree/main/crates/pyo3_bindgen):** Public API for generation of bindings (in `build.rs` or via procedural macros)
- **[pyo3_bindgen_cli](https://github.com/AndrejOrsula/pyo3_bindgen/tree/main/crates/pyo3_bindgen_cli):** CLI tool for generation of bindings via `pyo3_bindgen` executable
- **[pyo3_bindgen_engine](https://github.com/AndrejOrsula/pyo3_bindgen/tree/main/crates/pyo3_bindgen_engine):** The underlying engine for generation of bindings
- **[pyo3_bindgen_macros](https://github.com/AndrejOrsula/pyo3_bindgen/tree/main/crates/pyo3_bindgen_macros):** Procedural macros for in-place generation

The [browser playground](examples/playground/README.md) runs the generator in
the browser with Pyodide: paste Python source or install a PyPI package, then copy
the bindings or download them as a starter crate.

Public contracts and user guides are indexed under [`docs/`](docs/README.md).

Features of `pyo3_bindgen`:

- **`macros` \[experimental\]:** Enables `import_python!` macro from `pyo3_bindgen_macros` crate
- **`stubs`:** Enables generation from static `.pyi` interfaces without importing their implementation modules; see [Static interface stubs](#static-interface-stubs)
- **`numpy` \[experimental\]:** Maps Python [`numpy::ndarray`](https://numpy.org/doc/stable/reference/generated/numpy.ndarray.html) annotations of unknown dtype to Rust [`numpy::PyUntypedArray`](https://docs.rs/numpy/latest/numpy/struct.PyUntypedArray.html)
- **`num-complex` \[experimental\]:** Maps Python `complex` annotations to [`num_complex::Complex64`](https://docs.rs/num-complex/latest/num_complex/type.Complex64.html)

These features change the generated Rust types. The crate compiling the generated
bindings must therefore declare the corresponding runtime dependencies directly:

```toml
[dependencies]
pyo3 = { version = "0.30", features = ["auto-initialize", "num-complex"] }
numpy = "0.30"       # required by generated `numpy` mappings
num-complex = "0.4"  # required by generated `num-complex` mappings
```

Without these generator features, `complex` remains a `Bound<PyComplex>` and an
`ndarray` annotation falls back to `PyAny`.

## Instructions

These instructions target the unreleased `0.6.0` checkout. Until that release is
published, projects with access to this source can use a local path dependency:
replace `pyo3_bindgen = "=0.6.0"` below with
`pyo3_bindgen = { path = "../pyo3_bindgen/crates/pyo3_bindgen" }`, adjusting the
path relative to the consuming project's `Cargo.toml` and keeping any `features` the
example enables (for example `features = ["macros"]`). Install the matching CLI
from this repository with `cargo install --locked --path crates/pyo3_bindgen_cli`.
The registry installation commands below apply after `0.6.0` is published;
an unversioned installation currently selects the older released API.

Requires Rust 1.85 or newer. Workspace crates use Rust edition 2024; generated
bindings can be compiled by consumers using either edition 2021 or 2024.

> [!WARNING]
> Live generation imports and introspects the requested Python modules. Imports,
> descriptors, annotations, and package initialization can execute arbitrary code with the
> generator process's privileges. Only introspect trusted Python environments;
> use a reviewed external `SchemaIr` for untrusted or isolated inputs. Temporary
> restoration of known standard-library sentinels handles synchronous callbacks,
> but is not a transaction: cyclic or deferred finalizers can run later and retain
> their ordinary Python side effects.

Python 3.14 deferred annotations are requested through public
`annotationlib.Format.STRING` introspection. This preserves callable shape and
typed lowering but does not guarantee side-effect-free metadata access: Python
may execute annotation expressions while producing strings. The generator does
not evaluate captured strings. See Python's
[annotationlib security guidance](https://docs.python.org/3.14/library/annotationlib.html#security-implications-of-introspecting-annotations).

Live APIs support one main CPython interpreter identity for the lifetime of a process. Do not
finalize or reinitialize that interpreter, switch interpreter identities, or use subinterpreters
with live generation. Use a fresh process when interpreter-lifecycle isolation is required.
Multiple callers and threads are supported only while attached to that same interpreter identity.
Process-static `Py<T>` caches are not keyed by interpreter identity, so the first live
operation stores a private token on that interpreter's `sys` module, and a live operation
in an interpreter whose `sys` lacks it fails with an error instead of reusing the caches.
The engine's process-wide coordination protects known engine-managed globals such as output streams
and restored standard-library sentinels; it is not a transaction or sandbox for arbitrary Python
imports, descriptors, callbacks, finalizers, or other Python effects. Other threads can observe the
restored sentinels while an operation runs. Restoration rewrites changed entries in place; it
removes an unchanged key only to repair insertion order a callback disturbed, one key at a time,
and clears a dictionary only when it holds a key that is not an exact `str`. Engine helpers see
the snapshotted dictionaries, except that names other code adds to `builtins` stay visible. When
the operation ends, the engine undoes only its own reassertions: changes other code made in the
meantime, such as `gettext.install()` setting `builtins._` during an import, survive.

### <a href="#-option-1-build-script"><img src="https://rustacean.net/assets/rustacean-flat-noshadow.svg" width="16" height="16"></a> Option 1: Build script

Start with a binary crate using edition 2021 or 2024. Add these dependencies to
`Cargo.toml`; generated bindings refer to `pyo3` directly, so it must be a regular
dependency. The examples below use the workspace's compatible PyO3 version.

```toml
[build-dependencies]
pyo3_bindgen = "=0.6.0"

[dependencies]
pyo3 = { version = "=0.30.1", features = ["auto-initialize"] }
```

Create `tutorial.py` beside `Cargo.toml`:

```py
def answer_to(question: str) -> int:
    """Return the answer to a question."""
    return 42
```

Create `build.rs`. This live source-text workflow executes `tutorial.py` during
generation and writes Rust bindings to `OUT_DIR/bindings.rs`. Only use trusted
Python source and environments. Select the build's shared, linkable interpreter
with `PYO3_PYTHON` when needed; generated consumers still require a compatible
Python runtime.

```rs
//! build.rs
use pyo3_bindgen::{Codegen, Config};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=tutorial.py");
    for name in ["PYO3_PYTHON", "PYTHONPATH", "PYTHONHOME", "VIRTUAL_ENV"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let output = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is missing")?)
        .join("bindings.rs");
    let config = Config::builder()
        .generate_dependencies(false)
        .traverse_submodules(false)
        .build();
    Codegen::new(config)
        .module_from_str(&std::fs::read_to_string("tutorial.py")?, "tutorial")?
        .build_if_changed(output)?;
    Ok(())
}
```

Include the result in `src/main.rs`. Call the generated embedding helper once
before using this module: it executes the embedded Python source in the consumer
process. The build-time interpreter and the consumer's interpreter are separate
processes, so build-time registration alone does not make the module available
at runtime. The helper runs the source in a fresh module registered in
`sys.modules`. A later call reuses a module marked as registered from the same source (the
marker holds a hash of the source); if
`sys.modules` holds any other entry under that name, including a non-module object,
the helper fails with `ImportError` and leaves that entry untouched. If the source raises, the helper
removes the module it registered. Live generation from `module_from_str` follows
the same rule.

```rs
//! src/main.rs
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        tutorial::pyo3_embed_python_source_code(py)?;
        assert_eq!(tutorial::answer_to(py, "life")?, 42);
        Ok(())
    })
}
```

Run `cargo run` from the crate directory. No third-party Python package is needed
for this example. Keep `Cargo.lock` with an application, and track any additional
Python sources or producer-owned environment lock used by a larger build. Cargo
watches the declared file and environment inputs; the generator does not discover
every dynamically imported file or installed-package change. `build_if_changed`
retains byte-identical output when the script does run.

For installed modules, use `module_name("package")` or `module_names([...])`
instead of `module_from_str`. The selected build interpreter must import those
modules, and the consumer's runtime environment must provide them too. Imported
modules have no generated source-embedding helper.

### Working with dynamic values

Use the same `Cargo.toml` and `build.rs` as the live tutorial. Replace `tutorial.py`
with an unannotated function:

```py
def payload():
    return {"answer": 42, "label": "life"}
```

Its generated result is `pyo3::Bound<'py, pyo3::PyAny>`. Use PyO3's ordinary
object methods and fallible extraction in `src/main.rs`:

```rs
use pyo3::prelude::*;

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> PyResult<()> {
    Python::attach(|py| {
        tutorial::pyo3_embed_python_source_code(py)?;
        let value: Bound<'_, PyAny> = tutorial::payload(py)?;
        let answer: i64 = value.get_item("answer")?.extract()?;
        let label: String = value.get_item("label")?.extract()?;
        assert_eq!(answer, 42);
        assert_eq!(label, "life");
        // A mismatched conversion returns a Python error.
        assert!(value.get_item("label")?.extract::<i64>().is_err());
        Ok(())
    })
}
```

Run `cargo run` again. Missing keys and incompatible types produce `PyErr` values
that callers can propagate with `?` or handle. Keep repeated application-specific
conversions in a handwritten wrapper; regenerate the bindings after source changes.

### Omitting Python default arguments

Enable call builders to supply only selected optional arguments. Keep the live
tutorial's `Cargo.toml`, and replace `tutorial.py` with:

```py
def greet(name: str, prefix: str = "Hello") -> str:
    return f"{prefix}, {name}!"
```

Select `GenerationOptions` in `build.rs`:

```rs
use pyo3_bindgen::{Codegen, Config, GenerationOptions};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=tutorial.py");
    for name in ["PYO3_PYTHON", "PYTHONPATH", "PYTHONHOME", "VIRTUAL_ENV"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let output = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is missing")?)
        .join("bindings.rs");
    Codegen::new(Config::builder().generate_dependencies(false).traverse_submodules(false).build())
        .with_generation_options(GenerationOptions::new().with_call_builders(true))
        .module_from_str(&std::fs::read_to_string("tutorial.py")?, "tutorial")?
        .build_if_changed(output)?;
    Ok(())
}
```

Use the generated builder in `src/main.rs`:

```rs
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        tutorial::pyo3_embed_python_source_code(py)?;
        assert_eq!(tutorial::greet_builder(py, "Ada")?.call()?, "Hello, Ada!");
        assert_eq!(tutorial::greet_builder(py, "Ada")?.with_prefix("Hi")?.call()?, "Hi, Ada!");
        Ok(())
    })
}
```

Run `cargo run`. The ordinary `greet(py, name, prefix)` remains available. Entry
points take required arguments; consuming setters supply optional or variadic
arguments; `call` invokes Python using its current defaults. For an Optional
parameter, omitting its setter differs from supplying Rust `None`, which sends
Python `None`. Conversions happen in the entry point or setter and may execute
Python. Builders own their converted values and method receivers, but remain
within the current Python attachment and cannot move between threads.

The CLI selects the same behavior with `--call-builders`, for live input or IR.
Names gain numeric suffixes when they collide with existing generated members.
Positional-only arguments must form a contiguous supplied prefix; nonempty
`*args` require every preceding positional slot. Duplicate typed/raw keywords
fail before the target call. See the [builder contract](docs/CONFIG_CLI_POLICY_MATRIX.md#optional-call-builders)
for inheritance and naming rules.

### Calling inherited methods

Use the live tutorial dependencies and `build.rs` from the build-script example.
Create `tutorial.py` with a base method and a concrete shape:

```py
class Shape:
    def area(self) -> float:
        raise NotImplementedError

    def describe(self) -> str:
        return f"{type(self).__name__} with area {self.area():.2f}"


class Circle(Shape):
    def __init__(self, radius: float) -> None:
        self.radius = radius

    def area(self) -> float:
        return 3.141592653589793 * self.radius**2
```

The default live configuration preserves the generated method-trait hierarchy.
Concrete calls use inherent forwarders, while a base trait provides a shared
interface for generic Rust code. Replace `src/main.rs` with:

```rs
use pyo3::Python;
use tutorial::{Circle, ShapeMethods};

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn describe<S: ShapeMethods>(shape: &S, py: Python<'_>) -> pyo3::PyResult<String> {
    shape.describe(py)
}

fn main() -> pyo3::PyResult<()> {
    Python::attach(|py| {
        tutorial::pyo3_embed_python_source_code(py)?;
        let circle = Circle::new(py, 2.0)?;
        assert_eq!(circle.describe(py)?, "Circle with area 12.57");
        assert_eq!(describe(&circle, py)?, "Circle with area 12.57");
        Ok(())
    })
}
```

Run `cargo run`. `ShapeMethods` works as a generic bound for `Circle`; concrete
calls such as `circle.describe(py)` need no trait import with the default
inherent forwarders. Setting `deduplicate_inherited_members` to `false` keeps
the legacy flat live interface. With deduplication enabled but
`generate_inherent_forwarders` disabled, call methods through their declaring
traits; use fully qualified syntax when generic bounds contain colliding names.
External IR always uses the deduplicated hierarchy. See the
[inheritance lowering contract](docs/EXTERNAL_IR_LOWERING_CONTRACT.md#structural-lowering).

### Handwritten application wrappers

Generated classes already own their Python object handles. An application can
keep one inside a small Rust newtype, validate domain inputs, expose `&self`
methods that take the caller's `Python<'_>` attachment, and return owned Rust
values. The [runnable wallet wrapper](examples/typed_wrapper.rs) demonstrates
contextual errors that retain the original `PyErr`, plus a generic consumer
over an application trait. It also wraps existing Python objects with generated
`isinstance` checks and domain validation, and composes calls through borrowed
generated handles while revalidating returned objects. Its Python fixture is
embedded at build time and registered in the process when the example starts:

```sh
cargo run -p pyo3_bindgen_examples --example typed_wrapper
```

This example enables PyO3 auto-initialization for standalone execution. When adapting
this pattern into a hosted library, pass the host's existing Python attachment
and configure interpreter initialization and linking for that host; generated
handles remain tied to the process's single live interpreter.

For APIs with Python defaults, [call builders](#omitting-python-default-arguments)
can omit arguments. The optional [explicit-`None` mapping](docs/CONFIG_CLI_POLICY_MATRIX.md#optional-type-families)
returns checked Rust `()` for declared Python `None` results. Both can simplify a
handwritten wrapper without adding application policy to the generated bindings.

### Selecting Python symbols

Use the live tutorial's dependencies and select exact Python names before adding
source. Create `tutorial.py`:

```py
def keep(value: int) -> int:
    return value + 1


def omit() -> int:
    return 99
```

Create `build.rs`:

```rs
use pyo3_bindgen::{Codegen, Config, selection::SelectionOptions};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=tutorial.py");
    for name in ["PYO3_PYTHON", "PYTHONPATH", "PYTHONHOME", "VIRTUAL_ENV"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let output = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is missing")?)
        .join("bindings.rs");
    let selected = Codegen::new(Config::builder()
        .generate_dependencies(false).traverse_submodules(false).build())
        .with_selection(SelectionOptions::new(["tutorial.keep"]))?
        .module_from_str(&std::fs::read_to_string("tutorial.py")?, "tutorial")?
        .generate_artifact_with_selection()?;
    assert_eq!(selected.manifest().roots(), ["tutorial.keep"]);
    assert!(!selected.generated().artifact.contents().contains("pub fn omit"));
    selected.generated().artifact.write(output)?;
    Ok(())
}
```

Use `src/main.rs`, then run `cargo run`:

```rs
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        tutorial::pyo3_embed_python_source_code(py)?;
        assert_eq!(tutorial::keep(py, 41)?, 42);
        Ok(())
    })
}
```

Selection retains required owners, ancestors, aliases and referenced local types.
Use `SelectionOptions::with_referenced_types(ReferencedTypes::Dynamic)` from the
same `selection` module to allow explained dynamic mappings for omitted type
references. A module or class root selects its available surface; properties and
enums stay atomic. Empty, missing or disabled roots fail. Roots are exact Python
names, including `__init__` and `__call__`; they are not patterns or generated Rust
helper names. Activate selection before live or external-IR source registration.

The CLI uses `--root tutorial.keep`, with repeatable roots and optional
`--referenced-types dynamic`. For example, with `tutorial.py` in the current
directory: `PYTHONPATH=. pyo3_bindgen -m tutorial --root tutorial.keep -o bindings.rs`.
Selection follows full acquisition: live imports and source execution still occur.
External IR uses the same options and remains execution-free during generation.

`selected.manifest_artifact()` contains bounded semantic-manifest JSON,
associated with the exact Rust SHA-256 and byte length. It describes the actual
surface and explains retained symbols and dynamic fallback. The manifest is
returned in memory. To deliver the manifest with separate advisory producer
completeness, add `--semantic-manifest semantic.json`. `--analysis analysis.json` may accompany it. Rust, manifest and
analysis come from one selected generation.
All requested generated files participate in `--check`. The facade equivalent is
`generate_artifact_with_selection_output(SelectionOutputOptions::default())`,
followed by `publication::Request::with_semantic_manifest(path)`. Semantic
comparison uses `pyo3_bindgen compare old.json new.json --format json`; its default
policy rejects breaking changes in either Rust or Python calling requirements.
`--fail-on review`, `any`, or `none` adjusts valid-comparison CI policy. Different generation policies or explicitly incomplete inputs are errors.
The comparison describes observed APIs, not Python runtime equivalence. Existing generation/build, analysis and precision terminals also
honor selection. See the [selection contract](docs/CONFIG_CLI_POLICY_MATRIX.md#symbol-selection-and-semantic-manifest).

### <a href="#-option-2-procedural-macros-experimental"><img src="https://www.svgrepo.com/show/269868/lab.svg" width="16" height="16"></a> Option 2: Procedural macros (experimental)

As an alternative to build scripts, you can use procedural macros to generate the bindings in-place. First, add `pyo3_bindgen` as a **regular dependency** to your [`Cargo.toml`](https://doc.rust-lang.org/cargo/reference/manifest.html) manifest and enable the `macros` feature. Add `pyo3` directly because the generated paths refer to that crate.

```toml
[dependencies]
pyo3 = { version = "0.30", features = ["auto-initialize"] }
pyo3_bindgen = { version = "0.6", features = ["macros"] }
```

Subsequently, the `import_python!` macro can be used to generate Rust bindings for the selected Python modules anywhere in your crate. As demonstrated in the example below, Rust bindings are generated for the "math" Python module and can directly be used in the same scope. Similar to the previous approach, call the generated bindings while attached to Python via `pyo3::Python::attach`.

> [!NOTE]
> As opposed to using build scripts, this approach does not offer the same level of customization via `pyo3_bindgen::Config`. Furthermore, the procedural macro is quite experimental and might not work in all cases.

> [!WARNING]
> `import_python!` imports and introspects Python during compile time. Module
> initialization, descriptors, package hooks, and annotations can execute arbitrary
> code with the compiler process's privileges. Use this macro only with trusted
> Python environments; use a reviewed external `SchemaIr` when compile-time Python
> execution is not acceptable.

Cargo reruns an expansion when an imported `.py` source file of the requested
top-level package changes, or when the compile-time `PYTHONPATH` or `PYTHONHOME`
changes. Built-in and extension modules, modules outside the package, imports that
happen only at run time, packages installed or removed elsewhere, and data files
are not tracked; run `cargo clean -p <crate>` for the invoking crate after changing
those. The macro needs a host build that links libpython: with
`PYO3_BUILD_EXTENSION_MODULE` set, even to an empty value, every invocation reports that
as a compile error.

```rs
use pyo3_bindgen::import_python;
import_python!("math");

// Which Pi do you prefer?
// a) 🐍 Pi from Python "math" module
// b) 🦀 Pi from Rust standard library
// c) 🥧 Pi from your favourite bakery
pyo3::Python::attach(|py| {
    let python_pi = math::pi(py).unwrap();
    let rust_pi = std::f64::consts::PI;
    assert_eq!(python_pi, rust_pi);
})
```

### <a href="#-option-3-cli-tool"><img src="https://www.svgrepo.com/show/353478/bash-icon.svg" width="16" height="16"></a> Option 3: CLI tool

For a quick start and testing purposes, you can use the `pyo3_bindgen` executable to generate and inspect bindings for the selected Python modules. The executable is available as a standalone package and can be installed via `cargo`.

```bash
cargo install --locked --version '=0.6.0' pyo3_bindgen_cli
```

Install the CLI with mapping features when those generated types are desired:

```bash
cargo install --locked --version '=0.6.0' pyo3_bindgen_cli --features numpy,num-complex
```

Afterwards, run the `pyo3_bindgen` executable to generate Rust bindings for the selected Python modules. The generated bindings are printed to STDOUT by default, but they can also be written to a file via the `-o` option (see `pyo3_bindgen --help` for more options).

```bash
pyo3_bindgen -m os sys numpy -o bindings.rs
```

Recursive live submodule discovery is best-effort by default. When `--report` is used, each
attempted origin and final emitted/skipped/failed/truncated outcome is path-qualified and the report
includes deterministic totals. Use `--strict-completeness` to fail before replacing output whenever
optional live discovery is incomplete. Library callers select the same policy with
`Config::strict_completeness`; it does not apply to `--ir`.

The CLI process contract uses stable exit classes: `0` means complete success, `1` means failure
without a visible or uncertain primary publication, `2` means command-line usage rejection, and
`3` means a failed operation has visible primary output, uncertain output/report delivery,
or output/report durability that could not be proved. A durable diagnostic report alone does
not change a primary failure from `1` to `3`. Machine-readable
failures are written as `ERROR[stable_code]: ...` on stderr; human-readable prose is not part of the
contract. When a distinct report target is independently safe, its version-1 diagnostics also use
stable report-level codes; those finer diagnostic categories are not required to equal the stderr
operation code.

Reusable command integrations can use the facade's `publication::{Request, Session, Outcome}`
API, which owns command delivery state while the engine keeps path identity, locks, and atomic writes.

Use `--write-if-changed` with file output to retain byte-identical bindings:

```sh
pyo3_bindgen --ir schema.json -o bindings.rs --write-if-changed
```

Equal bytes retain the file's modification time, identity, and permissions;
changed bytes use atomic replacement, and requested reports are still written. The
flag conflicts with `--check` and requires `--output` or `--output-dir`. Library
callers use `Codegen::build_if_changed` or `build_if_changed_with_report`, which
return an `ArtifactUpdate`. Generation still runs; retaining a file does not
promise that Cargo skips every compilation.

Request a separate explanation of the selected Rust types with `--analysis`:

```sh
pyo3_bindgen --ir schema.json -o bindings.rs --analysis analysis.json
```

The JSON contains canonical source positions, actual owned/parameter
Rust mappings, stable reason codes, emitted locations and the exact Rust SHA-256
(default cap 64 MiB, `--max-analysis-bytes`). Rust is delivered first, then
analysis; a later sidecar failure is partial delivery (exit 3).

Use `--precision-budget 0` to reject every selected fallback before publication.
It works without a sidecar. Intentional `Any` is excluded by default; repeated
`--precision-reason CODE` values replace the selected reason set, and repeated
`--precision-symbol PATTERN` values restrict canonical source symbols. Patterns
are exact names, `prefix.*`, or `*`; every supplied pattern must match. Filters
restrict explanations and policy, while generated Rust stays unchanged. Numeric
limits count each canonical position once, including shared inherited/alias
locations. Precision does not redefine discovery completeness or `--deny-warnings`.
See the [analysis and CLI contracts](docs/CONFIG_CLI_POLICY_MATRIX.md) for error
codes and scope.

### Capturing and replaying Python interfaces

Capture a trusted Python interface once, review the JSON, then generate Rust from
that document. Capture imports and introspects Python with the process's privileges.
Replay through `--ir` does not execute Python; the generator still has its normal
PyO3 build/link requirements, and calling the generated bindings needs the actual
Python module at runtime.

In a new Rust binary crate using edition 2021 or 2024, add:

```toml
[dependencies]
pyo3 = { version = "=0.30.1", features = ["auto-initialize"] }
```

Create `captured_tutorial.py` beside `Cargo.toml`:

```py
def answer(value: int = 40, *, offset: int = 2) -> int:
    return value + offset
```

With the CLI installed, capture this module from the crate directory:

```sh
env PYTHONPATH=. pyo3_bindgen capture --module-name captured_tutorial --no-traverse-submodules --allow-partial --output capture.json
```

Strict capture is the default and refuses output when discovery or representation
is incomplete. This example explicitly permits partial capture because overload
inspection completeness depends on the standard-library provider. Capture uses
`typing.get_overloads` when available; when it is absent,
`typing_extensions.get_overloads` may still supply groups for partial capture,
but capture records an `overloads_unavailable` completeness loss. Extension
groups do not establish that all overload facts were available.
Review `extensions["pyo3_bindgen.capture"].assessment`: `discovery.complete`
describes source discovery, while `representation.complete` and `losses` describe
what the IR could retain. An IR generation success does not recover lost source
semantics. Keep the reviewed capture and a producer-owned environment lock with
the application; the manifest describes the producer's environment but does not
recreate or authenticate it. `--distribution NAME` records selected installed
distribution versions, and `--provenance KEY=VALUE` records explicit caller facts.

Generate the Rust file and a separate replay report:

```sh
pyo3_bindgen --ir capture.json --call-builders --output src/bindings.rs --report replay-report.json
```

Replay checks the manifest's association with the decoded schema and reports
producer losses separately from actual generation completeness. Its configuration
comes from the replay command, so `--call-builders` is selected here independently
of capture. Existing `--deny-warnings` and `--warning-budget` policies can reject
capture warnings before publishing Rust. Capture stdout contains JSON; replay
stdout contains Rust when no output file is requested. Both file workflows support
`--check` and `--write-if-changed`. Capture's default inclusive byte cap is 64 MiB;
set `--max-capture-bytes` explicitly to change it.

Create `src/main.rs`:

```rs
include!("bindings.rs");

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        assert_eq!(captured_tutorial::answer_builder(py)?.call()?, 42);
        assert_eq!(
            captured_tutorial::answer_builder(py)?.with_value(7)?.with_offset(3)?.call()?,
            10,
        );
        Ok(())
    })
}
```

Run with the original module on Python's import path:

```sh
env PYTHONPATH=. cargo run
```

The captured interface contains no embedded implementation. Python owns the
default values used by omitted builder arguments. See the [capture and replay contract](docs/EXTERNAL_IR_LOWERING_CONTRACT.md)
for supported representations and metadata compatibility.

### Environment diagnosis

Use `doctor` to inspect generator/PyO3/compiler versions, the build target and
Python ABI, effective generator features, the linked CPython library, and current
environment/PATH observations. Its default inspection neither starts Python nor
executes a discovered Python executable.

```bash
pyo3_bindgen doctor
pyo3_bindgen doctor --json
```

Runtime `PYO3_PYTHON` cannot retarget an already-linked
binary. PyPy/GraalPy do not support runtime inspection, but external-IR
generation remains available. See the [doctor contract](CONFIG_CLI_POLICY_MATRIX.md#environment-diagnosis)
for output and exit codes.

**Security:** `--initialize` starts trusted Python, including startup hooks.
`--module-name` additionally imports trusted modules and implies initialization.
These actions execute code with your process's privileges.

```bash
pyo3_bindgen doctor --initialize
pyo3_bindgen doctor --json --module-name math --timeout-seconds 10
```

The optional probe reports actual implementation/version, executable, prefixes,
`sys.path`, ordered module outcomes and captured stdout/stderr. It runs in a fresh
process with a default 30-second deadline and retains at most 1 MiB per captured
stream, in memory only. These guards are not a sandbox or hard
memory/disk/process-tree limits.
Ordinary bytecode-cache writes are disabled; trusted imports can have other effects.
No packages are installed and no persistent environment repair is attempted.

Repeat `--require-feature numpy` or `--require-feature num-complex` to diagnose
missing effective Cargo features. Exit 0 means no error diagnostics; warnings can
remain. Diagnosis failures use exit 1, invalid arguments exit 2, and stdout
write/flush failure exit 3. `doctor --help` lists the available controls.

### Reproducible schema builds

A separate binary crate can generate from a checked-in `SchemaIr` JSON document.
This example describes the standard library's `math.sqrt` without importing it
during generation. Add these dependencies to `Cargo.toml`:

```toml
[build-dependencies]
pyo3_bindgen = "=0.6.0"
serde_json = "1"

[dependencies]
pyo3 = { version = "=0.30.1", features = ["auto-initialize"] }
```

Save this reviewed interface as `schema.json` beside the manifest. The producer
owns its agreement with the runtime Python API; generation does not verify that
the named function exists or behaves as declared.

```json
{
  "modules": [
    {
      "name": "math",
      "is_package": false,
      "functions": [
        {
          "name": "math.sqrt",
          "kind": "Function",
          "params": [
            {
              "name": "x",
              "kind": "PositionalOnly",
              "annotation": "float",
              "has_default": false
            }
          ],
          "return_type": "float"
        }
      ]
    }
  ]
}
```

Create `build.rs` to declare and read that input:

```rs
use pyo3_bindgen::{Codegen, SchemaIr};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-env-changed=PYO3_BINDGEN_SCHEMA");
    let schema_path = PathBuf::from(
        std::env::var_os("PYO3_BINDGEN_SCHEMA").unwrap_or_else(|| "schema.json".into()),
    );
    println!("cargo:rerun-if-changed={}", schema_path.display());
    let schema: SchemaIr = serde_json::from_slice(&std::fs::read(schema_path)?)?;
    let output = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is missing")?)
        .join("bindings.rs");
    Codegen::default()
        .modules_from_ir(schema)?
        .build_if_changed(output)?;
    Ok(())
}
```

Create `src/main.rs` and run `cargo run`. Calling the generated function imports
`math` in the consumer's Python runtime; no source-embedding helper is needed.

```rs
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        assert_eq!(math::sqrt(py, 81.0)?, 9.0);
        assert!(math::sqrt(py, -1.0).is_err());
        Ok(())
    })
}
```

Cargo's
[change-detection rules](https://doc.rust-lang.org/cargo/reference/build-scripts.html#change-detection)
track the declared schema path and environment variable; the generated output
comparison happens only when the build script runs. Keep this schema, the
application's `Cargo.lock`, and the producer's input/environment lock under version
control.

For live build scripts, declare known Python source files and relevant environment
variables such as `PYO3_PYTHON`, `PYO3_ENVIRONMENT_SIGNATURE`, `PYTHONPATH`,
`PYTHONHOME`, `VIRTUAL_ENV`, and `CONDA_PREFIX` with the corresponding Cargo directives. Also track a producer-owned
environment lock or input manifest and recreate that environment when it changes.
Dynamic imports and installed-package changes are not universally discoverable from
module names; the generator does not infer a complete Cargo dependency list or pin
that environment.

The built-in external-IR path does not initialize, attach to, or execute a Python interpreter. The
generator itself still builds on PyO3 and may retain the platform's normal `libpython` link/load
requirement. Custom `BindingSource` adapters acquire and materialize their input outside this
execution-free guarantee; their transport, parser, trust, and side effects remain the adapter's
responsibility.

The CLI emits structured lifecycle, source, generation, lock, report, and artifact
events through `tracing`. Engine and capture-replay warnings remain visible by default. Set `RUST_LOG`
to inspect phase timings and fields without mixing telemetry into generated STDOUT:

```bash
RUST_LOG=pyo3_bindgen_cli=info,pyo3_bindgen_engine=debug pyo3_bindgen --ir schema.json -o bindings.rs
```

Library consumers receive the same engine events but retain control of subscriber
installation and formatting.

## Static interface stubs

Build the CLI with `--features stubs` to generate from `.pyi` files without
importing their implementation modules; other builds list `stub` in
`pyo3_bindgen --help` but reject it with a usage error naming the feature:

```bash
pyo3_bindgen stub --source-root ./stubs --module-name my_package \
  --python-version 3.14 --platform linux --output schema.json
pyo3_bindgen --ir schema.json --output bindings.rs
```

The explicit target profile selects supported version/platform guards. Strict
production rejects unsupported declarations; `--allow-partial` keeps the
representable subset with visible diagnostics. Source roots, imports, bytes,
syntax nodes, and nesting are bounded. See the
[accepted syntax and producer contract](docs/PRODUCER_SUPPORT.md#static-stubs).
The Rust API exposes `StubOptions`, `StubTargetProfile`, `produce_stubs`, and
`Codegen::modules_from_stub` through the same optional feature.

## Optional type mappings

`GenerationOptions` can independently enable explicit `None` returns, finite
literal unions, overload entry points, fixed NumPy dtype/rank mappings, async
Task adapters, flag/open enum values, enum alias identity, and nested classes.
Choose these options before registering live modules. They are disabled by
default; the [type-family contract](docs/CONFIG_CLI_POLICY_MATRIX.md#optional-type-families)
lists their Rust setters, CLI flags, metadata requirements, and fallback behavior.
Use capture/replay and generated-consumer checks when adopting a mapping for a
Python package.

## Current limitations

Generated type precision depends on Python annotations and supported mappings;
dynamic values may require explicit PyO3 extraction. Review the
[analysis contract](docs/CONFIG_CLI_POLICY_MATRIX.md#observed-generation-analysis)
when precision matters. Direct generated calls require values for parameters with
Python defaults; opt-in call builders can omit them. Async functions retain their
raw coroutine or async-generator handles. Opt-in Task adapters support declared
coroutine results on an application-owned Python event loop; async generators
still require application-managed iteration. See the
[call-builder contract](docs/CONFIG_CLI_POLICY_MATRIX.md#optional-call-builders)
and [lowering contract](docs/EXTERNAL_IR_LOWERING_CONTRACT.md).

If generation panics or generated code fails to compile for a supported input,
please [report a bug](https://github.com/AndrejOrsula/pyo3_bindgen/issues/new)
with a reproducible Python source or schema fixture.

## License

This project is dual-licensed to be compatible with the Rust project, under either the [MIT](https://opensource.org/license/mit/) or [Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0) licenses.

## Contributing

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

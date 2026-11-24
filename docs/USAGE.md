# Usage guide

## Run a bundled Rust consumer

Run the example from the repository checkout.

```sh
cargo run --locked -p pyo3_bindgen_examples --example math
```

The example reads Python's `math.pi`, checks it against Rust's `std::f64::consts::PI`,
and prints `Python Pi: 3.141592653589793`.
For a consumer crate, choose a workflow below.

## Choose a workflow

- [Build script](#option-1-build-script) to generate bindings whenever a Rust crate builds.
- [Procedural macro](#option-2-procedural-macros-experimental) to generate in place with `import_python!`.
- [CLI](#option-3-cli-tool) to inspect bindings or write a file.
- [Checked-in schema](#reproducible-schema-builds) to generate without executing Python.

Use Rust 1.85 or newer, edition 2021 or 2024, and a shared CPython installation.
Set `PYO3_PYTHON` before building if PyO3 needs to use a particular interpreter.
The examples use `pyo3_bindgen` 0.6.0. To use a sibling source checkout before
that version is published, set the build dependency to
`pyo3_bindgen = { path = "../pyo3_bindgen/crates/pyo3_bindgen" }`. Adjust the
path relative to the consuming crate and keep any `features` from the example.

Live generation imports Python code. Descriptors, callbacks, and annotation
lookups can run code with the process's privileges. Use only trusted Python
environments. Each process supports one main CPython interpreter for live
generation. Start a fresh process to switch or reinitialize the interpreter.

### Option 1: Build script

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

### Option 2: Procedural macros (experimental)

Add `pyo3_bindgen` as a regular dependency and enable its `macros` feature.
Generated code refers directly to `pyo3`, so list that dependency too.

```toml
[dependencies]
pyo3 = { version = "0.30", features = ["auto-initialize"] }
pyo3_bindgen = { version = "0.6", features = ["macros"] }
```

`import_python!` imports and inspects the requested modules during compilation.
Use the macro only with trusted Python environments. Use a build script for
configuration through `Config` or for generation from a reviewed interface.

Cargo reruns an expansion when an imported `.py` source file of the requested
top-level package changes, or when the compile-time `PYTHONPATH` or `PYTHONHOME`
changes. Built-in and extension modules, modules outside the package, imports that
happen only at run time, packages installed or removed elsewhere, and data files
are not tracked; run `cargo clean -p <crate>` for the invoking crate after changing
those. The macro needs a host build that links libpython: with
`PYO3_BUILD_EXTENSION_MODULE` set, even to an empty value, every invocation reports that
as a compile error.

```rs
pyo3_bindgen::import_python!("math");

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        assert_eq!(math::pi(py)?, std::f64::consts::PI);
        Ok(())
    })
}
```

### Option 3: CLI tool

From the repository root, install the CLI that matches the checkout:

```sh
cargo install --locked --path crates/pyo3_bindgen_cli
```

When version 0.6.0 is available on crates.io, install it with
`cargo install --locked --version '=0.6.0' pyo3_bindgen_cli`. Add
`--features numpy,num-complex` to enable those type mappings.

In a Rust binary crate, generate `math.sqrt` into `src/bindings.rs`. To start
from an empty directory, run `cargo new --bin sqrt-consumer` and
`cd sqrt-consumer` first. Omit `-o` to print the Rust source.

```sh
pyo3_bindgen -m math --root math.sqrt -o src/bindings.rs
```

Add PyO3 to the crate’s `Cargo.toml`. Generated bindings use it directly, and
`auto-initialize` starts Python for this executable.

```toml
[dependencies]
pyo3 = { version = "=0.30.1", features = ["auto-initialize"] }
```

Include the generated file from `src/main.rs`. The live `sqrt` binding returns a
Python value. PyO3’s `extract` converts it to a Rust `f64`.

```rs
use pyo3::{Python, types::PyAnyMethods};

include!("bindings.rs");

fn main() -> pyo3::PyResult<()> {
    Python::attach(|py| {
        let result = math::sqrt(py, 81.0)?.extract::<f64>()?;
        println!("{result}");
        Ok(())
    })
}
```

Run `cargo run` from the crate directory. It prints `9`.

Live recursive discovery is best-effort. Use `--strict-completeness` to reject incomplete optional discovery. `--write-if-changed` keeps byte-identical output files; it works with live or IR generation and conflicts with `--check`.

For reviewed JSON, `--ir schema.json` generates without executing Python. Retain byte-identical output with `--write-if-changed`:

```sh
pyo3_bindgen --ir schema.json -o bindings.rs --write-if-changed
```

Add `--analysis FILE` to explain generated type choices:

```sh
pyo3_bindgen --ir schema.json -o bindings.rs --analysis analysis.json
```

Use `--precision-budget 0` to reject selected fallbacks. See the [CLI policy contract](CONFIG_CLI_POLICY_MATRIX.md) for output behavior, diagnostics, and stable error codes.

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
fail before the target call. See the [builder contract](CONFIG_CLI_POLICY_MATRIX.md#optional-call-builders)
for inheritance and naming rules.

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

Use exact Python names such as `tutorial.keep`; the CLI form is
`pyo3_bindgen -m tutorial --root tutorial.keep -o bindings.rs`. Missing,
disabled or unsupported roots fail. Selection happens after acquisition, so live
imports and source execution still occur; external IR remains execution-free.
See the [selection contract](CONFIG_CLI_POLICY_MATRIX.md#symbol-selection-and-semantic-manifest)
for closure, dynamic type references, semantic manifests, comparison, and failure
rules.

`selected.manifest_artifact()` returns a semantic manifest associated with the
generated Rust bytes. Request a manifest or analysis sidecar during the same
generation; `--check` checks requested artifacts without rewriting them. See
[observed analysis](CONFIG_CLI_POLICY_MATRIX.md#observed-generation-analysis),
[analysis delivery](CONFIG_CLI_POLICY_MATRIX.md#coordinated-analysis-delivery),
and [analysis CLI controls](CONFIG_CLI_POLICY_MATRIX.md#process-analysis-controls)
for formats, limits, and delivery failures.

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
[inheritance lowering contract](EXTERNAL_IR_LOWERING_CONTRACT.md#structural-lowering).

### Handwritten application wrappers

Generated classes already own their Python object handles. An application can
keep one inside a small Rust newtype, validate domain inputs, expose `&self`
methods that take the caller's `Python<'_>` attachment, and return owned Rust
values. The [runnable wallet wrapper](../examples/typed_wrapper.rs) demonstrates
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
can omit arguments. The optional [explicit-`None` mapping](CONFIG_CLI_POLICY_MATRIX.md#optional-type-families)
returns checked Rust `()` for declared Python `None` results. Both can simplify a
handwritten wrapper without adding application policy to the generated bindings.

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

Without `--allow-partial`, capture writes nothing unless it represents the whole
interface. Review partial losses before replay. Keep the schema with the
producer's Python environment lock; capture does not authenticate who produced it. See the
[capture manifest](EXTERNAL_IR_LOWERING_CONTRACT.md#capture-manifest) and
[replay rules](EXTERNAL_IR_LOWERING_CONTRACT.md#replay-interpretation).

Generate the Rust file and a separate replay report:

```sh
pyo3_bindgen --ir capture.json --call-builders --output src/bindings.rs --report replay-report.json
```

Replay validates the schema association and reports producer losses separately
from generation completeness. Replay options such as `--call-builders` are chosen
independently. Capture and replay support `--check` and `--write-if-changed` for
file output; delivery errors follow the [capture process contract](CONFIG_CLI_POLICY_MATRIX.md#capture-process-controls).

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

The captured interface contains no embedded implementation; Python supplies the
runtime module and defaults. See the [external-IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md)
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

Cargo tracks the declared schema path and environment variable when the build
script runs. Keep the schema, `Cargo.lock`, and producer input/environment lock
under version control.

Live build scripts should declare known Python files and relevant interpreter
variables as Cargo inputs; dynamic imports and installed-package changes are not
universally discoverable.

The built-in external-IR path does not execute Python, though PyO3 may retain its
normal `libpython` link/load requirement. See the
[external-IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md) for schema and adapter
boundaries.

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
[accepted syntax and producer contract](PRODUCER_SUPPORT.md#static-stubs).
The Rust API exposes `StubOptions`, `StubTargetProfile`, `produce_stubs`, and
`Codegen::modules_from_stub` through the same optional feature.

## Optional type mappings

The generated crate must declare the dependencies its bindings use. With the
`numpy` feature, add `numpy = "0.30"` for `numpy::PyUntypedArray`. With
`num-complex`, add `num-complex = "0.4"` and enable PyO3's `num-complex` feature
for `num_complex::Complex64`. Without these generator features, an `ndarray`
annotation falls back to `PyAny` and Python `complex` maps to `Bound<PyComplex>`.

`GenerationOptions` can independently enable explicit `None` returns, finite
literal unions, overload entry points, fixed NumPy dtype/rank mappings, async
Task adapters, flag/open enum values, enum alias identity, and nested classes.
Choose these options before registering live modules. They are disabled by
default; the [type-family contract](CONFIG_CLI_POLICY_MATRIX.md#optional-type-families)
lists their Rust setters, CLI flags, metadata requirements, and fallback behavior.
Use capture/replay and generated-consumer checks when adopting a mapping for a
Python package.

## Current limitations

Generated type precision depends on Python annotations and supported mappings;
dynamic values may require explicit PyO3 extraction. Review the
[analysis contract](CONFIG_CLI_POLICY_MATRIX.md#observed-generation-analysis)
when precision matters. Direct generated calls require values for parameters with
Python defaults; opt-in call builders can omit them. Async functions retain their
raw coroutine or async-generator handles. Opt-in Task adapters support declared
coroutine results on an application-owned Python event loop; async generators
still require application-managed iteration. See the
[call-builder contract](CONFIG_CLI_POLICY_MATRIX.md#optional-call-builders)
and [lowering contract](EXTERNAL_IR_LOWERING_CONTRACT.md).

If generation panics or generated code fails to compile for a supported input,
please [report a bug](https://github.com/AndrejOrsula/pyo3_bindgen/issues/new)
with a reproducible Python source or schema fixture.

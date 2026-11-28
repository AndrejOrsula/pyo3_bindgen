# Usage guide

<a id="run-a-bundled-rust-consumer"></a>

[Quick start](../README.md#quick-start)

## Choose a workflow

- [Build script](#option-1-build-script) for bindings generated when Cargo builds.
- [Procedural macro](#option-2-procedural-macros-experimental) for compile-time generation with `import_python!`.
- [CLI](#option-3-cli-tool) to generate or check a file.
- [Checked-in schema](#reproducible-schema-builds) to generate without running Python.

Use Rust 1.85+, edition 2021 or 2024, and CPython with shared `libpython`. Set
`PYO3_PYTHON` before building. Until 0.6.0 is published, use
`pyo3_bindgen = { path = "../pyo3_bindgen/crates/pyo3_bindgen" }` in the example's
dependency section, adjusting the path from your crate.

Live generation runs Python imports, callbacks, descriptors, and annotation
lookups with your process's privileges. Restart to switch its single CPython
interpreter.

### Option 1: Build script

Add these dependencies to your binary crate. Generated code uses `pyo3` directly.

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

Save this as `build.rs`. It runs `tutorial.py` and writes
`OUT_DIR/bindings.rs`; the compiled program needs a compatible Python runtime.

```rs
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

In `src/main.rs`, call the helper to load the module. It creates a `sys.modules`
entry or reuses one with the same source hash. A conflicting entry raises
`ImportError`; failed execution removes the helper's entry. `module_from_str`
uses the same rules.

```rs
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        tutorial::pyo3_embed_python_source_code(py)?;
        assert_eq!(tutorial::answer_to(py, "life")?, 42);
        Ok(())
    })
}
```

Run `cargo run` from the crate directory. Keep both `Cargo.lock` and the Python
environment lock. Declare extra Python source files so Cargo tracks them;
dynamic imports and package installs do not trigger rebuilds. `build_if_changed`
keeps identical output unchanged.

For installed modules, use `module_name("package")` or `module_names([...])`;
install the package for both build and runtime Python. Installed modules need no
embedding helper. Use `module_from_str` to embed source.

### Option 2: Procedural macros (experimental)

Add `pyo3_bindgen` with the `macros` feature and add `pyo3` as a direct dependency.

```toml
[dependencies]
pyo3 = { version = "0.30", features = ["auto-initialize"] }
pyo3_bindgen = { version = "0.6", features = ["macros"] }
```

`import_python!` imports and inspects modules during compilation. Use a build
script when you need `Config` options or a reviewed interface.

Cargo reruns expansion when package `.py` files or compile-time `PYTHONPATH` or
`PYTHONHOME` change. It does not track built-in or extension modules, files
outside the package, runtime-only imports, installed packages, or data files;
after those change, run `cargo clean -p <crate>`. The host build must link
libpython. If `PYO3_BUILD_EXTENSION_MODULE` is set, even to empty, compilation fails.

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

From the repository root, install the checkout's CLI:

```sh
cargo install --locked --path crates/pyo3_bindgen_cli
```

After 0.6.0 reaches crates.io, install it with
`cargo install --locked --version '=0.6.0' pyo3_bindgen_cli`. Add
`--features numpy,num-complex` to either command for NumPy and complex-number mappings.

In a binary crate, generate `math.sqrt` into `src/bindings.rs`. For a new crate,
run `cargo new --bin sqrt-consumer && cd sqrt-consumer`. Omit `-o` to print Rust
source instead of writing a file.

```sh
pyo3_bindgen -m math --root math.sqrt -o src/bindings.rs
```

Add PyO3 to `Cargo.toml`. The `auto-initialize` feature starts Python for this
executable.

```toml
[dependencies]
pyo3 = { version = "=0.30.1", features = ["auto-initialize"] }
```

Include the generated file in `src/main.rs`. The live binding returns a Python
value; PyO3's `extract` converts it to `f64`.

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

Live discovery may miss optional modules. `--strict-completeness` makes that an
error. `--write-if-changed` keeps identical output untouched.

To generate without Python, pass reviewed JSON with `--ir schema.json` (see
[schema builds](#reproducible-schema-builds)). `--analysis FILE` explains type
choices; `--precision-budget 0` rejects selected fallbacks.
`--write-if-changed` conflicts with `--check`. See the
[CLI policy contract](CONFIG_CLI_POLICY_MATRIX.md) for output behavior and error codes.

### Working with dynamic values

Using the build-script example's dependencies and `build.rs`, replace
`tutorial.py` with:

```py
def payload():
    return {"answer": 42, "label": "life"}
```

The generated function returns `Bound<'py, PyAny>`. Use PyO3 object methods and
fallible extraction:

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
        assert!(value.get_item("label")?.extract::<i64>().is_err());
        Ok(())
    })
}
```

Missing keys and incompatible types return `PyErr`; use `?` to propagate errors.
Put reusable conversions in a handwritten wrapper so regeneration keeps them.

### Omitting Python default arguments

In the [build-script example](#option-1-build-script), keep its `Cargo.toml` and
replace `tutorial.py` with:

```py
def greet(name: str, prefix: str = "Hello") -> str:
    return f"{prefix}, {name}!"
```

Add this after `Codegen::new(config)` in `build.rs`.

```rs
        .with_generation_options(pyo3_bindgen::GenerationOptions::new().with_call_builders(true))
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

The ordinary `greet(py, name, prefix)` still works. Give required arguments to
the builder and optional ones through setters. An omitted setter uses Python's
default; Rust `None` sends Python `None`. Conversions may run Python before
`call`. Builders keep Python handles on the current thread and attachment.

On the CLI, use `--call-builders` with live input or IR. The [builder contract](CONFIG_CLI_POLICY_MATRIX.md#optional-call-builders)
covers positional-only and variadic arguments, duplicate keywords, inheritance,
and helper-name collisions.

### Selecting Python symbols

In the [build-script example](#option-1-build-script), keep its `Cargo.toml` and
replace `tutorial.py` with:

```py
def keep(value: int) -> int:
    return value + 1


def omit() -> int:
    return 99
```

In `build.rs`, replace the chain starting at `Codegen::new(config)` and ending
at `.build_if_changed(output)?;` with:

```rs
    let selected = Codegen::new(config)
        .with_selection(pyo3_bindgen::selection::SelectionOptions::new(["tutorial.keep"]))?
        .module_from_str(&std::fs::read_to_string("tutorial.py")?, "tutorial")?
        .generate_artifact_with_selection()?;
    assert_eq!(selected.manifest().roots(), ["tutorial.keep"]);
    assert!(!selected.generated().artifact.contents().contains("pub fn omit"));
    selected.generated().artifact.write(output)?;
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

Select symbols by exact Python name, such as `tutorial.keep`. CLI:
`pyo3_bindgen -m tutorial --root tutorial.keep -o bindings.rs`. Missing,
disabled, or unsupported roots fail. Live selection still imports and reads
source; external IR does not run Python. The
[selection contract](CONFIG_CLI_POLICY_MATRIX.md#symbol-selection-and-semantic-manifest)
covers dependencies, manifests, comparison, and errors.

`selected.manifest_artifact()` returns a manifest tied to the generated Rust.
Request manifests or analysis during generation. `--check` checks files without
rewriting. The [analysis contract](CONFIG_CLI_POLICY_MATRIX.md#observed-generation-analysis)
covers formats, limits, and delivery.

### Calling inherited methods

Using the build-script example's dependencies and `build.rs`, create
`tutorial.py` with a base method and concrete shape:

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

Live generation creates method traits for inheritance. Concrete calls use
forwarders; a base trait supports generic Rust code. Replace `src/main.rs` with:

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

Use `ShapeMethods` as a generic bound for `Circle`; default forwarders allow
`circle.describe(py)` without importing the trait. Set
`deduplicate_inherited_members` to `false` for the legacy flat live interface.
Without forwarders, call declaring traits directly; qualify colliding bounds.
External IR always deduplicates. See the
[inheritance lowering contract](EXTERNAL_IR_LOWERING_CONTRACT.md#structural-lowering).

### Handwritten application wrappers

Generated classes own Python handles. A Rust newtype can validate inputs and
expose `&self` methods through the caller's `Python<'_>` attachment, returning
owned values. The
[wallet wrapper](../examples/typed_wrapper.rs) shows domain checks, contextual
`PyErr`s, generic consumers, and object validation. It embeds and registers its
fixture at startup:

```sh
cargo run -p pyo3_bindgen_examples --example typed_wrapper
```

The example enables PyO3 auto-initialization. Libraries should use the host's
Python attachment and configure initialization and linking. Handles belong to
the process's single interpreter.

For Python defaults, [call builders](#omitting-python-default-arguments) can omit
arguments. The optional [explicit-`None` mapping](CONFIG_CLI_POLICY_MATRIX.md#optional-type-families)
maps declared Python `None` results to checked Rust `()`.

### Capturing and replaying Python interfaces

Capture runs trusted Python with your process's privileges. Review its JSON
before replay with `--ir`, which does not execute Python. PyO3 still needs build
and link support, and the module must be available at runtime.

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

Replay checks the schema association and reports producer losses separately from
generation completeness. Set options such as `--call-builders` independently.
Capture and replay support `--check` and `--write-if-changed` for files. See the
[capture process contract](CONFIG_CLI_POLICY_MATRIX.md#capture-process-controls) for write errors.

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

The captured interface has no implementation; Python supplies the module and
defaults at runtime. See the [external-IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md)
for supported representations and metadata compatibility.

### Environment diagnosis

`doctor` reports generator, PyO3 and compiler versions, target, Python ABI,
features, linked CPython library, and environment/PATH. It does not start Python
or run discovered executables unless asked.

```bash
pyo3_bindgen doctor
pyo3_bindgen doctor --json
```

Runtime `PYO3_PYTHON` cannot retarget an already-linked
binary. PyPy/GraalPy do not support runtime inspection, but external-IR
generation remains available. See the [doctor contract](CONFIG_CLI_POLICY_MATRIX.md#environment-diagnosis)
for output and exit codes.

**Security:** `--initialize` starts trusted Python, including startup hooks.
`--module-name` imports trusted modules and implies initialization. This runs
code with your process's privileges.

```bash
pyo3_bindgen doctor --initialize
pyo3_bindgen doctor --json --module-name math --timeout-seconds 10
```

The probe runs in a fresh process with a 30-second deadline. It is not a sandbox;
trusted imports can have other effects. It does not install packages or repair
the environment. See the [doctor contract](CONFIG_CLI_POLICY_MATRIX.md#environment-diagnosis)
for probe limits and reported fields.

Repeat `--require-feature numpy` or `--require-feature num-complex` to check Cargo
features. See `doctor --help` for controls and the contract for exit codes.

### Reproducible schema builds

This binary-crate example generates `math.sqrt` from checked-in `SchemaIr` JSON
without importing Python. Add these dependencies:

```toml
[build-dependencies]
pyo3_bindgen = "=0.6.0"
serde_json = "1"

[dependencies]
pyo3 = { version = "=0.30.1", features = ["auto-initialize"] }
```

Save this as `schema.json` beside the manifest and keep it in sync with the
runtime API. Generation does not check that function or its behavior.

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

Create `build.rs` to read the schema and declare Cargo inputs:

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

Create `src/main.rs` and run `cargo run`. The generated function imports `math`
in the consumer's Python runtime, so it needs no source-embedding helper.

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

Keep the schema, `Cargo.lock`, and producer input/environment lock. Live build
scripts must declare Python files and interpreter variables. Cargo cannot track
dynamic imports or package installation changes.

External-IR generation does not execute Python. PyO3 may still need `libpython`
at build or load time. See the
[external-IR contract](EXTERNAL_IR_LOWERING_CONTRACT.md) for schema and adapter boundaries.

The CLI emits lifecycle, source, generation, lock, report, and artifact events
through `tracing`. Engine and capture/replay warnings appear by default. Set
`RUST_LOG` to inspect timings without mixing telemetry into generated stdout.

```bash
RUST_LOG=pyo3_bindgen_cli=info,pyo3_bindgen_engine=debug pyo3_bindgen --ir schema.json -o bindings.rs
```

Library consumers receive the same engine events and choose their format.

## Static interface stubs

Build the CLI with `--features stubs` to generate from `.pyi` files without
importing implementations. Other builds list `stub` in `--help` but reject it
with a usage error naming the feature:

```bash
pyo3_bindgen stub --source-root ./stubs --module-name my_package \
  --python-version 3.14 --platform linux --output schema.json
pyo3_bindgen --ir schema.json --output bindings.rs
```

The target profile selects Python-version and platform guards. Strict mode rejects
unsupported declarations; `--allow-partial` keeps the supported subset and lists
omissions. Source roots, imports, bytes, syntax nodes, and nesting have limits. See the
[accepted syntax and producer contract](PRODUCER_SUPPORT.md#static-stubs).
The same feature exposes `StubOptions`, `StubTargetProfile`, `produce_stubs`, and
`Codegen::modules_from_stub` in Rust.

## Optional type mappings

Generated bindings need these consumer dependencies: generator feature `numpy`
uses `numpy = "0.30"` and `numpy::PyUntypedArray`; `num-complex` uses
`num-complex = "0.4"`, PyO3's `num-complex` feature, and
`num_complex::Complex64`. Without them, `ndarray` maps to `PyAny` and Python
`complex` to `Bound<PyComplex>`.

`GenerationOptions` can enable explicit `None`, literal unions, overloads, typed
NumPy arrays, async Task adapters, flag/open enum values, enum alias identity,
and nested classes. All default off; set them before registering live modules.
The [type-family contract](CONFIG_CLI_POLICY_MATRIX.md#optional-type-families)
lists setters, CLI flags, metadata needs, and fallbacks. Check mappings with
capture/replay and a generated consumer.

## Current limitations

Generated types follow annotations and supported mappings; dynamic values may
need PyO3 extraction. See the [analysis contract](CONFIG_CLI_POLICY_MATRIX.md#observed-generation-analysis)
for precision details. Direct calls require Python-defaulted arguments; opt-in
builders can omit them. Async functions return coroutine or async-generator
handles. Task adapters support declared coroutine results on an application-owned
event loop. Applications must iterate async generators. See the
[builder](CONFIG_CLI_POLICY_MATRIX.md#optional-call-builders) and
[lowering](EXTERNAL_IR_LOWERING_CONTRACT.md) contracts.

Report generation panics or compile failures for supported inputs in a
[reproducible bug report](https://github.com/AndrejOrsula/pyo3_bindgen/issues/new)
with the Python source or schema fixture.

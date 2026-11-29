# pyo3_bindgen

<p align="center">
  <a href="https://andrejorsula.github.io/pyo3_bindgen/playground/">
    <img src=".github/media/overview.svg" width="960" alt="Animated overview: pyo3_bindgen turns Python modules into typed PyO3 bindings that Rust code calls. Select the image to open the browser playground.">
  </a>
</p>

Generate typed [PyO3](https://pyo3.rs) bindings for Python modules.
**[Try it in your browser.](https://andrejorsula.github.io/pyo3_bindgen/playground/)**

- **Typed API:** annotations become Rust types; classes, inheritance, and enums become structs,
  traits, and Rust enums, with docstrings as doc comments.
- **Default arguments:** call builders omit arguments that have Python defaults.
- **Python-free builds:** generate from `.pyi` stubs or a captured JSON interface.
- **Selection:** generate only the symbols you need.
- **NumPy and complex numbers:** the `numpy` and `num-complex` features map them to Rust types.

## Usage

Requires Rust 1.85+ and CPython 3.9–3.14 with a shared `libpython`. Set `PYO3_PYTHON` to choose
the interpreter. Live generation imports modules and may run their code, so use trusted modules.

### Build script

```toml
[build-dependencies]
pyo3_bindgen = "=0.6.0"

[dependencies]
pyo3 = { version = "=0.30.1", features = ["auto-initialize"] }
```

`tutorial.py`:

```py
def answer_to(question: str) -> int:
    """Return the answer to a question."""
    return 42
```

`build.rs`:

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

`src/main.rs`:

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

### Macro

The experimental `macros` feature generates bindings while compiling:

```toml
[dependencies]
pyo3 = { version = "0.30", features = ["auto-initialize"] }
pyo3_bindgen = { version = "0.6", features = ["macros"] }
```

```rs
pyo3_bindgen::import_python!("math");

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        assert_eq!(math::pi(py)?, std::f64::consts::PI);
        Ok(())
    })
}
```

### CLI

```sh
cargo install --locked pyo3_bindgen_cli
pyo3_bindgen -m math --root math.sqrt -o src/bindings.rs
```

`pyo3_bindgen --help` covers capture and replay, `.pyi` stubs, selection, and up-to-date checks.

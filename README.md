# pyo3_bindgen

Generate Rust bindings for Python modules and call them through [PyO3](https://pyo3.rs).
Python still runs the original code.

## Quick start

From a source checkout with Rust 1.85 or newer and a shared CPython installation,
run the bundled Rust example.

```sh
cargo run --locked -p pyo3_bindgen_examples --example math
```

It prints `Python Pi: 3.141592653589793`. The example imports `math` at compile
time through the experimental macro.

To write a Rust binding for `math.sqrt` to a file, run the CLI.

```sh
cargo run --locked -p pyo3_bindgen_cli -- -m math --root math.sqrt -o bindings.rs
```

To call the generated binding from your own crate, follow the
[CLI recipe](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#option-3-cli-tool).

Set `PYO3_PYTHON` before building to choose an interpreter.
Live generation imports Python code with your process’s
privileges. Use only trusted modules and environments. For generation without
executing Python, supply a reviewed interface with `--ir`.

<a id="instructions"></a>

## Use the bindings

The [usage guide (`docs/USAGE.md`)](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md) contains runnable examples.

- **Set up a Rust crate.** <a id="-option-1-build-script"></a>[build script](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#option-1-build-script), <a id="-option-2-procedural-macros-experimental"></a>[experimental macro](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#option-2-procedural-macros-experimental).
- **Generate a file.** <a id="-option-3-cli-tool"></a>[CLI](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#option-3-cli-tool), <a id="capturing-and-replaying-python-interfaces"></a>[capture and replay](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#capturing-and-replaying-python-interfaces), <a id="reproducible-schema-builds"></a>[checked-in schema](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#reproducible-schema-builds), <a id="static-interface-stubs"></a>[static stubs](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#static-interface-stubs).
- **Call Python from Rust.** <a id="working-with-dynamic-values"></a>[dynamic values](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#working-with-dynamic-values), <a id="omitting-python-default-arguments"></a>[default arguments](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#omitting-python-default-arguments), <a id="calling-inherited-methods"></a>[inherited methods](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#calling-inherited-methods), <a id="handwritten-application-wrappers"></a>[application wrappers](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#handwritten-application-wrappers).
- **Control the output.** <a id="selecting-python-symbols"></a>[select symbols](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#selecting-python-symbols), <a id="optional-type-mappings"></a>[type mappings](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#optional-type-mappings), <a id="current-limitations"></a>[limitations](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#current-limitations).
- **Troubleshoot.** <a id="environment-diagnosis"></a>[environment diagnosis](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#environment-diagnosis).

## Overview

| Crate | Use it to |
| --- | --- |
| [`pyo3_bindgen`](https://github.com/AndrejOrsula/pyo3_bindgen/tree/v0.6.0/crates/pyo3_bindgen) | Generate from `build.rs` or enable `import_python!` with the `macros` feature. |
| [`pyo3_bindgen_cli`](https://github.com/AndrejOrsula/pyo3_bindgen/tree/v0.6.0/crates/pyo3_bindgen_cli) | Run the `pyo3_bindgen` command. |
| [`pyo3_bindgen_engine`](https://github.com/AndrejOrsula/pyo3_bindgen/tree/v0.6.0/crates/pyo3_bindgen_engine) | Work on acquisition, generation, and publication. |
| [`pyo3_bindgen_macros`](https://github.com/AndrejOrsula/pyo3_bindgen/tree/v0.6.0/crates/pyo3_bindgen_macros) | Work on procedural macro expansion. |

Version `0.6` of `pyo3_bindgen` targets the `pyo3` `0.30` API. Version `0.4`
supports the older GIL Refs API. The guide covers installation from a checkout
and the matching registry versions. Programs using live bindings need a compatible
Python runtime. Live generation uses one main CPython interpreter per process.

Try the [browser playground](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/examples/playground/README.md), run the
[wallet wrapper example](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/examples/typed_wrapper.rs), or find a contract in
the [documentation index](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/README.md).

## License

Licensed under either [MIT](https://opensource.org/license/mit/) or
[Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0), at your option.

## Contributing

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

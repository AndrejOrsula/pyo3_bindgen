# pyo3_bindgen

<p align="center">
  <a href="https://andrejorsula.github.io/pyo3_bindgen/playground/">
    <img src=".github/media/overview.svg" width="960" alt="Animated overview: pyo3_bindgen turns Python modules into typed PyO3 bindings that Rust code calls. Select the image to open the browser playground.">
  </a>
</p>

Generate Rust bindings for Python modules with PyO3. The experimental
`import_python!` macro imports Python’s `math` module at compile time.

[Try the browser playground](https://andrejorsula.github.io/pyo3_bindgen/playground/)

```rust
pyo3_bindgen::import_python!("math");

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        let pi: f64 = math::pi(py)?;
        println!("Python Pi: {pi}");
        Ok(())
    })
}
```

## Quick start

With Rust 1.85+ and CPython 3.9–3.14 (shared `libpython`), run this from the repository root.

```sh
cargo run --locked -p pyo3_bindgen_examples --example math
```

It prints `Python Pi: 3.141592653589793`. Set `PYO3_PYTHON` to choose a Python executable.

<a id="instructions"></a>

## Use the bindings

- <a id="-option-1-build-script"></a>[Generate bindings in a build script](/docs/USAGE.md#option-1-build-script).
- <a id="-option-2-procedural-macros-experimental"></a>[Use the macro in your own crate](/docs/USAGE.md#option-2-procedural-macros-experimental).
- <a id="-option-3-cli-tool"></a>[Generate a Rust file with the CLI](/docs/USAGE.md#option-3-cli-tool).

Live generation and capture execute Python code with your process’s privileges. Use trusted modules.
To generate without running Python, read a <a id="capturing-and-replaying-python-interfaces"></a>[capture](/docs/USAGE.md#capturing-and-replaying-python-interfaces),
<a id="reproducible-schema-builds"></a>[schema](/docs/USAGE.md#reproducible-schema-builds), or
<a id="static-interface-stubs"></a>[`.pyi` stub](/docs/USAGE.md#static-interface-stubs). The bindings still use Python at runtime.

<a id="working-with-dynamic-values"></a><a id="omitting-python-default-arguments"></a><a id="calling-inherited-methods"></a><a id="selecting-python-symbols"></a><a id="optional-type-mappings"></a><a id="handwritten-application-wrappers"></a><a id="current-limitations"></a><a id="environment-diagnosis"></a>

For examples and troubleshooting, see [docs/USAGE.md](/docs/USAGE.md).

<a id="overview"></a>

Version `0.6` of `pyo3_bindgen` targets the `pyo3` `0.30` API.
See the [upgrade notes](/docs/release_notes_0.6.md#before-upgrading) and [documentation](/docs/README.md).

## License

Licensed under either [MIT](https://opensource.org/license/mit/) or
[Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0), at your option.

## Contributing

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

//! Generate Rust bindings for Python modules with procedural macros.
#![warn(missing_docs)]
#![warn(clippy::panic, clippy::unreachable)]

#[cfg(not(pyo3_bindgen_extension_module))]
mod expansion;
#[cfg(not(pyo3_bindgen_extension_module))]
mod parser;
#[cfg(not(pyo3_bindgen_extension_module))]
mod utils;

/// Generate Rust bindings for a Python module at compile time.
///
/// # Errors
///
/// Failures become call-site `compile_error!` diagnostics.
///
/// # Security
///
/// Imports and inspects Python with the compiler's privileges. Module initialization, descriptors,
/// package hooks, and annotations can execute code. Use trusted environments. For reviewed
/// external IR, use `pyo3_bindgen` (this macro has no IR mode).
///
/// Cargo tracks `.py` files for requested-package modules still in `sys.modules`, plus
/// compile-time `PYTHONPATH` and `PYTHONHOME`. It does not track built-in or extension modules,
/// modules outside the package, runtime-only imports, package installation changes, or data
/// files. After changing untracked inputs, run `cargo clean -p <invoking-crate>`.
///
/// The host build must link libpython. Any set value of `PYO3_BUILD_EXTENSION_MODULE`, even
/// empty, makes every invocation emit a compile error.
///
/// # Examples
///
/// ```
/// # use pyo3_bindgen_macros::import_python;
/// import_python!("sys");
/// pub use sys::*;
/// ```
///
/// Nested modules include their top-level package:
///
/// ```
/// # use pyo3_bindgen_macros::import_python;
/// import_python!("html.parser");
/// pub use html::parser::*;
/// ```
///
/// `os.path` resolves to platform-specific module names:
///
/// ```
/// # use pyo3_bindgen_macros::import_python;
/// import_python!("os.path");
/// // `os.path` resolves to `posixpath` on Unix and `ntpath` on Windows.
/// #[cfg(unix)]
/// pub use posixpath::*;
/// #[cfg(windows)]
/// pub use ntpath::*;
/// ```
#[proc_macro]
pub fn import_python(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    import_python_tokens(input)
}

/// With `PYO3_BUILD_EXTENSION_MODULE` set, PyO3 omits libpython; report the limitation at
/// the call site without referencing the interpreter.
#[cfg(pyo3_bindgen_extension_module)]
fn import_python_tokens(_input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    syn::Error::new(
        proc_macro2::Span::call_site(),
        "import_python! needs a host build that links libpython, but PYO3_BUILD_EXTENSION_MODULE is set for this build; unset it for the crate that invokes the macro, or generate the bindings with the pyo3_bindgen CLI or a build script",
    )
    .into_compile_error()
    .into()
}

#[cfg(not(pyo3_bindgen_extension_module))]
fn import_python_tokens(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let args = syn::parse_macro_input!(input as parser::Args);
    expansion::expand(&args)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

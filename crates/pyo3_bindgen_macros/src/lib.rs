//! Procedural macros for automatic generation of Rust FFI bindings to Python modules.

// Google Rust Style Guide: every public API item has a doc comment.
#![warn(missing_docs)]
#![warn(clippy::panic, clippy::unreachable)]

#[cfg(not(pyo3_bindgen_extension_module))]
mod expansion;
#[cfg(not(pyo3_bindgen_extension_module))]
mod parser;
#[cfg(not(pyo3_bindgen_extension_module))]
mod utils;

/// Procedural macro for generating Rust bindings to Python modules in-place.
///
/// # Errors
///
/// If the module cannot be introspected or the bindings cannot be generated, the
/// macro expands to a `compile_error!` spanned at the call site (rather than panicking
/// the compiler), so the failure surfaces as an ordinary, located compile error.
///
/// # Security
///
/// `import_python!` imports and introspects Python during compile time. Module
/// initialization, descriptors, package hooks, and annotations can execute arbitrary
/// code with the compiler process's privileges. Use this macro only with trusted
/// Python environments; use a reviewed external `SchemaIr` when compile-time Python
/// execution is not acceptable. The macro has no external-IR mode.
///
/// Each expansion makes Cargo rebuild it when an imported `.py` source file of the
/// requested top-level package changes (every `sys.modules` entry under that package
/// whose `__file__` is an existing `.py` file after generation), or when the compile-time
/// `PYTHONPATH` or `PYTHONHOME` changes. Built-in and extension modules, modules outside
/// the package, imports the module performs only later at run time, packages installed or
/// removed elsewhere on the path, and data files are not tracked; run `cargo clean -p` on
/// the invoking crate after changing those.
///
/// The macro needs a host build that links libpython. When `PYO3_BUILD_EXTENSION_MODULE`
/// is set, even to an empty value, while this crate builds, every invocation reports that as a
/// compile error.
///
/// # Examples
///
/// Here is a simple example of how to use the macro to generate bindings for the `sys` module.
///
/// ```
/// # use pyo3_bindgen_macros::import_python;
/// import_python!("sys");
/// pub use sys::*;
/// ```
///
/// For consistency, the top-level package is always included in the generated bindings.
///
/// ```
/// # use pyo3_bindgen_macros::import_python;
/// import_python!("html.parser");
/// pub use html::parser::*;
/// ```
///
/// Furthermore, the actual name of the package is always used regardless of how it is aliased.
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

/// With `PYO3_BUILD_EXTENSION_MODULE` set, PyO3 does not link libpython into this
/// proc-macro, so it must not reference the interpreter at all; report the limitation at
/// the call site instead of failing to load.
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
    // A codegen failure becomes a `compile_error!` located at the call site instead of
    // an opaque proc-macro panic.
    expansion::expand(&args)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

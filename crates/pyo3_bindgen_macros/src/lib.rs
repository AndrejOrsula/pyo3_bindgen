//! Procedural macros for automatic generation of Rust FFI bindings to Python modules.

#![warn(clippy::panic, clippy::unreachable)]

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
    expand(&args)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Introspect the requested module and generate its bindings, mapping any engine error
/// to a call-site-spanned [`syn::Error`].
#[cfg(not(pyo3_bindgen_extension_module))]
fn expand(args: &parser::Args) -> syn::Result<proc_macro2::TokenStream> {
    // On Unix, best-effort: (re)load libpython's symbols globally so C-extension modules
    // can resolve them. A failure here is NOT fatal — many modules (builtins, pure-Python
    // packages) need no global libpython symbols; if the requested module genuinely needs
    // them, the introspection below fails with its own call-site-located error. Surface
    // the preload failure as a warning rather than swallowing it silently or aborting.
    #[cfg(unix)]
    if let Err(err) = utils::try_load_libpython_symbols() {
        // On PyPy/GraalPy this global-symbol preload is inapplicable and fails on every
        // call, so a warning there is pure noise on every macro expansion rather than a
        // signal of a real problem. Surface it only on interpreters where it is
        // meaningful (CPython).
        #[cfg(not(any(PyPy, GraalPy)))]
        eprintln!("warning: pyo3_bindgen: failed to preload libpython symbols: {err}");
        #[cfg(any(PyPy, GraalPy))]
        let _ = &err;
    }

    let module_name = &args.module_name;
    let codegen = pyo3_bindgen_engine::Codegen::default()
        .module_name(module_name)
        .map_err(|err| {
            syn::Error::new_spanned(
                &args.literal,
                format!("failed to parse the content of the '{module_name}' Python module:\n{err}"),
            )
        })?;
    let generated = codegen.generate().map_err(|err| {
        syn::Error::new_spanned(
            &args.literal,
            format!("failed to generate bindings for the '{module_name}' Python module:\n{err}"),
        )
    })?;

    let mut output = generated;
    // Track the whole top-level package: the bindings always include it, and an aliased
    // request such as `os.path` is registered under that package's namespace.
    let package = module_name.split('.').next().unwrap_or(module_name);
    for path in imported_python_files(package)? {
        let path = syn::LitStr::new(&path.to_string_lossy(), args.literal.span());
        let dependency: proc_macro2::TokenStream = syn::parse_quote_spanned! {args.literal.span()=>
            const _: &[u8] = include_bytes!(#path);
        };
        output.extend(dependency);
    }
    for name in ["PYTHONPATH", "PYTHONHOME"] {
        let name_literal = syn::LitStr::new(name, args.literal.span());
        let dependency: proc_macro2::TokenStream = syn::parse_quote_spanned! {args.literal.span()=>
            const _: Option<&str> = option_env!(#name_literal);
        };
        output.extend(dependency);
    }
    Ok(output)
}

/// Return canonical source files for Python modules belonging to the requested package.
#[cfg(not(pyo3_bindgen_extension_module))]
fn imported_python_files(package: &str) -> syn::Result<Vec<std::path::PathBuf>> {
    use pyo3::prelude::*;

    Python::attach(|py| {
        let sys = py.import("sys").map_err(|error| {
            syn::Error::new(
                proc_macro2::Span::call_site(),
                format!("failed to inspect Python modules: {error}"),
            )
        })?;
        let modules = sys.getattr("modules").map_err(|error| {
            syn::Error::new(
                proc_macro2::Span::call_site(),
                format!("failed to inspect Python modules: {error}"),
            )
        })?;
        let modules = modules
            .cast::<pyo3::types::PyDict>()
            .map_err(PyErr::from)
            .and_then(PyDictMethods::copy)
            .map_err(|error| {
                syn::Error::new(
                    proc_macro2::Span::call_site(),
                    format!("failed to inspect Python modules: {error}"),
                )
            })?;
        // Iterate a copy: reading `__file__` can run a lazy module's `__getattr__`, which
        // may import and resize the live `sys.modules`.
        let mut paths = std::collections::BTreeSet::new();
        for (name, module) in modules.iter() {
            let Ok(name) = name.extract::<String>() else {
                continue;
            };
            if name != package && !name.starts_with(&format!("{package}.")) {
                continue;
            }
            let Ok(file) = module.getattr("__file__") else {
                continue;
            };
            let Ok(file) = file.cast::<pyo3::types::PyString>() else {
                continue;
            };
            let Ok(file) = file.extract::<String>() else {
                continue;
            };
            let file = std::path::PathBuf::from(file);
            if file.extension() != Some(std::ffi::OsStr::new("py")) {
                continue;
            }
            let Ok(path) = std::fs::canonicalize(file) else {
                continue;
            };
            if path.is_file() && path.to_str().is_some() {
                paths.insert(path);
            }
        }
        Ok(paths.into_iter().collect())
    })
}

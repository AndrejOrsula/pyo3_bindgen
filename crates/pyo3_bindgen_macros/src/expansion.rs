//! Expansion and dependency tracking for `import_python!`.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;

use crate::parser::Args;
use crate::utils;
use pyo3::prelude::{PyErr, Python};
use pyo3::types::{PyAnyMethods, PyDict, PyString};

/// Introspect the requested module and generate its bindings, mapping any engine error
/// to a call-site-spanned [`syn::Error`].
pub(crate) fn expand(args: &Args) -> syn::Result<proc_macro2::TokenStream> {
    // Unix C extensions may need global libpython symbols. Pure Python modules
    // can still load after a preload warning. Failed imports report their own errors.
    #[cfg(unix)]
    if let Err(err) = utils::try_load_libpython_symbols() {
        // PyPy and GraalPy always reject this CPython-specific preload.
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
fn imported_python_files(package: &str) -> syn::Result<Vec<PathBuf>> {
    use pyo3::prelude::PyDictMethods;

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
            .cast::<PyDict>()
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
        let mut paths = BTreeSet::new();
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
            let Ok(file) = file.cast::<PyString>() else {
                continue;
            };
            let Ok(file) = file.extract::<String>() else {
                continue;
            };
            let file = PathBuf::from(file);
            if file.extension() != Some(OsStr::new("py")) {
                continue;
            }
            let Ok(path) = fs::canonicalize(file) else {
                continue;
            };
            if path.is_file() && path.to_str().is_some() {
                paths.insert(path);
            }
        }
        Ok(paths.into_iter().collect())
    })
}

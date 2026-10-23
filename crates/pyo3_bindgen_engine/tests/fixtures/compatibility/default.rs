#[allow(
    clippy::all,
    clippy::nursery,
    clippy::pedantic,
    clippy::restriction,
    missing_docs,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    rustdoc::all,
    unused
)]
pub mod compatibility_default {
    #[doc(hidden)]
    pub const PYO3_BINDGEN_GENERATOR_VERSION: &str = "0.6.0";
    #[doc(hidden)]
    pub const PYO3_BINDGEN_MODULE_NAME: &str = "compatibility_default";
    #[doc(hidden)]
    pub const PYO3_BINDGEN_INPUT_HASH: &str = "fnv1a64:abb05f31f05ab4d3";
    /// Embed the Python source code of the module into the Python interpreter
    /// in order to enable the use of the generated Rust bindings.
    ///
    /// The source runs in a fresh module registered in `sys.modules`. An existing
    /// entry is reused only when it is a module whose `__pyo3_bindgen_embedded__`
    /// attribute holds this source's hash; any other entry fails with `ImportError`
    /// and is left untouched. If the source raises, the
    /// inserted module is removed again.
    pub fn pyo3_embed_python_source_code(
        py: ::pyo3::marker::Python<'_>,
    ) -> ::pyo3::PyResult<()> {
        let __pyo3_bindgen_modules = ::pyo3::types::PyAnyMethods::getattr(
                py.import(::pyo3::intern!(py, "sys"))?.as_any(),
                ::pyo3::intern!(py, "modules"),
            )?
            .cast_into::<::pyo3::types::PyDict>()?;
        let __pyo3_bindgen_name = "compatibility_default";
        if let ::std::option::Option::Some(__pyo3_bindgen_existing) = ::pyo3::types::PyDictMethods::get_item(
            &__pyo3_bindgen_modules,
            __pyo3_bindgen_name,
        )? {
            let __pyo3_bindgen_marker = ::pyo3::types::PyAnyMethods::getattr(
                    &__pyo3_bindgen_existing,
                    ::pyo3::intern!(py, "__pyo3_bindgen_embedded__"),
                )
                .and_then(|__pyo3_bindgen_value| ::pyo3::types::PyAnyMethods::extract::<
                    ::std::string::String,
                >(&__pyo3_bindgen_value));
            if __pyo3_bindgen_existing.cast::<::pyo3::types::PyModule>().is_ok()
                && __pyo3_bindgen_marker
                    .is_ok_and(|__pyo3_bindgen_value| {
                        __pyo3_bindgen_value == "fnv1a64:abb05f31f05ab4d3"
                    })
            {
                return ::std::result::Result::Ok(());
            }
            return ::std::result::Result::Err(
                ::pyo3::exceptions::PyImportError::new_err(
                    ::std::format!(
                        "sys.modules already holds '{}', and it was not executed from this embedded source",
                        __pyo3_bindgen_name,
                    ),
                ),
            );
        }
        let __pyo3_bindgen_module = ::pyo3::types::PyModule::new(
            py,
            "compatibility_default",
        )?;
        ::pyo3::types::PyAnyMethods::setattr(
            __pyo3_bindgen_module.as_any(),
            ::pyo3::intern!(py, "__file__"),
            "compatibility_default/__init__.py",
        )?;
        ::pyo3::types::PyDictMethods::set_item(
            &__pyo3_bindgen_modules,
            __pyo3_bindgen_name,
            &__pyo3_bindgen_module,
        )?;
        let __pyo3_bindgen_setup = (|| -> ::pyo3::PyResult<()> {
            let __pyo3_bindgen_builtins = py.import(::pyo3::intern!(py, "builtins"))?;
            let __pyo3_bindgen_code = ::pyo3::types::PyAnyMethods::call1(
                &::pyo3::types::PyAnyMethods::getattr(
                    __pyo3_bindgen_builtins.as_any(),
                    ::pyo3::intern!(py, "compile"),
                )?,
                (
                    "def echo(value: int = 1) -> int:\n    return value\n",
                    "compatibility_default/__init__.py",
                    "exec",
                ),
            )?;
            ::pyo3::types::PyAnyMethods::call1(
                &::pyo3::types::PyAnyMethods::getattr(
                    __pyo3_bindgen_builtins.as_any(),
                    ::pyo3::intern!(py, "exec"),
                )?,
                (
                    __pyo3_bindgen_code,
                    ::pyo3::types::PyModuleMethods::dict(&__pyo3_bindgen_module),
                ),
            )?;
            ::pyo3::types::PyAnyMethods::setattr(
                __pyo3_bindgen_module.as_any(),
                ::pyo3::intern!(py, "__pyo3_bindgen_embedded__"),
                "fnv1a64:abb05f31f05ab4d3",
            )?;
            ::std::result::Result::Ok(())
        })();
        if let ::std::result::Result::Err(__pyo3_bindgen_error) = __pyo3_bindgen_setup {
            if ::pyo3::types::PyDictMethods::get_item(
                    &__pyo3_bindgen_modules,
                    __pyo3_bindgen_name,
                )
                .ok()
                .flatten()
                .is_some_and(|__pyo3_bindgen_current| ::pyo3::types::PyAnyMethods::is(
                    &__pyo3_bindgen_current,
                    &__pyo3_bindgen_module,
                ))
            {
                let _ = ::pyo3::types::PyDictMethods::del_item(
                    &__pyo3_bindgen_modules,
                    __pyo3_bindgen_name,
                );
            }
            return ::std::result::Result::Err(__pyo3_bindgen_error);
        }
        ::std::result::Result::Ok(())
    }
    pub fn echo(
        py: ::pyo3::marker::Python<'_>,
        p_value: ::core::primitive::i64,
    ) -> ::pyo3::PyResult<::core::primitive::i64> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility_default"))?.as_any(),
                    ::pyo3::intern!(py, "echo"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
}

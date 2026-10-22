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
    pub fn pyo3_embed_python_source_code(
        py: ::pyo3::marker::Python<'_>,
    ) -> ::pyo3::PyResult<()> {
        ::pyo3::types::PyAnyMethods::set_item(
            &::pyo3::types::PyAnyMethods::getattr(
                py.import(::pyo3::intern!(py, "sys"))?.as_any(),
                ::pyo3::intern!(py, "modules"),
            )?,
            "compatibility_default",
            ::pyo3::types::PyModule::from_code(
                py,
                ::pyo3::ffi::c_str!(
                    "def echo(value: int = 1) -> int:\n    return value\n"
                ),
                ::pyo3::ffi::c_str!("compatibility_default/__init__.py"),
                ::pyo3::ffi::c_str!("compatibility_default"),
            )?,
        )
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

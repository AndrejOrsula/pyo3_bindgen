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
pub mod compatibility_eager {
    pub fn absent<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: impl ::pyo3::IntoPyObject<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility_eager"))?.as_any(),
                    ::pyo3::intern!(py, "absent"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn dishonest_none<'py>(
        py: ::pyo3::marker::Python<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method0(
                    py.import(::pyo3::intern!(py, "compatibility_eager"))?.as_any(),
                    ::pyo3::intern!(py, "dishonest_none"),
                )?,
            )?,
        )
    }
    pub fn explicit_none<'py>(
        py: ::pyo3::marker::Python<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method0(
                    py.import(::pyo3::intern!(py, "compatibility_eager"))?.as_any(),
                    ::pyo3::intern!(py, "explicit_none"),
                )?,
            )?,
        )
    }
    pub fn explicit_none_type<'py>(
        py: ::pyo3::marker::Python<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method0(
                    py.import(::pyo3::intern!(py, "compatibility_eager"))?.as_any(),
                    ::pyo3::intern!(py, "explicit_none_type"),
                )?,
            )?,
        )
    }
    pub fn intentional<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: impl ::pyo3::IntoPyObject<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility_eager"))?.as_any(),
                    ::pyo3::intern!(py, "intentional"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn opaque<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: impl ::pyo3::IntoPyObject<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility_eager"))?.as_any(),
                    ::pyo3::intern!(py, "opaque"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn signatureless<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_args: &::pyo3::Bound<'py, ::pyo3::types::PyTuple>,
        p_kwargs: ::std::option::Option<::pyo3::Bound<'py, ::pyo3::types::PyDict>>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        let p_kwargs = if let ::core::option::Option::Some(p_kwargs) = p_kwargs {
            ::pyo3::types::IntoPyDict::into_py_dict(p_kwargs, py)?
        } else {
            ::pyo3::types::PyDict::new(py)
        };
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method(
                    py.import(::pyo3::intern!(py, "compatibility_eager"))?.as_any(),
                    ::pyo3::intern!(py, "signatureless"),
                    p_args,
                    ::core::option::Option::Some(&p_kwargs),
                )?,
            )?,
        )
    }
}
